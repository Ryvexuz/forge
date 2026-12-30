//! Hinge (revolute) joint: rotates about local `+X`, with optional angle limits, motor or spring
//! drive, and pose muscle.
//! Follows Box3D's `revolute_joint.c` (MIT, © Erin Catto).

use core::f32::consts::PI;

use crate::body::State;
use crate::joint::{
    Common, Drive, JointError, Muscle, add_mat3, solve_point_constraint, twist_angle_x, write_back,
};
use crate::math::{Quat, Vec3, solve2, unwind};
use crate::step::{Soft, Step};

/// Hinge joint about local `+X`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hinge {
    /// Optional `[lower, upper]` angle limits in radians (within `[-0.99π, 0.99π]`).
    pub limits: Option<[f32; 2]>,
    /// Optional velocity motor or frequency-based spring drive.
    pub drive: Option<Drive>,
    /// Optional force-based pose muscle (used instead of `drive` when set).
    pub muscle: Option<Muscle>,

    pub(crate) linear_impulse: Vec3,
    pub(crate) perp_impulse: [f32; 2],
    pub(crate) drive_impulse: f32,
    pub(crate) lower_impulse: f32,
    pub(crate) upper_impulse: f32,

    pub(crate) axis: Vec3,
    pub(crate) perp_y: Vec3,
    pub(crate) perp_z: Vec3,
    axial_mass: f32,
    spring_soft: Soft,
}

impl Default for Hinge {
    fn default() -> Self {
        Self::new()
    }
}

impl Hinge {
    pub fn new() -> Self {
        Self {
            limits: None,
            drive: None,
            muscle: None,
            linear_impulse: Vec3::ZERO,
            perp_impulse: [0.0; 2],
            drive_impulse: 0.0,
            lower_impulse: 0.0,
            upper_impulse: 0.0,
            axis: Vec3::X,
            perp_y: Vec3::Y,
            perp_z: Vec3::Z,
            axial_mass: 0.0,
            spring_soft: Soft::default(),
        }
    }

    pub fn check(&self) -> Result<(), JointError> {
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
        self.lower_impulse = 0.0;
        self.upper_impulse = 0.0;
    }

    pub(crate) fn prepare(&mut self, common: &mut Common, step: &Step) {
        let inv_i_sum = add_mat3(&common.inv_i_a, &common.inv_i_b);
        self.axis = common.q_a.rotate_vec(Vec3::X);
        let k = self.axis.dot(inv_i_sum * self.axis);
        self.axial_mass = if k > 0.0 { 1.0 / k } else { 0.0 };

        let mut qb = common.q_b;
        if common.q_a.dot(qb) < 0.0 {
            qb = -qb;
        }
        let rel_q = common.q_a.conjugate() * qb;
        common.position = twist_angle_x(rel_q);
        (self.perp_y, self.perp_z) = hinge_perp_axes(common.q_a, rel_q);

        self.spring_soft = match self.drive {
            Some(Drive::Spring { hertz, damping, .. }) => Soft::new(hertz, damping, step.h),
            _ => Soft::default(),
        };

        if common.fixed_rotation {
            self.perp_impulse = [0.0; 2];
            self.drive_impulse = 0.0;
            self.lower_impulse = 0.0;
            self.upper_impulse = 0.0;
        } else {
            if self.limits.is_none() {
                self.lower_impulse = 0.0;
                self.upper_impulse = 0.0;
            }
            if self.drive.is_none() && self.muscle.is_none() {
                self.drive_impulse = 0.0;
            }
        }
    }

    pub(crate) fn warm(&self, common: &Common, a: &mut State, b: &mut State) {
        let (r_a, r_b) = common.anchors(a, b);
        let axial = self.drive_impulse + self.lower_impulse - self.upper_impulse;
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

        let (quat_a, mut quat_b) = common.rotations(a, b);
        if quat_a.dot(quat_b) < 0.0 {
            quat_b = -quat_b;
        }
        let rel_q = quat_a.conjugate() * quat_b;
        let angle = twist_angle_x(rel_q);
        common.position = angle;

        // Axial drive, muscle, and limits about local +X.
        if !common.fixed_rotation
            && (self.drive.is_some() || self.muscle.is_some() || self.limits.is_some())
        {
            let axis = quat_a.rotate_vec(Vec3::X);
            self.axis = axis;
            let g_a = common.inv_i_a * axis;
            let g_b = common.inv_i_b * axis;
            let k = axis.dot(g_a + g_b);
            let axial_mass = if k > 0.0 { 1.0 / k } else { 0.0 };
            self.axial_mass = axial_mass;

            let mut axial_cdot = (w_b - w_a).dot(axis);
            let mut axial_impulse = 0.0;

            if let Some(muscle) = &self.muscle {
                let denom = muscle.stiffness * step.h + muscle.damping;
                if denom > 0.0 && muscle.max_torque > 0.0 {
                    let mut target = twist_angle_x(muscle.target);
                    if let Some([low, high]) = self.limits {
                        target = target.clamp(low, high);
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
            } else if let Some(drive) = self.drive {
                match drive {
                    Drive::Motor { speed, max_force } => {
                        let cdot = axial_cdot - speed;
                        let old = self.drive_impulse;
                        let max_imp = max_force * step.h;
                        let next = (old - axial_mass * cdot).clamp(-max_imp, max_imp);
                        let applied = next - old;
                        self.drive_impulse = next;
                        axial_cdot += k * applied;
                        axial_impulse += applied;
                    }
                    Drive::Spring {
                        target, max_force, ..
                    } if push => {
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
                    Drive::Spring { .. } => {}
                }
            }

            if let Some([low_raw, high_raw]) = self.limits {
                let cap = 0.99 * PI;
                let low = low_raw.clamp(-cap, cap);
                let high = high_raw.clamp(-cap, cap);

                // Lower limit: angle >= low.
                {
                    let c = angle - low;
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

                // Upper limit: angle <= high.
                {
                    let c = high - angle;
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
            }

            w_a -= g_a * axial_impulse;
            w_b += g_b * axial_impulse;
        }

        // Collinearity constraint (2x2 block keeping local +X axes aligned).
        if !common.fixed_rotation {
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

            let inv_i_sum = add_mat3(&common.inv_i_a, &common.inv_i_b);
            let ky = inv_i_sum * perp_y;
            let kz = inv_i_sum * perp_z;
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
        }

        // Point-to-point linear constraint.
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
        let axial = self.drive_impulse + self.lower_impulse - self.upper_impulse;
        let angular = self.perp_y * self.perp_impulse[0]
            + self.perp_z * self.perp_impulse[1]
            + self.axis * axial;
        (self.linear_impulse * inv_h, angular * inv_h)
    }
}

/// Jacobian directions for `[rel_q.y, rel_q.z] = 0` (collinearity of local `+X` axes).
#[inline]
pub(crate) fn hinge_perp_axes(quat_a: Quat, rel_q: Quat) -> (Vec3, Vec3) {
    let v = Vec3::new(rel_q.x, rel_q.y, rel_q.z);
    let py = quat_a.rotate_vec(Vec3::Y * rel_q.w + v.cross(Vec3::Y)) * 0.5;
    let pz = quat_a.rotate_vec(Vec3::Z * rel_q.w + v.cross(Vec3::Z)) * 0.5;
    (py, pz)
}
