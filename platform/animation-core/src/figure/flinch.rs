//! How somebody who stands takes a blow: the limb that is hit gives way, takes some of what it
//! hangs on along, and swings back into whatever pose the figure is in by then.
//!
//! This is not physics. Every limb has a spring about its joint, so it costs next to nothing, needs
//! no bodies, and comes out the same on every computer that hears of the blow.

use super::Figure;
use super::limbs::{Bend, LimbShape, Limbs, Placed, placed};
use crate::AnimError;
use crate::math::{Quat, Vec3};
use crate::skeleton::Pose;

/// How often limbs swing in a second, for somebody loose and somebody stiff.
const HERTZ: [f64; 2] = [1.4, 4.0];
/// How quickly that calms down: 1 is without swinging at all.
const CALM: f64 = 0.55;
/// The farthest that a blow turns a limb, in radians, and the fastest, in radians per second.
const FARTHEST: f64 = 0.7;
const FASTEST: f64 = 16.0;
/// Less than this cannot be seen.
const STILL: f64 = 1.0e-3;

/// How far a limb is off its pose, as an axis with the angle for its length, in the space of the
/// figure.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Sway {
    before: Vec3,
    now: Vec3,
    speed: Vec3,
}

/// The blows that a figure has not got over yet.
#[derive(Clone, Debug, PartialEq)]
pub struct Flinch {
    all: Vec<Sway>,
    hertz: f64,
}

fn at_most(v: Vec3, most: f64) -> Vec3 {
    let length = v.length();
    if length > most {
        v * (most / length)
    } else {
        v
    }
}

fn turn(v: Vec3) -> Quat {
    let angle = v.length();
    if angle < 1e-12 {
        return Quat::IDENTITY;
    }
    Quat::from_axis_angle(v * (1.0 / angle), angle)
}

/// How hard a shape is to turn about its own middle, for a weight of 1.
fn own(shape: LimbShape) -> f64 {
    match shape {
        LimbShape::Capsule { radius, half } => (half * half + radius * radius) / 3.0,
        LimbShape::Box(half) => half.dot(half) / 3.0,
    }
}

impl Flinch {
    pub fn new(limbs: &Limbs) -> Self {
        Self {
            all: vec![Sway::default(); limbs.all.len()],
            hertz: HERTZ[0],
        }
    }

    /// A blow. `shapes` is where the limbs are, `at` the place that it hits, and `push` the speed
    /// that it would give the whole figure if it were free, all in the space of the figure.
    /// `stiff` is from 0 to 1. The limb nearest to `at` takes it.
    pub fn blow(&mut self, limbs: &Limbs, shapes: &[Placed], at: Vec3, push: Vec3, stiff: f64) {
        let count = limbs.all.len();
        if shapes.len() != count || self.all.len() != count || count == 0 {
            return;
        }
        let [loose, firm] = HERTZ;
        self.hertz = loose + (firm - loose) * stiff.clamp(0.0, 1.0);
        let hit = limbs.nearest(shapes, at);
        let mut chain = Vec::new();
        let mut next = hit;
        while let Some(parent) = limbs.all[next].parent {
            chain.push(next);
            next = parent;
        }
        let carries = |root: usize| {
            (0..count).filter(move |limb| {
                let mut limb = *limb;
                while limb > root {
                    // What hangs on something comes after it.
                    limb = limbs.all[limb].parent.unwrap_or(0);
                }
                limb == root
            })
        };
        let share = |limb: usize| carries(limb).map(|limb| limbs.all[limb].share).sum::<f64>();
        let hips = chain.is_empty();
        if hips {
            // They go, and the heaviest part that is on them, which is the trunk, stays behind.
            let on = (0..count).filter(|limb| limbs.all[*limb].parent == Some(hit));
            chain.extend(on.max_by(|a, b| share(*a).total_cmp(&share(*b))));
        }
        let each = 1.0 / chain.len().max(1) as f64;
        for limb in chain {
            let (_, joint) = limbs.all[limb].joint_at(shapes[limb]);
            let twist = if hips {
                let middle = carries(limb).fold(Vec3::ZERO, |sum, part| {
                    sum + (shapes[part].1 - joint) * limbs.all[part].share
                });
                // The ground holds the hips back a little.
                middle.cross(push * -0.5)
            } else {
                (at - joint).cross(push)
            };
            let Some(axis) = twist.try_normalize(1e-9) else {
                continue;
            };
            let weight = carries(limb).map(|part| {
                let r = shapes[part].1 - joint;
                let far = r.dot(r) - r.dot(axis).powi(2);
                limbs.all[part].share * (far + own(limbs.all[part].shape))
            });
            let weight: f64 = weight.sum();
            let sway = &mut self.all[limb];
            sway.speed = at_most(sway.speed + twist * (each / weight.max(1e-9)), FASTEST);
        }
    }

    pub fn step(&mut self, seconds: f64) {
        let rate = std::f64::consts::TAU * self.hertz;
        let (pull, brake) = (rate * rate * seconds, 2.0 * CALM * rate * seconds);
        for sway in &mut self.all {
            sway.before = sway.now;
            // With the brake and the pull at the end of the step, so that no step is too long.
            let speed = (sway.speed - sway.now * pull) * (1.0 / (1.0 + brake + pull * seconds));
            sway.speed = speed;
            sway.now = at_most(sway.now + speed * seconds, FARTHEST);
        }
    }

    /// All of it as numbers, for [`Self::from_numbers`].
    pub fn numbers(&self) -> Vec<f64> {
        let all = self.all.iter().flat_map(|s| [s.before, s.now, s.speed]);
        let all = all.flat_map(|v| [v.x, v.y, v.z]);
        std::iter::once(self.hertz).chain(all).collect()
    }

    /// `None` if they are not of a figure with these limbs.
    pub fn from_numbers(limbs: &Limbs, numbers: &[f64]) -> Option<Self> {
        let (hertz, all) = numbers.split_first()?;
        let all = all
            .as_chunks::<3>()
            .0
            .iter()
            .map(|v| Vec3::new(v[0], v[1], v[2]));
        let all: Vec<Vec3> = all.collect();
        let sways = all.as_chunks::<3>().0.iter();
        let sways = sways.map(|&[before, now, speed]| Sway { before, now, speed });
        let right = numbers.len() == 1 + 9 * limbs.all.len()
            && numbers.iter().all(|v| v.is_finite())
            && (HERTZ[0]..=HERTZ[1]).contains(hertz);
        right.then(|| Self {
            all: sways.collect(),
            hertz: *hertz,
        })
    }

    /// Whether nothing is left of any blow.
    pub fn is_over(&self) -> bool {
        self.all.iter().all(|sway| {
            sway.before.length() + sway.now.length() < STILL && sway.speed.length() < STILL * 10.0
        })
    }

    /// Bends a pose. `part` is how far it is from the step before the last to the last.
    pub fn bend(
        &self,
        limbs: &Limbs,
        figure: &Figure,
        pose: &mut Pose,
        part: f64,
    ) -> Result<(), AnimError> {
        let joints = placed(figure, pose)?;
        let shapes: Vec<Placed> = (limbs.all.iter())
            .map(|limb| limb.shape_at(joints[limb.joint]))
            .collect();
        for (at, (limb, sway)) in limbs.all.iter().zip(&self.all).enumerate() {
            let mut sways = sway.before + (sway.now - sway.before) * part;
            if sways.length() < STILL * 0.1 {
                continue;
            }
            if let Bend::Hinge { limits, .. } = limb.bend
                && let Some((axis, angle)) = limbs.hinge(at, &shapes)
            {
                // It may be farther than that already, in a clip.
                let [low, high] = [limits[0].min(angle), limits[1].max(angle)];
                sways = axis * ((angle + sways.dot(axis)).clamp(low, high) - angle);
            }
            let above = figure.skeleton.joints[limb.joint].parent;
            let above = above.map_or(Quat::IDENTITY, |above| joints[above].0);
            let local = &mut pose.locals[limb.joint];
            let turned = above.conjugate() * turn(sways) * above;
            local.rotation = (turned * local.rotation).normalized();
        }
        Ok(())
    }
}
