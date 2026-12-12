//! Rapier rigid-body backend for Voronoi debris (`crash-sim` facade).

use crash_sim_core::collide::Plane;
use crash_sim_core::sim::voronoi::{DebrisChunk, DebrisWorld, VoronoiCellInput};
use crash_sim_core::vec3::Vec3;
use rapier3d::prelude::*;

struct PhysicsWorld {
    gravity: Vector,
    integration_parameters: IntegrationParameters,
    physics_pipeline: PhysicsPipeline,
    islands: IslandManager,
    broad_phase: DefaultBroadPhase,
    narrow_phase: NarrowPhase,
    bodies: RigidBodySet,
    colliders: ColliderSet,
    impulse_joints: ImpulseJointSet,
    multibody_joints: MultibodyJointSet,
    soft_bodies: SoftBodySet,
    ccd_solver: CCDSolver,
}

impl PhysicsWorld {
    fn new() -> Self {
        Self {
            gravity: Vector::new(0.0, -9.81, 0.0),
            integration_parameters: IntegrationParameters::default(),
            physics_pipeline: PhysicsPipeline::new(),
            islands: IslandManager::new(),
            broad_phase: DefaultBroadPhase::new(),
            narrow_phase: NarrowPhase::new(),
            bodies: RigidBodySet::new(),
            colliders: ColliderSet::new(),
            impulse_joints: ImpulseJointSet::new(),
            multibody_joints: MultibodyJointSet::new(),
            soft_bodies: SoftBodySet::new(),
            ccd_solver: CCDSolver::new(),
        }
    }

    fn insert(&mut self, body: RigidBodyBuilder, collider: ColliderBuilder) -> RigidBodyHandle {
        let handle = self.bodies.insert(body.build());
        self.colliders
            .insert_with_parent(collider.build(), handle, &mut self.bodies);
        handle
    }

    fn step(&mut self) {
        self.physics_pipeline.step(
            self.gravity,
            &self.integration_parameters,
            &mut self.islands,
            &mut self.broad_phase,
            &mut self.narrow_phase,
            &mut self.bodies,
            &mut self.colliders,
            &mut self.impulse_joints,
            &mut self.multibody_joints,
            &mut self.soft_bodies,
            &mut self.ccd_solver,
            &(),
            &(),
        );
    }
}

impl Clone for PhysicsWorld {
    fn clone(&self) -> Self {
        Self {
            gravity: self.gravity,
            integration_parameters: self.integration_parameters,
            physics_pipeline: PhysicsPipeline::new(),
            islands: self.islands.clone(),
            broad_phase: self.broad_phase.clone(),
            narrow_phase: self.narrow_phase.clone(),
            bodies: self.bodies.clone(),
            colliders: self.colliders.clone(),
            impulse_joints: ImpulseJointSet::new(),
            multibody_joints: self.multibody_joints.clone(),
            soft_bodies: SoftBodySet::new(),
            ccd_solver: self.ccd_solver.clone(),
        }
    }
}

#[derive(Clone)]
struct RapierDebrisWorld {
    world: PhysicsWorld,
    handles: Vec<RigidBodyHandle>,
}

impl DebrisWorld for RapierDebrisWorld {
    fn box_clone(&self) -> Box<dyn DebrisWorld> {
        Box::new(self.clone())
    }

    fn step(&mut self, h: f64, gravity: f64) -> Result<(), String> {
        self.world.integration_parameters.dt = h as f32;
        self.world.gravity = Vector::new(0.0, -(gravity as f32), 0.0);
        self.world.step();
        if self.handles.iter().any(|handle| {
            let p = self.world.bodies[*handle].translation();
            !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite())
        }) {
            return Err("a debris chunk position is not finite".into());
        }
        Ok(())
    }

    fn chunks(&self, masses: &[f64]) -> Vec<DebrisChunk> {
        self.handles
            .iter()
            .zip(masses)
            .map(|(handle, &mass)| {
                let body = &self.world.bodies[*handle];
                let p = body.translation();
                let v = body.linvel();
                DebrisChunk {
                    position: Vec3::new(p.x as f64, p.y as f64, p.z as f64),
                    velocity: Vec3::new(v.x as f64, v.y as f64, v.z as f64),
                    mass,
                }
            })
            .collect()
    }
}

pub fn rapier_debris_factory(
    cells: &[VoronoiCellInput<'_>],
    masses: &[f64],
    com_v: Vec3,
    planes: &[Plane],
    gravity: f64,
    h: f64,
) -> Result<Box<dyn DebrisWorld>, String> {
    let mut world = PhysicsWorld::new();
    world.integration_parameters.dt = h as f32;
    world.gravity = Vector::new(0.0, -(gravity as f32), 0.0);
    for pl in planes {
        let n = Vector::new(pl.normal.x as f32, pl.normal.y as f32, pl.normal.z as f32);
        let Some(normal) = n.try_normalize() else {
            continue;
        };
        let collider = ColliderBuilder::new(SharedShape::halfspace(normal))
            .translation(Vector::new(
                pl.point.x as f32,
                pl.point.y as f32,
                pl.point.z as f32,
            ))
            .friction(0.5)
            .restitution(0.0);
        world.insert(RigidBodyBuilder::fixed(), collider);
    }

    let mut handles = Vec::with_capacity(cells.len());
    for (cell, &mass) in cells.iter().zip(masses) {
        let density = mass / cell.volume;
        let mut local = Vec::with_capacity(cell.vertices.len());
        for p in cell.vertices {
            let q = Vector::new(
                (p.x - cell.center.x) as f32,
                (p.y - cell.center.y) as f32,
                (p.z - cell.center.z) as f32,
            );
            if !(q.x.is_finite() && q.y.is_finite() && q.z.is_finite()) {
                return Err("a Voronoi cell clipped to nothing".into());
            }
            local.push(q);
        }
        let inertia = [
            (cell.inertia[0] * density) as f32,
            (cell.inertia[1] * density) as f32,
            (cell.inertia[2] * density) as f32,
            (cell.inertia[3] * density) as f32,
            (cell.inertia[4] * density) as f32,
            (cell.inertia[5] * density) as f32,
        ];
        if inertia.iter().any(|v| !v.is_finite()) || !(mass as f32).is_finite() {
            return Err("a Voronoi cell clipped to nothing".into());
        }
        let matrix = Matrix::from_cols(
            Vector::new(inertia[0], inertia[3], inertia[4]),
            Vector::new(inertia[3], inertia[1], inertia[5]),
            Vector::new(inertia[4], inertia[5], inertia[2]),
        );
        let props =
            MassProperties::with_inertia_matrix(Vector::new(0.0, 0.0, 0.0), mass as f32, matrix);
        if !props.mass().is_finite()
            || !props.principal_inertia().x.is_finite()
            || !props.principal_inertia().y.is_finite()
            || !props.principal_inertia().z.is_finite()
        {
            return Err("a Voronoi cell has no convex hull".into());
        }
        let Some(hull) = ColliderBuilder::convex_hull(&local) else {
            return Err("a Voronoi cell has no convex hull".into());
        };
        let collider = hull.mass_properties(props).friction(0.5).restitution(0.0);
        let body = RigidBodyBuilder::dynamic()
            .translation(Vector::new(
                cell.center.x as f32,
                cell.center.y as f32,
                cell.center.z as f32,
            ))
            .linvel(Vector::new(com_v.x as f32, com_v.y as f32, com_v.z as f32))
            .can_sleep(false);
        handles.push(world.insert(body, collider));
    }
    world.step();
    Ok(Box::new(RapierDebrisWorld { world, handles }))
}
