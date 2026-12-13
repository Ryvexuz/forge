//! Transactional debris registration, momentum conservation, and canonical byte serialization.

use std::collections::BTreeMap;
use std::fmt;

use crate::config::DestructionConfig;
use crate::voronoi::{ConvexCell, Vec3};

#[derive(Debug, Clone, PartialEq)]
pub struct RigidChunkBody {
    pub id: u64,
    pub seed_id: u32,
    pub mass: f64,
    pub volume: f64,
    pub pos: Vec3,
    pub vel: Vec3,
    pub euler: Vec3,
    pub ang_vel: Vec3,
    pub inertia_sym: [f64; 6],
    pub local_vertices: Vec<Vec3>,
    pub half_extents: Vec3,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WeldJoint {
    pub id: u64,
    pub body_a: u64,
    pub body_b: u64,
    pub force_threshold: f64,
    pub torque_threshold: f64,
    pub broken: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RigidWorldState {
    pub tick: u64,
    pub next_id: u64,
    pub bodies: BTreeMap<u64, RigidChunkBody>,
    pub joints: BTreeMap<u64, WeldJoint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffError {
    MissingParent(u64),
    EmptyCells,
    InvalidChunkState(u32),
    InvalidPartition,
    CapacityExceeded,
}

impl fmt::Display for HandoffError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingParent(id) => write!(f, "missing parent body {id}"),
            Self::EmptyCells => write!(f, "cannot hand off zero cells"),
            Self::InvalidChunkState(seed) => write!(f, "invalid chunk geometry or state for seed {seed}"),
            Self::InvalidPartition => write!(f, "fragment mass properties differ from parent"),
            Self::CapacityExceeded => write!(f, "chunk vertex/joint capacity exceeded"),
        }
    }
}

impl std::error::Error for HandoffError {}

impl Default for RigidWorldState {
    fn default() -> Self {
        Self::new()
    }
}

impl RigidWorldState {
    #[must_use]
    pub fn new() -> Self {
        Self {
            tick: 0,
            next_id: 1,
            bodies: BTreeMap::new(),
            joints: BTreeMap::new(),
        }
    }

    fn checked_body_id(&self, id: u64) -> Result<u64, HandoffError> {
        if id == 0 || self.bodies.contains_key(&id) || self.joints.contains_key(&id) {
            return Err(HandoffError::CapacityExceeded);
        }
        id.checked_add(1).ok_or(HandoffError::CapacityExceeded)
    }

    pub fn spawn_box_body(
        &mut self,
        box_min: Vec3,
        box_max: Vec3,
        vel: Vec3,
        ang_vel: Vec3,
        density: f64,
    ) -> Result<u64, HandoffError> {
        let ext = box_max - box_min;
        if !ext.is_finite() || ext.x <= 0.0 || ext.y <= 0.0 || ext.z <= 0.0 || !vel.is_finite() || !ang_vel.is_finite() {
            return Err(HandoffError::InvalidChunkState(0));
        }
        let vol = ext.x * ext.y * ext.z;
        let mass = vol * density;
        let com = (box_min + box_max) * 0.5;
        let hx = ext.x * 0.5;
        let hy = ext.y * 0.5;
        let hz = ext.z * 0.5;
        let local_vertices = vec![
            Vec3::new(-hx, -hy, -hz),
            Vec3::new(hx, -hy, -hz),
            Vec3::new(hx, hy, -hz),
            Vec3::new(-hx, hy, -hz),
            Vec3::new(-hx, -hy, hz),
            Vec3::new(hx, -hy, hz),
            Vec3::new(hx, hy, hz),
            Vec3::new(-hx, hy, hz),
        ];
        let ixx = mass * (ext.y * ext.y + ext.z * ext.z) / 12.0;
        let iyy = mass * (ext.x * ext.x + ext.z * ext.z) / 12.0;
        let izz = mass * (ext.x * ext.x + ext.y * ext.y) / 12.0;
        if !com.is_finite()
            || [density, vol, mass, ixx, iyy, izz].iter().any(|x| !x.is_finite() || *x <= 0.0)
        {
            return Err(HandoffError::InvalidChunkState(0));
        }
        let id = self.next_id;
        self.next_id = self.checked_body_id(id)?;
        self.bodies.insert(
            id,
            RigidChunkBody {
                id,
                seed_id: 0,
                mass,
                volume: vol,
                pos: com,
                vel,
                euler: Vec3::ZERO,
                ang_vel,
                inertia_sym: [ixx, iyy, izz, 0.0, 0.0, 0.0],
                local_vertices,
                half_extents: Vec3::new(hx, hy, hz),
            },
        );
        Ok(id)
    }

    /// Computes total `(linear_momentum, angular_momentum_about_origin)` across all bodies.
    #[must_use]
    pub fn total_momentum(&self) -> (Vec3, Vec3) {
        let mut lin = Vec3::ZERO;
        let mut ang = Vec3::ZERO;
        for b in self.bodies.values() {
            lin = lin + b.vel * b.mass;
            let [ixx, iyy, izz, ixy, ixz, iyz] = b.inertia_sym;
            let l_spin = Vec3::new(
                ixx * b.ang_vel.x + ixy * b.ang_vel.y + ixz * b.ang_vel.z,
                ixy * b.ang_vel.x + iyy * b.ang_vel.y + iyz * b.ang_vel.z,
                ixz * b.ang_vel.x + iyz * b.ang_vel.y + izz * b.ang_vel.z,
            );
            ang = ang + b.pos.cross(b.vel * b.mass) + l_spin;
        }
        (lin, ang)
    }

    #[must_use]
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 + self.bodies.len() * 128 + self.joints.len() * 48);
        out.extend_from_slice(&self.tick.to_le_bytes());
        out.extend_from_slice(&self.next_id.to_le_bytes());
        out.extend_from_slice(&(self.bodies.len() as u64).to_le_bytes());
        let norm = |v: f64| -> u64 { if v == 0.0 { 0.0_f64.to_bits() } else { v.to_bits() } };
        for b in self.bodies.values() {
            out.extend_from_slice(&b.id.to_le_bytes());
            out.extend_from_slice(&b.seed_id.to_le_bytes());
            out.extend_from_slice(&norm(b.mass).to_le_bytes());
            out.extend_from_slice(&norm(b.volume).to_le_bytes());
            for vec in [b.pos, b.vel, b.euler, b.ang_vel] {
                out.extend_from_slice(&norm(vec.x).to_le_bytes());
                out.extend_from_slice(&norm(vec.y).to_le_bytes());
                out.extend_from_slice(&norm(vec.z).to_le_bytes());
            }
            for s in b.inertia_sym {
                out.extend_from_slice(&norm(s).to_le_bytes());
            }
        }
        out.extend_from_slice(&(self.joints.len() as u64).to_le_bytes());
        for j in self.joints.values() {
            out.extend_from_slice(&j.id.to_le_bytes());
            out.extend_from_slice(&j.body_a.to_le_bytes());
            out.extend_from_slice(&j.body_b.to_le_bytes());
            out.push(u8::from(j.broken));
        }
        out
    }
}

/// Check mass properties in the parent's frame even when it is stationary.
/// Zero velocity alone would hide missing mass and incorrect inertia.
fn validate_partition(
    parent: &RigidChunkBody,
    cells: &[ConvexCell],
    cfg: &DestructionConfig,
) -> Result<(), HandoffError> {
    let mut seen = vec![false; cells.len()];
    let mut volume = 0.0;
    let mut mass = 0.0;
    let mut first_moment = Vec3::ZERO;
    let mut inertia = [0.0; 6];
    let tol = cfg.reference_error.min(cfg.momentum_error);
    for c in cells {
        let invalid = HandoffError::InvalidChunkState(c.seed_id);
        let Some(used) = seen.get_mut(c.seed_id as usize) else {
            return Err(invalid);
        };
        if *used
            || c.vertices.len() < 4
            || c.faces.len() < 4
            || c.faces.iter().any(|f| {
                !f.normal.is_finite()
                    || f.indices.len() < 3
                    || f.indices.iter().any(|&i| i >= c.vertices.len())
            })
        {
            return Err(invalid);
        }
        *used = true;
        let mut half = Vec3::ZERO;
        for vertex in &c.vertices {
            let v = *vertex - c.com;
            if !v.is_finite() {
                return Err(invalid);
            }
            half.x = half.x.max(v.x.abs());
            half.y = half.y.max(v.y.abs());
            half.z = half.z.max(v.z.abs());
        }
        if half != c.half_extents_local || half.x <= 0.0 || half.y <= 0.0 || half.z <= 0.0 {
            return Err(invalid);
        }
        let expected_mass = c.volume * (parent.mass / parent.volume);
        if !expected_mass.is_finite() || (c.mass - expected_mass).abs() > tol * expected_mass {
            return Err(invalid);
        }
        volume += c.volume;
        mass += c.mass;
        let r = c.com - parent.pos;
        first_moment = first_moment + r * c.mass;
        // Parallel-axis theorem for all six independent tensor entries.
        let shift = [
            r.y * r.y + r.z * r.z,
            r.x * r.x + r.z * r.z,
            r.x * r.x + r.y * r.y,
            -r.x * r.y,
            -r.x * r.z,
            -r.y * r.z,
        ];
        for k in 0..6 {
            inertia[k] += c.inertia_sym[k] + c.mass * shift[k];
        }
    }
    let moment_limit = tol * parent.mass * parent.half_extents.length();
    let inertia_limit = tol * parent.inertia_sym[..3].iter().copied().fold(0.0, f64::max);
    if !((volume - parent.volume).abs() <= tol * parent.volume
        && (mass - parent.mass).abs() <= tol * parent.mass
        && first_moment.length() <= moment_limit
        && inertia
            .iter()
            .zip(parent.inertia_sym)
            .all(|(actual, original)| (actual - original).abs() <= inertia_limit))
    {
        return Err(HandoffError::InvalidPartition);
    }
    Ok(())
}

/// Atomically replaces `parent_id` with rigid bodies for `cells`, preserving momentum & failing closed before mutation.
pub fn handoff_fracture_transactional(
    world: &mut RigidWorldState,
    parent_id: u64,
    cells: &[ConvexCell],
    cfg: &DestructionConfig,
) -> Result<Vec<u64>, HandoffError> {
    if cells.is_empty() {
        return Err(HandoffError::EmptyCells);
    }
    let parent = world
        .bodies
        .get(&parent_id)
        .ok_or(HandoffError::MissingParent(parent_id))?
        .clone();

    let total_verts: usize = cells.iter().try_fold(0_usize, |acc, c| {
        acc.checked_add(c.vertices.len()).ok_or(HandoffError::CapacityExceeded)
    })?;
    if cells.len() > cfg.max_seeds || total_verts > cfg.max_vertices {
        return Err(HandoffError::CapacityExceeded);
    }

    // Build and validate ALL chunks in staging vector before touching `world`.
    let mut staged = Vec::with_capacity(cells.len());
    let mut next_id = world.next_id;
    for cell in cells {
        if !cell.volume.is_finite()
            || cell.volume <= 0.0
            || !cell.mass.is_finite()
            || cell.mass <= 0.0
            || !cell.com.is_finite()
            || cell.inertia_sym[..3].iter().any(|&v| !v.is_finite() || v <= 0.0)
            || cell.inertia_sym[3..].iter().any(|&v| !v.is_finite())
        {
            return Err(HandoffError::InvalidChunkState(cell.seed_id));
        }
        let r = cell.com - parent.pos;
        let vel = parent.vel + parent.ang_vel.cross(r);
        if !vel.is_finite() {
            return Err(HandoffError::InvalidChunkState(cell.seed_id));
        }
        let local_vertices: Vec<Vec3> = cell.vertices.iter().map(|&v| v - cell.com).collect();
        let body = RigidChunkBody {
            id: next_id,
            seed_id: cell.seed_id,
            mass: cell.mass,
            volume: cell.volume,
            pos: cell.com,
            vel,
            euler: Vec3::ZERO,
            ang_vel: parent.ang_vel,
            inertia_sym: cell.inertia_sym,
            local_vertices,
            half_extents: cell.half_extents_local,
        };
        staged.push(body);
        next_id = world.checked_body_id(next_id)?;
    }
    validate_partition(&parent, cells, cfg)?;

    // Commit atomically: remove parent, detach stale joints referencing parent, insert staged children.
    world.bodies.remove(&parent_id);
    world.joints.retain(|_, j| j.body_a != parent_id && j.body_b != parent_id);
    let mut ids = Vec::with_capacity(staged.len());
    for body in staged {
        ids.push(body.id);
        world.bodies.insert(body.id, body);
    }
    world.next_id = next_id;
    Ok(ids)
}
