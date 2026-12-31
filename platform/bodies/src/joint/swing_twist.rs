//! Swing-twist joint: ball joint with separate twist limits about local `+X`, elliptical cone
//! swing limits about local `Y` and `Z`, and an optional pose muscle or angular motor.
//!
//! Swing-twist decomposition and elliptical cone limit follow Jolt's `SwingTwistConstraintPart`
//! (MIT, © Jorrit Rouwe), combined with Box3D's soft-step solver (MIT, © Erin Catto).

use core::f32::consts::PI;

use crate::body::State;
use crate::joint::{
    Common, JointError, Muscle, add_mat3, hold_ends, is_force, solve_muscle_3d, twist_angle_x,
    write_back,
};
use crate::math::{
    Mat3, PLAIN, Quat, Vec3, atan2, near_one, sin, sin_cos, solve_what_moves, solve3, some, unit,
    usable_vec,
};
use crate::step::Step;

/// Threshold below which a swing or twist limit counts as locked (0.5 degrees).
const LOCKED_ANGLE: f32 = 0.008_726_65;
/// Threshold above which a limit counts as free (179.5 degrees).
const FREE_ANGLE: f32 = PI - LOCKED_ANGLE;
/// Default dry Coulomb friction coefficient for passive [`SwingTwist`] joints: applies along the
/// swing cone wall (`friction * swing_impulse`) and as socket bearing friction
/// (`friction * SOCKET_BEARING_RADIUS * |linear_impulse|`). Zero in free fall; set `friction = 0.0`
/// to disable.
pub const DEFAULT_FRICTION: f32 = 0.25;
/// Effective ball-socket bearing radius in metres (`2.5 cm`). At the default `friction = 0.25`,
/// the socket bearing torque cap is `0.00625 m * |linear_impulse|`.
pub(crate) const SOCKET_BEARING_RADIUS: f32 = 0.025;

/// Shoulder or hip joint: point-to-point anchor with elliptical swing cone `(swing_y, swing_z)`,
/// asymmetric twist range `twist = [min, max]` about local `+X`, and optional [`Muscle`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwingTwist {
    /// Half-cone angle about local `Y`, in `[0, π]`.
    pub swing_y: f32,
    /// Half-cone angle about local `Z`, in `[0, π]`.
    pub swing_z: f32,
    /// `[min, max]` twist angle about local `+X`, in `[-π, π]`.
    pub twist: [f32; 2],
    /// Dry Coulomb friction coefficient when passive (`0.0` disables; defaults to `0.25`).
    pub friction: f32,
    /// Optional pose muscle (clamped to the limits before driving).
    pub muscle: Option<Muscle>,
    /// Optional angular velocity motor in frame A (active when `max_motor_torque > 0`).
    pub motor_velocity: Vec3,
    pub max_motor_torque: f32,

    pub(crate) linear_impulse: Vec3,
    pub(crate) muscle_impulse: Vec3,
    pub(crate) motor_impulse: Vec3,
    pub(crate) swing_impulse: f32,
    pub(crate) cone_friction: Vec3,
    pub(crate) relax_load: f32,
    pub(crate) swing_lock_impulse: [f32; 2],
    pub(crate) twist_lower_impulse: f32,
    pub(crate) twist_upper_impulse: f32,
    pub(crate) twist_lock_impulse: f32,

    pub(crate) swing_axis: Vec3,
    pub(crate) swing_lock_axes: [Vec3; 2],
    pub(crate) twist_axis: Vec3,
    inv_i_sum: Mat3,
    sin_half_y: f32,
    sin_half_z: f32,
}

impl SwingTwist {
    /// Default dry Coulomb friction coefficient for passive swing-twist joints (`0.25`).
    pub const DEFAULT_FRICTION: f32 = DEFAULT_FRICTION;

    /// Creates a swing-twist joint with symmetric circular cone `swing` and twist range `twist`.
    pub fn circular(swing: f32, twist: [f32; 2]) -> Self {
        Self::elliptical(swing, swing, twist)
    }

    /// Creates a swing-twist joint with elliptical cone `(swing_y, swing_z)` and twist range `twist`.
    pub fn elliptical(swing_y: f32, swing_z: f32, twist: [f32; 2]) -> Self {
        Self {
            swing_y,
            swing_z,
            twist,
            friction: DEFAULT_FRICTION,
            muscle: None,
            motor_velocity: Vec3::ZERO,
            max_motor_torque: 0.0,
            linear_impulse: Vec3::ZERO,
            muscle_impulse: Vec3::ZERO,
            motor_impulse: Vec3::ZERO,
            swing_impulse: 0.0,
            cone_friction: Vec3::ZERO,
            relax_load: 0.0,
            swing_lock_impulse: [0.0; 2],
            twist_lower_impulse: 0.0,
            twist_upper_impulse: 0.0,
            twist_lock_impulse: 0.0,
            swing_axis: Vec3::ZERO,
            swing_lock_axes: [Vec3::Y, Vec3::Z],
            twist_axis: Vec3::X,
            inv_i_sum: Mat3::ZERO,
            sin_half_y: 0.0,
            sin_half_z: 0.0,
        }
    }

    pub fn check(&self) -> Result<(), JointError> {
        let angle_ok = |a: f32| a.is_finite() && (0.0..=PI).contains(&a);
        if !angle_ok(self.swing_y)
            || !angle_ok(self.swing_z)
            || !self.twist[0].is_finite()
            || !self.twist[1].is_finite()
            || self.twist[0] > self.twist[1]
            || self.twist[0] < -PI
            || self.twist[1] > PI
        {
            return Err(JointError::Invalid("swing-twist limits"));
        }
        if !some(self.friction) {
            return Err(JointError::Invalid("swing-twist friction"));
        }
        if let Some(m) = &self.muscle {
            m.check()?;
        }
        if !usable_vec(self.motor_velocity) || !is_force(self.max_motor_torque) {
            return Err(JointError::Invalid("swing-twist motor"));
        }
        Ok(())
    }

    pub(crate) fn reset_impulses(&mut self) {
        self.linear_impulse = Vec3::ZERO;
        self.muscle_impulse = Vec3::ZERO;
        self.motor_impulse = Vec3::ZERO;
        self.swing_impulse = 0.0;
        self.cone_friction = Vec3::ZERO;
        self.relax_load = 0.0;
        self.swing_lock_impulse = [0.0; 2];
        self.twist_lower_impulse = 0.0;
        self.twist_upper_impulse = 0.0;
        self.twist_lock_impulse = 0.0;
    }

    /// What it needs of how hard the two are to turn, which changes when they turn far.
    pub(crate) fn weigh(&mut self, common: &Common) {
        self.inv_i_sum = add_mat3(&common.inv_i_a, &common.inv_i_b);
    }

    pub(crate) fn prepare(&mut self, common: &Common, _step: &Step) {
        self.weigh(common);
        self.sin_half_y = sin(0.5 * self.swing_y.clamp(0.0, PI));
        self.sin_half_z = sin(0.5 * self.swing_z.clamp(0.0, PI));

        let mut qb = common.q_b;
        if common.q_a.dot(qb) < 0.0 {
            qb = -qb;
        }
        let rel_q = common.q_a.conjugate() * qb;
        let (q_swing, _) = decompose_swing_twist_x(rel_q);
        let sw = q_swing.w.max(0.5);
        self.twist_axis = common
            .q_a
            .rotate_vec(Vec3::new(1.0, q_swing.z / sw, -q_swing.y / sw));
        let twist_to_world = common.q_a * q_swing;
        self.swing_lock_axes = [
            twist_to_world.rotate_vec(Vec3::Y),
            twist_to_world.rotate_vec(Vec3::Z),
        ];

        if common.fixed_rotation {
            self.muscle_impulse = Vec3::ZERO;
            self.motor_impulse = Vec3::ZERO;
            self.swing_impulse = 0.0;
            self.cone_friction = Vec3::ZERO;
            self.relax_load = 0.0;
            self.swing_lock_impulse = [0.0; 2];
            self.twist_lower_impulse = 0.0;
            self.twist_upper_impulse = 0.0;
            self.twist_lock_impulse = 0.0;
        } else {
            if self.muscle.is_none() {
                self.muscle_impulse = Vec3::ZERO;
            }
            if self.max_motor_torque == 0.0 {
                self.motor_impulse = Vec3::ZERO;
            }
            if self.friction <= 0.0 || self.muscle.is_some() || self.max_motor_torque > 0.0 {
                self.cone_friction = Vec3::ZERO;
                self.relax_load = 0.0;
            }
        }
    }

    pub(crate) fn warm(&self, common: &Common, a: &mut State, b: &mut State) {
        let (r_a, r_b) = common.anchors(a, b);
        let p = self.linear_impulse;
        let t = self.total_angular_impulse();

        let v_a = a.velocity - common.inv_m_a * p;
        let w_a = a.spin - common.inv_i_a * (r_a.cross(p) + t);
        let v_b = b.velocity + common.inv_m_b * p;
        let w_b = b.spin + common.inv_i_b * (r_b.cross(p) + t);

        write_back(a, v_a, w_a);
        write_back(b, v_b, w_b);
    }

    pub(crate) fn solve(
        &mut self,
        common: &Common,
        a: &mut State,
        b: &mut State,
        step: &Step,
        push: bool,
    ) {
        let mut v_a = a.velocity;
        let mut w_a = a.spin;
        let mut v_b = b.velocity;
        let mut w_b = b.spin;

        if !common.fixed_rotation {
            let (quat_a, mut quat_b) = common.rotations(a, b);
            if quat_a.dot(quat_b) < 0.0 {
                quat_b = -quat_b;
            }
            let rel_q = quat_a.conjugate() * quat_b;

            // 1. Pose muscle (target clamped inside the cone and twist limits so it never fights).
            if push && let Some(mut muscle) = self.muscle {
                muscle.target = self.clamp_target(muscle.target);
                let mut w = [w_a, w_b];
                solve_muscle_3d(
                    &muscle,
                    common,
                    quat_a,
                    rel_q,
                    step.h,
                    &mut self.muscle_impulse,
                    &mut w,
                );
                w_a = w[0];
                w_b = w[1];
            }

            // 2. Angular velocity motor.
            if self.max_motor_torque > 0.0 {
                let target_w = quat_a.rotate_vec(self.motor_velocity);
                let cdot = (w_b - w_a) - target_w;
                let lambda = -solve3(&self.inv_i_sum, cdot);
                let old = self.motor_impulse;
                let mut next = old + lambda;
                let max_imp = self.max_motor_torque * step.h;
                let len_sq = next.length_sq();
                if len_sq > max_imp * max_imp {
                    next *= max_imp / len_sq.sqrt();
                }
                let applied = next - old;
                self.motor_impulse = next;
                w_a -= common.inv_i_a * applied;
                w_b += common.inv_i_b * applied;
            }

            // 3. Decompose into swing and twist: rel_q = q_swing * q_twist.
            let (q_swing, q_twist) = decompose_swing_twist_x(rel_q);
            let twist_to_world = quat_a * q_swing;

            // 4. Twist limits / lock about local +X.
            self.solve_twist(
                common, quat_a, q_swing, q_twist, step, push, &mut w_a, &mut w_b,
            );

            // 5. Elliptical cone swing limits / locks about local Y and Z.
            self.solve_swing(
                common,
                quat_a,
                twist_to_world,
                q_swing,
                step,
                push,
                &mut w_a,
                &mut w_b,
            );

            if self.max_motor_torque > 0.0 {
                self.let_go();
            }

            // 6. Passive socket + cone-wall dry Coulomb friction (before point constraint so
            // anchors always stay tight; uses post-relax load so Baumgarte impact spikes on
            // linear or swing limits do not inflate friction).
            if self.friction > 0.0 && self.muscle.is_none() && self.max_motor_torque == 0.0 {
                let max_f = self.relax_load;
                let old = self.cone_friction;
                if max_f > 0.0 {
                    let mut w_rel = w_b - w_a;
                    let on_cone =
                        self.swing_impulse > 0.0 && self.swing_axis.dot(self.swing_axis) > 0.5;
                    if on_cone {
                        let n = self.swing_axis;
                        w_rel -= n * w_rel.dot(n);
                    }
                    let d = -solve_sym3_scalar(&self.inv_i_sum, w_rel);
                    let mut new_f = old + d;
                    if on_cone {
                        let n = self.swing_axis;
                        new_f -= n * new_f.dot(n);
                    }
                    let len_sq = new_f.dot(new_f);
                    if len_sq > max_f * max_f {
                        new_f *= max_f / len_sq.sqrt();
                    }
                    let delta = new_f - old;
                    self.cone_friction = new_f;
                    w_a -= common.inv_i_a * delta;
                    w_b += common.inv_i_b * delta;
                } else if old.dot(old) > 0.0 {
                    self.cone_friction = Vec3::ZERO;
                    w_a += common.inv_i_a * old;
                    w_b -= common.inv_i_b * old;
                }
            }
        }

        // 7. Point-to-point linear constraint (last so anchors stay tight).
        {
            let (r_a, r_b) = common.anchors(a, b);
            let cdot = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_a));

            let (bias, mass_scale, impulse_scale) = if push {
                let sep = common.separation(a, b, r_a, r_b);
                (
                    sep * common.soft.bias,
                    common.soft.mass,
                    common.soft.impulse,
                )
            } else {
                (Vec3::ZERO, 1.0, 0.0)
            };

            let impulse = hold_ends(
                common,
                [&common.inv_i_a, &common.inv_i_b],
                [r_a, r_b],
                cdot + bias,
                [mass_scale, impulse_scale],
                &mut self.linear_impulse,
            );

            v_a -= common.inv_m_a * impulse;
            w_a -= common.inv_i_a * r_a.cross(impulse);
            v_b += common.inv_m_b * impulse;
            w_b += common.inv_i_b * r_b.cross(impulse);
            if !push && self.friction > 0.0 {
                let lin_mag = self.linear_impulse.dot(self.linear_impulse).sqrt();
                self.relax_load =
                    self.friction * (self.swing_impulse + SOCKET_BEARING_RADIUS * lin_mag);
            }
        }

        write_back(a, v_a, w_a);
        write_back(b, v_b, w_b);
    }

    #[allow(clippy::too_many_arguments)]
    fn solve_twist(
        &mut self,
        common: &Common,
        quat_a: Quat,
        q_swing: Quat,
        q_twist: Quat,
        step: &Step,
        push: bool,
        w_a: &mut Vec3,
        w_b: &mut Vec3,
    ) {
        let [t_min, t_max] = self.twist;
        let twist_locked = t_max - t_min < 2.0 * LOCKED_ANGLE;
        let twist_free = t_min <= -FREE_ANGLE && t_max >= FREE_ANGLE;
        if twist_free {
            self.twist_lower_impulse = 0.0;
            self.twist_upper_impulse = 0.0;
            self.twist_lock_impulse = 0.0;
            return;
        }

        // Exact Jacobian of twist_angle = 2 * atan2(q_twist.x, q_twist.w) under q = q_swing * q_twist:
        // in frame A, J_twist = (1, q_swing.z / q_swing.w, -q_swing.y / q_swing.w) = e_x + tan(θ/2) * perp.
        let sw = q_swing.w.max(0.5);
        let axis = quat_a.rotate_vec(Vec3::new(1.0, q_swing.z / sw, -q_swing.y / sw));
        self.twist_axis = axis;
        let g_a = common.inv_i_a * axis;
        let g_b = common.inv_i_b * axis;
        let k = axis.dot(g_a + g_b);
        if k <= common.least_turn {
            return;
        }
        let eff = common.turned(k);
        let twist_angle = twist_angle_x(q_twist);

        if twist_locked {
            self.twist_lower_impulse = 0.0;
            self.twist_upper_impulse = 0.0;
            let target = 0.5 * (t_min + t_max);
            let c = crate::math::unwind(twist_angle - target);
            let (bias, mass_scale, impulse_scale) = if push {
                (common.soft.bias * c, common.soft.mass, common.soft.impulse)
            } else {
                (0.0, 1.0, 0.0)
            };
            let cdot = (*w_b - *w_a).dot(axis);
            let given = self.twist_lock_impulse;
            let off = cdot + bias + common.gives_turn() * given;
            let delta = -mass_scale * eff * off - impulse_scale * given;
            self.twist_lock_impulse += delta;
            *w_a -= g_a * delta;
            *w_b += g_b * delta;
            return;
        }

        self.twist_lock_impulse = 0.0;
        let mut cdot = (*w_b - *w_a).dot(axis);
        let mut applied = 0.0;

        // Lower twist limit: twist_angle >= t_min.
        if t_min > -FREE_ANGLE {
            let c = twist_angle - t_min;
            let old = self.twist_lower_impulse;
            let delta = common.stop(step, push, eff, c, cdot, old);
            self.twist_lower_impulse = old + delta;
            cdot += k * delta;
            applied += delta;
        } else {
            self.twist_lower_impulse = 0.0;
        }

        // Upper twist limit: twist_angle <= t_max.
        if t_max < FREE_ANGLE {
            let c = t_max - twist_angle;
            let old = self.twist_upper_impulse;
            let delta = common.stop(step, push, eff, c, -cdot, old);
            self.twist_upper_impulse = old + delta;
            applied -= delta;
        } else {
            self.twist_upper_impulse = 0.0;
        }

        *w_a -= g_a * applied;
        *w_b += g_b * applied;
    }

    #[allow(clippy::too_many_arguments)]
    fn solve_swing(
        &mut self,
        common: &Common,
        quat_a: Quat,
        twist_to_world: Quat,
        q_swing: Quat,
        step: &Step,
        push: bool,
        w_a: &mut Vec3,
        w_b: &mut Vec3,
    ) {
        let lock_y = self.swing_y < LOCKED_ANGLE;
        let lock_z = self.swing_z < LOCKED_ANGLE;
        let free_y = self.swing_y > FREE_ANGLE;
        let free_z = self.swing_z > FREE_ANGLE;

        if free_y && free_z {
            self.swing_impulse = 0.0;
            self.cone_friction = Vec3::ZERO;
            self.relax_load = 0.0;
            self.swing_lock_impulse = [0.0; 2];
            return;
        }

        // Locked Y and/or Z swing axes.
        if lock_y || lock_z {
            let axis_y = twist_to_world.rotate_vec(Vec3::Y);
            let axis_z = twist_to_world.rotate_vec(Vec3::Z);
            self.swing_lock_axes = [axis_y, axis_z];

            if lock_y {
                let err = 2.0 * atan2(q_swing.y, q_swing.w);
                solve_bilateral_angle(
                    common,
                    axis_y,
                    err,
                    push,
                    &mut self.swing_lock_impulse[0],
                    w_a,
                    w_b,
                );
            } else {
                self.swing_lock_impulse[0] = 0.0;
            }

            if lock_z {
                let err = 2.0 * atan2(q_swing.z, q_swing.w);
                solve_bilateral_angle(
                    common,
                    axis_z,
                    err,
                    push,
                    &mut self.swing_lock_impulse[1],
                    w_a,
                    w_b,
                );
            } else {
                self.swing_lock_impulse[1] = 0.0;
            }

            if lock_y && lock_z {
                self.swing_impulse = 0.0;
                self.cone_friction = Vec3::ZERO;
                return;
            }

            // One swing axis is locked and the other is limited.
            let (axis, angle, limit) = if lock_y {
                (axis_z, 2.0 * atan2(q_swing.z, q_swing.w), self.swing_z)
            } else {
                (axis_y, 2.0 * atan2(q_swing.y, q_swing.w), self.swing_y)
            };
            if limit > FREE_ANGLE {
                self.swing_impulse = 0.0;
                self.cone_friction = Vec3::ZERO;
                return;
            }
            let sign = if angle >= 0.0 { 1.0 } else { -1.0 };
            let out_axis = axis * sign;
            self.swing_axis = out_axis;
            let c = limit - angle.abs();
            solve_unilateral_swing(
                common,
                out_axis,
                c,
                step,
                push,
                &mut self.swing_impulse,
                w_a,
                w_b,
            );
            return;
        }

        // Neither swing axis is locked: elliptical cone (sy / a)^2 + (sz / b)^2 <= 1.
        self.swing_lock_impulse = [0.0; 2];
        let a = self.sin_half_y;
        let b = self.sin_half_z;
        let sy = q_swing.y;
        let sz = q_swing.z;
        let r2 = (sy / a) * (sy / a) + (sz / b) * (sz / b);

        if r2 > 1.0 {
            let (cy, cz) = closest_on_ellipse(a, b, sy, sz);
            let cw = (1.0 - cy * cy - cz * cz).max(0.0).sqrt();
            let q_clamped = Quat::new(cw, 0.0, cy, cz);
            let dq = q_clamped.conjugate() * q_swing;
            let v = Vec3::new(dq.x, dq.y, dq.z);
            let v_len = v.length();
            if v_len <= 1e-7 {
                self.swing_axis = Vec3::ZERO;
                self.swing_impulse = 0.0;
                return;
            }
            let violation = 2.0 * atan2(v_len, dq.w.abs());
            let swing_axis = (quat_a * q_clamped).rotate_vec(v * (1.0 / v_len));
            self.swing_axis = swing_axis;
            solve_unilateral_swing(
                common,
                swing_axis,
                -violation,
                step,
                push,
                &mut self.swing_impulse,
                w_a,
                w_b,
            );
        } else if r2 > 0.65 {
            // Speculative limit near the cone wall so fast swings stop cleanly on the boundary.
            let inv_r = 1.0 / r2.max(1e-6).sqrt();
            let (cy, cz) = (sy * inv_r, sz * inv_r);
            let cw = (1.0 - cy * cy - cz * cz).max(0.0).sqrt();
            let q_wall = Quat::new(cw, 0.0, cy, cz);
            let dq = q_wall.conjugate() * q_swing;
            let v = Vec3::new(dq.x, dq.y, dq.z);
            let v_len = v.length();
            if v_len <= 1e-7 {
                self.swing_axis = Vec3::ZERO;
                self.swing_impulse = 0.0;
                return;
            }
            let margin = 2.0 * atan2(v_len, dq.w.abs());
            // Outward normal to the ellipse at (cy, cz) in quaternion (y, z) space.
            let n_spec = Vec3::new(0.0, cy / (a * a), cz / (b * b));
            let n_len = n_spec.length();
            let swing_axis = quat_a.rotate_vec(n_spec * (1.0 / n_len.max(1e-6)));
            self.swing_axis = swing_axis;
            solve_unilateral_swing(
                common,
                swing_axis,
                margin,
                step,
                push,
                &mut self.swing_impulse,
                w_a,
                w_b,
            );
        } else {
            self.swing_impulse = 0.0;
        }
    }

    /// Clamps a target orientation in constraint space to stay within the swing and twist limits.
    pub fn clamp_target(&self, target: Quat) -> Quat {
        let q = if target.w < 0.0 { -target } else { target };
        let (mut q_swing, mut q_twist) = decompose_swing_twist_x(q);

        // Clamp twist.
        let [t_min, t_max] = self.twist;
        let twist = twist_angle_x(q_twist);
        if twist < t_min || twist > t_max {
            let clamped = twist.clamp(t_min, t_max);
            let (s, c) = sin_cos(0.5 * clamped);
            q_twist = Quat::new(c, s, 0.0, 0.0);
        }

        // Clamp swing.
        let a = sin(0.5 * self.swing_y.clamp(0.0, PI));
        let b = sin(0.5 * self.swing_z.clamp(0.0, PI));
        let sy = q_swing.y;
        let sz = q_swing.z;
        if a < 1e-4 && b < 1e-4 {
            q_swing = Quat::IDENTITY;
        } else if a < 1e-4 {
            let cz = sz.clamp(-b, b);
            q_swing = Quat::new((1.0 - cz * cz).max(0.0).sqrt(), 0.0, 0.0, cz);
        } else if b < 1e-4 {
            let cy = sy.clamp(-a, a);
            q_swing = Quat::new((1.0 - cy * cy).max(0.0).sqrt(), 0.0, cy, 0.0);
        } else {
            let r2 = (sy / a) * (sy / a) + (sz / b) * (sz / b);
            if r2 > 1.0 {
                let (cy, cz) = closest_on_ellipse(a, b, sy, sz);
                let cw = (1.0 - cy * cy - cz * cz).max(0.0).sqrt();
                q_swing = unit(Quat::new(cw, 0.0, cy, cz));
            }
        }

        unit(q_swing * q_twist)
    }

    /// Takes away what the motor and the limits and locks push against each other, which moves nothing. Kept, it would grow
    /// from round to round, and an endless motor would get through.
    fn let_go(&mut self) {
        let against = |motor: Vec3, axis: Vec3, limit: f32| {
            let part = motor.dot(axis) / axis.length_sq().max(f32::MIN_POSITIVE);
            part.max(0.0).min(limit)
        };
        let limits = [
            (self.swing_axis, &mut self.swing_impulse),
            (self.twist_axis, &mut self.twist_upper_impulse),
            (-self.twist_axis, &mut self.twist_lower_impulse),
        ];
        for (axis, limit) in limits {
            let part = against(self.motor_impulse, axis, *limit);
            self.motor_impulse -= axis * part;
            *limit -= part;
        }
        let swings = self.swing_lock_axes.into_iter();
        let locks = swings.zip(&mut self.swing_lock_impulse);
        for (axis, lock) in locks.chain([(self.twist_axis, &mut self.twist_lock_impulse)]) {
            let way = axis * -lock.signum();
            let part = against(self.motor_impulse, way, lock.abs());
            self.motor_impulse -= way * part;
            *lock -= lock.signum() * part;
        }
    }

    fn total_angular_impulse(&self) -> Vec3 {
        let twist = self.twist_lower_impulse - self.twist_upper_impulse + self.twist_lock_impulse;
        self.muscle_impulse + self.motor_impulse + self.cone_friction
            - self.swing_axis * self.swing_impulse
            + self.swing_lock_axes[0] * self.swing_lock_impulse[0]
            + self.swing_lock_axes[1] * self.swing_lock_impulse[1]
            + self.twist_axis * twist
    }

    pub(crate) fn load(&self, inv_h: f32) -> (Vec3, Vec3) {
        (
            self.linear_impulse * inv_h,
            self.total_angular_impulse() * inv_h,
        )
    }
}

/// Decomposes a unit quaternion `q` into `q_swing * q_twist` where `q_twist` rotates only around
/// local `+X` (`y = z = 0`) and `q_swing` has `x = 0`, both with `w >= 0`.
#[inline]
pub(crate) fn decompose_swing_twist_x(q: Quat) -> (Quat, Quat) {
    let q = if q.w < 0.0 { -q } else { q };
    let wx2 = q.w * q.w + q.x * q.x;
    if wx2 > 1e-12 {
        let inv = 1.0 / wx2.sqrt();
        let q_twist = Quat::new(q.w * inv, q.x * inv, 0.0, 0.0);
        let s = q * q_twist.conjugate();
        let q_swing = unit(Quat::new(s.w, 0.0, s.y, s.z));
        let q_swing = if q_swing.w < 0.0 { -q_swing } else { q_swing };
        (q_swing, q_twist)
    } else {
        // 180-degree swing: pure swing, zero twist.
        let q_swing = unit(Quat::new(0.0, 0.0, q.y, q.z));
        (q_swing, Quat::IDENTITY)
    }
}

/// Closest point on the ellipse `(x / a)^2 + (y / b)^2 = 1` to an exterior point `(sx, sy)`.
/// Uses the convex Lagrange multiplier equation `g(t) = 0` for `t >= 0` (no trigonometry,
/// guaranteed monotone quadratic convergence).
#[inline]
pub(crate) fn closest_on_ellipse(a: f32, b: f32, sx: f32, sy: f32) -> (f32, f32) {
    let px = sx.abs();
    let py = sy.abs();
    let a2 = a * a;
    let b2 = b * b;
    let mut t = (a * px - a2).max(b * py - b2).max(0.0);
    for _ in 0..6 {
        let da = t + a2;
        let db = t + b2;
        let u = a * px / da;
        let v = b * py / db;
        let u2 = u * u;
        let v2 = v * v;
        let g = u2 + v2 - 1.0;
        let dg = -2.0 * (u2 / da + v2 / db);
        let step = if dg < -1e-12 { g / dg } else { 0.0 };
        t = (t - step).max(0.0);
    }
    let cx_abs = a2 * px / (t + a2);
    let cy_abs = b2 * py / (t + b2);
    let cx = if sx < 0.0 { -cx_abs } else { cx_abs };
    let cy = if sy < 0.0 { -cy_abs } else { cy_abs };
    (cx, cy)
}

#[inline]
fn solve_bilateral_angle(
    common: &Common,
    axis: Vec3,
    err: f32,
    push: bool,
    impulse: &mut f32,
    w_a: &mut Vec3,
    w_b: &mut Vec3,
) {
    let g_a = common.inv_i_a * axis;
    let g_b = common.inv_i_b * axis;
    let k = axis.dot(g_a + g_b);
    if k <= common.least_turn {
        return;
    }
    let eff = common.turned(k);
    let (bias, mass_scale, impulse_scale) = if push {
        (
            common.soft.bias * err,
            common.soft.mass,
            common.soft.impulse,
        )
    } else {
        (0.0, 1.0, 0.0)
    };
    let cdot = (*w_b - *w_a).dot(axis);
    let off = cdot + bias + common.gives_turn() * *impulse;
    let delta = -mass_scale * eff * off - impulse_scale * *impulse;
    *impulse += delta;
    *w_a -= g_a * delta;
    *w_b += g_b * delta;
}

/// Symmetric 3×3 cofactor solve matching `wide::solve_sym3_w` bit-for-bit.
#[inline]
pub(crate) fn solve_sym3_scalar(m: &Mat3, rhs: Vec3) -> Vec3 {
    let xx = m.cols[0].x;
    let xy = m.cols[0].y;
    let xz = m.cols[0].z;
    let yy = m.cols[1].y;
    let yz = m.cols[1].z;
    let zz = m.cols[2].z;
    let near = near_one(xx + yy + zz);
    let [xx, xy, xz, yy, yz, zz] = [xx, xy, xz, yy, yz, zz].map(|k| k * near);
    let cxx = yy * zz - yz * yz;
    let cyy = xx * zz - xz * xz;
    let czz = xx * yy - xy * xy;
    let cxy = xz * yz - xy * zz;
    let cxz = xy * yz - yy * xz;
    let cyz = xy * xz - xx * yz;
    let det = xx * cxx + xy * cxy + xz * cxz;
    if det > PLAIN {
        let inv = near / det;
        Vec3::new(
            inv * (cxx * rhs.x + cxy * rhs.y + cxz * rhs.z),
            inv * (cxy * rhs.x + cyy * rhs.y + cyz * rhs.z),
            inv * (cxz * rhs.x + cyz * rhs.y + czz * rhs.z),
        )
    } else {
        let k = [[xx, xy, xz], [xy, yy, yz], [xz, yz, zz]];
        Vec3::from_array(solve_what_moves(k, (rhs * near).to_array()))
    }
}

/// Unilateral swing limit along outward `axis` where `c <= 0` means violated and `c > 0` means
/// speculative margin. Positive accumulated impulse opposes motion along `+axis`.
#[allow(clippy::too_many_arguments)]
#[inline]
fn solve_unilateral_swing(
    common: &Common,
    axis: Vec3,
    c: f32,
    step: &Step,
    push: bool,
    impulse: &mut f32,
    w_a: &mut Vec3,
    w_b: &mut Vec3,
) {
    let g_a = common.inv_i_a * axis;
    let g_b = common.inv_i_b * axis;
    let k = axis.dot(g_a + g_b);
    if k <= common.least_turn {
        return;
    }
    let eff = common.turned(k);
    // Sign flipped on Cdot: positive (w_b - w_a) · axis increases swing violation.
    let cdot = -(*w_b - *w_a).dot(axis);
    let old = *impulse;
    let delta = common.stop(step, push, eff, c, cdot, old);
    *impulse = old + delta;
    *w_a += g_a * delta;
    *w_b -= g_b * delta;
}
