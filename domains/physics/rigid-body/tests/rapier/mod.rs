//! Rapier behind the same door as [`rigid_body::step::World`], to compare our engine with.
#![allow(dead_code)]

use rapier3d::prelude::*;

use rigid_body::body::{Body, BodyArena, BodyDesc, BodyId, BodyKind, Shape};
use rigid_body::joints::{Joint, JointArena, JointId, JointKind};
use rigid_body::settings::Rigid31Settings;
use rigid_body::{PhysicsError, Quat, Vec3};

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

#[inline]
fn validate_rapier_vec(v: Vec3, context: &str) -> Result<Vector, PhysicsError> {
    if !v.is_finite() {
        return Err(PhysicsError::NonFinite {
            context: context.to_string(),
        });
    }
    let rv = to_rapier_vec(v);
    if !rv.is_finite() {
        return Err(PhysicsError::NonFinite {
            context: format!("{context} (f32 overflow)"),
        });
    }
    Ok(rv)
}

#[inline]
fn validate_rapier_f32(val: f64, context: &str) -> Result<f32, PhysicsError> {
    if !val.is_finite() {
        return Err(PhysicsError::NonFinite {
            context: context.to_string(),
        });
    }
    let fv = val as f32;
    if !fv.is_finite() {
        return Err(PhysicsError::NonFinite {
            context: format!("{context} (f32 overflow)"),
        });
    }
    Ok(fv)
}

fn shape_to_collider(shape: &Shape) -> Result<ColliderBuilder, PhysicsError> {
    match shape {
        Shape::Box { half_extents } => {
            let hx = validate_rapier_f32(half_extents.x, "rapier3d box half_extents.x")?;
            let hy = validate_rapier_f32(half_extents.y, "rapier3d box half_extents.y")?;
            let hz = validate_rapier_f32(half_extents.z, "rapier3d box half_extents.z")?;
            if hx <= 0.0 || hy <= 0.0 || hz <= 0.0 {
                return Err(PhysicsError::InvalidBody {
                    detail: "rapier3d box half_extents must be > 0 in f32".to_string(),
                });
            }
            Ok(ColliderBuilder::cuboid(hx, hy, hz))
        }
        Shape::Sphere { radius } => {
            let r = validate_rapier_f32(*radius, "rapier3d sphere radius")?;
            if r <= 0.0 {
                return Err(PhysicsError::InvalidBody {
                    detail: "rapier3d sphere radius must be > 0 in f32".to_string(),
                });
            }
            Ok(ColliderBuilder::ball(r))
        }
        Shape::Capsule {
            half_height,
            radius,
        } => {
            let hh = validate_rapier_f32(*half_height, "rapier3d capsule half_height")?;
            let r = validate_rapier_f32(*radius, "rapier3d capsule radius")?;
            if hh <= 0.0 || r <= 0.0 {
                return Err(PhysicsError::InvalidBody {
                    detail: "rapier3d capsule dimensions must be > 0 in f32".to_string(),
                });
            }
            Ok(ColliderBuilder::capsule_y(hh, r))
        }
        Shape::Tetrahedron { vertices } => {
            let mut pts = Vec::with_capacity(4);
            for &v in vertices {
                pts.push(validate_rapier_vec(v, "rapier3d tetrahedron vertex")?);
            }
            ColliderBuilder::convex_hull(&pts).ok_or_else(|| PhysicsError::InvalidBody {
                detail: "rapier3d could not build convex hull for tetrahedron".to_string(),
            })
        }
        Shape::ConvexHull { vertices } => {
            let mut pts = Vec::with_capacity(vertices.len());
            for &v in vertices {
                pts.push(validate_rapier_vec(v, "rapier3d convex_hull vertex")?);
            }
            ColliderBuilder::convex_hull(&pts).ok_or_else(|| PhysicsError::InvalidBody {
                detail: "rapier3d could not build convex hull".to_string(),
            })
        }
        Shape::TriMesh { vertices, indices } => {
            let mut pts = Vec::with_capacity(vertices.len());
            for &v in vertices {
                pts.push(validate_rapier_vec(v, "rapier3d trimesh vertex")?);
            }
            ColliderBuilder::trimesh(pts, indices.clone()).map_err(|e| PhysicsError::InvalidBody {
                detail: format!("rapier3d trimesh error: {e:?}"),
            })
        }
        Shape::Plane { normal, offset } => {
            let n = validate_rapier_vec(*normal, "rapier3d plane normal")?;
            let off = validate_rapier_f32(*offset, "rapier3d plane offset")?;
            let unit_n = n.try_normalize().ok_or_else(|| PhysicsError::InvalidBody {
                detail: "rapier3d plane normal must be nonzero".to_string(),
            })?;
            Ok(ColliderBuilder::new(SharedShape::halfspace(unit_n)).translation(unit_n * off))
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
        physics
            .integration_parameters
            .normalized_max_linear_velocity = settings.rigid31_vel_abs_max as f32;

        Ok(Self {
            physics,
            body_map: Vec::with_capacity(settings.rigid31_max_bodies.min(1024)),
            joint_map: Vec::with_capacity(settings.rigid31_max_joints.min(256)),
        })
    }

    pub fn insert_body(&mut self, body: &Body) -> Result<(), PhysicsError> {
        let friction = validate_rapier_f32(body.friction, "rapier3d body friction")?;
        let restitution = validate_rapier_f32(body.restitution, "rapier3d body restitution")?;
        let collider_builder = shape_to_collider(&body.shape)?
            .friction(friction)
            .restitution(restitution)
            .density(0.0);

        let pose_pos = validate_rapier_vec(body.position, "rapier3d body position")?;
        if !body.orientation.w.is_finite()
            || !body.orientation.x.is_finite()
            || !body.orientation.y.is_finite()
            || !body.orientation.z.is_finite()
        {
            return Err(PhysicsError::NonFinite {
                context: "rapier3d body orientation".to_string(),
            });
        }
        let pose = Pose::from_parts(pose_pos, to_rapier_rot(body.orientation));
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
                let m = validate_rapier_f32(mass, "rapier3d body mass")?;
                let inertia = validate_rapier_vec(inertia_local, "rapier3d body inertia")?;
                if m <= 0.0 || inertia.x <= 0.0 || inertia.y <= 0.0 || inertia.z <= 0.0 {
                    return Err(PhysicsError::NonFinite {
                        context: "rapier3d body mass/inertia".to_string(),
                    });
                }
                let linvel = validate_rapier_vec(body.linear_velocity, "rapier3d body linvel")?;
                let angvel = validate_rapier_vec(body.angular_velocity, "rapier3d body angvel")?;
                RigidBodyBuilder::dynamic()
                    .additional_mass_properties(MassProperties::new(Vector::ZERO, m, inertia))
                    .linvel(linvel)
                    .angvel(angvel)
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
                let a1 = validate_rapier_vec(local_anchor_a, "rapier3d joint local_anchor_a")?;
                let a2 = validate_rapier_vec(local_anchor_b, "rapier3d joint local_anchor_b")?;
                let td = validate_rapier_f32(target_distance, "rapier3d joint target_distance")?;
                if td < 0.0 {
                    return Err(PhysicsError::OutOfBand {
                        field: "joint.target_distance".to_string(),
                        detail: "rapier3d joint target_distance must be >= 0".to_string(),
                    });
                }
                let gj = if td <= 1e-6 {
                    let mut sph = SphericalJoint::new();
                    sph.set_local_anchor1(a1);
                    sph.set_local_anchor2(a2);
                    sph.data
                } else {
                    let mut rope = RopeJoint::new(td);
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
                let a1 = validate_rapier_vec(local_anchor_a, "rapier3d hinge local_anchor_a")?;
                let a2 = validate_rapier_vec(local_anchor_b, "rapier3d hinge local_anchor_b")?;
                let ax1 = validate_rapier_vec(local_axis_a, "rapier3d hinge local_axis_a")?;
                let ax2 = validate_rapier_vec(local_axis_b, "rapier3d hinge local_axis_b")?;
                let gj = GenericJointBuilder::new(JointAxesMask::LOCKED_REVOLUTE_AXES)
                    .local_anchor1(a1)
                    .local_anchor2(a2)
                    .local_axis1(ax1)
                    .local_axis2(ax2)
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
        let rv_lin = validate_rapier_vec(lin_vel, "rapier3d set_velocity.lin_vel")?;
        let rv_ang = validate_rapier_vec(ang_vel, "rapier3d set_velocity.ang_vel")?;
        let (rb_handle, _) = self.get_handles(id)?;
        let rb = self
            .physics
            .bodies
            .get_mut(rb_handle)
            .ok_or(PhysicsError::StaleHandle { id: id.raw() })?;
        rb.set_linvel(rv_lin, true);
        rb.set_angvel(rv_ang, true);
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
            act.normalized_linear_threshold =
                RigidBodyActivation::default_normalized_linear_threshold();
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
        let dt_f32 = validate_rapier_f32(dt, "rapier3d step dt")?;
        if dt_f32 <= 0.0 {
            return Err(PhysicsError::OutOfBand {
                field: "dt".to_string(),
                detail: format!("rapier3d step dt={dt} must be > 0 in f32"),
            });
        }
        self.physics.integration_parameters.dt = dt_f32;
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

/// As much of a [`rigid_body::step::World`] as the scenes need, stepped by Rapier.
pub struct RapierWorld {
    pub arena: BodyArena,
    joints: JointArena,
    settings: Rigid31Settings,
    rapier: RapierBackendState,
}

impl RapierWorld {
    pub fn new(settings: Rigid31Settings, gravity: Vec3) -> Result<Self, PhysicsError> {
        Ok(Self {
            arena: BodyArena::new(settings.rigid31_max_bodies),
            joints: JointArena::new(settings.rigid31_max_joints),
            rapier: RapierBackendState::new(&settings, gravity)?,
            settings,
        })
    }

    pub fn add_body(&mut self, desc: &BodyDesc) -> Result<BodyId, PhysicsError> {
        let id = self.arena.insert(desc, &self.settings)?;
        self.rapier.insert_body(self.arena.get(id)?)?;
        Ok(id)
    }

    pub fn add_joint(&mut self, kind: JointKind) -> Result<(), PhysicsError> {
        let id = self.joints.add_joint(kind, &self.arena, &self.settings)?;
        match self.joints.iter().find(|j| j.id == id) {
            Some(joint) => self.rapier.add_joint(joint),
            None => Ok(()),
        }
    }

    pub fn set_body_ccd(&mut self, id: BodyId, enabled: bool) -> Result<(), PhysicsError> {
        self.rapier.set_ccd_enabled(id, enabled)
    }

    pub fn is_body_sleeping(&self, id: BodyId) -> Result<bool, PhysicsError> {
        self.rapier.is_sleeping(id)
    }

    pub fn step(&mut self, dt: f64) -> Result<(), PhysicsError> {
        self.rapier.step(dt, &mut self.arena, &self.settings)
    }
}
