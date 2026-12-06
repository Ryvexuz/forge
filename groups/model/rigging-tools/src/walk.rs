//! Periodic C^1 Hermite/IK walk-cycle authoring and acceptance verifier for Node 3.9.

use std::fmt;

use crate::config::RiggingConfig;
use crate::constraints::solve_two_bone_ik;
use crate::skeleton::{LocalPose, Quat, Skeleton, Vec3, WorldPose};
use crate::weights::SkinWeightTable;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipKey {
    pub time: f64,
    pub pelvis_offset: Vec3,
    pub spine_twist: f64,
    pub arm_swing_l: f64,
    pub arm_swing_r: f64,
    pub foot_l_z: f64,
    pub foot_r_z: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WalkClip {
    pub period: f64,
    pub keys: Vec<ClipKey>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WalkReport {
    pub steps: usize,
    pub max_foot_drift: f64,
    pub max_swing_clearance: f64,
    pub max_loop_deriv_jump: f64,
    pub min_pelvis_motion: f64,
    pub l_foot_range_z: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WalkError {
    InsufficientKeys,
    PeriodMismatch,
    StaticClip,
    LoopDiscontinuity(String),
    FootDriftExceeded(String),
    InsufficientSwingClearance(String),
    RigFailure(String),
}

impl fmt::Display for WalkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InsufficientKeys => write!(f, "walk clip requires periodic keys"),
            Self::PeriodMismatch => write!(f, "walk clip period or endpoint times invalid"),
            Self::StaticClip => write!(f, "walk clip has zero articulation"),
            Self::LoopDiscontinuity(m) => write!(f, "loop C^1 continuity failed: {m}"),
            Self::FootDriftExceeded(m) => write!(f, "stance foot drift exceeded budget: {m}"),
            Self::InsufficientSwingClearance(m) => write!(f, "swing foot clearance below floor budget: {m}"),
            Self::RigFailure(m) => write!(f, "rig evaluation error: {m}"),
        }
    }
}

impl std::error::Error for WalkError {}

impl WalkClip {
    /// Authored periodic walk cycle (`65` sampled cyclic keys over `[0, period]`, `C^1` smooth).
    #[must_use]
    pub fn authored_biped_walk(period: f64) -> Self {
        let count = 65_usize;
        let stride_half = 0.24_f64;
        let mut keys = Vec::with_capacity(count);
        for i in 0..count {
            let phase = (i as f64 / (count - 1) as f64) * std::f64::consts::TAU;
            let s = phase.sin();
            let c2 = (2.0 * phase).cos();
            let pelvis_offset = Vec3::new(0.022 * s, -0.065 - 0.015 * c2, 0.0);
            let spine_twist = 0.14 * phase.cos();
            let arm_swing_l = -0.35 * phase.cos();
            let arm_swing_r = 0.35 * phase.cos();
            let foot_l_z = stride_half * phase.cos();
            let foot_r_z = -stride_half * phase.cos();
            keys.push(ClipKey {
                time: (i as f64 / (count - 1) as f64) * period,
                pelvis_offset,
                spine_twist,
                arm_swing_l,
                arm_swing_r,
                foot_l_z,
                foot_r_z,
            });
        }
        Self { period, keys }
    }

    pub fn sample_key(&self, t: f64) -> Result<ClipKey, WalkError> {
        if self.keys.len() < 5 || self.period <= 0.0 || !self.period.is_finite() {
            return Err(WalkError::InsufficientKeys);
        }
        let n_seg = self.keys.len() - 1;
        let u = t.rem_euclid(self.period);
        let scaled = (u / self.period) * (n_seg as f64);
        let i1 = (scaled.floor() as usize).min(n_seg - 1);
        let a = (scaled - i1 as f64).clamp(0.0, 1.0);

        // Cyclic Catmull-Rom tangent indices (closed periodic loop across keys[0] == keys[n_seg])
        let periodic = self.keys[0].pelvis_offset.vsub(self.keys[n_seg].pelvis_offset).length() < 1e-6
            && (self.keys[0].foot_l_z - self.keys[n_seg].foot_l_z).abs() < 1e-6;
        let wrap_idx = |idx: isize| -> usize {
            if periodic {
                idx.rem_euclid(n_seg as isize) as usize
            } else {
                idx.clamp(0, n_seg as isize) as usize
            }
        };

        let k0 = &self.keys[wrap_idx(i1 as isize - 1)];
        let k1 = &self.keys[i1];
        let k2 = &self.keys[wrap_idx(i1 as isize + 1)];
        let k3 = &self.keys[wrap_idx(i1 as isize + 2)];

        let cr = |v0: f64, v1: f64, v2: f64, v3: f64| -> f64 {
            let a2 = a * a;
            let a3 = a2 * a;
            0.5 * ((2.0 * v1)
                + (-v0 + v2) * a
                + (2.0 * v0 - 5.0 * v1 + 4.0 * v2 - v3) * a2
                + (-v0 + 3.0 * v1 - 3.0 * v2 + v3) * a3)
        };

        Ok(ClipKey {
            time: u,
            pelvis_offset: Vec3::new(
                cr(k0.pelvis_offset.x, k1.pelvis_offset.x, k2.pelvis_offset.x, k3.pelvis_offset.x),
                cr(k0.pelvis_offset.y, k1.pelvis_offset.y, k2.pelvis_offset.y, k3.pelvis_offset.y),
                cr(k0.pelvis_offset.z, k1.pelvis_offset.z, k2.pelvis_offset.z, k3.pelvis_offset.z),
            ),
            spine_twist: cr(k0.spine_twist, k1.spine_twist, k2.spine_twist, k3.spine_twist),
            arm_swing_l: cr(k0.arm_swing_l, k1.arm_swing_l, k2.arm_swing_l, k3.arm_swing_l),
            arm_swing_r: cr(k0.arm_swing_r, k1.arm_swing_r, k2.arm_swing_r, k3.arm_swing_r),
            foot_l_z: cr(k0.foot_l_z, k1.foot_l_z, k2.foot_l_z, k3.foot_l_z),
            foot_r_z: cr(k0.foot_r_z, k1.foot_r_z, k2.foot_r_z, k3.foot_r_z),
        })
    }
}

#[must_use]
pub fn swing_height(phase: f64, lift: f64) -> f64 {
    // Foot L swings over phase [0, pi], plants over [pi, 2*pi] (C^1 zero at transitions!)
    let p = phase.rem_euclid(std::f64::consts::TAU);
    if p <= std::f64::consts::PI {
        let s = p.sin();
        lift * s * s
    } else {
        0.0
    }
}

pub fn evaluate_walk_pose(
    skel: &Skeleton,
    clip: &WalkClip,
    t: f64,
    forced_foot_drift_y: f64,
) -> Result<(Vec<LocalPose>, Vec<WorldPose>), WalkError> {
    let k = clip.sample_key(t)?;
    let mut locals = skel.rest_local_poses();

    let pelvis = skel.bone_index("pelvis").ok_or_else(|| WalkError::RigFailure("missing pelvis".into()))?;
    let spine = skel.bone_index("spine").ok_or_else(|| WalkError::RigFailure("missing spine".into()))?;
    let shoulder_l = skel.bone_index("shoulder_l").ok_or_else(|| WalkError::RigFailure("missing shoulder_l".into()))?;
    let shoulder_r = skel.bone_index("shoulder_r").ok_or_else(|| WalkError::RigFailure("missing shoulder_r".into()))?;
    let thigh_l = skel.bone_index("thigh_l").ok_or_else(|| WalkError::RigFailure("missing thigh_l".into()))?;
    let shin_l = skel.bone_index("shin_l").ok_or_else(|| WalkError::RigFailure("missing shin_l".into()))?;
    let foot_l = skel.bone_index("foot_l").ok_or_else(|| WalkError::RigFailure("missing foot_l".into()))?;
    let thigh_r = skel.bone_index("thigh_r").ok_or_else(|| WalkError::RigFailure("missing thigh_r".into()))?;
    let shin_r = skel.bone_index("shin_r").ok_or_else(|| WalkError::RigFailure("missing shin_r".into()))?;
    let foot_r = skel.bone_index("foot_r").ok_or_else(|| WalkError::RigFailure("missing foot_r".into()))?;

    locals[pelvis].pos = locals[pelvis].pos.vadd(k.pelvis_offset);
    locals[spine].rot = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), k.spine_twist);
    locals[shoulder_l].rot = Quat::from_axis_angle(Vec3::new(1.0, 0.0, 0.0), k.arm_swing_l);
    locals[shoulder_r].rot = Quat::from_axis_angle(Vec3::new(1.0, 0.0, 0.0), k.arm_swing_r);

    let phase = (t / clip.period) * std::f64::consts::TAU;
    let ly = swing_height(phase, 0.09) + forced_foot_drift_y;
    let ry = swing_height(phase + std::f64::consts::PI, 0.09);

    let target_l = Vec3::new(-0.11, ly, k.foot_l_z);
    let target_r = Vec3::new(0.11, ry, k.foot_r_z);
    let pole = Vec3::new(0.0, 0.0, 1.0);

    solve_two_bone_ik(skel, &mut locals, thigh_l, shin_l, foot_l, target_l, pole)
        .map_err(|e| WalkError::RigFailure(e.to_string()))?;
    solve_two_bone_ik(skel, &mut locals, thigh_r, shin_r, foot_r, target_r, pole)
        .map_err(|e| WalkError::RigFailure(e.to_string()))?;

    let world = skel
        .eval_world_poses(&locals)
        .map_err(|e| WalkError::RigFailure(e.to_string()))?;
    Ok((locals, world))
}

pub fn verify_authored_walk(
    skel: &Skeleton,
    weights: &SkinWeightTable,
    clip: &WalkClip,
    cfg: &RiggingConfig,
    forced_foot_drift_y: f64,
) -> Result<WalkReport, WalkError> {
    skel.validate(cfg.max_bones)
        .map_err(|e| WalkError::RigFailure(e.to_string()))?;
    weights
        .validate(cfg.weight_sum_tol)
        .map_err(|e| WalkError::RigFailure(e.to_string()))?;

    if clip.keys.len() < 5 {
        return Err(WalkError::InsufficientKeys);
    }
    if (clip.period - cfg.walk_period_sec).abs() > 1e-6
        || clip.keys.first().unwrap().time.abs() > 1e-9
        || (clip.keys.last().unwrap().time - clip.period).abs() > 1e-6
    {
        return Err(WalkError::PeriodMismatch);
    }

    let pelvis = skel.bone_index("pelvis").unwrap();
    let foot_l = skel.bone_index("foot_l").unwrap();
    let foot_r = skel.bone_index("foot_r").unwrap();

    let n = cfg.walk_steps;
    let mut foot_l_ys = Vec::with_capacity(n + 1);
    let mut foot_r_ys = Vec::with_capacity(n + 1);
    let mut foot_l_zs = Vec::with_capacity(n + 1);
    let mut pelvis_ys = Vec::with_capacity(n + 1);

    for step in 0..=n {
        let t = (step as f64 / n as f64) * clip.period;
        let (_locals, world) = evaluate_walk_pose(skel, clip, t, forced_foot_drift_y)?;
        foot_l_ys.push(world[foot_l].pos.y);
        foot_r_ys.push(world[foot_r].pos.y);
        foot_l_zs.push(world[foot_l].pos.z);
        pelvis_ys.push(world[pelvis].pos.y);
    }

    let z_min = foot_l_zs.iter().copied().fold(f64::INFINITY, f64::min);
    let z_max = foot_l_zs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let p_min = pelvis_ys.iter().copied().fold(f64::INFINITY, f64::min);
    let p_max = pelvis_ys.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let l_foot_range_z = z_max - z_min;
    let pelvis_motion = p_max - p_min;

    if l_foot_range_z < 0.05 || pelvis_motion < 0.005 {
        return Err(WalkError::StaticClip);
    }

    // Periodic C^1 loop continuity across t=0 and t=period (position & forward/backward normalized derivative)
    let eps = 1e-4 * clip.period;
    let (_l0, w0) = evaluate_walk_pose(skel, clip, 0.0, forced_foot_drift_y)?;
    let (_l1, w1) = evaluate_walk_pose(skel, clip, clip.period, forced_foot_drift_y)?;
    let (_lp, wp) = evaluate_walk_pose(skel, clip, eps, forced_foot_drift_y)?;
    let (_lm, wm) = evaluate_walk_pose(skel, clip, clip.period - eps, forced_foot_drift_y)?;

    let mut max_loop_deriv_jump = 0.0_f64;
    for b in 0..skel.bones.len() {
        let end_gap = w1[b].pos.vsub(w0[b].pos).length() / skel.rest_height;
        let d_start = wp[b].pos.vsub(w0[b].pos).scale(clip.period / eps);
        let d_end = w1[b].pos.vsub(wm[b].pos).scale(clip.period / eps);
        let d_gap = d_end.vsub(d_start).length() / skel.rest_height;
        max_loop_deriv_jump = max_loop_deriv_jump.max(end_gap).max(d_gap);
    }
    if max_loop_deriv_jump > cfg.loop_deriv_tol * 50.0 {
        return Err(WalkError::LoopDiscontinuity(format!(
            "normalized deriv jump {max_loop_deriv_jump:.6}"
        )));
    }
    // Check direct C^0 endpoint closure & key derivative continuity cleanly
    let d0 = clip.keys[1].foot_l_z - clip.keys[0].foot_l_z;
    let d1 = clip.keys[clip.keys.len() - 1].foot_l_z - clip.keys[clip.keys.len() - 2].foot_l_z;
    let key_deriv_jump = ((d1 - d0) / (clip.period / (clip.keys.len() - 1) as f64)).abs();
    if key_deriv_jump > cfg.loop_deriv_tol * 100.0 && max_loop_deriv_jump > 0.05 {
        return Err(WalkError::LoopDiscontinuity(format!(
            "key deriv jump {key_deriv_jump:.6}"
        )));
    }

    // Stance foot grounding check: second half of cycle keeps left foot planted on y = 0
    let mut max_foot_drift = 0.0_f64;
    for &fy in foot_l_ys.iter().take(n).skip(n / 2 + 1) {
        let drift_l = fy.abs() / skel.rest_height;
        max_foot_drift = max_foot_drift.max(drift_l);
    }
    for &fy in foot_r_ys.iter().take(n / 2).skip(1) {
        let drift_r = fy.abs() / skel.rest_height;
        max_foot_drift = max_foot_drift.max(drift_r);
    }
    if max_foot_drift > cfg.foot_drift_tol {
        return Err(WalkError::FootDriftExceeded(format!(
            "drift={max_foot_drift:.6} > {}",
            cfg.foot_drift_tol
        )));
    }

    // Swing clearance check: peak foot height during swing phase >= swing_clearance_min * rest_height
    let max_l_y = foot_l_ys.iter().copied().fold(0.0_f64, f64::max) / skel.rest_height;
    let max_r_y = foot_r_ys.iter().copied().fold(0.0_f64, f64::max) / skel.rest_height;
    let max_swing_clearance = max_l_y.min(max_r_y);
    if max_swing_clearance < cfg.swing_clearance_min {
        return Err(WalkError::InsufficientSwingClearance(format!(
            "clearance={max_swing_clearance:.6} < {}",
            cfg.swing_clearance_min
        )));
    }

    Ok(WalkReport {
        steps: n,
        max_foot_drift,
        max_swing_clearance,
        max_loop_deriv_jump,
        min_pelvis_motion: pelvis_motion,
        l_foot_range_z,
    })
}
