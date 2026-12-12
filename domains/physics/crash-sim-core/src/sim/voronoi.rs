//! Opt-in Voronoi debris on top of the fracture layer (`crash-sim-core`).
//!
//! Geometry partitioning (`voronoi_solid`) is pure-Rust std. Stepping of rigid debris chunks
//! delegates through [`DebrisWorldFactory`] so `crash-sim-core` stays decoupled from Rapier,
//! while still providing a deterministic point-mass rigid-body fallback when no external backend
//! factory is installed.

use super::voronoi_solid;
use super::Sim;
use crate::collide::Plane;
use crate::model::{Body, MAX_VORONOI_SEEDS};
use crate::vec3::Vec3;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DebrisChunk {
    pub position: Vec3,
    pub velocity: Vec3,
    pub mass: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DebrisFragment {
    pub center: Vec3,
    pub mass: f64,
    pub volume: f64,
    pub inertia: [f64; 6],
}

pub trait DebrisWorld: Send {
    fn box_clone(&self) -> Box<dyn DebrisWorld>;
    fn step(&mut self, h: f64, gravity: f64) -> Result<(), String>;
    fn chunks(&self, masses: &[f64]) -> Vec<DebrisChunk>;
}

pub struct VoronoiCellInput<'a> {
    pub vertices: &'a [Vec3],
    pub center: Vec3,
    pub volume: f64,
    pub inertia: [f64; 6],
}

pub type DebrisWorldFactory = fn(
    cells: &[VoronoiCellInput<'_>],
    masses: &[f64],
    com_v: Vec3,
    planes: &[Plane],
    gravity: f64,
    h: f64,
) -> Result<Box<dyn DebrisWorld>, String>;

/// Pure-std deterministic point-mass debris fallback (used when no Rapier backend is plugged in).
#[derive(Clone)]
struct FallbackDebrisWorld {
    pos: Vec<Vec3>,
    vel: Vec<Vec3>,
    planes: Vec<Plane>,
}

impl DebrisWorld for FallbackDebrisWorld {
    fn box_clone(&self) -> Box<dyn DebrisWorld> {
        Box::new(self.clone())
    }

    fn step(&mut self, h: f64, gravity: f64) -> Result<(), String> {
        for (p, v) in self.pos.iter_mut().zip(&mut self.vel) {
            v.y -= gravity * h;
            *p += *v * h;
            for pl in &self.planes {
                let d = (*p - pl.point).dot(pl.normal);
                if d < 0.0 {
                    *p += pl.normal * (-d);
                    let vn = v.dot(pl.normal);
                    if vn < 0.0 {
                        *v -= pl.normal * vn;
                    }
                    let vt = *v - pl.normal * v.dot(pl.normal);
                    *v -= vt * (0.5_f64).min(1.0);
                }
            }
            if !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite()) {
                return Err("a debris chunk position is not finite".into());
            }
        }
        Ok(())
    }

    fn chunks(&self, masses: &[f64]) -> Vec<DebrisChunk> {
        self.pos
            .iter()
            .zip(&self.vel)
            .zip(masses)
            .map(|((&position, &velocity), &mass)| DebrisChunk {
                position,
                velocity,
                mass,
            })
            .collect()
    }
}

fn fallback_factory(
    cells: &[VoronoiCellInput<'_>],
    _masses: &[f64],
    com_v: Vec3,
    planes: &[Plane],
    gravity: f64,
    h: f64,
) -> Result<Box<dyn DebrisWorld>, String> {
    let mut world = FallbackDebrisWorld {
        pos: cells.iter().map(|c| c.center).collect(),
        vel: vec![com_v; cells.len()],
        planes: planes.to_vec(),
    };
    world.step(h, gravity)?;
    Ok(Box::new(world))
}

pub(crate) enum State {
    Waiting { nodes: Vec<usize>, seeds: u32 },
    Live(Box<Debris>),
    Failed(String),
}

impl Clone for State {
    fn clone(&self) -> Self {
        match self {
            Self::Waiting { nodes, seeds } => Self::Waiting {
                nodes: nodes.clone(),
                seeds: *seeds,
            },
            Self::Live(d) => Self::Live(Box::new((**d).clone())),
            Self::Failed(s) => Self::Failed(s.clone()),
        }
    }
}

pub(crate) struct Debris {
    world: Box<dyn DebrisWorld>,
    masses: Vec<f64>,
    fragments: Vec<DebrisFragment>,
    nodes: Vec<usize>,
    frozen: Vec<Vec3>,
    chunks: u32,
    mass: f64,
    t: f64,
}

impl Clone for Debris {
    fn clone(&self) -> Self {
        Self {
            world: self.world.box_clone(),
            masses: self.masses.clone(),
            fragments: self.fragments.clone(),
            nodes: self.nodes.clone(),
            frozen: self.frozen.clone(),
            chunks: self.chunks,
            mass: self.mass,
            t: self.t,
        }
    }
}

pub(crate) fn prepare(body: &Body) -> Result<Option<State>, String> {
    let Some(spec) = &body.voronoi else {
        return Ok(None);
    };
    if !(3..=MAX_VORONOI_SEEDS).contains(&spec.seeds) {
        return Err(format!(
            "voronoi seeds {} must be from 3 to {}",
            spec.seeds, MAX_VORONOI_SEEDS
        ));
    }
    let group = body
        .groups
        .iter()
        .find(|g| g.name == spec.group)
        .ok_or_else(|| format!("voronoi names unknown group `{}`", spec.group))?;
    let mut nodes = Vec::with_capacity(group.nodes.len());
    for id in &group.nodes {
        let Some(i) = body.node_index(*id) else {
            return Err(format!(
                "voronoi group `{}` names missing node {id}",
                spec.group
            ));
        };
        nodes.push(i);
    }
    Ok(Some(State::Waiting {
        nodes,
        seeds: spec.seeds,
    }))
}

pub(crate) fn failure(sim: &Sim) -> Option<String> {
    match &sim.voronoi {
        Some(State::Failed(msg)) => Some(msg.clone()),
        _ => None,
    }
}

pub(crate) fn after_passes(sim: &mut Sim, substep: u32, h: f64) {
    let phase = match &sim.voronoi {
        Some(State::Live(_)) => 1,
        Some(State::Waiting { .. }) => 2,
        _ => 0,
    };
    if phase == 0 {
        return;
    }
    if phase == 1 {
        hold_nodes(sim);
        step_live(sim, h);
        return;
    }
    let t = sim.step as f64 * sim.cfg.dt + substep as f64 * h;
    let (nodes, seeds) = match &sim.voronoi {
        Some(State::Waiting { nodes, seeds }) => (nodes.clone(), *seeds),
        _ => return,
    };
    if !beam_failed(sim, t, &nodes) {
        return;
    }
    match shatter(sim, &nodes, seeds, t, h) {
        Ok(debris) => {
            freeze(sim, &debris.nodes, &debris.frozen);
            sim.voronoi = Some(State::Live(Box::new(debris)));
        }
        Err(msg) => sim.voronoi = Some(State::Failed(msg)),
    }
}

impl Sim {
    pub fn debris_chunks(&self) -> Vec<DebrisChunk> {
        let Some(State::Live(debris)) = &self.voronoi else {
            return Vec::new();
        };
        debris.world.chunks(&debris.masses)
    }

    pub fn debris_fragments(&self) -> Vec<DebrisFragment> {
        match &self.voronoi {
            Some(State::Live(debris)) => debris.fragments.clone(),
            _ => Vec::new(),
        }
    }

    pub fn shatter(&self) -> Option<(f64, u32, f64)> {
        match &self.voronoi {
            Some(State::Live(d)) => Some((d.t, d.chunks, d.mass)),
            _ => None,
        }
    }
}

fn beam_failed(sim: &Sim, t: f64, nodes: &[usize]) -> bool {
    let inside = |beam: usize| {
        sim.beams
            .get(beam)
            .is_some_and(|b| nodes.contains(&b.a) && nodes.contains(&b.b))
    };
    sim.breaks.iter().any(|b| b.t == t && inside(b.beam))
        || sim.fractures.iter().any(|f| {
            f.t == t
                && matches!(
                    f.kind,
                    super::FractureKind::Force | super::FractureKind::Cut
                )
                && inside(f.index)
        })
}

fn hold_nodes(sim: &mut Sim) {
    let pairs = match &sim.voronoi {
        Some(State::Live(debris)) => debris
            .nodes
            .iter()
            .copied()
            .zip(debris.frozen.iter().copied())
            .collect::<Vec<_>>(),
        _ => return,
    };
    for (i, p) in pairs {
        sim.pos[i] = p;
        sim.vel[i] = Vec3::ZERO;
    }
}

fn step_live(sim: &mut Sim, h: f64) {
    let gravity = sim.cfg.gravity;
    let err = match sim.voronoi.as_mut() {
        Some(State::Live(debris)) => debris.world.step(h, gravity).err(),
        _ => return,
    };
    if let Some(msg) = err {
        sim.voronoi = Some(State::Failed(msg));
    }
}

fn freeze(sim: &mut Sim, nodes: &[usize], frozen: &[Vec3]) {
    for (&i, p) in nodes.iter().zip(frozen) {
        sim.pos[i] = *p;
        sim.vel[i] = Vec3::ZERO;
    }
    for (i, beam) in sim.beams.iter().enumerate() {
        if nodes.contains(&beam.a) || nodes.contains(&beam.b) {
            sim.broken[i] = true;
        }
    }
    for weld in &mut sim.welds {
        if nodes.contains(&weld.a) || nodes.contains(&weld.b) {
            weld.torn = true;
        }
    }
}

fn shatter(sim: &Sim, nodes: &[usize], seeds: u32, t: f64, h: f64) -> Result<Debris, String> {
    let points: Vec<Vec3> = nodes.iter().map(|&i| sim.pos[i]).collect();
    let cells = voronoi_solid::partition(&points, seeds)?;
    if cells.len() != seeds as usize {
        return Err(format!(
            "Voronoi built {} cells for {seeds} seeds",
            cells.len()
        ));
    }
    let group_mass: f64 = nodes.iter().map(|&i| sim.mass[i]).sum();
    if !(group_mass.is_finite() && group_mass > 0.0) {
        return Err("the Voronoi group has no mass".into());
    }
    let mut momentum = Vec3::ZERO;
    for &i in nodes {
        momentum += sim.vel[i] * sim.mass[i];
    }
    let com_v = momentum * (1.0 / group_mass);
    let vol_sum: f64 = cells.iter().map(|c| c.volume).sum();
    if !(vol_sum.is_finite() && vol_sum > 0.0) {
        return Err("the Voronoi group has no volume".into());
    }
    let mut masses = Vec::with_capacity(cells.len());
    let mut assigned = 0.0;
    for cell in &cells {
        let mass = group_mass * (cell.volume / vol_sum);
        assigned += mass;
        masses.push(mass);
    }
    let drift = group_mass - assigned;
    let largest = masses
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map(|(i, _)| i)
        .unwrap_or(0);
    masses[largest] += drift;
    if masses.iter().any(|m| !(m.is_finite() && *m > 0.0)) {
        return Err("a Voronoi cell clipped to nothing".into());
    }

    let cell_inputs: Vec<VoronoiCellInput<'_>> = cells
        .iter()
        .map(|c| VoronoiCellInput {
            vertices: &c.vertices,
            center: c.center,
            volume: c.volume,
            inertia: c.inertia,
        })
        .collect();
    let fragments: Vec<DebrisFragment> = cells
        .iter()
        .zip(&masses)
        .map(|(cell, &mass)| {
            let density = mass / cell.volume;
            DebrisFragment {
                center: cell.center,
                mass,
                volume: cell.volume,
                inertia: [
                    cell.inertia[0] * density,
                    cell.inertia[1] * density,
                    cell.inertia[2] * density,
                    cell.inertia[3] * density,
                    cell.inertia[4] * density,
                    cell.inertia[5] * density,
                ],
            }
        })
        .collect();

    let factory = sim.voronoi_factory.unwrap_or(fallback_factory);
    let world = factory(&cell_inputs, &masses, com_v, &sim.planes, sim.cfg.gravity, h)?;
    Ok(Debris {
        world,
        masses,
        fragments,
        nodes: nodes.to_vec(),
        frozen: points,
        chunks: seeds,
        mass: group_mass,
        t,
    })
}
