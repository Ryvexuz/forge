//! Fixed (weld) joint: holds two frames together in both position and orientation.
//! Follows Box3D's `weld_joint.c` (MIT, © Erin Catto).

use crate::body::State;
use crate::joint::{
    Common, JointError, add_mat3, delta_quat_to_rotation, solve_angular_block,
    solve_point_constraint, write_back,
};
use crate::math::{Mat3, Quat, Vec3};
use crate::step::{Soft, Step};

/// Holds two bodies rigidly together, or softly when `linear_hertz` / `angular_hertz` is positive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fixed {
    /// Linear spring frequency in hertz (`0.0` for a rigid weld).
    pub linear_hertz: f32,
    pub linear_damping: f32,
    /// Angular spring frequency in hertz (`0.0` for a rigid weld).
    pub angular_hertz: f32,
    pub angular_damping: f32,

    pub(crate) linear_impulse: Vec3,
    pub(crate) angular_impulse: Vec3,
    linear_spring: Soft,
    angular_spring: Soft,
    inv_i_sum: Mat3,
    /// From where it is worked out to where the joint is.
    pin: Vec3,
}

impl Default for Fixed {
    fn default() -> Self {
        Self::new()
    }
}

impl Fixed {
    pub fn new() -> Self {
        Self {
            linear_hertz: 0.0,
            linear_damping: 0.0,
            angular_hertz: 0.0,
            angular_damping: 0.0,
            linear_impulse: Vec3::ZERO,
            angular_impulse: Vec3::ZERO,
            linear_spring: Soft::RIGID,
            angular_spring: Soft::RIGID,
            inv_i_sum: Mat3::ZERO,
            pin: Vec3::ZERO,
        }
    }

    pub fn check(&self) -> Result<(), JointError> {
        let ok = |v: f32| v.is_finite() && v >= 0.0;
        if ok(self.linear_hertz)
            && ok(self.linear_damping)
            && ok(self.angular_hertz)
            && ok(self.angular_damping)
        {
            Ok(())
        } else {
            Err(JointError::Invalid("fixed joint"))
        }
    }

    pub(crate) fn reset_impulses(&mut self) {
        self.linear_impulse = Vec3::ZERO;
        self.angular_impulse = Vec3::ZERO;
    }

    /// Where a joint without any give is does not matter to the two, only to how much it twists. So
    /// it is worked out where little turns when it pulls: near the middle of the lighter one. Far
    /// from both, the smallest turn would be a long way.
    fn move_in(&mut self, common: &mut Common) {
        let (a, b) = (common.inv_m_a, common.inv_m_b);
        let (a, b) = (a.x.max(a.y).max(a.z), b.x.max(b.y).max(b.z));
        if a + b == 0.0 {
            return;
        }
        // Not across a gap between the two, or the way to the joint would grow with it.
        let to = (common.r_a * a + common.r_b * b) * (-1.0 / (a + b));
        let turned = common.q_b * common.q_a.conjugate();
        common.r_a += to;
        common.r_b += turned.rotate_vec(to);
        self.pin = -to;
    }

    /// What it needs of how hard the two are to turn, which changes when they turn far.
    pub(crate) fn weigh(&mut self, common: &Common) {
        self.inv_i_sum = add_mat3(&common.inv_i_a, &common.inv_i_b);
    }

    pub(crate) fn prepare(&mut self, common: &mut Common, step: &Step) {
        self.pin = Vec3::ZERO;
        if self.linear_hertz == 0.0 && self.angular_hertz == 0.0 {
            self.move_in(common);
        }
        common.ease(common.apart(), step);
        self.weigh(common);
        self.linear_spring = if self.linear_hertz == 0.0 {
            common.soft
        } else {
            Soft::new(self.linear_hertz, self.linear_damping, step.h)
        };
        self.angular_spring = if self.angular_hertz == 0.0 {
            common.soft
        } else {
            Soft::new(self.angular_hertz, self.angular_damping, step.h)
        };
        if common.fixed_rotation {
            self.angular_impulse = Vec3::ZERO;
        }
    }

    pub(crate) fn warm(&self, common: &Common, a: &mut State, b: &mut State) {
        let (r_a, r_b) = common.anchors(a, b);
        let p = self.linear_impulse;
        let t = self.angular_impulse;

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
        _step: &Step,
        push: bool,
    ) {
        let mut v_a = a.velocity;
        let mut w_a = a.spin;
        let mut v_b = b.velocity;
        let mut w_b = b.spin;

        // Angular constraint.
        if !common.fixed_rotation {
            let (quat_a, mut quat_b) = common.rotations(a, b);
            if quat_a.dot(quat_b) < 0.0 {
                quat_b = -quat_b;
            }
            let rel_q = quat_a.conjugate() * quat_b;

            let (bias, mass_scale, impulse_scale) = if push || self.angular_hertz > 0.0 {
                let delta_rot = delta_quat_to_rotation(rel_q, Quat::IDENTITY);
                let c = -quat_a.rotate_vec(delta_rot);
                (
                    c * self.angular_spring.bias,
                    self.angular_spring.mass,
                    self.angular_spring.impulse,
                )
            } else {
                (Vec3::ZERO, 1.0, 0.0)
            };

            let cdot = w_b - w_a;
            let sol = solve_angular_block(&self.inv_i_sum, cdot + bias);
            let impulse = sol * (-mass_scale) - self.angular_impulse * impulse_scale;
            self.angular_impulse += impulse;

            w_a -= common.inv_i_a * impulse;
            w_b += common.inv_i_b * impulse;
        }

        // Linear point-to-point constraint.
        {
            let (r_a, r_b) = common.anchors(a, b);
            let cdot = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_a));

            let (bias, mass_scale, impulse_scale) = if push || self.linear_hertz > 0.0 {
                let sep = common.separation(a, b, r_a, r_b);
                (
                    sep * self.linear_spring.bias,
                    self.linear_spring.mass,
                    self.linear_spring.impulse,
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
        let (force, torque) = (self.linear_impulse * inv_h, self.angular_impulse * inv_h);
        (force, torque - self.pin.cross(force))
    }
}
