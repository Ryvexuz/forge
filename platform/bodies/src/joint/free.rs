//! Generic 6-DOF free joint where each of the 3 linear and 3 angular axes can be free, limited,
//! locked, or driven.
//!
//! Follows Box3D's `motion_lock_joint.c` (MIT, © Erin Catto) for coupled locked linear blocks and
//! Jolt's `SixDOFConstraint` (MIT, © Jorrit Rouwe) for independent axis limits and drives.

use core::f32::consts::PI;

use crate::body::State;
use crate::joint::{
    Common, Drive, JointError, Muscle, add_mat3, delta_quat_to_rotation, held, solve_muscle_3d,
    write_back,
};
use crate::math::{Mat3, Quat, Vec3, atan2, sin_cos, solve2, solve3, unwind, usable};
use crate::step::{Soft, Step};

/// How one axis of a [`Free`] 6-DOF joint may move.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum AxisMotion {
    #[default]
    Free,
    Locked,
    Limited {
        lower: f32,
        upper: f32,
    },
}

impl AxisMotion {
    /// How far it is from `at` to the lower and to the upper limit.
    fn room(&self, at: f32) -> [f32; 2] {
        match *self {
            AxisMotion::Limited { lower, upper } => [at - lower, upper - at],
            _ => [f32::INFINITY; 2],
        }
    }

    fn check(&self, angular: bool) -> Result<(), JointError> {
        if let AxisMotion::Limited { lower, upper } = *self {
            if !usable(lower) || !usable(upper) || lower > upper {
                return Err(JointError::Invalid("axis limits"));
            }
            if angular && (lower < -PI || upper > PI) {
                return Err(JointError::Invalid("angular axis limits"));
            }
        }
        Ok(())
    }
}

/// A 6-DOF joint with independent motion and optional drive on each of its 3 linear (`[X, Y, Z]`)
/// and 3 angular (`[X, Y, Z]`) axes in frame A.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Free {
    pub linear: [AxisMotion; 3],
    pub angular: [AxisMotion; 3],
    pub linear_drive: [Option<Drive>; 3],
    pub angular_drive: [Option<Drive>; 3],
    /// Optional 3D pose muscle applied on top of angular drives.
    pub muscle: Option<Muscle>,

    pub(crate) lin_lock_impulse: [f32; 3],
    pub(crate) lin_lower_impulse: [f32; 3],
    pub(crate) lin_upper_impulse: [f32; 3],
    pub(crate) lin_drive_impulse: [f32; 3],

    pub(crate) ang_lock_impulse: Vec3,
    pub(crate) ang_lower_impulse: [f32; 3],
    pub(crate) ang_upper_impulse: [f32; 3],
    pub(crate) ang_drive_impulse: [f32; 3],
    pub(crate) muscle_impulse: Vec3,

    axes: [Vec3; 3],
    /// The sine and the cosine of half the angle at each lower and each upper limit.
    ends: [[(f32, f32); 2]; 3],
    /// What it pushed and twisted with in the last substep.
    given: [Vec3; 2],
    inv_i_sum: Mat3,
    lin_spring: [Soft; 3],
    ang_spring: [Soft; 3],
}

impl Default for Free {
    fn default() -> Self {
        Self::new()
    }
}

impl Free {
    pub fn new() -> Self {
        Self {
            linear: [AxisMotion::Free; 3],
            angular: [AxisMotion::Free; 3],
            linear_drive: [None; 3],
            angular_drive: [None; 3],
            muscle: None,
            lin_lock_impulse: [0.0; 3],
            lin_lower_impulse: [0.0; 3],
            lin_upper_impulse: [0.0; 3],
            lin_drive_impulse: [0.0; 3],
            ang_lock_impulse: Vec3::ZERO,
            ang_lower_impulse: [0.0; 3],
            ang_upper_impulse: [0.0; 3],
            ang_drive_impulse: [0.0; 3],
            muscle_impulse: Vec3::ZERO,
            axes: [Vec3::X, Vec3::Y, Vec3::Z],
            ends: [[(0.0, 1.0); 2]; 3],
            given: [Vec3::ZERO; 2],
            inv_i_sum: Mat3::ZERO,
            lin_spring: [Soft::default(); 3],
            ang_spring: [Soft::default(); 3],
        }
    }

    pub fn check(&self) -> Result<(), JointError> {
        for m in &self.linear {
            m.check(false)?;
        }
        for m in &self.angular {
            m.check(true)?;
        }
        for d in self
            .linear_drive
            .iter()
            .chain(&self.angular_drive)
            .flatten()
        {
            d.check()?;
        }
        if let Some(m) = &self.muscle {
            m.check()?;
        }
        Ok(())
    }

    pub(crate) fn reset_impulses(&mut self) {
        self.lin_lock_impulse = [0.0; 3];
        self.lin_lower_impulse = [0.0; 3];
        self.lin_upper_impulse = [0.0; 3];
        self.lin_drive_impulse = [0.0; 3];
        self.ang_lock_impulse = Vec3::ZERO;
        self.ang_lower_impulse = [0.0; 3];
        self.ang_upper_impulse = [0.0; 3];
        self.ang_drive_impulse = [0.0; 3];
        self.muscle_impulse = Vec3::ZERO;
    }

    /// What it needs of how hard the two are to turn, which changes when they turn far.
    pub(crate) fn weigh(&mut self, common: &Common) {
        self.inv_i_sum = add_mat3(&common.inv_i_a, &common.inv_i_b);
    }

    pub(crate) fn prepare(&mut self, common: &Common, step: &Step) {
        self.weigh(common);
        let rot = common.q_a.to_mat3();
        self.axes = [rot.cols[0], rot.cols[1], rot.cols[2]];

        let has_spring = self
            .linear_drive
            .iter()
            .chain(&self.angular_drive)
            .any(|d| matches!(d, Some(Drive::Spring { .. })));
        let locked_mask = [
            matches!(self.linear[0], AxisMotion::Locked),
            matches!(self.linear[1], AxisMotion::Locked),
            matches!(self.linear[2], AxisMotion::Locked),
            matches!(self.angular[0], AxisMotion::Locked),
            matches!(self.angular[1], AxisMotion::Locked),
            matches!(self.angular[2], AxisMotion::Locked),
        ];
        let any_locked = locked_mask.iter().any(|&l| l);
        let times = if has_spring && any_locked {
            let d = (common.r_b - common.r_a) + common.delta_centre;
            let ways = ways_to_turn(common.q_a.conjugate() * common.q_b, &self.axes);
            free_spring_mass_ratios(common, common.r_a + d, [&self.axes, &ways], locked_mask)
        } else {
            [1.0; 6]
        };

        for i in 0..3 {
            self.lin_spring[i] = match self.linear_drive[i] {
                Some(Drive::Spring { hertz, damping, .. }) => {
                    Soft::heavier(hertz, damping, step.h, times[i])
                }
                _ => Soft::default(),
            };
            self.ang_spring[i] = match self.angular_drive[i] {
                Some(Drive::Spring { hertz, damping, .. }) => {
                    Soft::heavier(hertz, damping, step.h, times[3 + i])
                }
                _ => Soft::default(),
            };

            if !matches!(self.linear[i], AxisMotion::Locked) {
                self.lin_lock_impulse[i] = 0.0;
            }
            if !matches!(self.linear[i], AxisMotion::Limited { .. }) {
                self.lin_lower_impulse[i] = 0.0;
                self.lin_upper_impulse[i] = 0.0;
            }
            if self.linear_drive[i].is_none() {
                self.lin_drive_impulse[i] = 0.0;
            }
            if let AxisMotion::Limited { lower, upper } = self.angular[i] {
                let cap = 0.99 * PI;
                self.ends[i] = [lower, upper].map(|end| sin_cos(0.5 * end.clamp(-cap, cap)));
            } else {
                self.ang_lower_impulse[i] = 0.0;
                self.ang_upper_impulse[i] = 0.0;
            }
            if self.angular_drive[i].is_none() {
                self.ang_drive_impulse[i] = 0.0;
            }
        }
        if common.fixed_rotation {
            self.ang_lock_impulse = Vec3::ZERO;
            self.ang_lower_impulse = [0.0; 3];
            self.ang_upper_impulse = [0.0; 3];
            self.ang_drive_impulse = [0.0; 3];
            self.muscle_impulse = Vec3::ZERO;
        }
        if self.muscle.is_none() {
            self.muscle_impulse = Vec3::ZERO;
        }
    }

    /// All that it pushes and twists with at the moment, with `between` from [`between`].
    fn sum(&self, axes: &[Vec3; 3], between: Quat) -> [Vec3; 2] {
        let mut push = Vec3::ZERO;
        for (i, &axis) in axes.iter().enumerate() {
            let lin =
                self.lin_lock_impulse[i] + self.lin_drive_impulse[i] + self.lin_lower_impulse[i]
                    - self.lin_upper_impulse[i];
            push += axis * lin;
        }
        let mut twist = self.muscle_impulse;
        if self.angular.iter().all(|m| matches!(m, AxisMotion::Locked)) {
            twist += self.ang_lock_impulse;
        } else {
            let turning = Turning::new(between, axes);
            let ways = ways_to_turn(between, axes);
            let lock = self.ang_lock_impulse.to_array();
            for i in 0..3 {
                let [lower, upper] = self.ends[i].map(|end| turning.to(i, end).1);
                twist += ways[i] * self.ang_drive_impulse[i] + turning.rows[i] * lock[i];
                twist += lower * self.ang_lower_impulse[i] - upper * self.ang_upper_impulse[i];
            }
        }
        [push, twist]
    }

    pub(crate) fn warm(&self, common: &Common, a: &mut State, b: &mut State) {
        let (r_a, r_b) = common.anchors(a, b);
        let d = common.separation(a, b, r_a, r_b);
        let r_ad = r_a + d;
        let turn_a = a.turn();
        let axes = [
            turn_a.rotate_vec(self.axes[0]),
            turn_a.rotate_vec(self.axes[1]),
            turn_a.rotate_vec(self.axes[2]),
        ];

        let [p, t_ang] = self.sum(&axes, between(common, a, b));
        let v_a = a.velocity - common.inv_m_a * p;
        let w_a = a.spin - common.inv_i_a * (r_ad.cross(p) + t_ang);
        let v_b = b.velocity + common.inv_m_b * p;
        let w_b = b.spin + common.inv_i_b * (r_b.cross(p) + t_ang);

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

        let quat_a = common.rotations(a, b).0;
        let rel_q = between(common, a, b);
        let axes = quat_a.to_mat3().cols;

        // --- Angular rows ---
        if !common.fixed_rotation {
            let all_locked = self.angular.iter().all(|m| matches!(m, AxisMotion::Locked));
            if all_locked {
                // Full 3D rotation lock block (like Fixed).
                let (bias, mass_scale, impulse_scale) = if push {
                    let delta_rot = delta_quat_to_rotation(rel_q, Quat::IDENTITY);
                    let c = -quat_a.rotate_vec(delta_rot);
                    (c * common.soft.bias, common.soft.mass, common.soft.impulse)
                } else {
                    (Vec3::ZERO, 1.0, 0.0)
                };
                let cdot = w_b - w_a;
                let sol = solve3(&self.inv_i_sum, cdot + bias);
                let delta = sol * (-mass_scale) - self.ang_lock_impulse * impulse_scale;
                self.ang_lock_impulse += delta;
                w_a -= common.inv_i_a * delta;
                w_b += common.inv_i_b * delta;
            } else {
                if push && let Some(muscle) = &self.muscle {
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

                let ways = ways_to_turn(rel_q, &axes);
                let turning = Turning::new(rel_q, &axes);
                // Signed angle about each local axis of frame A using deterministic atan2.
                let angles = [
                    2.0 * atan2(rel_q.x, rel_q.w),
                    2.0 * atan2(rel_q.y, rel_q.w),
                    2.0 * atan2(rel_q.z, rel_q.w),
                ];
                let mut lock_imp = self.ang_lock_impulse.to_array();

                // Drives and limits on non-locked axes.
                for i in 0..3 {
                    if matches!(self.angular[i], AxisMotion::Locked) {
                        continue;
                    }
                    let axis = ways[i];
                    let g_a = common.inv_i_a * axis;
                    let g_b = common.inv_i_b * axis;
                    let k = axis.dot(g_a + g_b);
                    if k > common.least_turn
                        && let Some(drive) = self.angular_drive[i]
                    {
                        let eff = common.turned(k);
                        let cdot = (w_b - w_a).dot(axis);
                        let delta = match drive {
                            Drive::Motor { speed, max_force } => {
                                let room = self.angular[i].room(angles[i]);
                                let speed = common.wanted(step, push, speed, room);
                                let old = self.ang_drive_impulse[i];
                                let max_imp = max_force * step.h;
                                let next = held(old - eff * (cdot - speed), max_imp);
                                self.ang_drive_impulse[i] = next;
                                next - old
                            }
                            Drive::Spring {
                                target, max_force, ..
                            } if push => {
                                let c = unwind(angles[i] - target);
                                let soft = self.ang_spring[i];
                                let old = self.ang_drive_impulse[i];
                                let mut delta =
                                    -soft.mass * eff * (cdot + soft.bias * c) - soft.impulse * old;
                                let mut next = old + delta;
                                if let Some(max_f) = max_force {
                                    let max_imp = max_f * step.h;
                                    next = held(next, max_imp);
                                    delta = next - old;
                                }
                                self.ang_drive_impulse[i] = next;
                                delta
                            }
                            Drive::Spring { .. } => 0.0,
                        };
                        w_a -= g_a * delta;
                        w_b += g_b * delta;
                    }

                    if matches!(self.angular[i], AxisMotion::Limited { .. }) {
                        // Away from the lower one is up, and from the upper one down.
                        for (end, up) in [(0, 1.0), (1, -1.0)] {
                            let (room, way) = turning.to(i, self.ends[i][end]);
                            let way = way * up;
                            let (g_a, g_b) = (common.inv_i_a * way, common.inv_i_b * way);
                            let k = way.dot(g_a + g_b);
                            if k <= common.least_turn {
                                continue;
                            }
                            let given = match end {
                                0 => &mut self.ang_lower_impulse[i],
                                _ => &mut self.ang_upper_impulse[i],
                            };
                            let speed = (w_b - w_a).dot(way);
                            let mass = common.turned(k);
                            let delta = common.stop(step, push, mass, room * up, speed, *given);
                            *given += delta;
                            w_a -= g_a * delta;
                            w_b += g_b * delta;
                        }
                    }
                }

                // Locked angular axes (1 or 2 axes solved as a coupled 1x1 or 2x2 block).
                let mut locked = [0usize; 3];
                let mut count = 0;
                for (i, m) in self.angular.iter().enumerate() {
                    if matches!(m, AxisMotion::Locked) {
                        locked[count] = i;
                        count += 1;
                    } else {
                        lock_imp[i] = 0.0;
                    }
                }
                if count == 1 {
                    let i = locked[0];
                    let axis = turning.rows[i];
                    let g_a = common.inv_i_a * axis;
                    let g_b = common.inv_i_b * axis;
                    let k = axis.dot(g_a + g_b);
                    if k > common.least_turn {
                        let (bias, mass_scale, impulse_scale) = if push {
                            (
                                common.soft.bias * turning.off[i],
                                common.soft.mass,
                                common.soft.impulse,
                            )
                        } else {
                            (0.0, 1.0, 0.0)
                        };
                        let cdot = (w_b - w_a).dot(axis);
                        let mass = mass_scale * common.turned(k);
                        let gives = common.gives_turn() * lock_imp[i];
                        let delta = -mass * (cdot + bias + gives) - impulse_scale * lock_imp[i];
                        lock_imp[i] += delta;
                        w_a -= g_a * delta;
                        w_b += g_b * delta;
                    }
                } else if count == 2 {
                    let (i0, i1) = (locked[0], locked[1]);
                    let (a0, a1) = (turning.rows[i0], turning.rows[i1]);
                    let k0 = self.inv_i_sum * a0;
                    let k1 = self.inv_i_sum * a1;
                    let gives = common.gives_turn();
                    let k00 = a0.dot(k0) + gives;
                    let k01 = a0.dot(k1);
                    let k11 = a1.dot(k1) + gives;
                    let (bias, mass_scale, impulse_scale) = if push {
                        (
                            [
                                common.soft.bias * turning.off[i0],
                                common.soft.bias * turning.off[i1],
                            ],
                            common.soft.mass,
                            common.soft.impulse,
                        )
                    } else {
                        ([0.0, 0.0], 1.0, 0.0)
                    };
                    let w_rel = w_b - w_a;
                    let sol = solve2(
                        k00,
                        k01,
                        k11,
                        [
                            w_rel.dot(a0) + bias[0] + gives * lock_imp[i0],
                            w_rel.dot(a1) + bias[1] + gives * lock_imp[i1],
                        ],
                    );
                    let d0 = -mass_scale * sol[0] - impulse_scale * lock_imp[i0];
                    let d1 = -mass_scale * sol[1] - impulse_scale * lock_imp[i1];
                    lock_imp[i0] += d0;
                    lock_imp[i1] += d1;
                    let imp = a0 * d0 + a1 * d1;
                    w_a -= common.inv_i_a * imp;
                    w_b += common.inv_i_b * imp;
                }
                self.ang_lock_impulse = Vec3::from_array(lock_imp);
            }
        }

        // --- Linear rows ---
        let (r_a, r_b) = common.anchors(a, b);
        let d = common.separation(a, b, r_a, r_b);
        let r_ad = r_a + d;

        // 1. Linear drives and limits on non-locked axes.
        for (i, &axis) in axes.iter().enumerate() {
            if matches!(self.linear[i], AxisMotion::Locked) {
                continue;
            }
            let s_a = r_ad.cross(axis);
            let s_b = r_b.cross(axis);
            let m_axis = axis.dot((common.inv_m_a + common.inv_m_b) * axis);
            let k = m_axis + s_a.dot(common.inv_i_a * s_a) + s_b.dot(common.inv_i_b * s_b);
            if k <= common.least_move {
                continue;
            }
            let eff = 1.0 / (k + common.gives);
            let disp = d.dot(axis);

            if let Some(drive) = self.linear_drive[i] {
                let v_rel = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_ad));
                let cdot = v_rel.dot(axis);
                let delta = match drive {
                    Drive::Motor { speed, max_force } => {
                        let room = self.linear[i].room(disp);
                        let speed = common.wanted(step, push, speed, room);
                        let old = self.lin_drive_impulse[i];
                        let max_imp = max_force * step.h;
                        let next = held(old - eff * (cdot - speed), max_imp);
                        self.lin_drive_impulse[i] = next;
                        next - old
                    }
                    Drive::Spring {
                        target, max_force, ..
                    } if push => {
                        let c = disp - target;
                        let soft = self.lin_spring[i];
                        let old = self.lin_drive_impulse[i];
                        let mut delta =
                            -soft.mass * eff * (cdot + soft.bias * c) - soft.impulse * old;
                        let mut next = old + delta;
                        if let Some(max_f) = max_force {
                            let max_imp = max_f * step.h;
                            next = held(next, max_imp);
                            delta = next - old;
                        }
                        self.lin_drive_impulse[i] = next;
                        delta
                    }
                    Drive::Spring { .. } => 0.0,
                };
                let p = axis * delta;
                v_a -= common.inv_m_a * p;
                w_a -= common.inv_i_a * (s_a * delta);
                v_b += common.inv_m_b * p;
                w_b += common.inv_i_b * (s_b * delta);
            }

            if let AxisMotion::Limited { lower, upper } = self.linear[i] {
                let spec = 0.25 * (upper - lower).max(0.04);

                // Lower limit: disp >= lower.
                let c_low = disp - lower;
                if c_low < spec {
                    let v_rel = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_ad));
                    let cdot = v_rel.dot(axis);
                    let old = self.lin_lower_impulse[i];
                    let delta = common.stop(step, push, eff, c_low, cdot + common.gives * old, old);
                    let next = old + delta;
                    self.lin_lower_impulse[i] = next;
                    let p = axis * delta;
                    v_a -= common.inv_m_a * p;
                    w_a -= common.inv_i_a * (s_a * delta);
                    v_b += common.inv_m_b * p;
                    w_b += common.inv_i_b * (s_b * delta);
                } else {
                    self.lin_lower_impulse[i] = 0.0;
                }

                // Upper limit: disp <= upper.
                let c_hi = upper - disp;
                if c_hi < spec {
                    let v_rel = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_ad));
                    let cdot = -v_rel.dot(axis);
                    let old = self.lin_upper_impulse[i];
                    let delta = common.stop(step, push, eff, c_hi, cdot + common.gives * old, old);
                    let next = old + delta;
                    let neg_delta = -delta;
                    self.lin_upper_impulse[i] = next;
                    let p = axis * neg_delta;
                    v_a -= common.inv_m_a * p;
                    w_a -= common.inv_i_a * (s_a * neg_delta);
                    v_b += common.inv_m_b * p;
                    w_b += common.inv_i_b * (s_b * neg_delta);
                } else {
                    self.lin_upper_impulse[i] = 0.0;
                }
            }
        }

        // 2. Coupled block for all locked linear axes (1x1, 2x2, or 3x3).
        let mut locked = [0usize; 3];
        let mut count = 0;
        for (i, m) in self.linear.iter().enumerate() {
            if matches!(m, AxisMotion::Locked) {
                locked[count] = i;
                count += 1;
            }
        }
        if count > 0 {
            let v_rel = (v_b + w_b.cross(r_b)) - (v_a + w_a.cross(r_ad));
            let (bias_rate, mass_scale, impulse_scale) = if push {
                (common.soft.bias, common.soft.mass, common.soft.impulse)
            } else {
                (0.0, 1.0, 0.0)
            };

            let mut ax = [Vec3::ZERO; 3];
            let mut s_a = [Vec3::ZERO; 3];
            let mut s_b = [Vec3::ZERO; 3];
            let mut rhs = [0.0; 3];
            for idx in 0..count {
                let axis = axes[locked[idx]];
                ax[idx] = axis;
                s_a[idx] = r_ad.cross(axis);
                s_b[idx] = r_b.cross(axis);
                let gives = common.gives * self.lin_lock_impulse[locked[idx]];
                rhs[idx] = v_rel.dot(axis) + bias_rate * d.dot(axis) + gives;
            }

            let m_sum = common.inv_m_a + common.inv_m_b;
            let mut kd = [[0.0; 3]; 3];
            for i in 0..count {
                let ia_sa = common.inv_i_a * s_a[i];
                let ib_sb = common.inv_i_b * s_b[i];
                for j in i..count {
                    let val = ax[i].dot(m_sum * ax[j]) + s_a[j].dot(ia_sa) + s_b[j].dot(ib_sb);
                    kd[i][j] = val;
                    kd[j][i] = val;
                }
                kd[i][i] += common.gives;
            }

            let sol = match count {
                1 => [
                    if kd[0][0] > common.least_move {
                        rhs[0] / kd[0][0]
                    } else {
                        0.0
                    },
                    0.0,
                    0.0,
                ],
                2 => {
                    let s = solve2(kd[0][0], kd[0][1], kd[1][1], [rhs[0], rhs[1]]);
                    [s[0], s[1], 0.0]
                }
                _ => {
                    let mat = Mat3::from_cols(
                        Vec3::new(kd[0][0], kd[1][0], kd[2][0]),
                        Vec3::new(kd[0][1], kd[1][1], kd[2][1]),
                        Vec3::new(kd[0][2], kd[1][2], kd[2][2]),
                    );
                    solve3(&mat, Vec3::from_array(rhs)).to_array()
                }
            };

            let mut p = Vec3::ZERO;
            let mut l_a = Vec3::ZERO;
            let mut l_b = Vec3::ZERO;
            for idx in 0..count {
                let slot = locked[idx];
                let delta = -mass_scale * sol[idx] - impulse_scale * self.lin_lock_impulse[slot];
                self.lin_lock_impulse[slot] += delta;
                p += ax[idx] * delta;
                l_a += s_a[idx] * delta;
                l_b += s_b[idx] * delta;
            }
            v_a -= common.inv_m_a * p;
            w_a -= common.inv_i_a * l_a;
            v_b += common.inv_m_b * p;
            w_b += common.inv_i_b * l_b;
        }

        if !push {
            self.given = self.sum(&axes, rel_q);
        }
        write_back(a, v_a, w_a);
        write_back(b, v_b, w_b);
    }

    pub(crate) fn load(&self, inv_h: f32) -> (Vec3, Vec3) {
        let [push, twist] = self.given;
        (push * inv_h, twist * inv_h)
    }
}

/// How the second frame is turned against the first, the short way.
fn between(common: &Common, a: &State, b: &State) -> Quat {
    let (a, b) = common.rotations(a, b);
    let b = if a.dot(b) < 0.0 { -b } else { b };
    a.conjugate() * b
}

/// How far the two are turned against each other, for axes that are locked or limited.
///
/// The angle about an axis goes mad where they are bent sideways by half a turn. Twice the sine of half of it, times
/// how little they are bent, is zero in the same places, as good as the angle near those, and changes smoothly
/// everywhere.
struct Turning {
    between: Quat,
    /// This far they are turned about each axis.
    off: [f32; 3],
    /// That changes as fast as they turn against each other about these…
    rows: [Vec3; 3],
    /// …and twice the cosine of half the angle as fast as about this, the other way.
    bent: Vec3,
}

impl Turning {
    fn new(between: Quat, &[ax, ay, az]: &[Vec3; 3]) -> Self {
        let Quat { x, y, z, w } = between;
        Self {
            between,
            off: [2.0 * x, 2.0 * y, 2.0 * z],
            rows: [
                ax * w + ay * z - az * y,
                ay * w + az * x - ax * z,
                az * w + ax * y - ay * x,
            ],
            bent: ax * x + ay * y + az * z,
        }
    }

    /// How far axis `i` is turned beyond an angle of which half has this sine and cosine, and about what to turn
    /// to change that.
    fn to(&self, i: usize, (sin, cos): (f32, f32)) -> (f32, Vec3) {
        let far = self.off[i] * cos - 2.0 * self.between.w * sin;
        (far, self.rows[i] * cos + self.bent * sin)
    }
}

/// About what the two have to turn against each other to change each of the angles that are measured about `axes`,
/// and how fast these change: the one about X, `2 atan2(x, w)`, also changes when something that is bent sideways
/// turns about the others. Turning them about the axes themselves instead gave them energy from nowhere.
fn ways_to_turn(between: Quat, axes: &[Vec3; 3]) -> [Vec3; 3] {
    /// Bent so far, nearly by half a turn, an angle about the axis means nothing any more.
    const BENT: f32 = 0.01;
    let Quat { x, y, z, w } = between;
    let [ex, ey, ez] = [x, y, z].map(|v| 1.0 / (w * w + v * v).max(BENT));
    let [ax, ay, az] = *axes;
    [
        ax + (ay * (x * y + w * z) + az * (x * z - w * y)) * ex,
        ay + (az * (y * z + w * x) + ax * (x * y - w * z)) * ey,
        az + (ax * (x * z + w * y) + ay * (y * z - w * x)) * ez,
    ]
}

/// How many times heavier each of the 6 axes is when the locked axes hold everything else fixed,
/// via the Schur complement `K_pp / (K_pp - K_{p,L} K_{L,L}^{-1} K_{L,p})` of the 6×6 joint
/// compliance matrix.
fn free_spring_mass_ratios(
    common: &Common,
    r_ad: Vec3,
    [axes, ways]: [&[Vec3; 3]; 2],
    locked: [bool; 6],
) -> [f32; 6] {
    let m_sum = common.inv_m_a + common.inv_m_b;
    let s_a = axes.map(|u| r_ad.cross(u));
    let s_b = axes.map(|u| common.r_b.cross(u));
    let ia_sa = s_a.map(|s| common.inv_i_a * s);
    let ib_sb = s_b.map(|s| common.inv_i_b * s);
    let ia_ax = ways.map(|u| common.inv_i_a * u);
    let ib_ax = ways.map(|u| common.inv_i_b * u);

    let mut k = [[0.0f32; 6]; 6];
    for i in 0..3 {
        for j in i..3 {
            let ll = axes[i].dot(m_sum * axes[j]) + s_a[j].dot(ia_sa[i]) + s_b[j].dot(ib_sb[i]);
            k[i][j] = ll;
            k[j][i] = ll;

            let aa = ways[i].dot(ia_ax[j] + ib_ax[j]);
            k[3 + i][3 + j] = aa;
            k[3 + j][3 + i] = aa;
        }
        for j in 0..3 {
            let la = s_a[i].dot(ia_ax[j]) + s_b[i].dot(ib_ax[j]);
            k[i][3 + j] = la;
            k[3 + j][i] = la;
        }
    }

    let mut idx = [0usize; 6];
    let mut n = 0usize;
    for (i, &is_locked) in locked.iter().enumerate() {
        if is_locked {
            idx[n] = i;
            n += 1;
        }
    }
    if n == 0 || n == 6 {
        return [1.0; 6];
    }

    // Symmetric LDL^T factorization of the locked submatrix `K_LL` (n <= 5).
    let mut max_diag = 0.0f32;
    for &i in &idx[..n] {
        max_diag = max_diag.max(k[i][i]);
    }
    let eps = (1e-6 * max_diag).max(1000.0 * f32::MIN_POSITIVE);
    let mut l = [[0.0f32; 5]; 5];
    let mut d = [0.0f32; 5];
    for i in 0..n {
        l[i][i] = 1.0;
        let mut diag = k[idx[i]][idx[i]];
        for p in 0..i {
            diag -= l[i][p] * l[i][p] * d[p];
        }
        if diag > eps {
            d[i] = diag;
            let inv_d = 1.0 / diag;
            for j in (i + 1)..n {
                let mut sum = k[idx[j]][idx[i]];
                for p in 0..i {
                    sum -= l[j][p] * l[i][p] * d[p];
                }
                l[j][i] = sum * inv_d;
            }
        }
    }

    let mut ratios = [1.0f32; 6];
    for p in 0..6 {
        if locked[p] {
            continue;
        }
        let k_pp = k[p][p];
        if k_pp <= eps {
            continue;
        }
        // Forward substitution: L * z = K_{L, p}.
        let mut z = [0.0f32; 5];
        for i in 0..n {
            let mut sum = k[idx[i]][p];
            for j in 0..i {
                sum -= l[i][j] * z[j];
            }
            z[i] = sum;
        }
        // K_{p, L} * K_{LL}^{-1} * K_{L, p} = sum_i z_i^2 / d_i.
        let mut reduction = 0.0f32;
        for i in 0..n {
            if d[i] > eps {
                reduction += (z[i] * z[i]) / d[i];
            }
        }
        let k_eff = k_pp - reduction;
        if k_eff > eps {
            ratios[p] = (k_pp / k_eff).max(1.0);
        }
    }
    ratios
}
