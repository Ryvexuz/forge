//! Fixed (weld) joint: holds two frames together in both position and orientation.
//! Follows Box3D's `weld_joint.c` (MIT, © Erin Catto).

use crate::body::State;
use crate::joint::{Common, JointError, add_mat3, delta_quat_to_rotation, write_back};
use crate::math::{Mat3, Quat, Vec3, invert, solve3};
use crate::solver::HARD_HIT_SQ;
use crate::step::{Soft, Step};

/// What carries much is worked out this part of the way from the middle of the lighter one to where the joint is…
const STAYS: f32 = 0.8;
/// …if that is no further than so many times how far away on average the mass of the lighter one is.
const NEAR: f32 = 4.0;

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
    /// What twist it takes to turn the two against each other.
    angular_mass: Mat3,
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
            angular_mass: Mat3::ZERO,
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

    fn is_rigid(&self) -> bool {
        self.linear_hertz == 0.0 && self.angular_hertz == 0.0
    }

    /// Where a joint without any give is does not matter to the two, only to how much it twists. So
    /// it is worked out where little turns when it pulls: near the middle of the lighter one, if it is far
    /// from both, where the smallest turn would be a long way.
    fn move_in(&mut self, common: &mut Common) {
        let (a, b) = (common.inv_m_a, common.inv_m_b);
        let (a, b) = (a.x.max(a.y).max(a.z), b.x.max(b.y).max(b.z));
        if a + b == 0.0 {
            self.pin = Vec3::ZERO;
            return;
        }
        // Not across a gap between the two, or the way to the joint would grow with it.
        let middle = (common.r_a * a + common.r_b * b) * (-1.0 / (a + b));
        // There it yields to twists, which a light one between heavy ones cannot have: the more it carries the
        // nearer the joint stays to where it is, unless that is far away.
        let carries = self.linear_impulse.length_sq() * (a + b) * (a + b) / HARD_HIT_SQ;
        let trace = |m: &Mat3| m.cols[0].x + m.cols[1].y + m.cols[2].z;
        let turns = trace(&common.inv_i_a).max(trace(&common.inv_i_b));
        let far = (middle.length_sq() * turns / (3.0 * (a + b))).sqrt() / NEAR;
        let near = (2.0 - far).clamp(0.0, 1.0) * carries.min(1.0);
        let to = middle * (1.0 - STAYS * near);
        let turned = common.q_b * common.q_a.conjugate();
        common.r_a += to;
        common.r_b += turned.rotate_vec(to);
        // What twisted it before is another twist from here.
        self.angular_impulse -= (self.pin + to).cross(self.linear_impulse);
        self.pin = -to;
    }

    /// What it needs of how hard the two are to turn, which changes when they turn far.
    pub(crate) fn weigh(&mut self, common: &Common) {
        self.angular_mass = if common.fixed_rotation {
            Mat3::ZERO
        } else {
            invert(&add_mat3(&common.inv_i_a, &common.inv_i_b))
        };
    }

    pub(crate) fn prepare(&mut self, common: &mut Common, step: &Step) {
        if self.is_rigid() {
            self.move_in(common);
        } else {
            self.pin = Vec3::ZERO;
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

        // How the two turn against each other, and with what share of the mass and of the impulse that is stopped.
        let mut twist = Vec3::ZERO;
        let mut twist_soft = [1.0, 0.0];
        if !common.fixed_rotation {
            let (quat_a, mut quat_b) = common.rotations(a, b);
            if quat_a.dot(quat_b) < 0.0 {
                quat_b = -quat_b;
            }
            let rel_q = quat_a.conjugate() * quat_b;

            twist = w_b - w_a;
            if push || self.angular_hertz > 0.0 {
                let delta_rot = delta_quat_to_rotation(rel_q, Quat::IDENTITY);
                twist -= quat_a.rotate_vec(delta_rot) * self.angular_spring.bias;
                twist_soft = [self.angular_spring.mass, self.angular_spring.impulse];
            }
        }
        let [mass, impulse] = twist_soft;
        let turn = self.angular_mass * twist * -mass - self.angular_impulse * impulse;
        self.angular_impulse += turn;
        w_a -= common.inv_i_a * turn;
        w_b += common.inv_i_b * turn;

        let (r_a, r_b) = common.anchors(a, b);
        let mut apart = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_a));
        let (mut mass_scale, mut impulse_scale) = (1.0, 0.0);
        if push || self.linear_hertz > 0.0 {
            apart += common.separation(a, b, r_a, r_b) * self.linear_spring.bias;
            mass_scale = self.linear_spring.mass;
            impulse_scale = self.linear_spring.impulse;
        }

        // How the ends go apart when they are pushed along each axis, and how that turns the two.
        let m = common.inv_m_a + common.inv_m_b + Vec3::splat(common.gives);
        let mut k = [Vec3::ZERO; 3];
        let mut turns = [Vec3::ZERO; 3];
        for (i, axis) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().enumerate() {
            let s_a = common.inv_i_a * r_a.cross(axis);
            let s_b = common.inv_i_b * r_b.cross(axis);
            k[i] = m * axis + s_a.cross(r_a) + s_b.cross(r_b);
            turns[i] = s_a + s_b;
        }
        apart += self.linear_impulse * common.gives;
        // What pulls the ends together also turns the two, and that is stopped at once. If the twist only heard of it
        // the next time round, a light one between heavy ones would be thrown about. Springs do not do that.
        let stiff = if self.is_rigid() { -mass } else { 0.0 };
        let held = turns.map(|turn| self.angular_mass * turn * stiff);
        for (k, held) in k.iter_mut().zip(held) {
            *k += Vec3::new(turns[0].dot(held), turns[1].dot(held), turns[2].dot(held));
        }
        let sol = solve3(&Mat3::from_cols(k[0], k[1], k[2]), apart);
        let push = sol * -mass_scale - self.linear_impulse * impulse_scale;
        self.linear_impulse += push;
        let turn = held[0] * push.x + held[1] * push.y + held[2] * push.z;
        self.angular_impulse += turn;

        v_a -= common.inv_m_a * push;
        w_a -= common.inv_i_a * (r_a.cross(push) + turn);
        v_b += common.inv_m_b * push;
        w_b += common.inv_i_b * (r_b.cross(push) + turn);

        write_back(a, v_a, w_a);
        write_back(b, v_b, w_b);
    }

    pub(crate) fn load(&self, inv_h: f32) -> (Vec3, Vec3) {
        let (force, torque) = (self.linear_impulse * inv_h, self.angular_impulse * inv_h);
        (force, torque - self.pin.cross(force))
    }
}
