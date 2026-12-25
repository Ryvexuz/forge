//! Parts of a figure that nobody moves on purpose: hair, tails, capes, straps and antennas. They
//! lag behind, swing, hang down and slide off the body, on top of whatever the clips do.
//!
//! Each joint of such a strand has a weight at the place of the next one. A spring takes it to
//! where the clip has it, gravity pulls it down, and it keeps its distance. That is how the shape in
//! the model file comes out when somebody stands upright and still. This is for the eye only: it
//! goes on from step to step, so it is not the same on every computer.

use std::f64::consts::TAU;

use crate::AnimError;
use crate::graph_def::DangleDef;
use crate::math::{Mat4, Quat, Vec3};
use crate::skeleton::{Pose, Skeleton};

/// Bones shorter than this, in metres, only go along.
const SHORT: f64 = 1e-3;
/// The end of a strand has no next joint. It counts as this much of the bone before it.
const TIP: f64 = 0.7;
/// A weight that would have to go further than this in a step, in metres, starts anew.
const LEAP: f64 = 2.0;
/// The fastest that a weight gets, in metres per second.
const FASTEST: f64 = 60.0;
/// How often a weight is put back to its distance and out of the body.
const ROUNDS: usize = 12;
/// Seconds in which what something else takes over goes to where that has it.
const FADE: f64 = 0.4;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Nature {
    /// How stiff the spring is, as the square of radians per second.
    spring: f64,
    /// What slows it down next to where its figure takes it, per second.
    calm: f64,
    gravity: f64,
    /// How much of the wind it takes on, per second.
    air: f64,
    radius: f64,
}

/// A joint that hangs, and the weight at its end.
#[derive(Clone, Copy, Debug)]
struct Bone {
    joint: usize,
    /// Where the weight is in the space of the joint.
    end: Vec3,
    nature: Nature,
    /// What keeps the shape of the file against gravity, in the space of the joint above at rest
    /// and for a gravity of 1.
    held: Vec3,
}

/// The joints of a skeleton that hang loose.
#[derive(Clone, Debug)]
pub struct Dangles {
    bones: Vec<Bone>,
}

/// A part of the body that hair and cloth do not go into, in the space of the figure.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Capsule {
    pub ends: [Vec3; 2],
    pub radius: f64,
}

impl Capsule {
    fn nearest(&self, at: Vec3) -> Vec3 {
        let [a, b] = self.ends;
        let along = b - a;
        let long = along.dot(along);
        let part = if long > 1e-12 {
            ((at - a).dot(along) / long).clamp(0.0, 1.0)
        } else {
            0.0
        };
        a + along * part
    }

    fn holds(&self, at: Vec3, radius: f64) -> bool {
        (at - self.nearest(at)).length() < self.radius + radius
    }
}

/// Where things are around a figure in one step.
#[derive(Clone, Copy, Debug)]
pub struct Around<'a> {
    /// The place of the figure in the world.
    pub place: Mat4,
    /// Where the pictures between the step before and this one begin to draw it: at its last place,
    /// or already at this one after a jump.
    pub before: Mat4,
    /// Metres per second squared and metres per second, in the world.
    pub gravity: Vec3,
    pub wind: Vec3,
    /// Always the same ones in the same order.
    pub body: &'a [Capsule],
}

#[derive(Clone, Copy, Debug)]
struct Weight {
    /// In the world.
    at: Vec3,
    speed: Vec3,
    /// In the space of the figure, after the step before and now.
    seen: [Vec3; 2],
    /// How much of this is left of a joint that something else has taken over, at both times.
    share: [f64; 2],
}

/// How the loose parts of one figure hang.
#[derive(Clone, Debug)]
pub struct Dangling {
    dangles: Dangles,
    /// `None` until the first step.
    weights: Option<Vec<Weight>>,
    /// For each bone, which parts of the body it is free to touch.
    touches: Vec<Vec<usize>>,
    /// Joints that something else moves by now, such as the limbs of somebody who fell.
    taken: Vec<usize>,
}

/// Goes down the strands of a pose from joint to joint. `find` gets where a bone begins, where the
/// pose has its end, and how the joint above it is turned, and says where the end goes.
fn walk(
    bones: &[Bone],
    skeleton: &Skeleton,
    base: impl Fn(usize) -> Mat4,
    pose: &mut Pose,
    mut find: impl FnMut(usize, Vec3, Vec3, Quat) -> Vec3,
) -> Result<(), AnimError> {
    let world = skeleton.compute_world_transforms(pose)?;
    // Where joints are that have moved.
    let mut moved: Vec<Option<Mat4>> = vec![None; world.len()];
    for (i, bone) in bones.iter().enumerate() {
        let joint = bone.joint;
        // Joints between two bones have moved with the one before.
        let mut line = vec![joint];
        let mut next = skeleton.joints[joint].parent;
        while let Some(above) = next {
            if moved[above].is_some() {
                break;
            }
            line.push(above);
            next = skeleton.joints[above].parent;
        }
        let over = match next {
            Some(above) => {
                let mut at = moved[above].unwrap_or(world[above]);
                for between in line.iter().skip(1).rev() {
                    at = at.mul_mat(pose.locals[*between].to_matrix());
                    moved[*between] = Some(at);
                }
                at
            }
            None => match skeleton.joints[joint].parent {
                Some(above) => base(joint).mul_mat(world[above]),
                None => base(joint),
            },
        };
        let at = over.mul_mat(pose.locals[joint].to_matrix());
        let (from, to) = (at.translation(), at.transform_point(bone.end));
        let turn = over.to_rotation_quat();
        let end = find(i, from, to, turn);
        let swing = Quat::from_rotation_arc(to - from, end - from);
        let own = (swing * at.to_rotation_quat()).normalized();
        pose.locals[joint].rotation = (turn.conjugate() * own).normalized();
        moved[joint] = Some(over.mul_mat(pose.locals[joint].to_matrix()));
    }
    Ok(())
}

/// Turns a bone that is `long` about its beginning until its end is not closer than `least` to a
/// place. `None` if it cannot get out.
fn beside(from: Vec3, long: f64, end: Vec3, place: Vec3, least: f64) -> Option<Vec3> {
    let away = place - from;
    let far = away.length();
    let way = away.try_normalize(1e-9)?;
    let along = (long * long - least * least + far * far) / (2.0 * far);
    if along.abs() > long {
        return None;
    }
    let side = end - from;
    let side = side - way * side.dot(way);
    // One that points right at it goes by on any side.
    let side = side
        .try_normalize(1e-9)
        .or_else(|| way.cross(Vec3::X).try_normalize(1e-3))
        .or_else(|| way.cross(Vec3::Y).try_normalize(1e-3))?;
    Some(from + way * along + side * (long * long - along * along).sqrt())
}

/// One arrow turned a part of the way to another.
fn turned(from: Vec3, to: Vec3, part: f64) -> Vec3 {
    let across = from.cross(to);
    let angle = across.length().atan2(from.dot(to));
    let axis = across
        .try_normalize(1e-12)
        .or_else(|| from.cross(Vec3::X).try_normalize(1e-6))
        .or_else(|| from.cross(Vec3::Y).try_normalize(1e-6));
    axis.map_or(from, |axis| {
        Quat::from_axis_angle(axis, angle * part).rotate_vec3(from)
    })
}

impl Dangles {
    /// `None` without any.
    pub fn new(skeleton: &Skeleton, defs: &[DangleDef]) -> Result<Option<Self>, AnimError> {
        let wrong = |def: &DangleDef, what: &str| {
            AnimError::InvalidInput(format!("dangle: the joint \"{}\" {what}", def.joint))
        };
        let joints = &skeleton.joints;
        let mut natures: Vec<Option<Nature>> = vec![None; joints.len()];
        for def in defs {
            let root = skeleton.joint_index(&def.joint);
            let root = root.ok_or_else(|| wrong(def, "is not in the skeleton"))?;
            if natures[root].is_some() {
                return Err(wrong(def, "hangs loose already"));
            }
            for (value, name) in [
                (def.hertz, "hertz"),
                (def.damping, "damping"),
                (def.gravity, "gravity"),
                (def.air, "air"),
                (def.radius, "radius"),
            ] {
                if !(value >= 0.0 && value.is_finite()) {
                    return Err(wrong(def, &format!("needs a {name} of 0 or more")));
                }
            }
            let pace = def.hertz * TAU;
            let nature = Nature {
                spring: pace * pace,
                calm: 2.0 * def.damping * pace.max(1.0),
                gravity: def.gravity,
                air: def.air,
                radius: def.radius,
            };
            natures[root] = Some(nature);
            // A joint comes after the one it hangs on.
            let mut inside = vec![false; joints.len()];
            inside[root] = true;
            for joint in root + 1..joints.len() {
                if joints[joint].parent.is_some_and(|above| inside[above]) {
                    inside[joint] = true;
                    natures[joint] = Some(nature);
                }
            }
        }
        let mut bones = Vec::new();
        for (joint, nature) in natures.iter().enumerate() {
            let Some(nature) = *nature else {
                continue;
            };
            let next = joints.iter().find(|other| other.parent == Some(joint));
            let end = match next {
                Some(next) => next.rest.translation,
                // On in the direction that led here.
                None => {
                    let rest = joints[joint].rest;
                    rest.rotation.conjugate().rotate_vec3(rest.translation) * TIP
                }
            };
            bones.push(Bone {
                joint,
                end,
                nature,
                held: Vec3::ZERO,
            });
        }
        Ok((!bones.is_empty()).then_some(Self { bones }))
    }

    /// Learns how the figure is upright. `above` is as in [`crate::figure::Figure::above`].
    fn upright(
        mut self,
        skeleton: &Skeleton,
        above: impl Fn(usize) -> Mat4,
    ) -> Result<Self, AnimError> {
        let mut held = vec![None; self.bones.len()];
        let mut pose = skeleton.rest_pose();
        walk(
            &self.bones,
            skeleton,
            above,
            &mut pose,
            |i, from, to, turn| {
                let way = to - from;
                if way.length() >= SHORT {
                    let way = way * (1.0 / way.length());
                    let up = Vec3::Y - way * way.y;
                    held[i] = Some(turn.conjugate().rotate_vec3(up));
                }
                to
            },
        )?;
        let mut held = held.into_iter();
        self.bones.retain_mut(|bone| match held.next().flatten() {
            Some(up) => {
                bone.held = up;
                true
            }
            None => false,
        });
        Ok(self)
    }

    /// Whether a joint hangs loose.
    pub fn has(&self, joint: usize) -> bool {
        self.bones.iter().any(|bone| bone.joint == joint)
    }
}

impl Dangling {
    /// `above` is as in [`crate::figure::Figure::above`]. `body` is what the strands stay out of, as
    /// the figure is at rest. What a strand is inside of there does not count for it.
    pub fn new(
        dangles: &Dangles,
        skeleton: &Skeleton,
        above: impl Fn(usize) -> Mat4,
        body: &[Capsule],
    ) -> Result<Self, AnimError> {
        let dangles = dangles.clone().upright(skeleton, &above)?;
        let mut touches = Vec::with_capacity(dangles.bones.len());
        let mut pose = skeleton.rest_pose();
        walk(&dangles.bones, skeleton, above, &mut pose, |i, _, to, _| {
            let radius = dangles.bones[i].nature.radius;
            let free = body.iter().enumerate();
            let free = free.filter(|(_, part)| !part.holds(to, radius));
            touches.push(free.map(|(i, _)| i).collect());
            to
        })?;
        Ok(Self {
            dangles,
            weights: None,
            touches,
            taken: Vec::new(),
        })
    }

    /// Leaves joints to something else from now on, and takes the others back.
    pub fn leave(&mut self, joints: Vec<usize>) {
        self.taken = joints;
    }

    /// Lets everything hang as the pose has it, such as after a jump to another place.
    pub fn rest(&mut self) {
        self.weights = None;
    }

    /// Lets the strands swing for some seconds. `pose` is where the rest of the figure is by now.
    pub fn step(
        &mut self,
        skeleton: &Skeleton,
        above: impl Fn(usize) -> Mat4,
        pose: &Pose,
        around: Around<'_>,
        seconds: f64,
    ) -> Result<(), AnimError> {
        let place = around.place;
        let back = place.inverse()?;
        let back_before = around.before.inverse()?;
        let size = (place.transform_point(Vec3::Y) - place.transform_point(Vec3::ZERO)).length();
        let body = around.body.iter().map(|part| Capsule {
            ends: part.ends.map(|end| place.transform_point(end)),
            radius: part.radius * size,
        });
        let body: Vec<Capsule> = body.collect();
        let old = self.weights.take();
        let bones = &self.dangles.bones;
        let mut new = Vec::with_capacity(bones.len());
        let base = |joint: usize| place.mul_mat(above(joint));
        let mut pose = pose.clone();
        walk(bones, skeleton, base, &mut pose, |i, from, to, turn| {
            let bone = &bones[i];
            let nature = bone.nature;
            let long = (to - from).length();
            let taken = self.taken.contains(&bone.joint);
            let known = old.as_ref().map(|all| all[i]);
            let known = known.filter(|weight| (weight.at - to).length() < LEAP + long);
            let fresh = known.is_none();
            let mut weight = known.unwrap_or_else(|| Weight {
                at: to,
                speed: Vec3::ZERO,
                seen: [back.transform_point(to); 2],
                share: [if taken { 0.0 } else { 1.0 }; 2],
            });
            let share = if taken {
                (weight.share[1] - seconds / FADE).max(0.0)
            } else {
                1.0
            };
            weight.share = [weight.share[1], share];
            if share == 0.0 {
                weight.seen = [
                    back_before.transform_point(weight.at),
                    back.transform_point(to),
                ];
                weight.at = to;
                weight.speed = Vec3::ZERO;
                new.push(weight);
                return to;
            }
            let was = weight.at;
            // Something new was not anywhere else before.
            let seen = if fresh { back } else { back_before };
            let seen = seen.transform_point(was);
            let pull = turn.rotate_vec3(bone.held) * around.gravity.length();
            let force = (to - was) * nature.spring
                + (around.gravity + pull) * nature.gravity
                + around.wind * nature.air;
            // Looked at from the end of the step, which holds for any stiffness.
            let slow =
                1.0 + seconds * (nature.calm + nature.air) + seconds * seconds * nature.spring;
            let speed = (weight.speed + force * seconds) * (1.0 / slow);
            let mut at = was + speed * seconds;
            let radius = nature.radius * size;
            let straight = (to - from) * (1.0 / long);
            at = from + (at - from).try_normalize(1e-9).unwrap_or(straight) * long;
            for _ in 0..ROUNDS {
                let mut free = true;
                for part in self.touches[i].iter().filter_map(|part| body.get(*part)) {
                    let near = part.nearest(at);
                    let least = part.radius + radius;
                    if (at - near).length() < least - 1e-6 {
                        at = beside(from, long, at, near, least).unwrap_or(at);
                        free = false;
                    }
                }
                if free {
                    break;
                }
            }
            if taken {
                at = from + turned(to - from, at - from, share / weight.share[0]);
            }
            let speed = (at - was) * (1.0 / seconds);
            weight.speed = speed * (FASTEST / speed.length().max(FASTEST));
            weight.at = at;
            weight.seen = [seen, back.transform_point(at)];
            new.push(weight);
            at
        })?;
        self.weights = Some(new);
        Ok(())
    }

    /// Changes a pose for how everything hangs. `part` is how far a picture is on the way from the
    /// last step but one to the last.
    pub fn apply(
        &self,
        skeleton: &Skeleton,
        above: impl Fn(usize) -> Mat4,
        pose: &mut Pose,
        part: f64,
    ) -> Result<(), AnimError> {
        let Some(weights) = &self.weights else {
            return Ok(());
        };
        let bones = &self.dangles.bones;
        walk(bones, skeleton, above, pose, |i, _, to, _| {
            if weights[i].share == [0.0; 2] {
                return to;
            }
            let [before, now] = weights[i].seen;
            before + (now - before) * part
        })
    }
}
