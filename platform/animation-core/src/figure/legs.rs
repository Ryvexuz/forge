//! The two legs of a figure, for whoever has to put their feet somewhere else than a clip does.

use super::Figure;
use super::balance::Build;
use super::limbs::{Limb, Placed, Skin, placed, reach};
use crate::AnimError;
use crate::feet::{STRETCH, Stand, stand};
use crate::math::{Mat4, Quat, Vec3};
use crate::skeleton::{Pose, Skeleton};

/// How much of half the length of a foot holds a body: nobody stands on the tips of their toes.
const HOLDS: f64 = 0.65;
/// Feet as long as this next to the leg, for figures whose feet are part of their shins.
const USUAL: f64 = 0.28;
/// How much of the way that the body leans the back leans along.
const BACK: f64 = 0.45;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Leg {
    /// The joints of the hip, the knee and the foot.
    joints: [usize; 3],
    /// How the foot is turned in the model at rest, and from its joint to the middle of its sole.
    rest: Quat,
    sole: Vec3,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Legs {
    /// What both hang on.
    hips: usize,
    legs: [Leg; 2],
    build: Build,
}

/// Where somebody has their feet, in the space of the figure.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Footwork {
    /// The middles of the soles over the ground, and how much higher than in the pose they are.
    pub soles: [Vec3; 2],
    /// How far the body leans over the ground, as a sine.
    pub lean: Vec3,
    /// From 0 to 1: how much of it is to be seen.
    pub part: f64,
}

impl Footwork {
    /// Goes a part of the way to another one.
    pub fn toward(self, to: Self, part: f64) -> Self {
        let go = |from: Vec3, to: Vec3| from + (to - from) * part;
        Self {
            soles: [0, 1].map(|leg| go(self.soles[leg], to.soles[leg])),
            lean: go(self.lean, to.lean),
            part: self.part + (to.part - self.part) * part,
        }
    }
}

impl Legs {
    /// `rest` is where the joints are in the model at rest, `shins` the limbs below its knees.
    pub(super) fn new(
        skeleton: &Skeleton,
        rest: &[Placed],
        (all, skins): (&[Limb], &[Skin]),
        shins: &[usize],
        ground: f64,
        front: Vec3,
    ) -> Option<Self> {
        let [_, _] = shins else {
            return None;
        };
        let parent = |joint: usize| skeleton.joints[joint].parent;
        let leg = |shin: usize| {
            let knee = all[shin].joint;
            let hip = parent(knee)?;
            let below = all.iter().find(|limb| limb.parent == Some(shin));
            // Feet that are part of the shin have a joint of their own all the same.
            let foot = match below {
                Some(foot) => foot.joint,
                None => {
                    let hangs = |joint: &usize| parent(*joint) == Some(knee);
                    let low = |joint: &usize| rest[*joint].1.y;
                    (0..rest.len())
                        .filter(hangs)
                        .min_by(|a, b| low(a).total_cmp(&low(b)))?
                }
            };
            if parent(foot) != Some(knee) {
                return None;
            }
            let (turn, at) = rest[foot];
            let long = (rest[hip].1 - rest[knee].1).length() + (rest[knee].1 - at).length();
            let [heel, toes] = match below {
                Some(foot) => reach(&skins[foot.joint], front),
                None => {
                    let middle = at.dot(front) + 0.25 * USUAL * long;
                    [middle - 0.5 * USUAL * long, middle + 0.5 * USUAL * long]
                }
            };
            let sole = front * ((heel + toes) * 0.5 - at.dot(front));
            let leg = Leg {
                joints: [hip, knee, foot],
                rest: turn,
                sole,
            };
            Some((leg, long, (toes - heel) * 0.5))
        };
        let (one, long, half) = leg(shins[0])?;
        let (two, ..) = leg(shins[1])?;
        let above = |leg: &Leg| -> Vec<usize> {
            std::iter::successors(parent(leg.joints[0]), |j| parent(*j)).collect()
        };
        let others = above(&two);
        let hips = above(&one).into_iter().find(|j| others.contains(j))?;
        let height = rest[hips].1.y - ground;
        (one.joints[0] != two.joints[0] && height > 0.0 && long > 0.0).then_some(Self {
            hips,
            legs: [one, two],
            build: Build {
                height,
                leg: long,
                foot: half.max(0.0) * HOLDS,
            },
        })
    }

    /// The measures of a figure that is so many times as large as its model.
    pub fn build(&self, size: f64) -> Build {
        let Build { height, leg, foot } = self.build;
        Build {
            height: height * size,
            leg: leg * size,
            foot: foot * size,
        }
    }

    fn soles_of(&self, joints: &[Placed]) -> [Vec3; 2] {
        self.legs.map(|leg| {
            let (turn, at) = joints[leg.joints[2]];
            at + (turn * leg.rest.conjugate()).rotate_vec3(leg.sole)
        })
    }

    /// Where the middles of the soles are in a pose.
    pub fn soles(&self, figure: &Figure, pose: &Pose) -> Result<[Vec3; 2], AnimError> {
        Ok(self.soles_of(&placed(figure, pose)?))
    }

    /// Changes a pose to have the feet somewhere else. The hips sink if a leg is too short, and a
    /// foot that is still too far away is dragged along.
    pub fn stand(
        &self,
        figure: &Figure,
        pose: &mut Pose,
        work: &Footwork,
    ) -> Result<(), AnimError> {
        let part = work.part.clamp(0.0, 1.0);
        if part <= 0.0 {
            return Ok(());
        }
        let skeleton = &figure.skeleton;
        let before = placed(figure, pose)?;
        let soles = self.soles_of(&before);
        // The back goes along, about the hips.
        let lean = Vec3::Y.cross(work.lean) * (BACK * part);
        if let Some(axis) = lean.try_normalize(1e-6) {
            let turn = Quat::from_axis_angle(axis, lean.length().min(1.0).asin());
            let above = parent_turn(skeleton, &before, self.hips);
            let local = &mut pose.locals[self.hips];
            local.rotation = (above.conjugate() * turn * above * local.rotation).normalized();
        }
        let now = placed(figure, pose)?;
        let turned = now[self.hips].0 * before[self.hips].0.conjugate();
        let mut sinks = 0.0_f64;
        let legs = [0, 1].map(|index| {
            let leg = self.legs[index];
            let off = work.soles[index] - soles[index];
            let by = Vec3::new(off.x, work.soles[index].y, off.z) * part;
            let [hip, knee, foot] = leg.joints;
            // Where the foot goes, whatever the hips did to it.
            let to = before[foot].1 + by;
            let long = (now[hip].1 - now[knee].1).length() + (now[knee].1 - now[foot].1).length();
            let way = now[hip].1 - to;
            let aside = way.x.hypot(way.z);
            let high = (long * STRETCH).powi(2) - aside * aside;
            sinks = sinks.max(way.y - high.max((0.55 * long).powi(2)).sqrt());
            Stand {
                leg: leg.joints,
                by: to - now[foot].1,
                tilt: turned.conjugate(),
            }
        });
        // Knees in a clip may be straighter than legs that are put somewhere.
        let sinks = sinks.min(part * self.build.leg);
        stand(skeleton, Mat4::IDENTITY, pose, (self.hips, sinks), &legs)
    }
}

/// How what a joint hangs on is turned.
fn parent_turn(skeleton: &Skeleton, joints: &[Placed], joint: usize) -> Quat {
    let above = skeleton.joints[joint].parent;
    above.map_or(Quat::IDENTITY, |above| joints[above].0)
}
