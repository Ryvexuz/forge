//! Where the surface of water is at some moment, and which way it flows.
//!
//! Physics, scripts and pictures all ask here, so that a boat floats on the waves that a player sees.
//! The waves only depend on the time of the level. Every computer of a game has the same ones.

use std::f64::consts::TAU;
use std::sync::Arc;

use foundation::transform::Transform;
use foundation::vec::DVec3;

use crate::curve::Way;
use crate::level_document::{Path, Water, WaterKind, Waves};

/// Waves that add up to those of one body of water.
pub const WAVES: usize = 6;
/// How long each is, in parts of the longest, how many radians it goes beside the way they all go,
/// and where it begins.
const SPREAD: [[f64; 3]; WAVES] = [
    [1.0, 0.0, 0.0],
    [0.71, 0.42, 1.9],
    [0.53, -0.55, 4.1],
    [0.37, 0.83, 2.7],
    [0.27, -0.94, 5.3],
    [0.19, 0.21, 0.8],
];
/// Metres per second squared.
const GRAVITY: f64 = 9.81;
/// Metres between two places along a river at most, and how far it may be from the straight lines
/// between them.
const LONGEST: f64 = 4.0;
const OFF: f64 = 0.02;
/// Steps of a river that share a box.
const BUNCH: usize = 16;
/// At its sides a river is slower than in its middle.
const AT_SIDES: f64 = 0.4;

/// The surface of water at one place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Surface {
    pub height: f64,
    /// As high as it would be without waves.
    pub still: f64,
    /// Away from the water, of length one.
    pub normal: DVec3,
    /// Metres per second.
    pub flow: DVec3,
}

/// One wave: how much of its circle it goes on per metre, by x and by z.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Wave {
    way: [f64; 2],
    /// Radians per second.
    speed: f64,
    start: f64,
    /// Metres above and below the still water.
    size: f64,
    /// Crests are sharper than what is between them, by this share of the size.
    sharp: f64,
}

/// The waves of one body of water.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Swell([Wave; WAVES]);

impl Swell {
    pub fn new(waves: &Waves) -> Self {
        let whole: f64 = SPREAD.iter().map(|[length, ..]| length).sum();
        let to = f64::from(waves.to).to_radians();
        Self(SPREAD.map(|[length, beside, start]| {
            let (sin, cos) = (to + beside).sin_cos();
            let around = TAU / (length * f64::from(waves.length));
            let size = f64::from(waves.height) * 0.5 * length / whole;
            Wave {
                way: [-sin * around, -cos * around],
                speed: (GRAVITY * around).sqrt(),
                start,
                size,
                sharp: 0.5 * around * size,
            }
        }))
    }

    /// How far above still water it is, and how much it goes up for a metre along x and along z.
    pub fn at(&self, x: f64, z: f64, time: f64) -> (f64, [f64; 2]) {
        let mut out = (0.0, [0.0; 2]);
        for wave in &self.0 {
            let along = wave.way[0] * x + wave.way[1] * z + wave.turned(time);
            let (sin, cos) = along.sin_cos();
            let (twice, double) = (2.0 * sin * cos, 2.0 * cos * cos - 1.0);
            out.0 += wave.size * (cos + wave.sharp * double);
            let slope = -wave.size * (sin + 2.0 * wave.sharp * twice);
            out.1[0] += slope * wave.way[0];
            out.1[1] += slope * wave.way[1];
        }
        out
    }

    /// The same waves for a graphics card: for each its way by x and by z, how high it is, and where
    /// it is in its circle at this time, which does not get less exact in a long game. How sharp it
    /// is follows from these: half of the way times the height.
    pub fn shown(&self, time: f64) -> [[f32; 4]; WAVES] {
        self.0.map(|wave| {
            let [x, z] = wave.way;
            let turned = wave.turned(time).rem_euclid(TAU);
            [x, z, wave.size, turned].map(|v| v as f32)
        })
    }
}

impl Wave {
    fn turned(&self, time: f64) -> f64 {
        self.start - (self.speed * time).rem_euclid(TAU)
    }
}

/// From one place of a river to the next.
#[derive(Clone, Copy, Debug)]
struct Step {
    from: [f64; 2],
    way: [f64; 2],
    height: [f64; 2],
    half: [f64; 2],
}

#[derive(Clone, Debug)]
struct Strip {
    steps: Vec<Step>,
    /// Smallest and largest x and z of every [`BUNCH`] of steps.
    boxes: Vec<[[f64; 2]; 2]>,
}

#[derive(Clone, Debug)]
enum Shape {
    Sea,
    Lake {
        /// To its right side, of length one, by x and z.
        right: [f64; 2],
        half: [f64; 2],
    },
    River(Strip, Arc<[Bank]>),
}

/// Water of a level where it is.
#[derive(Clone, Debug)]
pub struct Basin {
    pub water: Water,
    pub swell: Option<Swell>,
    middle: DVec3,
    shape: Shape,
    /// Of what is no river.
    flow: DVec3,
}

/// A place across a river, for whoever draws it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bank {
    pub at: DVec3,
    /// To its right side, of length one.
    pub right: DVec3,
    pub half: f64,
    /// Metres from the beginning.
    pub along: f64,
    pub forward: DVec3,
}

/// The way to the right of something that stands somehow, as seen from above.
fn right_of(place: Transform) -> [f64; 2] {
    let right = place.rotation.rotate_vec(foundation::vec::Vec3::X);
    let [x, z] = [f64::from(right.x), f64::from(right.z)];
    let length = x.hypot(z);
    if length < 1e-6 {
        return [1.0, 0.0];
    }
    [x / length, z / length]
}

impl Basin {
    /// `path` is that of a river. Without one it has no surface at all.
    pub fn new(water: &Water, path: Option<&Path>, place: Transform) -> Self {
        let right = right_of(place);
        // Backwards is a quarter turn on.
        let back = [-right[1], right[0]];
        let [across, along] = water.flow.map(f64::from);
        let shape = match water.kind {
            WaterKind::Sea => Shape::Sea,
            WaterKind::Lake(size) => {
                let scale = [place.scale.x, place.scale.z].map(|s| f64::from(s.abs()));
                Shape::Lake {
                    right,
                    half: [0, 1].map(|k| f64::from(size[k]) * 0.5 * scale[k]),
                }
            }
            WaterKind::River { .. } => {
                let way = path.map(|path| Way::new(path, place));
                let banks = way.map_or(Vec::new(), |way| banks(&way, LONGEST));
                Shape::River(Strip::new(&banks), banks.into())
            }
        };
        Self {
            water: water.clone(),
            swell: water.waves.as_ref().map(Swell::new),
            middle: place.translation.into(),
            shape,
            flow: DVec3::new(
                right[0] * across + back[0] * along,
                0.0,
                right[1] * across + back[1] * along,
            ),
        }
    }

    /// Smallest and largest x and z where there is water.
    pub fn bounds(&self) -> [[f64; 2]; 2] {
        let endless = [[f64::NEG_INFINITY; 2], [f64::INFINITY; 2]];
        match &self.shape {
            Shape::Sea => endless,
            Shape::Lake { right, half } => {
                let reach = [
                    right[0].abs() * half[0] + right[1].abs() * half[1],
                    right[1].abs() * half[0] + right[0].abs() * half[1],
                ];
                let middle = [self.middle.x, self.middle.z];
                [
                    [middle[0] - reach[0], middle[1] - reach[1]],
                    [middle[0] + reach[0], middle[1] + reach[1]],
                ]
            }
            Shape::River(strip, _) => {
                strip
                    .boxes
                    .iter()
                    .fold([endless[1], endless[0]], |[low, high], [from, to]| {
                        [
                            [low[0].min(from[0]), low[1].min(from[1])],
                            [high[0].max(to[0]), high[1].max(to[1])],
                        ]
                    })
            }
        }
    }

    /// Metres that waves go up and down from still water at most.
    pub fn swings(&self) -> f64 {
        let waves = self.water.waves.as_ref();
        waves.map_or(0.0, |waves| f64::from(waves.height) * 0.6)
    }

    /// No place of its surface is higher than this.
    pub fn highest(&self) -> f64 {
        let still = match &self.shape {
            Shape::River(strip, _) => {
                let ends = strip
                    .steps
                    .iter()
                    .map(|step| step.height[0].max(step.height[1]));
                ends.fold(f64::NEG_INFINITY, f64::max)
            }
            _ => self.middle.y,
        };
        still + self.swings()
    }

    /// Whether what floats on it can come to rest.
    pub fn is_still(&self) -> bool {
        self.swell.is_none() && self.water.flow == [0.0; 2]
    }

    /// The surface above or below a place, if there is any.
    pub fn surface(&self, x: f64, z: f64, time: f64) -> Option<Surface> {
        let (still, slope, flow) = match &self.shape {
            Shape::Sea => (self.middle.y, [0.0; 2], self.flow),
            Shape::Lake { right, half } => {
                let away = [x - self.middle.x, z - self.middle.z];
                let across = away[0] * right[0] + away[1] * right[1];
                let along = away[1] * right[0] - away[0] * right[1];
                if across.abs() > half[0] || along.abs() > half[1] {
                    return None;
                }
                (self.middle.y, [0.0; 2], self.flow)
            }
            Shape::River(strip, _) => strip.surface(x, z, f64::from(self.water.flow[0]))?,
        };
        let (up, waves) = match &self.swell {
            Some(swell) => swell.at(x, z, time),
            None => (0.0, [0.0; 2]),
        };
        let slope = [slope[0] + waves[0], slope[1] + waves[1]];
        Some(Surface {
            height: still + up,
            still,
            normal: DVec3::new(-slope[0], 1.0, -slope[1]).normalize(),
            flow,
        })
    }

    /// The places across a river from its beginning to its end, at most so many metres apart.
    pub fn banks(path: &Path, place: Transform, longest: f64) -> Vec<Bank> {
        banks(&Way::new(path, place), longest)
    }

    /// The pieces that a river is made of: a box around each as seen from above, and the lowest and
    /// highest place of the surface in it. Others have none.
    pub fn steps(&self) -> impl Iterator<Item = ([[f64; 2]; 4], [f64; 2])> {
        let steps = match &self.shape {
            Shape::River(strip, _) => strip.steps.as_slice(),
            _ => &[],
        };
        steps.iter().map(|step| {
            let half = step.half[0].max(step.half[1]);
            let length = step.way[0].hypot(step.way[1]).max(1e-9);
            let side = [-step.way[1] * half / length, step.way[0] * half / length];
            let end = [step.from[0] + step.way[0], step.from[1] + step.way[1]];
            let corner = |at: [f64; 2], by: f64| [at[0] + side[0] * by, at[1] + side[1] * by];
            let outline = [
                corner(step.from, -1.0),
                corner(end, -1.0),
                corner(end, 1.0),
                corner(step.from, 1.0),
            ];
            let [a, b] = step.height;
            (outline, [a.min(b), a.max(b)])
        })
    }

    /// The middle of the water, the way to its right side as seen from above, and half of its size,
    /// unless it is a river or endless.
    pub fn lake(&self) -> Option<(DVec3, [f64; 2], [f64; 2])> {
        match &self.shape {
            Shape::Lake { right, half } => Some((self.middle, *right, *half)),
            _ => None,
        }
    }

    /// The places across a river that the surface lies between, for whoever draws it. The same ones
    /// for as long as the river is the same.
    pub fn river(&self) -> Option<&Arc<[Bank]>> {
        match &self.shape {
            Shape::River(_, banks) => Some(banks),
            _ => None,
        }
    }

    pub fn middle(&self) -> DVec3 {
        self.middle
    }

    /// How fast the water of a lake or the sea moves.
    pub fn flow(&self) -> DVec3 {
        self.flow
    }
}

fn banks(way: &Way, longest: f64) -> Vec<Bank> {
    let spots = way.spots(0.0, way.length(), longest, OFF);
    spots
        .into_iter()
        .map(|spot| {
            // Water does not lean to a side.
            let level = DVec3::new(spot.right.x, 0.0, spot.right.z);
            let right = level.try_normalize(1e-6).unwrap_or(DVec3::X);
            Bank {
                at: spot.at,
                right,
                half: spot.width * 0.5 * level.length().max(0.1),
                along: spot.along,
                forward: spot.forward,
            }
        })
        .collect()
}

impl Strip {
    fn new(banks: &[Bank]) -> Self {
        let steps: Vec<Step> = (banks.windows(2))
            .map(|ends| Step {
                from: [ends[0].at.x, ends[0].at.z],
                way: [ends[1].at.x - ends[0].at.x, ends[1].at.z - ends[0].at.z],
                height: [ends[0].at.y, ends[1].at.y],
                half: [ends[0].half, ends[1].half],
            })
            .collect();
        let boxed = |steps: &[Step]| {
            let mut out = [[f64::INFINITY; 2], [f64::NEG_INFINITY; 2]];
            for step in steps {
                let around = step.half[0].max(step.half[1]);
                for axis in 0..2 {
                    let ends = [step.from[axis], step.from[axis] + step.way[axis]];
                    out[0][axis] = out[0][axis].min(ends[0].min(ends[1]) - around);
                    out[1][axis] = out[1][axis].max(ends[0].max(ends[1]) + around);
                }
            }
            out
        };
        let boxes = steps.chunks(BUNCH).map(boxed).collect();
        Self { steps, boxes }
    }

    /// Height, slope and flow.
    fn surface(&self, x: f64, z: f64, speed: f64) -> Option<(f64, [f64; 2], DVec3)> {
        // The step it is nearest to, as a share of the width there.
        let mut best: Option<(f64, f64, &Step)> = None;
        for (steps, [low, high]) in self.steps.chunks(BUNCH).zip(&self.boxes) {
            if x < low[0] || x > high[0] || z < low[1] || z > high[1] {
                continue;
            }
            for step in steps {
                let to = [x - step.from[0], z - step.from[1]];
                let square = step.way[0] * step.way[0] + step.way[1] * step.way[1];
                let along = to[0] * step.way[0] + to[1] * step.way[1];
                let part = (along / square.max(1e-12)).clamp(0.0, 1.0);
                let away = (to[0] - step.way[0] * part).hypot(to[1] - step.way[1] * part);
                let half = step.half[0] + (step.half[1] - step.half[0]) * part;
                let share = away / half.max(1e-6);
                if share <= 1.0 && best.is_none_or(|(least, ..)| share < least) {
                    best = Some((share, part, step));
                }
            }
        }
        let (share, part, step) = best?;
        let length = step.way[0].hypot(step.way[1]).max(1e-9);
        let falls = (step.height[1] - step.height[0]) / length;
        let way = [step.way[0] / length, step.way[1] / length];
        let height = step.height[0] + (step.height[1] - step.height[0]) * part;
        let fast = speed * (1.0 - (1.0 - AT_SIDES) * share * share);
        let forward = DVec3::new(way[0], falls, way[1]).normalize();
        Some((height, [way[0] * falls, way[1] * falls], forward * fast))
    }
}

#[cfg(test)]
mod tests {
    use foundation::quat::Quat;
    use foundation::vec::Vec3;

    use super::*;
    use crate::level_document::PathPoint;

    fn waves(height: f32, length: f32) -> Waves {
        Waves {
            height,
            length,
            to: 30.0,
        }
    }

    #[test]
    fn waves_stay_within_their_height_and_go_their_way() {
        let swell = Swell::new(&waves(2.0, 40.0));
        let (mut low, mut high, mut sum) = (0.0_f64, 0.0_f64, 0.0);
        let count = 40_000;
        for i in 0..count {
            let [x, z, time] = [0.77, 1.31, 0.113].map(|step| f64::from(i) * step);
            let (up, slope) = swell.at(x, z, time);
            (low, high, sum) = (low.min(up), high.max(up), sum + up);
            // The slope is what a small step finds.
            let near = [swell.at(x + 1e-4, z, time).0, swell.at(x, z + 1e-4, time).0];
            for axis in 0..2 {
                assert!(((near[axis] - up) * 1e4 - slope[axis]).abs() < 1e-3);
            }
        }
        assert!(high <= 1.2 && high > 0.7, "{high}");
        assert!((-1.0..-0.6).contains(&low), "{low}");
        assert!((sum / f64::from(count)).abs() < 0.01);
        // The longest wave moves a quarter of its length in the time that deep water needs for it.
        let [first, ..] = swell.0;
        let one = Swell([Wave { size: 0.0, ..first }; WAVES]);
        let one = Swell(std::array::from_fn(
            |k| if k == 0 { first } else { one.0[k] },
        ));
        let quarter = TAU / 4.0 / first.speed;
        let way = DVec3::new(-0.5, 0.0, -(0.75_f64).sqrt()) * 10.0;
        let (before, after) = (one.at(3.0, 8.0, 5.0).0, 5.0 + quarter);
        assert!((one.at(3.0 + way.x, 8.0 + way.z, after).0 - before).abs() < 1e-6);
        assert!((quarter - 10.0 / (9.81 * 40.0 / TAU).sqrt()).abs() < 1e-3);
    }

    #[test]
    fn what_a_graphics_card_gets_are_the_same_waves_after_a_day() {
        let swell = Swell::new(&waves(1.5, 25.0));
        for time in [0.0, 12.3, 86_400.5] {
            let shown = swell.shown(time);
            for i in 0..200 {
                let [x, z] = [f64::from(i) * 1.7 - 160.0, f64::from(i) * -0.9];
                let up: f32 = (shown.iter())
                    .map(|[kx, kz, size, turned]| {
                        let along = kx * x as f32 + kz * z as f32 + turned;
                        let sharp = 0.5 * kx.hypot(*kz) * size;
                        size * (along.cos() + sharp * (2.0 * along).cos())
                    })
                    .sum();
                assert!(
                    (f64::from(up) - swell.at(x, z, time).0).abs() < 1e-3,
                    "{time} {i}"
                );
            }
        }
    }

    #[test]
    fn a_turned_lake_ends_where_it_ends() {
        let mut water = Water::new(WaterKind::Lake([20.0, 60.0]));
        water.flow = [0.0, -2.0];
        let place = Transform::new(
            Vec3::new(100.0, 7.0, 50.0),
            Quat::from_axis_angle(Vec3::Y, std::f32::consts::FRAC_PI_2),
            Vec3::ONE,
        );
        let lake = Basin::new(&water, None, place);
        // -Z points to -X now, and that is where it is long.
        for (x, z, there) in [
            (100.0, 50.0, true),
            (71.0, 50.0, true),
            (69.0, 50.0, false),
            (129.0, 59.0, true),
            (100.0, 61.0, false),
        ] {
            let found = lake.surface(x, z, 3.0);
            assert_eq!(found.is_some(), there, "{x} {z}");
            if let Some(found) = found {
                assert_eq!((found.height, found.normal), (7.0, DVec3::Y));
                assert!((found.flow - DVec3::new(-2.0, 0.0, 0.0)).length() < 1e-5);
            }
        }
        let [low, high] = lake.bounds();
        assert!((low[0] - 70.0).abs() < 1e-4 && (high[1] - 60.0).abs() < 1e-4);
    }

    #[test]
    fn a_river_goes_down_along_its_path_and_is_fastest_in_its_middle() {
        let mut points =
            [[0.0, 10.0, 0.0], [50.0, 5.0, 0.0], [50.0, 5.0, 80.0]].map(PathPoint::new);
        points[2].width = Some(12.0);
        let path = Path {
            points: points.to_vec(),
            width: 6.0,
            ..Path::default()
        };
        let mut water = Water::new(WaterKind::River { bed: None });
        water.flow[0] = 3.0;
        let river = Basin::new(&water, Some(&path), Transform::IDENTITY);
        let way = Way::new(&path, Transform::IDENTITY);
        for part in [0.1, 0.3, 0.55, 0.9] {
            let spot = way.spot(way.length() * part);
            let at = |side: f64| {
                let at = spot.at + spot.right * (side * spot.width * 0.5);
                river.surface(at.x, at.z, 0.0)
            };
            let middle = at(0.0).unwrap();
            assert!((middle.height - spot.at.y).abs() < 0.05, "{part}");
            assert!(
                (middle.flow - spot.forward * 3.0).length() < 0.2,
                "{part}: {middle:?}"
            );
            let side = at(0.95).unwrap().flow.length();
            assert!((1.2..1.6).contains(&side), "{part}: {side}");
            assert!(at(1.1).is_none() && at(-1.1).is_none(), "{part}");
        }
        assert!(river.surface(0.0, 60.0, 0.0).is_none());
    }
}
