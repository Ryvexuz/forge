use crate::body::{BodyArena, BodyId};
use crate::settings::Rigid31Settings;
use crate::{Mat3, PhysicsError, Vec3, validate_finite_f64};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct JointId {
    pub index: u32,
    pub generation: u32,
}

impl JointId {
    #[inline]
    pub const fn new(index: u32, generation: u32) -> Self {
        Self { index, generation }
    }

    #[inline]
    pub const fn raw(self) -> u64 {
        ((self.generation as u64) << 32) | (self.index as u64)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JointKind {
    Distance {
        body_a: BodyId,
        body_b: BodyId,
        local_anchor_a: Vec3,
        local_anchor_b: Vec3,
        target_distance: f64,
    },
    Hinge {
        body_a: BodyId,
        body_b: BodyId,
        local_anchor_a: Vec3,
        local_anchor_b: Vec3,
        local_axis_a: Vec3,
        local_axis_b: Vec3,
    },
}

#[derive(Debug, Clone)]
pub struct Joint {
    pub id: JointId,
    pub kind: JointKind,
    pub slot_a: usize,
    pub slot_b: usize,
    pub warm_impulses: [f64; 5],
    // Hinge orthonormal basis in body B local frame
    pub u_b_local: Vec3,
    pub w_b_local: Vec3,
    // Precomputed per-step solver quantities
    r_a: Vec3,
    r_b: Vec3,
    dist_axis: Vec3,
    dist_err: f64,
    dist_eff_mass: f64,
    hinge_anchor_err: Vec3,
    hinge_anchor_eff: [f64; 3],
    hinge_j1: Vec3,
    hinge_j2: Vec3,
    hinge_ang_err: [f64; 2],
    hinge_ang_eff: [f64; 2],
}

#[inline]
fn point_eff_mass(
    im_a: f64,
    inv_i_a: Mat3,
    r_a: Vec3,
    im_b: f64,
    inv_i_b: Mat3,
    r_b: Vec3,
    dir: Vec3,
) -> f64 {
    let rxa = r_a.cross(dir);
    let rxb = r_b.cross(dir);
    let k = im_a + im_b + rxa.dot(inv_i_a * rxa) + rxb.dot(inv_i_b * rxb);
    if k > 1e-18 && k.is_finite() {
        1.0 / k
    } else {
        0.0
    }
}

#[inline]
fn angular_eff_mass(inv_i_a: Mat3, inv_i_b: Mat3, axis: Vec3) -> f64 {
    let k = axis.dot(inv_i_a * axis) + axis.dot(inv_i_b * axis);
    if k > 1e-18 && k.is_finite() {
        1.0 / k
    } else {
        0.0
    }
}

fn orthonormal_perp_pair(axis: Vec3) -> (Vec3, Vec3) {
    let cand = if axis.x.abs() < 0.7 { Vec3::X } else { Vec3::Y };
    let u = axis.cross(cand).normalized_or_zero();
    let w = axis.cross(u).normalized_or_zero();
    (u, w)
}

#[derive(Debug, Clone)]
pub struct JointArena {
    joints: Vec<Joint>,
    max_joints: usize,
    next_index: u32,
}

impl JointArena {
    pub fn new(max_joints: usize) -> Self {
        Self {
            joints: Vec::with_capacity(max_joints.min(256)),
            max_joints,
            next_index: 0,
        }
    }

    pub fn add_joint(
        &mut self,
        kind: JointKind,
        arena: &BodyArena,
        settings: &Rigid31Settings,
    ) -> Result<JointId, PhysicsError> {
        if self.joints.len() >= self.max_joints {
            return Err(PhysicsError::ResourceLimit {
                context: format!("joint count reached cap {}", self.max_joints),
            });
        }

        let (id_a, id_b, anchor_a, anchor_b) = match kind {
            JointKind::Distance {
                body_a,
                body_b,
                local_anchor_a,
                local_anchor_b,
                ..
            }
            | JointKind::Hinge {
                body_a,
                body_b,
                local_anchor_a,
                local_anchor_b,
                ..
            } => (body_a, body_b, local_anchor_a, local_anchor_b),
        };

        if id_a == id_b {
            return Err(PhysicsError::InvalidBody {
                detail: "joint cannot connect a body to itself".to_string(),
            });
        }

        let ba = arena.get(id_a)?;
        let bb = arena.get(id_b)?;
        if ba.kind.is_static() && bb.kind.is_static() {
            return Err(PhysicsError::InvalidBody {
                detail: "joint requires at least one dynamic body".to_string(),
            });
        }

        let la = settings.validate_coord_vec(anchor_a, "joint.local_anchor_a")?;
        let lb = settings.validate_coord_vec(anchor_b, "joint.local_anchor_b")?;

        let (clean_kind, u_b_local, w_b_local) = match kind {
            JointKind::Distance { target_distance, .. } => {
                let d = validate_finite_f64(target_distance, "joint.target_distance")?;
                if d < 0.0 || d > settings.rigid31_coord_abs_max * 2.0 {
                    return Err(PhysicsError::OutOfBand {
                        field: "joint.target_distance".to_string(),
                        detail: format!("invalid target_distance {d}"),
                    });
                }
                (
                    JointKind::Distance {
                        body_a: id_a,
                        body_b: id_b,
                        local_anchor_a: la,
                        local_anchor_b: lb,
                        target_distance: d,
                    },
                    Vec3::ZERO,
                    Vec3::ZERO,
                )
            }
            JointKind::Hinge {
                local_axis_a,
                local_axis_b,
                ..
            } => {
                let ax_a = local_axis_a.try_normalized(1e-6).ok_or_else(|| {
                    PhysicsError::InvalidBody {
                        detail: "hinge local_axis_a must be finite and nonzero".to_string(),
                    }
                })?;
                let ax_b = local_axis_b.try_normalized(1e-6).ok_or_else(|| {
                    PhysicsError::InvalidBody {
                        detail: "hinge local_axis_b must be finite and nonzero".to_string(),
                    }
                })?;
                let (u_b, w_b) = orthonormal_perp_pair(ax_b);
                (
                    JointKind::Hinge {
                        body_a: id_a,
                        body_b: id_b,
                        local_anchor_a: la,
                        local_anchor_b: lb,
                        local_axis_a: ax_a,
                        local_axis_b: ax_b,
                    },
                    u_b,
                    w_b,
                )
            }
        };

        let id = JointId::new(self.next_index, 1);
        self.next_index = self.next_index.wrapping_add(1);

        self.joints.push(Joint {
            id,
            kind: clean_kind,
            slot_a: id_a.index as usize,
            slot_b: id_b.index as usize,
            warm_impulses: [0.0; 5],
            u_b_local,
            w_b_local,
            r_a: Vec3::ZERO,
            r_b: Vec3::ZERO,
            dist_axis: Vec3::Y,
            dist_err: 0.0,
            dist_eff_mass: 0.0,
            hinge_anchor_err: Vec3::ZERO,
            hinge_anchor_eff: [0.0; 3],
            hinge_j1: Vec3::ZERO,
            hinge_j2: Vec3::ZERO,
            hinge_ang_err: [0.0; 2],
            hinge_ang_eff: [0.0; 2],
        });

        Ok(id)
    }

    pub fn references_body(&self, id: BodyId) -> bool {
        self.joints.iter().any(|j| match j.kind {
            JointKind::Distance { body_a, body_b, .. }
            | JointKind::Hinge { body_a, body_b, .. } => body_a == id || body_b == id,
        })
    }

    pub fn iter(&self) -> impl Iterator<Item = &Joint> {
        self.joints.iter()
    }

    pub fn snapshot_warm_impulses(&self) -> Vec<[f64; 5]> {
        self.joints.iter().map(|j| j.warm_impulses).collect()
    }

    pub fn restore_warm_impulses(&mut self, saved: &[[f64; 5]]) {
        for (j, &w) in self.joints.iter_mut().zip(saved.iter()) {
            j.warm_impulses = w;
        }
    }

    pub fn precompute_and_warm_start(&mut self, arena: &mut BodyArena) {
        for j in &mut self.joints {
            let (ba_pos, ba_q, ba_im, ba_ii) = {
                let b = arena.get_slot(j.slot_a).unwrap();
                (
                    b.position,
                    b.orientation,
                    b.kind.inv_mass(),
                    b.world_inv_inertia(),
                )
            };
            let (bb_pos, bb_q, bb_im, bb_ii) = {
                let b = arena.get_slot(j.slot_b).unwrap();
                (
                    b.position,
                    b.orientation,
                    b.kind.inv_mass(),
                    b.world_inv_inertia(),
                )
            };

            match j.kind {
                JointKind::Distance {
                    local_anchor_a,
                    local_anchor_b,
                    target_distance,
                    ..
                } => {
                    let r_a = ba_q.rotate_vec3(local_anchor_a);
                    let r_b = bb_q.rotate_vec3(local_anchor_b);
                    let p_a = ba_pos + r_a;
                    let p_b = bb_pos + r_b;
                    let diff = p_b - p_a;
                    let dist = diff.norm();
                    let axis = if dist > 1e-12 {
                        diff * (1.0 / dist)
                    } else {
                        Vec3::Y
                    };
                    let eff = point_eff_mass(ba_im, ba_ii, r_a, bb_im, bb_ii, r_b, axis);
                    j.r_a = r_a;
                    j.r_b = r_b;
                    j.dist_axis = axis;
                    j.dist_err = dist - target_distance;
                    j.dist_eff_mass = eff;

                    let imp = axis * j.warm_impulses[0];
                    if let Some((ba, bb)) = arena.pair_mut(j.slot_a, j.slot_b) {
                        ba.linear_velocity -= imp * ba_im;
                        ba.angular_velocity -= ba_ii * r_a.cross(imp);
                        bb.linear_velocity += imp * bb_im;
                        bb.angular_velocity += bb_ii * r_b.cross(imp);
                    }
                }
                JointKind::Hinge {
                    local_anchor_a,
                    local_anchor_b,
                    local_axis_a,
                    ..
                } => {
                    let r_a = ba_q.rotate_vec3(local_anchor_a);
                    let r_b = bb_q.rotate_vec3(local_anchor_b);
                    let p_a = ba_pos + r_a;
                    let p_b = bb_pos + r_b;
                    j.r_a = r_a;
                    j.r_b = r_b;
                    j.hinge_anchor_err = p_b - p_a;

                    let axes = [Vec3::X, Vec3::Y, Vec3::Z];
                    for (k, ax) in axes.into_iter().enumerate() {
                        j.hinge_anchor_eff[k] =
                            point_eff_mass(ba_im, ba_ii, r_a, bb_im, bb_ii, r_b, ax);
                    }

                    let a_w = ba_q.rotate_vec3(local_axis_a);
                    let u_w = bb_q.rotate_vec3(j.u_b_local);
                    let w_w = bb_q.rotate_vec3(j.w_b_local);
                    let j1 = u_w.cross(a_w);
                    let j2 = w_w.cross(a_w);
                    j.hinge_j1 = j1;
                    j.hinge_j2 = j2;
                    j.hinge_ang_err = [a_w.dot(u_w), a_w.dot(w_w)];
                    j.hinge_ang_eff = [
                        angular_eff_mass(ba_ii, bb_ii, j1),
                        angular_eff_mass(ba_ii, bb_ii, j2),
                    ];

                    let p_imp = Vec3::new(
                        j.warm_impulses[0],
                        j.warm_impulses[1],
                        j.warm_impulses[2],
                    );
                    let a_imp = j1 * j.warm_impulses[3] + j2 * j.warm_impulses[4];
                    if let Some((ba, bb)) = arena.pair_mut(j.slot_a, j.slot_b) {
                        ba.linear_velocity -= p_imp * ba_im;
                        ba.angular_velocity -= ba_ii * (r_a.cross(p_imp) + a_imp);
                        bb.linear_velocity += p_imp * bb_im;
                        bb.angular_velocity += bb_ii * (r_b.cross(p_imp) + a_imp);
                    }
                }
            }
        }
    }

    pub fn solve_velocity_iteration(&mut self, arena: &mut BodyArena) {
        for j in &mut self.joints {
            let Some((ba, bb)) = arena.pair_mut(j.slot_a, j.slot_b) else {
                continue;
            };
            let im_a = ba.kind.inv_mass();
            let im_b = bb.kind.inv_mass();
            let ii_a = ba.world_inv_inertia();
            let ii_b = bb.world_inv_inertia();

            match j.kind {
                JointKind::Distance { .. } => {
                    let v_rel = (bb.linear_velocity + bb.angular_velocity.cross(j.r_b))
                        - (ba.linear_velocity + ba.angular_velocity.cross(j.r_a));
                    let dl = -v_rel.dot(j.dist_axis) * j.dist_eff_mass;
                    j.warm_impulses[0] += dl;
                    let imp = j.dist_axis * dl;
                    ba.linear_velocity -= imp * im_a;
                    ba.angular_velocity -= ii_a * j.r_a.cross(imp);
                    bb.linear_velocity += imp * im_b;
                    bb.angular_velocity += ii_b * j.r_b.cross(imp);
                }
                JointKind::Hinge { .. } => {
                    for (k, ax) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().enumerate() {
                        let v_rel = (bb.linear_velocity + bb.angular_velocity.cross(j.r_b))
                            - (ba.linear_velocity + ba.angular_velocity.cross(j.r_a));
                        let dl = -v_rel.dot(ax) * j.hinge_anchor_eff[k];
                        j.warm_impulses[k] += dl;
                        let imp = ax * dl;
                        ba.linear_velocity -= imp * im_a;
                        ba.angular_velocity -= ii_a * j.r_a.cross(imp);
                        bb.linear_velocity += imp * im_b;
                        bb.angular_velocity += ii_b * j.r_b.cross(imp);
                    }

                    let dw1 = j.hinge_j1.dot(bb.angular_velocity - ba.angular_velocity);
                    let dl1 = -dw1 * j.hinge_ang_eff[0];
                    j.warm_impulses[3] += dl1;
                    let a1 = j.hinge_j1 * dl1;
                    ba.angular_velocity -= ii_a * a1;
                    bb.angular_velocity += ii_b * a1;

                    let dw2 = j.hinge_j2.dot(bb.angular_velocity - ba.angular_velocity);
                    let dl2 = -dw2 * j.hinge_ang_eff[1];
                    j.warm_impulses[4] += dl2;
                    let a2 = j.hinge_j2 * dl2;
                    ba.angular_velocity -= ii_a * a2;
                    bb.angular_velocity += ii_b * a2;
                }
            }
        }
    }

    pub fn solve_position_iteration(&mut self, arena: &mut BodyArena, dt: f64) {
        const ERP: f64 = 0.9;
        let inv_dt = 1.0 / dt;

        for j in &mut self.joints {
            let Some((ba, bb)) = arena.pair_mut(j.slot_a, j.slot_b) else {
                continue;
            };
            let im_a = ba.kind.inv_mass();
            let im_b = bb.kind.inv_mass();
            let ii_a = ba.world_inv_inertia();
            let ii_b = bb.world_inv_inertia();

            match j.kind {
                JointKind::Distance { .. } => {
                    let pv_rel = (bb.pseudo_linear_velocity
                        + bb.pseudo_angular_velocity.cross(j.r_b))
                        - (ba.pseudo_linear_velocity + ba.pseudo_angular_velocity.cross(j.r_a));
                    let target = -(ERP * j.dist_err) * inv_dt;
                    let dp = (target - pv_rel.dot(j.dist_axis)) * j.dist_eff_mass;
                    let imp = j.dist_axis * dp;
                    ba.pseudo_linear_velocity -= imp * im_a;
                    ba.pseudo_angular_velocity -= ii_a * j.r_a.cross(imp);
                    bb.pseudo_linear_velocity += imp * im_b;
                    bb.pseudo_angular_velocity += ii_b * j.r_b.cross(imp);
                }
                JointKind::Hinge { .. } => {
                    for (k, ax) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().enumerate() {
                        let pv_rel = (bb.pseudo_linear_velocity
                            + bb.pseudo_angular_velocity.cross(j.r_b))
                            - (ba.pseudo_linear_velocity
                                + ba.pseudo_angular_velocity.cross(j.r_a));
                        let target = -(ERP * j.hinge_anchor_err[k]) * inv_dt;
                        let dp = (target - pv_rel.dot(ax)) * j.hinge_anchor_eff[k];
                        let imp = ax * dp;
                        ba.pseudo_linear_velocity -= imp * im_a;
                        ba.pseudo_angular_velocity -= ii_a * j.r_a.cross(imp);
                        bb.pseudo_linear_velocity += imp * im_b;
                        bb.pseudo_angular_velocity += ii_b * j.r_b.cross(imp);
                    }

                    let pw1 = j
                        .hinge_j1
                        .dot(bb.pseudo_angular_velocity - ba.pseudo_angular_velocity);
                    let target1 = -(ERP * j.hinge_ang_err[0]) * inv_dt;
                    let dp1 = (target1 - pw1) * j.hinge_ang_eff[0];
                    let a1 = j.hinge_j1 * dp1;
                    ba.pseudo_angular_velocity -= ii_a * a1;
                    bb.pseudo_angular_velocity += ii_b * a1;

                    let pw2 = j
                        .hinge_j2
                        .dot(bb.pseudo_angular_velocity - ba.pseudo_angular_velocity);
                    let target2 = -(ERP * j.hinge_ang_err[1]) * inv_dt;
                    let dp2 = (target2 - pw2) * j.hinge_ang_eff[1];
                    let a2 = j.hinge_j2 * dp2;
                    ba.pseudo_angular_velocity -= ii_a * a2;
                    bb.pseudo_angular_velocity += ii_b * a2;
                }
            }
        }
    }
}
