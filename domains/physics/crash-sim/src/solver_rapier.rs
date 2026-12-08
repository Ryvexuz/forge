//! Deformable node-beam step on top of Rapier (Apache-2.0).
//!
//! Rapier integrates the particles and resolves contact (Parry, Coulomb friction). Beam forces
//! are applied here, with each beam's own stiffness and yield. Rapier's built-in edge plasticity
//! sets `rest = length / (1 - yield)`, so the force `k * yield * length / (1 - yield)` falls as
//! the beam shortens and a finer step makes the contact spike worse. Compression instead uses
//! the same constant-force rule as `Sim::apply_yield`: `rest' = length + yield * rest0`, so
//! `k * (length - rest') = -k * yield * rest0` for as long as the beam is flowing.
//! Once a beam is shorter than about one yield length, that rest would make the shared
//! strain check read more than 0.5, so the rest is held there and only that last bit of
//! crush leaves the plateau.
//!
//! The beam kick is explicit, so `Sim` keeps the Gershgorin step limit. The legacy symplectic
//! Euler solver remains the default, so the cube CSV stays byte-identical.

use crate::solver::{Solver, State};
use crate::vec3::Vec3;
use crate::{Beam, Plane, YIELD_EPS};
use rapier3d::prelude::*;

/// Coulomb coefficient for node contact with a rigid plane. Dry steel on concrete is about 0.5.
const FRICTION: f32 = 0.5;
/// Barrier contact does not bounce. The structure's elastic unloading is the rebound.
const RESTITUTION: f32 = 0.0;
/// Collision skin, metres. Zero keeps a node centre on the mathematical plane, which is
/// how the pulse report decides that the car has touched the wall.
const SKIN: f32 = 0.0;

#[derive(Clone, Copy)]
struct BeamMat {
    a: usize,
    b: usize,
    yield_strain: Option<f64>,
    /// Rest length when the body was built. The compressive plateau force is `k * yield * rest0`.
    rest0: f64,
}

/// One Rapier world per body, stepped once per substep.
pub struct RapierSoftSolver {
    world: Option<PhysicsWorld>,
    body: Option<SoftBodyHandle>,
    planes: Vec<Plane>,
    mats: Vec<BeamMat>,
    rests: Vec<f64>,
    /// Beams as the step saw them, so plastic rests can be recomputed after the wheel
    /// correction moves nodes.
    pending: Vec<Beam>,
    nodes: usize,
    beams: usize,
}

impl Default for RapierSoftSolver {
    fn default() -> Self {
        Self {
            world: None,
            body: None,
            planes: Vec::new(),
            mats: Vec::new(),
            rests: Vec::new(),
            pending: Vec::new(),
            nodes: usize::MAX,
            beams: usize::MAX,
        }
    }
}

impl RapierSoftSolver {
    fn build(&mut self, pos: &[Vec3], vel: &[Vec3], beams: &[Beam], mass: &[f64]) {
        let mut world = PhysicsWorld::new();
        world.integration_parameters.friction_model = FrictionModel::Coulomb;
        world.integration_parameters.num_solver_iterations = 8;
        for pl in &self.planes {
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
                .friction(FRICTION)
                .restitution(RESTITUTION);
            world.insert(RigidBodyBuilder::fixed(), collider);
        }

        let positions: Vec<Vector> = pos
            .iter()
            .map(|p| Vector::new(p.x as f32, p.y as f32, p.z as f32))
            .collect();
        let masses: Vec<f32> = mass.iter().map(|m| (*m as f32).max(1.0e-6)).collect();
        // Collision only. Beam forces are applied in `step`; Rapier's edge plasticity is off,
        // so a rebuild after a break does not invent new rest lengths (those live on `Beam::rest`).
        let wire: Vec<[u32; 2]> = beams.iter().map(|b| [b.a as u32, b.b as u32]).collect();
        let builder = SoftBodyBuilder::new(positions)
            .masses(masses)
            .wire(wire)
            .particle_radius(SKIN)
            .surface_collider(
                ColliderBuilder::ball(SKIN)
                    .friction(FRICTION)
                    .restitution(RESTITUTION),
            )
            .can_sleep(false);
        let handle = world.insert_soft_body(builder);
        {
            let body = &mut world.soft_bodies[handle];
            for (i, v) in vel.iter().enumerate() {
                body.set_particle_velocity(i, Vector::new(v.x as f32, v.y as f32, v.z as f32));
            }
        }
        self.world = Some(world);
        self.body = Some(handle);
        self.nodes = pos.len();
        self.beams = beams.len();
    }

    fn push_state(body: &mut SoftBody, pos: &[Vec3], vel: &[Vec3]) {
        for i in 0..pos.len() {
            let p = Vector::new(pos[i].x as f32, pos[i].y as f32, pos[i].z as f32);
            let v = Vector::new(vel[i].x as f32, vel[i].y as f32, vel[i].z as f32);
            if body.particle_position(i) != p {
                body.set_particle_position(i, p);
            }
            if body.particle_velocity(i) != v {
                body.set_particle_velocity(i, v);
            }
        }
    }
}

impl Solver for RapierSoftSolver {
    fn handles_contact(&self) -> bool {
        true
    }

    fn handles_plasticity(&self) -> bool {
        true
    }

    /// Unload hysteresis is refused. Rests live on `Beam`, so a shift would persist, but this
    /// solver does not implement that rule.
    fn handles_unload(&self) -> bool {
        false
    }

    fn bind_materials(
        &mut self,
        beams: &[Beam],
        yield_strain: &[Option<f64>],
        _break_strain: &[Option<f64>],
        rest0: &[f64],
    ) {
        self.mats = (0..beams.len())
            .map(|i| BeamMat {
                a: beams[i].a,
                b: beams[i].b,
                yield_strain: yield_strain.get(i).copied().flatten(),
                rest0: rest0.get(i).copied().unwrap_or(beams[i].rest),
            })
            .collect();
    }

    fn prepare(&mut self, planes: &[Plane]) {
        if self.planes.len() != planes.len() || self.planes.iter().zip(planes).any(|(a, b)| a != b)
        {
            self.planes.clear();
            self.planes.extend_from_slice(planes);
            // A new wall has to be built into the world. Drop it and rebuild on the next step.
            self.world = None;
            self.body = None;
            self.nodes = usize::MAX;
            self.beams = usize::MAX;
        }
    }

    fn rest_updates(&self) -> Option<&[f64]> {
        Some(&self.rests)
    }

    fn step(&mut self, state: State<'_>, h: f64) {
        let State {
            pos,
            vel,
            beams,
            mass,
            gravity,
        } = state;
        self.pending.clear();
        if pos
            .iter()
            .any(|p| !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite()))
            || vel
                .iter()
                .any(|v| !(v.x.is_finite() && v.y.is_finite() && v.z.is_finite()))
        {
            return;
        }
        // Beam law first, at the rest length from before this step. Rapier then adds gravity
        // and contact. Plastic flow is applied to the lengths that come out, so the break check
        // in `Sim` still sees the pre-flow rest.
        apply_beam_forces(pos, vel, beams, mass, h);
        self.pending.clear();
        self.pending.extend_from_slice(beams);
        if self.world.is_none() || self.nodes != pos.len() || self.beams != beams.len() {
            self.build(pos, vel, beams, mass);
        }
        let world = self.world.as_mut().expect("soft body was just built");
        let handle = self.body.expect("soft body handle");
        world.gravity = Vector::new(0.0, -(gravity as f32), 0.0);
        world.integration_parameters.dt = h as f32;
        Self::push_state(&mut world.soft_bodies[handle], pos, vel);
        world.step();
        let body = &world.soft_bodies[handle];
        for i in 0..pos.len() {
            let p = body.particle_position(i);
            let v = body.particle_velocity(i);
            pos[i] = Vec3::new(p.x as f64, p.y as f64, p.z as f64);
            vel[i] = Vec3::new(v.x as f64, v.y as f64, v.z as f64);
        }
    }

    fn finish_contacts(&mut self, pos: &mut [Vec3], vel: &mut [Vec3], _mass: &[f64], _h: f64) {
        // The wheel-axis correction runs after Rapier's contact pass and can leave a mount
        // node inside a plane. Project it back out and drop the inward speed. Restitution
        // stays 0, matching the barrier contact inside the step.
        for i in 0..pos.len() {
            for pl in &self.planes {
                let d = pl.distance(pos[i]);
                if d >= 0.0 {
                    continue;
                }
                pos[i] += pl.normal * (-d);
                let vn = vel[i].dot(pl.normal);
                if vn < 0.0 {
                    let vt = vel[i] - pl.normal * vn;
                    let remove = (-vn) * FRICTION as f64;
                    let sp = vt.length();
                    let kept = if sp <= remove || sp == 0.0 {
                        Vec3::ZERO
                    } else {
                        vt * ((sp - remove) / sp)
                    };
                    vel[i] = kept;
                }
            }
        }
        // Positions are final here (wheel correction included). Flow from these lengths so
        // the strain check sees the rest that belongs to the positions it measures.
        if !self.pending.is_empty() {
            self.rests = plastic_rests(pos, &self.pending, &self.mats);
        }
    }
}

/// Explicit beam force, the same spring-damper as symplectic Euler. `h` is the substep.
fn apply_beam_forces(pos: &[Vec3], vel: &mut [Vec3], beams: &[Beam], mass: &[f64], h: f64) {
    for bm in beams {
        let d = pos[bm.b] - pos[bm.a];
        let len = d.length();
        if !(len.is_finite() && len > 1.0e-12) {
            continue;
        }
        let dir = d * (1.0 / len);
        let rel = (vel[bm.b] - vel[bm.a]).dot(dir);
        let mag = bm.stiffness * (len - bm.rest) + bm.damping * rel;
        if !mag.is_finite() {
            continue;
        }
        let ma = mass.get(bm.a).copied().unwrap_or(1.0).max(1.0e-6);
        let mb = mass.get(bm.b).copied().unwrap_or(1.0).max(1.0e-6);
        vel[bm.a] = vel[bm.a] + dir * (mag * h / ma);
        vel[bm.b] = vel[bm.b] - dir * (mag * h / mb);
    }
}

fn mat_for<'a>(mats: &'a [BeamMat], bm: &Beam) -> Option<&'a BeamMat> {
    mats.iter().find(|m| m.a == bm.a && m.b == bm.b)
}

/// Constant-force compression and the existing tensile yield rule. `None` yield stays elastic.
fn plastic_rests(pos: &[Vec3], beams: &[Beam], mats: &[BeamMat]) -> Vec<f64> {
    beams
        .iter()
        .map(|bm| {
            let rest = bm.rest;
            let Some(mat) = mat_for(mats, bm) else {
                return rest;
            };
            let Some(y) = mat.yield_strain else {
                return rest;
            };
            if !(y > 0.0 && mat.rest0 > 0.0) {
                return rest;
            }
            let d = pos[bm.b] - pos[bm.a];
            let len = d.length();
            if !(len.is_finite() && len > 1.0e-12) {
                return rest;
            }
            let t = y + YIELD_EPS;
            // Under `MAX_STRAIN_LIMIT` (0.5). See the module note. A beam already on the
            // plateau can shorten by less than one yield increment and still cross 0.5, so
            // the hold applies whenever the reported compressive strain is past the room.
            let strain_room = 0.49;
            let crushed_past_room = rest > len && (rest - len) / rest > strain_room;
            let new_rest = if (len - rest) / mat.rest0 < -t || crushed_past_room {
                let plateau = len + y * mat.rest0;
                let held = len / (1.0 - strain_room);
                plateau.min(held)
            } else if rest > 0.0 && (len - rest) / rest > t {
                len / (1.0 + y)
            } else {
                return rest;
            };
            if new_rest.is_finite() && new_rest > 1.0e-6 {
                new_rest
            } else {
                rest
            }
        })
        .collect()
}
