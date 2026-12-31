//! A node-beam step in which crushed beams keep pushing with the same force.
//!
//! Beam forces are explicit, with each beam's own stiffness and yield. Compression uses the same
//! constant-force rule as `Sim::apply_yield`: `rest' = length + yield * rest0`, so
//! `k * (length - rest') = -k * yield * rest0` for as long as the beam is flowing. A rest of
//! `length / (1 - yield)` would let the force fall as the beam shortens, and a finer step would make the
//! contact spike worse. Once a beam is shorter than about one yield length, that rest would make the
//! shared strain check read more than 0.5, so the rest is held there and only that last bit of crush
//! leaves the plateau.
//!
//! Then each node moves by itself: it falls, and planes stop it with Coulomb friction. A node that would
//! get through a plane in this step is slowed so that it just reaches it. Where it touches several, all
//! have to agree, so they are solved in turns, each with what it has pushed so far.
//!
//! The beam kick is explicit, so `Sim` keeps the Gershgorin step limit. The symplectic Euler solver
//! remains the default, so the cube CSV stays byte-identical.

use crash_sim_core::solver::{Solver, State};
use crash_sim_core::vec3::Vec3;
use crash_sim_core::{Beam, Plane, YIELD_EPS};

/// Coulomb coefficient for node contact with a rigid plane. Dry steel on concrete is about 0.5.
/// Nothing bounces: the structure's elastic unloading is the rebound.
const FRICTION: f64 = 0.5;
/// How often the planes that a node touches take turns.
const TURNS: usize = 8;

/// Heavier than this a node cannot be, in kilograms.
const MOST_MASS: f64 = 1e30;

#[derive(Clone, Copy)]
struct BeamMat {
    a: usize,
    b: usize,
    yield_strain: Option<f64>,
    /// Rest length when the body was built. The compressive plateau force is `k * yield * rest0`.
    rest0: f64,
}

#[derive(Default)]
pub struct PlateauSolver {
    /// With normals one long.
    planes: Vec<Plane>,
    mats: Vec<BeamMat>,
    rests: Vec<f64>,
    /// Beams as the step saw them, so plastic rests can be recomputed after the wheel
    /// correction moves nodes.
    pending: Vec<Beam>,
    substep: u64,
    error: Option<String>,
    vel_scratch: Vec<Vec3>,
    pos_scratch: Vec<Vec3>,
}

fn vec3_finite(v: Vec3) -> bool {
    v.x.is_finite() && v.y.is_finite() && v.z.is_finite()
}

/// The speed that planes leave a node with, so that it is outside of all of them after `h` seconds.
fn stopped(pos: Vec3, mut vel: Vec3, planes: &[Plane], h: f64) -> Vec3 {
    let gap = |p: &Plane| p.distance(pos).max(0.0);
    let meets = |vel: Vec3, p: &Plane| gap(p) + vel.dot(p.normal) * h < 0.0;
    if !planes.iter().any(|p| meets(vel, p)) {
        return vel;
    }
    // What each has changed its speed by, along the normal and across.
    let mut pushed = vec![(0.0_f64, Vec3::ZERO); planes.len()];
    let turns = if planes.len() > 1 { TURNS } else { 1 };
    for _ in 0..turns {
        for (plane, (push, drag)) in planes.iter().zip(&mut pushed) {
            let n = plane.normal;
            let more = (*push - gap(plane) / h - vel.dot(n)).max(0.0);
            vel += n * (more - *push);
            *push = more;
            let across = vel - n * vel.dot(n);
            let wanted = *drag - across;
            let most = FRICTION * *push;
            let length = wanted.length();
            let held = if length > most {
                wanted * (most / length)
            } else {
                wanted
            };
            vel += held - *drag;
            *drag = held;
        }
    }
    vel
}

impl PlateauSolver {
    fn fail(&mut self, msg: String) {
        if self.error.is_none() {
            self.error = Some(format!("plateau solver {msg}"));
        }
    }

    /// Where the nodes are after the step and how fast, or why there is no answer.
    fn advance(&mut self, state: &State<'_>, h: f64) -> Result<(), String> {
        let (pos, vel, mass) = (&*state.pos, &*state.vel, state.mass);
        if pos.len() != vel.len() || pos.len() != mass.len() {
            return Err(format!(
                "state length mismatch (pos={}, vel={}, mass={})",
                pos.len(),
                vel.len(),
                mass.len()
            ));
        }
        if !h.is_finite() || h <= 0.0 {
            return Err(format!("invalid step h = {h}"));
        }
        if !state.gravity.is_finite() {
            return Err(format!("non-finite gravity = {}", state.gravity));
        }
        if let Some(i) = (0..pos.len()).find(|&i| !(vec3_finite(pos[i]) && vec3_finite(vel[i]))) {
            return Err(format!("non-finite state at node {i}"));
        }
        if let Some(i) = mass.iter().position(|&m| !(m > 0.0 && m <= MOST_MASS)) {
            return Err(format!("invalid mass = {} at node {i}", mass[i]));
        }
        for (i, plane) in self.planes.iter().enumerate() {
            if !vec3_finite(plane.normal) || !vec3_finite(plane.point) {
                return Err(format!("plane {i} has no direction or place"));
            }
        }
        let (nv, np) = (&mut self.vel_scratch, &mut self.pos_scratch);
        nv.clear();
        nv.extend_from_slice(vel);
        np.clear();
        np.extend_from_slice(pos);
        // Beam law first, at the rest length from before this step. Gravity and contact come after.
        // Plastic flow is applied to the lengths that come out, so the break check in `Sim` still sees
        // the pre-flow rest.
        apply_beam_forces(pos, nv, state.beams, mass, h)?;
        for (i, (p, v)) in np.iter_mut().zip(nv.iter_mut()).enumerate() {
            v.y -= state.gravity * h;
            *v = stopped(*p, *v, &self.planes, h);
            *p += *v * h;
            if !(vec3_finite(*p) && vec3_finite(*v)) {
                return Err(format!("produced non-finite state at node {i}"));
            }
        }
        Ok(())
    }
}

impl Solver for PlateauSolver {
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
        self.planes.clear();
        self.planes.extend(planes.iter().map(|p| Plane {
            normal: p.normal * (1.0 / p.normal.length()),
            ..*p
        }));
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
        let nodes = state.pos.len();
        if [extra.len(), state.mass.len(), state.vel.len()] != [nodes; 3] {
            self.fail(format!(
                "state length mismatch (pos={nodes}, vel={}, mass={}, extra={})",
                state.vel.len(),
                state.mass.len(),
                extra.len()
            ));
            return;
        }
        let kick = |i: usize| state.vel[i] + extra[i] * (h / state.mass[i]);
        let mut kicked: Vec<Vec3> = (0..nodes).map(kick).collect();
        if let Some(i) = kicked.iter().position(|&v| !vec3_finite(v)) {
            self.fail(format!("invalid mass, velocity or extra force at node {i}"));
            return;
        }
        let step_state = State {
            vel: &mut kicked,
            ..state
        };
        self.step(step_state, h);
        if self.error.is_none() {
            state.vel.copy_from_slice(&kicked);
        }
    }

    fn step(&mut self, state: State<'_>, h: f64) {
        self.substep += 1;
        if self.error.is_some() {
            return;
        }
        self.pending.clear();
        if let Err(why) = self.advance(&state, h) {
            self.fail(format!("{why} at substep {}", self.substep));
            return;
        }
        self.pending.extend_from_slice(state.beams);
        state.pos.copy_from_slice(&self.pos_scratch);
        state.vel.copy_from_slice(&self.vel_scratch);
    }

    fn finish_contacts(&mut self, pos: &mut [Vec3], vel: &mut [Vec3], _mass: &[f64], _h: f64) {
        if self.error.is_some() {
            return;
        }
        // The wheel-axis correction runs after the contacts of the step and can leave a mount
        // node inside a plane. Project it back out and drop the inward speed. Restitution
        // stays 0, matching the barrier contact inside the step.
        for i in 0..pos.len() {
            if !vec3_finite(pos[i]) || !vec3_finite(vel[i]) {
                self.fail(format!(
                    "non-finite state before contact projection at node {i}"
                ));
                return;
            }
            for pl in &self.planes {
                let d = pl.distance(pos[i]);
                if !d.is_finite() {
                    self.fail(format!("non-finite plane distance at node {i}"));
                    return;
                }
                if d >= 0.0 {
                    continue;
                }
                pos[i] += pl.normal * (-d);
                let vn = vel[i].dot(pl.normal);
                if vn < 0.0 {
                    let vt = vel[i] - pl.normal * vn;
                    let remove = (-vn) * FRICTION;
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
                Err(msg) => self.fail(format!("plastic_rests failed: {msg}")),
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
