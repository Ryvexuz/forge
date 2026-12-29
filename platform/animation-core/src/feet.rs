//! Puts the feet of a figure on ground that is not level, such as steps and slopes.
//!
//! Clips are made for level ground. Here each foot goes up or down by as much as the ground under
//! it is higher or lower than where the figure stands, knees bend for it, and the hips sink until
//! the lowest foot reaches down. What the clip does on top of that, such as lifting a foot in a
//! step, stays.

use crate::AnimError;
use crate::graph_def::FootDef;
use crate::math::{Mat4, Quat, Vec3};
use crate::skeleton::{Pose, Skeleton};

/// How much of its length a leg is stretched at most, so that a knee never snaps straight.
pub(crate) const STRETCH: f64 = 0.995;

#[derive(Clone, Copy, Debug)]
struct Leg {
    hip: usize,
    knee: usize,
    foot: usize,
    reach: f64,
}

/// The legs of a skeleton and what they hang on.
#[derive(Clone, Debug)]
pub struct Feet {
    legs: Vec<Leg>,
    hips: usize,
}

/// The ground under a foot, in the space of the figure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Footing {
    /// How much higher it is than where the figure stands.
    pub lift: f64,
    pub normal: Vec3,
}

impl Footing {
    pub const LEVEL: Self = Self {
        lift: 0.0,
        normal: Vec3::Y,
    };

    /// Goes a part of the way to another one.
    pub fn toward(self, to: Self, part: f64) -> Self {
        let normal = self.normal + (to.normal - self.normal) * part;
        Self {
            lift: self.lift + (to.lift - self.lift) * part,
            normal: normal.try_normalize(1e-9).unwrap_or(Vec3::Y),
        }
    }
}

impl Feet {
    /// `None` without any feet.
    pub(crate) fn new(skeleton: &Skeleton, feet: &[FootDef]) -> Result<Option<Self>, AnimError> {
        let wrong = |joint: &str, what: &str| {
            AnimError::InvalidInput(format!("feet: the joint \"{joint}\" {what}"))
        };
        let parent = |joint: usize| skeleton.joints[joint].parent;
        let mut legs: Vec<Leg> = Vec::with_capacity(feet.len());
        for def in feet {
            let foot = skeleton.joint_index(&def.joint);
            let foot = foot.ok_or_else(|| wrong(&def.joint, "is not in the skeleton"))?;
            let knee = parent(foot);
            let hip = knee.and_then(parent);
            let (Some(knee), Some(hip), Some(_)) = (knee, hip, hip.and_then(parent)) else {
                return Err(wrong(&def.joint, "needs a knee, a leg and hips above it"));
            };
            if !(def.reach > 0.0 && def.reach.is_finite()) {
                return Err(wrong(&def.joint, "needs a reach above 0"));
            }
            if legs.iter().any(|leg| leg.hip == hip) {
                return Err(wrong(&def.joint, "shares its leg with another foot"));
            }
            legs.push(Leg {
                hip,
                knee,
                foot,
                reach: def.reach,
            });
        }
        let above = |leg: &Leg| -> Vec<usize> {
            std::iter::successors(parent(leg.hip), |j| parent(*j)).collect()
        };
        let Some(first) = legs.first() else {
            return Ok(None);
        };
        let shared = |joint: &usize| legs.iter().all(|leg| above(leg).contains(joint));
        let hips = above(first).into_iter().find(shared);
        let hips =
            hips.ok_or_else(|| wrong(&feet[0].joint, "has no hips in common with the others"))?;
        Ok(Some(Self { legs, hips }))
    }

    /// How many feet there are.
    pub fn len(&self) -> usize {
        self.legs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.legs.is_empty()
    }

    /// The joint that sinks for the lowest foot.
    pub fn hips(&self) -> usize {
        self.hips
    }

    /// Where each foot is in a pose, and how far up and down it can go. `above` goes before the
    /// skeleton to have it upright and in metres, see [`crate::figure::Figure::above`].
    pub fn spots(
        &self,
        skeleton: &Skeleton,
        above: Mat4,
        pose: &Pose,
    ) -> Result<Vec<(Vec3, f64)>, AnimError> {
        let spot = |leg: &Leg| {
            let at = skeleton.world_transform(pose, leg.foot)?.translation();
            Ok((above.transform_point(at), leg.reach))
        };
        self.legs.iter().map(spot).collect()
    }

    /// Changes a pose for the ground under each foot, in the order of [`Self::spots`].
    pub fn place(
        &self,
        skeleton: &Skeleton,
        above: Mat4,
        pose: &mut Pose,
        ground: &[Footing],
    ) -> Result<(), AnimError> {
        if ground.len() != self.legs.len() {
            return Err(AnimError::InvalidInput(format!(
                "ground for {} feet of {}",
                ground.len(),
                self.legs.len()
            )));
        }
        if ground.iter().all(|under| *under == Footing::LEVEL) {
            return Ok(());
        }
        let lowest = ground.iter().map(|under| under.lift).fold(0.0, f64::min);
        let legs = self.legs.iter().zip(ground).map(|(leg, under)| Stand {
            leg: [leg.hip, leg.knee, leg.foot],
            by: Vec3::new(0.0, under.lift, 0.0),
            tilt: Quat::from_rotation_arc(Vec3::Y, under.normal),
        });
        let legs: Vec<Stand> = legs.collect();
        stand(skeleton, above, pose, (self.hips, -lowest), &legs)
    }
}

/// Where a foot goes from where a pose has it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Stand {
    /// The joints of the hip, the knee and the foot.
    pub leg: [usize; 3],
    pub by: Vec3,
    /// A turn of the foot on top of its own.
    pub tilt: Quat,
}

/// Lets the hips sink by some metres and puts the feet somewhere else, with knees bent for it.
pub(crate) fn stand(
    skeleton: &Skeleton,
    above: Mat4,
    pose: &mut Pose,
    (hips_joint, sinks): (usize, f64),
    legs: &[Stand],
) -> Result<(), AnimError> {
    // Nothing else of the skeleton has a say.
    let joints = legs.iter().flat_map(|stand| stand.leg).chain([hips_joint]);
    let world = skeleton.world_transforms_down_to(pose, joints)?;
    let world = |joint: usize| {
        let known = world.iter().find(|(known, _)| *known == joint);
        known.map_or(above, |(_, at)| above.mul_mat(*at))
    };
    let sink = Vec3::new(0.0, -sinks, 0.0);
    let over = skeleton.joints[hips_joint].parent.map_or(above, world);
    let hips = world(hips_joint).translation() + sink;
    pose.locals[hips_joint].translation = over.inverse()?.transform_point(hips);
    for Stand { leg, by, tilt } in legs {
        let [hip_joint, knee_joint, foot_joint] = *leg;
        let old = leg.map(world);
        let [hip, knee, foot] = old.map(|at| at.translation() + sink);
        let [hip_old, knee_old, foot_old] = old.map(Mat4::to_rotation_quat);
        let target = foot + *by - sink;
        let Some((new_knee, new_foot)) = bend(hip, knee, foot, target, Vec3::Z) else {
            continue;
        };
        let upper = Quat::from_rotation_arc(knee - hip, new_knee - hip);
        let carried = upper.rotate_vec3(foot - knee);
        let lower = Quat::from_rotation_arc(carried, new_foot - new_knee);
        let hip_turn = (upper * hip_old).normalized();
        let knee_turn = (lower * upper * knee_old).normalized();
        let foot_turn = (*tilt * foot_old).normalized();
        // No part of a leg is above the hips, so what the hip hangs on has not turned.
        let over = skeleton.joints[hip_joint]
            .parent
            .map_or(Quat::IDENTITY, |joint| world(joint).to_rotation_quat());
        pose.locals[hip_joint].rotation = (over.conjugate() * hip_turn).normalized();
        pose.locals[knee_joint].rotation = (hip_turn.conjugate() * knee_turn).normalized();
        pose.locals[foot_joint].rotation = (knee_turn.conjugate() * foot_turn).normalized();
    }
    Ok(())
}

/// Where a knee and a foot go for the foot to come to `target`, or as close as it gets. The knee
/// keeps to the side it is bent to, and a straight leg bends to the `front`.
pub(crate) fn bend(
    hip: Vec3,
    knee: Vec3,
    foot: Vec3,
    target: Vec3,
    front: Vec3,
) -> Option<(Vec3, Vec3)> {
    let (thigh, shin) = ((knee - hip).length(), (foot - knee).length());
    let old = (foot - hip).try_normalize(1e-9)?;
    let new = (target - hip).try_normalize(1e-9)?;
    if thigh < 1e-9 || shin < 1e-9 {
        return None;
    }
    // A leg that a clip stretches further stays so.
    let most = ((thigh + shin) * STRETCH).max((foot - hip).length());
    let least = (thigh - shin).abs() * 1.001 + 1e-9;
    let far = (target - hip).length().clamp(least.min(most), most);
    let side = knee - hip;
    let side = side - old * side.dot(old);
    let side = side
        .try_normalize(1e-4 * thigh)
        .unwrap_or_else(|| front - old * old.dot(front));
    let side = Quat::from_rotation_arc(old, new).rotate_vec3(side);
    let side = (side - new * side.dot(new)).try_normalize(1e-9)?;
    let cos = ((thigh * thigh + far * far - shin * shin) / (2.0 * thigh * far)).clamp(-1.0, 1.0);
    let knee = hip + (new * cos + side * (1.0 - cos * cos).sqrt()) * thigh;
    Some((knee, hip + new * far))
}
