//! Joint angular limits (cone swing, twist range, optional hinge axis), swing-twist
//! quaternion decomposition, and pose clamping.

use std::f64::consts::PI;
use std::fmt;

use crate::skeleton::{LocalPose, Quat, RigError, Skeleton, Vec3};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimitError {
    Rig(RigError),
    InvalidLimits(&'static str),
    LengthMismatch,
}

impl fmt::Display for LimitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rig(e) => write!(f, "{e}"),
            Self::InvalidLimits(m) => write!(f, "invalid joint limits: {m}"),
            Self::LengthMismatch => write!(f, "skeleton, limits, and local pose lengths must match"),
        }
    }
}

impl std::error::Error for LimitError {}

impl From<RigError> for LimitError {
    fn from(e: RigError) -> Self {
        Self::Rig(e)
    }
}

/// Elliptical cone swing + axial twist limits, with optional 1-DOF hinge axis override.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JointLimits {
    /// Elliptical cone half-angles `[swing_x, swing_y]` in radians (`>= 0`).
    pub swing_limit_rad: [f64; 2],
    /// Twist angle bounds `[twist_min, twist_max]` in radians (`twist_min <= twist_max`).
    pub twist_limit_rad: [f64; 2],
    /// Optional unit hinge axis in the bone's rest-local frame.
    /// When `Some(axis)`, rotation is constrained strictly around `axis` within `twist_limit_rad`.
    pub hinge_axis: Option<Vec3>,
    /// Local bone axis used for swing-twist decomposition when `hinge_axis` is `None`.
    pub twist_axis: Vec3,
}

impl Default for JointLimits {
    fn default() -> Self {
        Self {
            swing_limit_rad: [PI, PI],
            twist_limit_rad: [-PI, PI],
            hinge_axis: None,
            twist_axis: Vec3::new(0.0, 1.0, 0.0),
        }
    }
}

impl JointLimits {
    pub fn from_spec(
        swing_limit_rad: [f64; 2],
        twist_limit_rad: [f64; 2],
        hinge_axis: Option<[f64; 3]>,
        twist_axis: Vec3,
    ) -> Result<Self, LimitError> {
        let hinge = match hinge_axis {
            Some(a) => {
                let v = Vec3::new(a[0], a[1], a[2]);
                if !v.is_finite() {
                    return Err(LimitError::InvalidLimits("non-finite hinge_axis"));
                }
                let unit = v
                    .try_normalize(1e-12)
                    .ok_or(LimitError::InvalidLimits("zero hinge_axis"))?;
                Some(unit)
            }
            None => None,
        };
        let twist_ax = twist_axis
            .try_normalize(1e-12)
            .ok_or(LimitError::InvalidLimits("zero twist_axis"))?;
        let limits = Self {
            swing_limit_rad,
            twist_limit_rad,
            hinge_axis: hinge,
            twist_axis: twist_ax,
        };
        limits.validate()?;
        Ok(limits)
    }

    pub fn validate(&self) -> Result<(), LimitError> {
        if !self.swing_limit_rad[0].is_finite()
            || !self.swing_limit_rad[1].is_finite()
            || self.swing_limit_rad[0] < 0.0
            || self.swing_limit_rad[1] < 0.0
            || self.swing_limit_rad[0] > PI + 1e-9
            || self.swing_limit_rad[1] > PI + 1e-9
        {
            return Err(LimitError::InvalidLimits("swing_limit_rad out of [0, pi]"));
        }
        if !self.twist_limit_rad[0].is_finite()
            || !self.twist_limit_rad[1].is_finite()
            || self.twist_limit_rad[0] > self.twist_limit_rad[1]
            || self.twist_limit_rad[0] < -PI - 1e-9
            || self.twist_limit_rad[1] > PI + 1e-9
        {
            return Err(LimitError::InvalidLimits("twist_limit_rad invalid"));
        }
        if let Some(h) = self.hinge_axis
            && (!h.is_finite() || h.try_normalize(1e-12).is_none())
        {
            return Err(LimitError::InvalidLimits("hinge_axis invalid"));
        }
        if !self.twist_axis.is_finite() || self.twist_axis.try_normalize(1e-12).is_none() {
            return Err(LimitError::InvalidLimits("twist_axis invalid"));
        }
        Ok(())
    }

    /// Computes angular limit violation (in radians) for a relative local rotation `rel_rot`.
    #[must_use]
    pub fn violation_rad(&self, rel_rot: Quat) -> f64 {
        let (_, swing_viol, twist_viol) = self.evaluate_and_clamp(rel_rot);
        (swing_viol * swing_viol + twist_viol * twist_viol).sqrt()
    }

    /// Clamps a relative local rotation `rel_rot` into this joint's angular limits.
    #[must_use]
    pub fn clamp(&self, rel_rot: Quat) -> Quat {
        self.evaluate_and_clamp(rel_rot).0
    }

    fn evaluate_and_clamp(&self, rel_rot: Quat) -> (Quat, f64, f64) {
        if let Some(hinge) = self.hinge_axis {
            let h = hinge.try_normalize(1e-12).unwrap_or(Vec3::new(1.0, 0.0, 0.0));
            let st = swing_twist_decompose(rel_rot, h);
            let swing_viol = st.swing_angle_rad;
            let (t_clamped, twist_viol) = clamp_angle_range(
                st.twist_angle_rad,
                self.twist_limit_rad[0],
                self.twist_limit_rad[1],
            );
            let q_clamped = Quat::from_axis_angle(h, t_clamped).try_normalize(1e-12).unwrap_or(Quat::IDENTITY);
            return (q_clamped, swing_viol, twist_viol);
        }

        let axis = self.twist_axis.try_normalize(1e-12).unwrap_or(Vec3::new(0.0, 1.0, 0.0));
        let st = swing_twist_decompose(rel_rot, axis);
        let (e1, e2) = orthonormal_basis_from_axis(axis);

        let sv = Vec3::new(st.swing.x, st.swing.y, st.swing.z);
        let sv_len = sv.length();
        let (sx, sy) = if sv_len > 1e-14 && st.swing_angle_rad > 1e-14 {
            let dir = sv * (1.0 / sv_len);
            (
                st.swing_angle_rad * dir.dot(e1),
                st.swing_angle_rad * dir.dot(e2),
            )
        } else {
            (0.0, 0.0)
        };

        let (cx, cy, swing_viol) = clamp_ellipse(sx, sy, self.swing_limit_rad[0], self.swing_limit_rad[1]);
        let swing_clamped = if swing_viol == 0.0 {
            st.swing
        } else {
            let angle = cx.hypot(cy);
            if angle <= 1e-14 {
                Quat::IDENTITY
            } else {
                let rot_axis = e1 * cx + e2 * cy;
                Quat::from_axis_angle(rot_axis, angle)
            }
        };

        let (t_clamped, twist_viol) = clamp_angle_range(
            st.twist_angle_rad,
            self.twist_limit_rad[0],
            self.twist_limit_rad[1],
        );
        let twist_clamped = if twist_viol == 0.0 {
            st.twist
        } else {
            Quat::from_axis_angle(axis, t_clamped)
        };

        let q_clamped = (swing_clamped * twist_clamped)
            .try_normalize(1e-12)
            .unwrap_or(Quat::IDENTITY);
        (q_clamped, swing_viol, twist_viol)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwingTwist {
    pub swing: Quat,
    pub twist: Quat,
    pub twist_angle_rad: f64,
    pub swing_angle_rad: f64,
}

/// Decomposes `q` into `swing * twist` where `twist` is a pure rotation around unit `axis`
/// and `swing` rotates `axis` along the shortest arc (zero component along `axis`).
#[must_use]
pub fn swing_twist_decompose(q: Quat, axis: Vec3) -> SwingTwist {
    let ax = axis.try_normalize(1e-12).unwrap_or(Vec3::new(0.0, 1.0, 0.0));
    let mut qn = q.try_normalize(1e-12).unwrap_or(Quat::IDENTITY);
    if qn.w < 0.0 {
        qn = Quat {
            x: -qn.x,
            y: -qn.y,
            z: -qn.z,
            w: -qn.w,
        };
    }

    let v = Vec3::new(qn.x, qn.y, qn.z);
    let proj = ax * v.dot(ax);
    let twist_norm2 = proj.dot(proj) + qn.w * qn.w;

    let (twist, swing) = if twist_norm2 <= 1e-18 {
        // Pure 180-degree swing perpendicular to `axis`.
        (Quat::IDENTITY, qn)
    } else {
        let twist = Quat {
            x: proj.x,
            y: proj.y,
            z: proj.z,
            w: qn.w,
        }
        .try_normalize(1e-12)
        .unwrap_or(Quat::IDENTITY);
        let swing = (qn * twist.conjugate()).try_normalize(1e-12).unwrap_or(Quat::IDENTITY);
        (twist, swing)
    };

    let twist_v = Vec3::new(twist.x, twist.y, twist.z);
    let twist_angle_rad = 2.0 * twist_v.dot(ax).atan2(twist.w);
    let swing_v = Vec3::new(swing.x, swing.y, swing.z);
    let swing_angle_rad = 2.0 * swing_v.length().atan2(swing.w.abs());

    SwingTwist {
        swing,
        twist,
        twist_angle_rad,
        swing_angle_rad,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimitClampReport {
    pub max_violation_before_rad: f64,
    pub max_violation_after_rad: f64,
    pub clamped_bone_count: usize,
}

/// Clamps all bone local rotations in `locals` against `limits` relative to each bone's
/// `rest_local_rot`, returning the maximum angular violation before and after clamping.
pub fn clamp_pose_to_limits(
    skel: &Skeleton,
    limits: &[JointLimits],
    locals: &mut [LocalPose],
) -> Result<LimitClampReport, LimitError> {
    if limits.len() != skel.bones.len() || locals.len() != skel.bones.len() {
        return Err(LimitError::LengthMismatch);
    }
    for lim in limits {
        lim.validate()?;
    }

    let mut max_before = 0.0_f64;
    let mut max_after = 0.0_f64;
    let mut clamped_bone_count = 0_usize;

    for i in 0..skel.bones.len() {
        let rest_rot = skel.bones[i]
            .rest_local_rot
            .try_normalize(1e-12)
            .ok_or(LimitError::Rig(RigError::InvalidHierarchy("zero rest_local_rot")))?;
        let cur_rot = locals[i]
            .rot
            .try_normalize(1e-12)
            .ok_or(LimitError::Rig(RigError::InvalidPose("zero pose rot")))?;

        let rel = (rest_rot.conjugate() * cur_rot)
            .try_normalize(1e-12)
            .unwrap_or(Quat::IDENTITY);

        let v_before = limits[i].violation_rad(rel);
        max_before = max_before.max(v_before);

        if v_before > 1e-12 {
            let clamped_rel = limits[i].clamp(rel);
            let v_after = limits[i].violation_rad(clamped_rel);
            max_after = max_after.max(v_after);
            locals[i].rot = (rest_rot * clamped_rel)
                .try_normalize(1e-12)
                .unwrap_or(rest_rot);
            if v_before > 1e-9 {
                clamped_bone_count += 1;
            }
        }
    }

    Ok(LimitClampReport {
        max_violation_before_rad: max_before,
        max_violation_after_rad: max_after,
        clamped_bone_count,
    })
}

fn orthonormal_basis_from_axis(axis: Vec3) -> (Vec3, Vec3) {
    let ref_v = if axis.x.abs() < 0.9 {
        Vec3::new(1.0, 0.0, 0.0)
    } else {
        Vec3::new(0.0, 0.0, 1.0)
    };
    let e1 = (ref_v - axis * ref_v.dot(axis))
        .try_normalize(1e-12)
        .unwrap_or(Vec3::new(1.0, 0.0, 0.0));
    let e2 = e1.cross(axis).try_normalize(1e-12).unwrap_or(Vec3::new(0.0, 0.0, 1.0));
    (e1, e2)
}

fn clamp_angle_range(angle: f64, min_rad: f64, max_rad: f64) -> (f64, f64) {
    if angle < min_rad {
        (min_rad, min_rad - angle)
    } else if angle > max_rad {
        (max_rad, angle - max_rad)
    } else {
        (angle, 0.0)
    }
}

fn clamp_ellipse(sx: f64, sy: f64, lx: f64, ly: f64) -> (f64, f64, f64) {
    let zero_x = lx <= 1e-12;
    let zero_y = ly <= 1e-12;
    if zero_x && zero_y {
        let viol = sx.hypot(sy);
        if viol <= 1e-12 {
            return (sx, sy, 0.0);
        }
        return (0.0, 0.0, viol);
    }
    if zero_x {
        let cy = sy.clamp(-ly, ly);
        let viol = sx.hypot(sy - cy);
        if viol <= 1e-12 {
            return (sx, sy, 0.0);
        }
        return (0.0, cy, viol);
    }
    if zero_y {
        let cx = sx.clamp(-lx, lx);
        let viol = (sx - cx).hypot(sy);
        if viol <= 1e-12 {
            return (sx, sy, 0.0);
        }
        return (cx, 0.0, viol);
    }

    let r2 = (sx / lx) * (sx / lx) + (sy / ly) * (sy / ly);
    if r2 <= 1.0 + 1e-11 {
        return (sx, sy, 0.0);
    }
    let inv_r = (1.0 - 1e-12) / r2.sqrt();
    let cx = sx * inv_r;
    let cy = sy * inv_r;
    let viol = (sx - cx).hypot(sy - cy);
    (cx, cy, viol)
}
