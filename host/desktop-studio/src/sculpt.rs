//! Terrain sculpt brush sizing, ray/heightfield sampling, partial cluster refitting,
//! and coalesced `EditOp::Sculpt` / `EditOp::Entity` Undo/Redo support.

use std::time::Instant;

use adaptive_geom::MutableClusterGrid;
use gpu::visbuffer::GpuVisBufferRenderer;
use live_link::level::{MAX_LEVEL_STAMPS, SculptStamp};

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
    foundation::vec::Vec3::from_array(v)
        .try_normalize_scaled()
        .unwrap_or(foundation::vec::Vec3::new(0.0, 1.0, 0.0))
        .to_array()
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

/// BSLEVEL 1 applies the same absolute limits to each affected vertex at
/// replay time. Existing stamps carry no marker for a different interpretation.
pub(super) fn stamp_height(p: [f32; 3], stamp: &SculptStamp) -> Option<f32> {
    let dx = p[0] - stamp.center[0];
    let dz = p[2] - stamp.center[2];
    let d2 = dx * dx + dz * dz;
    let r2 = stamp.radius * stamp.radius;
    if d2 < r2 {
        let u = 1.0 - d2 / r2;
        let weight = u * u;
        Some(p[1] + stamp.delta_y * weight)
    } else {
        None
    }
}

pub(super) fn legacy_height(height: f32) -> f32 {
    height.clamp(-8.0, 36.0)
}

// Brush radii are always >= 1.5, so the small-positive fallback in the
// BSLEVEL 1 writer cannot apply. Use its actual six-place decimal rounding.
fn stored_stamp(stamp: SculptStamp) -> SculptStamp {
    let stored = |v: f32| format!("{v:.6}").parse::<f32>().expect("finite decimal");
    SculptStamp {
        center: [stored(stamp.center[0]), 0., stored(stamp.center[2])],
        radius: stored(stamp.radius),
        delta_y: stored(stamp.delta_y),
    }
}

fn check_height(p: [f32; 3], stamp: &SculptStamp) -> Result<Option<f32>, &'static str> {
    let Some(requested) = stamp_height(p, stamp) else {
        return Ok(None);
    };
    let result = legacy_height(requested);
    // Preserve saturation for strokes starting inside the band. A vertex
    // outside it may move back in only by the actual weighted brush delta.
    if legacy_height(p[1]) != p[1] && requested != result {
        return Err("Height outside -8 to 36 m would snap");
    }
    Ok(Some(result))
}

pub(super) struct BrushEdit {
    stamp: SculptStamp,
    changes: Vec<(usize, f32)>,
    ix_min: usize,
    ix_max: usize,
    iz_min: usize,
    iz_max: usize,
}

impl BrushEdit {
    pub(super) fn prepare(
        brush: SculptBrush,
        hx: f32,
        hz: f32,
        raise: bool,
        positions: &[[f32; 3]],
        stamp_count: usize,
    ) -> Result<Option<Self>, &'static str> {
        if stamp_count >= MAX_LEVEL_STAMPS {
            return Err("Level stamp limit reached");
        }
        if ![brush.radius, brush.strength, hx, hz]
            .iter()
            .all(|v| v.is_finite())
            || positions.len() < (TERRAIN_NX + 1) * (TERRAIN_NZ + 1)
        {
            return Err("Invalid brush or terrain");
        }
        let radius = brush.radius.clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX);
        let strength = brush.strength.clamp(BRUSH_STRENGTH_MIN, BRUSH_STRENGTH_MAX);
        let stamp = SculptStamp {
            center: [hx, 0., hz],
            radius,
            delta_y: if raise { strength } else { -strength },
        };
        let stored = stored_stamp(stamp);
        let half = TERRAIN_WORLD_SIZE * 0.5;
        let bounds = |center: f32, r: f32, count: usize| {
            let cell = TERRAIN_WORLD_SIZE / count as f32;
            let lo =
                (((center - r + half) / cell).floor() as isize).clamp(0, count as isize) as usize;
            let hi =
                (((center + r + half) / cell).ceil() as isize).clamp(0, count as isize) as usize;
            (lo, hi)
        };
        let (ix_min, ix_max) = bounds(hx, radius, TERRAIN_NX);
        let (iz_min, iz_max) = bounds(hz, radius, TERRAIN_NZ);
        let mut changes = Vec::new();
        for iz in iz_min..=iz_max {
            for ix in ix_min..=ix_max {
                let idx = iz * (TERRAIN_NX + 1) + ix;
                if let Some(height) = check_height(positions[idx], &stamp)? {
                    changes.push((idx, height));
                }
            }
        }
        if changes.is_empty() {
            return Ok(None);
        }
        if stored != stamp {
            // Decimal rounding can bring a previously untouched high or low
            // neighbor inside the radius. Check its exact replay footprint too.
            let (x0, x1) = bounds(stored.center[0], stored.radius, TERRAIN_NX);
            let (z0, z1) = bounds(stored.center[2], stored.radius, TERRAIN_NZ);
            for iz in z0..=z1 {
                for ix in x0..=x1 {
                    let p = positions[iz * (TERRAIN_NX + 1) + ix];
                    if legacy_height(p[1]) != p[1] {
                        let _ = check_height(p, &stored)?;
                    }
                }
            }
        }
        Ok(Some(Self {
            stamp,
            changes,
            ix_min,
            ix_max,
            iz_min,
            iz_max,
        }))
    }

    pub(super) fn apply(
        self,
        sculpt_positions: &mut [[f32; 3]],
        sculpt_normals: &mut [[f32; 3]],
        mutable_grid: &mut MutableClusterGrid,
        gpu_vis: Option<&mut GpuVisBufferRenderer>,
        sculpt_stamps: &mut Vec<SculptStamp>,
    ) -> Option<SculptApplyResult> {
        let start = Instant::now();
        if sculpt_normals.len() < (TERRAIN_NX + 1) * (TERRAIN_NZ + 1) {
            return None;
        }
        let [hx, _, hz] = self.stamp.center;
        let radius = self.stamp.radius;
        let strength = self.stamp.delta_y.abs();
        let half = TERRAIN_WORLD_SIZE * 0.5;
        let cell_x = TERRAIN_WORLD_SIZE / TERRAIN_NX as f32;
        let cell_z = TERRAIN_WORLD_SIZE / TERRAIN_NZ as f32;
        let chunks_x = mutable_grid.chunks_x;
        let chunks_z = mutable_grid.chunks_z;
        let cx_min = ((((hx - radius - cell_x + half) / TERRAIN_WORLD_SIZE).clamp(0.0, 0.999_999)
            * chunks_x as f32) as u32)
            .min(chunks_x - 1);
        let cx_max = ((((hx + radius + cell_x + half) / TERRAIN_WORLD_SIZE).clamp(0.0, 0.999_999)
            * chunks_x as f32) as u32)
            .min(chunks_x - 1);
        let cz_min = ((((hz - radius - cell_z + half) / TERRAIN_WORLD_SIZE).clamp(0.0, 0.999_999)
            * chunks_z as f32) as u32)
            .min(chunks_z - 1);
        let cz_max = ((((hz + radius + cell_z + half) / TERRAIN_WORLD_SIZE).clamp(0.0, 0.999_999)
            * chunks_z as f32) as u32)
            .min(chunks_z - 1);

        let mut dirty_chunks = Vec::new();
        for cz in cz_min..=cz_max {
            for cx in cx_min..=cx_max {
                dirty_chunks.push([cx, cz]);
            }
        }

        if !dirty_chunks
            .iter()
            .any(|&[cx, cz]| !mutable_grid.clusters_in_chunk(cx, cz).is_empty())
        {
            return None;
        }
        for (idx, height) in self.changes {
            sculpt_positions[idx][1] = height;
        }
        recompute_terrain_normals(
            sculpt_positions,
            sculpt_normals,
            self.ix_min,
            self.ix_max,
            self.iz_min,
            self.iz_max,
        );
        mutable_grid.refit_dirty_chunks(&dirty_chunks, sculpt_positions, sculpt_normals);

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
            ..self.stamp
        });

        let refit_us = start.elapsed().as_secs_f64() * 1_000_000.0;
        Some(SculptApplyResult {
            dirty_chunks,
            refit_us,
        })
    }
}

/// Apply a new stroke only if BSLEVEL 1 can replay it without snapping
/// existing out-of-range samples to the legacy height limits.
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
    BrushEdit::prepare(brush, hx, hz, raise, sculpt_positions, sculpt_stamps.len())
        .ok()
        .flatten()?
        .apply(
            sculpt_positions,
            sculpt_normals,
            mutable_grid,
            gpu_vis,
            sculpt_stamps,
        )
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
