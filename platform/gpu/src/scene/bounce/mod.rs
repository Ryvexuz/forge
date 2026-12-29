//! Light that surfaces pass on to each other, found again in every frame and never prepared.
//!
//! Three grids of probes go along with the eye. In turns, rays leave some of the probes and run
//! through triangles that stand for the models, the meshes and the ground. Where a ray ends, the sun,
//! a lamp, the glow of the surface and what the probes there know already light it, so light goes on
//! from surface to surface. Each probe keeps what comes from every direction and how far away things
//! are, so that it does not light what is behind a wall.
mod glance;
mod outlook;
mod shape;
mod sight;
mod swatch;
mod tree;
mod units;

pub(super) use glance::{Glances, WISHES};
use outlook::Outlooks;
pub(super) use shape::{Body, Shape, mean, whole};

use super::lamps::{PackedLight, pack};
use super::light::View;
use super::mirrors::seen_from;
use super::pipelines::{HDR, Hunter, OCCLUSION, Sampling, layout, module, ray_module};
use super::plants::rank;
use super::quick::{Quick, QuickSet};
use super::renderer::{bind, extent, texture};
use super::timing::{Part, Stamps};
use super::{Environment, PointLight, Rows, Vec3, cross, dot, sub};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, bytes_of, cast_slice};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashSet};
use std::sync::Arc;
use std::thread::JoinHandle;
use swatch::{Skin, Swatches};
use tree::{DEEPEST, NAMES, Quad, Span, grow, inside_after, surface};
use units::Units;
/// The shadows of the lamps that light each pixel for itself, a channel each.
const OPEN: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Probes along each side of a grid, powers of two, as in probes.wgsl.
const CELLS: [i32; 3] = [16, 8, 16];
const PROBES: usize = (CELLS[0] * CELLS[1] * CELLS[2]) as usize;
const GRIDS: usize = 3;
/// Metres from one probe to the next. They stand in the middle between multiples of that, as many
/// floors and walls are at round numbers.
const SPACING: [f32; GRIDS] = [1.25, 3.75, 11.25];
/// As in rays.wgsl.
const FOUND: u64 = 228;
/// Texels of a probe with their border, and without: its light, and how far things are.
const LIGHT: (u32, u32) = (8, 6);
const REACH: (u32, u32) = (16, 14);
/// Lamps that light what rays find: those that give the most near the eye.
const LAMPS: usize = 64;
/// Things that rays may meet, the nearest ones.
const THINGS: usize = 8192;
/// Metres to where the sky begins for rays, as in rays.wgsl. Beyond the probes only what is as large as this share of
/// its distance counts, such as hills: a few things, and without them there would be bright sky in their place.
const SKY: f32 = 400.0;
const WIDE: f32 = 0.1;
/// Branches that the tree of things may have more than there are things, see [`branches`].
const BRANCHES: usize = 1024;
/// Rounds after which nothing more can be learned while nothing changes.
const STEADY: u16 = 250;
/// How much of what they knew probes keep when the light on them changes, when something near them
/// moves, and when either changes only a little.
const FEW: u16 = 1;
/// A sky that changes at once does so for the first time when it has not for so many frames.
const LEAPS: u64 = 60;
const SOME: u16 = 6;
const MOST: u16 = 22;
/// From so many rounds on a probe hardly changes. All of those together get at most a quarter of the turns,
/// and with those next to things that move, which have [`SOME`] rounds again and again, half of them.
const CALM: u16 = 18;
/// How many times as often a probe has a turn when the eye sees what is around it.
const SEEN: u64 = 4;
const NOWHERE: [i32; 3] = [i32::MIN; 3];

/// As in rays.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
struct Turn {
    cell: [i32; 3],
    grid: i32,
    weight: f32,
    seed: u32,
    /// With no weight, what a probe keeps of the light that it knows.
    fades: f32,
    pad: u32,
}

/// As in trace.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
struct Thing {
    rows: Rows,
    tint: Vec3,
    root: u32,
    glow: Vec3,
    /// What glows but has lamps for that, see [`shape::pack_light`].
    lamps: u32,
}

/// Something that rays may meet.
#[derive(Clone, Copy)]
pub(super) struct Placed<'a> {
    pub shape: &'a Arc<Shape>,
    pub transform: Rows,
    /// Where the lamps for what glows on it are, if it moves a little.
    pub lamps: Option<Rows>,
    pub tint: Vec3,
    pub glow: Vec3,
    /// Lamps give that light, so to probes it is dark.
    pub has_lamps: bool,
}

/// All that decides how light goes around.
pub(super) struct Setting<'a> {
    pub eye: Vec3,
    /// Whether any of a ball is in the picture.
    pub seen: &'a (dyn Fn(Vec3, f32) -> bool + Sync),
    pub environment: &'a Environment,
    /// Which parts of a photographed sky are bright.
    pub sky: Option<&'a wgpu::TextureView>,
    pub lights: &'a [PointLight],
    /// Those that stand for what glows.
    pub glows: &'a [PointLight],
    pub things: Vec<Placed<'a>>,
    /// Middle and half the size of everything that light should fall on.
    pub boxes: Vec<(Vec3, Vec3)>,
    /// How many probes have a turn in each frame.
    pub turns: usize,
    /// Groups of rays that look for what smooth surfaces show, at least.
    pub outlooks: u32,
}

/// What the globals have for the shaders.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Rule {
    pub grids: [[f32; 4]; GRIDS],
    pub bounced: [f32; 4],
    pub outlooks: [[f32; 4]; 2],
    /// How many things light goes through because the card has no room for them.
    pub left_out: u32,
}

/// What a probe is known to have.
#[derive(Clone, Copy, Debug)]
struct Known {
    /// Where it was when it last had a turn.
    cell: [i32; 3],
    rounds: u16,
    /// Whether things that move keep it from being calm.
    restless: bool,
    /// Whether what it knew is wrong by now.
    haste: bool,
    /// The frame of that.
    last: u64,
}

const UNKNOWN: Known = Known {
    cell: NOWHERE,
    rounds: 0,
    restless: false,
    haste: false,
    last: 0,
};

/// Which probes have something near them: a bit for each along x, by y and z.
type Marks = [[u16; (CELLS[1] * CELLS[2]) as usize]; GRIDS];

/// The probes, and which of them are worth a turn.
struct Grids {
    eye: Vec3,
    lowest: [[i32; 3]; GRIDS],
    known: Vec<Known>,
    marks: Marks,
    frame: u64,
    outlooks: Outlooks,
    /// The part of all light that is left after the sky has changed at once.
    fades: Option<f32>,
}

fn slot(grid: usize, cell: [i32; 3]) -> usize {
    let [x, y, z]: [usize; 3] = std::array::from_fn(|k| (cell[k] & (CELLS[k] - 1)) as usize);
    let [across, up, _] = CELLS.map(|n| n as usize);
    grid * PROBES + (z * up + y) * across + x
}

/// Roughly how much light arrives from outside, to tell how much less it is than before.
fn daylight(environment: &Environment) -> f32 {
    let (sun, sky) = (&environment.sun, &environment.sky);
    let bright = |c: Vec3| dot(c, [0.2126, 0.7152, 0.0722]);
    let sunny = if sun.direction[1] > 0.0 { 0.5 } else { 0.0 };
    let above = match (sky.panorama, sky.air) {
        (Some(panorama), _) => panorama.strength,
        // The sky is as much brighter as the sun that lights it.
        (None, Some(_)) => 0.05 * bright(sun.color),
        (None, None) => 0.5 * (bright(sky.zenith) + bright(sky.horizon)),
    };
    (sunny * bright(sun.color) + std::f32::consts::PI * sky.ambient * above).max(1e-6)
}

/// How much what a probe finds counts against what it knows after so many rounds. At first it
/// forgets soon, as what it learned came from others that knew little themselves, but not much sooner than it must:
/// what is left of a few rounds shows as blotches. In `haste` it does, as light that has gone out leaves a trace.
fn weight(rounds: u16, haste: bool) -> f32 {
    let rounds = match rounds {
        0 => return 1.0,
        _ => f32::from(rounds),
    };
    if haste {
        (5.0 / (rounds + 1.0)).min(0.5)
    } else {
        (3.0 / (rounds + 2.0)).min(0.5)
    }
}

/// How many things a thread looks at in one go.
const SHARE: usize = 512;

/// The probes of a grid, counted from its lowest, that blend at places in a box.
fn within(grid: usize, lowest: [i32; 3], [low, high]: Span) -> Option<[[i32; 3]; 2]> {
    // Places ask from a little off their surface.
    let from: [i32; 3] = std::array::from_fn(|k| {
        let at = (low[k] / SPACING[grid] - 0.9).floor();
        (at.clamp(-2e6, 2e6) as i32 - lowest[k]).max(0)
    });
    let to: [i32; 3] = std::array::from_fn(|k| {
        let at = (high[k] / SPACING[grid] - 0.1).ceil();
        (at.clamp(-2e6, 2e6) as i32 - lowest[k]).min(CELLS[k] - 1)
    });
    (0..3).all(|k| from[k] <= to[k]).then_some([from, to])
}

impl Grids {
    fn new() -> Self {
        Self {
            eye: [0.0; 3],
            lowest: [[0; 3]; GRIDS],
            known: vec![UNKNOWN; PROBES * GRIDS],
            marks: [[0; (CELLS[1] * CELLS[2]) as usize]; GRIDS],
            frame: 0,
            outlooks: Outlooks::new(),
            fades: None,
        }
    }

    /// Puts the grids around the eye and forgets what is near what.
    fn follow(&mut self, eye: Vec3) {
        self.frame += 1;
        self.eye = eye;
        self.outlooks.follow(eye);
        for (lowest, spacing) in self.lowest.iter_mut().zip(SPACING) {
            *lowest = std::array::from_fn(|k| {
                (eye[k] / spacing - 0.5).round().clamp(-1e6, 1e6) as i32 - CELLS[k] / 2
            });
        }
        self.marks = [[0; (CELLS[1] * CELLS[2]) as usize]; GRIDS];
    }

    /// Marks what is near any of these boxes. Each thread has a grid of its own.
    fn mark(&mut self, spans: &[Span]) {
        let Self {
            lowest,
            marks,
            outlooks,
            ..
        } = self;
        threads::Pool::shared().scope(|scope| {
            for (grid, marks) in marks.iter_mut().enumerate() {
                let lowest = lowest[grid];
                scope.spawn(move || {
                    for span in spans {
                        let Some([from, to]) = within(grid, lowest, *span) else {
                            continue;
                        };
                        let row = (2_u32 << to[0]) - (1 << from[0]);
                        for z in from[2]..=to[2] {
                            for y in from[1]..=to[1] {
                                marks[(z * CELLS[1] + y) as usize] |= row as u16;
                            }
                        }
                    }
                });
            }
            scope.spawn(|| spans.iter().for_each(|span| outlooks.mark(*span)));
        });
    }

    /// Makes probes in a box learn faster again.
    fn unsettle(&mut self, span: Span, rounds: u16) {
        self.outlooks.unsettle(span, rounds);
        for grid in 0..GRIDS {
            self.unsettle_in(grid, span, rounds);
        }
    }

    /// The same where a lamp shines. Probes further from each other than it reaches hardly see it.
    fn relight(&mut self, light: &PointLight, rounds: u16) {
        self.outlooks.relight(light, rounds);
        for (grid, spacing) in SPACING.into_iter().enumerate() {
            let rounds = if spacing > light.range { MOST } else { rounds };
            self.unsettle_in(grid, reach_of(light), rounds);
        }
    }

    fn unsettle_in(&mut self, grid: usize, span: Span, rounds: u16) {
        let Some([from, to]) = within(grid, self.lowest[grid], span) else {
            return;
        };
        let lowest = self.lowest[grid];
        for z in from[2]..=to[2] {
            for y in from[1]..=to[1] {
                for x in from[0]..=to[0] {
                    let cell = [lowest[0] + x, lowest[1] + y, lowest[2] + z];
                    let known = &mut self.known[slot(grid, cell)];
                    known.restless |= rounds == SOME && known.rounds >= SOME;
                    known.haste |= rounds <= FEW;
                    known.rounds = known.rounds.min(rounds);
                }
            }
        }
    }

    fn unsettle_all(&mut self, rounds: u16) {
        self.outlooks.unsettle_all(rounds);
        for known in &mut self.known {
            known.haste |= rounds <= FEW;
            known.rounds = known.rounds.min(rounds);
        }
    }

    /// Turns for all that know something, which only keep a part of their light.
    fn faded(&self, part: f32) -> Vec<Turn> {
        let known = self.known.iter().enumerate();
        let known = known.filter(|(_, known)| known.cell != NOWHERE);
        let turn = |(at, known): (usize, &Known)| Turn {
            cell: known.cell,
            grid: (at / PROBES) as i32,
            weight: 0.0,
            seed: 0,
            fades: part,
            pad: 0,
        };
        known.map(turn).collect()
    }

    /// Hands out turns: first those that send rays, and then those of probes that only forget what
    /// they knew at another place. With them comes how many of the first there are. That is `most` as long
    /// as enough probes have much to learn. `seen` says whether the eye sees any of a ball.
    fn turns(
        &mut self,
        most: usize,
        seen: &(dyn Fn(Vec3, f32) -> bool + Sync),
    ) -> (Vec<Turn>, usize) {
        // Those that learn, those that something keeps from being calm, and those that are.
        let mut wanted: [Vec<(u64, u32, [i32; 3])>; 3] = Default::default();
        let mut stale: Vec<(usize, [i32; 3])> = Vec::new();
        let mut fresh = 0;
        for grid in 0..GRIDS {
            let lowest = self.lowest[grid];
            for z in 0..CELLS[2] {
                for y in 0..CELLS[1] {
                    let row = self.marks[grid][(z * CELLS[1] + y) as usize];
                    for x in 0..CELLS[0] {
                        let cell = [lowest[0] + x, lowest[1] + y, lowest[2] + z];
                        let known = &self.known[slot(grid, cell)];
                        let is_new = known.cell != cell;
                        if row >> x & 1 == 1 {
                            // New ones first, and the nearer grids more often.
                            let due = if is_new || known.rounds == 0 {
                                // What a probe knew before the sky changed at once stands until its turn comes.
                                fresh += 1;
                                u64::MAX - grid as u64
                            } else if known.rounds < STEADY {
                                let hurry = if known.rounds < 8 { 4 } else { 1 };
                                let at = cell.map(|v| (v as f32 + 0.5) * SPACING[grid]);
                                let hurry = hurry * if seen(at, SPACING[grid]) { SEEN } else { 1 };
                                (self.frame - known.last) * [4, 2, 1][grid] * hurry
                            } else {
                                0
                            };
                            if due > 0 {
                                let class = match known.rounds {
                                    _ if is_new => 0,
                                    CALM.. => 2,
                                    SOME.. if known.restless => 1,
                                    _ => 0,
                                };
                                wanted[class].push((due, grid as u32, cell));
                                continue;
                            }
                        }
                        if is_new && known.cell != NOWHERE {
                            stale.push((grid, cell));
                        }
                    }
                }
            }
        }
        // Some more when there is a lot to see for the first time, such as after a jump.
        let partly = (most * 3 / 8).max(1).min(wanted[1].len());
        let calm = (most / 2).saturating_sub(partly).min(most / 4).max(1);
        let calm = calm.min(wanted[2].len());
        let learning = (most + fresh.min(4 * most)).saturating_sub(calm + partly);
        for (wanted, most) in wanted.iter_mut().zip([learning, partly, calm]) {
            if most < wanted.len() {
                wanted.select_nth_unstable_by(most, |a, b| b.cmp(a));
                let late = wanted.split_off(most);
                stale.extend(late.into_iter().filter_map(|(_, grid, cell)| {
                    let known = self.known[slot(grid as usize, cell)].cell;
                    (known != cell && known != NOWHERE).then_some((grid as usize, cell))
                }));
            }
        }
        let wanted = wanted.concat();
        let mut turns = Vec::with_capacity(wanted.len() + stale.len());
        for (_, grid, cell) in wanted {
            let at = slot(grid as usize, cell);
            let known = &mut self.known[at];
            if known.cell != cell {
                (known.rounds, known.haste) = (0, false);
            }
            let seed = (self.frame as u32).wrapping_mul(0x9e37_79b1) ^ (at as u32) << 8;
            turns.push(Turn {
                cell,
                grid: grid as i32,
                weight: weight(known.rounds, known.haste),
                seed,
                fades: 0.0,
                pad: 0,
            });
            *known = Known {
                cell,
                restless: known.restless && (SOME..CALM).contains(&known.rounds),
                haste: known.haste && known.rounds < 2 * CALM,
                rounds: known.rounds.saturating_add(1),
                last: self.frame,
            };
        }
        let sending = turns.len();
        for (grid, cell) in stale {
            self.known[slot(grid, cell)] = UNKNOWN;
            turns.push(Turn {
                cell,
                grid: grid as i32,
                weight: 0.0,
                seed: 0,
                fades: 0.0,
                pad: 0,
            });
        }
        (turns, sending)
    }
}

/// What lit the scene the last time, to see what has changed.
#[derive(Default)]
struct Before {
    environment: Option<Environment>,
    /// The frame in which the sky last changed at once.
    leapt: Option<u64>,
    lights: Vec<PointLight>,
    /// Each of them as it was when probes last forgot its light.
    learned: Vec<PointLight>,
    /// Others that shone, but gave too little to be among them.
    left_out: Vec<PointLight>,
    flashes: Vec<Flash>,
    things: Vec<([u32; 20], Span)>,
}

/// A lamp that goes on and off again and again. Probes cannot follow it, and would never come to rest. They learn
/// what it gives on the whole, and once more what is left when it has stopped.
struct Flash {
    /// As it was when it last changed.
    lamp: PointLight,
    /// It got brighter the last time.
    brighter: bool,
    /// How many times it has turned from getting brighter to getting darker, and back.
    turns: u32,
    /// The frame of the last change.
    last: u64,
}

/// After so many turns, none of them later than so many frames, a lamp is a flash.
const FLASHES: (u32, u64) = (2, 45);

impl Flash {
    /// Whether this may be the lamp, or the next shot of the same gun.
    fn is(&self, light: &PointLight) -> bool {
        let away = sub(self.lamp.position, light.position);
        let near = 0.3 * self.lamp.range.max(light.range);
        dot(away, away) <= near * near && bare(&self.lamp) == bare(light)
    }
}

/// The part of the light at a place that has to change for probes to forget what they know of it.
const LITTLE: f32 = 0.2;

/// What a lamp is wherever it stands and however bright it is.
fn bare(light: &PointLight) -> PointLight {
    PointLight {
        position: [0.0; 3],
        color: [0.0; 3],
        range: 0.0,
        ..*light
    }
}

/// Whether one is the other, perhaps brighter or darker and a little further on. Flames never stand still.
fn same(one: &PointLight, other: &PointLight) -> bool {
    let away = sub(one.position, other.position);
    let near = 0.1 * one.range.min(other.range);
    bare(one) == bare(other)
        && dot(away, away) <= near * near
        && (one.range - other.range).abs() <= LITTLE * one.range.max(other.range)
}

/// How much light lamps give where most of what one of them lights is, whatever hides them from there.
fn light_around(one: &PointLight, lamps: &[PointLight]) -> f32 {
    let near = (0.25 * one.range).powi(2).max(1e-6);
    let each = lamps.iter().map(|lamp| {
        let away = sub(lamp.position, one.position);
        let away = dot(away, away);
        let part = away / (lamp.range * lamp.range).max(1e-6);
        let bright = lamp.color.into_iter().fold(0.0, f32::max);
        bright * (1.0 - part * part).max(0.0).powi(2) / away.max(near)
    });
    each.sum()
}

fn sized([low, high]: Span) -> Vec3 {
    sub(high, low)
}

/// A box and as much again around it, where what is in it makes a difference that shows.
fn neighbourhood(span: Span) -> Span {
    let grow = sized(span).into_iter().fold(3.0, f32::max).min(30.0);
    [span[0].map(|v| v - grow), span[1].map(|v| v + grow)]
}

/// Whether it is so small and so far away that one cannot tell from the light around it.
fn is_faint(span: Span, eye: Vec3) -> bool {
    let size = sized(span).into_iter().fold(0.0, f32::max);
    let gaps = (0..3).map(|k| (span[0][k] - eye[k]).max(eye[k] - span[1][k]).max(0.0));
    size < 2.5 && gaps.map(|gap| gap * gap).sum::<f32>() > 8.0 * 8.0
}

fn reach_of(light: &PointLight) -> Span {
    [-1.0, 1.0].map(|d| light.position.map(|v| v + d * light.range))
}

impl Before {
    /// Whether a lamp that changes much is a flash by now. Remembers the change.
    fn flashes(&mut self, light: &PointLight, brighter: bool, frame: u64) -> bool {
        let Some(flash) = self.flashes.iter_mut().find(|flash| flash.is(light)) else {
            self.flashes.push(Flash {
                lamp: *light,
                brighter,
                turns: 0,
                last: frame,
            });
            return false;
        };
        flash.turns += u32::from(flash.brighter != brighter);
        flash.brighter = brighter;
        flash.last = frame;
        // What shoots may be on its way.
        flash.lamp = *light;
        flash.turns >= FLASHES.0
    }

    /// Tells probes about what is not as it was. `lights` are those that rays find, and others that shine.
    fn compare(
        &mut self,
        grids: &mut Grids,
        environment: &Environment,
        [lights, left_out]: [Vec<PointLight>; 2],
        things: Vec<([u32; 20], Span)>,
    ) {
        let mut fades = None;
        if let Some(before) = &self.environment
            && (before.sun, before.sky, before.bounce)
                != (environment.sun, environment.sky, environment.bounce)
        {
            // A sun on its way over the sky changes little from one frame to the next.
            let (a, b) = (before.sun, environment.sun);
            let turned = dot(a.direction, b.direction)
                / (dot(a.direction, a.direction) * dot(b.direction, b.direction))
                    .sqrt()
                    .max(1e-9);
            let near = |a: Vec3, b: Vec3| {
                let most = a.iter().chain(&b).fold(1e-3_f32, |m, v| m.max(v.abs()));
                (0..3).all(|k| (a[k] - b[k]).abs() < 0.02 * most)
            };
            let (c, d) = (before.sky, environment.sky);
            let slow = turned > 0.9999
                && near(a.color, b.color)
                && near(c.zenith, d.zenith)
                && near(c.horizon, d.horizon)
                && near(c.haze, d.haze)
                && near(c.ground, d.ground)
                && (c.ambient - d.ambient).abs() < 0.02
                && before.bounce == environment.bounce
                && c.panorama == d.panorama;
            if slow {
                grids.unsettle_all(MOST);
            } else {
                // Nobody expects it to fade when day becomes night at once. Where it goes on, as with lightning or
                // when hours pass in seconds, nothing would be known for long enough.
                let is_first = (self.leapt).is_none_or(|last| grids.frame - last > LEAPS);
                grids.unsettle_all(if is_first { 0 } else { FEW });
                self.leapt = Some(grids.frame);
                if is_first {
                    fades = Some((daylight(environment) / daylight(before)).clamp(0.02, 1.0));
                }
            }
        }
        self.environment = Some(*environment);
        grids.fades = fades;
        let frame = grids.frame;
        self.flashes.retain(|flash| {
            let goes_on = frame - flash.last <= FLASHES.1;
            if !goes_on && flash.turns >= FLASHES.0 {
                grids.relight(&flash.lamp, FEW);
            }
            goes_on
        });
        if self.lights != lights {
            // Those that flicker would keep all around them from ever knowing their light. One that fades
            // is much unlike what it was after a while.
            let mut gone = self.learned.clone();
            let mut changes = Vec::with_capacity(lights.len());
            // Whether each of them is brighter than it was.
            let mut brighter = Vec::with_capacity(lights.len());
            let known: Vec<_> = (lights.iter())
                .map(|light| {
                    let known = gone.iter().position(|known| same(known, light));
                    let known = known.map(|i| gone.swap_remove(i));
                    let before = known.map_or([0.0; 3], |known| known.color);
                    let more = sub(light.color, before);
                    let color = more.map(f32::abs);
                    changes.push(PointLight { color, ..*light });
                    brighter.push(more.iter().sum::<f32>() > 0.0);
                    known
                })
                .collect();
            changes.extend(&gone);
            brighter.resize(changes.len(), false);
            // Many small changes at one place are a large one, for those that have their share of it.
            let count = changes.iter().filter(|c| c.color != [0.0; 3]).count();
            let much: Vec<bool> = (changes.iter())
                .map(|light| {
                    let there = light_around(light, &self.learned);
                    let there = there.max(light_around(light, &lights));
                    let all = light_around(light, &changes);
                    let own = light_around(light, std::slice::from_ref(light));
                    all > LITTLE * there && own * count as f32 >= 0.99 * all
                })
                .collect();
            for (i, (light, is_much)) in changes.iter().zip(&much).enumerate() {
                // One that others have taken the place of is as bright as it was.
                let others = match known.get(i) {
                    Some(None) => &self.left_out[..],
                    Some(Some(_)) => &[],
                    None => &left_out[..],
                };
                let is_new = *is_much
                    && !others.iter().any(|other| same(other, light))
                    && !self.flashes(light, brighter[i], frame);
                let as_before = lights.get(i).is_some_and(|now| self.lights.contains(now));
                if *is_much || !as_before {
                    grids.relight(light, if is_new { FEW } else { MOST });
                }
            }
            self.learned = (lights.iter().zip(known).zip(&much))
                .map(|((light, known), is_much)| known.filter(|_| !is_much).unwrap_or(*light))
                .collect();
            self.lights = lights;
        }
        self.left_out = left_out;
        if self.things != things {
            let names = |list: &[([u32; 20], Span)]| -> QuickSet<[u32; 20]> {
                list.iter().map(|(name, _)| *name).collect()
            };
            let (old, new) = (names(&self.things), names(&things));
            let gone = self.things.iter().filter(|(name, _)| !new.contains(name));
            let came = things.iter().filter(|(name, _)| !old.contains(name));
            for (_, span) in gone.chain(came) {
                // Plants come and go at the end of where they count, and that is little to those next to them.
                let rounds = if is_faint(*span, grids.eye) {
                    MOST
                } else {
                    SOME
                };
                grids.unsettle(neighbourhood(*span), rounds);
            }
            self.things = things;
        }
    }
}

/// Things in the tree of things, each with where it is placed and its box. A long one is there as several
/// branches of its own tree: a street has fronts and gutters from one end to the other, and a ray would have to go
/// into all of them. The largest boxes are divided first. Each branch is one of these things and what is in it, as in [`Quad::parts`].
fn branches(things: &[(&Shape, &Rows, Span)], more: usize) -> Vec<(usize, u32, Span)> {
    let mut all: Vec<_> = (things.iter().enumerate())
        .map(|(thing, (.., span))| (thing, 0, *span))
        .collect();
    // Numbers that are not negative have the order of their bits.
    let size = |span: Span| surface(span).max(0.0).to_bits();
    let mut largest: BinaryHeap<(u32, usize)> = (all.iter().enumerate())
        .map(|(at, (.., span))| (size(*span), at))
        .collect();
    // Each turn takes one away and adds up to four.
    while all.len() + 3 <= things.len() + more
        && let Some((_, at)) = largest.pop()
    {
        let (thing, inside, _) = all[at];
        if inside >> 24 > 0 {
            continue;
        }
        let (shape, rows, _) = things[thing];
        for (i, (inside, span)) in shape.quads[inside as usize].parts().enumerate() {
            let part = (thing, inside, shape::placed(span, rows));
            let at = if i == 0 { at } else { all.len() };
            if i == 0 {
                all[at] = part;
            } else {
                all.push(part);
            }
            largest.push((size(part.2), at));
        }
    }
    all
}

/// Where the boxes and the triangles of one shape begin.
struct Kept {
    shape: Arc<Shape>,
    from: [u32; 2],
    /// What the card has made of it for its own units.
    built: Option<units::Built>,
}

/// The shapes that rays run through, each once however often it is placed.
struct Pool {
    quads: wgpu::Buffer,
    triangles: wgpu::Buffer,
    /// What each triangle looks like from near, and the pictures for that.
    skins: wgpu::Buffer,
    swatches: Swatches,
    /// Taken of each of the first two. The third goes with the second.
    used: [u64; 2],
    kept: Quick<usize, Kept>,
    limit: u64,
    /// With these the boxes are not for the card.
    units: Option<Units>,
}

fn name_of(shape: &Arc<Shape>) -> usize {
    Arc::as_ptr(shape) as usize
}

fn storage(device: &wgpu::Device, label: &str, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: size.max(256),
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn corners(device: &wgpu::Device, size: u64, has_units: bool) -> wgpu::Buffer {
    use wgpu::BufferUsages as Usage;
    let more = if has_units {
        Usage::BLAS_INPUT
    } else {
        Usage::empty()
    };
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("triangles of shapes"),
        size: size.max(256),
        usage: Usage::STORAGE | Usage::COPY_DST | more,
        mapped_at_creation: false,
    })
}

impl Pool {
    fn new(ctx: &GpuContext, units: Option<Units>) -> Self {
        let device = &ctx.device;
        Self {
            quads: storage(device, "boxes of shapes", 0),
            triangles: corners(device, 0, units.is_some()),
            units,
            skins: storage(device, "skins of triangles", 0),
            swatches: Swatches::new(device),
            used: [0; 2],
            kept: Quick::default(),
            limit: ctx
                .limits
                .max_storage_buffer_binding_size
                .min(ctx.limits.max_buffer_size)
                .min(NAMES * size_of::<Quad>() as u64),
        }
    }

    fn bytes(&self, shape: &Shape) -> [u64; 2] {
        let boxes = size_of_val(&shape.quads[..]) as u64;
        [
            if self.units.is_some() { 0 } else { boxes },
            size_of_val(&shape.triangles[..]) as u64,
        ]
    }

    /// `built` is what the card has made of it before.
    fn put(&mut self, ctx: &GpuContext, shape: &Arc<Shape>, built: Option<units::Built>) {
        let queue = &ctx.queue;
        let size = self.bytes(shape);
        let from = [
            (self.used[0] / size_of::<Quad>() as u64) as u32,
            (self.used[1] / size_of::<shape::Triangle>() as u64) as u32,
        ];
        let places: Vec<_> = (shape.swatches.iter())
            .map(|swatch| self.swatches.place(queue, swatch))
            .collect();
        let known = shape.skins.iter().map(|skin| skin.among(&places));
        let mut skins: Vec<Skin> = known.collect();
        skins.resize(shape.triangles.len(), Skin::default());
        let first = u64::from(from[1]) * size_of::<Skin>() as u64;
        let built = if let Some(units) = &mut self.units {
            let order = units::order(shape);
            let triangles: Vec<_> = order.iter().map(|i| shape.triangles[*i as usize]).collect();
            skins = order.iter().map(|i| skins[*i as usize]).collect();
            queue.write_buffer(&self.triangles, self.used[1], cast_slice(&triangles));
            let plan = || units.plan(&ctx.device, shape, &self.triangles, from[1]);
            Some(built.unwrap_or_else(plan))
        } else {
            // Among all others they begin elsewhere.
            let quads: Vec<Quad> = shape.quads.iter().map(|quad| quad.after(from)).collect();
            queue.write_buffer(&self.quads, self.used[0], cast_slice(&quads));
            queue.write_buffer(&self.triangles, self.used[1], cast_slice(&shape.triangles));
            None
        };
        queue.write_buffer(&self.skins, first, cast_slice(&skins));
        let shape = shape.clone();
        self.kept
            .insert(name_of(&shape), Kept { shape, from, built });
        self.used = std::array::from_fn(|k| self.used[k] + size[k]);
    }

    /// Makes sure that these are there, as far as the card can hold them. Whether there are new
    /// buffers now.
    fn fill(&mut self, ctx: &GpuContext, wanted: &[Placed]) -> bool {
        let mut missing: BTreeMap<usize, &Arc<Shape>> = BTreeMap::new();
        for thing in wanted {
            let name = name_of(thing.shape);
            if !self.kept.contains_key(&name) {
                missing.insert(name, thing.shape);
            }
        }
        if missing.is_empty() {
            return false;
        }
        let news = missing.values().flat_map(|shape| shape.swatches.iter());
        let news: BTreeSet<_> = news.map(Arc::as_ptr).collect();
        let grown = self.swatches.reserve(ctx, news.len());
        let mut need = self.used;
        for shape in missing.values() {
            let size = self.bytes(shape);
            need = std::array::from_fn(|k| need[k] + size[k]);
        }
        let room = [self.quads.size(), self.triangles.size()];
        if (0..2).all(|k| need[k] <= room[k]) {
            for shape in missing.into_values() {
                self.put(ctx, shape, None);
            }
            return grown;
        }
        // Start over with what is in use. The nearest come first, in case not all of it fits.
        let mut before = std::mem::take(&mut self.kept);
        self.used = [0; 2];
        let mut size = [0; 2];
        let mut list: Vec<&Arc<Shape>> = Vec::new();
        let mut listed = HashSet::new();
        for thing in wanted {
            let more = self.bytes(thing.shape);
            let sum = std::array::from_fn(|k| size[k] + more[k]);
            if sum.iter().all(|s| *s <= self.limit) && listed.insert(name_of(thing.shape)) {
                size = sum;
                list.push(thing.shape);
            }
        }
        let with_more = |size: u64| (size + size / 2).max(1 << 16).min(self.limit) / 256 * 256;
        self.quads = storage(&ctx.device, "boxes of shapes", with_more(size[0]));
        self.triangles = corners(&ctx.device, with_more(size[1]), self.units.is_some());
        let count = self.triangles.size() / size_of::<shape::Triangle>() as u64;
        let skins = count * size_of::<Skin>() as u64;
        self.skins = storage(&ctx.device, "skins of triangles", skins);
        for shape in list {
            let built = before.remove(&name_of(shape)).and_then(|kept| kept.built);
            self.put(ctx, shape, built);
        }
        true
    }

    /// Lets go of what nothing else has any more. Its room is free after the next start over.
    fn tidy(&mut self) {
        self.kept
            .retain(|_, kept| Arc::strong_count(&kept.shape) > 1);
        self.swatches.tidy();
    }

    /// Gives back what the trees of the card do not need. Whether any has changed.
    fn shrink(&mut self, queue: &wgpu::Queue) -> bool {
        let trees = self
            .kept
            .values_mut()
            .filter_map(|kept| kept.built.as_mut());
        (self.units.as_ref()).is_some_and(|units| units.shrink(queue, trees))
    }
}

/// From the world back to what `rows` place. `None` when they make it flat.
fn back(rows: &Rows) -> Option<Rows> {
    let [a, b, c] = rows.map(|[x, y, z, _]| [x, y, z]);
    let columns = [cross(b, c), cross(c, a), cross(a, b)];
    let size = dot(a, columns[0]);
    if size.is_nan() || size.abs() < 1e-18 {
        return None;
    }
    let from = rows.map(|r| r[3]);
    Some(std::array::from_fn(|r| {
        let row: Vec3 = std::array::from_fn(|k| columns[k][r] / size);
        [row[0], row[1], row[2], -dot(row, from)]
    }))
}

struct Pipelines {
    trace: wgpu::ComputePipeline,
    keep: wgpu::ComputePipeline,
}

/// What finds the light on what the picture shows.
struct Seen {
    nearby: wgpu::ComputePipeline,
    half: wgpu::ComputePipeline,
    late: wgpu::ComputePipeline,
}

/// What the frames share. Made when light bounces for the first time.
struct Works {
    /// Whether it may use what the card has for rays.
    units: bool,
    grids: Grids,
    before: Before,
    pool: Pool,
    trace_layout: wgpu::BindGroupLayout,
    keep_layout: wgpu::BindGroupLayout,
    near_layout: wgpu::BindGroupLayout,
    late_layouts: [wgpu::BindGroupLayout; 2],
    pipelines: Option<Pipelines>,
    making: Option<JoinHandle<Pipelines>>,
    /// For pictures that stand alone, and for those that add up.
    seen: [Option<Seen>; 2],
    /// One of them on its way, and which.
    seeing: Option<(usize, JoinHandle<Seen>)>,
    /// Which of them this frame needs.
    adds: bool,
    hunt: wgpu::Buffer,
    top: wgpu::Buffer,
    things: wgpu::Buffer,
    lamps: wgpu::Buffer,
    turns: wgpu::Buffer,
    found: wgpu::Buffer,
    /// What is bright in the sky, and what stands for it where that makes no difference.
    sky: Option<wgpu::TextureView>,
    no_sky: wgpu::TextureView,
    trace_from: Option<wgpu::BindGroup>,
    keep_from: Option<wgpu::BindGroup>,
    spacings: wgpu::Buffer,
    known: [wgpu::Buffer; 3],
    /// Turns that send rays in this frame, and all.
    now: [u32; 2],
    outlooks: Option<outlook::Works>,
    /// Rays for each pixel of what is smooth. There are none without outlooks, as rougher things have those.
    glances: Option<glance::Works>,
    /// The tree of things as the card has it, and of what is in it the number of the thing and a branch of its
    /// own tree.
    boxes: Vec<Quad>,
    held: Vec<(usize, u32)>,
}

/// What the card reads to go through a list with nothing in it: groups, one, one, and for some how many there are.
const NOBODY: [u32; 4] = [0, 1, 1, 0];

/// What the scene pass reads of the light on what it shows.
pub(super) struct Nearby {
    /// The light, where it comes from and what of it the sky gives. Then for each channel what arrives of the light of the lamp that leads
    /// it, and which one that is, and at last how open places are to the light around, without what is known from the
    /// light itself. There are two of each, and frames take turns.
    pub views: [[wgpu::TextureView; 6]; 2],
    from: [wgpu::BindGroup; 2],
    /// The pixels that found nothing to keep: how many there are and which, and then how many groups that makes.
    late: [wgpu::Buffer; 2],
    /// Both for those that make the list. What goes through it may not bind the second, from which it is started.
    lists: [wgpu::BindGroup; 2],
    size: [u32; 2],
    numbers: wgpu::Buffer,
    turn: u32,
    /// Whether this frame finds each pixel and not every second one.
    whole: bool,
    /// The eye and the lamps of the last frame, of which so many can lead.
    then: Option<(View, Vec<PackedLight>, usize)>,
}

/// As in nearby.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Past {
    before: [f32; 16],
    turn: u32,
    pad: [u32; 3],
    names: [u8; 256],
}

/// Lamps get brighter or darker by this share of the brightest from one frame to the next before every pixel is found
/// anew, so that nobody sees them in one half of the pixels first.
const SUDDEN: f32 = 0.05;

/// For each name of a lamp that can lead in the last frame the one that it has now. `None` when lamps have changed so
/// much that nothing should be kept.
fn renamed(old: (&[PackedLight], usize), new: (&[PackedLight], usize)) -> Option<[u8; 256]> {
    let brightest = new.0.iter().chain(old.0).map(PackedLight::bright);
    let sudden = SUDDEN * brightest.fold(0.0, f32::max);
    let find = |lamp: &PackedLight, among: &[PackedLight]| among.iter().position(|l| l.is(lamp));
    let mut names = [0; 256];
    for (at, lamp) in old.0.iter().enumerate() {
        let now = find(lamp, new.0);
        let bright = now.map_or(0.0, |now| new.0[now].bright());
        if (bright - lamp.bright()).abs() > sudden {
            return None;
        }
        if let Some(now) = now.filter(|now| at < old.1 && *now < new.1) {
            names[at + 1] = now as u8 + 1;
        }
    }
    let fresh = |lamp: &PackedLight| lamp.bright() > sudden && find(lamp, old.0).is_none();
    (!new.0.iter().any(fresh)).then_some(names)
}

impl Nearby {
    /// Nothing that was found is of use, and the next frame finds each pixel.
    pub(super) fn forget(&mut self) {
        self.then = None;
    }

    /// Whether this frame finds only every second pixel.
    pub(super) const fn keeps(&self) -> bool {
        !self.whole
    }

    /// Goes on to the next frame and says which of the two sets of pictures it fills. `lamps` are those of things that
    /// glow, of which the first `leading` can lead.
    pub(super) fn turn(
        &mut self,
        ctx: &GpuContext,
        view: &View,
        lamps: &[PackedLight],
        leading: usize,
    ) -> usize {
        self.turn = self.turn.wrapping_add(1);
        let then = self.then.replace((*view, lamps.to_vec(), leading));
        let past = then.and_then(|(last, old, led)| {
            let before = seen_from(&last, view)?;
            Some((before, renamed((&old, led), (lamps, leading))?))
        });
        // Without lamps the light is found almost as fast as what was found is looked up.
        self.whole = past.is_none() || lamps.is_empty();
        let (before, names) = past.unwrap_or(([0.0; 16], [0; 256]));
        let past = Past {
            before,
            turn: self.turn,
            pad: [0; 3],
            names,
        };
        ctx.queue.write_buffer(&self.numbers, 0, bytes_of(&past));
        (self.turn & 1) as usize
    }
}

pub(super) struct Bounce {
    works: Option<Works>,
    pictures: [wgpu::Texture; 4],
    pub views: [wgpu::TextureView; 4],
    pub outlooks: outlook::Pictures,
}

fn pictures(device: &wgpu::Device, whole: bool) -> [wgpu::Texture; 4] {
    let make = |label, side| {
        // Below how probes lean is what they make of the whole sky, see keep.wgsl.
        let more = if side == 1 { LIGHT.0 } else { 0 };
        let (across, down) = if whole {
            (
                (CELLS[0] * CELLS[1]) as u32 * side,
                CELLS[2] as u32 * side + more,
            )
        } else {
            (1, 1)
        };
        device.create_texture(&wgpu::TextureDescriptor {
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
            ..texture(label, extent(across, down, GRIDS as u32), HDR, 1)
        })
    };
    [
        make("bounced light", LIGHT.0),
        make("reach of probes", REACH.0),
        make("lean of light", 1),
        make("sight of probes", REACH.0),
    ]
}

fn viewed(pictures: &[wgpu::Texture; 4]) -> [wgpu::TextureView; 4] {
    std::array::from_fn(|i| {
        pictures[i].create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        })
    })
}

impl Bounce {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let pictures = pictures(device, false);
        Self {
            works: None,
            views: viewed(&pictures),
            pictures,
            outlooks: outlook::Pictures::new(device, false),
        }
    }

    /// Makes what light needs to bounce, and to be seen in smooth surfaces if they are `mirrored`. True when there
    /// is something new to bind. Where pictures `add` up each looks for less. `waits` for shaders that are not ready.
    pub(super) fn begin(
        &mut self,
        ctx: &Arc<GpuContext>,
        frame: &wgpu::BindGroupLayout,
        [mirrored, units, adds, waits]: [bool; 4],
    ) -> bool {
        if self
            .works
            .as_ref()
            .is_some_and(|works| works.units != units)
        {
            self.end(&ctx.device);
        }
        let is_new = self.works.is_none();
        if is_new {
            self.pictures = pictures(&ctx.device, true);
            self.views = viewed(&self.pictures);
        }
        let works = self
            .works
            .get_or_insert_with(|| Works::new(ctx, frame, units));
        works.see(ctx, frame, adds, waits);
        let mirrored = mirrored && outlook::Pictures::fit(ctx);
        if mirrored == self.outlooks.is_whole {
            return is_new;
        }
        self.outlooks = outlook::Pictures::new(&ctx.device, mirrored);
        works.grids.outlooks = Outlooks::new();
        let (hunter, rays) = (works.hunter(), &works.trace_layout);
        works.outlooks =
            mirrored.then(|| outlook::Works::new(ctx, [frame, rays], hunter, &self.outlooks));
        works.glances = mirrored.then(|| glance::Works::new(ctx, [frame, rays], hunter));
        // With what it is to bind.
        works.trace_from = None;
        true
    }

    /// Forgets everything, as nobody has looked after it.
    pub(super) fn end(&mut self, device: &wgpu::Device) -> bool {
        if self.works.take().is_none() {
            return false;
        }
        self.pictures = pictures(device, false);
        self.views = viewed(&self.pictures);
        self.outlooks = outlook::Pictures::new(device, false);
        true
    }

    /// Decides what this frame finds out. `waits` for shaders that are not ready.
    pub(super) fn prepare(&mut self, ctx: &GpuContext, setting: Setting, waits: bool) -> Rule {
        let views = (&self.views, &self.outlooks);
        self.works.as_mut().map_or_else(Rule::default, |works| {
            works.prepare(ctx, setting, waits, views)
        })
    }

    /// How many groups of rays the next frame sends.
    pub(super) fn groups(&self) -> u32 {
        self.works.as_ref().map_or(0, |works| {
            let looks = works.outlooks.as_ref().map_or(0, outlook::Works::groups);
            works.now[0] + looks
        })
    }

    pub(super) fn run(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        frame: &wgpu::BindGroup,
        stamps: Stamps,
    ) {
        if let Some(works) = &mut self.works {
            works.run(encoder, frame, stamps, &self.outlooks);
        }
    }

    /// Room for the light at what the picture shows, for one pixel in four.
    pub(super) fn nearby(
        &self,
        device: &wgpu::Device,
        size: wgpu::Extent3d,
        [distance, open]: [&wgpu::TextureView; 2],
        figures: &wgpu::Buffer,
    ) -> Option<Nearby> {
        let works = self.works.as_ref()?;
        let layout = &works.near_layout;
        let kinds = [
            ("light nearby", HDR),
            ("lean nearby", HDR),
            ("part of the sky nearby", HDR),
            ("lamps nearby", OPEN),
            ("names of lamps nearby", OPEN),
            ("corners and gaps nearby", OCCLUSION),
        ];
        let views = [(); 2].map(|()| {
            kinds.map(|(label, format)| {
                let picture = device.create_texture(&wgpu::TextureDescriptor {
                    usage: wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::STORAGE_BINDING
                        | wgpu::TextureUsages::COPY_DST,
                    ..texture(label, size, format, 1)
                });
                picture.create_view(&Default::default())
            })
        });
        let numbers = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("light nearby, the last"),
            size: size_of::<Past>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let from = [0, 1].map(|now: usize| {
            use wgpu::BindingResource::TextureView;
            let [light, lean, part, arrives, names, shade] = views[now].each_ref().map(TextureView);
            let [old @ .., old_shade] = views[1 - now].each_ref().map(TextureView);
            let [distance, open] = [distance, open].map(TextureView);
            let figures = figures.as_entire_binding();
            let mut all = vec![distance, light, lean, open, figures, part, arrives, names];
            all.extend(old);
            all.extend([numbers.as_entire_binding(), shade, old_shade]);
            bind(device, "light nearby", layout, &all)
        });
        // Half of all pixels, as many as look for something to keep.
        let pixels = u64::from(size.width.div_ceil(2)) * u64::from(size.height);
        let pixels = storage(device, "pixels that found nothing", 4 + 4 * pixels);
        let order = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("order of those"),
            size: size_of_val(&NOBODY) as u64,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::INDIRECT
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let late = [pixels, order];
        let lists = [0, 1].map(|i: usize| {
            let bound = [&late[0], &late[1]].map(wgpu::Buffer::as_entire_binding);
            bind(
                device,
                "late pixels",
                &works.late_layouts[i],
                &bound[..2 - i],
            )
        });
        Some(Nearby {
            from,
            late,
            lists,
            size: [size.width, size.height],
            views,
            numbers,
            turn: 0,
            whole: true,
            then: None,
        })
    }

    /// Room for what smooth surfaces mirror, for one pixel in four.
    pub(super) fn glances(&self, device: &wgpu::Device, size: wgpu::Extent3d) -> Option<Glances> {
        let works = self.works.as_ref()?.glances.as_ref()?;
        Some(works.room(device, size))
    }

    /// Whether everything is there that finds it. `waits` for shaders that are not ready.
    pub(super) fn can_glance(&mut self, waits: bool) -> bool {
        self.works.as_mut().is_some_and(|works| {
            let ready = works.trace_from.is_some();
            ready && (works.glances.as_mut()).is_some_and(|glances| glances.is_ready(waits))
        })
    }

    /// Finds what the surfaces mirror that are in `glances`. The depth of the picture must be there.
    pub(super) fn glance(
        &self,
        ctx: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        frame: &wgpu::BindGroup,
        glances: &Glances,
        stamps: Stamps,
    ) {
        let Some(works) = &self.works else { return };
        if let (Some(all), Some(rays)) = (&works.glances, &works.trace_from) {
            let looks = (&works.pool.skins, &works.pool.swatches.view);
            all.run(ctx, encoder, (frame, rays), glances, looks, stamps);
        }
    }

    /// Fills that. The distances must be there, and how open places are to the light around if anybody asks.
    pub(super) fn gather(
        &self,
        ctx: &GpuContext,
        encoder: &mut wgpu::CommandEncoder,
        frame: &wgpu::BindGroup,
        nearby: &Nearby,
        stamps: Stamps,
    ) {
        let works = self.works.as_ref();
        let Some(pipelines) = works.and_then(Works::seen) else {
            return;
        };
        if !nearby.whole {
            let [pixels, order] = &nearby.late;
            ctx.queue.write_buffer(pixels, 0, bytes_of(&NOBODY[0]));
            ctx.queue.write_buffer(order, 0, bytes_of(&NOBODY));
        }
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("bounced light nearby"),
            timestamp_writes: stamps.compute(Part::Bounced),
        });
        pass.set_bind_group(0, frame, &[]);
        pass.set_bind_group(1, &nearby.from[(nearby.turn & 1) as usize], &[]);
        let [width, height] = nearby.size;
        let down = height.div_ceil(8);
        if nearby.whole {
            pass.set_pipeline(&pipelines.nearby);
            pass.dispatch_workgroups(width.div_ceil(8), down, 1);
            return;
        }
        pass.set_pipeline(&pipelines.half);
        pass.set_bind_group(2, &nearby.lists[0], &[]);
        pass.dispatch_workgroups(width.div_ceil(16), down, 1);
        pass.set_pipeline(&pipelines.late);
        pass.set_bind_group(2, &nearby.lists[1], &[]);
        pass.dispatch_workgroups_indirect(&nearby.late[1], 0);
    }
}

impl Works {
    fn new(ctx: &Arc<GpuContext>, frame: &wgpu::BindGroupLayout, units: bool) -> Self {
        let device = &ctx.device;
        let own = units.then(|| Units::new(ctx)).flatten();
        let hunter = Hunter::of(own.is_some());
        let buffer = |ty| wgpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let uniform = buffer(wgpu::BufferBindingType::Uniform);
        let read = buffer(wgpu::BufferBindingType::Storage { read_only: true });
        let write = buffer(wgpu::BufferBindingType::Storage { read_only: false });
        let shown = wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format: HDR,
            view_dimension: wgpu::TextureViewDimension::D2Array,
        };
        let compute = wgpu::ShaderStages::COMPUTE;
        let boxes = match hunter {
            Hunter::Boxes => read,
            Hunter::Units => wgpu::BindingType::AccelerationStructure {
                vertex_return: false,
            },
        };
        let plain = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let trace = [uniform, boxes, read, read, read, read, read, write, plain];
        let trace_layout = layout(device, "rays", compute, &trace);
        let keep = [
            uniform, read, read, write, write, shown, shown, shown, write, shown,
        ];
        let keep_layout = layout(device, "probes", compute, &keep);
        let flat = wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format: HDR,
            view_dimension: wgpu::TextureViewDimension::D2,
        };
        let shadows = wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format: OPEN,
            view_dimension: wgpu::TextureViewDimension::D2,
        };
        let near = [
            plain, flat, flat, plain, uniform, flat, shadows, shadows, plain, plain, plain, plain,
            plain, uniform, flat, plain,
        ];
        let near_layout = layout(device, "light nearby", compute, &near);
        let late_layouts = [2, 1].map(|n| layout(device, "late pixels", compute, &[write; 2][..n]));
        let making = {
            let (ctx, frame) = (ctx.clone(), frame.clone());
            let (trace_layout, keep_layout) = (trace_layout.clone(), keep_layout.clone());
            let work = move || {
                let device = &ctx.device;
                let trace = || {
                    let module = ray_module(device, hunter, "trace");
                    pipeline(device, &module, "cs_trace", &[&frame, &trace_layout])
                };
                let keep = || {
                    let module = module(device, Sampling::Four, "keep");
                    pipeline(device, &module, "cs_keep", &[&keep_layout])
                };
                let (trace, keep) = threads::Pool::shared().join(trace, keep);
                Pipelines { trace, keep }
            };
            threads::spawn_beside("bounced light", work).expect("a thread for shaders")
        };
        let known = |label, side: u32, each: u64| {
            let texels = u64::from(side * side) * (PROBES * GRIDS) as u64;
            storage(device, label, texels * each)
        };
        let spacings = [SPACING[0], SPACING[1], SPACING[2], 0.0];
        Self {
            units,
            grids: Grids::new(),
            before: Before::default(),
            pool: Pool::new(ctx, own),
            trace_layout,
            keep_layout,
            near_layout,
            late_layouts,
            pipelines: None,
            making: Some(making),
            seen: [None, None],
            seeing: None,
            adds: false,
            hunt: uniform_of(ctx, &[0; 4]),
            top: storage(device, "tree of things", 0),
            things: storage(device, "things", 0),
            lamps: storage(
                device,
                "lamps for rays",
                (LAMPS * size_of::<PackedLight>()) as u64,
            ),
            turns: storage(device, "turns", (PROBES * GRIDS * size_of::<Turn>()) as u64),
            found: storage(device, "ends of rays", 0),
            sky: None,
            no_sky: device
                .create_texture(&texture("no sky", extent(1, 1, 1), HDR, 1))
                .create_view(&Default::default()),
            trace_from: None,
            keep_from: None,
            spacings: uniform_of(ctx, &spacings.map(f32::to_bits)),
            known: [
                known("light that probes know", LIGHT.1, 8),
                known("reach that probes know", REACH.1, 8),
                known("sight that probes know", REACH.1, 8),
            ],
            now: [0; 2],
            outlooks: None,
            glances: None,
            boxes: Vec::new(),
            held: Vec::new(),
        }
    }

    const fn hunter(&self) -> Hunter {
        Hunter::of(self.pool.units.is_some())
    }

    fn is_ready(&mut self, waits: bool) -> bool {
        if self
            .making
            .as_ref()
            .is_some_and(|m| waits || m.is_finished())
            && let Some(making) = self.making.take()
        {
            // A panic in there is a mistake in a shader, which the device has reported already.
            self.pipelines = making.join().ok();
        }
        self.pipelines.is_some()
    }

    /// Makes ready what finds the light on what the picture shows. Until that is there the other kind will do, which shows
    /// the same in more looks or with some noise.
    fn see(
        &mut self,
        ctx: &Arc<GpuContext>,
        frame: &wgpu::BindGroupLayout,
        adds: bool,
        waits: bool,
    ) {
        self.adds = adds;
        let wanted = usize::from(adds);
        loop {
            if let Some((kind, making)) = self
                .seeing
                .take_if(|(_, making)| waits || making.is_finished())
            {
                // A panic in there is a mistake in a shader, which the device has reported already.
                self.seen[kind] = making.join().ok();
                if kind == wanted {
                    break;
                }
            }
            if self.seen[wanted].is_some() || self.seeing.is_some() {
                break;
            }
            let (ctx, frame) = (ctx.clone(), frame.clone());
            let (near, late) = (self.near_layout.clone(), self.late_layouts.clone());
            let work = move || {
                let module = module(&ctx.device, Sampling::Four, "nearby");
                let pipeline = |entry, groups: &[&wgpu::BindGroupLayout]| {
                    let switches = [("adds_up", wanted as f64)];
                    pipeline_with(&ctx.device, &module, entry, groups, &switches)
                };
                let pool = threads::Pool::shared();
                let (nearby, (half, late)) = pool.join(
                    || pipeline("cs_nearby", &[&frame, &near]),
                    || {
                        pool.join(
                            || pipeline("cs_half", &[&frame, &near, &late[0]]),
                            || pipeline("cs_late", &[&frame, &near, &late[1]]),
                        )
                    },
                );
                Seen { nearby, half, late }
            };
            let making = threads::spawn_beside("light nearby", work).expect("a thread for shaders");
            self.seeing = Some((wanted, making));
            if !waits {
                break;
            }
        }
    }

    fn seen(&self) -> Option<&Seen> {
        let wanted = usize::from(self.adds);
        self.seen[wanted]
            .as_ref()
            .or(self.seen[1 - wanted].as_ref())
    }

    fn prepare(
        &mut self,
        ctx: &GpuContext,
        setting: Setting,
        waits: bool,
        (views, outlooks): (&[wgpu::TextureView; 4], &outlook::Pictures),
    ) -> Rule {
        self.now = [0; 2];
        if !self.is_ready(waits) || self.seen().is_none() {
            return Rule::default();
        }
        let Setting {
            eye,
            seen,
            environment,
            sky,
            lights,
            glows,
            things,
            boxes,
            turns: most,
            outlooks: least,
        } = setting;
        let grids = &mut self.grids;
        grids.follow(eye);

        let part = profiler::open!("bounce: what is near");
        // What rays may meet, from the nearest on.
        let far = SPACING[GRIDS - 1] * CELLS[0] as f32;
        let is_met = |away: f32, span: &Span| {
            let size = sub(span[1], span[0]);
            away < far || (away < SKY && dot(size, size) > (WIDE * away).powi(2))
        };
        // How far away each is, and below that which it is.
        let look = |(first, things): (usize, &[Placed])| -> Vec<(u64, Span)> {
            let all = (first as u64..).zip(things).filter_map(|(at, thing)| {
                let span = thing.shape.span(&thing.transform);
                let gap: Vec3 = std::array::from_fn(|k| {
                    (span[0][k] - eye[k]).max(eye[k] - span[1][k]).max(0.0)
                });
                let away = dot(gap, gap).sqrt();
                is_met(away, &span).then_some((rank(away) | at, span))
            });
            all.collect()
        };
        let shares = things.chunks(SHARE).enumerate();
        let shares = shares.map(|(i, some)| (i * SHARE, some)).collect();
        let mut near = threads::Pool::shared().map(shares, look).concat();
        near.sort_unstable_by_key(|(key, _)| *key);
        let mut unmet = near.len().saturating_sub(THINGS);
        near.truncate(THINGS);
        let placed: Vec<Placed> = near
            .iter()
            .map(|(key, _)| things[*key as u32 as usize])
            .collect();
        self.pool.tidy();
        // Before there are new ones, which the card builds later in this frame.
        let mut renewed = self.pool.shrink(&ctx.queue);
        renewed |= self.pool.fill(ctx, &placed);
        let mut from = Vec::with_capacity(near.len());
        let mut solid = Vec::with_capacity(near.len());
        let mut rows = Vec::with_capacity(near.len());
        let mut trees = Vec::with_capacity(near.len());
        for ((_, span), thing) in near.iter().zip(&placed) {
            let kept = self.pool.kept.get(&name_of(thing.shape));
            unmet += usize::from(kept.is_none());
            let (Some(kept), Some(back)) = (kept, back(&thing.transform)) else {
                continue;
            };
            from.push(kept.from);
            if let Some(built) = &kept.built {
                trees.push((built.clone(), kept.from[1], thing.transform));
            }
            solid.push((&**thing.shape, &thing.transform, *span));
            rows.push(Thing {
                rows: back,
                tint: thing.tint,
                root: name_of(thing.shape) as u32,
                glow: if thing.has_lamps {
                    [0.0; 3]
                } else {
                    thing.glow
                },
                lamps: if thing.has_lamps {
                    shape::pack_light(thing.glow)
                } else {
                    0
                },
            });
        }
        let names: Vec<([u32; 20], Span)> = (rows.iter())
            .map(|thing| bytemuck::cast(*thing))
            .zip(solid.iter().map(|(.., span)| *span))
            .collect();

        part.end();
        let part = profiler::open!("bounce: lamps");
        // Lamps whose light gets to the grids, those first that give the most of it near the eye. A swarm of
        // sparks must not take the place of what lights a room.
        let gap = |light: &PointLight| {
            let away = sub(light.position, eye);
            dot(away, away).sqrt() - light.range
        };
        let gives = |light: &PointLight| {
            let bright = light.color.into_iter().fold(0.0, f32::max);
            bright / (1.0 + gap(light).max(0.0) / SPACING[0]).powi(2)
        };
        let mut lamps: Vec<PointLight> = Vec::new();
        let mut no_room = Vec::new();
        let mut placed = 0;
        for some in [lights, glows] {
            let first = lamps.len();
            placed = first;
            let shining =
                |l: &&PointLight| l.range > 0.0 && l.color.iter().any(|c| *c > 0.0) && gap(l) < far;
            lamps.extend(some.iter().filter(shining));
            lamps[first..].sort_by_cached_key(|lamp| std::cmp::Reverse(rank(gives(lamp))));
            no_room.extend(lamps.drain(LAMPS.min(lamps.len())..));
        }
        // Rays do not look whether something is in the way of what glows on all sides. There are many such
        // lamps at night, and to look took 4 ms more on a small card.
        for glowing in &mut lamps[placed..] {
            glowing.shadow &= glowing.panel.is_some();
        }
        let packed: Vec<PackedLight> = lamps
            .iter()
            .map(|l| pack(l, l.shadow.then_some((0, 0.0))))
            .collect();

        part.end();
        let around = |(center, half): (Vec3, Vec3)| {
            [
                sub(center, half),
                std::array::from_fn(|k| center[k] + half[k]),
            ]
        };
        let same = self.before.things == names;
        let hunt = [rows.len() as u32, packed.len() as u32, 0, 0];
        let lamps = [lamps, no_room];
        let before = &mut self.before;
        let probes = || {
            let part = profiler::open!("bounce: marks");
            grids.mark(&boxes.into_iter().map(around).collect::<Vec<_>>());
            part.end();
            let part = profiler::open!("bounce: changes");
            before.compare(grids, environment, lamps, names);
            part.end();
            profiler::zone!("bounce: turns");
            match grids.fades.take() {
                // Rays would bring back what is left of the light before.
                Some(part) => (grids.faded(part), 0),
                None => grids.turns(most, seen),
            }
        };
        // The units of the card know each thing as one. Then the tree is only for the few rays of the processor,
        // which are quicker in whole things than all their branches are found.
        let more = if self.pool.units.is_some() {
            0
        } else {
            BRANCHES
        };
        let tree = || {
            profiler::zone!("bounce: tree");
            (!same || renewed).then(|| {
                let all = branches(&solid, more);
                let spans: Vec<Span> = all.iter().map(|(.., span)| *span).collect();
                let (quads, order) = grow(&spans, 1, DEEPEST[1]);
                (all, quads, order)
            })
        };
        let ((turns, sending), grown) = threads::Pool::shared().join(probes, tree);
        self.now = [sending as u32, turns.len() as u32];

        let part = profiler::open!("bounce: to the card");
        let device = &ctx.device;
        let write = |buffer: &mut wgpu::Buffer, label, bytes: &[u8]| {
            let grown = buffer.size() < bytes.len() as u64;
            if grown {
                *buffer = storage(device, label, (bytes.len() as u64).next_power_of_two());
            }
            ctx.queue.write_buffer(buffer, 0, bytes);
            grown
        };
        if let Some((all, quads, order)) = grown {
            self.held.clear();
            let held = order.iter().map(|i| {
                let (thing, inside, _) = all[*i as usize];
                (thing, inside)
            });
            self.held.extend(held);
            let sorted: Vec<Thing> = if let Some(units) = &mut self.pool.units {
                // They know the triangles of a thing only.
                let trees = trees
                    .iter()
                    .map(|(built, first, rows)| (built, *first, rows));
                renewed |= units.place(device, trees);
                (rows.iter().zip(&from))
                    .map(|(thing, from)| Thing {
                        root: from[1],
                        ..*thing
                    })
                    .collect()
            } else {
                renewed |= write(&mut self.top, "tree of things", cast_slice(&quads));
                (self.held.iter())
                    .map(|&(thing, inside)| Thing {
                        root: inside_after(inside, from[thing]),
                        ..rows[thing]
                    })
                    .collect()
            };
            renewed |= write(&mut self.things, "things", cast_slice(&sorted));
            self.boxes = quads;
        }
        ctx.queue.write_buffer(&self.hunt, 0, bytes_of(&hunt));
        ctx.queue.write_buffer(&self.lamps, 0, cast_slice(&packed));
        ctx.queue.write_buffer(&self.turns, 0, cast_slice(&turns));
        let ends = sending as u64 * FOUND * 16;
        if self.found.size() < ends {
            self.found = storage(device, "ends of rays", ends.next_power_of_two());
            renewed = true;
        }
        if self.sky.as_ref() != sky {
            self.sky = sky.cloned();
            renewed = true;
        }
        if renewed || self.trace_from.is_none() {
            let rays = |turns: &wgpu::Buffer, found: &wgpu::Buffer| {
                let units = self.pool.units.as_ref().map(Units::binding);
                let buffers = [
                    &self.pool.triangles,
                    &self.top,
                    &self.things,
                    &self.lamps,
                    turns,
                    found,
                ];
                let boxes = units.unwrap_or_else(|| self.pool.quads.as_entire_binding());
                let mut all = vec![self.hunt.as_entire_binding(), boxes];
                all.extend(buffers.map(wgpu::Buffer::as_entire_binding));
                let sky = self.sky.as_ref().unwrap_or(&self.no_sky);
                all.push(wgpu::BindingResource::TextureView(sky));
                bind(device, "rays", &self.trace_layout, &all)
            };
            self.trace_from = Some(rays(&self.turns, &self.found));
            if let Some(works) = &mut self.outlooks {
                works.rays = Some(rays(&works.look, &works.found));
            }
            self.keep_from = Some(bind(
                device,
                "probes",
                &self.keep_layout,
                &[
                    self.spacings.as_entire_binding(),
                    self.turns.as_entire_binding(),
                    self.found.as_entire_binding(),
                    self.known[0].as_entire_binding(),
                    self.known[1].as_entire_binding(),
                    wgpu::BindingResource::TextureView(&views[0]),
                    wgpu::BindingResource::TextureView(&views[1]),
                    wgpu::BindingResource::TextureView(&views[2]),
                    self.known[2].as_entire_binding(),
                    wgpu::BindingResource::TextureView(&views[3]),
                ],
            ));
        }
        part.end();
        profiler::zone!("bounce: outlooks");
        // They take the rays that probes leave, and always some.
        let left = (most.saturating_sub(sending) as u32).max(least);
        let seen = least > 0
            && self.outlooks.as_mut().is_some_and(|works| {
                let outlooks = (&mut self.grids.outlooks, outlooks);
                let scene = sight::Scene {
                    boxes: &self.boxes,
                    held: &self.held,
                    things: &solid,
                    back: &rows,
                };
                let free = |start, dir, limit| scene.free(start, dir, limit);
                works.prepare(ctx, outlooks, (eye, &free), left, waits)
            });
        Rule {
            outlooks: if seen {
                self.grids.outlooks.rule()
            } else {
                Default::default()
            },
            grids: std::array::from_fn(|i| {
                let [x, y, z] = self.grids.lowest[i].map(|v| v as f32 + 0.5);
                [x, y, z, SPACING[i]]
            }),
            bounced: [environment.bounce.max(1e-3), 0.0, 0.0, 0.0],
            left_out: unmet as u32,
        }
    }

    fn run(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        frame: &wgpu::BindGroup,
        stamps: Stamps,
        outlooks: &outlook::Pictures,
    ) {
        if let Some(units) = &mut self.pool.units {
            units.build(encoder);
        }
        let [sending, all] = self.now;
        let (Some(pipelines), Some(trace), Some(keep)) =
            (&self.pipelines, &self.trace_from, &self.keep_from)
        else {
            return;
        };
        let looks = self
            .outlooks
            .as_ref()
            .filter(|works| works.is_busy(sending > 0));
        if all == 0 && looks.is_none() {
            return;
        }
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("bounced light"),
            timestamp_writes: stamps.compute(Part::Bounce),
        });
        if sending > 0 {
            pass.set_pipeline(&pipelines.trace);
            pass.set_bind_group(0, frame, &[]);
            pass.set_bind_group(1, trace, &[]);
            pass.dispatch_workgroups(sending, 1, 1);
        }
        if all > 0 {
            pass.set_pipeline(&pipelines.keep);
            pass.set_bind_group(0, keep, &[]);
            pass.dispatch_workgroups(all, 1, 1);
        }
        if let Some(works) = looks {
            works.run(&mut pass, frame);
            drop(pass);
            works.finish(encoder, outlooks);
        }
    }
}

impl Drop for Works {
    /// The driver must not be at work when the device goes.
    fn drop(&mut self) {
        if let Some(making) = self.making.take() {
            let _ = making.join();
        }
        if let Some((_, making)) = self.seeing.take() {
            let _ = making.join();
        }
    }
}

fn pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    entry: &str,
    groups: &[&wgpu::BindGroupLayout],
) -> wgpu::ComputePipeline {
    pipeline_with(device, module, entry, groups, &[])
}

fn pipeline_with(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    entry: &str,
    groups: &[&wgpu::BindGroupLayout],
    switches: &[(&str, f64)],
) -> wgpu::ComputePipeline {
    let groups: Vec<_> = groups.iter().copied().map(Some).collect();
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(entry),
        bind_group_layouts: &groups,
        immediate_size: 0,
    });
    crate::compute_pipeline(
        device,
        &wgpu::ComputePipelineDescriptor {
            label: Some(entry),
            layout: Some(&layout),
            module,
            entry_point: Some(entry),
            // They write what they read of it, and to clear it takes time.
            compilation_options: wgpu::PipelineCompilationOptions {
                zero_initialize_workgroup_memory: false,
                constants: switches,
            },
            cache: None,
        },
    )
}

fn uniform_of(ctx: &GpuContext, words: &[u32; 4]) -> wgpu::Buffer {
    let buffer = ctx.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("numbers for rays"),
        size: 16,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    ctx.queue.write_buffer(&buffer, 0, bytes_of(words));
    buffer
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A lamp of a radius that says which one it is.
    fn lamp(which: f32, bright: f32, channel: Option<usize>) -> PackedLight {
        let light = PointLight {
            radius: which,
            color: [bright; 3],
            ..PointLight::default()
        };
        let packed = pack(&light, None);
        channel.map_or(packed, |channel| packed.through(channel))
    }

    #[test]
    fn lamps_keep_what_was_found_under_their_new_names_and_sudden_ones_do_not() {
        let [a, b, c] = [0.1, 0.2, 0.3].map(|which| lamp(which, 10.0, Some(1)));
        let old = [a, b, c, lamp(0.4, 10.0, None)];
        // The first cannot lead any more, and the others have changed places.
        let new = [c, b, lamp(0.1, 10.0, None), lamp(0.4, 10.0, None)];
        let names = renamed((&old, 3), (&new, 2));
        // It is another one to the pixels, as their channel had only that.
        assert!(names.is_none());
        let new = [c, b, a, lamp(0.4, 10.0, None)];
        let names = renamed((&old, 3), (&new, 2)).expect("the same lamps");
        assert_eq!(names[..5], [0, 0, 2, 1, 0]);
        // One that comes or goes slowly is no reason to find everything anew, and one that is switched on or off is.
        let with = |bright| [a, b, c, lamp(0.5, bright, Some(2))];
        assert!(renamed((&old[..3], 3), (&with(0.4), 4)).is_some());
        assert!(renamed((&with(0.4), 4), (&old[..3], 3)).is_some());
        assert!(renamed((&old[..3], 3), (&with(5.0), 4)).is_none());
        assert!(renamed((&with(5.0), 4), (&old[..3], 3)).is_none());
        // So is one that flares up.
        assert!(renamed((&with(5.0), 4), (&with(7.0), 4)).is_none());
        // Another channel has another shadow.
        let other = [lamp(0.1, 10.0, Some(2)), b, c];
        assert!(renamed((&old[..3], 3), (&other, 3)).is_none());
    }

    const ROOM: Span = [[-3.0, 0.0, -3.0], [3.0, 3.0, 3.0]];

    fn settled(grids: &mut Grids, eye: Vec3, frames: usize) -> Vec<(Vec<Turn>, usize)> {
        (0..frames)
            .map(|_| {
                grids.follow(eye);
                grids.mark(&[ROOM]);
                grids.turns(100, &|_, _| true)
            })
            .collect()
    }

    #[test]
    fn probes_near_things_have_turns_until_they_know_enough() {
        let mut grids = Grids::new();
        let frames = settled(&mut grids, [0.0, 1.5, 0.0], 10_000);
        // The first turns are for those that know nothing, and nobody else has any.
        let near = |t: &Turn| {
            (0..3).all(|k| {
                let at = (t.cell[k] as f32 + 0.5) * SPACING[t.grid as usize];
                let room = 1.4 * SPACING[t.grid as usize];
                at > ROOM[0][k] - room && at < ROOM[1][k] + room
            })
        };
        for (turns, sending) in &frames {
            assert_eq!(turns.len(), *sending);
            assert!(*sending <= 500 && turns.iter().all(near));
        }
        assert!(frames[0].0.iter().all(|t| t.weight == 1.0));
        let count = grids.marks.iter().flatten().map(|row| row.count_ones());
        let count = count.sum::<u32>() as usize;
        let turns: usize = frames.iter().map(|(_, sending)| sending).sum();
        assert_eq!(turns, count * usize::from(STEADY));
        // They learn at full speed, and once all know most of it few have a turn.
        let learns =
            |(turns, _): &(Vec<Turn>, usize)| turns.iter().any(|t| t.weight > weight(CALM, false));
        let busy = frames.iter().rposition(learns).unwrap() + 1;
        assert!(busy * 100 < count * usize::from(CALM) * 3 / 2, "{busy}");
        assert!(
            frames[busy..]
                .iter()
                .all(|(_, sending)| *sending <= 100 / 4)
        );
        assert_eq!(frames.last().map(|(turns, _)| turns.len()), Some(0));

        // A lamp at one end makes those around it learn again.
        grids.unsettle([[1.0, 0.0, 1.0], [3.0, 3.0, 3.0]], FEW);
        let again = &settled(&mut grids, [0.0, 1.5, 0.0], 1)[0];
        assert!(!again.0.is_empty() && again.0.iter().all(|t| t.weight == weight(FEW, true)));
        assert!(again.0.iter().all(|t| t.cell[0] >= 0));

        // Something that moves all the time does not keep all turns busy, and all near it still have theirs.
        settled(&mut grids, [0.0, 1.5, 0.0], 3000);
        let mut told = HashSet::new();
        for i in 0..300 {
            grids.unsettle([[-4.0, 0.0, -4.0], [4.0, 3.0, 4.0]], SOME);
            let turns = settled(&mut grids, [0.0, 1.5, 0.0], 1).remove(0).0;
            assert!(i < 20 || turns.len() <= 50, "{i}: {}", turns.len());
            told.extend(turns.iter().map(|t| (t.grid, t.cell)));
        }
        let near = grids
            .known
            .iter()
            .filter(|k| k.rounds <= SOME + 1 && k.cell != NOWHERE);
        assert!(
            near.count() > 50
                && grids.known.iter().all(|k| k.rounds > SOME
                    || k.cell == NOWHERE
                    || told.iter().any(|(_, cell)| *cell == k.cell))
        );
    }

    #[test]
    fn a_flame_flickers_without_end_and_one_that_dies_down_is_noticed() {
        let mut grids = Grids::new();
        let mut before = Before::default();
        settled(&mut grids, [0.0, 1.5, 0.0], 2000);
        let mut shine = |grids: &mut Grids, power: f32| {
            let light = PointLight {
                position: [0.0, 1.0, 0.0],
                color: [power, 0.5 * power, 0.1 * power],
                range: 6.0 + power,
                ..PointLight::default()
            };
            let lights = if power > 0.0 { vec![light] } else { Vec::new() };
            let learned = before.learned.clone();
            before.compare(
                grids,
                &Environment::default(),
                [lights, Vec::new()],
                Vec::new(),
            );
            let least = grids.known.iter().filter(|k| k.cell != NOWHERE);
            let least = least.map(|k| k.rounds).min().unwrap();
            settled(grids, [0.0, 1.5, 0.0], 4);
            (least, before.learned != learned)
        };
        shine(&mut grids, 4.0);
        settled(&mut grids, [0.0, 1.5, 0.0], 1500);
        for i in 1..50 {
            let power = 4.0 + 0.3 * (i as f32).sin();
            assert_eq!(shine(&mut grids, power), (MOST, false), "{power}");
        }
        // No step is large, and the light goes all the same.
        let steps = (0..100).map(|i| shine(&mut grids, 4.0 * 0.97_f32.powi(i)));
        let noticed: Vec<u16> = steps
            .filter(|(_, anew)| *anew)
            .map(|(least, _)| least)
            .collect();
        assert!((8..20).contains(&noticed.len()), "{}", noticed.len());
        assert!(noticed.iter().all(|least| *least <= FEW));
        assert_eq!(shine(&mut grids, 0.0), (FEW, true));
    }

    #[test]
    fn probes_come_to_rest_next_to_flashes_and_among_too_many_lamps() {
        let lamp = |x: f32, power: f32| PointLight {
            position: [x, 1.0, 0.0],
            color: [power; 3],
            range: 6.0,
            ..PointLight::default()
        };
        let mut grids = Grids::new();
        let mut before = Before::default();
        let environment = Environment::default();
        settled(&mut grids, [0.0, 1.5, 0.0], 2000);
        // One frame with these lamps. How many rounds the probes are left with.
        let mut step = |lights: &[PointLight], left_out: &[PointLight]| {
            grids.follow([0.0, 1.5, 0.0]);
            for known in &mut grids.known {
                known.rounds = STEADY;
            }
            let lamps = [lights.to_vec(), left_out.to_vec()];
            before.compare(&mut grids, &environment, lamps, Vec::new());
            grids.known.iter().map(|k| k.rounds).min().unwrap()
        };
        let room = lamp(-1.0, 1.0);
        assert_eq!(step(&[room], &[]), FEW);
        assert_eq!(step(&[room], &[]), STEADY);
        // A gun that fires at something that moves. The first shots are new, and the others are not.
        let shots: Vec<u16> = (0..60)
            .map(|frame: i32| {
                let shot = lamp(0.02 * frame as f32, 8.0);
                match frame % 6 {
                    0 | 1 => step(&[room, shot], &[]),
                    _ => step(&[room], &[]),
                }
            })
            .collect();
        assert_eq!([shots[0], shots[2], shots[6]], [FEW, FEW, MOST]);
        assert!(shots[3..].iter().all(|rounds| *rounds >= MOST));
        // When it has stopped they learn once more what is left.
        let after: Vec<u16> = (0..200).map(|_| step(&[room], &[])).collect();
        assert_eq!(after.iter().filter(|rounds| **rounds == FEW).count(), 1);
        assert_eq!(
            after.iter().filter(|rounds| **rounds == STEADY).count(),
            199
        );
        // The next one is new again.
        assert_eq!(step(&[room, lamp(1.0, 8.0)], &[]), FEW);
        assert_eq!(step(&[room], &[]), FEW);

        // A spark takes the place of a lamp for a while, which goes on shining.
        let (far, spark) = (lamp(3.0, 8.0), lamp(-2.0, 0.01));
        assert_eq!(step(&[room, far], &[]), FEW);
        assert_eq!(step(&[room, spark], &[far]), MOST);
        assert_eq!(step(&[room, far], &[]), MOST);
        // Now it really goes out.
        assert_eq!(step(&[room], &[]), FEW);
    }

    #[test]
    fn small_changes_among_lamps_are_little_until_there_are_many() {
        let lamp = |x: f32, power: f32| PointLight {
            position: [x, 1.0, 0.0],
            color: [power; 3],
            range: 8.0,
            ..PointLight::default()
        };
        // How many rounds probes are left with when lamps go from one to the other.
        let left = |from: &[PointLight], to: &[PointLight]| {
            let mut grids = Grids::new();
            let mut before = Before::default();
            let environment = Environment::default();
            grids.follow([0.0, 1.5, 0.0]);
            before.compare(
                &mut grids,
                &environment,
                [from.to_vec(), Vec::new()],
                Vec::new(),
            );
            grids.known.fill(Known {
                rounds: STEADY,
                ..UNKNOWN
            });
            before.compare(
                &mut grids,
                &environment,
                [to.to_vec(), Vec::new()],
                Vec::new(),
            );
            let rounds = grids.known.iter().map(|k| k.rounds);
            let least = rounds.clone().min().unwrap();
            (least, rounds.filter(|r| *r == least).count())
        };
        let room = [lamp(-1.0, 10.0), lamp(1.0, 10.0)];
        let with = |light: PointLight| [room[0], room[1], light];
        assert_eq!(left(&room, &room).0, STEADY);
        // A spark flies by, and a flame wanders.
        assert_eq!(left(&room, &with(lamp(0.0, 0.1))).0, MOST);
        assert_eq!(left(&with(lamp(0.0, 0.1)), &room).0, MOST);
        assert_eq!(left(&room, &[lamp(-1.3, 10.0), room[1]]).0, MOST);
        // The same spark is all there is in the dark.
        assert_eq!(left(&[], &[lamp(0.0, 0.1)]).0, FEW);
        assert_eq!(left(&[lamp(0.0, 0.1)], &[]).0, FEW);
        // A lamp is carried away, comes, and goes out.
        assert_eq!(left(&room, &[lamp(-2.5, 10.0), room[1]]).0, FEW);
        assert_eq!(left(&room, &with(lamp(0.0, 10.0))).0, FEW);
        assert_eq!(left(&room, &room[..1]).0, FEW);
        // A torch next to a lamp that reaches far takes nothing from what is known far away.
        let wide = PointLight {
            range: 40.0,
            ..lamp(3.0, 10.0)
        };
        let torch = PointLight {
            range: 2.0,
            ..lamp(3.0, 5.0)
        };
        let near = left(&[wide], &[wide, torch]);
        let all = left(&[], &[wide]);
        assert!(
            near.0 == FEW && all.0 == FEW && 10 * near.1 < all.1,
            "{near:?} of {all:?}"
        );
        // And a spark is nothing to probes that stand far apart.
        let mut grids = Grids::new();
        grids.known.fill(Known {
            rounds: STEADY,
            ..UNKNOWN
        });
        grids.follow([0.0, 1.5, 0.0]);
        grids.relight(&torch, FEW);
        let least = |grid: usize| {
            let of = &grids.known[grid * PROBES..][..PROBES];
            of.iter().map(|k| k.rounds).min().unwrap()
        };
        assert_eq!([0, 1, 2].map(least), [FEW, MOST, MOST]);
        // Ten that each fade a little less than half make a room much darker.
        let ten = |power: f32| -> Vec<PointLight> {
            (0..10).map(|i| lamp(0.1 * i as f32, power)).collect()
        };
        assert_eq!(left(&ten(10.0), &ten(9.0)).0, MOST);
        assert_eq!(left(&ten(10.0), &ten(6.0)).0, FEW);
    }

    #[test]
    fn what_is_in_the_picture_is_known_first() {
        let mut grids = Grids::new();
        for _ in 0..60 {
            grids.follow([0.0, 1.5, 0.0]);
            grids.mark(&[[[-9.0, 0.0, -9.0], [9.0, 3.0, 9.0]]]);
            grids.turns(100, &|at, _| at[0] > 0.0);
        }
        let rounds = |ahead: bool| {
            let known = grids.known[..PROBES].iter();
            let known = known.filter(|k| k.cell != NOWHERE && (k.cell[0] >= 0) == ahead);
            let known: Vec<u16> = known.map(|k| k.rounds).collect();
            f32::from(known.iter().sum::<u16>()) / known.len() as f32
        };
        let (ahead, behind) = (rounds(true), rounds(false));
        // The others still have their share.
        assert!(ahead > 2.0 * behind && behind > 1.0, "{ahead} and {behind}");
    }

    #[test]
    fn a_step_keeps_most_probes_and_a_jump_forgets_them() {
        let mut grids = Grids::new();
        settled(&mut grids, [0.0, 1.5, 0.0], 100);
        let known = grids.known.iter().filter(|k| k.cell != NOWHERE).count();
        let (turns, _) = &settled(&mut grids, [1.3, 1.5, 0.0], 1)[0];
        assert!(turns.iter().all(|t| t.weight < 1.0 && t.weight > 0.0));

        let far = [500.0, 1.5, 0.0];
        let frames = settled(&mut grids, far, 40);
        let gone = frames.iter().flat_map(|(turns, _)| turns);
        // Nothing is there, so all that is left to do is to forget.
        assert!(gone.clone().all(|t| t.weight == 0.0));
        assert_eq!(gone.count(), known);
        assert!(grids.known.iter().all(|k| k.cell == NOWHERE));
    }

    #[test]
    fn long_things_are_divided_where_that_helps_most() {
        let triangle = |x: f32, size: f32| shape::Triangle {
            a: [x, 0.0, 0.0],
            color: u32::MAX,
            b: [x + size, 0.0, 0.0],
            glow: 0,
            c: [x, size, 0.3 * size],
            both: 1,
        };
        let street: Vec<_> = (0..400).map(|i| triangle(i as f32, 1.0)).collect();
        let street = Shape::new(&street).unwrap();
        let pebble = Shape::new(&[triangle(0.0, 0.1)]).unwrap();
        let turned = [
            [0.0, 0.0, 2.0, 5.0],
            [0.0, 2.0, 0.0, 0.0],
            [-2.0, 0.0, 0.0, 0.0],
        ];
        let mut placed = vec![(&street, &turned, street.span(&turned))];
        placed.resize(9, (&pebble, &turned, pebble.span(&turned)));
        assert_eq!(branches(&placed, 0).len(), 9);
        let all = branches(&placed, 30);
        assert_eq!(all.len(), 39);
        // Each triangle is in one of the branches of its thing, which hold no more than they have to.
        let mut held = vec![0; 9];
        for (thing, inside, span) in &all {
            let mut open = vec![*inside];
            while let Some(inside) = open.pop() {
                held[*thing] += inside >> 24;
                if inside >> 24 == 0 {
                    let quad = &placed[*thing].0.quads[inside as usize];
                    open.extend(quad.parts().map(|(inside, _)| inside));
                }
            }
            let long = span[1][2] - span[0][2];
            assert!(long < 2.0 * 400.0 / 8.0, "{long}");
        }
        assert_eq!(held, [400, 1, 1, 1, 1, 1, 1, 1, 1]);
        // Nothing is left to divide in the end.
        let whole = branches(&placed, 10_000);
        assert!(whole.iter().all(|(_, inside, _)| inside >> 24 > 0));
    }

    #[test]
    fn what_is_placed_can_be_taken_back() {
        let rows = [
            [0.0, -2.0, 0.0, 3.0],
            [1.0, 0.0, 0.5, -1.0],
            [0.0, 0.0, 3.0, 7.0],
        ];
        let back = back(&rows).unwrap();
        let at = [0.3, -4.0, 2.0];
        let there = super::super::model::moved(&rows, at);
        let again = super::super::model::moved(&back, there);
        assert!((0..3).all(|k| (again[k] - at[k]).abs() < 1e-5), "{again:?}");
        assert_eq!(super::back(&[[0.0; 4]; 3]), None);
    }

    #[test]
    fn a_probe_that_knows_more_changes_less() {
        for (haste, half) in [(false, 4), (true, 9)] {
            let all: Vec<f32> = (0..STEADY).map(|n| weight(n, haste)).collect();
            assert_eq!(all[0], 1.0);
            assert!(all.windows(2).all(|w| w[1] <= w[0]));
            assert!(all[half] == 0.5 && all[half + 1] < 0.5);
            assert!(all[STEADY as usize - 1] < 0.025);
        }
    }
}
