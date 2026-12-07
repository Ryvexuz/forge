//! Broadsword Studio desktop application host (`groups/shell/desktop-studio`).

pub mod viewport;
pub mod win32_host;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use adaptive_geom::{
    CameraView, ClusterDag, CutConfig, CutSelection, MutableClusterGrid, SourceMesh,
    VoxelBrickLod, VoxelGiGrid,
};
use gpu::visbuffer::{GpuVisBufferRenderer, VisDebugMode};
use live_link::level::{
    LevelEntity, LevelEntityKind, PlayableLevel, SculptStamp, TerrainHeightfield,
};
use studio_shell::{
    StudioId, StudioMode, StudioPreset, StudioWorkspace, WorkflowOutcome, all_studio_presets,
    execute_studio_preset,
};
pub use viewport::AdaptiveVizMode;
use viewport::{
    PlaytestOverlay, STUDIO_ORDER, StudioFramebuffer, VIEWPORT_3D_H, VIEWPORT_3D_W,
    VIEWPORT_HEIGHT, VIEWPORT_RECT, VIEWPORT_WIDTH, ViewportRenderState, hit_test_tab,
    point_in_viewport, render_studio_frame,
};
use win32_host::{HostEvent, Placement, Win32Window};

pub const ZOOM_MIN: f32 = 0.25;
pub const ZOOM_MAX: f32 = 18.0;

const TERRAIN_NX: usize = 128;
const TERRAIN_NZ: usize = 128;
const TERRAIN_WORLD_SIZE: f32 = 96.0;
const TERRAIN_HEIGHT_SCALE: f32 = 14.0;
const TERRAIN_CHUNKS: u32 = 32;
const SCULPT_BRUSH_RADIUS: f32 = 6.0;
const SCULPT_BRUSH_STRENGTH: f32 = 1.8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlacementTool {
    Orbit,
    Sculpt,
    PlaceCrystal,
    PlaceDrone,
    PlaceSpawn,
    PlaceProp,
}

impl PlacementTool {
    pub fn next(self) -> Self {
        match self {
            Self::Orbit => Self::Sculpt,
            Self::Sculpt => Self::PlaceCrystal,
            Self::PlaceCrystal => Self::PlaceDrone,
            Self::PlaceDrone => Self::PlaceSpawn,
            Self::PlaceSpawn => Self::PlaceProp,
            Self::PlaceProp => Self::Orbit,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Orbit => "ORBIT",
            Self::Sculpt => "SCULPT",
            Self::PlaceCrystal => "CRYSTAL",
            Self::PlaceDrone => "DRONE",
            Self::PlaceSpawn => "SPAWN",
            Self::PlaceProp => "PROP",
        }
    }
}

#[derive(Clone, Debug)]
pub struct PlaytestState {
    pub player_pos: [f32; 3],
    pub player_yaw: f32,
    pub collected_ids: Vec<u64>,
    pub active_entities: Vec<LevelEntity>,
    pub drone_phase: f32,
    pub total_crystals: usize,
    pub distance_moved: f32,
}

pub struct DesktopStudioApp {
    pub workspace: StudioWorkspace,
    pub active_studio: StudioId,
    pub presets: Vec<StudioPreset>,
    pub last_outcome: Option<WorkflowOutcome>,
    pub orbit_yaw: f32,
    pub orbit_pitch: f32,
    pub paused: bool,
    pub frame_index: u64,
    pub adaptive_enabled: bool,
    pub adaptive_viz: AdaptiveVizMode,
    pub use_gpu_visbuffer: bool,
    pub sculpt_mode: bool,
    pub placement_tool: PlacementTool,
    pub sculpt_stamps: Vec<SculptStamp>,
    pub placed_entities: Vec<LevelEntity>,
    pub loaded_heightfield: Option<TerrainHeightfield>,
    pub selected_entity_id: Option<u64>,
    entity_undo_stack: Vec<Vec<LevelEntity>>,
    entity_redo_stack: Vec<Vec<LevelEntity>>,
    drag_entity_undo_pushed: bool,
    pub playtest: Option<PlaytestState>,
    next_entity_id: u64,
    pub last_level_status: String,
    pub sculpt_refit_count: u64,
    pub last_refit_us: f64,
    pub camera_zoom: f32,
    pub mutable_grid: MutableClusterGrid,
    pub gi_grid: VoxelGiGrid,
    pub cut_config: CutConfig,
    pub last_cut: CutSelection,
    pub gpu_vis: Option<GpuVisBufferRenderer>,
    gpu_backend_label: String,
    sculpt_positions: Vec<[f32; 3]>,
    sculpt_normals: Vec<[f32; 3]>,
    gpu_rgba_scratch: Vec<u8>,
    framebuffer: StudioFramebuffer,
    corrupt_mode: bool,
}

impl Default for DesktopStudioApp {
    fn default() -> Self {
        Self::new()
    }
}

impl DesktopStudioApp {
    pub fn new() -> Self {
        Self::with_corrupt(false)
    }

    pub fn with_corrupt(corrupt_mode: bool) -> Self {
        let presets = all_studio_presets();
        let initial = StudioId::Dcc;
        let initial_mode = presets
            .iter()
            .find(|p| p.id == initial)
            .map(|p| p.default_mode)
            .unwrap_or(StudioMode::Model);

        let terrain = SourceMesh::terrain_grid(
            TERRAIN_NX,
            TERRAIN_NZ,
            TERRAIN_WORLD_SIZE,
            TERRAIN_HEIGHT_SCALE,
        );
        let mutable_grid = MutableClusterGrid::with_chunks(terrain, TERRAIN_CHUNKS, TERRAIN_CHUNKS);
        let sculpt_positions = mutable_grid.mesh.positions.clone();
        let sculpt_normals = mutable_grid.mesh.normals.clone();

        let mut gi_grid = VoxelGiGrid::new(24, 12, 24, [-52.0, -2.0, -52.0], 4.5);
        if let Some(level0) = mutable_grid.dag.levels.first() {
            let leaf_bricks: Vec<VoxelBrickLod> = level0
                .cluster_ids
                .iter()
                .filter_map(|&cid| {
                    mutable_grid.dag.clusters[cid]
                        .voxel_brick_idx
                        .map(|bi| mutable_grid.dag.voxels[bi].clone())
                })
                .collect();
            gi_grid.inject_bricks(&leaf_bricks);
            gi_grid.propagate_sun_sky_bounce(
                [0.45, 0.85, 0.30],
                [2.4, 2.25, 1.95],
                [0.45, 0.65, 0.95],
                2,
            );
        }

        let mut gpu_vis = GpuVisBufferRenderer::new().ok();
        let gpu_backend_label = if let Some(ref mut vis) = gpu_vis {
            vis.upload_scene(&mutable_grid.dag, Some(&gi_grid));
            vis.adapter_backend().as_str().to_ascii_uppercase()
        } else {
            "NONE".to_string()
        };
        let use_gpu_visbuffer = gpu_vis.is_some();

        let cut_config = CutConfig {
            target_err_px: 1.0,
            sw_threshold_px: 8.0,
            voxel_crossover_px: 2.0,
            subpixel_cull_px: 0.4,
        };

        let mut app = Self {
            workspace: StudioWorkspace::new(initial_mode),
            active_studio: initial,
            presets,
            last_outcome: None,
            orbit_yaw: 0.45,
            orbit_pitch: 0.28,
            paused: false,
            frame_index: 0,
            adaptive_enabled: true,
            adaptive_viz: AdaptiveVizMode::LitGi,
            use_gpu_visbuffer,
            sculpt_mode: false,
            placement_tool: PlacementTool::Orbit,
            sculpt_stamps: Vec::new(),
            placed_entities: Vec::new(),
            loaded_heightfield: None,
            selected_entity_id: None,
            entity_undo_stack: Vec::new(),
            entity_redo_stack: Vec::new(),
            drag_entity_undo_pushed: false,
            playtest: None,
            next_entity_id: 1,
            last_level_status: String::new(),
            sculpt_refit_count: 0,
            last_refit_us: 0.0,
            camera_zoom: 1.0,
            mutable_grid,
            gi_grid,
            cut_config,
            last_cut: CutSelection::default(),
            gpu_vis,
            gpu_backend_label,
            sculpt_positions,
            sculpt_normals,
            gpu_rgba_scratch: Vec::new(),
            framebuffer: StudioFramebuffer::new(VIEWPORT_WIDTH, VIEWPORT_HEIGHT),
            corrupt_mode,
        };
        let view = app.compute_camera_view();
        app.last_cut = app.mutable_grid.dag.select_cut(&view, &app.cut_config);
        app
    }

    pub fn dag(&self) -> &ClusterDag {
        &self.mutable_grid.dag
    }

    pub fn gpu_adapter_name(&self) -> &str {
        self.gpu_vis
            .as_ref()
            .map(|v| v.adapter_name())
            .unwrap_or("CPU Software Fallback")
    }

    pub fn camera_distance(&self) -> f32 {
        65.0 * self.camera_zoom.clamp(ZOOM_MIN, ZOOM_MAX).powf(1.25)
    }

    pub fn compute_camera_view(&self) -> CameraView {
        let target = [0.0_f32, 11.0, 0.0];
        let dist = self.camera_distance();
        let (sy, cy) = self.orbit_yaw.sin_cos();
        let (sp, cp) = self.orbit_pitch.clamp(-1.25, 1.25).sin_cos();
        let eye = [
            target[0] + dist * cp * sy,
            target[1] + dist * sp,
            target[2] + dist * cp * cy,
        ];
        let dx = target[0] - eye[0];
        let dy = target[1] - eye[1];
        let dz = target[2] - eye[2];
        let len = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-6);
        CameraView {
            eye,
            forward: [dx / len, dy / len, dz / len],
            fov_y_rad: 55.0_f32.to_radians(),
            viewport_w: VIEWPORT_3D_W,
            viewport_h: VIEWPORT_3D_H,
            enable_frustum: true,
            enable_backface: true,
        }
    }

    /// Maps normalized viewport coordinates `(norm_x, norm_y)` in `[0, 1]^2` onto the
    /// `128x128` terrain heightfield, applies a smooth quartic brush displacement,
    /// refits only affected `MutableClusterGrid` chunks, and performs targeted GPU
    /// `update_dirty_clusters` buffer uploads.
    pub fn apply_sculpt_brush(&mut self, norm_x: f32, norm_y: f32, raise: bool) -> bool {
        if !norm_x.is_finite() || !norm_y.is_finite() {
            return false;
        }
        let view = self.compute_camera_view();
        let ray_dir = viewport_ray_dir(&view, norm_x.clamp(0.0, 1.0), norm_y.clamp(0.0, 1.0));
        let Some((hx, hz)) = self.intersect_terrain_ray(view.eye, ray_dir) else {
            return false;
        };

        let t_start = Instant::now();
        let half = TERRAIN_WORLD_SIZE * 0.5;
        let cell_x = TERRAIN_WORLD_SIZE / TERRAIN_NX as f32;
        let cell_z = TERRAIN_WORLD_SIZE / TERRAIN_NZ as f32;
        let vx = TERRAIN_NX + 1;

        let ix_min = (((hx - SCULPT_BRUSH_RADIUS + half) / cell_x).floor() as isize)
            .clamp(0, TERRAIN_NX as isize) as usize;
        let ix_max = (((hx + SCULPT_BRUSH_RADIUS + half) / cell_x).ceil() as isize)
            .clamp(0, TERRAIN_NX as isize) as usize;
        let iz_min = (((hz - SCULPT_BRUSH_RADIUS + half) / cell_z).floor() as isize)
            .clamp(0, TERRAIN_NZ as isize) as usize;
        let iz_max = (((hz + SCULPT_BRUSH_RADIUS + half) / cell_z).ceil() as isize)
            .clamp(0, TERRAIN_NZ as isize) as usize;

        let r2_max = SCULPT_BRUSH_RADIUS * SCULPT_BRUSH_RADIUS;
        let delta = if raise {
            SCULPT_BRUSH_STRENGTH
        } else {
            -SCULPT_BRUSH_STRENGTH
        };
        let mut modified = false;

        for iz in iz_min..=iz_max {
            for ix in ix_min..=ix_max {
                let idx = iz * vx + ix;
                let p = self.sculpt_positions[idx];
                let dx = p[0] - hx;
                let dz = p[2] - hz;
                let d2 = dx * dx + dz * dz;
                if d2 < r2_max {
                    let u = 1.0 - d2 / r2_max;
                    let w = u * u;
                    self.sculpt_positions[idx][1] = (p[1] + delta * w).clamp(-8.0, 36.0);
                    modified = true;
                }
            }
        }

        if !modified {
            return false;
        }

        // Recompute smooth central-difference normals over the displaced stencil + 1-ring border.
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

                let hl = self.sculpt_positions[iz * vx + ix_l][1];
                let hr = self.sculpt_positions[iz * vx + ix_r][1];
                let hd = self.sculpt_positions[iz_d * vx + ix][1];
                let hu = self.sculpt_positions[iz_u * vx + ix][1];
                let dh_dx = (hr - hl) / dx_span;
                let dh_dz = (hu - hd) / dz_span;
                self.sculpt_normals[iz * vx + ix] = normalize3([-dh_dx, 1.0, -dh_dz]);
            }
        }

        // Collect only chunks touched by the brush (+1 cell border for shared boundary triangles).
        let chunks_x = self.mutable_grid.chunks_x;
        let chunks_z = self.mutable_grid.chunks_z;
        let cx_min = ((((hx - SCULPT_BRUSH_RADIUS - cell_x + half) / TERRAIN_WORLD_SIZE)
            .clamp(0.0, 0.999_999)
            * chunks_x as f32) as u32)
            .min(chunks_x - 1);
        let cx_max = ((((hx + SCULPT_BRUSH_RADIUS + cell_x + half) / TERRAIN_WORLD_SIZE)
            .clamp(0.0, 0.999_999)
            * chunks_x as f32) as u32)
            .min(chunks_x - 1);
        let cz_min = ((((hz - SCULPT_BRUSH_RADIUS - cell_z + half) / TERRAIN_WORLD_SIZE)
            .clamp(0.0, 0.999_999)
            * chunks_z as f32) as u32)
            .min(chunks_z - 1);
        let cz_max = ((((hz + SCULPT_BRUSH_RADIUS + cell_z + half) / TERRAIN_WORLD_SIZE)
            .clamp(0.0, 0.999_999)
            * chunks_z as f32) as u32)
            .min(chunks_z - 1);

        let mut dirty_chunks = Vec::new();
        for cz in cz_min..=cz_max {
            for cx in cx_min..=cx_max {
                dirty_chunks.push([cx, cz]);
            }
        }

        let stats = self.mutable_grid.refit_dirty_chunks(
            &dirty_chunks,
            &self.sculpt_positions,
            &self.sculpt_normals,
        );
        if stats.clusters_updated == 0 {
            return false;
        }

        let mut dirty_cluster_ids = Vec::with_capacity(dirty_chunks.len() * 2);
        let mut ancestor_groups = Vec::new();
        for &[cx, cz] in &dirty_chunks {
            for &cid in self.mutable_grid.clusters_in_chunk(cx, cz) {
                dirty_cluster_ids.push(cid);
                if let Some(gid) = self.mutable_grid.dag.clusters[cid].parent_group {
                    ancestor_groups.push(gid);
                }
            }
        }
        // Propagate sculpted error upward so `select_cut` refines sculpted chunks down to refitted leaves.
        ancestor_groups.sort_unstable();
        ancestor_groups.dedup();
        let mut next_groups = Vec::new();
        while !ancestor_groups.is_empty() {
            next_groups.clear();
            for &gid in &ancestor_groups {
                if let Some(group) = self.mutable_grid.dag.groups.get_mut(gid) {
                    group.parent_error += SCULPT_BRUSH_STRENGTH;
                    for &pid in &group.parent_clusters {
                        if let Some(pgid) = self.mutable_grid.dag.clusters[pid].parent_group {
                            next_groups.push(pgid);
                        }
                    }
                }
            }
            next_groups.sort_unstable();
            next_groups.dedup();
            std::mem::swap(&mut ancestor_groups, &mut next_groups);
        }

        if let Some(ref mut vis) = self.gpu_vis {
            vis.update_dirty_clusters(&self.mutable_grid.dag, &dirty_cluster_ids);
        }

        let center_y = self.sample_terrain_height(hx, hz);
        self.sculpt_stamps.push(SculptStamp {
            center: [hx, center_y, hz],
            radius: SCULPT_BRUSH_RADIUS,
            delta_y: delta,
        });
        self.sculpt_refit_count += 1;
        self.last_refit_us = t_start.elapsed().as_secs_f64() * 1_000_000.0;
        true
    }

    fn push_entity_undo(&mut self) {
        if self.entity_undo_stack.len() >= 64 {
            self.entity_undo_stack.remove(0);
        }
        self.entity_undo_stack.push(self.placed_entities.clone());
        self.entity_redo_stack.clear();
    }

    pub fn place_entity_at_norm(
        &mut self,
        norm_x: f32,
        norm_y: f32,
        kind: LevelEntityKind,
    ) -> Option<u64> {
        if !norm_x.is_finite() || !norm_y.is_finite() {
            return None;
        }
        let view = self.compute_camera_view();
        let ray_dir = viewport_ray_dir(&view, norm_x.clamp(0.0, 1.0), norm_y.clamp(0.0, 1.0));
        let (hx, hz) = self.intersect_terrain_ray(view.eye, ray_dir)?;
        let hy = self.sample_terrain_height(hx, hz);
        self.push_entity_undo();
        let id = self.next_entity_id;
        self.next_entity_id += 1;
        let name = format!("{}_{}", kind.as_str(), id);
        let speed = match kind {
            LevelEntityKind::PatrolDrone => 5.5,
            _ => 0.0,
        };
        self.placed_entities.push(LevelEntity {
            id,
            name,
            kind,
            pos: [hx, hy, hz],
            yaw: 0.0,
            speed,
        });
        self.selected_entity_id = Some(id);
        Some(id)
    }

    pub fn select_entity_at_norm(&mut self, norm_x: f32, norm_y: f32) -> Option<u64> {
        if !norm_x.is_finite() || !norm_y.is_finite() {
            return None;
        }
        let view = self.compute_camera_view();
        let f = normalize3(view.forward);
        let world_up = if f[1].abs() > 0.99 {
            [0.0, 0.0, 1.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        let right = normalize3(cross3(f, world_up));
        let up = cross3(right, f);
        let tan_half_v = (view.fov_y_rad.clamp(0.05, 3.0) * 0.5).tan().max(1e-4);
        let aspect = (VIEWPORT_3D_W.max(1) as f32) / (VIEWPORT_3D_H.max(1) as f32);
        let tan_half_h = tan_half_v * aspect;

        let mut best: Option<(u64, f32)> = None;
        let max_d2 = 0.08_f32 * 0.08_f32;
        for ent in &self.placed_entities {
            let rel = [
                ent.pos[0] - view.eye[0],
                (ent.pos[1] + 1.0) - view.eye[1],
                ent.pos[2] - view.eye[2],
            ];
            let z_cam = dot3(rel, f);
            if z_cam <= 0.2 {
                continue;
            }
            let x_ndc = dot3(rel, right) / (z_cam * tan_half_h);
            let y_ndc = dot3(rel, up) / (z_cam * tan_half_v);
            let px_norm = 0.5 + 0.5 * x_ndc;
            let py_norm = 0.5 - 0.5 * y_ndc;
            let dx = px_norm - norm_x;
            let dy = py_norm - norm_y;
            let d2 = dx * dx + dy * dy;
            if d2 <= max_d2 && best.is_none_or(|(_, bd2)| d2 < bd2) {
                best = Some((ent.id, d2));
            }
        }
        self.selected_entity_id = best.map(|(id, _)| id);
        self.selected_entity_id
    }

    pub fn delete_selected_entity(&mut self) -> bool {
        let Some(sel_id) = self.selected_entity_id else {
            return false;
        };
        let Some(pos) = self.placed_entities.iter().position(|e| e.id == sel_id) else {
            self.selected_entity_id = None;
            return false;
        };
        self.push_entity_undo();
        self.placed_entities.remove(pos);
        self.selected_entity_id = None;
        true
    }

    pub fn undo_entity_edit(&mut self) -> bool {
        let Some(prev) = self.entity_undo_stack.pop() else {
            return false;
        };
        self.entity_redo_stack.push(self.placed_entities.clone());
        self.placed_entities = prev;
        if let Some(sel) = self.selected_entity_id
            && !self.placed_entities.iter().any(|e| e.id == sel)
        {
            self.selected_entity_id = None;
        }
        true
    }

    pub fn redo_entity_edit(&mut self) -> bool {
        let Some(next) = self.entity_redo_stack.pop() else {
            return false;
        };
        self.entity_undo_stack.push(self.placed_entities.clone());
        self.placed_entities = next;
        if let Some(sel) = self.selected_entity_id
            && !self.placed_entities.iter().any(|e| e.id == sel)
        {
            self.selected_entity_id = None;
        }
        true
    }

    pub fn move_selected_entity_to_norm(
        &mut self,
        norm_x: f32,
        norm_y: f32,
        push_undo: bool,
    ) -> bool {
        let Some(sel_id) = self.selected_entity_id else {
            return false;
        };
        if !norm_x.is_finite() || !norm_y.is_finite() {
            return false;
        }
        let view = self.compute_camera_view();
        let ray_dir = viewport_ray_dir(&view, norm_x.clamp(0.0, 1.0), norm_y.clamp(0.0, 1.0));
        let Some((hx, hz)) = self.intersect_terrain_ray(view.eye, ray_dir) else {
            return false;
        };
        let hy = self.sample_terrain_height(hx, hz);
        if push_undo {
            self.push_entity_undo();
        }
        if let Some(ent) = self.placed_entities.iter_mut().find(|e| e.id == sel_id) {
            ent.pos = [hx, hy, hz];
            true
        } else {
            false
        }
    }

    pub fn load_level_from_path(&mut self, path: &Path) -> Result<PlayableLevel, String> {
        let level = PlayableLevel::load_from_path(path).map_err(|e| e.to_string())?;
        let mut base = if let Some(ref hf) = level.heightfield {
            let vx = TERRAIN_NX + 1;
            let vz = TERRAIN_NZ + 1;
            let mut sampled = Vec::with_capacity(vx * vz);
            for iz in 0..vz {
                let nz = iz as f32 / TERRAIN_NZ as f32;
                for ix in 0..vx {
                    let nx = ix as f32 / TERRAIN_NX as f32;
                    sampled.push(hf.sample_bilinear(nx, nz));
                }
            }
            SourceMesh::from_heightfield(
                vx,
                vz,
                &sampled,
                TERRAIN_WORLD_SIZE,
                level.terrain_height_scale.max(TERRAIN_HEIGHT_SCALE),
            )?
        } else {
            SourceMesh::terrain_grid(
                TERRAIN_NX,
                TERRAIN_NZ,
                TERRAIN_WORLD_SIZE,
                TERRAIN_HEIGHT_SCALE,
            )
        };
        let half = TERRAIN_WORLD_SIZE * 0.5;
        let cell_x = TERRAIN_WORLD_SIZE / TERRAIN_NX as f32;
        let cell_z = TERRAIN_WORLD_SIZE / TERRAIN_NZ as f32;
        let vx = TERRAIN_NX + 1;

        for stamp in &level.sculpt_stamps {
            if stamp.radius <= 1e-4 {
                continue;
            }
            let r2_max = stamp.radius * stamp.radius;
            let ix_min = (((stamp.center[0] - stamp.radius + half) / cell_x).floor() as isize)
                .clamp(0, TERRAIN_NX as isize) as usize;
            let ix_max = (((stamp.center[0] + stamp.radius + half) / cell_x).ceil() as isize)
                .clamp(0, TERRAIN_NX as isize) as usize;
            let iz_min = (((stamp.center[2] - stamp.radius + half) / cell_z).floor() as isize)
                .clamp(0, TERRAIN_NZ as isize) as usize;
            let iz_max = (((stamp.center[2] + stamp.radius + half) / cell_z).ceil() as isize)
                .clamp(0, TERRAIN_NZ as isize) as usize;
            for iz in iz_min..=iz_max {
                for ix in ix_min..=ix_max {
                    let idx = iz * vx + ix;
                    let dx = base.positions[idx][0] - stamp.center[0];
                    let dz = base.positions[idx][2] - stamp.center[2];
                    let d2 = dx * dx + dz * dz;
                    if d2 < r2_max {
                        let u = 1.0 - d2 / r2_max;
                        let w = u * u;
                        base.positions[idx][1] =
                            (base.positions[idx][1] + stamp.delta_y * w).clamp(-8.0, 36.0);
                    }
                }
            }
        }

        for iz in 0..=TERRAIN_NZ {
            let iz_d = iz.saturating_sub(1);
            let iz_u = (iz + 1).min(TERRAIN_NZ);
            let dz_span = ((iz_u - iz_d) as f32 * cell_z).max(1e-4);
            for ix in 0..=TERRAIN_NX {
                let ix_l = ix.saturating_sub(1);
                let ix_r = (ix + 1).min(TERRAIN_NX);
                let dx_span = ((ix_r - ix_l) as f32 * cell_x).max(1e-4);
                let hl = base.positions[iz * vx + ix_l][1];
                let hr = base.positions[iz * vx + ix_r][1];
                let hd = base.positions[iz_d * vx + ix][1];
                let hu = base.positions[iz_u * vx + ix][1];
                base.normals[iz * vx + ix] = normalize3([-(hr - hl) / dx_span, 1.0, -(hu - hd) / dz_span]);
            }
        }

        self.sculpt_positions = base.positions.clone();
        self.sculpt_normals = base.normals.clone();
        self.mutable_grid = MutableClusterGrid::with_chunks(base, TERRAIN_CHUNKS, TERRAIN_CHUNKS);

        let mut gi_grid = VoxelGiGrid::new(24, 12, 24, [-52.0, -2.0, -52.0], 4.5);
        if let Some(level0) = self.mutable_grid.dag.levels.first() {
            let leaf_bricks: Vec<VoxelBrickLod> = level0
                .cluster_ids
                .iter()
                .filter_map(|&cid| {
                    self.mutable_grid.dag.clusters[cid]
                        .voxel_brick_idx
                        .map(|bi| self.mutable_grid.dag.voxels[bi].clone())
                })
                .collect();
            gi_grid.inject_bricks(&leaf_bricks);
            gi_grid.propagate_sun_sky_bounce(
                [0.45, 0.85, 0.30],
                [2.4, 2.25, 1.95],
                [0.45, 0.65, 0.95],
                2,
            );
        }
        self.gi_grid = gi_grid;
        if let Some(ref mut vis) = self.gpu_vis {
            vis.upload_scene(&self.mutable_grid.dag, Some(&self.gi_grid));
        }

        self.sculpt_stamps = level.sculpt_stamps.clone();
        self.placed_entities = level.entities.clone();
        self.loaded_heightfield = level.heightfield.clone();
        self.next_entity_id = self
            .placed_entities
            .iter()
            .map(|e| e.id)
            .max()
            .unwrap_or(0)
            + 1;
        self.entity_undo_stack.clear();
        self.entity_redo_stack.clear();
        self.drag_entity_undo_pushed = false;
        self.selected_entity_id = None;
        self.playtest = None;

        let view = self.compute_camera_view();
        self.last_cut = self.mutable_grid.dag.select_cut(&view, &self.cut_config);
        self.last_level_status = format!("loaded {}", path.display());
        Ok(level)
    }

    pub fn toggle_playtest(&mut self) -> bool {
        if self.playtest.is_some() {
            self.playtest = None;
            return false;
        }
        let spawn = self
            .placed_entities
            .iter()
            .find(|e| e.kind == LevelEntityKind::PlayerSpawn)
            .map(|e| e.pos)
            .unwrap_or([0.0, self.sample_terrain_height(0.0, 0.0), 0.0]);
        let total_crystals = self
            .placed_entities
            .iter()
            .filter(|e| e.kind == LevelEntityKind::Crystal)
            .count();
        self.sculpt_mode = false;
        self.placement_tool = PlacementTool::Orbit;
        self.playtest = Some(PlaytestState {
            player_pos: spawn,
            player_yaw: 0.0,
            collected_ids: Vec::new(),
            active_entities: self.placed_entities.clone(),
            drone_phase: 0.0,
            total_crystals,
            distance_moved: 0.0,
        });
        true
    }

    pub fn step_playtest(&mut self, forward_input: f32, right_input: f32, dt: f32) -> bool {
        let Some(mut pie) = self.playtest.take() else {
            return false;
        };
        let dt = dt.clamp(0.0, 0.25);
        let cam = self.compute_camera_view();
        let fx = cam.forward[0];
        let fz = cam.forward[2];
        let flen = (fx * fx + fz * fz).sqrt().max(1e-4);
        let fwd_xz = [fx / flen, fz / flen];
        let right_xz = [-fwd_xz[1], fwd_xz[0]];

        let move_x = fwd_xz[0] * forward_input + right_xz[0] * right_input;
        let move_z = fwd_xz[1] * forward_input + right_xz[1] * right_input;
        let move_len = (move_x * move_x + move_z * move_z).sqrt();
        if move_len > 1e-4 && dt > 0.0 {
            let speed = 18.0_f32;
            let step = speed * dt;
            let half = TERRAIN_WORLD_SIZE * 0.5 - 1.0;
            let old_x = pie.player_pos[0];
            let old_z = pie.player_pos[2];
            pie.player_pos[0] = (old_x + (move_x / move_len) * step).clamp(-half, half);
            pie.player_pos[2] = (old_z + (move_z / move_len) * step).clamp(-half, half);
            pie.player_yaw = (move_x / move_len).atan2(move_z / move_len);
            let dx = pie.player_pos[0] - old_x;
            let dz = pie.player_pos[2] - old_z;
            pie.distance_moved += (dx * dx + dz * dz).sqrt();
        }
        pie.player_pos[1] = self.sample_terrain_height(pie.player_pos[0], pie.player_pos[2]);

        pie.drone_phase += dt;
        let drone_delta = 1.8 * dt;
        for ent in &mut pie.active_entities {
            if ent.kind == LevelEntityKind::PatrolDrone {
                let ang = pie.drone_phase * 2.2 + ent.id as f32;
                let half = TERRAIN_WORLD_SIZE * 0.5 - 1.0;
                ent.pos[0] = (ent.pos[0] + ang.cos() * drone_delta).clamp(-half, half);
                ent.pos[2] = (ent.pos[2] + ang.sin() * drone_delta).clamp(-half, half);
                ent.pos[1] = self.sample_terrain_height(ent.pos[0], ent.pos[2]);
            }
        }

        let px = pie.player_pos[0];
        let pz = pie.player_pos[2];
        let mut newly_collected = Vec::new();
        pie.active_entities.retain(|ent| {
            if ent.kind == LevelEntityKind::Crystal {
                let dx = ent.pos[0] - px;
                let dz = ent.pos[2] - pz;
                if dx * dx + dz * dz <= 9.0 {
                    newly_collected.push(ent.id);
                    return false;
                }
            }
            true
        });
        pie.collected_ids.extend(newly_collected);
        self.playtest = Some(pie);
        true
    }

    pub fn export_playable_level(&self, name: &str) -> PlayableLevel {
        let mut lvl = PlayableLevel::new(name);
        lvl.terrain_world_size = TERRAIN_WORLD_SIZE;
        lvl.terrain_height_scale = TERRAIN_HEIGHT_SCALE;
        lvl.player_spawn = self
            .placed_entities
            .iter()
            .find(|e| e.kind == LevelEntityKind::PlayerSpawn)
            .map(|e| e.pos)
            .unwrap_or([0.0, self.sample_terrain_height(0.0, 0.0), 0.0]);
        lvl.sculpt_stamps = self.sculpt_stamps.clone();
        lvl.entities = self.placed_entities.clone();
        lvl.heightfield = self.loaded_heightfield.clone();
        lvl
    }

    pub fn export_level_to_path(&self, path: &Path) -> Result<PlayableLevel, String> {
        let level = self.export_playable_level("studio_authored");
        level.save_to_path(path).map_err(|e| e.to_string())?;
        Ok(level)
    }

    pub fn export_and_launch_level(&mut self) -> Result<PathBuf, String> {
        let out_path = resolve_studio_level_path();
        let _ = self.export_level_to_path(&out_path)?;
        if let Ok(cur_exe) = std::env::current_exe()
            && let Some(dir) = cur_exe.parent()
        {
            let game_name = if cfg!(windows) {
                "broadsword-game.exe"
            } else {
                "broadsword-game"
            };
            let game_exe = dir.join(game_name);
            if game_exe.is_file() {
                match Command::new(&game_exe).arg("--level").arg(&out_path).spawn() {
                    Ok(_) => {
                        self.last_level_status = format!("launched {}", game_exe.display());
                        return Ok(out_path);
                    }
                    Err(e) => {
                        self.last_level_status = format!("saved {}, spawn err: {e}", out_path.display());
                        return Ok(out_path);
                    }
                }
            }
        }
        self.last_level_status = format!("exported {}", out_path.display());
        Ok(out_path)
    }

    fn sample_terrain_height(&self, x: f32, z: f32) -> f32 {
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

        let h00 = self.sculpt_positions[iz * vx + ix][1];
        let h10 = self.sculpt_positions[iz * vx + ix + 1][1];
        let h01 = self.sculpt_positions[(iz + 1) * vx + ix][1];
        let h11 = self.sculpt_positions[(iz + 1) * vx + ix + 1][1];
        let hx0 = h00 + (h10 - h00) * fx;
        let hx1 = h01 + (h11 - h01) * fx;
        hx0 + (hx1 - hx0) * fz
    }

    fn intersect_terrain_ray(&self, eye: [f32; 3], dir: [f32; 3]) -> Option<(f32, f32)> {
        let half = TERRAIN_WORLD_SIZE * 0.5;
        let mut t_enter = 0.2_f32;
        let mut t_exit = (self.camera_distance() * 2.5).max(500.0);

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
        if eye[1] + dir[1] * prev_t <= self.sample_terrain_height(px0, pz0) {
            return Some((px0, pz0));
        }

        for s in 1..=steps {
            let cur_t = t_enter + dt * s as f32;
            let px = eye[0] + dir[0] * cur_t;
            let py = eye[1] + dir[1] * cur_t;
            let pz = eye[2] + dir[2] * cur_t;
            if py <= self.sample_terrain_height(px, pz) {
                let mut lo = prev_t;
                let mut hi = cur_t;
                for _ in 0..8 {
                    let mid = 0.5 * (lo + hi);
                    let mx = eye[0] + dir[0] * mid;
                    let my = eye[1] + dir[1] * mid;
                    let mz = eye[2] + dir[2] * mid;
                    if my <= self.sample_terrain_height(mx, mz) {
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

        // Grazing fallback: intersect mid-elevation plane y = 7.0 if inside terrain XZ bounds.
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

    pub fn active_preset(&self) -> &StudioPreset {
        self.presets
            .iter()
            .find(|p| p.id == self.active_studio)
            .expect("all 9 studio presets registered")
    }

    pub fn framebuffer(&self) -> &StudioFramebuffer {
        &self.framebuffer
    }

    pub fn select_studio(&mut self, studio: StudioId) {
        let mode = self
            .presets
            .iter()
            .find(|p| p.id == studio)
            .map(|p| p.default_mode)
            .expect("valid studio preset");
        self.workspace.switch_mode(mode);
        self.active_studio = studio;
    }

    pub fn run_active_preset(&mut self) -> Result<WorkflowOutcome, String> {
        let outcome = execute_studio_preset(&mut self.workspace, self.active_studio)?;
        self.last_outcome = Some(outcome.clone());
        self.verify_invariants()?;
        Ok(outcome)
    }

    pub fn handle_click(&mut self, x: i32, y: i32) -> Option<StudioId> {
        let hit = hit_test_tab(x, y)?;
        self.select_studio(hit);
        Some(hit)
    }

    /// Processes a single window host event. Returns `Ok(false)` when close is requested.
    pub fn handle_event(&mut self, ev: HostEvent) -> Result<bool, String> {
        match ev {
            HostEvent::Close => return Ok(false),
            HostEvent::SelectStudio(studio) => {
                self.select_studio(studio);
            }
            HostEvent::Click { x, y } => {
                let _ = self.handle_click(x, y);
            }
            HostEvent::ViewportPointerDown {
                x,
                y,
                right_button,
                shift,
            } => {
                self.drag_entity_undo_pushed = false;
                if self.adaptive_enabled && point_in_viewport(x, y) {
                    let (norm_x, norm_y) = viewport_norm_coords(x, y);
                    match self.placement_tool {
                        PlacementTool::PlaceCrystal if !right_button => {
                            let _ = self.place_entity_at_norm(norm_x, norm_y, LevelEntityKind::Crystal);
                        }
                        PlacementTool::PlaceDrone if !right_button => {
                            let _ = self.place_entity_at_norm(norm_x, norm_y, LevelEntityKind::PatrolDrone);
                        }
                        PlacementTool::PlaceSpawn if !right_button => {
                            let _ = self.place_entity_at_norm(norm_x, norm_y, LevelEntityKind::PlayerSpawn);
                        }
                        PlacementTool::PlaceProp if !right_button => {
                            let _ = self.place_entity_at_norm(norm_x, norm_y, LevelEntityKind::Prop);
                        }
                        PlacementTool::Sculpt => {
                            let raise = !right_button && !shift;
                            let _ = self.apply_sculpt_brush(norm_x, norm_y, raise);
                        }
                        PlacementTool::Orbit if !self.sculpt_mode && !right_button && self.playtest.is_none() => {
                            let _ = self.select_entity_at_norm(norm_x, norm_y);
                        }
                        _ if self.sculpt_mode => {
                            let raise = !right_button && !shift;
                            let _ = self.apply_sculpt_brush(norm_x, norm_y, raise);
                        }
                        _ => {}
                    }
                }
            }
            HostEvent::Undo => {
                let _ = self.undo_entity_edit();
            }
            HostEvent::Redo => {
                let _ = self.redo_entity_edit();
            }
            HostEvent::DeleteSelected => {
                let _ = self.delete_selected_entity();
            }
            HostEvent::SaveLevel => {
                let out_path = resolve_studio_level_path();
                let _ = self.export_level_to_path(&out_path)?;
                self.last_level_status = format!("saved {}", out_path.display());
            }
            HostEvent::LoadLevel => {
                let out_path = resolve_studio_level_path();
                if out_path.is_file() {
                    let _ = self.load_level_from_path(&out_path)?;
                }
            }
            HostEvent::TogglePlaytest => {
                let _ = self.toggle_playtest();
            }
            HostEvent::PlaytestMove { forward, right } => {
                let _ = self.step_playtest(forward, right, 0.16);
            }
            HostEvent::ViewportPointerDrag {
                x,
                y,
                dx,
                dy,
                right_button,
                shift,
            } => {
                if (self.sculpt_mode || self.placement_tool == PlacementTool::Sculpt)
                    && !right_button
                    && self.adaptive_enabled
                {
                    if point_in_viewport(x, y) {
                        let (norm_x, norm_y) = viewport_norm_coords(x, y);
                        let _ = self.apply_sculpt_brush(norm_x, norm_y, !shift);
                    }
                } else if shift
                    && !right_button
                    && self.placement_tool == PlacementTool::Orbit
                    && !self.sculpt_mode
                    && self.playtest.is_none()
                    && self.selected_entity_id.is_some()
                    && self.adaptive_enabled
                {
                    if point_in_viewport(x, y) {
                        let (norm_x, norm_y) = viewport_norm_coords(x, y);
                        let push_undo = !self.drag_entity_undo_pushed;
                        if self.move_selected_entity_to_norm(norm_x, norm_y, push_undo) {
                            self.drag_entity_undo_pushed = true;
                        }
                    }
                } else if dx != 0 || dy != 0 {
                    self.orbit_yaw += dx as f32 * 0.008;
                    self.orbit_pitch = (self.orbit_pitch + dy as f32 * 0.008).clamp(-1.25, 1.25);
                }
            }
            HostEvent::OrbitDelta { dyaw, dpitch } => {
                self.orbit_yaw += dyaw;
                self.orbit_pitch = (self.orbit_pitch + dpitch).clamp(-1.25, 1.25);
            }
            HostEvent::ZoomFactor(factor) => {
                if factor.is_finite() && factor > 0.0 {
                    self.camera_zoom = (self.camera_zoom * factor).clamp(ZOOM_MIN, ZOOM_MAX);
                }
            }
            HostEvent::ToggleAdaptive => {
                self.adaptive_enabled = !self.adaptive_enabled;
            }
            HostEvent::CycleAdaptiveViz => {
                self.adaptive_viz = self.adaptive_viz.next();
            }
            HostEvent::ToggleSculptMode => {
                self.sculpt_mode = !self.sculpt_mode;
                self.placement_tool = if self.sculpt_mode {
                    PlacementTool::Sculpt
                } else {
                    PlacementTool::Orbit
                };
            }
            HostEvent::CyclePlacementTool => {
                self.placement_tool = self.placement_tool.next();
                self.sculpt_mode = self.placement_tool == PlacementTool::Sculpt;
            }
            HostEvent::ExportAndPlayLevel => {
                let _ = self.export_and_launch_level()?;
            }
            HostEvent::ToggleGpuVisBuffer => {
                if self.gpu_vis.is_some() {
                    self.use_gpu_visbuffer = !self.use_gpu_visbuffer;
                } else {
                    self.use_gpu_visbuffer = false;
                }
            }
            HostEvent::RunPreset => {
                let _ = self.run_active_preset()?;
            }
            HostEvent::TogglePause => {
                self.paused = !self.paused;
            }
        }
        Ok(true)
    }

    pub fn verify_invariants(&self) -> Result<(), String> {
        if self.workspace.context.core_copies != 0 {
            return Err(format!(
                "zero-copy studio invariant failed: core_copies={} (expected 0)",
                self.workspace.context.core_copies
            ));
        }
        let expected_mode = self.active_preset().default_mode;
        if self.workspace.active_mode != expected_mode {
            return Err(format!(
                "studio mode mismatch: active_mode={:?} expected={:?}",
                self.workspace.active_mode, expected_mode
            ));
        }
        Ok(())
    }

    pub fn step_and_render(&mut self) -> Result<u64, String> {
        if self.corrupt_mode {
            self.workspace.context.core_copies += 1;
        }
        self.verify_invariants()?;
        if !self.paused && self.playtest.is_none() {
            self.orbit_yaw += 0.04;
        }
        if self.playtest.is_some() {
            let _ = self.step_playtest(0.0, 0.0, 1.0 / 60.0);
        }
        self.frame_index += 1;

        let camera_view = self.compute_camera_view();
        self.last_cut = self
            .mutable_grid
            .dag
            .select_cut(&camera_view, &self.cut_config);

        self.gpu_rgba_scratch.clear();
        if self.adaptive_enabled
            && self.use_gpu_visbuffer
            && let Some(ref vis) = self.gpu_vis
        {
            let vis_mode = match self.adaptive_viz {
                AdaptiveVizMode::LitGi => VisDebugMode::Shaded,
                AdaptiveVizMode::ClusterIds => VisDebugMode::ClusterIds,
                AdaptiveVizMode::VoxelFarField => VisDebugMode::VoxelBricks,
                AdaptiveVizMode::GiRadiance => VisDebugMode::GiRadiance,
            };
            if let Ok(pixels) = vis.render(
                &camera_view,
                &self.last_cut,
                vis_mode,
                VIEWPORT_3D_W,
                VIEWPORT_3D_H,
            ) {
                self.gpu_rgba_scratch = pixels;
            }
        }

        let preset = self
            .presets
            .iter()
            .find(|p| p.id == self.active_studio)
            .expect("preset exists")
            .clone();
        let mounted = self.workspace.mounted_modes();
        let gpu_rgba = if !self.gpu_rgba_scratch.is_empty() {
            Some(self.gpu_rgba_scratch.as_slice())
        } else {
            None
        };
        let state = ViewportRenderState {
            active_studio: self.active_studio,
            active_mode: self.workspace.active_mode,
            preset: &preset,
            asset_count: self.workspace.context.doc.db.asset_count(),
            core_copies: self.workspace.context.core_copies,
            mounted_modes: &mounted,
            last_outcome: self.last_outcome.as_ref(),
            orbit_yaw: self.orbit_yaw,
            orbit_pitch: self.orbit_pitch,
            paused: self.paused,
            frame_index: self.frame_index,
            adaptive_enabled: self.adaptive_enabled,
            adaptive_viz: self.adaptive_viz,
            use_gpu_visbuffer: self.use_gpu_visbuffer,
            gpu_backend_label: &self.gpu_backend_label,
            gpu_rgba,
            sculpt_mode: self.sculpt_mode,
            placement_tool_label: self.placement_tool.label(),
            placed_entity_count: self.placed_entities.len(),
            placed_entities: &self.placed_entities,
            selected_entity_id: self.selected_entity_id,
            playtest_overlay: self.playtest.as_ref().map(|pie| PlaytestOverlay {
                player_pos: pie.player_pos,
                collected: pie.collected_ids.len(),
                total_crystals: pie.total_crystals,
                active_entities: &pie.active_entities,
            }),
            sculpt_refit_count: self.sculpt_refit_count,
            last_refit_us: self.last_refit_us,
            camera_zoom: self.camera_zoom,
            camera_dist: self.camera_distance(),
            dag: &self.mutable_grid.dag,
            gi_grid: &self.gi_grid,
            cut: &self.last_cut,
            camera_view: &camera_view,
        };
        render_studio_frame(&mut self.framebuffer, &state);
        Ok(self.framebuffer.fnv1a_hash())
    }
}

fn resolve_studio_level_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("BROADSWORD_SCRATCH_DIR") {
        let p = PathBuf::from(dir);
        if p.is_dir() {
            return p.join("studio-level.bslevel");
        }
    }
    if let Ok(mut cur) = std::env::current_dir() {
        for _ in 0..8 {
            let scratch = cur.join("scratch");
            if scratch.is_dir() {
                return scratch.join("studio-level.bslevel");
            }
            if !cur.pop() {
                break;
            }
        }
    }
    std::env::temp_dir().join("studio-level.bslevel")
}

fn viewport_norm_coords(x: i32, y: i32) -> (f32, f32) {
    let nx = ((x - VIEWPORT_RECT.0) as f32 + 0.5) / VIEWPORT_RECT.2 as f32;
    let ny = ((y - VIEWPORT_RECT.1) as f32 + 0.5) / VIEWPORT_RECT.3 as f32;
    (nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0))
}

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let l2 = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if l2 > 1e-12 && l2.is_finite() {
        let inv = 1.0 / l2.sqrt();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        [0.0, 1.0, 0.0]
    }
}

fn cross3(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn viewport_ray_dir(view: &CameraView, norm_x: f32, norm_y: f32) -> [f32; 3] {
    let f = normalize3(view.forward);
    let world_up = if f[1].abs() > 0.99 {
        [0.0, 0.0, 1.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let right = normalize3(cross3(f, world_up));
    let up = cross3(right, f);
    let tan_half_v = (view.fov_y_rad.clamp(0.05, 3.0) * 0.5).tan().max(1e-4);
    let aspect = (VIEWPORT_3D_W.max(1) as f32) / (VIEWPORT_3D_H.max(1) as f32);
    let tan_half_h = tan_half_v * aspect;
    let ndc_x = norm_x * 2.0 - 1.0;
    let ndc_y = 1.0 - norm_y * 2.0;
    normalize3([
        f[0] + right[0] * (ndc_x * tan_half_h) + up[0] * (ndc_y * tan_half_v),
        f[1] + right[1] * (ndc_x * tan_half_h) + up[1] * (ndc_y * tan_half_v),
        f[2] + right[2] * (ndc_x * tan_half_h) + up[2] * (ndc_y * tan_half_v),
    ])
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmokeReport {
    pub frames: usize,
    pub studios_visited: usize,
    pub distinct_hashes: usize,
    pub core_copies: usize,
    pub adaptive_source_tris: usize,
    pub max_far_voxels: usize,
    pub sculpt_refits: u64,
    pub gpu_active: bool,
    pub last_uri: String,
}

/// Runs an off-screen Win32 window smoke session cycling through all 9 studios
/// while exercising GPU VisBuffer rendering, `U` CPU/GPU toggling, live terrain
/// sculpting (`apply_sculpt_brush`), and `camera_zoom` (near -> mid -> far).
pub fn run_smoke_session(frames: usize, corrupt: bool) -> Result<SmokeReport, String> {
    if frames == 0 {
        return Err("smoke session requires frames >= 1".to_string());
    }
    let mut window = Win32Window::open(
        "Broadsword Studio (Smoke)",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::OffScreen,
    )?;
    let mut app = DesktopStudioApp::with_corrupt(corrupt);
    let mut hashes = BTreeSet::new();
    let mut studios = BTreeSet::new();
    let mut max_far_voxels = 0usize;
    let viz_cycle = [
        AdaptiveVizMode::LitGi,
        AdaptiveVizMode::ClusterIds,
        AdaptiveVizMode::VoxelFarField,
    ];

    // Exercise live interactive sculpt + partial dirty-cluster GPU upload with pixel-change check.
    if !corrupt {
        app.paused = true;
        app.camera_zoom = 0.65;
        let _ = app.run_active_preset()?;
        let _ = app.step_and_render()?;
        let pre_vp: Vec<u32> = {
            let fb = app.framebuffer();
            let w = fb.width();
            let px = fb.pixels();
            let (vx, vy, vw, vh) = (
                VIEWPORT_RECT.0 as usize,
                VIEWPORT_RECT.1 as usize,
                VIEWPORT_RECT.2 as usize,
                (VIEWPORT_RECT.3 - 36).max(1) as usize,
            );
            (vy..vy + vh)
                .flat_map(|row| px[row * w + vx..row * w + vx + vw].iter().copied())
                .collect()
        };
        assert!(app.handle_event(HostEvent::ToggleSculptMode)?);
        if !app.sculpt_mode {
            return Err("S key toggle did not enable sculpt_mode".to_string());
        }
        if !app.apply_sculpt_brush(0.5, 0.5, true) {
            return Err("sculpt brush failed to intersect terrain center".to_string());
        }
        let _ = app.step_and_render()?;
        let changed_vp = {
            let fb = app.framebuffer();
            let w = fb.width();
            let px = fb.pixels();
            let (vx, vy, vw, vh) = (
                VIEWPORT_RECT.0 as usize,
                VIEWPORT_RECT.1 as usize,
                VIEWPORT_RECT.2 as usize,
                (VIEWPORT_RECT.3 - 36).max(1) as usize,
            );
            (vy..vy + vh)
                .flat_map(|row| px[row * w + vx..row * w + vx + vw].iter().copied())
                .zip(pre_vp.iter().copied())
                .filter(|(a, b)| a != b)
                .count()
        };
        if changed_vp < 50 {
            return Err(format!(
                "sculpt brush refit did not visibly change 3D viewport pixels (changed={changed_vp})"
            ));
        }
        assert!(app.handle_event(HostEvent::ToggleSculptMode)?);
        app.paused = false;
    }

    for i in 0..frames {
        for ev in window.pump() {
            if !app.handle_event(ev)? {
                return Err("smoke window closed prematurely".to_string());
            }
        }
        if i == 1 && app.gpu_vis.is_some() {
            // Toggle U -> CPU fallback for one frame.
            let _ = app.handle_event(HostEvent::ToggleGpuVisBuffer)?;
        } else if i == 2 && app.gpu_vis.is_some() {
            // Toggle U -> back to GPU VisBuffer.
            let _ = app.handle_event(HostEvent::ToggleGpuVisBuffer)?;
        }

        let studio = STUDIO_ORDER[i % STUDIO_ORDER.len()];
        app.select_studio(studio);
        let t = if frames > 1 {
            i as f32 / (frames - 1) as f32
        } else {
            0.0
        };
        app.camera_zoom = 0.6_f32 * (ZOOM_MAX / 0.6_f32).powf(t);
        app.adaptive_viz = viz_cycle[i % viz_cycle.len()];

        let outcome = app.run_active_preset()?;
        if outcome.studio != studio {
            return Err(format!(
                "workflow studio mismatch: got {:?}, expected {:?}",
                outcome.studio, studio
            ));
        }
        let hash = app.step_and_render()?;
        window.present(app.framebuffer())?;
        hashes.insert(hash);
        studios.insert(studio);
        max_far_voxels = max_far_voxels.max(app.last_cut.voxel_bricks.len());
    }

    if app.sculpt_refit_count == 0 {
        return Err("expected sculpt_refit_count > 0 after smoke session".to_string());
    }
    app.verify_invariants()?;
    let last_uri = app
        .last_outcome
        .as_ref()
        .map(|o| o.artifact_uri.clone())
        .unwrap_or_default();
    Ok(SmokeReport {
        frames,
        studios_visited: studios.len(),
        distinct_hashes: hashes.len(),
        core_copies: app.workspace.context.core_copies,
        adaptive_source_tris: app.mutable_grid.dag.source_tri_count,
        max_far_voxels,
        sculpt_refits: app.sculpt_refit_count,
        gpu_active: app.use_gpu_visbuffer,
        last_uri,
    })
}

/// Opens the interactive visible `1280 x 720` Broadsword Studio desktop window.
pub fn run_interactive() -> Result<(), String> {
    run_interactive_with_level(None)
}

/// Opens the interactive `1280 x 720` Broadsword Studio window, optionally preloading a `.bslevel`.
pub fn run_interactive_with_level(level_path: Option<&Path>) -> Result<(), String> {
    let mut window = Win32Window::open(
        "Broadsword Studio",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::Normal,
    )?;
    let mut app = DesktopStudioApp::new();
    if let Some(p) = level_path {
        let _ = app.load_level_from_path(p)?;
    }
    let _ = app.run_active_preset()?;

    while window.is_open() {
        for ev in window.pump() {
            if !app.handle_event(ev)? {
                return Ok(());
            }
        }
        let _ = app.step_and_render()?;
        window.present(app.framebuffer())?;
        std::thread::sleep(Duration::from_millis(16));
    }
    Ok(())
}
