//! Slider (prismatic) joint: slides along local `+X` with locked rotation, optional travel limits,
//! and motor or spring drive.
//! Follows Box3D's `prismatic_joint.c` (MIT, © Erin Catto).

use crate::body::{Body, State};
use crate::joint::{Common, Drive, JointError, add_mat3, delta_quat_to_rotation, write_back};
use crate::math::{Mat3, Quat, Vec3, invert, solve2};
use crate::step::{Soft, Step};

const ROW_LIMIT_LOW: u8 = 1 << 0;
const ROW_LIMIT_HIGH: u8 = 1 << 1;
const ROW_MOTOR: u8 = 1 << 2;
const ROW_SPRING: u8 = 1 << 3;

/// Slider joint along local `+X`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slider {
    // Hot solve/warm fields kept contiguous.
    pub(crate) perp_impulse: [f32; 2],
    pub(crate) angular_impulse: Vec3,
    pub(crate) drive_impulse: f32,
    pub(crate) lower_impulse: f32,
    pub(crate) upper_impulse: f32,

    axis: Vec3,
    perp_y: Vec3,
    perp_z: Vec3,
    rotation_mass: Mat3,
    lower: f32,
    upper: f32,
    spec_dist: f32,
    rows: u8,

    // Cold/load/configuration fields.
    last_axis: Vec3,
    last_perp_y: Vec3,
    last_perp_z: Vec3,
    spring_soft: Soft,
    /// Optional `[lower, upper]` travel limits in metres.
    pub limits: Option<[f32; 2]>,
    /// Optional velocity motor or frequency-based spring drive.
    pub drive: Option<Drive>,
}

impl Default for Slider {
    fn default() -> Self {
        Self::new()
    }
}

impl Slider {
    pub fn new() -> Self {
        Self {
            perp_impulse: [0.0; 2],
            angular_impulse: Vec3::ZERO,
            drive_impulse: 0.0,
            lower_impulse: 0.0,
            upper_impulse: 0.0,
            axis: Vec3::X,
            perp_y: Vec3::Y,
            perp_z: Vec3::Z,
            rotation_mass: Mat3::ZERO,
            lower: 0.0,
            upper: 0.0,
            spec_dist: 0.0,
            rows: 0,
            last_axis: Vec3::X,
            last_perp_y: Vec3::Y,
            last_perp_z: Vec3::Z,
            spring_soft: Soft::default(),
            limits: None,
            drive: None,
        }
    }

    pub fn check(&self) -> Result<(), JointError> {
        if let Some([low, high]) = self.limits
            && (!low.is_finite() || !high.is_finite() || low > high)
        {
            return Err(JointError::Invalid("slider limits"));
        }
        if let Some(d) = &self.drive {
            d.check()?;
        }
        Ok(())
    }

    pub(crate) fn reset_impulses(&mut self) {
        self.perp_impulse = [0.0; 2];
        self.angular_impulse = Vec3::ZERO;
        self.drive_impulse = 0.0;
        self.lower_impulse = 0.0;
        self.upper_impulse = 0.0;
    }

    /// What it needs of how hard the two are to turn, which changes when they turn far.
    pub(crate) fn weigh(&mut self, common: &Common) {
        self.rotation_mass = if common.fixed_rotation {
            Mat3::ZERO
        } else {
            invert(&add_mat3(&common.inv_i_a, &common.inv_i_b))
        };
    }

    pub(crate) fn prepare(&mut self, common: &mut Common, a: &Body, b: &Body, step: &Step) {
        if common.fixed_rotation {
            self.angular_impulse = Vec3::ZERO;
        }
        self.weigh(common);

        let rot = common.q_a.to_mat3();
        self.axis = rot.cols[0];
        self.perp_y = rot.cols[1];
        self.perp_z = rot.cols[2];
        self.last_axis = self.axis;
        self.last_perp_y = self.perp_y;
        self.last_perp_z = self.perp_z;

        let d = (common.r_b - common.r_a) + common.delta_centre;
        let translation = d.dot(self.axis);
        common.position = translation;

        let mut rows = 0u8;
        let mut extra_speed = 0.0;
        if let Some(drive) = self.drive {
            match drive {
                Drive::Motor { speed, .. } => {
                    rows |= ROW_MOTOR;
                    extra_speed = speed.abs();
                }
                Drive::Spring { hertz, damping, .. } => {
                    rows |= ROW_SPRING;
                    // What slides cannot turn out of the way, so all of it has to be moved.
                    let times = common.times_to_shift(common.r_a + d, self.axis);
                    self.spring_soft = Soft::heavier(hertz, damping, step.h, times);
                }
            }
        } else {
            self.drive_impulse = 0.0;
        }

        if let Some([low, high]) = self.limits {
            self.lower = low;
            self.upper = high;
            let spec_dist = 0.25 * (high - low).max(0.04);
            self.spec_dist = spec_dist;
            let v_rel = (b.velocity - a.velocity).dot(self.axis).abs()
                + a.spin.length() * (common.r_a.length() + d.length())
                + b.spin.length() * common.r_b.length();
            let margin = spec_dist + 0.15 + (v_rel + extra_speed + 10.0 * step.dt) * step.dt * 2.0;
            if translation - low < margin {
                rows |= ROW_LIMIT_LOW;
            } else {
                self.lower_impulse = 0.0;
            }
            if high - translation < margin {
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
        let (r_a, r_b) = common.anchors(a, b);
        let d = common.separation(a, b, r_a, r_b);
        let r_ad = r_a + d;
        let turn_a = a.turn();

        let axial = self.drive_impulse + self.lower_impulse - self.upper_impulse;
        let p_local = self.axis * axial
            + self.perp_y * self.perp_impulse[0]
            + self.perp_z * self.perp_impulse[1];
        let p = turn_a.rotate_vec(p_local);

        let l_a = r_ad.cross(p) + self.angular_impulse;
        let l_b = r_b.cross(p) + self.angular_impulse;

        let v_a = a.velocity - common.inv_m_a * p;
        let w_a = a.spin - common.inv_i_a * l_a;
        let v_b = b.velocity + common.inv_m_b * p;
        let w_b = b.spin + common.inv_i_b * l_b;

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
        let d = common.separation(a, b, r_a, r_b);
        let r_ad = r_a + d;
        let turn_a = a.turn();

        // 1. Axial drive and near limits along local +X (single bitmask check).
        let rows = self.rows;
        if rows != 0 {
            let axis = turn_a.rotate_vec(self.axis);
            self.last_axis = axis;
            let s_ax = r_ad.cross(axis);
            let s_bx = r_b.cross(axis);
            let translation = d.dot(axis);
            common.position = translation;

            let m_axis = if common.linear_locked {
                axis.dot((common.inv_m_a + common.inv_m_b) * axis)
            } else {
                common.inv_m_a.x + common.inv_m_b.x
            };
            let ga_x = common.inv_i_a * s_ax;
            let gb_x = common.inv_i_b * s_bx;
            let ka = m_axis + s_ax.dot(ga_x) + s_bx.dot(gb_x);
            let axial_mass = if ka > common.least_move {
                1.0 / (ka + common.gives)
            } else {
                0.0
            };

            let v_rel = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_ad));
            let mut cdot = v_rel.dot(axis);
            let mut total_delta = 0.0;

            if rows & ROW_SPRING != 0 {
                if push
                    && let Some(Drive::Spring {
                        target, max_force, ..
                    }) = self.drive
                {
                    let c = translation - target;
                    let bias = self.spring_soft.bias * c;
                    let old = self.drive_impulse;
                    let mut delta = -self.spring_soft.mass * axial_mass * (cdot + bias)
                        - self.spring_soft.impulse * old;
                    let mut next = old + delta;
                    if let Some(max_f) = max_force {
                        let max_imp = max_f * step.h;
                        next = next.clamp(-max_imp, max_imp);
                        delta = next - old;
                    }
                    self.drive_impulse = next;
                    cdot += ka * delta;
                    total_delta += delta;
                }
            } else if rows & ROW_MOTOR != 0
                && let Some(Drive::Motor { speed, max_force }) = self.drive
            {
                let far = f32::INFINITY;
                let low = if rows & ROW_LIMIT_LOW != 0 {
                    translation - self.lower
                } else {
                    far
                };
                let high = if rows & ROW_LIMIT_HIGH != 0 {
                    self.upper - translation
                } else {
                    far
                };
                let speed = common.wanted(step, push, speed, [low, high]);
                let old = self.drive_impulse;
                let max_imp = max_force * step.h;
                let next = (old - axial_mass * (cdot - speed)).clamp(-max_imp, max_imp);
                let delta = next - old;
                self.drive_impulse = next;
                cdot += ka * delta;
                total_delta += delta;
            }

            if rows & ROW_LIMIT_LOW != 0 {
                let c = translation - self.lower;
                if c < self.spec_dist {
                    let old = self.lower_impulse;
                    let delta =
                        common.stop(step, push, axial_mass, c, cdot + common.gives * old, old);
                    let next = old + delta;
                    self.lower_impulse = next;
                    cdot += ka * delta;
                    total_delta += delta;
                } else {
                    self.lower_impulse = 0.0;
                }
            }

            if rows & ROW_LIMIT_HIGH != 0 {
                let c = self.upper - translation;
                if c < self.spec_dist {
                    let old = self.upper_impulse;
                    let delta =
                        common.stop(step, push, axial_mass, c, -cdot + common.gives * old, old);
                    let next = old + delta;
                    let neg_delta = -delta;
                    self.upper_impulse = next;
                    total_delta += neg_delta;
                } else {
                    self.upper_impulse = 0.0;
                }
            }

            if total_delta != 0.0 {
                let p = axis * total_delta;
                v_a -= common.inv_m_a * p;
                w_a -= ga_x * total_delta;
                v_b += common.inv_m_b * p;
                w_b += gb_x * total_delta;
            }
        }

        // 2. Rotation lock (3D, using pre-inverted mass matrix).
        if !common.fixed_rotation {
            let (bias, mass_scale, impulse_scale) = if push {
                let (quat_a, mut quat_b) = common.rotations(a, b);
                if quat_a.dot(quat_b) < 0.0 {
                    quat_b = -quat_b;
                }
                let rel_q = quat_a.conjugate() * quat_b;
                let delta_rot = delta_quat_to_rotation(rel_q, Quat::IDENTITY);
                let c = -quat_a.rotate_vec(delta_rot);
                (c * common.soft.bias, common.soft.mass, common.soft.impulse)
            } else {
                (Vec3::ZERO, 1.0, 0.0)
            };

            let cdot = w_b - w_a;
            let sol = self.rotation_mass * (cdot + bias);
            let impulse = sol * (-mass_scale) - self.angular_impulse * impulse_scale;
            self.angular_impulse += impulse;

            w_a -= common.inv_i_a * impulse;
            w_b += common.inv_i_b * impulse;
        }

        // 3. Point-to-line constraint (2x2 block perpendicular to axis).
        {
            let perp_y = turn_a.rotate_vec(self.perp_y);
            let perp_z = turn_a.rotate_vec(self.perp_z);
            self.last_perp_y = perp_y;
            self.last_perp_z = perp_z;

            let (bias, mass_scale, impulse_scale) = if push {
                (
                    [
                        common.soft.bias * perp_y.dot(d),
                        common.soft.bias * perp_z.dot(d),
                    ],
                    common.soft.mass,
                    common.soft.impulse,
                )
            } else {
                ([0.0, 0.0], 1.0, 0.0)
            };

            let v_rel = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_ad));
            let cdot = [perp_y.dot(v_rel), perp_z.dot(v_rel)];

            let s_ay = r_ad.cross(perp_y);
            let s_by = r_b.cross(perp_y);
            let s_az = r_ad.cross(perp_z);
            let s_bz = r_b.cross(perp_z);

            let ga_y = common.inv_i_a * s_ay;
            let ga_z = common.inv_i_a * s_az;
            let gb_y = common.inv_i_b * s_by;
            let gb_z = common.inv_i_b * s_bz;

            let (myy, myz, mzz) = if common.linear_locked {
                let m = common.inv_m_a + common.inv_m_b;
                (
                    perp_y.dot(m * perp_y),
                    perp_y.dot(m * perp_z),
                    perp_z.dot(m * perp_z),
                )
            } else {
                let m = common.inv_m_a.x + common.inv_m_b.x;
                (m, 0.0, m)
            };
            let kyy = myy + s_ay.dot(ga_y) + s_by.dot(gb_y);
            let kyz = myz + s_ay.dot(ga_z) + s_by.dot(gb_z);
            let kzz = mzz + s_az.dot(ga_z) + s_bz.dot(gb_z);

            // What it turns, and what holds that: the two may not turn against each other.
            let spins = [ga_y + gb_y, ga_z + gb_z];
            let held = spins.map(|spin| self.rotation_mass * spin * -mass_scale);
            let kyy = kyy + spins[0].dot(held[0]);
            let kyz = kyz + spins[0].dot(held[1]);
            let kzz = kzz + spins[1].dot(held[1]);

            let gives = common.gives;
            let apart = [0, 1].map(|i| cdot[i] + bias[i] + gives * self.perp_impulse[i]);
            let sol = solve2(kyy + gives, kyz, kzz + gives, apart);
            let delta = [
                -mass_scale * sol[0] - impulse_scale * self.perp_impulse[0],
                -mass_scale * sol[1] - impulse_scale * self.perp_impulse[1],
            ];
            self.perp_impulse[0] += delta[0];
            self.perp_impulse[1] += delta[1];
            let turn = held[0] * delta[0] + held[1] * delta[1];
            self.angular_impulse += turn;

            let p = perp_y * delta[0] + perp_z * delta[1];
            v_a -= common.inv_m_a * p;
            w_a -= ga_y * delta[0] + ga_z * delta[1] + common.inv_i_a * turn;
            v_b += common.inv_m_b * p;
            w_b += gb_y * delta[0] + gb_z * delta[1] + common.inv_i_b * turn;
        }

        write_back(a, v_a, w_a);
        write_back(b, v_b, w_b);
    }

    pub(crate) fn load(&self, inv_h: f32) -> (Vec3, Vec3) {
        let axial = self.drive_impulse + self.lower_impulse - self.upper_impulse;
        let linear = self.last_axis * axial
            + self.last_perp_y * self.perp_impulse[0]
            + self.last_perp_z * self.perp_impulse[1];
        (linear * inv_h, self.angular_impulse * inv_h)
    }
}
