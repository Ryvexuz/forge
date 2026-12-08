//! Rig controls and constraint solvers (CopyRotation, AimAt, FloorContact, TwoBoneIk).

use std::fmt;

use crate::skeleton::{LocalPose, Quat, RigError, Skeleton, Vec3};

#[derive(Debug, Clone, PartialEq)]
pub enum RigConstraint {
    CopyRotation {
        driven: usize,
        source: usize,
        influence: f64,
    },
    AimAt {
        bone: usize,
        local_forward: Vec3,
        world_target: Vec3,
    },
    FloorContact {
        bone: usize,
        floor_y: f64,
    },
    TwoBoneIk {
        upper: usize,
        lower: usize,
        end: usize,
        world_target: Vec3,
        pole_dir: Vec3,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConstraintError {
    Rig(RigError),
    InvalidConstraint(&'static str),
}

impl fmt::Display for ConstraintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rig(e) => write!(f, "{e}"),
            Self::InvalidConstraint(m) => write!(f, "invalid rig constraint: {m}"),
        }
    }
}

impl std::error::Error for ConstraintError {}

impl From<RigError> for ConstraintError {
    fn from(v: RigError) -> Self {
        Self::Rig(v)
    }
}

pub fn apply_constraints(
    skel: &Skeleton,
    locals: &mut [LocalPose],
    constraints: &[RigConstraint],
) -> Result<(), ConstraintError> {
    if locals.len() != skel.bones.len() {
        return Err(ConstraintError::InvalidConstraint("pose length mismatch"));
    }
    for c in constraints {
        match c {
            RigConstraint::CopyRotation {
                driven,
                source,
                influence,
            } => {
                if *driven >= skel.bones.len()
                    || *source >= skel.bones.len()
                    || *driven == *source
                    || !influence.is_finite()
                    || !(0.0..=1.0).contains(influence)
                {
                    return Err(ConstraintError::InvalidConstraint("CopyRotation"));
                }
                locals[*driven].rot = locals[*driven].rot.slerp(locals[*source].rot, *influence);
            }
            RigConstraint::AimAt {
                bone,
                local_forward,
                world_target,
            } => {
                if *bone >= skel.bones.len()
                    || !local_forward.is_finite()
                    || !world_target.is_finite()
                {
                    return Err(ConstraintError::InvalidConstraint("AimAt"));
                }
                let world = skel.eval_world_poses(locals)?;
                let bpos = world[*bone].pos;
                let fwd_w = world[*bone]
                    .rot
                    .rotate_vec(*local_forward)
                    .normalized()
                    .ok_or(ConstraintError::InvalidConstraint("AimAt forward zero"))?;
                let desired = world_target
                    .vsub(bpos)
                    .normalized()
                    .ok_or(ConstraintError::InvalidConstraint("AimAt target coincident"))?;
                let delta_w = quat_from_to(fwd_w, desired);
                let new_world_rot = delta_w.mul(world[*bone].rot).normalized().unwrap();
                let parent_rot = match skel.bones[*bone].parent {
                    Some(p) => world[p].rot,
                    None => Quat::IDENTITY,
                };
                locals[*bone].rot = parent_rot
                    .conjugate()
                    .mul(new_world_rot)
                    .normalized()
                    .unwrap();
            }
            RigConstraint::FloorContact { bone, floor_y } => {
                if *bone >= skel.bones.len() || !floor_y.is_finite() {
                    return Err(ConstraintError::InvalidConstraint("FloorContact"));
                }
                let world = skel.eval_world_poses(locals)?;
                if world[*bone].pos.y < *floor_y {
                    let lift = *floor_y - world[*bone].pos.y;
                    if let Some(p) = skel.bones[*bone].parent {
                        let inv_parent = world[p].rot.conjugate();
                        locals[*bone].pos = locals[*bone].pos.vadd(inv_parent.rotate_vec(Vec3::new(0.0, lift, 0.0)));
                    } else {
                        locals[*bone].pos.y += lift;
                    }
                }
            }
            RigConstraint::TwoBoneIk {
                upper,
                lower,
                end,
                world_target,
                pole_dir,
            } => {
                if *upper >= skel.bones.len()
                    || *lower >= skel.bones.len()
                    || *end >= skel.bones.len()
                    || !world_target.is_finite()
                    || !pole_dir.is_finite()
                {
                    return Err(ConstraintError::InvalidConstraint("TwoBoneIk"));
                }
                solve_two_bone_ik(skel, locals, *upper, *lower, *end, *world_target, *pole_dir)?;
            }
        }
    }
    Ok(())
}

/// Analytic 2-bone IK solver positioning `end` onto `world_target` with knee pole plane `pole_dir`.
pub fn solve_two_bone_ik(
    skel: &Skeleton,
    locals: &mut [LocalPose],
    upper: usize,
    lower: usize,
    end: usize,
    world_target: Vec3,
    pole_dir: Vec3,
) -> Result<(), ConstraintError> {
    if skel.bones[lower].parent != Some(upper) || skel.bones[end].parent != Some(lower) {
        return Err(ConstraintError::InvalidConstraint("TwoBoneIk requires upper->lower->end chain"));
    }

    // Reset local orientations along the IK chain to rest so plane alignment is canonical
    locals[upper].rot = skel.bones[upper].rest_local_rot;
    locals[lower].rot = skel.bones[lower].rest_local_rot;
    let world = skel.eval_world_poses(locals)?;
    let hip_pos = world[upper].pos;
    let knee_pos = world[lower].pos;
    let foot_pos = world[end].pos;

    let l1 = knee_pos.vsub(hip_pos).length();
    let l2 = foot_pos.vsub(knee_pos).length();
    if l1 <= 1e-6 || l2 <= 1e-6 {
        return Err(ConstraintError::InvalidConstraint("zero bone length in IK"));
    }

    let to_target = world_target.vsub(hip_pos);
    let raw_dist = to_target.length();
    if raw_dist <= 1e-9 {
        return Err(ConstraintError::InvalidConstraint("IK target coincident with root"));
    }
    let min_reach = (l1 - l2).abs() + 1e-4;
    let max_reach = (l1 + l2) - 1e-4;
    let dist = raw_dist.clamp(min_reach, max_reach);
    let dir = to_target.scale(1.0 / raw_dist);

    // Orthonormal bend basis (dir, bend_perp) in the plane defined by target and pole_dir
    let pole_proj = pole_dir.vsub(dir.scale(pole_dir.dot(dir)));
    let bend_perp = pole_proj
        .normalized()
        .unwrap_or_else(|| Vec3::new(0.0, 0.0, 1.0));
    let plane_normal = dir.cross(bend_perp).normalized().unwrap();

    // Law of cosines for hip offset angle alpha and exterior knee bend angle (pi - gamma)
    let cos_alpha = ((l1 * l1 + dist * dist - l2 * l2) / (2.0 * l1 * dist)).clamp(-1.0, 1.0);
    let sin_alpha = (1.0 - cos_alpha * cos_alpha).max(0.0).sqrt();
    let upper_dir_world = dir.scale(cos_alpha).vadd(bend_perp.scale(sin_alpha));

    // Align `upper` rest local bone vector to `upper_dir_world`
    let parent_world_rot = match skel.bones[upper].parent {
        Some(p) => world[p].rot,
        None => Quat::IDENTITY,
    };
    let rest_upper_dir_world = world[upper]
        .rot
        .rotate_vec(locals[lower].pos)
        .normalized()
        .unwrap();
    let q_align = quat_from_to(rest_upper_dir_world, upper_dir_world);
    let new_upper_world_rot = q_align.mul(world[upper].rot).normalized().unwrap();
    locals[upper].rot = parent_world_rot
        .conjugate()
        .mul(new_upper_world_rot)
        .normalized()
        .unwrap();

    // Solve `lower` rotation so child end effector vector aligns to (world_target_clamped - knee_world)
    let world_mid = skel.eval_world_poses(locals)?;
    let clamped_target = hip_pos.vadd(dir.scale(dist));
    let desired_lower_dir = clamped_target.vsub(world_mid[lower].pos).normalized().unwrap();
    let current_lower_dir = world_mid[lower]
        .rot
        .rotate_vec(locals[end].pos)
        .normalized()
        .unwrap();
    let q_knee = quat_from_to(current_lower_dir, desired_lower_dir);
    let new_lower_world_rot = q_knee.mul(world_mid[lower].rot).normalized().unwrap();
    locals[lower].rot = world_mid[upper]
        .rot
        .conjugate()
        .mul(new_lower_world_rot)
        .normalized()
        .unwrap();

    let _ = plane_normal;
    Ok(())
}

#[must_use]
pub fn quat_from_to(from: Vec3, to: Vec3) -> Quat {
    let a = from.normalized().unwrap_or(Vec3::new(0.0, 1.0, 0.0));
    let b = to.normalized().unwrap_or(Vec3::new(0.0, 1.0, 0.0));
    let dot = a.dot(b).clamp(-1.0, 1.0);
    if dot > 0.999_999_999 {
        return Quat::IDENTITY;
    }
    if dot < -0.999_999 {
        let ortho = if a.x.abs() < 0.8 {
            a.cross(Vec3::new(1.0, 0.0, 0.0))
        } else {
            a.cross(Vec3::new(0.0, 1.0, 0.0))
        };
        return Quat::from_axis_angle(ortho, std::f64::consts::PI);
    }
    let axis = a.cross(b);
    Quat {
        x: axis.x,
        y: axis.y,
        z: axis.z,
        w: 1.0 + dot,
    }
    .normalized()
    .unwrap_or(Quat::IDENTITY)
}
