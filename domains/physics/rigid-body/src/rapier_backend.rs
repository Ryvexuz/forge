use rapier3d::prelude::*;

use crate::body::{Body, BodyArena, BodyId, BodyKind, Shape};
use crate::joints::{Joint, JointId, JointKind};
use crate::settings::Rigid31Settings;
use crate::{PhysicsError, Quat, Vec3};

/// Replaceable rigid-body physics solver backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RigidBackend {
    /// Explicit determinism-oracle `f64` SAP broadphase + GJK/EPA + sequential-impulse PGS solver.
    BuiltinPgs,
    /// Canonical `rapier3d 0.36.1` (Apache-2.0) BVH broadphase + Parry narrowphase + impulse PGS/CCD solver.
    #[default]
    Rapier3d,
}

#[inline]
fn to_rapier_vec(v: Vec3) -> Vector {
    Vector::new(v.x as f32, v.y as f32, v.z as f32)
}

#[inline]
fn from_rapier_vec(v: Vector) -> Vec3 {
    Vec3::new(f64::from(v.x), f64::from(v.y), f64::from(v.z))
}

#[inline]
fn to_rapier_rot(q: Quat) -> Rotation {
    Rotation::from_xyzw(q.x as f32, q.y as f32, q.z as f32, q.w as f32).normalize()
}

#[inline]
fn from_rapier_rot(r: Rotation) -> Quat {
    Quat::new(
        f64::from(r.w),
        f64::from(r.x),
        f64::from(r.y),
        f64::from(r.z),
    )
}

fn shape_to_collider(shape: &Shape) -> Result<ColliderBuilder, PhysicsError> {
    match shape {
        Shape::Box { half_extents } => Ok(ColliderBuilder::cuboid(
            half_extents.x as f32,
            half_extents.y as f32,
            half_extents.z as f32,
        )),
        Shape::Sphere { radius } => Ok(ColliderBuilder::ball(*radius as f32)),
        Shape::Capsule {
            half_height,
            radius,
        } => Ok(ColliderBuilder::capsule_y(
            *half_height as f32,
            *radius as f32,
        )),
        Shape::Tetrahedron { vertices } => {
            let pts: Vec<Vector> = vertices.iter().copied().map(to_rapier_vec).collect();
            ColliderBuilder::convex_hull(&pts).ok_or_else(|| PhysicsError::InvalidBody {
                detail: "rapier3d could not build convex hull for tetrahedron".to_string(),
            })
        }
        Shape::ConvexHull { vertices } => {
            let pts: Vec<Vector> = vertices.iter().copied().map(to_rapier_vec).collect();
            ColliderBuilder::convex_hull(&pts).ok_or_else(|| PhysicsError::InvalidBody {
                detail: "rapier3d could not build convex hull".to_string(),
            })
        }
        Shape::TriMesh { vertices, indices } => {
            let pts: Vec<Vector> = vertices.iter().copied().map(to_rapier_vec).collect();
            ColliderBuilder::trimesh(pts, indices.clone()).map_err(|e| PhysicsError::InvalidBody {
                detail: format!("rapier3d trimesh error: {e:?}"),
            })
        }
        Shape::Plane { normal, offset } => {
            let n = to_rapier_vec(*normal);
            let unit_n = n.try_normalize().ok_or_else(|| PhysicsError::InvalidBody {
                detail: "rapier3d plane normal must be nonzero".to_string(),
            })?;
            Ok(ColliderBuilder::new(SharedShape::halfspace(unit_n))
                .translation(unit_n * (*offset as f32)))
        }
    }
}

/// Internal `rapier3d` simulation state synchronized with `BodyArena` and `JointArena`.
pub struct RapierBackendState {
    pub physics: PhysicsWorld,
    body_map: Vec<Option<(BodyId, RigidBodyHandle, ColliderHandle)>>,
    joint_map: Vec<(JointId, ImpulseJointHandle)>,
}

impl Clone for RapierBackendState {
    fn clone(&self) -> Self {
        let physics = PhysicsWorld {
            gravity: self.physics.gravity,
            integration_parameters: self.physics.integration_parameters,
            physics_pipeline: PhysicsPipeline::new(),
            collision_pipeline: CollisionPipeline::new(),
            islands: self.physics.islands.clone(),
            broad_phase: self.physics.broad_phase.clone(),
            narrow_phase: self.physics.narrow_phase.clone(),
            bodies: self.physics.bodies.clone(),
            colliders: self.physics.colliders.clone(),
            impulse_joints: self.physics.impulse_joints.clone(),
            multibody_joints: self.physics.multibody_joints.clone(),
            soft_bodies: self.physics.soft_bodies.clone(),
            ccd_solver: CCDSolver::new(),
        };
        Self {
            physics,
            body_map: self.body_map.clone(),
            joint_map: self.joint_map.clone(),
        }
    }
}

impl std::fmt::Debug for RapierBackendState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RapierBackendState")
            .field("bodies", &self.physics.bodies.len())
            .field("colliders", &self.physics.colliders.len())
            .field("joints", &self.joint_map.len())
            .finish()
    }
}

impl RapierBackendState {
    pub fn new(settings: &Rigid31Settings, gravity: Vec3) -> Result<Self, PhysicsError> {
        let mut physics = PhysicsWorld::new();
        let gv = to_rapier_vec(gravity);
        if !gv.is_finite() {
            return Err(PhysicsError::NonFinite {
                context: "rapier3d gravity".to_string(),
            });
        }
        physics.gravity = gv;
        physics.integration_parameters.dt = settings.rigid31_step_seconds as f32;
        physics.integration_parameters.friction_model = FrictionModel::Coulomb;
        physics.integration_parameters.num_solver_iterations = 8;
        physics.integration_parameters.max_ccd_substeps = 4;
        physics.integration_parameters.normalized_max_linear_velocity =
            settings.rigid31_vel_abs_max as f32;

        Ok(Self {
            physics,
            body_map: Vec::with_capacity(settings.rigid31_max_bodies.min(1024)),
            joint_map: Vec::with_capacity(settings.rigid31_max_joints.min(256)),
        })
    }

    pub fn insert_body(&mut self, body: &Body) -> Result<(), PhysicsError> {
        let collider_builder = shape_to_collider(&body.shape)?
            .friction(body.friction as f32)
            .restitution(body.restitution as f32)
            .density(0.0);

        let pose = Pose::from_parts(
            to_rapier_vec(body.position),
            to_rapier_rot(body.orientation),
        );
        if !pose.translation.is_finite() || !pose.rotation.is_finite() {
            return Err(PhysicsError::NonFinite {
                context: "rapier3d body pose".to_string(),
            });
        }

        let mut rb_builder = match body.kind {
            BodyKind::Static => RigidBodyBuilder::fixed(),
            BodyKind::Dynamic {
                mass,
                inertia_local,
                ..
            } => {
                let m = mass as f32;
                let inertia = to_rapier_vec(inertia_local);
                if !m.is_finite() || m <= 0.0 || !inertia.is_finite() {
                    return Err(PhysicsError::NonFinite {
                        context: "rapier3d body mass/inertia".to_string(),
                    });
                }
                RigidBodyBuilder::dynamic()
                    .additional_mass_properties(MassProperties::new(Vector::ZERO, m, inertia))
                    .linvel(to_rapier_vec(body.linear_velocity))
                    .angvel(to_rapier_vec(body.angular_velocity))
                    .can_sleep(true)
            }
        };

        rb_builder = rb_builder.pose(pose).enabled(body.active);
        let (rb_handle, col_handle) = self.physics.insert(rb_builder, collider_builder);

        let slot = body.id.index as usize;
        if slot >= self.body_map.len() {
            self.body_map.resize(slot + 1, None);
        }
        self.body_map[slot] = Some((body.id, rb_handle, col_handle));
        Ok(())
    }

    fn get_handles(&self, id: BodyId) -> Result<(RigidBodyHandle, ColliderHandle), PhysicsError> {
        let slot = id.index as usize;
        match self.body_map.get(slot).and_then(|e| *e) {
            Some((stored_id, rb, col)) if stored_id == id => Ok((rb, col)),
            _ => Err(PhysicsError::StaleHandle { id: id.raw() }),
        }
    }

    pub fn remove_body(&mut self, id: BodyId) -> Result<(), PhysicsError> {
        let (rb_handle, _) = self.get_handles(id)?;
        let _ = self.physics.remove_body(rb_handle);
        self.body_map[id.index as usize] = None;
        Ok(())
    }

    pub fn add_joint(&mut self, joint: &Joint) -> Result<(), PhysicsError> {
        let (rb_a, rb_b, data) = match joint.kind {
            JointKind::Distance {
                body_a,
                body_b,
                local_anchor_a,
                local_anchor_b,
                target_distance,
            } => {
                let (ha, _) = self.get_handles(body_a)?;
                let (hb, _) = self.get_handles(body_b)?;
                let a1 = to_rapier_vec(local_anchor_a);
                let a2 = to_rapier_vec(local_anchor_b);
                let gj = if target_distance <= 1e-6 {
                    let mut sph = SphericalJoint::new();
                    sph.set_local_anchor1(a1);
                    sph.set_local_anchor2(a2);
                    sph.data
                } else {
                    let mut rope = RopeJoint::new(target_distance as f32);
                    rope.set_local_anchor1(a1);
                    rope.set_local_anchor2(a2);
                    rope.data
                };
                (ha, hb, gj)
            }
            JointKind::Hinge {
                body_a,
                body_b,
                local_anchor_a,
                local_anchor_b,
                local_axis_a,
                local_axis_b,
            } => {
                let (ha, _) = self.get_handles(body_a)?;
                let (hb, _) = self.get_handles(body_b)?;
                let gj = GenericJointBuilder::new(JointAxesMask::LOCKED_REVOLUTE_AXES)
                    .local_anchor1(to_rapier_vec(local_anchor_a))
                    .local_anchor2(to_rapier_vec(local_anchor_b))
                    .local_axis1(to_rapier_vec(local_axis_a))
                    .local_axis2(to_rapier_vec(local_axis_b))
                    .build();
                (ha, hb, gj)
            }
        };

        let j_handle = self.physics.impulse_joints.insert(rb_a, rb_b, data, true);
        self.joint_map.push((joint.id, j_handle));
        Ok(())
    }

    pub fn set_velocity(
        &mut self,
        id: BodyId,
        lin_vel: Vec3,
        ang_vel: Vec3,
    ) -> Result<(), PhysicsError> {
        let (rb_handle, _) = self.get_handles(id)?;
        let rb = self
            .physics
            .bodies
            .get_mut(rb_handle)
            .ok_or(PhysicsError::StaleHandle { id: id.raw() })?;
        rb.set_linvel(to_rapier_vec(lin_vel), true);
        rb.set_angvel(to_rapier_vec(ang_vel), true);
        Ok(())
    }

    pub fn set_ccd_enabled(&mut self, id: BodyId, enabled: bool) -> Result<(), PhysicsError> {
        let (rb_handle, _) = self.get_handles(id)?;
        let rb = self
            .physics
            .bodies
            .get_mut(rb_handle)
            .ok_or(PhysicsError::StaleHandle { id: id.raw() })?;
        rb.enable_ccd(enabled);
        Ok(())
    }

    pub fn set_can_sleep(&mut self, id: BodyId, can_sleep: bool) -> Result<(), PhysicsError> {
        let (rb_handle, _) = self.get_handles(id)?;
        let rb = self
            .physics
            .bodies
            .get_mut(rb_handle)
            .ok_or(PhysicsError::StaleHandle { id: id.raw() })?;
        let act = rb.activation_mut();
        if !can_sleep {
            act.normalized_linear_threshold = -1.0;
            act.angular_threshold = -1.0;
            rb.wake_up(true);
        } else {
            act.normalized_linear_threshold = RigidBodyActivation::default_normalized_linear_threshold();
            act.angular_threshold = RigidBodyActivation::default_angular_threshold();
        }
        Ok(())
    }

    pub fn is_sleeping(&self, id: BodyId) -> Result<bool, PhysicsError> {
        let (rb_handle, _) = self.get_handles(id)?;
        let rb = self
            .physics
            .bodies
            .get(rb_handle)
            .ok_or(PhysicsError::StaleHandle { id: id.raw() })?;
        Ok(rb.is_sleeping())
    }

    pub fn step(
        &mut self,
        dt: f64,
        arena: &mut BodyArena,
        settings: &Rigid31Settings,
    ) -> Result<(), PhysicsError> {
        self.physics.integration_parameters.dt = dt as f32;
        self.physics.step();

        for entry in self.body_map.iter().flatten() {
            let (id, rb_handle, _) = *entry;
            let Some(rb) = self.physics.bodies.get(rb_handle) else {
                continue;
            };
            let pos = from_rapier_vec(rb.translation());
            let rot = from_rapier_rot(*rb.rotation()).try_normalized("rapier3d.orientation")?;
            let lin = from_rapier_vec(rb.linvel());
            let ang = from_rapier_vec(rb.angvel());

            let clean_pos = settings.validate_coord_vec(pos, "rapier3d.position")?;
            let clean_lin = settings.validate_vel_vec(lin, "rapier3d.linear_velocity")?;
            let clean_ang = settings.validate_ang_vel_vec(ang, "rapier3d.angular_velocity")?;

            let body = arena.get_mut(id)?;
            body.position = clean_pos;
            body.orientation = rot;
            body.linear_velocity = clean_lin;
            body.angular_velocity = clean_ang;
            body.pseudo_linear_velocity = Vec3::ZERO;
            body.pseudo_angular_velocity = Vec3::ZERO;
        }
        Ok(())
    }
}

/// Convenience wrapper for `World` configured with `RigidBackend::Rapier3d`.
#[derive(Debug, Clone)]
pub struct RapierRigidWorld(pub crate::step::World);

impl RapierRigidWorld {
    pub fn new(settings: Rigid31Settings, gravity: Vec3) -> Result<Self, PhysicsError> {
        crate::step::World::with_backend(settings, gravity, RigidBackend::Rapier3d).map(Self)
    }

    pub fn into_inner(self) -> crate::step::World {
        self.0
    }
}

impl std::ops::Deref for RapierRigidWorld {
    type Target = crate::step::World;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for RapierRigidWorld {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
