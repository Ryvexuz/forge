//! Broadsword Studio desktop application host (`groups/shell/desktop-studio`).

pub mod viewport;
pub mod win32_host;

use std::collections::BTreeSet;
use std::time::Duration;

use adaptive_geom::{
    CameraView, ClusterDag, CutConfig, CutSelection, SourceMesh, VoxelBrickLod, VoxelGiGrid,
};
use studio_shell::{
    StudioId, StudioMode, StudioPreset, StudioWorkspace, WorkflowOutcome, all_studio_presets,
    execute_studio_preset,
};
pub use viewport::AdaptiveVizMode;
use viewport::{
    STUDIO_ORDER, StudioFramebuffer, VIEWPORT_3D_H, VIEWPORT_3D_W, VIEWPORT_HEIGHT, VIEWPORT_WIDTH,
    ViewportRenderState, hit_test_tab, render_studio_frame,
};
use win32_host::{HostEvent, Placement, Win32Window};

pub const ZOOM_MIN: f32 = 0.25;
pub const ZOOM_MAX: f32 = 18.0;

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
    pub camera_zoom: f32,
    pub dag: ClusterDag,
    pub gi_grid: VoxelGiGrid,
    pub cut_config: CutConfig,
    pub last_cut: CutSelection,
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
        let terrain = SourceMesh::terrain_grid(48, 48, 96.0, 14.0);
        let canopy = SourceMesh::canopy_forest(28, 42);
        let dag = ClusterDag::build_multi(&[&terrain, &canopy]);
        let mut gi_grid = VoxelGiGrid::new(24, 12, 24, [-52.0, -2.0, -52.0], 4.5);
        if let Some(level0) = dag.levels.first() {
            let leaf_bricks: Vec<VoxelBrickLod> = level0
                .cluster_ids
                .iter()
                .filter_map(|&cid| {
                    dag.clusters[cid]
                        .voxel_brick_idx
                        .map(|bi| dag.voxels[bi].clone())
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
            camera_zoom: 1.0,
            dag,
            gi_grid,
            cut_config,
            last_cut: CutSelection::default(),
            framebuffer: StudioFramebuffer::new(VIEWPORT_WIDTH, VIEWPORT_HEIGHT),
            corrupt_mode,
        };
        let view = app.compute_camera_view();
        app.last_cut = app.dag.select_cut(&view, &app.cut_config);
        app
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
        if !self.paused {
            self.orbit_yaw += 0.04;
        }
        self.frame_index += 1;

        let camera_view = self.compute_camera_view();
        self.last_cut = self.dag.select_cut(&camera_view, &self.cut_config);

        let preset = self
            .presets
            .iter()
            .find(|p| p.id == self.active_studio)
            .expect("preset exists")
            .clone();
        let mounted = self.workspace.mounted_modes();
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
            camera_zoom: self.camera_zoom,
            camera_dist: self.camera_distance(),
            dag: &self.dag,
            gi_grid: &self.gi_grid,
            cut: &self.last_cut,
            camera_view: &camera_view,
        };
        render_studio_frame(&mut self.framebuffer, &state);
        Ok(self.framebuffer.fnv1a_hash())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmokeReport {
    pub frames: usize,
    pub studios_visited: usize,
    pub distinct_hashes: usize,
    pub core_copies: usize,
    pub adaptive_source_tris: usize,
    pub max_far_voxels: usize,
    pub last_uri: String,
}

/// Runs an off-screen Win32 window smoke session cycling through all 9 studios
/// while sweeping `camera_zoom` (near -> mid -> far) and `adaptive_viz` modes.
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

    for i in 0..frames {
        for ev in window.pump() {
            if !app.handle_event(ev)? {
                return Err("smoke window closed prematurely".to_string());
            }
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
        adaptive_source_tris: app.dag.source_tri_count,
        max_far_voxels,
        last_uri,
    })
}

/// Opens the interactive visible `1280 x 720` Broadsword Studio desktop window.
pub fn run_interactive() -> Result<(), String> {
    let mut window = Win32Window::open(
        "Broadsword Studio",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::Normal,
    )?;
    let mut app = DesktopStudioApp::new();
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
