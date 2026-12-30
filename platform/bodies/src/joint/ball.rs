//! Ball (spherical) joint: holds two anchor points together while allowing free rotation, with an
//! optional pose muscle or angular velocity motor.
//! Follows Box3D's `spherical_joint.c` (MIT, © Erin Catto).

use crate::body::State;
use crate::joint::swing_twist::{SOCKET_BEARING_RADIUS, solve_sym3_scalar};
use crate::joint::{
    Common, JointError, Muscle, add_mat3, solve_angular_block, solve_muscle_3d,
    solve_point_constraint, write_back,
};
use crate::math::{Mat3, Vec3};
use crate::step::Step;

/// Ball-and-socket joint with an optional pose [`Muscle`] and angular velocity motor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ball {
    /// Pulls the two bodies toward a relative pose.
    pub muscle: Option<Muscle>,
    /// Target angular velocity in frame A (rad/s), active when `max_motor_torque > 0`.
    pub motor_velocity: Vec3,
    /// Maximum angular motor torque in N·m (`0.0` disables the velocity motor).
    pub max_motor_torque: f32,
    /// Dry Coulomb socket bearing friction coefficient when passive (`0.0` by default, so
    /// pendulums swing freely unless friction is asked for).
    pub friction: f32,

    pub(crate) linear_impulse: Vec3,
    pub(crate) muscle_impulse: Vec3,
    pub(crate) motor_impulse: Vec3,
    pub(crate) friction_impulse: Vec3,
    inv_i_sum: Mat3,
}

impl Default for Ball {
    fn default() -> Self {
        Self::new()
    }
}

impl Ball {
    pub fn new() -> Self {
        Self {
            muscle: None,
            motor_velocity: Vec3::ZERO,
            max_motor_torque: 0.0,
            friction: 0.0,
            linear_impulse: Vec3::ZERO,
            muscle_impulse: Vec3::ZERO,
            motor_impulse: Vec3::ZERO,
            friction_impulse: Vec3::ZERO,
            inv_i_sum: Mat3::ZERO,
        }
    }

    pub fn check(&self) -> Result<(), JointError> {
        if !self.friction.is_finite() || self.friction < 0.0 {
            return Err(JointError::Invalid("ball joint friction"));
        }
        if let Some(m) = &self.muscle {
            m.check()?;
        }
        if !self.motor_velocity.is_finite()
            || !self.max_motor_torque.is_finite()
            || self.max_motor_torque < 0.0
        {
            return Err(JointError::Invalid("ball joint motor"));
        }
        Ok(())
    }

    pub(crate) fn reset_impulses(&mut self) {
        self.linear_impulse = Vec3::ZERO;
        self.muscle_impulse = Vec3::ZERO;
        self.motor_impulse = Vec3::ZERO;
        self.friction_impulse = Vec3::ZERO;
    }

    /// What it needs of how hard the two are to turn, which changes when they turn far.
    pub(crate) fn weigh(&mut self, common: &Common) {
        self.inv_i_sum = add_mat3(&common.inv_i_a, &common.inv_i_b);
    }

    pub(crate) fn prepare(&mut self, common: &Common, _step: &Step) {
        if common.fixed_rotation {
            self.muscle_impulse = Vec3::ZERO;
            self.motor_impulse = Vec3::ZERO;
            self.friction_impulse = Vec3::ZERO;
        } else {
            if self.muscle.is_none() {
                self.muscle_impulse = Vec3::ZERO;
            }
            if self.max_motor_torque == 0.0 {
                self.motor_impulse = Vec3::ZERO;
            }
            let has_fric =
                self.friction > 0.0 && self.muscle.is_none() && self.max_motor_torque == 0.0;
            if !has_fric {
                self.friction_impulse = Vec3::ZERO;
            }
            if self.max_motor_torque > 0.0 || has_fric {
                self.weigh(common);
            }
        }
    }

    pub(crate) fn warm(&self, common: &Common, a: &mut State, b: &mut State) {
        let (r_a, r_b) = common.anchors(a, b);
        let p = self.linear_impulse;
        let t = self.muscle_impulse + self.motor_impulse + self.friction_impulse;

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

        if !common.fixed_rotation && (self.muscle.is_some() || self.max_motor_torque > 0.0) {
            let (quat_a, quat_b) = common.rotations(a, b);

            if push && let Some(muscle) = &self.muscle {
                let rel_q = quat_a.conjugate() * quat_b;
                let mut w = [w_a, w_b];
                solve_muscle_3d(
                    muscle,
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

            if self.max_motor_torque > 0.0 {
                let target_w = quat_a.rotate_vec(self.motor_velocity);
                let cdot = (w_b - w_a) - target_w;
                let lambda = -solve_angular_block(&self.inv_i_sum, cdot);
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
        } else if !common.fixed_rotation && self.friction > 0.0 {
            // Passive socket bearing friction (before point constraint; active in push & relax).
            let lin = self.linear_impulse;
            let max_f = self.friction * SOCKET_BEARING_RADIUS * lin.dot(lin).sqrt();
            let old = self.friction_impulse;
            if max_f > 0.0 {
                let d = -solve_sym3_scalar(&self.inv_i_sum, w_b - w_a);
                let mut new_f = old + d;
                let len_sq = new_f.dot(new_f);
                if len_sq > max_f * max_f {
                    new_f *= max_f / len_sq.sqrt();
                }
                let delta = new_f - old;
                self.friction_impulse = new_f;
                w_a -= common.inv_i_a * delta;
                w_b += common.inv_i_b * delta;
            } else if old.dot(old) > 0.0 {
                self.friction_impulse = Vec3::ZERO;
                w_a += common.inv_i_a * old;
                w_b -= common.inv_i_b * old;
            }
        }

        // Point-to-point linear constraint (last so anchors stay tight).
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

            let sol = solve_point_constraint(
                common.inv_m_a,
                common.inv_m_b,
                &common.inv_i_a,
                &common.inv_i_b,
                r_a,
                r_b,
                cdot + bias,
            );
            let impulse = sol * (-mass_scale) - self.linear_impulse * impulse_scale;
            self.linear_impulse += impulse;

            v_a -= common.inv_m_a * impulse;
            w_a -= common.inv_i_a * r_a.cross(impulse);
            v_b += common.inv_m_b * impulse;
            w_b += common.inv_i_b * r_b.cross(impulse);
        }

        write_back(a, v_a, w_a);
        write_back(b, v_b, w_b);
    }

    pub(crate) fn load(&self, inv_h: f32) -> (Vec3, Vec3) {
        (
            self.linear_impulse * inv_h,
            (self.muscle_impulse + self.motor_impulse + self.friction_impulse) * inv_h,
        )
    }
}
