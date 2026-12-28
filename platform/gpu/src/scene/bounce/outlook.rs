//! What is all around at places near the eye, for smooth surfaces: the probes see the same, but softly.
//!
//! Two grids of cells go along with the eye. In each that the eye sees into, one place is chosen that has some room
//! around it, and rays find in turns what is to be seen from there. That becomes a cube, whose levels are softer
//! for rougher surfaces. As with probes, more rounds make it better, and with nothing new they rest.
use super::super::pipelines::{HDR, Sampling, layout, source};
use super::super::renderer::{bind, extent, texture};
use super::super::{PointLight, Vec3, dot, sub};
use super::{SOME, Span, reach_of, storage};
use crate::GpuContext;
use bytemuck::{Pod, Zeroable, bytes_of};
use std::sync::Arc;
use std::thread::JoinHandle;
use wgpu::BindingResource::TextureView as Shown;

/// Outlooks along each side of a grid, powers of two, as in outlooks.wgsl.
const CELLS: [i32; 3] = [4, 2, 4];
const EACH: usize = (CELLS[0] * CELLS[1] * CELLS[2]) as usize;
const GRIDS: usize = 2;
const ALL: usize = EACH * GRIDS;
/// Metres along a cell of each grid.
const SPACING: [f32; GRIDS] = [4.0, 14.0];
/// Texels along a side of the cubes.
const SIDE: u32 = 96;
const LEVELS: u32 = 6;
const TEXELS: u64 = 6 * (SIDE * SIDE) as u64;
/// Groups of 64 rays for a whole cube.
const GROUPS: u32 = TEXELS as u32 / 64;
/// Rounds after which nothing more is to be seen while nothing changes.
const STEADY: u16 = 12;
/// Rounds from which on they get only a quarter of the rays.
const CALM: u16 = 2;
/// Frames in which a new one comes in.
const APPEARS: f32 = 16.0;

/// As in outlook_find.wgsl.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
struct Look {
    place: Vec3,
    slot: u32,
    first: u32,
    seed: u32,
    weight: f32,
    /// [`ENDS`] and [`QUICK`].
    kind: u32,
}

/// These are the last of its rays.
const ENDS: u32 = 1;
/// There is one ray for four texels.
const QUICK: u32 = 2;

/// Places that are tried in a frame, for one cell.
const TRIES: u32 = 6;
/// Metres of room around a place that are enough.
const ROOM: f32 = 1.0;
/// How often in a row an outlook is hidden from the eye before another place is looked for.
const HIDDEN: u8 = 2;

/// How far the way from a place is free, up to so many metres.
pub(super) type Free<'a> = &'a dyn Fn(Vec3, Vec3, f32) -> f32;

/// What an outlook is known to have.
#[derive(Clone, Copy, Debug)]
struct Known {
    /// Where it is, or where it has been looked for.
    cell: [i32; 3],
    place: Option<Vec3>,
    /// Whether it has been looked at with a ray for each texel. The first time is quicker.
    is_sharp: bool,
    /// Times that rays have looked all around since something changed.
    rounds: u16,
    /// How much it counts. Nothing before the first round is over.
    share: f32,
    hidden: u8,
    /// The frame when a place was last looked for, and when the eye last looked for that.
    tried: u32,
    checked: u32,
}

const UNKNOWN: Known = Known {
    cell: super::NOWHERE,
    place: None,
    is_sharp: false,
    rounds: 0,
    share: 0.0,
    hidden: 0,
    tried: 0,
    checked: 0,
};

/// The one that has its turn.
#[derive(Clone, Copy, Debug)]
struct Job {
    slot: usize,
    place: Vec3,
    /// Groups of rays that have been sent.
    sent: u32,
    seed: u32,
    /// Something changed since it began.
    stale: bool,
}

/// What a frame does for them.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Order {
    look: Look,
    groups: u32,
    ends: bool,
}

/// Which outlooks there are, and which are worth a turn.
pub(super) struct Outlooks {
    lowest: [[i32; 3]; GRIDS],
    known: [Known; ALL],
    /// Those with something near: a bit for each.
    marks: [u32; GRIDS],
    job: Option<Job>,
    turn: u32,
    frame: u32,
}

/// Counted within its grid.
fn within(cell: [i32; 3]) -> usize {
    let [x, y, z]: [usize; 3] = std::array::from_fn(|k| (cell[k] & (CELLS[k] - 1)) as usize);
    (z * CELLS[1] as usize + y) * CELLS[0] as usize + x
}

fn slot(grid: usize, cell: [i32; 3]) -> usize {
    grid * EACH + within(cell)
}

fn cells(lowest: [i32; 3]) -> impl Iterator<Item = [i32; 3]> {
    let [across, up, deep] = CELLS;
    (0..deep).flat_map(move |z| {
        (0..up).flat_map(move |y| {
            (0..across).map(move |x| [lowest[0] + x, lowest[1] + y, lowest[2] + z])
        })
    })
}

/// Whether a box comes closer to a cell than half of its side.
fn is_near(grid: usize, cell: [i32; 3], [low, high]: Span) -> bool {
    let side = SPACING[grid];
    (0..3).all(|k| {
        let from = cell[k] as f32 * side;
        low[k] < from + 1.5 * side && high[k] > from - 0.5 * side
    })
}

impl Outlooks {
    pub(super) fn new() -> Self {
        Self {
            lowest: [[0; 3]; GRIDS],
            known: [UNKNOWN; ALL],
            marks: [0; GRIDS],
            job: None,
            turn: 0,
            frame: 0,
        }
    }

    pub(super) fn follow(&mut self, eye: Vec3) {
        for (lowest, side) in self.lowest.iter_mut().zip(SPACING) {
            *lowest = std::array::from_fn(|k| {
                (eye[k] / side).round().clamp(-1e6, 1e6) as i32 - CELLS[k] / 2
            });
        }
        self.marks = [0; GRIDS];
        self.frame = self.frame.wrapping_add(1);
    }

    pub(super) fn mark(&mut self, span: Span) {
        for grid in 0..GRIDS {
            if self.marks[grid] == u32::MAX {
                continue;
            }
            for cell in cells(self.lowest[grid]) {
                if is_near(grid, cell, span) {
                    self.marks[grid] |= 1 << within(cell);
                }
            }
        }
    }

    fn lower(&mut self, rounds: u16, is_meant: impl Fn(usize, [i32; 3]) -> bool) {
        for (at, known) in self.known.iter_mut().enumerate() {
            if is_meant(at / EACH, known.cell) {
                known.rounds = known.rounds.min(rounds);
            }
        }
        if rounds == 0
            && let Some(job) = &mut self.job
            && is_meant(job.slot / EACH, self.known[job.slot].cell)
        {
            job.stale = true;
        }
    }

    /// Something in a box is not as it was. `rounds` are those that probes near it keep.
    pub(super) fn unsettle(&mut self, span: Span, rounds: u16) {
        let kept = if rounds < SOME { 0 } else { CALM };
        self.lower(kept, |grid, cell| is_near(grid, cell, span));
    }

    /// The same where a lamp shines. That is seen from further away than it reaches.
    pub(super) fn relight(&mut self, light: &PointLight, rounds: u16) {
        self.unsettle(reach_of(light), rounds);
        self.lower(STEADY / 2, |_, _| true);
    }

    pub(super) fn unsettle_all(&mut self, rounds: u16) {
        let kept = if rounds < SOME { 0 } else { STEADY / 2 };
        self.lower(kept, |_, _| true);
    }

    /// The cells with something near, each with how many of its sides the eye is away from its middle.
    fn wanted(&self, eye: Vec3) -> impl Iterator<Item = (usize, [i32; 3], f32)> {
        (0..GRIDS).flat_map(move |grid| {
            let near = cells(self.lowest[grid])
                .filter(move |cell| self.marks[grid] >> within(*cell) & 1 == 1);
            near.map(move |cell| {
                let away: f32 = (0..3)
                    .map(|k| (cell[k] as f32 + 0.5 - eye[k] / SPACING[grid]).powi(2))
                    .sum();
                (grid, cell, away.sqrt())
            })
        })
    }

    /// Looks for places. Few rays go into this in each frame, as nothing waits for it.
    fn settle(&mut self, eye: Vec3, free: Free) {
        let sees = |place: Vec3| {
            let gap = sub(place, eye);
            let away = dot(gap, gap).sqrt();
            away < 0.05 || free(eye, gap.map(|v| v / away), away) >= away
        };
        // One that the eye sees no more may be in another room.
        let frame = self.frame;
        let nearest =
            |weight: f32, since: u32, away: f32| (frame.wrapping_sub(since) as f32) - weight * away;
        let checked = (self.wanted(eye))
            .map(|(grid, cell, away)| (slot(grid, cell), cell, away))
            .filter(|(at, cell, _)| {
                self.known[*at].cell == *cell && self.known[*at].place.is_some()
            })
            .max_by(|(a, _, near), (b, _, far)| {
                let of = |at: usize, away| nearest(16.0, self.known[at].checked, away);
                of(*a, *near).total_cmp(&of(*b, *far))
            });
        if let Some((at, ..)) = checked {
            let known = &mut self.known[at];
            known.checked = frame;
            known.hidden = match known.place {
                Some(place) if !sees(place) => known.hidden.saturating_add(1),
                _ => 0,
            };
        }
        let tried = (self.wanted(eye))
            .filter(|(grid, cell, _)| {
                let known = &self.known[slot(*grid, *cell)];
                known.cell != *cell || known.place.is_none() || known.hidden >= HIDDEN
            })
            .max_by(|(g, a, near), (h, b, far)| {
                let of = |grid, cell: [i32; 3], away| {
                    let known = &self.known[slot(grid, cell)];
                    let since = if known.cell == cell { known.tried } else { 0 };
                    nearest(16.0, since, away - 1.5 * grid as f32)
                };
                of(*g, *a, *near).total_cmp(&of(*h, *b, *far))
            });
        let Some((grid, cell, _)) = tried else {
            return;
        };
        let at = slot(grid, cell);
        if self.known[at].cell != cell {
            self.known[at] = Known { cell, ..UNKNOWN };
            self.job = self.job.filter(|job| job.slot != at);
        }
        self.known[at].tried = frame;
        let side = SPACING[grid];
        let low = cell.map(|v| v as f32 * side);
        let holds_eye = (0..3).all(|k| (low[k]..low[k] + side).contains(&eye[k]));
        let mut dice = frame.wrapping_mul(0x9e37_79b1) ^ (at as u32) << 8;
        let mut chance = || {
            dice = dice.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
            let word = ((dice >> ((dice >> 28) + 4)) ^ dice).wrapping_mul(277_803_737);
            ((word >> 22) ^ word) as f32 / 4_294_967_296.0
        };
        let mut best: Option<(f32, Vec3)> = None;
        for i in 0..TRIES {
            let place = if i == 0 && holds_eye {
                eye
            } else {
                low.map(|v| v + side * (0.1 + 0.8 * chance()))
            };
            if !sees(place) {
                continue;
            }
            // Room on all sides, and not far from the middle.
            let ways = (0..6).map(|k| {
                let mut way = [0.0; 3];
                way[k / 2] = if k % 2 == 0 { 1.0 } else { -1.0 };
                free(place, way, ROOM)
            });
            let room = ways.fold(ROOM, f32::min);
            let gap: Vec3 = std::array::from_fn(|k| (place[k] - low[k]) / side - 0.5);
            let worth = room / ROOM - 0.5 * dot(gap, gap).sqrt();
            if best.is_none_or(|(most, _)| worth > most) {
                best = Some((worth, place));
            }
        }
        if let Some((_, place)) = best {
            let known = &mut self.known[at];
            // What it knows of the old place is of use until it knows the new one.
            (known.place, known.rounds, known.hidden) = (Some(place), 0, 0);
            known.is_sharp = false;
            known.checked = frame;
            self.job = self.job.filter(|job| job.slot != at);
        }
    }

    /// The outlook that should have the next turn: the nearest that is new, and then those that know least.
    fn next(&self, eye: Vec3) -> Option<Job> {
        let known = (self.wanted(eye)).filter_map(|(grid, cell, away)| {
            let at = slot(grid, cell);
            let known = &self.known[at];
            let place = known.place.filter(|_| known.cell == cell)?;
            // One that shows something is less urgent than any near one that shows nothing, and a few far apart are
            // of use sooner than many next to each other.
            let waits = if known.share > 0.0 { 3.0 } else { 0.0 };
            let cost = away + waits + 2.0 * f32::from(known.rounds) - 1.5 * grid as f32;
            (known.rounds < STEADY).then_some((cost, at, place))
        });
        let (_, slot, place) = known.min_by(|(a, ..), (b, ..)| a.total_cmp(b))?;
        Some(Job {
            slot,
            place,
            sent: 0,
            seed: self.turn.wrapping_mul(0x9e37_79b1),
            stale: false,
        })
    }

    /// What the next frame does. `most` is how many groups of rays it may send, of which a quarter is for those
    /// that know enough.
    fn plan(&mut self, eye: Vec3, most: u32, free: Free) -> Option<Order> {
        for known in &mut self.known {
            if known.share > 0.0 {
                known.share = (known.share + 1.0 / APPEARS).min(1.0);
            }
        }
        self.settle(eye, free);
        let is_there = |job: &Job| {
            let (grid, cell) = (job.slot / EACH, self.known[job.slot].cell);
            (0..3).all(|k| (0..CELLS[k]).contains(&(cell[k] - self.lowest[grid][k])))
        };
        let mut job = match self.job.filter(is_there) {
            Some(job) => job,
            None => {
                self.turn = self.turn.wrapping_add(1);
                self.next(eye)?
            }
        };
        let known = &mut self.known[job.slot];
        let most = if known.rounds >= CALM { most / 4 } else { most };
        let (all, quick) = if known.is_sharp {
            (GROUPS, 0)
        } else {
            (GROUPS / 4, QUICK)
        };
        let groups = most.max(1).min(all - job.sent);
        let mut look = Look {
            place: job.place,
            slot: job.slot as u32,
            first: job.sent,
            seed: job.seed,
            weight: 1.0 / (f32::from(known.rounds) + 1.0),
            kind: quick,
        };
        job.sent += groups;
        let ends = job.sent == all;
        look.kind |= u32::from(ends) * ENDS;
        if ends {
            // What a quick look has found makes way for the next.
            known.rounds = if job.stale || !known.is_sharp {
                0
            } else {
                known.rounds + 1
            };
            known.is_sharp = true;
            known.share = known.share.max(1.0 / APPEARS);
        }
        self.job = (!ends).then_some(job);
        Some(Order { look, groups, ends })
    }

    /// The cell of each, and how much it counts.
    fn shares(&self) -> [[f32; 4]; ALL] {
        self.known.map(|known| {
            let [x, y, z] = known.cell.map(|v| v as f32);
            [x, y, z, known.share]
        })
    }

    /// What the globals have: the lowest cell of each grid, and its side.
    pub(super) fn rule(&self) -> [[f32; 4]; GRIDS] {
        std::array::from_fn(|i| {
            let [x, y, z] = self.lowest[i].map(|v| v as f32);
            [x, y, z, SPACING[i]]
        })
    }
}

/// What the frame binds of them.
pub(in crate::scene) struct Pictures {
    cubes: wgpu::Texture,
    places: wgpu::Texture,
    pub views: [wgpu::TextureView; 2],
    pub is_whole: bool,
}

impl Pictures {
    pub(super) fn new(device: &wgpu::Device, whole: bool) -> Self {
        use wgpu::TextureUsages as Usage;
        let (side, count, levels) = if whole {
            (SIDE, ALL as u32, LEVELS)
        } else {
            (1, 1, 1)
        };
        let cubes = device.create_texture(&wgpu::TextureDescriptor {
            usage: Usage::TEXTURE_BINDING | Usage::COPY_DST,
            ..texture("outlooks", extent(side, side, 6 * count), HDR, levels)
        });
        let places = device.create_texture(&wgpu::TextureDescriptor {
            usage: Usage::TEXTURE_BINDING | Usage::STORAGE_BINDING | Usage::COPY_DST,
            ..texture(
                "places of outlooks",
                extent(count, 3, 1),
                wgpu::TextureFormat::Rgba32Float,
                1,
            )
        });
        let all = cubes.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::CubeArray),
            ..Default::default()
        });
        Self {
            views: [all, places.create_view(&Default::default())],
            cubes,
            places,
            is_whole: whole,
        }
    }

    /// Whether the card has room for so many pictures in one texture.
    pub(super) fn fit(ctx: &GpuContext) -> bool {
        ctx.limits.max_texture_array_layers >= 6 * ALL as u32
    }
}

struct Pipelines {
    look: wgpu::ComputePipeline,
    sense: wgpu::ComputePipeline,
    tell: wgpu::ComputePipeline,
    put: wgpu::ComputePipeline,
    soften: wgpu::ComputePipeline,
}

/// What finds them.
pub(super) struct Works {
    pipelines: Option<Pipelines>,
    making: Option<JoinHandle<Pipelines>>,
    pub look: wgpu::Buffer,
    pub found: wgpu::Buffer,
    pub rays: Option<wgpu::BindGroup>,
    /// A cube on its way into the others.
    fresh: wgpu::Texture,
    /// The first puts what rays have found into it, and the others make its levels.
    keeps: Vec<wgpu::BindGroup>,
    order: Option<Order>,
}

impl Works {
    pub(super) fn new(
        ctx: &Arc<GpuContext>,
        [frame, rays]: [&wgpu::BindGroupLayout; 2],
        pictures: &Pictures,
    ) -> Self {
        let device = &ctx.device;
        let buffer = |read_only| wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let layers = wgpu::TextureViewDimension::D2Array;
        let written = |format, view_dimension| wgpu::BindingType::StorageTexture {
            access: wgpu::StorageTextureAccess::WriteOnly,
            format,
            view_dimension,
        };
        let types = [
            buffer(true),
            buffer(false),
            wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: layers,
                multisampled: false,
            },
            written(HDR, layers),
            written(
                wgpu::TextureFormat::Rgba32Float,
                wgpu::TextureViewDimension::D2,
            ),
        ];
        let kept = layout(device, "outlooks", wgpu::ShaderStages::COMPUTE, &types);
        let look = storage(device, "an outlook", size_of::<Look>() as u64);
        let found = storage(
            device,
            "views of an outlook",
            (TEXELS + 2 * ALL as u64) * 16,
        );
        let fresh = device.create_texture(&wgpu::TextureDescriptor {
            usage: wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::STORAGE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            ..texture("fresh outlook", extent(SIDE, SIDE, 6), HDR, LEVELS)
        });
        let level = |of: &wgpu::Texture, level: u32| {
            of.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(layers),
                base_mip_level: level,
                mip_level_count: Some(1),
                ..Default::default()
            })
        };
        let keeps = (0..LEVELS)
            .map(|to| {
                let from = match to {
                    0 => level(&pictures.cubes, 0),
                    _ => level(&fresh, to - 1),
                };
                let resources = [
                    look.as_entire_binding(),
                    found.as_entire_binding(),
                    Shown(&from),
                    Shown(&level(&fresh, to)),
                    Shown(&pictures.views[1]),
                ];
                bind(device, "outlooks", &kept, &resources)
            })
            .collect();
        let making = {
            let (ctx, frame, rays) = (ctx.clone(), frame.clone(), rays.clone());
            let work = move || {
                let module = |name: &str| {
                    ctx.device
                        .create_shader_module(wgpu::ShaderModuleDescriptor {
                            label: Some(name),
                            source: wgpu::ShaderSource::Wgsl(source(Sampling::Four, name).into()),
                        })
                };
                let [find, keep] = ["outlook find", "outlook keep"].map(module);
                let pipeline = |module: &wgpu::ShaderModule, entry, groups: &[_]| {
                    super::pipeline(&ctx.device, module, entry, groups)
                };
                Pipelines {
                    look: pipeline(&find, "cs_look", &[&frame, &rays]),
                    sense: pipeline(&find, "cs_sense", &[&frame, &rays]),
                    tell: pipeline(&keep, "cs_tell", &[&kept]),
                    put: pipeline(&keep, "cs_put", &[&kept]),
                    soften: pipeline(&keep, "cs_soften", &[&kept]),
                }
            };
            threads::spawn_beside("outlooks", work).expect("a thread for shaders")
        };
        Self {
            pipelines: None,
            making: Some(making),
            look,
            found,
            rays: None,
            fresh,
            keeps,
            order: None,
        }
    }

    /// Decides what this frame looks at, with so many groups of rays. Whether there are outlooks at all yet.
    pub(super) fn prepare(
        &mut self,
        ctx: &GpuContext,
        (outlooks, pictures): (&mut Outlooks, &Pictures),
        (eye, free): (Vec3, Free),
        most: u32,
        waits: bool,
    ) -> bool {
        self.order = None;
        let is_made = |m: &JoinHandle<Pipelines>| waits || m.is_finished();
        if self.making.as_ref().is_some_and(is_made)
            && let Some(making) = self.making.take()
        {
            // A panic in there is a mistake in a shader, which the device has reported already.
            self.pipelines = making.join().ok();
        }
        if self.pipelines.is_none() {
            return false;
        }
        let before = outlooks.shares();
        self.order = outlooks.plan(eye, most, free);
        let look = self.order.map_or_else(Look::zeroed, |order| order.look);
        ctx.queue.write_buffer(&self.look, 0, bytes_of(&look));
        let shares = outlooks.shares();
        if before != shares {
            ctx.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    origin: wgpu::Origin3d { x: 0, y: 1, z: 0 },
                    ..pictures.places.as_image_copy()
                },
                bytes_of(&shares),
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(16 * ALL as u32),
                    rows_per_image: None,
                },
                extent(ALL as u32, 1, 1),
            );
        }
        true
    }

    /// How many groups of rays the next frame sends.
    pub(super) fn groups(&self) -> u32 {
        self.order.map_or(0, |order| order.groups)
    }

    /// Whether there is anything to do when probes `learn`.
    pub(super) const fn is_busy(&self, learn: bool) -> bool {
        self.pipelines.is_some() && self.rays.is_some() && (learn || self.order.is_some())
    }

    /// Sends the rays, and makes a cube of what they have found when it is all there.
    pub(super) fn run(&self, pass: &mut wgpu::ComputePass, frame: &wgpu::BindGroup) {
        let (Some(pipelines), Some(rays)) = (&self.pipelines, &self.rays) else {
            return;
        };
        pass.set_bind_group(0, frame, &[]);
        pass.set_bind_group(1, rays, &[]);
        if let Some(order) = &self.order {
            pass.set_pipeline(&pipelines.look);
            pass.dispatch_workgroups(order.groups, 1, 1);
        }
        pass.set_pipeline(&pipelines.sense);
        pass.dispatch_workgroups(1, 1, 1);
        if self.order.is_some_and(|order| order.ends) {
            for (level, group) in (0..).zip(&self.keeps) {
                pass.set_pipeline(if level == 0 {
                    &pipelines.put
                } else {
                    &pipelines.soften
                });
                pass.set_bind_group(0, group, &[]);
                let groups = (SIDE >> level).div_ceil(8);
                pass.dispatch_workgroups(groups, groups, 6);
            }
        }
        pass.set_pipeline(&pipelines.tell);
        pass.set_bind_group(0, &self.keeps[0], &[]);
        pass.dispatch_workgroups(1, 1, 1);
    }

    /// Puts it among the others.
    pub(super) fn finish(&self, encoder: &mut wgpu::CommandEncoder, pictures: &Pictures) {
        let Some(order) = self.order.filter(|order| order.ends) else {
            return;
        };
        if self.pipelines.is_none() || self.rays.is_none() {
            return;
        }
        for level in 0..LEVELS {
            let from = wgpu::TexelCopyTextureInfo {
                mip_level: level,
                ..self.fresh.as_image_copy()
            };
            let to = wgpu::TexelCopyTextureInfo {
                mip_level: level,
                origin: wgpu::Origin3d {
                    x: 0,
                    y: 0,
                    z: 6 * order.look.slot,
                },
                ..pictures.cubes.as_image_copy()
            };
            encoder.copy_texture_to_texture(from, to, extent(SIDE >> level, SIDE >> level, 6));
        }
    }
}

impl Drop for Works {
    /// The driver must not be at work when the device goes.
    fn drop(&mut self) {
        if let Some(making) = self.making.take() {
            let _ = making.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUSE: Span = [[-3.0, 0.0, -3.0], [3.0, 3.0, 3.0]];

    /// Inside of a house without windows, or anywhere outside.
    fn walls(start: Vec3, dir: Vec3, limit: f32) -> f32 {
        let inside = |p: Vec3| (0..3).all(|k| p[k] > HOUSE[0][k] && p[k] < HOUSE[1][k]);
        let steps = (limit / 0.05).ceil() as usize;
        let free = (0..=steps)
            .map(|i| (i as f32 * 0.05).min(limit))
            .find(|t| inside(std::array::from_fn(|k| start[k] + dir[k] * t)) != inside(start));
        free.map_or(limit, |t| t - 0.05)
    }

    fn frames(outlooks: &mut Outlooks, eye: Vec3, count: usize) -> Vec<Order> {
        (0..count)
            .filter_map(|_| {
                outlooks.follow(eye);
                outlooks.mark(HOUSE);
                outlooks.plan(eye, 100, &walls)
            })
            .collect()
    }

    fn standing(outlooks: &Outlooks) -> Vec<Vec3> {
        let shown = outlooks.known.iter().filter(|k| k.share > 0.0);
        shown.map(|k| k.place.expect("a place")).collect()
    }

    #[test]
    fn outlooks_stand_where_the_eye_sees_them_and_come_to_rest() {
        let mut outlooks = Outlooks::new();
        let eye = [0.5, 1.5, 0.5];
        let orders = frames(&mut outlooks, eye, 5000);
        let places = standing(&outlooks);
        // One for each corner of the room on the fine grid, and at least the one with the eye on the other.
        assert!((5..=8).contains(&places.len()), "{places:?}");
        for p in &places {
            assert!((0..3).all(|k| p[k] > HOUSE[0][k] && p[k] < HOUSE[1][k]));
        }
        let ends = orders.iter().filter(|o| o.ends).count();
        assert_eq!(ends, places.len() * (1 + usize::from(STEADY)));
        assert!(orders.iter().all(|o| o.groups <= 100));
        assert!(frames(&mut outlooks, eye, 100).is_empty());
        // Each begins with a quick look.
        let quick = orders.iter().filter(|o| o.ends && o.look.kind & QUICK != 0);
        assert_eq!(quick.count(), places.len());

        // Whoever leaves the house finds others outside.
        let outside = [5.0, 1.5, 0.5];
        frames(&mut outlooks, outside, 5000);
        let places = standing(&outlooks);
        let out = |p: &Vec3| (0..3).any(|k| p[k] < HOUSE[0][k] || p[k] > HOUSE[1][k]);
        let count = places.iter().filter(|p| out(p)).count();
        assert!(count > 8, "{places:?}");
    }

    #[test]
    fn outlooks_look_again_when_the_light_changes() {
        let mut outlooks = Outlooks::new();
        let eye = [0.5, 1.5, 0.5];
        frames(&mut outlooks, eye, 5000);
        let lamp = PointLight {
            position: [0.0, 2.0, 0.0],
            range: 5.0,
            ..PointLight::default()
        };
        outlooks.relight(&lamp, super::super::FEW);
        let again = frames(&mut outlooks, eye, 1);
        assert_eq!((again[0].look.weight, again[0].look.first), (1.0, 0));
        // One that changes while rays look around does not end up half and half.
        outlooks.relight(&lamp, super::super::FEW);
        let slot = again[0].look.slot;
        let rest = frames(&mut outlooks, eye, 8);
        assert!(rest.last().is_some_and(|o| o.ends && o.look.slot == slot));
        assert_eq!(outlooks.known[slot as usize].rounds, 0);
    }

    #[test]
    fn outlooks_follow_the_eye() {
        let mut outlooks = Outlooks::new();
        let open = |outlooks: &mut Outlooks, eye: Vec3, count: usize| -> Vec<Order> {
            let all = (0..count).filter_map(|_| {
                outlooks.follow(eye);
                outlooks.mark([[-90.0; 3], [90.0; 3]]);
                outlooks.plan(eye, 100, &|_, _, limit| limit)
            });
            all.collect()
        };
        open(&mut outlooks, [0.5, 1.5, 0.5], 3000);
        assert!(outlooks.known.iter().all(|k| k.share == 1.0));
        let orders = open(&mut outlooks, [16.5, 1.5, 0.5], 40);
        let new = (orders.iter()).find(|o| (o.look.slot as usize) < EACH && o.look.place[0] > 8.0);
        let new = new.expect("something new to see").look;
        assert_eq!((new.first, new.weight), (0, 1.0));
        // In the end all of them are around the eye again.
        open(&mut outlooks, [16.5, 1.5, 0.5], 3000);
        for (at, known) in outlooks.known.iter().enumerate() {
            let lowest = outlooks.lowest[at / EACH];
            let inside = (0..3).all(|k| (0..CELLS[k]).contains(&(known.cell[k] - lowest[k])));
            assert!(inside && known.share == 1.0, "{known:?}");
        }
        assert_eq!(outlooks.rule()[0], [2.0, -1.0, -2.0, 4.0]);
    }
}
