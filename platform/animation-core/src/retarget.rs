//! Carries a pose from one skeleton to another with different proportions and
//! joint axes.
//!
//! Each mapped joint is turned, in model space, by as much as its source joint
//! has turned from rest; bone lengths stay the target's. Both rest poses have
//! to show the same stance (both T-poses, say), or [`Retargeter::match_stance`]
//! has to make up for the difference. Joint scales are ignored.

use crate::AnimError;
use crate::math::{Quat, Transform, Vec3};
use crate::skeleton::{Pose, Skeleton};

/// Model-space rotation and position of a joint.
type Placed = (Quat, Vec3);

fn place(parent: Option<Placed>, local: Transform) -> Placed {
    let (rotation, position) = parent.unwrap_or((Quat::IDENTITY, Vec3::ZERO));
    (
        (rotation * local.rotation).normalized(),
        position + rotation.rotate_vec3(local.translation),
    )
}

fn rest_placement(skeleton: &Skeleton) -> Vec<Placed> {
    let mut out: Vec<Placed> = Vec::with_capacity(skeleton.joints.len());
    for joint in &skeleton.joints {
        out.push(place(joint.parent.map(|p| out[p]), joint.rest));
    }
    out
}

fn named(skeleton: &Skeleton, name: &str, which: &str) -> Result<usize, AnimError> {
    skeleton.joint_index(name).ok_or_else(|| {
        AnimError::InvalidInput(format!(
            "retarget: the {which} skeleton has no joint '{name}'"
        ))
    })
}

/// A source-to-target joint mapping, ready to convert poses without allocating.
#[derive(Debug, Clone)]
pub struct Retargeter {
    source: Skeleton,
    target: Skeleton,
    /// Source joint for each target joint.
    map: Vec<Option<usize>>,
    /// Target joints whose travel from rest is copied: the hips and what is
    /// mapped above them.
    travels: Vec<bool>,
    scale: f64,
    /// How each target joint is turned while the source rests.
    stance: Vec<Quat>,
    source_rest: Vec<Placed>,
    target_rest: Vec<Placed>,
    source_now: Vec<Placed>,
    target_now: Vec<Placed>,
}

impl Retargeter {
    /// `joints` pairs `(source name, target name)`. Unpaired target joints keep
    /// their rest rotation under their parent. `hips` names the pair that also
    /// carries translation, scaled by the ratio of their rest heights. Joints
    /// above the hips, such as a root for the way of the whole figure, do too.
    pub fn new(
        source: &Skeleton,
        target: &Skeleton,
        joints: &[(&str, &str)],
        hips: Option<(&str, &str)>,
    ) -> Result<Self, AnimError> {
        let mut map = vec![None; target.joints.len()];
        for &(from, to) in joints {
            let from = named(source, from, "source")?;
            let slot = &mut map[named(target, to, "target")?];
            if slot.replace(from).is_some() {
                return Err(AnimError::InvalidInput(format!(
                    "retarget: target joint '{to}' is mapped twice"
                )));
            }
        }
        let source_rest = rest_placement(source);
        let target_rest = rest_placement(target);
        let hips = hips
            .map(|(from, to)| {
                Ok::<_, AnimError>((named(source, from, "source")?, named(target, to, "target")?))
            })
            .transpose()?;
        let scale = match hips {
            Some((s, t)) => {
                let (a, b) = (source_rest[s].1.y, target_rest[t].1.y);
                if a <= 0.0 || b <= 0.0 {
                    return Err(AnimError::InvalidInput(
                        "retarget: the hips must rest above the ground in both skeletons".into(),
                    ));
                }
                b / a
            }
            None => 1.0,
        };
        let mut travels = vec![false; target.joints.len()];
        let mut next = hips.map(|(_, to)| to);
        while let Some(to) = next {
            travels[to] = map[to].is_some();
            next = target.joints[to].parent;
        }
        Ok(Self {
            stance: target_rest.iter().map(|rest| rest.0).collect(),
            source_now: source_rest.clone(),
            target_now: target_rest.clone(),
            source: source.clone(),
            target: target.clone(),
            map,
            travels,
            scale,
            source_rest,
            target_rest,
        })
    }

    /// Turns the limbs of the target to where those of the source point at
    /// rest, so that arms held down go along with arms held out. Feet stay
    /// flat on the ground as they are: joints lower than a sixth of the way
    /// from the lowest joint to the highest that travels keep their rest.
    pub fn match_stance(&mut self) {
        let height = |i: usize| self.target_rest[i].1.y;
        let all = 0..self.target.joints.len();
        let lowest = all.clone().map(height).fold(f64::INFINITY, f64::min);
        let hips = all.clone().filter(|i| self.travels[*i]).map(height);
        let low = lowest + (hips.fold(lowest, f64::max) - lowest) / 6.0;

        // The mapped joints next below each joint, with others left out.
        let mut below = vec![Vec::new(); all.len()];
        for i in all.clone().filter(|i| self.map[*i].is_some()) {
            let mut above = self.target.joints[i].parent;
            while let Some(parent) = above {
                if self.map[parent].is_some() {
                    below[parent].push(i);
                    break;
                }
                above = self.target.joints[parent].parent;
            }
        }
        let mut turns: Vec<Quat> = Vec::with_capacity(below.len());
        for i in all {
            let parent = self.target.joints[i].parent;
            let mut turn = parent.map_or(Quat::IDENTITY, |parent| turns[parent]);
            if let (Some(from), [child]) = (self.map[i], below[i].as_slice())
                && let Some(child_from) = self.map[*child]
            {
                let here = turn.rotate_vec3(self.target_rest[*child].1 - self.target_rest[i].1);
                let there = self.source_rest[child_from].1 - self.source_rest[from].1;
                if here.length() > 1e-9 && there.length() > 1e-9 {
                    let arc = Quat::from_rotation_arc(here.normalize(), there.normalize());
                    turn = (arc * turn).normalized();
                }
            }
            if height(i) < low {
                turn = Quat::IDENTITY;
            }
            self.stance[i] = (turn * self.target_rest[i].0).normalized();
            turns.push(turn);
        }
    }

    /// Target size over source size, measured at the hips. Multiply root motion
    /// translation by this.
    pub fn scale(&self) -> f64 {
        self.scale
    }

    /// Writes the target pose showing `pose` of the source skeleton.
    pub fn apply(&mut self, pose: &Pose, out: &mut Pose) -> Result<(), AnimError> {
        if pose.locals.len() != self.source.joints.len()
            || out.locals.len() != self.target.joints.len()
        {
            return Err(AnimError::InvalidInput(
                "retarget: a pose does not match its skeleton".into(),
            ));
        }
        for (i, joint) in self.source.joints.iter().enumerate() {
            let parent = joint.parent.map(|p| self.source_now[p]);
            self.source_now[i] = place(parent, pose.locals[i]);
        }
        for (i, joint) in self.target.joints.iter().enumerate() {
            let parent = joint.parent.map(|p| self.target_now[p]);
            let (parent_rotation, parent_position) = parent.unwrap_or((Quat::IDENTITY, Vec3::ZERO));
            let to_parent = parent_rotation.conjugate();
            let mut local = joint.rest;
            if let Some(s) = self.map[i] {
                let turned = self.source_now[s].0 * self.source_rest[s].0.conjugate();
                local.rotation = (to_parent * turned * self.stance[i]).normalized();
            }
            if let Some(s) = self.map[i].filter(|_| self.travels[i]) {
                let travel = self.source_now[s].1 - self.source_rest[s].1;
                let wanted = self.target_rest[i].1 + travel * self.scale;
                local.translation = to_parent.rotate_vec3(wanted - parent_position);
            }
            self.target_now[i] = place(parent, local);
            out.locals[i] = local;
        }
        Ok(())
    }
}
