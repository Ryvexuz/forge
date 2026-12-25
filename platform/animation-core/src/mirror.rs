//! Movement with left and right exchanged. One recording of a step to the left is also one of a step
//! to the right, and takes no more memory for it.
//!
//! Joints that are left and right are known by their names. What moves the left hand moves the right
//! one then, seen in a mirror, and what is in the middle leans the other way. A joint that has no
//! other side but hangs on one that has, such as a sword in the right hand, stays where it is.

use crate::AnimError;
use crate::figure::SHAPE;
use crate::math::{Quat, Transform, Vec3};
use crate::skeleton::Skeleton;
use std::collections::BTreeMap;

const WORDS: [[&str; 2]; 3] = [["left", "right"], ["Left", "Right"], ["LEFT", "RIGHT"]];
const LETTERS: [[char; 2]; 2] = [['l', 'r'], ['L', 'R']];

/// The name for the other side, if there is one: `hand_l` and `hand_r`, `Arm.L`, `LeftFoot`, `lShin`,
/// `Bip01 L Thigh`.
pub(crate) fn other_side(name: &str, exists: impl Fn(&str) -> bool) -> Option<String> {
    let replaced = |at: usize, long: usize, by: &str| {
        let other = format!("{}{by}{}", &name[..at], &name[at + long..]);
        exists(&other).then_some(other)
    };
    for [a, b] in WORDS {
        for (from, to) in [(a, b), (b, a)] {
            for (at, _) in name.match_indices(from) {
                if let Some(other) = replaced(at, from.len(), to) {
                    return Some(other);
                }
            }
        }
    }
    for [a, b] in LETTERS {
        for (from, to) in [(a, b), (b, a)] {
            for (at, _) in name.match_indices(from) {
                // It stands alone, or capitals show where a word begins.
                let before = name[..at].chars().next_back();
                let begins = before.is_none_or(|c| {
                    !c.is_alphabetic() || (from.is_uppercase() && c.is_lowercase())
                });
                let after = name[at + 1..].chars().next();
                let ends = after.is_none_or(|c| !c.is_lowercase());
                if begins && ends {
                    let to = to.encode_utf8(&mut [0; 4]).to_owned();
                    if let Some(other) = replaced(at, 1, &to) {
                        return Some(other);
                    }
                }
            }
        }
    }
    None
}

#[derive(Debug, Clone, Copy)]
enum How {
    /// As the other side is in a mirror.
    Seen {
        before: Quat,
        after: Quat,
        /// Where the other side is at rest, and where this one is.
        rest: [Vec3; 2],
    },
    /// Exactly what the other side has.
    Same,
}

/// Exchanges left and right in poses of one skeleton.
#[derive(Debug)]
pub(crate) struct Mirror {
    /// Left and right are along this axis: 0 for x.
    axis: usize,
    /// For each joint its other side, or itself.
    joints: Vec<(usize, How)>,
}

fn invalid(message: String) -> AnimError {
    AnimError::InvalidInput(message)
}

impl Mirror {
    /// `sides` has joints whose names do not tell their other side.
    pub fn new(skeleton: &Skeleton, sides: &BTreeMap<String, String>) -> Result<Self, AnimError> {
        let joints = &skeleton.joints;
        let mut other: Vec<usize> = (0..joints.len()).collect();
        let mut told = vec![false; joints.len()];
        for pair in sides {
            let pair = [pair.0, pair.1].map(|name| {
                let joint = skeleton.joint_index(name);
                joint.ok_or_else(|| invalid(format!("sides: unknown joint \"{name}\"")))
            });
            let [a, b] = pair;
            let (a, b) = (a?, b?);
            for (joint, side) in [(a, b), (b, a)] {
                if told[joint] && other[joint] != side {
                    let name = &joints[joint].name;
                    return Err(invalid(format!("sides: \"{name}\" is in two pairs")));
                }
                told[joint] = true;
                other[joint] = side;
            }
        }
        let by_name: Vec<Option<usize>> = joints
            .iter()
            .map(|joint| {
                let known = |name: &str| skeleton.joint_index(name).is_some();
                skeleton.joint_index(&other_side(&joint.name, known)?)
            })
            .collect();
        for (joint, side) in by_name.iter().enumerate() {
            if let Some(side) = *side
                && by_name[side] == Some(joint)
                && !told[joint]
                && !told[side]
            {
                other[joint] = side;
            }
        }
        let is_shape = |joint: usize| joints[joint].name.starts_with(SHAPE);
        if sides.is_empty() && (0..joints.len()).all(|j| other[j] == j || is_shape(j)) {
            return Err(invalid(
                "no joints are left and right by their names, so \"sides\" has to say which are"
                    .into(),
            ));
        }

        // Where everything is at rest, seen from the figure.
        let mut turns: Vec<Quat> = Vec::with_capacity(joints.len());
        for joint in joints {
            let above = joint.parent.map_or(Quat::IDENTITY, |p| turns[p]);
            turns.push((above * joint.rest.rotation).normalized());
        }
        let places = skeleton.compute_world_transforms(&skeleton.rest_pose())?;
        let mut apart = [0.0; 3];
        for (joint, side) in other.iter().enumerate() {
            if !is_shape(joint) {
                let off = places[joint].translation() - places[*side].translation();
                for (sum, off) in apart.iter_mut().zip(off.to_array()) {
                    *sum += off.abs();
                }
            }
        }
        let axis = (1..3).fold(0, |most, axis| {
            if apart[axis] > apart[most] {
                axis
            } else {
                most
            }
        });

        let mut out = Self {
            axis,
            joints: Vec::with_capacity(joints.len()),
        };
        // Whether a joint is on the side where it belongs, after all above it.
        let mut follows = vec![true; joints.len()];
        for (joint, side) in other.iter().copied().enumerate() {
            if is_shape(joint) {
                out.joints.push((side, How::Same));
                continue;
            }
            let above = [joint, side].map(|joint| joints[joint].parent);
            follows[joint] = match above {
                [None, None] => true,
                [Some(a), Some(b)] => other[a] == b && follows[a],
                _ => false,
            };
            if !follows[joint] {
                if told[joint] && side != joint {
                    let [a, b] = [joint, side].map(|joint| &joints[joint].name);
                    return Err(invalid(format!(
                        "sides: what \"{a}\" and \"{b}\" hang on is not left and right of each other"
                    )));
                }
                out.joints.push((joint, How::Same));
                continue;
            }
            let above = above.map(|above| above.map_or(Quat::IDENTITY, |p| turns[p]));
            out.joints.push((
                side,
                How::Seen {
                    before: above[0].conjugate() * out.turn(above[1]),
                    after: out.turn(turns[side].conjugate()) * turns[joint],
                    rest: [side, joint].map(|joint| joints[joint].rest.translation),
                },
            ));
        }
        Ok(out)
    }

    fn turn(&self, q: Quat) -> Quat {
        match self.axis {
            0 => Quat::new(q.x, -q.y, -q.z, q.w),
            1 => Quat::new(-q.x, q.y, -q.z, q.w),
            _ => Quat::new(-q.x, -q.y, q.z, q.w),
        }
    }

    fn place(&self, mut v: Vec3) -> Vec3 {
        match self.axis {
            0 => v.x = -v.x,
            1 => v.y = -v.y,
            _ => v.z = -v.z,
        }
        v
    }

    /// The joint that `joint` moves like.
    pub fn other(&self, joint: usize) -> usize {
        self.joints[joint].0
    }

    /// How a joint is turned when its other side is turned by `q` from what it hangs on.
    pub fn rotation(&self, joint: usize, q: Quat) -> Quat {
        match self.joints[joint].1 {
            How::Seen { before, after, .. } => before * self.turn(q) * after,
            How::Same => q,
        }
    }

    /// How a joint is when its other side is like this.
    pub fn joint(&self, joint: usize, there: Transform) -> Transform {
        match self.joints[joint].1 {
            How::Seen { before, rest, .. } => Transform {
                translation: rest[1] + before.rotate_vec3(self.place(there.translation - rest[0])),
                rotation: self.rotation(joint, there.rotation),
                scale: there.scale,
            },
            How::Same => there,
        }
    }

    pub fn pose(&self, pose: &mut [Transform]) {
        for joint in 0..self.joints.len() {
            let side = self.other(joint);
            if side >= joint {
                let (here, there) = (pose[joint], pose[side]);
                pose[side] = self.joint(side, here);
                pose[joint] = self.joint(joint, there);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_tell_their_other_side() {
        for (a, b) in [
            ("hand_l", "hand_r"),
            ("Arm.L", "Arm.R"),
            ("Arm.L.001", "Arm.R.001"),
            ("mixamorig:LeftForeArm", "mixamorig:RightForeArm"),
            ("lShin", "rShin"),
            ("Bip01 L Thigh", "Bip01 R Thigh"),
            ("L_Leg", "R_Leg"),
            ("LLeg", "RLeg"),
            ("FootL", "FootR"),
            ("index_01_l", "index_01_r"),
            ("shape mouthSmileLeft", "shape mouthSmileRight"),
            ("step left", "step right"),
        ] {
            for (from, to) in [(a, b), (b, a)] {
                let other = other_side(from, |name| name == a || name == b);
                assert_eq!(other.as_deref(), Some(to), "{from}");
            }
        }
        // With any name to choose from these still have no other side.
        for name in ["spine", "ball", "collar", "tail", "Lower", "ALT", "hair"] {
            assert_eq!(other_side(name, |_| true), None, "{name}");
        }
    }
}
