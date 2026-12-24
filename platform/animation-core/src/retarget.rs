//! Carries a pose from one skeleton to another with different proportions and
//! joint axes.
//!
//! Each mapped joint is turned, in model space, by as much as its source joint
//! has turned from rest; bone lengths stay the target's. Both rest poses have
//! to show the same stance (both T-poses, say), and joint scales are ignored.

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
    /// `(source, target)` joint whose travel from rest is copied.
    hips: Option<(usize, usize)>,
    scale: f64,
    source_rest: Vec<Placed>,
    target_rest: Vec<Placed>,
    source_now: Vec<Placed>,
    target_now: Vec<Placed>,
}

impl Retargeter {
    /// `joints` pairs `(source name, target name)`. Unpaired target joints keep
    /// their rest rotation under their parent. `hips` names the pair that also
    /// carries translation, scaled by the ratio of their rest heights.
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
        Ok(Self {
            source_now: source_rest.clone(),
            target_now: target_rest.clone(),
            source: source.clone(),
            target: target.clone(),
            map,
            hips,
            scale,
            source_rest,
            target_rest,
        })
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
                local.rotation = (to_parent * turned * self.target_rest[i].0).normalized();
            }
            if let Some((s, _)) = self.hips.filter(|h| h.1 == i) {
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
