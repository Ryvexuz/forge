//! Distance joint: rod, rope, and damped spring between two anchor points, with optional length
//! limits and linear motor.
//! Follows Box3D's `distance_joint.c` (MIT, © Erin Catto).

use crate::body::State;
use crate::joint::{Common, JointError, normalize_or_zero, write_back};
use crate::math::Vec3;
use crate::step::{Soft, Step};

/// Distance constraint between two points: rod (rigid), rope (upper limit only), or damped spring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Distance {
    /// Rest length in metres.
    pub length: f32,
    /// Optional `[min, max]` length limits in metres.
    pub limits: Option<[f32; 2]>,
    /// Optional `(hertz, damping)` spring. When `None` and `limits` is `None`, behaves as a rigid
    /// rod of `length`.
    pub spring: Option<(f32, f32)>,
    /// Optional `(speed, max_force)` motor changing the distance.
    pub motor: Option<(f32, f32)>,

    pub(crate) impulse: f32,
    pub(crate) lower_impulse: f32,
    pub(crate) upper_impulse: f32,
    pub(crate) motor_impulse: f32,

    last_axis: Vec3,
    spring_soft: Soft,
}

impl Distance {
    /// Rigid rod holding two points at `length` metres apart.
    pub fn rod(length: f32) -> Self {
        Self {
            length,
            limits: None,
            spring: None,
            motor: None,
            impulse: 0.0,
            lower_impulse: 0.0,
            upper_impulse: 0.0,
            motor_impulse: 0.0,
            last_axis: Vec3::Y,
            spring_soft: Soft::default(),
        }
    }

    /// Rope keeping two points at most `max_length` metres apart (slack below it).
    pub fn rope(max_length: f32) -> Self {
        Self {
            length: max_length,
            limits: Some([0.0, max_length]),
            spring: None,
            motor: None,
            impulse: 0.0,
            lower_impulse: 0.0,
            upper_impulse: 0.0,
            motor_impulse: 0.0,
            last_axis: Vec3::Y,
            spring_soft: Soft::default(),
        }
    }

    /// Damped spring pulling and pushing two points toward `length` metres apart.
    pub fn spring(length: f32, hertz: f32, damping: f32) -> Self {
        Self {
            length,
            limits: None,
            spring: Some((hertz, damping)),
            motor: None,
            impulse: 0.0,
            lower_impulse: 0.0,
            upper_impulse: 0.0,
            motor_impulse: 0.0,
            last_axis: Vec3::Y,
            spring_soft: Soft::default(),
        }
    }

    pub fn check(&self) -> Result<(), JointError> {
        if !self.length.is_finite() || self.length < 0.0 {
            return Err(JointError::Invalid("distance length"));
        }
        if let Some([low, high]) = self.limits
            && (!low.is_finite() || !high.is_finite() || low < 0.0 || low > high)
        {
            return Err(JointError::Invalid("distance limits"));
        }
        if let Some((hertz, damping)) = self.spring
            && (!hertz.is_finite() || hertz <= 0.0 || !damping.is_finite() || damping < 0.0)
        {
            return Err(JointError::Invalid("distance spring"));
        }
        if let Some((speed, max_force)) = self.motor
            && (!speed.is_finite() || !max_force.is_finite() || max_force < 0.0)
        {
            return Err(JointError::Invalid("distance motor"));
        }
        Ok(())
    }

    pub(crate) fn reset_impulses(&mut self) {
        self.impulse = 0.0;
        self.lower_impulse = 0.0;
        self.upper_impulse = 0.0;
        self.motor_impulse = 0.0;
    }

    /// True when the joint is a rigid rod (neither spring nor limits nor motor).
    #[inline]
    fn is_rigid(&self) -> bool {
        self.spring.is_none() && self.limits.is_none() && self.motor.is_none()
    }

    pub(crate) fn prepare(&mut self, common: &mut Common, step: &Step) {
        let sep = (common.r_b - common.r_a) + common.delta_centre;
        common.position = sep.length();
        let axis = normalize_or_zero(sep);
        if axis != Vec3::ZERO {
            self.last_axis = axis;
        }
        self.spring_soft = match self.spring {
            Some((hertz, damping)) => Soft::new(hertz, damping, step.h),
            None => Soft::default(),
        };

        if self.is_rigid() {
            self.lower_impulse = 0.0;
            self.upper_impulse = 0.0;
            self.motor_impulse = 0.0;
        } else {
            if self.spring.is_none() {
                self.impulse = 0.0;
            }
            if self.limits.is_none() {
                self.lower_impulse = 0.0;
                self.upper_impulse = 0.0;
            }
            if self.motor.is_none() {
                self.motor_impulse = 0.0;
            }
        }
    }

    pub(crate) fn warm(&self, common: &Common, a: &mut State, b: &mut State) {
        let (r_a, r_b) = common.anchors(a, b);
        let sep = common.separation(a, b, r_a, r_b);
        let axis = normalize_or_zero(sep);
        if axis == Vec3::ZERO {
            return;
        }
        let axial = self.impulse + self.lower_impulse - self.upper_impulse + self.motor_impulse;
        let p = axis * axial;

        let v_a = a.velocity - common.inv_m_a * p;
        let w_a = a.spin - common.inv_i_a * r_a.cross(p);
        let v_b = b.velocity + common.inv_m_b * p;
        let w_b = b.spin + common.inv_i_b * r_b.cross(p);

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
        let sep = common.separation(a, b, r_a, r_b);
        let length = sep.length();
        common.position = length;
        let axis = normalize_or_zero(sep);
        if axis == Vec3::ZERO {
            return;
        }
        self.last_axis = axis;

        let cr_a = r_a.cross(axis);
        let cr_b = r_b.cross(axis);
        let m_axis = axis.dot((common.inv_m_a + common.inv_m_b) * axis);
        let k = m_axis + cr_a.dot(common.inv_i_a * cr_a) + cr_b.dot(common.inv_i_b * cr_b);
        let axial_mass = if k > 0.0 { 1.0 / k } else { 0.0 };

        if self.is_rigid() {
            let vr = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_a));
            let cdot = axis.dot(vr);
            let c = length - self.length;
            let (bias, mass_scale, impulse_scale) = if push {
                (common.soft.bias * c, common.soft.mass, common.soft.impulse)
            } else {
                (0.0, 1.0, 0.0)
            };
            let delta = -mass_scale * axial_mass * (cdot + bias) - impulse_scale * self.impulse;
            self.impulse += delta;

            let p = axis * delta;
            v_a -= common.inv_m_a * p;
            w_a -= common.inv_i_a * r_a.cross(p);
            v_b += common.inv_m_b * p;
            w_b += common.inv_i_b * r_b.cross(p);
        } else {
            if self.spring.is_some() && push {
                let vr = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_a));
                let cdot = axis.dot(vr);
                let c = length - self.length;
                let bias = self.spring_soft.bias * c;
                let delta = -self.spring_soft.mass * axial_mass * (cdot + bias)
                    - self.spring_soft.impulse * self.impulse;
                self.impulse += delta;

                let p = axis * delta;
                v_a -= common.inv_m_a * p;
                w_a -= common.inv_i_a * r_a.cross(p);
                v_b += common.inv_m_b * p;
                w_b += common.inv_i_b * r_b.cross(p);
            }

            if let Some([min_len, max_len]) = self.limits {
                // Lower limit: length >= min_len (skip if min_len == 0).
                if min_len > 0.0 {
                    let vr = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_a));
                    let cdot = axis.dot(vr);
                    let c = length - min_len;
                    let (bias, mass_scale, impulse_scale) = if c > 0.0 {
                        (c * step.per_h, 1.0, 0.0)
                    } else if push {
                        (common.soft.bias * c, common.soft.mass, common.soft.impulse)
                    } else {
                        (0.0, 1.0, 0.0)
                    };
                    let old = self.lower_impulse;
                    let next =
                        (old - mass_scale * axial_mass * (cdot + bias) - impulse_scale * old)
                            .max(0.0);
                    let delta = next - old;
                    self.lower_impulse = next;

                    let p = axis * delta;
                    v_a -= common.inv_m_a * p;
                    w_a -= common.inv_i_a * r_a.cross(p);
                    v_b += common.inv_m_b * p;
                    w_b += common.inv_i_b * r_b.cross(p);
                } else {
                    self.lower_impulse = 0.0;
                }

                // Upper limit: length <= max_len.
                if max_len.is_finite() {
                    let vr = (v_a + w_a.cross(r_a)) - (v_b + w_b.cross(r_b));
                    let cdot = axis.dot(vr);
                    let c = max_len - length;
                    let (bias, mass_scale, impulse_scale) = if c > 0.0 {
                        (c * step.per_h, 1.0, 0.0)
                    } else if push {
                        (common.soft.bias * c, common.soft.mass, common.soft.impulse)
                    } else {
                        (0.0, 1.0, 0.0)
                    };
                    let old = self.upper_impulse;
                    let next =
                        (old - mass_scale * axial_mass * (cdot + bias) - impulse_scale * old)
                            .max(0.0);
                    let delta = next - old;
                    self.upper_impulse = next;

                    let p = axis * (-delta);
                    v_a -= common.inv_m_a * p;
                    w_a -= common.inv_i_a * r_a.cross(p);
                    v_b += common.inv_m_b * p;
                    w_b += common.inv_i_b * r_b.cross(p);
                } else {
                    self.upper_impulse = 0.0;
                }
            }

            if let Some((speed, max_force)) = self.motor {
                let vr = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_a));
                let cdot = axis.dot(vr);
                let old = self.motor_impulse;
                let max_imp = max_force * step.h;
                let next = (old + axial_mass * (speed - cdot)).clamp(-max_imp, max_imp);
                let delta = next - old;
                self.motor_impulse = next;

                let p = axis * delta;
                v_a -= common.inv_m_a * p;
                w_a -= common.inv_i_a * r_a.cross(p);
                v_b += common.inv_m_b * p;
                w_b += common.inv_i_b * r_b.cross(p);
            }
        }

        write_back(a, v_a, w_a);
        write_back(b, v_b, w_b);
    }

    pub(crate) fn load(&self, _common: &Common, inv_h: f32) -> (Vec3, Vec3) {
        let axial = self.impulse + self.lower_impulse - self.upper_impulse + self.motor_impulse;
        (self.last_axis * (axial * inv_h), Vec3::ZERO)
    }
}
