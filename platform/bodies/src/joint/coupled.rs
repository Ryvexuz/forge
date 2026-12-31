//! Coupled mechanism joints: gears between two hinges, rack-and-pinion between a hinge and a
//! slider, and pulley between two bodies over two fixed world points.
//!
//! Follows Jolt's `GearConstraintPart`, `RackAndPinionConstraintPart`, and `PulleyConstraint`
//! (MIT, © Jorrit Rouwe), adapted to Box3D's soft-step solver (MIT, © Erin Catto).

use crate::body::State;
use crate::joint::{Common, JointError, normalize_or_zero, twist_angle_x, write_back};
use crate::math::{Quat, Vec3, some, usable_vec};
use crate::step::Step;

/// Whether one can be so many times as fast as the other.
fn is_ratio(ratio: f32) -> bool {
    (1e-6..=1e6).contains(&ratio.abs())
}

/// Where the axes of the two point now.
fn axes(common: &Common, a: &State, b: &State) -> [Vec3; 2] {
    let (a, b) = common.rotations(a, b);
    [a, b].map(|turn| turn.rotate_vec(Vec3::X))
}

/// Couples two rotating bodies about their local `+X` axes with gear ratio `ratio`:
/// `w_a · axis_a + ratio * (w_b · axis_b) = 0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gear {
    /// Rotation of body A per rotation of body B (positive turns in opposite directions).
    pub ratio: f32,

    pub(crate) impulse: f32,
    axis_a: Vec3,
    axis_b: Vec3,
    prev_q_a: Quat,
    prev_q_b: Quat,
    theta_a: f32,
    theta_b: f32,
    initialized: bool,
}

impl Gear {
    pub fn new(ratio: f32) -> Self {
        Self {
            ratio,
            impulse: 0.0,
            axis_a: Vec3::X,
            axis_b: Vec3::X,
            prev_q_a: Quat::IDENTITY,
            prev_q_b: Quat::IDENTITY,
            theta_a: 0.0,
            theta_b: 0.0,
            initialized: false,
        }
    }

    pub fn check(&self) -> Result<(), JointError> {
        if is_ratio(self.ratio) {
            Ok(())
        } else {
            Err(JointError::Invalid("gear ratio"))
        }
    }

    pub(crate) fn reset_impulses(&mut self) {
        self.impulse = 0.0;
        self.initialized = false;
        self.theta_a = 0.0;
        self.theta_b = 0.0;
    }

    pub(crate) fn prepare(&mut self, common: &Common, _step: &Step) {
        self.axis_a = common.q_a.rotate_vec(Vec3::X);
        self.axis_b = common.q_b.rotate_vec(Vec3::X);
        if self.initialized {
            self.theta_a += delta_twist_x(self.prev_q_a, common.q_a);
            self.theta_b += delta_twist_x(self.prev_q_b, common.q_b);
        } else {
            self.initialized = true;
        }
        self.prev_q_a = common.q_a;
        self.prev_q_b = common.q_b;
        if common.fixed_rotation {
            self.impulse = 0.0;
        }
    }

    pub(crate) fn warm(&self, common: &Common, a: &mut State, b: &mut State) {
        if common.fixed_rotation {
            return;
        }
        let [axis_a, axis_b] = axes(common, a, b);
        let w_a = a.spin + common.inv_i_a * (axis_a * self.impulse);
        let w_b = b.spin + common.inv_i_b * (axis_b * (self.ratio * self.impulse));
        write_back(a, a.velocity, w_a);
        write_back(b, b.velocity, w_b);
    }

    pub(crate) fn solve(
        &mut self,
        common: &Common,
        a: &mut State,
        b: &mut State,
        _step: &Step,
        push: bool,
    ) {
        if common.fixed_rotation {
            return;
        }
        let (quat_a, quat_b) = common.rotations(a, b);
        let [axis_a, axis_b] = axes(common, a, b);
        self.axis_a = axis_a;
        self.axis_b = axis_b;

        let g_a = common.inv_i_a * axis_a;
        let g_b = common.inv_i_b * (axis_b * self.ratio);
        let k = axis_a.dot(g_a) + (axis_b * self.ratio).dot(g_b);
        if k <= common.least_turn * (1.0 + self.ratio * self.ratio) {
            return;
        }
        let eff = 1.0 / k;

        let (bias, mass_scale, impulse_scale) = if push {
            let sub_a = delta_twist_x(common.q_a, quat_a);
            let sub_b = delta_twist_x(common.q_b, quat_b);
            let c = (self.theta_a + sub_a) + self.ratio * (self.theta_b + sub_b);
            (common.soft.bias * c, common.soft.mass, common.soft.impulse)
        } else {
            (0.0, 1.0, 0.0)
        };

        let cdot = axis_a.dot(a.spin) + self.ratio * axis_b.dot(b.spin);
        let delta = -mass_scale * eff * (cdot + bias) - impulse_scale * self.impulse;
        self.impulse += delta;

        let w_a = a.spin + g_a * delta;
        let w_b = b.spin + g_b * delta;
        write_back(a, a.velocity, w_a);
        write_back(b, b.velocity, w_b);
    }

    pub(crate) fn load(&self, inv_h: f32) -> (Vec3, Vec3) {
        (Vec3::ZERO, self.axis_a * (self.impulse * inv_h))
    }
}

/// Couples body A's rotation about its local `+X` (pinion) to body B's translation along its
/// local `+X` (rack): `w_a · axis_a - ratio * (v_b · axis_b) = 0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RackAndPinion {
    /// Radians of body A per metre of body B (`2π / rack_length_per_turn`).
    pub ratio: f32,

    pub(crate) impulse: f32,
    axis_a: Vec3,
    axis_b: Vec3,
    /// How A was turned when this was pushed last.
    prev_q_a: Quat,
    theta_a: f32,
    /// How far B went along its axis, wherever that pointed at the time. As one way from where it began,
    /// a rack that turns would be somewhere else without having moved, and be thrown back.
    travel_b: f32,
    /// Where B was when the step began, and how far it had gone from there when this was pushed last.
    centre_b: Vec3,
    seen_b: Vec3,
    initialized: bool,
}

impl RackAndPinion {
    pub fn new(ratio: f32) -> Self {
        Self {
            ratio,
            impulse: 0.0,
            axis_a: Vec3::X,
            axis_b: Vec3::X,
            prev_q_a: Quat::IDENTITY,
            theta_a: 0.0,
            travel_b: 0.0,
            centre_b: Vec3::ZERO,
            seen_b: Vec3::ZERO,
            initialized: false,
        }
    }

    pub fn check(&self) -> Result<(), JointError> {
        if is_ratio(self.ratio) {
            Ok(())
        } else {
            Err(JointError::Invalid("rack and pinion ratio"))
        }
    }

    pub(crate) fn reset_impulses(&mut self) {
        self.impulse = 0.0;
        self.initialized = false;
        self.theta_a = 0.0;
        self.travel_b = 0.0;
    }

    pub(crate) fn prepare(&mut self, common: &Common, centre_b: Vec3, _step: &Step) {
        if self.initialized {
            self.go(common.q_a, centre_b - self.centre_b);
        } else {
            self.initialized = true;
            self.prev_q_a = common.q_a;
        }
        self.axis_a = common.q_a.rotate_vec(Vec3::X);
        self.axis_b = common.q_b.rotate_vec(Vec3::X);
        self.centre_b = centre_b;
        self.seen_b = Vec3::ZERO;
    }

    /// Adds up what the two did since it was pushed last: B went along the axis as that was then.
    fn go(&mut self, q_a: Quat, moved_b: Vec3) {
        self.theta_a += delta_twist_x(self.prev_q_a, q_a);
        self.travel_b += (moved_b - self.seen_b).dot(self.axis_b);
        self.prev_q_a = q_a;
        self.seen_b = moved_b;
    }

    pub(crate) fn warm(&self, common: &Common, a: &mut State, b: &mut State) {
        let [axis_a, axis_b] = axes(common, a, b);
        let w_a = a.spin + common.inv_i_a * (axis_a * self.impulse);
        let v_b = b.velocity - common.inv_m_b * (axis_b * (self.ratio * self.impulse));
        write_back(a, a.velocity, w_a);
        write_back(b, v_b, b.spin);
    }

    pub(crate) fn solve(
        &mut self,
        common: &Common,
        a: &mut State,
        b: &mut State,
        _step: &Step,
        push: bool,
    ) {
        let quat_a = common.rotations(a, b).0;
        let [axis_a, axis_b] = axes(common, a, b);
        if push {
            self.go(quat_a, b.moved);
            self.axis_a = axis_a;
            self.axis_b = axis_b;
        }

        let g_a = common.inv_i_a * axis_a;
        let m_b_axis = common.inv_m_b * axis_b;
        let k = axis_a.dot(g_a) + self.ratio * self.ratio * axis_b.dot(m_b_axis);
        if k <= common.least_turn + common.least_move * (self.ratio * self.ratio) {
            return;
        }
        let eff = 1.0 / k;

        let (bias, mass_scale, impulse_scale) = if push {
            let c = self.theta_a - self.ratio * self.travel_b;
            (common.soft.bias * c, common.soft.mass, common.soft.impulse)
        } else {
            (0.0, 1.0, 0.0)
        };

        let cdot = axis_a.dot(a.spin) - self.ratio * axis_b.dot(b.velocity);
        let delta = -mass_scale * eff * (cdot + bias) - impulse_scale * self.impulse;
        self.impulse += delta;

        let w_a = a.spin + g_a * delta;
        let v_b = b.velocity - m_b_axis * (self.ratio * delta);
        write_back(a, a.velocity, w_a);
        write_back(b, v_b, b.spin);
    }

    pub(crate) fn load(&self, inv_h: f32) -> (Vec3, Vec3) {
        (
            -self.axis_b * (self.ratio * self.impulse * inv_h),
            self.axis_a * (self.impulse * inv_h),
        )
    }
}

/// Pulley connecting anchor A and anchor B over two fixed world pulley points `fixed_a` and
/// `fixed_b`, keeping `|p_a - fixed_a| + ratio * |p_b - fixed_b|` in `[min_length, max_length]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pulley {
    /// Fixed world point above/beside body A.
    pub fixed_a: Vec3,
    /// Fixed world point above/beside body B.
    pub fixed_b: Vec3,
    /// Block-and-tackle ratio (1.0 for a simple pulley).
    pub ratio: f32,
    /// Minimum total rope length (`0.0` allows slack).
    pub min_length: f32,
    /// Maximum total rope length.
    pub max_length: f32,

    pub(crate) lower_impulse: f32,
    pub(crate) upper_impulse: f32,
    delta_a0: Vec3,
    delta_b0: Vec3,
    normal_a: Vec3,
    normal_b: Vec3,
}

impl Pulley {
    pub fn new(fixed_a: Vec3, fixed_b: Vec3, ratio: f32, min_length: f32, max_length: f32) -> Self {
        Self {
            fixed_a,
            fixed_b,
            ratio,
            min_length,
            max_length,
            lower_impulse: 0.0,
            upper_impulse: 0.0,
            delta_a0: Vec3::ZERO,
            delta_b0: Vec3::ZERO,
            normal_a: -Vec3::Y,
            normal_b: -Vec3::Y,
        }
    }

    pub fn check(&self) -> Result<(), JointError> {
        if !usable_vec(self.fixed_a)
            || !usable_vec(self.fixed_b)
            || !is_ratio(self.ratio)
            || self.ratio < 0.0
            || !some(self.min_length)
            || !some(self.max_length)
            || self.max_length < self.min_length
        {
            return Err(JointError::Invalid("pulley"));
        }
        Ok(())
    }

    pub(crate) fn reset_impulses(&mut self) {
        self.lower_impulse = 0.0;
        self.upper_impulse = 0.0;
    }

    /// How much it moves the two along the rope, with [`Self::normal_a`] and the other, to pull with one.
    fn moves(&self, common: &Common, [r_a, r_b]: [Vec3; 2]) -> f32 {
        let (n_a, n_b) = (self.normal_a, self.normal_b * self.ratio);
        let (r_a_n, r_b_n) = (r_a.cross(n_a), r_b.cross(n_b));
        n_a.dot(common.inv_m_a * n_a)
            + r_a_n.dot(common.inv_i_a * r_a_n)
            + n_b.dot(common.inv_m_b * n_b)
            + r_b_n.dot(common.inv_i_b * r_b_n)
    }

    pub(crate) fn prepare(&mut self, common: &mut Common, centres: [Vec3; 2], step: &Step) {
        self.delta_a0 = (centres[0] + common.r_a) - self.fixed_a;
        self.delta_b0 = (centres[1] + common.r_b) - self.fixed_b;
        let len_a = self.delta_a0.length();
        let len_b = self.delta_b0.length();
        if len_a > 1e-6 {
            self.normal_a = self.delta_a0 * (1.0 / len_a);
        }
        if len_b > 1e-6 {
            self.normal_b = self.delta_b0 * (1.0 / len_b);
        }
        common.position = len_a + self.ratio * len_b;
        if common.torn {
            self.ease(common, step);
        }
    }

    /// [`Common::ease`] for a rope that somebody made too long or too short.
    fn ease(&self, common: &mut Common, step: &Step) {
        let long = common.position;
        let close = common.soft.bias * (long - long.min(self.max_length).max(self.min_length));
        let moves = self.moves(common, [common.r_a, common.r_b]);
        if close == 0.0 || moves == 0.0 {
            return;
        }
        let pull = close.abs() / moves;
        let turns_a = common.inv_i_a * common.r_a.cross(self.normal_a);
        let turns_b = common.inv_i_b * common.r_b.cross(self.normal_b * self.ratio);
        let turns = pull * turns_a.length_sq().max(turns_b.length_sq()).sqrt();
        let [most, turn] = common.closing(step);
        common.soft.bias *= (most / close.abs()).min(turn / turns).min(1.0);
    }

    pub(crate) fn warm(&self, common: &Common, a: &mut State, b: &mut State) {
        let (r_a, r_b) = common.anchors(a, b);
        let lambda = self.lower_impulse - self.upper_impulse;
        if lambda == 0.0 {
            return;
        }
        let p_a = self.normal_a * lambda;
        let p_b = self.normal_b * (self.ratio * lambda);

        let v_a = a.velocity + common.inv_m_a * p_a;
        let w_a = a.spin + common.inv_i_a * r_a.cross(p_a);
        let v_b = b.velocity + common.inv_m_b * p_b;
        let w_b = b.spin + common.inv_i_b * r_b.cross(p_b);

        write_back(a, v_a, w_a);
        write_back(b, v_b, w_b);
    }

    pub(crate) fn solve(
        &mut self,
        common: &mut Common,
        a: &mut State,
        b: &mut State,
        step: &Step,
        push: bool,
    ) {
        let mut v_a = a.velocity;
        let mut w_a = a.spin;
        let mut v_b = b.velocity;
        let mut w_b = b.spin;

        let (r_a, r_b) = common.anchors(a, b);
        let delta_a = self.delta_a0 + a.moved + (r_a - common.r_a);
        let delta_b = self.delta_b0 + b.moved + (r_b - common.r_b);

        let len_a = delta_a.length();
        let len_b = delta_b.length();
        let n_a = normalize_or_zero(delta_a);
        if n_a != Vec3::ZERO {
            self.normal_a = n_a;
        }
        let n_b = normalize_or_zero(delta_b);
        if n_b != Vec3::ZERO {
            self.normal_b = n_b;
        }
        let n_a = self.normal_a;
        let n_b = self.normal_b;

        let length = len_a + self.ratio * len_b;
        common.position = length;

        let r_a_n = r_a.cross(n_a);
        let r_b_n = r_b.cross(n_b) * self.ratio;
        let k = self.moves(common, [r_a, r_b]);
        if k <= common.least_move * (1.0 + self.ratio * self.ratio) {
            return;
        }
        let eff = 1.0 / k;

        // Lower limit: length >= min_length (only if min_length > 0).
        if self.min_length > 0.0 {
            let c = length - self.min_length;
            let cdot = n_a.dot(v_a) + r_a_n.dot(w_a) + self.ratio * n_b.dot(v_b) + r_b_n.dot(w_b);
            let old = self.lower_impulse;
            let delta = common.stop(step, push, eff, c, cdot + common.gives * old, old);
            let next = old + delta;
            self.lower_impulse = next;

            let p_a = n_a * delta;
            let p_b = n_b * (self.ratio * delta);
            v_a += common.inv_m_a * p_a;
            w_a += common.inv_i_a * (r_a_n * delta);
            v_b += common.inv_m_b * p_b;
            w_b += common.inv_i_b * (r_b_n * delta);
        } else {
            self.lower_impulse = 0.0;
        }

        // Upper limit: length <= max_length.
        {
            let c = self.max_length - length;
            let cdot =
                -(n_a.dot(v_a) + r_a_n.dot(w_a) + self.ratio * n_b.dot(v_b) + r_b_n.dot(w_b));
            let old = self.upper_impulse;
            let delta = common.stop(step, push, eff, c, cdot + common.gives * old, old);
            let next = old + delta;
            let neg_delta = -delta;
            self.upper_impulse = next;

            let p_a = n_a * neg_delta;
            let p_b = n_b * (self.ratio * neg_delta);
            v_a += common.inv_m_a * p_a;
            w_a += common.inv_i_a * (r_a_n * neg_delta);
            v_b += common.inv_m_b * p_b;
            w_b += common.inv_i_b * (r_b_n * neg_delta);
        }

        write_back(a, v_a, w_a);
        write_back(b, v_b, w_b);
    }

    pub(crate) fn load(&self, inv_h: f32) -> (Vec3, Vec3) {
        let lambda = self.lower_impulse - self.upper_impulse;
        (self.normal_a * (lambda * inv_h), Vec3::ZERO)
    }
}

#[inline]
fn delta_twist_x(from: Quat, to: Quat) -> f32 {
    let mut t = to;
    if from.dot(t) < 0.0 {
        t = -t;
    }
    twist_angle_x(from.conjugate() * t)
}
