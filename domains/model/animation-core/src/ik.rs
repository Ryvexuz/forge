//! Analytic two-bone inverse kinematics and slope-aware bipedal foot placement.

use crate::math::{Mat4, Quat, Vec3};
use crate::skeleton::{Pose, Skeleton};
use crate::AnimError;

/// Result of solving a 2-bone chain (`root -> mid -> end`) toward a target point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TwoBoneSolution {
    pub mid_pos: Vec3,
    pub end_pos: Vec3,
    pub upper_dir: Vec3,
    pub lower_dir: Vec3,
    pub clamped: bool,
}

/// Solves a 2-bone analytic IK chain in 3D using the law of cosines and an explicit pole direction.
pub fn solve_two_bone_ik(
    root: Vec3,
    mid: Vec3,
    end: Vec3,
    target: Vec3,
    pole_hint: Vec3,
) -> Result<TwoBoneSolution, AnimError> {
    if !root.is_finite() || !mid.is_finite() || !end.is_finite() || !target.is_finite() || !pole_hint.is_finite() {
        return Err(AnimError::NonFinite("IK input contains non-finite coordinates".into()));
    }
    let l1 = (mid - root).length();
    let l2 = (end - mid).length();
    if l1 <= 1e-9 || l2 <= 1e-9 {
        return Err(AnimError::InvalidInput("IK bone lengths must be positive".into()));
    }

    let to_target = target - root;
    let raw_dist = to_target.length();
    let dir = if raw_dist > 1e-12 {
        to_target / raw_dist
    } else {
        (end - root).try_normalize(1e-12).unwrap_or(Vec3::new(0.0, -1.0, 0.0))
    };

    let min_reach = (l1 - l2).abs() + 1e-7;
    let max_reach = l1 + l2 - 1e-7;
    let clamped = raw_dist < min_reach || raw_dist > max_reach;
    let dist = raw_dist.clamp(min_reach, max_reach);

    // Project pole hint orthogonal to root->target direction to determine bend normal.
    let mut bend = pole_hint - dir * pole_hint.dot(dir);
    if bend.length_sq() <= 1e-14 {
        let fallback_axis = if dir.x.abs() < 0.9 {
            Vec3::new(1.0, 0.0, 0.0)
        } else {
            Vec3::new(0.0, 0.0, 1.0)
        };
        bend = dir.cross(fallback_axis);
    }
    let bend_dir = bend.try_normalize(1e-12).unwrap_or(Vec3::new(0.0, 0.0, 1.0));

    // Law of cosines for the triangle with sides l1, l2, and dist.
    let cos_hip = ((l1 * l1 + dist * dist - l2 * l2) / (2.0 * l1 * dist)).clamp(-1.0, 1.0);
    let sin_hip = (1.0 - cos_hip * cos_hip).max(0.0).sqrt();

    let upper_dir = (dir * cos_hip + bend_dir * sin_hip).try_normalize(1e-12).unwrap_or(dir);
    let mid_pos = root + upper_dir * l1;
    let resolved_end = root + dir * dist;
    let lower_dir = (resolved_end - mid_pos).try_normalize(1e-12).unwrap_or(upper_dir);
    let end_pos = mid_pos + lower_dir * l2;

    Ok(TwoBoneSolution {
        mid_pos,
        end_pos,
        upper_dir,
        lower_dir,
        clamped,
    })
}

/// Terrain height query at world `(x, z)`.
pub trait Heightfield {
    fn height_at(&self, x: f64, z: f64) -> f64;
}

/// Planar ramp sloped along `+Z` by `slope_deg` degrees (`y = z * tan(slope)`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlopeTerrain {
    pub slope_deg: f64,
}

impl Heightfield for SlopeTerrain {
    fn height_at(&self, _x: f64, z: f64) -> f64 {
        z * self.slope_deg.to_radians().tan()
    }
}

/// Identifies the three joints forming one leg (`hip -> knee -> ankle`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LegChain {
    pub hip: usize,
    pub knee: usize,
    pub ankle: usize,
}

/// Horizontal stance anchors used to prevent foot slip while planted.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StanceLock {
    pub left_anchor: Option<Vec3>,
    pub right_anchor: Option<Vec3>,
}

/// Summary errors reported by `apply_foot_ik`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FootIkReport {
    pub max_ground_error: f64,
    pub max_stance_slip: f64,
    pub pelvis_offset_y: f64,
}

fn solve_leg_pose(
    skeleton: &Skeleton,
    pose: &mut Pose,
    world: &[Mat4],
    leg: LegChain,
    target_ankle: Vec3,
    pole_world: Vec3,
) -> Result<(), AnimError> {
    let hip_world = world[leg.hip].translation();
    let knee_world = world[leg.knee].translation();
    let ankle_world = world[leg.ankle].translation();

    let sol = solve_two_bone_ik(hip_world, knee_world, ankle_world, target_ankle, pole_world)?;

    let rest_hip_dir = skeleton.joints[leg.knee]
        .rest
        .translation
        .try_normalize(1e-12)
        .unwrap_or(Vec3::new(0.0, -1.0, 0.0));
    let rest_knee_dir = skeleton.joints[leg.ankle]
        .rest
        .translation
        .try_normalize(1e-12)
        .unwrap_or(Vec3::new(0.0, -1.0, 0.0));

    let hip_parent_rot = match skeleton.joints[leg.hip].parent {
        Some(p) => world[p].to_rotation_quat(),
        None => Quat::IDENTITY,
    };
    let target_hip_local_dir = hip_parent_rot.conjugate().rotate_vec3(sol.upper_dir);
    pose.locals[leg.hip].rotation = Quat::from_rotation_arc(rest_hip_dir, target_hip_local_dir);

    let new_hip_world_rot = (hip_parent_rot * pose.locals[leg.hip].rotation).normalized();
    let target_knee_local_dir = new_hip_world_rot.conjugate().rotate_vec3(sol.lower_dir);
    pose.locals[leg.knee].rotation = Quat::from_rotation_arc(rest_knee_dir, target_knee_local_dir);
    Ok(())
}

/// Identifies the legs, pelvis root, and sole height offset for bipedal foot IK.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BipedFootConfig {
    pub pelvis_joint: usize,
    pub left: LegChain,
    pub right: LegChain,
    pub sole_offset: f64,
}

/// Applies pelvis vertical compensation, stance horizontal locking, and two-bone foot IK on slopes.
pub fn apply_foot_ik(
    skeleton: &Skeleton,
    pose: &mut Pose,
    terrain: &dyn Heightfield,
    cfg: BipedFootConfig,
    left_stance: bool,
    right_stance: bool,
    stance_lock: &mut StanceLock,
) -> Result<FootIkReport, AnimError> {
    let world = skeleton.compute_world_transforms(pose)?;
    let l_chain = cfg.left;
    let r_chain = cfg.right;
    let l_stance = left_stance;
    let r_stance = right_stance;
    let pelvis_joint = cfg.pelvis_joint;
    let sole_offset = cfg.sole_offset;

    let target_for_side = |chain: LegChain, is_stance: bool, anchor: &mut Option<Vec3>| -> (Vec3, f64) {
        let ankle = world[chain.ankle].translation();
        if is_stance {
            let locked = match *anchor {
                Some(prev) => prev,
                None => {
                    let pt = Vec3::new(ankle.x, terrain.height_at(ankle.x, ankle.z) + sole_offset, ankle.z);
                    *anchor = Some(pt);
                    pt
                }
            };
            let ground_y = terrain.height_at(locked.x, locked.z) + sole_offset;
            (Vec3::new(locked.x, ground_y, locked.z), ground_y)
        } else {
            *anchor = None;
            let ground_y = terrain.height_at(ankle.x, ankle.z) + sole_offset;
            let target_y = ankle.y.max(ground_y);
            (Vec3::new(ankle.x, target_y, ankle.z), ground_y)
        }
    };

    let (l_target, l_ground) = target_for_side(l_chain, l_stance, &mut stance_lock.left_anchor);
    let (r_target, r_ground) = target_for_side(r_chain, r_stance, &mut stance_lock.right_anchor);

    // Adjust pelvis height if either stance/clamped leg target sits beyond safe reach.
    let mut pelvis_shift_y = 0.0f64;
    for (chain, tgt, is_stance) in [
        (l_chain, l_target, l_stance),
        (r_chain, r_target, r_stance),
    ] {
        if !is_stance {
            continue;
        }
        let hip = world[chain.hip].translation();
        let knee = world[chain.knee].translation();
        let ankle = world[chain.ankle].translation();
        let max_safe = ((knee - hip).length() + (ankle - knee).length()) * 0.98;
        let dx = tgt.x - hip.x;
        let dz = tgt.z - hip.z;
        let horiz_sq = dx * dx + dz * dz;
        if max_safe * max_safe > horiz_sq {
            let max_dy = (max_safe * max_safe - horiz_sq).sqrt();
            let hip_needed_y = tgt.y + max_dy * 0.92;
            let diff = hip_needed_y - hip.y;
            if diff < pelvis_shift_y {
                pelvis_shift_y = diff;
            }
        }
    }

    if pelvis_shift_y != 0.0 {
        pose.locals[pelvis_joint].translation.y += pelvis_shift_y;
    }

    let adjusted_world = skeleton.compute_world_transforms(pose)?;
    let pole = Vec3::new(0.0, 0.25, 1.0);
    solve_leg_pose(skeleton, pose, &adjusted_world, l_chain, l_target, pole)?;
    solve_leg_pose(skeleton, pose, &adjusted_world, r_chain, r_target, pole)?;

    let final_world = skeleton.compute_world_transforms(pose)?;
    let l_final = final_world[l_chain.ankle].translation();
    let r_final = final_world[r_chain.ankle].translation();

    let mut max_ground_error = 0.0f64;
    let mut max_stance_slip = 0.0f64;

    if l_stance {
        max_ground_error = max_ground_error.max((l_final.y - l_ground).abs());
        if let Some(a) = stance_lock.left_anchor {
            let slip = ((l_final.x - a.x).powi(2) + (l_final.z - a.z).powi(2)).sqrt();
            max_stance_slip = max_stance_slip.max(slip);
        }
    } else if l_final.y < l_ground {
        max_ground_error = max_ground_error.max(l_ground - l_final.y);
    }

    if r_stance {
        max_ground_error = max_ground_error.max((r_final.y - r_ground).abs());
        if let Some(a) = stance_lock.right_anchor {
            let slip = ((r_final.x - a.x).powi(2) + (r_final.z - a.z).powi(2)).sqrt();
            max_stance_slip = max_stance_slip.max(slip);
        }
    } else if r_final.y < r_ground {
        max_ground_error = max_ground_error.max(r_ground - r_final.y);
    }

    Ok(FootIkReport {
        max_ground_error,
        max_stance_slip,
        pelvis_offset_y: pelvis_shift_y,
    })
}
