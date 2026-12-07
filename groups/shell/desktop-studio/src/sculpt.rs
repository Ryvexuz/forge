//! Terrain sculpt brush sizing, ray/heightfield sampling, partial cluster refitting,
//! and coalesced `EditOp::Sculpt` / `EditOp::Entity` Undo/Redo support.

use std::time::Instant;

use adaptive_geom::MutableClusterGrid;
use gpu::visbuffer::GpuVisBufferRenderer;
use live_link::level::SculptStamp;

pub const TERRAIN_NX: usize = 128;
pub const TERRAIN_NZ: usize = 128;
pub const TERRAIN_WORLD_SIZE: f32 = 96.0;
pub const TERRAIN_HEIGHT_SCALE: f32 = 14.0;
pub const TERRAIN_CHUNKS: u32 = 32;

pub const BRUSH_RADIUS_MIN: f32 = 1.5;
pub const BRUSH_RADIUS_MAX: f32 = 20.0;
pub const BRUSH_RADIUS_DEFAULT: f32 = 6.0;
pub const BRUSH_STRENGTH_MIN: f32 = 0.25;
pub const BRUSH_STRENGTH_MAX: f32 = 6.0;
pub const BRUSH_STRENGTH_DEFAULT: f32 = 1.8;

pub const MAX_SCULPT_UNDO_STEPS: usize = 32;
pub const MAX_ENTITY_UNDO_STEPS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SculptBrush {
    pub radius: f32,
    pub strength: f32,
}

impl Default for SculptBrush {
    fn default() -> Self {
        Self {
            radius: BRUSH_RADIUS_DEFAULT,
            strength: BRUSH_STRENGTH_DEFAULT,
        }
    }
}

impl SculptBrush {
    pub fn set(&mut self, radius: f32, strength: f32) {
        if radius.is_finite() {
            self.radius = radius.clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX);
        }
        if strength.is_finite() {
            self.strength = strength.clamp(BRUSH_STRENGTH_MIN, BRUSH_STRENGTH_MAX);
        }
    }

    pub fn adjust_radius(&mut self, delta: f32) {
        if delta.is_finite() {
            self.radius = (self.radius + delta).clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX);
        }
    }

    pub fn adjust_strength(&mut self, delta: f32) {
        if delta.is_finite() {
            self.strength = (self.strength + delta).clamp(BRUSH_STRENGTH_MIN, BRUSH_STRENGTH_MAX);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditOp {
    Entity,
    Sculpt,
}

#[derive(Clone, Debug)]
pub struct SculptSnapshot {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub stamps: Vec<SculptStamp>,
    pub group_parent_errors: Vec<f32>,
    pub dirty_chunks: Vec<[u32; 2]>,
}

impl SculptSnapshot {
    pub fn capture(
        positions: &[[f32; 3]],
        normals: &[[f32; 3]],
        stamps: &[SculptStamp],
        mutable_grid: &MutableClusterGrid,
        dirty_chunks: Vec<[u32; 2]>,
    ) -> Self {
        Self {
            positions: positions.to_vec(),
            normals: normals.to_vec(),
            stamps: stamps.to_vec(),
            group_parent_errors: mutable_grid
                .dag
                .groups
                .iter()
                .map(|g| g.parent_error)
                .collect(),
            dirty_chunks,
        }
    }

    pub fn merge_dirty_chunks(&mut self, chunks: &[[u32; 2]]) {
        self.dirty_chunks.extend_from_slice(chunks);
        self.dirty_chunks.sort_unstable();
        self.dirty_chunks.dedup();
    }
}

pub fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let l2 = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if l2 > 1e-12 && l2.is_finite() {
        let inv = 1.0 / l2.sqrt();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        [0.0, 1.0, 0.0]
    }
}

pub fn sample_terrain_height(positions: &[[f32; 3]], x: f32, z: f32) -> f32 {
    let half = TERRAIN_WORLD_SIZE * 0.5;
    let gx = ((x + half) / TERRAIN_WORLD_SIZE * TERRAIN_NX as f32)
        .clamp(0.0, (TERRAIN_NX - 1) as f32 + 0.999);
    let gz = ((z + half) / TERRAIN_WORLD_SIZE * TERRAIN_NZ as f32)
        .clamp(0.0, (TERRAIN_NZ - 1) as f32 + 0.999);
    let ix = (gx.floor() as usize).min(TERRAIN_NX - 1);
    let iz = (gz.floor() as usize).min(TERRAIN_NZ - 1);
    let fx = gx - ix as f32;
    let fz = gz - iz as f32;
    let vx = TERRAIN_NX + 1;

    let h00 = positions[iz * vx + ix][1];
    let h10 = positions[iz * vx + ix + 1][1];
    let h01 = positions[(iz + 1) * vx + ix][1];
    let h11 = positions[(iz + 1) * vx + ix + 1][1];
    let hx0 = h00 + (h10 - h00) * fx;
    let hx1 = h01 + (h11 - h01) * fx;
    hx0 + (hx1 - hx0) * fz
}

pub fn intersect_terrain_ray(
    positions: &[[f32; 3]],
    eye: [f32; 3],
    dir: [f32; 3],
    camera_distance: f32,
) -> Option<(f32, f32)> {
    let half = TERRAIN_WORLD_SIZE * 0.5;
    let mut t_enter = 0.2_f32;
    let mut t_exit = (camera_distance * 2.5).max(500.0);

    for (o, d) in [(eye[0], dir[0]), (eye[2], dir[2])] {
        if d.abs() < 1e-6 {
            if o < -half || o > half {
                return None;
            }
        } else {
            let inv = 1.0 / d;
            let mut t0 = (-half - o) * inv;
            let mut t1 = (half - o) * inv;
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
            }
            t_enter = t_enter.max(t0);
            t_exit = t_exit.min(t1);
            if t_exit < t_enter {
                return None;
            }
        }
    }

    let steps = 128_usize;
    let dt = (t_exit - t_enter) / steps as f32;
    let mut prev_t = t_enter;
    let px0 = eye[0] + dir[0] * prev_t;
    let pz0 = eye[2] + dir[2] * prev_t;
    if eye[1] + dir[1] * prev_t <= sample_terrain_height(positions, px0, pz0) {
        return Some((px0, pz0));
    }

    for s in 1..=steps {
        let cur_t = t_enter + dt * s as f32;
        let px = eye[0] + dir[0] * cur_t;
        let py = eye[1] + dir[1] * cur_t;
        let pz = eye[2] + dir[2] * cur_t;
        if py <= sample_terrain_height(positions, px, pz) {
            let mut lo = prev_t;
            let mut hi = cur_t;
            for _ in 0..8 {
                let mid = 0.5 * (lo + hi);
                let mx = eye[0] + dir[0] * mid;
                let my = eye[1] + dir[1] * mid;
                let mz = eye[2] + dir[2] * mid;
                if my <= sample_terrain_height(positions, mx, mz) {
                    hi = mid;
                } else {
                    lo = mid;
                }
            }
            let t_hit = 0.5 * (lo + hi);
            return Some((eye[0] + dir[0] * t_hit, eye[2] + dir[2] * t_hit));
        }
        prev_t = cur_t;
    }

    if dir[1].abs() > 1e-5 {
        let t_plane = (TERRAIN_HEIGHT_SCALE * 0.5 - eye[1]) / dir[1];
        if t_plane >= t_enter && t_plane <= t_exit {
            let hx = eye[0] + dir[0] * t_plane;
            let hz = eye[2] + dir[2] * t_plane;
            if hx.abs() <= half && hz.abs() <= half {
                return Some((hx, hz));
            }
        }
    }
    None
}

pub fn recompute_terrain_normals(
    positions: &[[f32; 3]],
    normals: &mut [[f32; 3]],
    ix_min: usize,
    ix_max: usize,
    iz_min: usize,
    iz_max: usize,
) {
    let cell_x = TERRAIN_WORLD_SIZE / TERRAIN_NX as f32;
    let cell_z = TERRAIN_WORLD_SIZE / TERRAIN_NZ as f32;
    let vx = TERRAIN_NX + 1;
    let nx_min = ix_min.saturating_sub(1);
    let nx_max = (ix_max + 1).min(TERRAIN_NX);
    let nz_min = iz_min.saturating_sub(1);
    let nz_max = (iz_max + 1).min(TERRAIN_NZ);
    for iz in nz_min..=nz_max {
        let iz_d = iz.saturating_sub(1);
        let iz_u = (iz + 1).min(TERRAIN_NZ);
        let dz_span = ((iz_u - iz_d) as f32 * cell_z).max(1e-4);
        for ix in nx_min..=nx_max {
            let ix_l = ix.saturating_sub(1);
            let ix_r = (ix + 1).min(TERRAIN_NX);
            let dx_span = ((ix_r - ix_l) as f32 * cell_x).max(1e-4);

            let hl = positions[iz * vx + ix_l][1];
            let hr = positions[iz * vx + ix_r][1];
            let hd = positions[iz_d * vx + ix][1];
            let hu = positions[iz_u * vx + ix][1];
            let dh_dx = (hr - hl) / dx_span;
            let dh_dz = (hu - hd) / dz_span;
            normals[iz * vx + ix] = normalize3([-dh_dx, 1.0, -dh_dz]);
        }
    }
}

pub struct SculptApplyResult {
    pub dirty_chunks: Vec<[u32; 2]>,
    pub refit_us: f64,
}

#[allow(clippy::too_many_arguments)]
pub fn apply_brush_at_world(
    brush: SculptBrush,
    hx: f32,
    hz: f32,
    raise: bool,
    sculpt_positions: &mut [[f32; 3]],
    sculpt_normals: &mut [[f32; 3]],
    mutable_grid: &mut MutableClusterGrid,
    gpu_vis: Option<&mut GpuVisBufferRenderer>,
    sculpt_stamps: &mut Vec<SculptStamp>,
) -> Option<SculptApplyResult> {
    let t_start = Instant::now();
    let radius = brush.radius.clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX);
    let strength = brush.strength.clamp(BRUSH_STRENGTH_MIN, BRUSH_STRENGTH_MAX);
    let half = TERRAIN_WORLD_SIZE * 0.5;
    let cell_x = TERRAIN_WORLD_SIZE / TERRAIN_NX as f32;
    let cell_z = TERRAIN_WORLD_SIZE / TERRAIN_NZ as f32;
    let vx = TERRAIN_NX + 1;

    let ix_min = (((hx - radius + half) / cell_x).floor() as isize)
        .clamp(0, TERRAIN_NX as isize) as usize;
    let ix_max = (((hx + radius + half) / cell_x).ceil() as isize)
        .clamp(0, TERRAIN_NX as isize) as usize;
    let iz_min = (((hz - radius + half) / cell_z).floor() as isize)
        .clamp(0, TERRAIN_NZ as isize) as usize;
    let iz_max = (((hz + radius + half) / cell_z).ceil() as isize)
        .clamp(0, TERRAIN_NZ as isize) as usize;

    let r2_max = radius * radius;
    let delta = if raise { strength } else { -strength };
    let mut modified = false;

    for iz in iz_min..=iz_max {
        for ix in ix_min..=ix_max {
            let idx = iz * vx + ix;
            let p = sculpt_positions[idx];
            let dx = p[0] - hx;
            let dz = p[2] - hz;
            let d2 = dx * dx + dz * dz;
            if d2 < r2_max {
                let u = 1.0 - d2 / r2_max;
                let w = u * u;
                sculpt_positions[idx][1] = (p[1] + delta * w).clamp(-8.0, 36.0);
                modified = true;
            }
        }
    }

    if !modified {
        return None;
    }

    recompute_terrain_normals(
        sculpt_positions,
        sculpt_normals,
        ix_min,
        ix_max,
        iz_min,
        iz_max,
    );

    let chunks_x = mutable_grid.chunks_x;
    let chunks_z = mutable_grid.chunks_z;
    let cx_min = ((((hx - radius - cell_x + half) / TERRAIN_WORLD_SIZE)
        .clamp(0.0, 0.999_999)
        * chunks_x as f32) as u32)
        .min(chunks_x - 1);
    let cx_max = ((((hx + radius + cell_x + half) / TERRAIN_WORLD_SIZE)
        .clamp(0.0, 0.999_999)
        * chunks_x as f32) as u32)
        .min(chunks_x - 1);
    let cz_min = ((((hz - radius - cell_z + half) / TERRAIN_WORLD_SIZE)
        .clamp(0.0, 0.999_999)
        * chunks_z as f32) as u32)
        .min(chunks_z - 1);
    let cz_max = ((((hz + radius + cell_z + half) / TERRAIN_WORLD_SIZE)
        .clamp(0.0, 0.999_999)
        * chunks_z as f32) as u32)
        .min(chunks_z - 1);

    let mut dirty_chunks = Vec::new();
    for cz in cz_min..=cz_max {
        for cx in cx_min..=cx_max {
            dirty_chunks.push([cx, cz]);
        }
    }

    let stats = mutable_grid.refit_dirty_chunks(&dirty_chunks, sculpt_positions, sculpt_normals);
    if stats.clusters_updated == 0 {
        return None;
    }

    let mut dirty_cluster_ids = Vec::with_capacity(dirty_chunks.len() * 2);
    let mut ancestor_groups = Vec::new();
    for &[cx, cz] in &dirty_chunks {
        for &cid in mutable_grid.clusters_in_chunk(cx, cz) {
            dirty_cluster_ids.push(cid);
            if let Some(gid) = mutable_grid.dag.clusters[cid].parent_group {
                ancestor_groups.push(gid);
            }
        }
    }

    ancestor_groups.sort_unstable();
    ancestor_groups.dedup();
    let mut next_groups = Vec::new();
    while !ancestor_groups.is_empty() {
        next_groups.clear();
        for &gid in &ancestor_groups {
            if let Some(group) = mutable_grid.dag.groups.get_mut(gid) {
                group.parent_error += strength;
                for &pid in &group.parent_clusters {
                    if let Some(pgid) = mutable_grid.dag.clusters[pid].parent_group {
                        next_groups.push(pgid);
                    }
                }
            }
        }
        next_groups.sort_unstable();
        next_groups.dedup();
        std::mem::swap(&mut ancestor_groups, &mut next_groups);
    }

    if let Some(vis) = gpu_vis {
        vis.update_dirty_clusters(&mutable_grid.dag, &dirty_cluster_ids);
    }

    let center_y = sample_terrain_height(sculpt_positions, hx, hz);
    sculpt_stamps.push(SculptStamp {
        center: [hx, center_y, hz],
        radius,
        delta_y: delta,
    });

    let refit_us = t_start.elapsed().as_secs_f64() * 1_000_000.0;
    Some(SculptApplyResult {
        dirty_chunks,
        refit_us,
    })
}

pub fn restore_sculpt_snapshot(
    snapshot: &SculptSnapshot,
    dirty_chunks: &[[u32; 2]],
    sculpt_positions: &mut Vec<[f32; 3]>,
    sculpt_normals: &mut Vec<[f32; 3]>,
    sculpt_stamps: &mut Vec<SculptStamp>,
    mutable_grid: &mut MutableClusterGrid,
    gpu_vis: Option<&mut GpuVisBufferRenderer>,
) {
    *sculpt_positions = snapshot.positions.clone();
    *sculpt_normals = snapshot.normals.clone();
    *sculpt_stamps = snapshot.stamps.clone();

    for (gid, &err) in snapshot.group_parent_errors.iter().enumerate() {
        if let Some(group) = mutable_grid.dag.groups.get_mut(gid) {
            group.parent_error = err;
        }
    }

    if !dirty_chunks.is_empty() {
        let _ = mutable_grid.refit_dirty_chunks(dirty_chunks, sculpt_positions, sculpt_normals);
        if let Some(vis) = gpu_vis {
            let mut dirty_cluster_ids = Vec::with_capacity(dirty_chunks.len() * 2);
            for &[cx, cz] in dirty_chunks {
                dirty_cluster_ids.extend_from_slice(mutable_grid.clusters_in_chunk(cx, cz));
            }
            vis.update_dirty_clusters(&mutable_grid.dag, &dirty_cluster_ids);
        }
    }
}
