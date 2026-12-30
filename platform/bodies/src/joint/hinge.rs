//! Hinge (revolute) joint: rotates about local `+X`, with optional angle limits, motor or spring
//! drive, and pose muscle.
//! Follows Box3D's `revolute_joint.c` (MIT, © Erin Catto).

use core::f32::consts::PI;

use crate::body::{Body, State};
use crate::joint::{
    Common, Drive, JointError, Muscle, add_mat3, quat_axis_x, solve_point_constraint,
    twist_angle_x, write_back,
};
use crate::math::{Mat3, Quat, Vec3, solve2, unwind};
use crate::step::{Soft, Step};

const ROW_LIMIT_LOW: u8 = 1 << 0;
const ROW_LIMIT_HIGH: u8 = 1 << 1;
const ROW_MOTOR: u8 = 1 << 2;
const ROW_SPRING: u8 = 1 << 3;
const ROW_MUSCLE: u8 = 1 << 4;
const ROW_FRICTION: u8 = 1 << 5;
const ROW_NEEDS_ANGLE: u8 = ROW_LIMIT_LOW | ROW_LIMIT_HIGH | ROW_SPRING | ROW_MUSCLE;
/// Effective hinge pin radius in metres (`2 cm`) and bending-torque coupling factor (`0.2`).
/// When `Hinge::friction > 0.0`, the bearing friction torque cap is
/// `friction * (HINGE_BEARING_RADIUS * |linear_impulse| + HINGE_PERP_SCALE * |perp_impulse|)`.
pub(crate) const HINGE_BEARING_RADIUS: f32 = 0.02;
pub(crate) const HINGE_PERP_SCALE: f32 = 0.2;

/// Hinge joint about local `+X`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hinge {
    // Hot solve/warm fields kept contiguous.
    pub(crate) linear_impulse: Vec3,
    pub(crate) perp_impulse: [f32; 2],
    pub(crate) drive_impulse: f32,
    pub(crate) friction_impulse: f32,
    pub(crate) lower_impulse: f32,
    pub(crate) upper_impulse: f32,

    pub(crate) axis: Vec3,
    pub(crate) g_a: Vec3,
    pub(crate) g_b: Vec3,
    pub(crate) perp_y: Vec3,
    pub(crate) perp_z: Vec3,
    inv_i_sum: Mat3,
    pub(crate) axial_k: f32,
    pub(crate) axial_mass: f32,
    lower_clamped: f32,
    upper_clamped: f32,
    rows: u8,

    // Cold/configuration fields.
    spring_soft: Soft,
    /// Optional `[lower, upper]` angle limits in radians (within `[-0.99π, 0.99π]`).
    pub limits: Option<[f32; 2]>,
    /// Optional velocity motor or frequency-based spring drive.
    pub drive: Option<Drive>,
    /// Optional force-based pose muscle (used instead of `drive` when set).
    pub muscle: Option<Muscle>,
    /// Dry Coulomb bearing friction coefficient when passive (`0.0` by default, so doors and
    /// pendulums swing freely unless friction is asked for).
    pub friction: f32,
}

impl Default for Hinge {
    fn default() -> Self {
        Self::new()
    }
}

/// Computes which limit rows are near enough to activate during this step.
#[inline]
pub(crate) fn hinge_limit_mask(
    angle: f32,
    limits: [f32; 2],
    a: &Body,
    b: &Body,
    axis: Vec3,
    extra_speed: f32,
    dt: f32,
) -> (bool, bool) {
    let w_rel = (b.spin - a.spin).dot(axis).abs();
    let margin = 0.4 + (w_rel + extra_speed) * dt * 2.0;
    (angle - limits[0] < margin, limits[1] - angle < margin)
}

impl Hinge {
    pub fn new() -> Self {
        Self {
            linear_impulse: Vec3::ZERO,
            perp_impulse: [0.0; 2],
            drive_impulse: 0.0,
            friction_impulse: 0.0,
            lower_impulse: 0.0,
            upper_impulse: 0.0,
            axis: Vec3::X,
            g_a: Vec3::ZERO,
            g_b: Vec3::ZERO,
            perp_y: Vec3::Y,
            perp_z: Vec3::Z,
            inv_i_sum: Mat3::ZERO,
            axial_k: 0.0,
            axial_mass: 0.0,
            lower_clamped: -0.99 * PI,
            upper_clamped: 0.99 * PI,
            rows: 0,
            spring_soft: Soft::default(),
            limits: None,
            drive: None,
            muscle: None,
            friction: 0.0,
        }
    }

    pub fn check(&self) -> Result<(), JointError> {
        if !self.friction.is_finite() || self.friction < 0.0 {
            return Err(JointError::Invalid("hinge friction"));
        }
        if let Some([low, high]) = self.limits
            && (!low.is_finite() || !high.is_finite() || low > high)
        {
            return Err(JointError::Invalid("hinge limits"));
        }
        if let Some(d) = &self.drive {
            d.check()?;
        }
        if let Some(m) = &self.muscle {
            m.check()?;
        }
        Ok(())
    }

    pub(crate) fn reset_impulses(&mut self) {
        self.linear_impulse = Vec3::ZERO;
        self.perp_impulse = [0.0; 2];
        self.drive_impulse = 0.0;
        self.friction_impulse = 0.0;
        self.lower_impulse = 0.0;
        self.upper_impulse = 0.0;
    }

    /// What it needs of how hard the two are to turn, which changes when they turn far.
    pub(crate) fn weigh(&mut self, common: &Common) {
        self.inv_i_sum = add_mat3(&common.inv_i_a, &common.inv_i_b);
        let turned = [&common.inv_i_a, &common.inv_i_b].map(|inverse| *inverse * self.axis);
        [self.g_a, self.g_b] = turned;
        (self.axial_k, self.axial_mass) = axial(self.axis, turned);
    }

    pub(crate) fn prepare(&mut self, common: &mut Common, a: &Body, b: &Body, step: &Step) {
        let axis = quat_axis_x(common.q_a);
        self.axis = axis;
        self.weigh(common);

        let mut qb = common.q_b;
        if common.q_a.dot(qb) < 0.0 {
            qb = -qb;
        }
        let rel_q = common.q_a.conjugate() * qb;
        (self.perp_y, self.perp_z) = hinge_perp_axes(common.q_a, rel_q);

        if common.fixed_rotation {
            self.rows = 0;
            self.perp_impulse = [0.0; 2];
            self.drive_impulse = 0.0;
            self.friction_impulse = 0.0;
            self.lower_impulse = 0.0;
            self.upper_impulse = 0.0;
            common.position = 0.0;
            return;
        }

        let mut rows = 0u8;
        let mut extra_speed = 0.0;
        if self.muscle.is_some() {
            rows |= ROW_MUSCLE;
        } else if let Some(drive) = self.drive {
            match drive {
                Drive::Motor { speed, .. } => {
                    rows |= ROW_MOTOR;
                    extra_speed = speed.abs();
                }
                Drive::Spring { hertz, damping, .. } => {
                    rows |= ROW_SPRING;
                    // What swings turns about the hinge and not about its own middle.
                    let times = common.times_to_turn(axis);
                    self.spring_soft = Soft::heavier(hertz, damping, step.h, times);
                }
            }
        } else {
            self.drive_impulse = 0.0;
        }

        if self.friction > 0.0 && self.drive.is_none() && self.muscle.is_none() {
            rows |= ROW_FRICTION;
        } else {
            self.friction_impulse = 0.0;
        }

        if let Some([low_raw, high_raw]) = self.limits {
            let cap = 0.99 * PI;
            let low = low_raw.clamp(-cap, cap);
            let high = high_raw.clamp(-cap, cap);
            self.lower_clamped = low;
            self.upper_clamped = high;
            let angle = twist_angle_x(rel_q);
            common.position = angle;
            let (near_low, near_high) =
                hinge_limit_mask(angle, [low, high], a, b, axis, extra_speed, step.dt);
            if near_low {
                rows |= ROW_LIMIT_LOW;
            } else {
                self.lower_impulse = 0.0;
            }
            if near_high {
                rows |= ROW_LIMIT_HIGH;
            } else {
                self.upper_impulse = 0.0;
            }
        } else {
            self.friction_impulse = 0.0;
            self.lower_impulse = 0.0;
            self.upper_impulse = 0.0;
            if rows != 0 {
                common.position = twist_angle_x(rel_q);
            }
        }
        self.rows = rows;
    }

    pub(crate) fn warm(&self, common: &Common, a: &mut State, b: &mut State) {
        let (r_a, r_b) = common.anchors(a, b);
        let axial =
            self.drive_impulse + self.friction_impulse + self.lower_impulse - self.upper_impulse;
        let angular = self.perp_y * self.perp_impulse[0]
            + self.perp_z * self.perp_impulse[1]
            + self.axis * axial;
        let p = self.linear_impulse;

        let v_a = a.velocity - common.inv_m_a * p;
        let w_a = a.spin - common.inv_i_a * (r_a.cross(p) + angular);
        let v_b = b.velocity + common.inv_m_b * p;
        let w_b = b.spin + common.inv_i_b * (r_b.cross(p) + angular);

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

        if !common.fixed_rotation {
            let (quat_a, mut quat_b) = common.rotations(a, b);
            if quat_a.dot(quat_b) < 0.0 {
                quat_b = -quat_b;
            }
            let rel_q = quat_a.conjugate() * quat_b;

            // 1. Axial drive, muscle, and near limits about local +X (single bitmask check).
            let rows = self.rows;
            if rows & !ROW_FRICTION != 0 {
                let axis = self.axis;
                let k = self.axial_k;
                let axial_mass = self.axial_mass;
                let angle = if rows & ROW_NEEDS_ANGLE != 0 {
                    let ang = twist_angle_x(rel_q);
                    common.position = ang;
                    ang
                } else {
                    0.0
                };

                let mut axial_cdot = (w_b - w_a).dot(axis);
                let mut axial_impulse = 0.0;

                if rows & ROW_MUSCLE != 0 {
                    if push && let Some(muscle) = &self.muscle {
                        let denom = muscle.stiffness * step.h + muscle.damping;
                        if denom > 0.0 && muscle.max_torque > 0.0 {
                            let mut target = twist_angle_x(muscle.target);
                            if self.limits.is_some() {
                                target = target.clamp(self.lower_clamped, self.upper_clamped);
                            }
                            let c = unwind(angle - target);
                            let gamma = 1.0 / (step.h * denom);
                            let beta = muscle.stiffness / denom;
                            let eff = 1.0 / (k + gamma);
                            let old = self.drive_impulse;
                            let delta = -eff * (axial_cdot + beta * c + gamma * old);
                            let max_imp = muscle.max_torque * step.h;
                            let next = (old + delta).clamp(-max_imp, max_imp);
                            let applied = next - old;
                            self.drive_impulse = next;
                            axial_cdot += k * applied;
                            axial_impulse += applied;
                        }
                    }
                } else if rows & ROW_MOTOR != 0 {
                    if let Some(Drive::Motor { speed, max_force }) = self.drive {
                        let cdot = axial_cdot - speed;
                        let old = self.drive_impulse;
                        let max_imp = max_force * step.h;
                        let next = (old - axial_mass * cdot).clamp(-max_imp, max_imp);
                        let applied = next - old;
                        self.drive_impulse = next;
                        axial_cdot += k * applied;
                        axial_impulse += applied;
                    }
                } else if rows & ROW_SPRING != 0
                    && push
                    && let Some(Drive::Spring {
                        target, max_force, ..
                    }) = self.drive
                {
                    let c = unwind(angle - target);
                    let bias = self.spring_soft.bias * c;
                    let old = self.drive_impulse;
                    let mut delta = -self.spring_soft.mass * axial_mass * (axial_cdot + bias)
                        - self.spring_soft.impulse * old;
                    let mut next = old + delta;
                    if let Some(max_f) = max_force {
                        let max_imp = max_f * step.h;
                        next = next.clamp(-max_imp, max_imp);
                        delta = next - old;
                    }
                    self.drive_impulse = next;
                    axial_cdot += k * delta;
                    axial_impulse += delta;
                }

                if rows & ROW_LIMIT_LOW != 0 {
                    let c = angle - self.lower_clamped;
                    let (bias, mass_scale, impulse_scale) = if c > 0.0 {
                        (c * step.per_h, 1.0, 0.0)
                    } else if push {
                        (common.soft.bias * c, common.soft.mass, common.soft.impulse)
                    } else {
                        (0.0, 1.0, 0.0)
                    };
                    let old = self.lower_impulse;
                    let delta = (-mass_scale * axial_mass * (axial_cdot + bias)
                        - impulse_scale * old)
                        .max(-old);
                    self.lower_impulse = old + delta;
                    axial_cdot += k * delta;
                    axial_impulse += delta;
                }

                if rows & ROW_LIMIT_HIGH != 0 {
                    let c = self.upper_clamped - angle;
                    let (bias, mass_scale, impulse_scale) = if c > 0.0 {
                        (c * step.per_h, 1.0, 0.0)
                    } else if push {
                        (common.soft.bias * c, common.soft.mass, common.soft.impulse)
                    } else {
                        (0.0, 1.0, 0.0)
                    };
                    let old = self.upper_impulse;
                    let delta = (-mass_scale * axial_mass * (-axial_cdot + bias)
                        - impulse_scale * old)
                        .max(-old);
                    self.upper_impulse = old + delta;
                    axial_impulse -= delta;
                }

                w_a -= self.g_a * axial_impulse;
                w_b += self.g_b * axial_impulse;
            }

            // 2. Collinearity constraint (2x2 block keeping local +X axes aligned).
            let (bias, mass_scale, impulse_scale) = if push {
                (
                    [common.soft.bias * rel_q.y, common.soft.bias * rel_q.z],
                    common.soft.mass,
                    common.soft.impulse,
                )
            } else {
                ([0.0, 0.0], 1.0, 0.0)
            };

            let (perp_y, perp_z) = hinge_perp_axes(quat_a, rel_q);
            self.perp_y = perp_y;
            self.perp_z = perp_z;

            let ky = self.inv_i_sum * perp_y;
            let kz = self.inv_i_sum * perp_z;
            let kyy = perp_y.dot(ky);
            let kyz = perp_y.dot(kz);
            let kzz = perp_z.dot(kz);

            let w_rel = w_b - w_a;
            let rhs = [w_rel.dot(perp_y) + bias[0], w_rel.dot(perp_z) + bias[1]];
            let sol = solve2(kyy, kyz, kzz, rhs);
            let delta = [
                -mass_scale * sol[0] - impulse_scale * self.perp_impulse[0],
                -mass_scale * sol[1] - impulse_scale * self.perp_impulse[1],
            ];
            self.perp_impulse[0] += delta[0];
            self.perp_impulse[1] += delta[1];

            let ang = perp_y * delta[0] + perp_z * delta[1];
            w_a -= common.inv_i_a * ang;
            w_b += common.inv_i_b * ang;

            // 3. Bearing friction when `friction > 0` (before point constraint; active in both
            // push and relax so warm-started stiction stays bounded on reversals/unloading).
            if self.rows & ROW_FRICTION != 0 {
                let lin = self.linear_impulse;
                let lin_mag = lin.dot(lin).sqrt();
                let p0 = self.perp_impulse[0];
                let p1 = self.perp_impulse[1];
                let perp_mag = (p0 * p0 + p1 * p1).sqrt();
                let max_f =
                    self.friction * (HINGE_BEARING_RADIUS * lin_mag + HINGE_PERP_SCALE * perp_mag);
                let cdot = (w_b - w_a).dot(self.axis);
                let old = self.friction_impulse;
                let next = (old - self.axial_mass * cdot).clamp(-max_f, max_f);
                let delta = next - old;
                self.friction_impulse = next;
                w_a -= self.g_a * delta;
                w_b += self.g_b * delta;
            }
        }

        // 4. Point-to-point linear constraint (last so anchors stay tight).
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
        let axial =
            self.drive_impulse + self.friction_impulse + self.lower_impulse - self.upper_impulse;
        let angular = self.perp_y * self.perp_impulse[0]
            + self.perp_z * self.perp_impulse[1]
            + self.axis * axial;
        (self.linear_impulse * inv_h, angular * inv_h)
    }
}

/// How easily two turn against each other about `axis`, with what a turn about it does to each, and how
/// hard it is.
#[inline]
pub(crate) fn axial(axis: Vec3, turned: [Vec3; 2]) -> (f32, f32) {
    let k = axis.dot(turned[0] + turned[1]);
    (k, if k > 0.0 { 1.0 / k } else { 0.0 })
}

/// Jacobian directions for `[rel_q.y, rel_q.z] = 0` (collinearity of local `+X` axes).
#[inline]
pub(crate) fn hinge_perp_axes(quat_a: Quat, rel_q: Quat) -> (Vec3, Vec3) {
    let py = quat_a.rotate_vec(Vec3::new(-rel_q.z, rel_q.w, rel_q.x)) * 0.5;
    let pz = quat_a.rotate_vec(Vec3::new(rel_q.y, -rel_q.x, rel_q.w)) * 0.5;
    (py, pz)
}
