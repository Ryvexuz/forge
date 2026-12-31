use crate::body::{Body, BodyArena, BodyDesc, BodyId, BodyKind};
use crate::broadphase::SapBroadphase;
use crate::contact::ContactSolver;
use crate::joints::{JointArena, JointId, JointKind};
use crate::own_backend::OwnBackend;
use crate::rapier_backend::{RapierBackendState, RigidBackend};
use crate::settings::Rigid31Settings;
use crate::{PhysicsError, Quat, Vec3};

#[derive(Debug, Clone)]
pub struct World {
    pub settings: Rigid31Settings,
    pub gravity: Vec3,
    pub step_count: u64,
    pub arena: BodyArena,
    pub joints: JointArena,
    pub broadphase: SapBroadphase,
    pub contacts: ContactSolver,
    backend: RigidBackend,
    rapier: Option<RapierBackendState>,
    own: Option<OwnBackend>,
    rollback_bodies: Vec<(usize, Vec3, Quat, Vec3, Vec3)>,
    rollback_joints: Vec<[f64; 5]>,
}

impl World {
    /// Creates a rigid-body world using the canonical default backend (`RigidBackend::Rapier3d`).
    pub fn new(settings: Rigid31Settings, gravity: Vec3) -> Result<Self, PhysicsError> {
        Self::with_backend(settings, gravity, RigidBackend::default())
    }

    /// Creates a world explicitly pinned to the `BuiltinPgs` `f64` determinism oracle
    /// (retained for `R31T` golden replay verification and analytical differential comparison).
    pub fn new_determinism_oracle(
        settings: Rigid31Settings,
        gravity: Vec3,
    ) -> Result<Self, PhysicsError> {
        Self::with_backend(settings, gravity, RigidBackend::BuiltinPgs)
    }

    pub fn with_backend(
        settings: Rigid31Settings,
        gravity: Vec3,
        backend: RigidBackend,
    ) -> Result<Self, PhysicsError> {
        let g = settings.validate_gravity_vec(gravity)?;
        let max_bodies = settings.rigid31_max_bodies;
        let max_pairs = settings.rigid31_max_pairs;
        let max_joints = settings.rigid31_max_joints;
        let coord_max = settings.rigid31_coord_abs_max;
        let rapier = match backend {
            RigidBackend::BuiltinPgs | RigidBackend::Own => None,
            RigidBackend::Rapier3d => Some(RapierBackendState::new(&settings, g)?),
        };
        let own = match backend {
            RigidBackend::Own => Some(OwnBackend::new(&settings, g)?),
            _ => None,
        };

        Ok(Self {
            settings,
            gravity: g,
            step_count: 0,
            arena: BodyArena::new(max_bodies),
            joints: JointArena::new(max_joints),
            broadphase: SapBroadphase::new(max_bodies, max_pairs, coord_max),
            contacts: ContactSolver::new(max_bodies, max_pairs),
            backend,
            rapier,
            own,
            rollback_bodies: Vec::with_capacity(max_bodies.min(1024)),
            rollback_joints: Vec::with_capacity(max_joints.min(256)),
        })
    }

    #[inline]
    pub fn backend(&self) -> RigidBackend {
        self.backend
    }

    pub fn set_body_ccd(&mut self, id: BodyId, enabled: bool) -> Result<(), PhysicsError> {
        let _ = self.arena.get(id)?;
        if let Some(rapier) = &mut self.rapier {
            rapier.set_ccd_enabled(id, enabled)?;
        }
        if let Some(own) = &mut self.own {
            own.set_ccd_enabled(id, enabled)?;
        }
        Ok(())
    }

    pub fn set_body_can_sleep(&mut self, id: BodyId, can_sleep: bool) -> Result<(), PhysicsError> {
        let _ = self.arena.get(id)?;
        if let Some(rapier) = &mut self.rapier {
            rapier.set_can_sleep(id, can_sleep)?;
        }
        if let Some(own) = &mut self.own {
            own.set_can_sleep(id, can_sleep)?;
        }
        Ok(())
    }

    pub fn is_body_sleeping(&self, id: BodyId) -> Result<bool, PhysicsError> {
        let _ = self.arena.get(id)?;
        if let Some(rapier) = &self.rapier {
            return rapier.is_sleeping(id);
        }
        if let Some(own) = &self.own {
            return own.is_sleeping(id);
        }
        Ok(false)
    }

    pub fn set_rapier_solver_iterations(&mut self, iters: usize) {
        if let Some(rapier) = &mut self.rapier {
            rapier.physics.integration_parameters.num_solver_iterations = iters.max(1);
        }
    }

    pub fn set_rapier_max_ccd_substeps(&mut self, substeps: usize) {
        if let Some(rapier) = &mut self.rapier {
            rapier.physics.integration_parameters.max_ccd_substeps = substeps;
        }
        if let Some(own) = &mut self.own {
            let _ = own.set_up(|config| config.sweep = substeps > 0);
        }
    }

    pub fn add_body(&mut self, desc: &BodyDesc) -> Result<BodyId, PhysicsError> {
        if self.backend == RigidBackend::BuiltinPgs
            && matches!(desc.shape, crate::body::Shape::TriMesh { .. })
        {
            return Err(PhysicsError::InvalidBody {
                detail: "TriMesh shape requires RigidBackend::Rapier3d".to_string(),
            });
        }
        let id = self.arena.insert(desc, &self.settings)?;
        if let Some(rapier) = &mut self.rapier {
            let body = self.arena.get(id)?.clone();
            if let Err(err) = rapier.insert_body(&body) {
                let _ = self.arena.remove(id);
                return Err(err);
            }
        }
        if let Some(own) = &mut self.own {
            let body = self.arena.get(id)?.clone();
            if let Err(err) = own.insert_body(&body) {
                let _ = self.arena.remove(id);
                return Err(err);
            }
        }
        Ok(id)
    }

    pub fn remove_body(&mut self, id: BodyId) -> Result<Body, PhysicsError> {
        let _ = self.arena.get(id)?;
        if self.joints.references_body(id) {
            return Err(PhysicsError::InvalidBody {
                detail: format!("cannot remove body 0x{:016x} still referenced by a joint", id.raw()),
            });
        }
        if let Some(rapier) = &mut self.rapier {
            rapier.remove_body(id)?;
        }
        if let Some(own) = &mut self.own {
            own.remove_body(id)?;
        }
        self.arena.remove(id)
    }

    pub fn add_joint(&mut self, kind: JointKind) -> Result<JointId, PhysicsError> {
        let jid = self.joints.add_joint(kind, &self.arena, &self.settings)?;
        if let Some(rapier) = &mut self.rapier
            && let Some(joint) = self.joints.iter().find(|j| j.id == jid) {
                rapier.add_joint(joint)?;
            }
        if let Some(own) = &mut self.own
            && let Some(joint) = self.joints.iter().find(|j| j.id == jid) {
                own.add_joint(joint)?;
            }
        Ok(jid)
    }

    pub fn apply_impulse(
        &mut self,
        id: BodyId,
        impulse: Vec3,
        world_offset: Vec3,
    ) -> Result<(), PhysicsError> {
        let _ = self.settings.validate_vel_vec(impulse, "impulse")?;
        let _ = self.settings.validate_coord_vec(world_offset, "impulse.offset")?;

        let body = self.arena.get(id)?;
        let BodyKind::Dynamic { inv_mass, .. } = body.kind else {
            return Err(PhysicsError::InvalidBody {
                detail: format!("cannot apply impulse to static body 0x{:016x}", id.raw()),
            });
        };
        if !body.active {
            return Err(PhysicsError::InvalidBody {
                detail: format!("cannot apply impulse to inactive body 0x{:016x}", id.raw()),
            });
        }

        let inv_i = body.world_inv_inertia();
        let cand_v = body.linear_velocity + impulse * inv_mass;
        let cand_w = body.angular_velocity + inv_i * world_offset.cross(impulse);

        let clean_v = self
            .settings
            .validate_vel_vec(cand_v, "apply_impulse.linear_velocity")?;
        let clean_w = self
            .settings
            .validate_ang_vel_vec(cand_w, "apply_impulse.angular_velocity")?;

        if let Some(rapier) = &mut self.rapier {
            rapier.set_velocity(id, clean_v, clean_w)?;
        }
        if let Some(own) = &mut self.own {
            own.set_velocity(id, clean_v, clean_w)?;
        }

        let body_mut = self.arena.get_mut(id)?;
        body_mut.linear_velocity = clean_v;
        body_mut.angular_velocity = clean_w;
        Ok(())
    }

    pub fn step(&mut self, dt: f64) -> Result<(), PhysicsError> {
        let dt = self.settings.validate_dt(dt)?;
        if self.step_count >= self.settings.rigid31_max_steps {
            return Err(PhysicsError::ResourceLimit {
                context: format!(
                    "step_count {} reached rigid31_max_steps {}",
                    self.step_count, self.settings.rigid31_max_steps
                ),
            });
        }

        if let Some(rapier) = &mut self.rapier {
            self.rollback_bodies.clear();
            for slot in 0..self.arena.slot_count() {
                if let Some(b) = self.arena.get_slot(slot) {
                    self.rollback_bodies.push((
                        slot,
                        b.position,
                        b.orientation,
                        b.linear_velocity,
                        b.angular_velocity,
                    ));
                }
            }
            if let Err(err) = rapier.step(dt, &mut self.arena, &self.settings) {
                for &(slot, pos, q, v, w) in &self.rollback_bodies {
                    if let Some(b) = self.arena.get_slot_mut(slot) {
                        b.position = pos;
                        b.orientation = q;
                        b.linear_velocity = v;
                        b.angular_velocity = w;
                        b.pseudo_linear_velocity = Vec3::ZERO;
                        b.pseudo_angular_velocity = Vec3::ZERO;
                    }
                }
                return Err(err);
            }
            self.step_count += 1;
            return Ok(());
        }

        if let Some(own) = &mut self.own {
            self.rollback_bodies.clear();
            for slot in 0..self.arena.slot_count() {
                if let Some(b) = self.arena.get_slot(slot) {
                    self.rollback_bodies.push((
                        slot,
                        b.position,
                        b.orientation,
                        b.linear_velocity,
                        b.angular_velocity,
                    ));
                }
            }
            if let Err(err) = own.step(dt, &mut self.arena, &self.settings) {
                for &(slot, pos, q, v, w) in &self.rollback_bodies {
                    if let Some(b) = self.arena.get_slot_mut(slot) {
                        b.position = pos;
                        b.orientation = q;
                        b.linear_velocity = v;
                        b.angular_velocity = w;
                        b.pseudo_linear_velocity = Vec3::ZERO;
                        b.pseudo_angular_velocity = Vec3::ZERO;
                    }
                }
                return Err(err);
            }
            self.step_count += 1;
            return Ok(());
        }

        // Phase 1: Broadphase + Narrowphase before mutating any body state.
        // If either fails, `arena`, `joints`, and `contacts.manifolds` remain untouched.
        let pairs = self.broadphase.query_arena_with_margin(&self.arena, 2e-3)?;
        self.contacts
            .build_and_prepare(&self.arena, pairs, &self.settings)?;

        // Phase 2: Snapshot lightweight rollback state before velocity/position updates.
        self.rollback_bodies.clear();
        for slot in 0..self.arena.slot_count() {
            if let Some(b) = self.arena.get_slot(slot) {
                self.rollback_bodies.push((
                    slot,
                    b.position,
                    b.orientation,
                    b.linear_velocity,
                    b.angular_velocity,
                ));
            }
        }
        self.rollback_joints.clear();
        for j in self.joints.iter() {
            self.rollback_joints.push(j.warm_impulses);
        }

        // Phase 3: Integrate external forces / gravity
        for body in self.arena.iter_mut() {
            body.pseudo_linear_velocity = Vec3::ZERO;
            body.pseudo_angular_velocity = Vec3::ZERO;
            if body.active && body.kind.is_dynamic() {
                body.linear_velocity += self.gravity * dt;
            }
        }

        // Phase 4: Velocity-first sequential-impulse solver + warm start
        let max_depth = self.contacts.precompute_and_warm_start(&mut self.arena, dt);
        let has_joints = self.joints.iter().next().is_some();
        if has_joints {
            self.joints.precompute_and_warm_start(&mut self.arena);
        }

        for iter in 0..self.settings.rigid31_solver_velocity_iterations {
            let changed = self.contacts.solve_velocity_iteration(&mut self.arena, iter);
            if has_joints {
                self.joints.solve_velocity_iteration(&mut self.arena);
            } else if !changed {
                break;
            }
        }

        // Phase 5: Split-impulse position stabilization (coupled real-mass passes first)
        if max_depth > 1e-6 || has_joints {
            for iter in 0..self.settings.rigid31_solver_position_iterations {
                let changed = self
                    .contacts
                    .solve_position_iteration(&mut self.arena, dt, iter);
                if has_joints {
                    self.joints.solve_position_iteration(&mut self.arena, dt);
                } else if !changed {
                    break;
                }
            }
        }

        // Phase 6: Static-rooted Guendelman shock propagation (resting/compressive only)
        self.contacts.shock_propagation_pass(&mut self.arena, dt);

        // Phase 7: Integrate positions and orientations into candidate check
        let mut commit_err: Option<PhysicsError> = None;
        for body in self.arena.iter_mut() {
            if !body.active || !body.kind.is_dynamic() {
                body.pseudo_linear_velocity = Vec3::ZERO;
                body.pseudo_angular_velocity = Vec3::ZERO;
                continue;
            }

            let cand_pos =
                body.position + (body.linear_velocity + body.pseudo_linear_velocity) * dt;
            let total_w = body.angular_velocity + body.pseudo_angular_velocity;
            let cand_q = match body.orientation.integrate_angular_velocity(total_w, dt) {
                Ok(q) => q,
                Err(e) => {
                    commit_err = Some(e);
                    break;
                }
            };

            if let Err(e) = self.settings.validate_coord_vec(cand_pos, "step.position") {
                commit_err = Some(e);
                break;
            }
            if let Err(e) = self
                .settings
                .validate_vel_vec(body.linear_velocity, "step.linear_velocity")
            {
                commit_err = Some(e);
                break;
            }
            if let Err(e) = self
                .settings
                .validate_ang_vel_vec(body.angular_velocity, "step.angular_velocity")
            {
                commit_err = Some(e);
                break;
            }

            body.position = cand_pos;
            body.orientation = cand_q;
            body.pseudo_linear_velocity = Vec3::ZERO;
            body.pseudo_angular_velocity = Vec3::ZERO;
        }

        if let Some(err) = commit_err {
            for &(slot, pos, q, v, w) in &self.rollback_bodies {
                if let Some(b) = self.arena.get_slot_mut(slot) {
                    b.position = pos;
                    b.orientation = q;
                    b.linear_velocity = v;
                    b.angular_velocity = w;
                    b.pseudo_linear_velocity = Vec3::ZERO;
                    b.pseudo_angular_velocity = Vec3::ZERO;
                }
            }
            self.joints.restore_warm_impulses(&self.rollback_joints);
            self.contacts.rollback_manifolds();
            return Err(err);
        }

        self.step_count += 1;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::BodyDesc;
    use std::path::Path;

    fn crate_settings() -> Rigid31Settings {
        Rigid31Settings::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    fn run_perturbed_stack(
        n_boxes: usize,
        gap: f64,
        tilt_box1_rad: f64,
        lat_offset: f64,
        settle_steps: usize,
        observe_steps: usize,
    ) -> (f64, f64, f64) {
        let settings = crate_settings();
        let dt = settings.rigid31_step_seconds;
        let mut world = World::new_determinism_oracle(settings, Vec3::new(0.0, -9.81, 0.0)).unwrap();
        let mut plane = BodyDesc::static_plane(Vec3::Y, 0.0);
        plane.restitution = 0.0;
        plane.friction = 0.5;
        world.add_body(&plane).unwrap();

        let mut ids = Vec::with_capacity(n_boxes);
        for i in 0..n_boxes {
            let mut b = BodyDesc::dynamic_box(
                1.0,
                Vec3::splat(0.5),
                Vec3::new(
                    if i > 0 && (i % 2 == 1) { lat_offset } else { 0.0 },
                    0.5 + (i as f64) * (1.0 + gap),
                    0.0,
                ),
            );
            b.restitution = 0.0;
            b.friction = 0.5;
            if i == 1 && tilt_box1_rad != 0.0 {
                let half_a = 0.5 * tilt_box1_rad;
                b.orientation = Quat::new(half_a.cos(), half_a.sin(), 0.0, 0.0);
            }
            ids.push(world.add_body(&b).unwrap());
        }

        let mut max_drift = 0.0f64;
        let mut max_lin = 0.0f64;
        let mut max_ang = 0.0f64;
        for step in 0..(settle_steps + observe_steps) {
            world.step(dt).unwrap();
            if step >= settle_steps {
                for (i, &id) in ids.iter().enumerate() {
                    let b = world.arena.get(id).unwrap();
                    let intended = Vec3::new(0.0, 0.5 + i as f64, 0.0);
                    max_drift = max_drift.max((b.position - intended).norm());
                    max_lin = max_lin.max(b.linear_velocity.norm());
                    max_ang = max_ang.max(b.angular_velocity.norm());
                }
            }
        }
        (max_drift, max_lin, max_ang)
    }

    #[test]
    fn perturbed_stacks_with_gaps_and_tilts_settle_cleanly() {
        let (d1, v1, w1) = run_perturbed_stack(30, 1e-4, 0.0, 0.0, 1200, 1200);
        assert!(d1 <= 0.05 && v1 <= 0.01 && w1 <= 0.01, "30_gap1e-4: d={d1} v={v1} w={w1}");

        let (d2, v2, w2) = run_perturbed_stack(30, 1e-3, 0.0, 0.0, 1200, 1200);
        assert!(d2 <= 0.05 && v2 <= 0.01 && w2 <= 0.01, "30_gap1e-3: d={d2} v={v2} w={w2}");

        let (d3, v3, w3) = run_perturbed_stack(30, 0.0, 1e-6, 0.0, 1200, 1200);
        assert!(d3 <= 0.05 && v3 <= 0.01 && w3 <= 0.01, "30_tilt1e-6: d={d3} v={v3} w={w3}");

        let (d4, v4, w4) = run_perturbed_stack(30, 0.0, 1e-4, 0.0, 1200, 1200);
        assert!(d4 <= 0.05 && v4 <= 0.01 && w4 <= 0.01, "30_tilt1e-4: d={d4} v={v4} w={w4}");

        let (d5, v5, w5) = run_perturbed_stack(30, 0.0, 0.0, 1e-4, 1200, 1200);
        assert!(d5 <= 0.05 && v5 <= 0.01 && w5 <= 0.01, "30_lat1e-4: d={d5} v={v5} w={w5}");

        let (d6, v6, w6) = run_perturbed_stack(100, 1e-4, 0.0, 0.0, 1200, 1200);
        assert!(d6 <= 0.05 && v6 <= 0.01 && w6 <= 0.01, "100_gap1e-4: d={d6} v={v6} w={w6}");

        let (d7, v7, w7) = run_perturbed_stack(100, 0.0, 1e-4, 1e-4, 1200, 1200);
        assert!(d7 <= 0.05 && v7 <= 0.01 && w7 <= 0.01, "100_lat_ang_1e-4: d={d7} v={v7} w={w7}");
    }

    #[test]
    fn elastic_box_across_air_gap_does_not_lose_velocity_and_bounces() {
        let settings = crate_settings();
        let dt = settings.rigid31_step_seconds;
        let mut world = World::new_determinism_oracle(settings, Vec3::new(0.0, -9.81, 0.0)).unwrap();

        let mut plane = BodyDesc::static_plane(Vec3::Y, 0.0);
        plane.restitution = 0.8;
        plane.friction = 0.0;
        world.add_body(&plane).unwrap();

        let mut box_desc = BodyDesc::dynamic_box(1.0, Vec3::splat(0.5), Vec3::new(0.0, 0.501, 0.0));
        box_desc.linear_velocity = Vec3::new(0.0, -0.01, 0.0);
        box_desc.restitution = 0.8;
        box_desc.friction = 0.0;
        let box_id = world.add_body(&box_desc).unwrap();

        // Step 0: still separated within the 1e-3..2e-4 air gap; must free-fall with no premature clamp.
        world.step(dt).unwrap();
        let b0 = world.arena.get(box_id).unwrap();
        let expected_v0 = -0.01 - 9.81 * dt;
        assert!(
            b0.position.y > 0.5 && (b0.linear_velocity.y - expected_v0).abs() < 1e-12,
            "premature velocity loss across 1e-3 air gap: y={}, vy={}, expected={}",
            b0.position.y,
            b0.linear_velocity.y,
            expected_v0
        );

        // Step 1..2: impacts plane and rebounds upward cleanly (~0.8 * |v_impact|).
        let mut max_rebound_vy = -f64::INFINITY;
        for _ in 0..4 {
            world.step(dt).unwrap();
            let b = world.arena.get(box_id).unwrap();
            max_rebound_vy = max_rebound_vy.max(b.linear_velocity.y);
        }
        assert!(
            max_rebound_vy > 0.05,
            "elastic box failed to bounce cleanly after crossing 1e-3 gap: max_rebound_vy={max_rebound_vy}"
        );
    }
}
