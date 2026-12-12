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

use crash_sim_core::solver::{Solver, State};
use crash_sim_core::vec3::Vec3;
use crash_sim_core::{Beam, Plane, YIELD_EPS};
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
    substep: u64,
    error: Option<String>,
    vel_scratch: Vec<Vec3>,
    pos_scratch: Vec<Vec3>,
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
            substep: 0,
            error: None,
            vel_scratch: Vec::new(),
            pos_scratch: Vec::new(),
        }
    }
}

#[inline]
fn vec3_finite(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

#[inline]
fn vec3_f32_finite(v: Vec3) -> bool {
    (v.x as f32).is_finite() && (v.y as f32).is_finite() && (v.z as f32).is_finite()
}

impl RapierSoftSolver {
    fn fail(&mut self, msg: String) {
        if self.error.is_none() {
            self.error = Some(msg);
        }
    }

    fn build(
        &mut self,
        pos: &[Vec3],
        vel: &[Vec3],
        beams: &[Beam],
        mass: &[f64],
    ) -> Result<(), String> {
        let mut world = PhysicsWorld::new();
        world.integration_parameters.friction_model = FrictionModel::Coulomb;
        world.integration_parameters.num_solver_iterations = 8;
        for (pi, pl) in self.planes.iter().enumerate() {
            if !vec3_finite(pl.normal) || !vec3_finite(pl.point) {
                return Err(format!("plane {pi} has non-finite normal or point"));
            }
            let n = Vector::new(pl.normal.x as f32, pl.normal.y as f32, pl.normal.z as f32);
            let normal = n
                .try_normalize()
                .ok_or_else(|| format!("plane {pi} has zero or degenerate normal"))?;
            let tr = Vector::new(pl.point.x as f32, pl.point.y as f32, pl.point.z as f32);
            if !tr.is_finite() {
                return Err(format!("plane {pi} translation overflows f32"));
            }
            let collider = ColliderBuilder::new(SharedShape::halfspace(normal))
                .translation(tr)
                .friction(FRICTION)
                .restitution(RESTITUTION);
            world.insert(RigidBodyBuilder::fixed(), collider);
        }

        let mut positions = Vec::with_capacity(pos.len());
        for (i, &p) in pos.iter().enumerate() {
            if !vec3_finite(p) || !vec3_f32_finite(p) {
                return Err(format!("node {i} position is non-finite or overflows f32"));
            }
            positions.push(Vector::new(p.x as f32, p.y as f32, p.z as f32));
        }
        let mut masses = Vec::with_capacity(mass.len());
        for (i, &m) in mass.iter().enumerate() {
            let mf = m as f32;
            if !m.is_finite() || m <= 0.0 || !mf.is_finite() || mf <= 0.0 {
                return Err(format!(
                    "node {i} mass = {m} must be finite, > 0, and representable in f32"
                ));
            }
            masses.push(mf);
        }
        // Collision only. Beam forces are applied in `step`; Rapier's edge plasticity is off,
        // so a rebuild after a break does not invent new rest lengths (those live on `Beam::rest`).
        let mut wire = Vec::with_capacity(beams.len());
        for (bi, b) in beams.iter().enumerate() {
            if b.a >= pos.len() || b.b >= pos.len() {
                return Err(format!("beam {bi} node index out of range"));
            }
            wire.push([b.a as u32, b.b as u32]);
        }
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
            for (i, &v) in vel.iter().enumerate() {
                if !vec3_finite(v) || !vec3_f32_finite(v) {
                    return Err(format!("node {i} velocity is non-finite or overflows f32"));
                }
                body.set_particle_velocity(i, Vector::new(v.x as f32, v.y as f32, v.z as f32));
            }
        }
        self.world = Some(world);
        self.body = Some(handle);
        self.nodes = pos.len();
        self.beams = beams.len();
        Ok(())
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

    fn check(&self) -> Option<String> {
        self.error.clone()
    }

    fn rest_updates(&self) -> Option<&[f64]> {
        Some(&self.rests)
    }

    fn step_with_forces(&mut self, state: State<'_>, extra: &[Vec3], h: f64) {
        if self.error.is_some() {
            return;
        }
        if extra.len() != state.pos.len()
            || state.mass.len() != state.pos.len()
            || state.vel.len() != state.pos.len()
        {
            self.fail(format!(
                "rapier solver state length mismatch (pos={}, vel={}, mass={}, extra={})",
                state.pos.len(),
                state.vel.len(),
                state.mass.len(),
                extra.len()
            ));
            return;
        }
        if !h.is_finite() || h <= 0.0 {
            self.fail(format!("rapier solver invalid step h = {h}"));
            return;
        }
        let mut kicked = std::mem::take(&mut self.vel_scratch);
        kicked.resize(state.vel.len(), Vec3::ZERO);
        for i in 0..state.vel.len() {
            let m = state.mass[i];
            if !m.is_finite()
                || m <= 0.0
                || !vec3_finite(extra[i])
                || !vec3_finite(state.vel[i])
            {
                self.fail(format!(
                    "rapier solver invalid mass/velocity/extra force at node {i}"
                ));
                self.vel_scratch = kicked;
                return;
            }
            let v = state.vel[i] + extra[i] * (h / m);
            if !vec3_finite(v) {
                self.fail(format!(
                    "rapier solver non-finite kicked velocity at node {i}"
                ));
                self.vel_scratch = kicked;
                return;
            }
            kicked[i] = v;
        }
        let step_state = State {
            pos: state.pos,
            vel: &mut kicked,
            beams: state.beams,
            mass: state.mass,
            gravity: state.gravity,
        };
        self.step(step_state, h);
        if self.error.is_none() {
            state.vel.copy_from_slice(&kicked);
        }
        self.vel_scratch = kicked;
    }

    fn step(&mut self, state: State<'_>, h: f64) {
        self.substep += 1;
        if self.error.is_some() {
            return;
        }
        let substep = self.substep;
        let State {
            pos,
            vel,
            beams,
            mass,
            gravity,
        } = state;
        self.pending.clear();
        if pos.len() != vel.len() || pos.len() != mass.len() {
            self.fail(format!(
                "rapier solver state length mismatch at substep {substep} (pos={}, vel={}, mass={})",
                pos.len(),
                vel.len(),
                mass.len()
            ));
            return;
        }
        let hf = h as f32;
        let gf = gravity as f32;
        if !h.is_finite() || h <= 0.0 || !hf.is_finite() || hf <= 0.0 {
            self.fail(format!(
                "rapier solver invalid step h = {h} at substep {substep}"
            ));
            return;
        }
        if !gravity.is_finite() || !gf.is_finite() {
            self.fail(format!(
                "rapier solver non-finite gravity = {gravity} at substep {substep}"
            ));
            return;
        }
        if let Some(i) = (0..pos.len()).find(|&i| {
            !(vec3_finite(pos[i])
                && vec3_finite(vel[i])
                && vec3_f32_finite(pos[i])
                && vec3_f32_finite(vel[i]))
        }) {
            self.fail(format!(
                "rapier solver non-finite or f32-overflowing state at node {i} at substep {substep}"
            ));
            return;
        }
        if let Some(i) = mass.iter().position(|&m| {
            !m.is_finite() || m <= 0.0 || !(m as f32).is_finite() || (m as f32) <= 0.0
        }) {
            self.fail(format!(
                "rapier solver invalid mass = {} at node {i} at substep {substep}",
                mass[i]
            ));
            return;
        }

        let mut nv = std::mem::take(&mut self.vel_scratch);
        let mut np = std::mem::take(&mut self.pos_scratch);
        nv.resize(vel.len(), Vec3::ZERO);
        np.resize(pos.len(), Vec3::ZERO);
        nv.copy_from_slice(vel);

        // Beam law first, at the rest length from before this step. Rapier then adds gravity
        // and contact. Plastic flow is applied to the lengths that come out, so the break check
        // in `Sim` still sees the pre-flow rest.
        if let Err(msg) = apply_beam_forces(pos, &mut nv, beams, mass, h) {
            self.fail(format!("rapier solver {msg} at substep {substep}"));
            self.vel_scratch = nv;
            self.pos_scratch = np;
            return;
        }
        if let Some(i) = (0..nv.len()).find(|&i| !(vec3_finite(nv[i]) && vec3_f32_finite(nv[i]))) {
            self.fail(format!(
                "rapier solver non-finite beam velocity update at node {i} at substep {substep}"
            ));
            self.vel_scratch = nv;
            self.pos_scratch = np;
            return;
        }

        if self.world.is_none() || self.nodes != pos.len() || self.beams != beams.len() {
            if let Err(msg) = self.build(pos, &nv, beams, mass) {
                self.fail(format!(
                    "rapier solver build failed at substep {substep}: {msg}"
                ));
                self.vel_scratch = nv;
                self.pos_scratch = np;
                return;
            }
        }
        let world = self.world.as_mut().expect("soft body was just built");
        let handle = self.body.expect("soft body handle");
        world.gravity = Vector::new(0.0, -gf, 0.0);
        world.integration_parameters.dt = hf;
        Self::push_state(&mut world.soft_bodies[handle], pos, &nv);
        world.step();
        let body = &world.soft_bodies[handle];
        for i in 0..pos.len() {
            let p = body.particle_position(i);
            let v = body.particle_velocity(i);
            let p64 = Vec3::new(p.x as f64, p.y as f64, p.z as f64);
            let v64 = Vec3::new(v.x as f64, v.y as f64, v.z as f64);
            if !(vec3_finite(p64) && vec3_finite(v64)) {
                self.fail(format!(
                    "rapier solver produced non-finite state at node {i} at substep {substep}"
                ));
                self.vel_scratch = nv;
                self.pos_scratch = np;
                return;
            }
            np[i] = p64;
            nv[i] = v64;
        }

        self.pending.extend_from_slice(beams);
        pos.copy_from_slice(&np);
        vel.copy_from_slice(&nv);
        self.vel_scratch = nv;
        self.pos_scratch = np;
    }

    fn finish_contacts(&mut self, pos: &mut [Vec3], vel: &mut [Vec3], _mass: &[f64], _h: f64) {
        if self.error.is_some() {
            return;
        }
        // The wheel-axis correction runs after Rapier's contact pass and can leave a mount
        // node inside a plane. Project it back out and drop the inward speed. Restitution
        // stays 0, matching the barrier contact inside the step.
        for i in 0..pos.len() {
            if !vec3_finite(pos[i]) || !vec3_finite(vel[i]) {
                self.fail(format!(
                    "rapier solver non-finite state before contact projection at node {i}"
                ));
                return;
            }
            for pl in &self.planes {
                let d = pl.distance(pos[i]);
                if !d.is_finite() {
                    self.fail(format!("rapier solver non-finite plane distance at node {i}"));
                    return;
                }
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
            match plastic_rests(pos, &self.pending, &self.mats) {
                Ok(rests) => self.rests = rests,
                Err(msg) => self.fail(format!("rapier solver plastic_rests failed: {msg}")),
            }
        }
    }
}

/// Explicit beam force, the same spring-damper as symplectic Euler. `h` is the substep.
fn apply_beam_forces(
    pos: &[Vec3],
    vel: &mut [Vec3],
    beams: &[Beam],
    mass: &[f64],
    h: f64,
) -> Result<(), String> {
    for (bi, bm) in beams.iter().enumerate() {
        if bm.a >= pos.len() || bm.b >= pos.len() {
            return Err(format!("beam {bi} index out of bounds"));
        }
        if !bm.stiffness.is_finite()
            || bm.stiffness < 0.0
            || !bm.damping.is_finite()
            || bm.damping < 0.0
            || !bm.rest.is_finite()
            || bm.rest < 0.0
        {
            return Err(format!("beam {bi} has invalid stiffness/damping/rest"));
        }
        let d = pos[bm.b] - pos[bm.a];
        let len = d.length();
        if !len.is_finite() {
            return Err(format!("beam {bi} length is not finite"));
        }
        if len <= 1.0e-12 {
            continue;
        }
        let dir = d * (1.0 / len);
        let rel = (vel[bm.b] - vel[bm.a]).dot(dir);
        let mag = bm.stiffness * (len - bm.rest) + bm.damping * rel;
        if !mag.is_finite() {
            return Err(format!("beam {bi} force magnitude is not finite"));
        }
        let ma = mass[bm.a];
        let mb = mass[bm.b];
        vel[bm.a] += dir * (mag * h / ma);
        vel[bm.b] -= dir * (mag * h / mb);
    }
    Ok(())
}

fn mat_for<'a>(mats: &'a [BeamMat], bm: &Beam) -> Option<&'a BeamMat> {
    mats.iter().find(|m| m.a == bm.a && m.b == bm.b)
}

/// Constant-force compression and the existing tensile yield rule. `None` yield stays elastic.
fn plastic_rests(pos: &[Vec3], beams: &[Beam], mats: &[BeamMat]) -> Result<Vec<f64>, String> {
    let mut out = Vec::with_capacity(beams.len());
    for (bi, bm) in beams.iter().enumerate() {
        let rest = bm.rest;
        let Some(mat) = mat_for(mats, bm) else {
            out.push(rest);
            continue;
        };
        let Some(y) = mat.yield_strain else {
            out.push(rest);
            continue;
        };
        if !(y > 0.0 && mat.rest0 > 0.0) {
            out.push(rest);
            continue;
        }
        let d = pos[bm.b] - pos[bm.a];
        let len = d.length();
        if !len.is_finite() {
            return Err(format!("beam {bi} length is not finite in plasticity"));
        }
        if len <= 1.0e-12 {
            out.push(rest);
            continue;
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
            out.push(rest);
            continue;
        };
        if !new_rest.is_finite() {
            return Err(format!("beam {bi} plastic rest length became non-finite"));
        }
        out.push(new_rest.max(1.0e-6));
    }
    Ok(out)
}
