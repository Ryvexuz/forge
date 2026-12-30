//! Distance joint: rod, rope, and damped spring between two anchor points, with optional length
//! limits and linear motor.
//! Follows Box3D's `distance_joint.c` (MIT, © Erin Catto).

use crate::body::{Body, State};
use crate::joint::{Common, JointError, write_back};
use crate::math::Vec3;
use crate::step::{Soft, Step};

const ROW_RIGID: u8 = 1 << 0;
const ROW_SPRING: u8 = 1 << 1;
const ROW_LIMIT_LOW: u8 = 1 << 2;
const ROW_LIMIT_HIGH: u8 = 1 << 3;
const ROW_MOTOR: u8 = 1 << 4;

/// Distance constraint between two points: rod (rigid), rope (upper limit only), or damped spring.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Distance {
    // Hot solve/warm fields kept contiguous.
    pub(crate) impulse: f32,
    pub(crate) lower_impulse: f32,
    pub(crate) upper_impulse: f32,
    pub(crate) motor_impulse: f32,
    axial_k: f32,
    axial_mass: f32,
    min_len: f32,
    max_len: f32,
    rows: u8,
    last_axis: Vec3,

    // Cold/configuration fields.
    spring_soft: Soft,
    /// Rest length in metres.
    pub length: f32,
    /// Optional `[min, max]` length limits in metres.
    pub limits: Option<[f32; 2]>,
    /// Optional `(hertz, damping)` spring. When `None` and `limits` is `None`, behaves as a rigid
    /// rod of `length`.
    pub spring: Option<(f32, f32)>,
    /// Optional `(speed, max_force)` motor changing the distance.
    pub motor: Option<(f32, f32)>,
}

impl Distance {
    /// Rigid rod holding two points at `length` metres apart.
    pub fn rod(length: f32) -> Self {
        Self {
            impulse: 0.0,
            lower_impulse: 0.0,
            upper_impulse: 0.0,
            motor_impulse: 0.0,
            axial_k: 0.0,
            axial_mass: 0.0,
            min_len: 0.0,
            max_len: f32::INFINITY,
            rows: ROW_RIGID,
            last_axis: Vec3::Y,
            spring_soft: Soft::default(),
            length,
            limits: None,
            spring: None,
            motor: None,
        }
    }

    /// Rope keeping two points at most `max_length` metres apart (slack below it).
    pub fn rope(max_length: f32) -> Self {
        Self {
            impulse: 0.0,
            lower_impulse: 0.0,
            upper_impulse: 0.0,
            motor_impulse: 0.0,
            axial_k: 0.0,
            axial_mass: 0.0,
            min_len: 0.0,
            max_len: max_length,
            rows: ROW_LIMIT_HIGH,
            last_axis: Vec3::Y,
            spring_soft: Soft::default(),
            length: max_length,
            limits: Some([0.0, max_length]),
            spring: None,
            motor: None,
        }
    }

    /// Damped spring pulling and pushing two points toward `length` metres apart.
    pub fn spring(length: f32, hertz: f32, damping: f32) -> Self {
        Self {
            impulse: 0.0,
            lower_impulse: 0.0,
            upper_impulse: 0.0,
            motor_impulse: 0.0,
            axial_k: 0.0,
            axial_mass: 0.0,
            min_len: 0.0,
            max_len: f32::INFINITY,
            rows: ROW_SPRING,
            last_axis: Vec3::Y,
            spring_soft: Soft::default(),
            length,
            limits: None,
            spring: Some((hertz, damping)),
            motor: None,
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

    /// How hard the two are to push apart along `axis`, at the ends of their arms.
    pub(crate) fn weigh(&mut self, common: &Common, arms: [Vec3; 2], axis: Vec3) {
        let [cr_a, cr_b] = arms.map(|arm| arm.cross(axis));
        let m_axis = if common.linear_locked {
            axis.dot((common.inv_m_a + common.inv_m_b) * axis)
        } else {
            common.inv_m_a.x + common.inv_m_b.x
        };
        let k = m_axis + cr_a.dot(common.inv_i_a * cr_a) + cr_b.dot(common.inv_i_b * cr_b);
        self.axial_k = k;
        self.axial_mass = if k > 0.0 { 1.0 / k } else { 0.0 };
    }

    pub(crate) fn prepare(&mut self, common: &mut Common, a: &Body, b: &Body, step: &Step) {
        let sep = (common.r_b - common.r_a) + common.delta_centre;
        let len_sq = sep.length_sq();
        let (length, axis) = if len_sq > 1000.0 * f32::MIN_POSITIVE {
            let len = len_sq.sqrt();
            (len, sep * (1.0 / len))
        } else {
            (0.0, Vec3::ZERO)
        };
        common.position = length;
        if axis != Vec3::ZERO {
            self.last_axis = axis;
        }

        // Once per step (as in Box3D's `distance_joint.c`), unless one turns far.
        self.weigh(common, [common.r_a, common.r_b], axis);

        if self.is_rigid() {
            self.rows = ROW_RIGID;
            self.lower_impulse = 0.0;
            self.upper_impulse = 0.0;
            self.motor_impulse = 0.0;
            return;
        }

        let mut rows = 0u8;
        if let Some((hertz, damping)) = self.spring {
            rows |= ROW_SPRING;
            self.spring_soft = Soft::new(hertz, damping, step.h);
        } else {
            self.impulse = 0.0;
        }

        let mut extra_speed = 0.0;
        if let Some((speed, _)) = self.motor {
            rows |= ROW_MOTOR;
            extra_speed = speed.abs();
        } else {
            self.motor_impulse = 0.0;
        }

        if let Some([min_len, max_len]) = self.limits {
            self.min_len = min_len;
            self.max_len = max_len;
            let v_rel = (b.velocity - a.velocity).length()
                + a.spin.length() * common.r_a.length()
                + b.spin.length() * common.r_b.length();
            let margin = 0.15 + (v_rel + extra_speed + 10.0 * step.dt) * step.dt * 2.0;
            if min_len > 0.0 && length - min_len < margin {
                rows |= ROW_LIMIT_LOW;
            } else {
                self.lower_impulse = 0.0;
            }
            if max_len.is_finite() && max_len - length < margin {
                rows |= ROW_LIMIT_HIGH;
            } else {
                self.upper_impulse = 0.0;
            }
        } else {
            self.lower_impulse = 0.0;
            self.upper_impulse = 0.0;
        }
        self.rows = rows;
    }

    pub(crate) fn warm(&self, common: &Common, a: &mut State, b: &mut State) {
        let axial = self.impulse + self.lower_impulse - self.upper_impulse + self.motor_impulse;
        if axial == 0.0 {
            return;
        }
        let (r_a, r_b) = common.anchors(a, b);
        let sep = common.separation(a, b, r_a, r_b);
        let len_sq = sep.length_sq();
        if len_sq <= 1000.0 * f32::MIN_POSITIVE {
            return;
        }
        let p = sep * (axial / len_sq.sqrt());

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
        let rows = self.rows;
        if rows == 0 {
            return;
        }

        let (r_a, r_b) = common.anchors(a, b);
        let sep = common.separation(a, b, r_a, r_b);
        let len_sq = sep.length_sq();
        if len_sq <= 1000.0 * f32::MIN_POSITIVE {
            common.position = 0.0;
            return;
        }
        let length = len_sq.sqrt();
        common.position = length;
        let axis = sep * (1.0 / length);
        self.last_axis = axis;

        let mut v_a = a.velocity;
        let mut w_a = a.spin;
        let mut v_b = b.velocity;
        let mut w_b = b.spin;

        let vr = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_a));
        let mut cdot = axis.dot(vr);
        let axial_mass = self.axial_mass;

        let total_delta = if rows == ROW_RIGID {
            let c = length - self.length;
            let (bias, mass_scale, impulse_scale) = if push {
                (common.soft.bias * c, common.soft.mass, common.soft.impulse)
            } else {
                (0.0, 1.0, 0.0)
            };
            let delta = -mass_scale * axial_mass * (cdot + bias) - impulse_scale * self.impulse;
            self.impulse += delta;
            delta
        } else {
            let k = self.axial_k;
            let mut sum = 0.0;

            if rows & ROW_SPRING != 0 && push {
                let c = length - self.length;
                let bias = self.spring_soft.bias * c;
                let delta = -self.spring_soft.mass * axial_mass * (cdot + bias)
                    - self.spring_soft.impulse * self.impulse;
                self.impulse += delta;
                cdot += k * delta;
                sum += delta;
            }

            if rows & ROW_LIMIT_LOW != 0 {
                let c = length - self.min_len;
                let (bias, mass_scale, impulse_scale) = if c > 0.0 {
                    (c * step.per_h, 1.0, 0.0)
                } else if push {
                    (common.soft.bias * c, common.soft.mass, common.soft.impulse)
                } else {
                    (0.0, 1.0, 0.0)
                };
                let old = self.lower_impulse;
                let next =
                    (old - mass_scale * axial_mass * (cdot + bias) - impulse_scale * old).max(0.0);
                let delta = next - old;
                self.lower_impulse = next;
                cdot += k * delta;
                sum += delta;
            }

            if rows & ROW_LIMIT_HIGH != 0 {
                let c = self.max_len - length;
                let (bias, mass_scale, impulse_scale) = if c > 0.0 {
                    (c * step.per_h, 1.0, 0.0)
                } else if push {
                    (common.soft.bias * c, common.soft.mass, common.soft.impulse)
                } else {
                    (0.0, 1.0, 0.0)
                };
                let old = self.upper_impulse;
                let next =
                    (old - mass_scale * axial_mass * (-cdot + bias) - impulse_scale * old).max(0.0);
                let delta = next - old;
                self.upper_impulse = next;
                cdot -= k * delta;
                sum -= delta;
            }

            if rows & ROW_MOTOR != 0
                && let Some((speed, max_force)) = self.motor
            {
                let old = self.motor_impulse;
                let max_imp = max_force * step.h;
                let next = (old + axial_mass * (speed - cdot)).clamp(-max_imp, max_imp);
                let delta = next - old;
                self.motor_impulse = next;
                sum += delta;
            }
            sum
        };

        if total_delta != 0.0 {
            let p = axis * total_delta;
            v_a -= common.inv_m_a * p;
            w_a -= common.inv_i_a * r_a.cross(p);
            v_b += common.inv_m_b * p;
            w_b += common.inv_i_b * r_b.cross(p);

            write_back(a, v_a, w_a);
            write_back(b, v_b, w_b);
        }
    }

    pub(crate) fn load(&self, _common: &Common, inv_h: f32) -> (Vec3, Vec3) {
        let axial = self.impulse + self.lower_impulse - self.upper_impulse + self.motor_impulse;
        (self.last_axis * (axial * inv_h), Vec3::ZERO)
    }
}
