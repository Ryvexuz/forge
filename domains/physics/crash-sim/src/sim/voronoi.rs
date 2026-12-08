//! Opt-in Voronoi debris on top of the fracture layer.
//!
//! A body with no `voronoi` line never enters this module. When one does, the first
//! strain break, force fracture, or cut of a beam inside that group partitions the
//! convex hull of that group's nodes into 3D Voronoi cells and hands the chunks to
//! Rapier rigid bodies (Apache-2.0). The group's nodes are then held where they were.
//! See docs/physics/voronoi.md.

use super::voronoi_solid;
use super::Sim;
use crate::format::Body;
use crate::vec3::Vec3;
use rapier3d::prelude::*;

/// One rigid chunk, read back from the debris world.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DebrisChunk {
    pub position: Vec3,
    pub velocity: Vec3,
    pub mass: f64,
}

/// Mass properties of one cell at the shatter, in f64. `center` is the volume
/// centroid then, not the chunk's later pose. `inertia` is about that centroid
/// in world axes: Ixx, Iyy, Izz, Ixy, Ixz, Iyz.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DebrisFragment {
    pub center: Vec3,
    pub mass: f64,
    pub volume: f64,
    pub inertia: [f64; 6],
}

#[derive(Clone)]
pub(super) enum State {
    Waiting { nodes: Vec<usize>, seeds: u32 },
    Live(Box<Debris>),
    Failed(String),
}

pub(super) struct Debris {
    world: PhysicsWorld,
    handles: Vec<RigidBodyHandle>,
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
            world: clone_world(&self.world),
            handles: self.handles.clone(),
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

/// The pipelines are scratch rebuilt on every step. The sets they step are the
/// snapshot a refused substep has to put back.
fn clone_world(world: &PhysicsWorld) -> PhysicsWorld {
    PhysicsWorld {
        gravity: world.gravity,
        integration_parameters: world.integration_parameters,
        physics_pipeline: PhysicsPipeline::new(),
        collision_pipeline: CollisionPipeline::new(),
        islands: world.islands.clone(),
        broad_phase: world.broad_phase.clone(),
        narrow_phase: world.narrow_phase.clone(),
        bodies: world.bodies.clone(),
        colliders: world.colliders.clone(),
        // This world never inserts a joint. A fresh empty set is that state.
        impulse_joints: ImpulseJointSet::new(),
        multibody_joints: world.multibody_joints.clone(),
        soft_bodies: world.soft_bodies.clone(),
        ccd_solver: world.ccd_solver.clone(),
    }
}

pub(super) fn prepare(body: &Body) -> Result<Option<State>, String> {
    let Some(spec) = &body.voronoi else {
        return Ok(None);
    };
    if !(3..=crate::format::MAX_VORONOI_SEEDS).contains(&spec.seeds) {
        return Err(format!(
            "voronoi seeds {} must be from 3 to {}",
            spec.seeds,
            crate::format::MAX_VORONOI_SEEDS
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

pub(super) fn failure(sim: &Sim) -> Option<String> {
    match &sim.voronoi {
        Some(State::Failed(msg)) => Some(msg.clone()),
        _ => None,
    }
}

pub(super) fn after_passes(sim: &mut Sim, substep: u32, h: f64) {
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
    /// Rigid chunks from an opt-in shatter. Empty until that shatter, and empty when the
    /// body has no `voronoi` line.
    pub fn debris_chunks(&self) -> Vec<DebrisChunk> {
        let Some(State::Live(debris)) = &self.voronoi else {
            return Vec::new();
        };
        debris
            .handles
            .iter()
            .zip(&debris.masses)
            .map(|(handle, &mass)| {
                let body = &debris.world.bodies[*handle];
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

    /// Cell mass properties from the shatter, empty until it has fired.
    pub fn debris_fragments(&self) -> Vec<DebrisFragment> {
        match &self.voronoi {
            Some(State::Live(debris)) => debris.fragments.clone(),
            _ => Vec::new(),
        }
    }

    /// The shatter, if it has happened: time, chunk count, and the f64 mass handed over.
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
    let bad = match sim.voronoi.as_mut() {
        Some(State::Live(debris)) => {
            debris.world.integration_parameters.dt = h as f32;
            debris.world.gravity = Vector::new(0.0, -(sim.cfg.gravity as f32), 0.0);
            debris.world.step();
            debris.handles.iter().any(|handle| {
                let p = debris.world.bodies[*handle].translation();
                !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite())
            })
        }
        _ => return,
    };
    if bad {
        sim.voronoi = Some(State::Failed(
            "a debris chunk position is not finite".into(),
        ));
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
    // A weld into the group would keep pulling after the nodes are pinned.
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

    let mut world = PhysicsWorld::new();
    world.integration_parameters.dt = h as f32;
    world.gravity = Vector::new(0.0, -(sim.cfg.gravity as f32), 0.0);
    for pl in &sim.planes {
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
    let mut fragments = Vec::with_capacity(cells.len());
    for (cell, &mass) in cells.iter().zip(&masses) {
        let density = mass / cell.volume;
        let mut local = Vec::with_capacity(cell.vertices.len());
        for p in &cell.vertices {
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
        let (handle, _) = world.insert(body, collider);
        handles.push(handle);
        fragments.push(DebrisFragment {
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
        });
    }
    world.step();
    Ok(Debris {
        world,
        handles,
        masses,
        fragments,
        nodes: nodes.to_vec(),
        frozen: points,
        chunks: seeds,
        mass: group_mass,
        t,
    })
}

#[cfg(test)]
mod checkpoint_test {
    use super::*;
    use crate::format::parse;
    use crate::Config;

    fn wall() -> String {
        "bsn 4\n\
material m stiffness 100 damping 0 fail_force 20\n\
node 0 0 1 0 mass 1\n\
node 1 0.05 1 0 mass 1\n\
node 2 0 1.4 0 mass 1\n\
node 3 0.05 1.4 0 mass 1\n\
node 4 0 1 0.4 mass 1\n\
node 5 0.05 1 0.4 mass 1\n\
node 6 0 1.4 0.4 mass 1\n\
node 7 0.05 1.4 0.4 mass 1\n\
beam 0 1 m\n\
beam 0 2 m\n\
beam 0 4 m\n\
beam 1 3 m\n\
beam 1 5 m\n\
beam 2 3 m\n\
beam 2 6 m\n\
beam 3 7 m\n\
beam 4 5 m\n\
beam 4 6 m\n\
beam 5 7 m\n\
beam 6 7 m\n\
group wall 0 1 2 3 4 5 6 7\n\
voronoi wall seeds 4\n"
            .to_string()
    }

    fn stretched() -> Sim {
        let mut sim = Sim::from_body(
            Config {
                duration: 1.0,
                dt: 0.01,
                substeps: 1,
                gravity: 9.81,
                tilt: false,
                drop_height: 0.0,
                ..Config::default()
            },
            &parse(&wall()).unwrap(),
        )
        .unwrap();
        sim.pos[2].y = 1.8;
        sim
    }

    fn bits(v: Vec3) -> [u64; 3] {
        [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]
    }

    fn same_chunks(a: &[DebrisChunk], b: &[DebrisChunk]) {
        assert_eq!(a.len(), b.len());
        for (c, d) in a.iter().zip(b) {
            assert_eq!(bits(c.position), bits(d.position));
            assert_eq!(bits(c.velocity), bits(d.velocity));
            assert_eq!(c.mass.to_bits(), d.mass.to_bits());
        }
    }

    #[test]
    fn a_restored_substep_matches_one_that_was_not_discarded() {
        let mut discarded = stretched();
        let mut once = stretched();
        let h = discarded.cfg.dt;
        let saved = discarded.dynamics_checkpoint();
        discarded.substep(1, h);
        assert_eq!(discarded.shatter(), Some((0.01, 4, 8.0)));
        assert_ne!(discarded.pos[2].y.to_bits(), 1.8f64.to_bits());
        discarded.restore_dynamics(&saved);
        assert!(discarded.shatter().is_none());
        assert_eq!(discarded.pos[2].y.to_bits(), 1.8f64.to_bits());
        assert_eq!(discarded.broken, once.broken);
        discarded.substep(1, h);
        once.substep(1, h);
        for i in 0..discarded.pos.len() {
            assert_eq!(bits(discarded.pos[i]), bits(once.pos[i]), "node {i}");
            assert_eq!(bits(discarded.vel[i]), bits(once.vel[i]), "node {i}");
        }
        assert_eq!(discarded.shatter(), once.shatter());
        assert_eq!(discarded.broken, once.broken);
        same_chunks(&discarded.debris_chunks(), &once.debris_chunks());

        let saved = discarded.dynamics_checkpoint();
        let before = discarded.debris_chunks();
        discarded.substep(1, h);
        discarded.restore_dynamics(&saved);
        same_chunks(&discarded.debris_chunks(), &before);
        discarded.substep(1, h);
        once.substep(1, h);
        same_chunks(&discarded.debris_chunks(), &once.debris_chunks());
        for i in 0..discarded.pos.len() {
            assert_eq!(bits(discarded.pos[i]), bits(once.pos[i]), "node {i}");
        }
    }
}
