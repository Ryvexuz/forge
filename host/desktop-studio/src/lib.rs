//! Broadsword Studio desktop application host (`groups/shell/desktop-studio`).

pub mod agent_model_bridge;
pub mod agent_stdio;
pub mod asset_gen;
pub mod asset_lineage_bridge;
pub mod asset_live_sync;
pub mod audio_game_bridge;
pub mod background_jobs;
mod background_render;
pub mod cad_assembly_bom_bridge;
pub mod cad_sketch_cam;
pub mod cad_workspace;
pub mod capability_pipeline;
pub mod compositing;
pub mod control_sim_bridge;
pub mod crash_agent;
pub mod crash_cad;
pub mod crash_race_host;
pub mod daw_workspace;
pub mod dcc_character_bridge;
pub mod dcc_lookdev;
pub mod dcc_stage;
pub mod debug_panel;
pub mod dev_editor;
pub mod dev_intel_bridge;
pub mod dev_jobs;
mod dev_session;
mod audio_mix;
pub mod eda_cad_thermal_bridge;
mod eda_project;
pub mod eda_board_doc;
pub mod engineering_project;
pub mod game_bundle_bridge;
pub mod game_preview;
pub mod geo_real_import;
pub mod geo_terrain_bridge;
pub mod graph_kinds_host;
pub mod habit_editor;
mod iw5_script;
mod iw6_script;
pub mod live_viewport;
pub mod lookdev_turntable;
mod material_graph;
pub mod material_graph_session;
mod material_panel;
mod media_export;
mod media_cut;
pub mod media_delivery;
pub mod media_mograph_bridge;
pub mod media_workspace;
pub mod orchard;
pub mod model_agent;
mod model_editor;
pub mod modes_ui;
pub mod motor_panel;
pub mod pbr_texture_bridge;
pub mod sim_notebook;
pub mod sim_suite_panel;
pub mod study_panel;
mod study_cam;
mod exit_prompt;
pub mod project_docs;
mod project_lifecycle;
pub mod pen_input;
pub mod physics_sandbox_bridge;
pub mod reflect_inspector;
pub mod sculpt;
pub mod session;
pub mod sim_field_bridge;
pub mod shell_context;
pub mod studio_audio;
pub mod studio_shell;
pub mod ui_compositor;
pub mod viewport;
pub mod win32_host;
pub mod nle_delivery_bridge;
pub mod cad_fem_bridge;
pub mod dcc_lod_bridge;
pub mod sim_matrix_sweep_bridge;
pub mod crash_telemetry_bridge;
pub mod image_color_sheet_bridge;
pub mod audio_spectral_bridge;
pub mod dev_diagnostics_bridge;
pub mod iw7_script;
pub mod destruction_fracture_bridge;
pub mod fluid_sim_bridge;
pub mod adaptive_render_bridge;
pub mod crash_race_bridge;
pub mod crash_io_bridge;
pub mod sculpt_path_tracer_bridge;
pub mod gis_cam_bridge;
pub mod daw_mixdown_bridge;
pub mod iw8_script;
mod app;
mod asset_merge;
mod bridge_jobs;
mod bridge_support;
mod live_adapters;
mod live_script;
mod script_lexer;
mod verb_registry;

#[cfg(test)]
#[path = "../tests/scratch/mod.rs"]
mod scratch;

pub use capability_pipeline::CapabilityPipeline;
pub use project_lifecycle::StudioDoc;

pub use session::{
    GAME_EXE_PACKAGE_NAME, JsonValue, LAUNCHER_SCRIPT_NAME, LatencyCsvLogger, LatencyCsvReport,
    ProceduralTextureGraph, STUDIO_EXE_NAME, StudioSessionData, analyze_latency_csv_path,
    analyze_latency_csv_text, fnv1a64, json_escape, parse_json, verify_portable_game_package,
};

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use adaptive_geom::{
    CameraView, ClusterDag, CutConfig, CutSelection, DagScene, MutableClusterGrid,
    ParametricSolidKind, SourceMesh, VoxelBrickLod, VoxelGiGrid,
};
use background_jobs::BackgroundComputePool;
use editor_shell::viewport_state::{
    TransformGizmoMode, ViewportAovMode, ViewportInspectorState, ViewportQualityMode,
};
use live_viewport::{LiveViewportEngine, StudioAssetSync, decode_ppm_rgba8};
use foundation::trace;
use gpu::visbuffer::{GpuDagCutStats, GpuVisBufferRenderer, VisDebugMode};
use window_input::latency::{Clock, LatencyRecorder, QpcClock};
use crate::studio_audio::StudioAudioOut;
use live_link::{export_binary_stl_bytes, export_glb_textured_bytes, import_glb_mesh_bytes};
use mediaio::export_rgba_png_bytes;
use live_link::level::{
    LevelBiome, LevelEntity, LevelEntityKind, PlayableLevel, SculptStamp, TerrainHeightfield,
};
use crate::studio_shell::{
    StudioAction, StudioId, StudioMode, StudioPreset, StudioWorkspace, WorkflowOutcome,
    all_studio_presets, apply_studio_action, execute_studio_preset,
};

use timeline::anim::AnimationDriver;
use timeline::audio::{AudioDriver, tone};
use timeline::driver::TrackDriver;
use timeline::edit::{Edit, UndoStack};
use timeline::time::{Rate, TICKS_PER_SECOND, Time};
use timeline::track::{Channel, Clip, Interp, Keyframe, Timeline, Track};
use timeline::video::VideoDriver;
use timeline::view::TimelineView;

use modes_ui::{
    ModeUiAction, TimelineDriverSample, hit_test_mode_ui_in, resolve_forge_and_repo_roots,
    resolve_scratch_file,
};
pub use sculpt::{
    BRUSH_RADIUS_DEFAULT, BRUSH_RADIUS_MAX, BRUSH_RADIUS_MIN, BRUSH_STRENGTH_DEFAULT,
    BRUSH_STRENGTH_MAX, BRUSH_STRENGTH_MIN, EditOp, SculptBrush,
};
use sculpt::{
    MAX_ENTITY_UNDO_STEPS, MAX_SCULPT_UNDO_STEPS, SculptSnapshot, TERRAIN_CHUNKS,
    TERRAIN_HEIGHT_SCALE, TERRAIN_NX, TERRAIN_NZ, TERRAIN_WORLD_SIZE, apply_brush_at_world,
    intersect_terrain_ray, normalize3, restore_sculpt_snapshot, sample_terrain_height,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisBufferSceneSource {
    Terrain,
    ImportedMesh,
}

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

pub(crate) type OcctCadVisCacheKey = (cad_workspace::OcctBrepPreset, [u32; 3], u32);

pub(crate) struct CachedOcctCadVisMesh {
    key: OcctCadVisCacheKey,
    name: String,
    mesh: SourceMesh,
}

pub struct DesktopStudioApp {
    close_prompt: exit_prompt::Prompt,
    debug: Option<Box<debug_panel::DebugPanel>>,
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
    pub use_gpu_two_pass: bool,
    pub vis_scene_source: VisBufferSceneSource,
    pub last_gpu_cut_stats: Option<GpuDagCutStats>,
    pub active_instanced_scene: Option<DagScene>,
    pub imported_dag: Option<ClusterDag>,
    imported_focus: Option<([f32; 3], f32)>,
    pub sculpt_mode: bool,
    pub brush: SculptBrush,
    pub placement_tool: PlacementTool,
    pub sculpt_stamps: Vec<SculptStamp>,
    pub placed_entities: Vec<LevelEntity>,
    pub loaded_heightfield: Option<TerrainHeightfield>,
    pub active_biome: LevelBiome,
    pub selected_entity_id: Option<u64>,
    entity_undo_stack: Vec<Vec<LevelEntity>>,
    entity_redo_stack: Vec<Vec<LevelEntity>>,
    sculpt_undo_stack: Vec<SculptSnapshot>,
    sculpt_redo_stack: Vec<SculptSnapshot>,
    edit_undo_stack: Vec<EditOp>,
    edit_redo_stack: Vec<EditOp>,
    drag_entity_undo_pushed: bool,
    sculpt_drag_active: bool,
    drag_sculpt_undo_pushed: bool,
    pub playtest: Option<PlaytestState>,
    saved_copper: Option<String>,
    eda_board_doc: Option<eda_board_doc::EdaBoardDocument>,
    mix: Option<audio_mix::AudioMix>,
    last_mix: Option<PathBuf>,
    daw_ws: Option<Box<daw_workspace::DawWorkspace>>,
    cut_editor: Option<media_cut::CutEditor>,
    last_cut_dir: Option<PathBuf>,
    pub(crate) media_workspace: Option<Box<media_workspace::LiveMedia>>,
    pub(crate) cad_part: Option<cad_workspace::ActiveCadPart>,
    notebook: Option<sim_notebook::Editor>,
    last_notebook: Option<PathBuf>,
    study: study_panel::StudyPanel,
    game_preview: Option<Box<game_preview::GamePreview>>,
    habit: Option<Box<habit_editor::Editor>>,
    pub pie_audio_trigger: Option<u8>,
    pub hero_anim_playing: bool,
    pub hero_anim_phase: f32,
    pub hero_mesh_active: bool,
    pub sun_angle_idx: usize,
    pub pen_pressure: f32,
    pub pen_active: bool,
    pointer: pen_input::PointerState,
    pub last_input_latency_ms: f32,
    pub max_input_latency_ms: f32,
    pub input_latency_samples: u64,
    pub proc_graph: ProceduralTextureGraph,
    graph_draft: Option<nodegraph::document::GraphDocument>,
    /// Scalar `math.*` graph edited with the `math_graph_*` verbs (saved as the
    /// `math_graph` project document).
    math_graph: Option<graph_kinds_host::MathGraph>,
    /// Linked-group versions recorded by `graph_linked_scan`, compared by
    /// `graph_linked_stale`.
    linked_baseline: Option<nodegraph::linked::LinkedInstanceIndex>,
    material_panel: material_panel::Panel,
    /// Asset-generation panel controller and the provider profiles saved with the project.
    asset_gen: asset_gen::studio::AssetGenHost,
    /// Timings of the IW5 bridge verbs run this session, profiled by
    /// `dev_intel_snapshot`.
    iw5_bridge_spans: Vec<dev_intel_bridge::SpanSampleInput>,
    /// Changes on a full material restore even if the saved ID and version repeat.
    pub material_generation: u64,
    pub timeline_view: TimelineView,
    pub(crate) timeline_undo: UndoStack,
    pub(crate) media_history: shell_context::MediaHistory,
    pub timeline_sample: TimelineDriverSample,
    next_entity_id: u64,
    pub last_level_status: String,
    pub last_step_export_path: Option<PathBuf>,
    authored_level_name: Option<String>,
    imported_glb_bytes: Option<Vec<u8>>,
    imported_mesh_source: Option<(String, SourceMesh)>,
    model: Option<sculpt_model::model_scene::ModelScene>,
    model_saved: Option<(PathBuf, String)>,
    // A project snapshot is a recovery point, never permission to replace a .model file.
    project_model_digest: std::cell::Cell<Option<[u8; 32]>>,
    session_files: session::storage::Projects,
    project: project_lifecycle::ProjectState,
    model_visible: bool,
    cli_level_input: Option<String>,
    cli_obj_input: Option<String>,
    cli_glb_input: Option<String>,
    cli_session_input: Option<String>,
    pub mode_status: String,
    pub sculpt_refit_count: u64,
    pub last_refit_us: f64,
    pub camera_zoom: f32,
    pub mutable_grid: MutableClusterGrid,
    pub gi_grid: VoxelGiGrid,
    pub cut_config: CutConfig,
    pub last_cut: CutSelection,
    pub gpu_vis: Option<GpuVisBufferRenderer>,
    gpu_backend_label: String,
    pub viewport_inspector: ViewportInspectorState,
    pub live_viewport: Option<LiveViewportEngine>,
    pub asset_sync: Option<StudioAssetSync>,
    pub bg_pool: BackgroundComputePool,
    /// Pending Dev workspace Cargo run on `bg_pool` (GAP-11).
    dev_cargo: Option<dev_jobs::DevCargoJob>,
    /// Cached VisBuffer mesh for the additive OCCT B-rep CAD mode so repeated refreshes avoid
    /// redundant OCCT regeneration and tessellation.
    pub(crate) cached_occt_cad_vis_mesh: Option<CachedOcctCadVisMesh>,
    pub camera_pan_offset: [f32; 3],
    last_watched_poll_frame: u64,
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

/// Resolves the staged LGPL `ffmpeg` executable strictly via `foundation::native::NativeLocator`
/// (`NativeLib::Ffmpeg` -> `<root>/bin/ffmpeg(.exe)`), rejecting `PATH` lookups, non-9.1 builds,
/// and `--enable-gpl` / `--enable-nonfree` binaries.
pub fn resolve_studio_ffmpeg() -> Result<PathBuf, String> {
    let root = foundation::native::resolve_from_manifest_or_cwd(
        foundation::native::NativeLib::Ffmpeg,
        option_env!("CARGO_MANIFEST_DIR"),
    )
    .map_err(|e| format!("failed to locate staged LGPL ffmpeg via NativeLocator: {e}"))?;
    mediaio::h264::resolve_ffmpeg_in_root(&root)
        .map_err(|e| format!("staged LGPL ffmpeg validation failed: {e}"))
}

impl DesktopStudioApp {
    pub fn new() -> Self {
        Self::with_corrupt(false)
    }

    /// Starts Preview without requesting a GPU adapter. GPU tools remain opt-in.
    pub fn new_cpu_preview() -> Self {
        Self::init_preview(false, false)
    }

    pub fn with_corrupt(corrupt_mode: bool) -> Self {
        Self::init_preview(corrupt_mode, true)
    }

    fn init_preview(corrupt_mode: bool, use_gpu: bool) -> Self {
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

        let gi_grid = build_terrain_gi_grid(&mutable_grid.dag);

        let shared_gpu_ctx = if use_gpu { gpu::shared_context().ok() } else { None };
        let mut gpu_vis = shared_gpu_ctx
            .as_ref()
            .and_then(|ctx| GpuVisBufferRenderer::with_context(ctx.clone()).ok());
        let gpu_backend_label = if let Some(ref mut vis) = gpu_vis {
            vis.upload_scene(&mutable_grid.dag, Some(&gi_grid));
            if vis.is_software_fallback() {
                format!(
                    "{} [software-emulation]",
                    vis.adapter_backend().as_str().to_ascii_uppercase()
                )
            } else {
                vis.adapter_backend().as_str().to_ascii_uppercase()
            }
        } else {
            "NONE".to_string()
        };
        let use_gpu_visbuffer = gpu_vis.is_some();
        let use_gpu_two_pass = gpu_vis.is_some();

        let cut_config = CutConfig {
            target_err_px: 1.0,
            sw_threshold_px: 8.0,
            voxel_crossover_px: 2.0,
            subpixel_cull_px: 0.4,
        };

        let mut app = Self {
            debug: None,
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
            use_gpu_two_pass,
            vis_scene_source: VisBufferSceneSource::Terrain,
            last_gpu_cut_stats: None,
            active_instanced_scene: None,
            imported_dag: None,
            imported_focus: None,
            sculpt_mode: false,
            brush: SculptBrush::default(),
            placement_tool: PlacementTool::Orbit,
            sculpt_stamps: Vec::new(),
            placed_entities: Vec::new(),
            loaded_heightfield: None,
            active_biome: LevelBiome::Alpine,
            selected_entity_id: None,
            entity_undo_stack: Vec::new(),
            entity_redo_stack: Vec::new(),
            sculpt_undo_stack: Vec::new(),
            sculpt_redo_stack: Vec::new(),
            edit_undo_stack: Vec::new(),
            edit_redo_stack: Vec::new(),
            drag_entity_undo_pushed: false,
            sculpt_drag_active: false,
            drag_sculpt_undo_pushed: false,
            playtest: None,
            saved_copper: None,
            eda_board_doc: None,
            mix: None,
            last_mix: None,
            daw_ws: None,
            cut_editor: None,
            media_workspace: None,
            cad_part: None,
            last_cut_dir: None,
            close_prompt: Default::default(),
            notebook: None,
            last_notebook: None,
            study: Default::default(),
            game_preview: None,
            habit: None,
            pie_audio_trigger: None,
            hero_anim_playing: false,
            hero_anim_phase: 0.0,
            hero_mesh_active: false,
            sun_angle_idx: 0,
            pen_pressure: 1.0,
            pen_active: false,
            pointer: pen_input::PointerState::default(),
            last_input_latency_ms: 0.0,
            max_input_latency_ms: 0.0,
            input_latency_samples: 0,
            proc_graph: ProceduralTextureGraph::new(),
            graph_draft: None,
            math_graph: None,
            linked_baseline: None,
            material_panel: Default::default(),
            asset_gen: Default::default(),
            iw5_bridge_spans: Vec::new(),
            material_generation: 0,
            timeline_view: TimelineView::new(
                build_studio_timeline(),
                20,
                Time(0),
                (modes_ui::MEDIA_TIMELINE_RECT.w, modes_ui::MEDIA_TIMELINE_RECT.h),
            )
            .expect("valid initial studio timeline view"),
            timeline_undo: UndoStack::default(),
            media_history: shell_context::MediaHistory::default(),
            timeline_sample: TimelineDriverSample::default(),
            next_entity_id: 1,
            last_level_status: String::new(),
            last_step_export_path: None,
            authored_level_name: None,
            imported_glb_bytes: None,
            imported_mesh_source: None,
            model: None,
            model_saved: None,
            project_model_digest: Default::default(),
            session_files: Default::default(),
            project: Default::default(),
            model_visible: false,
            cli_level_input: None,
            cli_obj_input: None,
            cli_glb_input: None,
            cli_session_input: None,
            mode_status: "ready".to_string(),
            sculpt_refit_count: 0,
            last_refit_us: 0.0,
            camera_zoom: 1.0,
            mutable_grid,
            gi_grid,
            cut_config,
            last_cut: CutSelection::default(),
            gpu_vis,
            gpu_backend_label,
            viewport_inspector: ViewportInspectorState::default(),
            live_viewport: None,
            asset_sync: None,
            bg_pool: BackgroundComputePool::new(),
            dev_cargo: None,
            cached_occt_cad_vis_mesh: None,
            camera_pan_offset: [0.0, 0.0, 0.0],
            last_watched_poll_frame: 0,
            sculpt_positions,
            sculpt_normals,
            gpu_rgba_scratch: Vec::new(),
            framebuffer: StudioFramebuffer::new(VIEWPORT_WIDTH, VIEWPORT_HEIGHT),
            corrupt_mode,
        };
        let view = app.compute_camera_view();
        app.last_cut = app.dag().select_cut(&view, &app.cut_config);
        app.sync_timeline_playhead_from_media();
        app.mark_startup_baseline();
        app
    }

    pub fn dag(&self) -> &ClusterDag {
        if self.vis_scene_source == VisBufferSceneSource::ImportedMesh
            && let Some(ref dag) = self.imported_dag
        {
            dag
        } else {
            &self.mutable_grid.dag
        }
    }

    pub fn gpu_adapter_name(&self) -> &str {
        self.gpu_vis
            .as_ref()
            .map(|v| v.adapter_name())
            .unwrap_or("CPU Software Fallback")
    }

    pub fn last_ui_composite_ms(&self) -> f64 {
        self.framebuffer.last_ui_composite_ms()
    }

    pub fn record_input_latency_ms(&mut self, ms: f32) {
        if ms.is_finite() && ms >= 0.0 {
            self.last_input_latency_ms = ms;
            self.max_input_latency_ms = self.max_input_latency_ms.max(ms);
            self.input_latency_samples += 1;
        }
    }

    pub fn camera_distance(&self) -> f32 {
        if self.vis_scene_source == VisBufferSceneSource::ImportedMesh
            && let Some((_, radius)) = self.imported_focus
        {
            return (radius * 2.8 * self.camera_zoom.clamp(ZOOM_MIN, ZOOM_MAX))
                .max(radius + 0.35);
        }
        65.0 * self.camera_zoom.clamp(ZOOM_MIN, ZOOM_MAX).powf(1.25)
    }

    pub fn compute_camera_view(&self) -> CameraView {
        if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
            let (eye, forward, _, _) = self.viewport_inspector.camera.basis();
            return CameraView {
                eye,
                forward,
                fov_y_rad: self.viewport_inspector.camera.fov_y_rad,
                viewport_w: VIEWPORT_3D_W,
                viewport_h: VIEWPORT_3D_H,
                enable_frustum: true,
                enable_backface: true,
            };
        }
        let base_target = if self.vis_scene_source == VisBufferSceneSource::ImportedMesh
            && let Some((center, _)) = self.imported_focus
        {
            center
        } else {
            [0.0_f32, 11.0, 0.0]
        };
        let target = [
            base_target[0] + self.camera_pan_offset[0],
            base_target[1] + self.camera_pan_offset[1],
            base_target[2] + self.camera_pan_offset[2],
        ];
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

    pub fn set_brush(&mut self, radius: f32, strength: f32) {
        self.brush.set(radius, strength);
    }

    pub fn adjust_brush_radius(&mut self, delta: f32) {
        self.brush.adjust_radius(delta);
    }

    pub fn adjust_brush_strength(&mut self, delta: f32) {
        self.brush.adjust_strength(delta);
    }

    pub fn begin_sculpt_stroke(&mut self) {
        self.sculpt_drag_active = true;
        self.drag_sculpt_undo_pushed = false;
    }

    pub fn end_sculpt_stroke(&mut self) {
        self.sculpt_drag_active = false;
        self.drag_sculpt_undo_pushed = false;
    }

    /// Maps normalized viewport coordinates `(norm_x, norm_y)` in `[0, 1]^2` onto the
    /// `128x128` terrain heightfield, applies a smooth quartic brush displacement,
    /// refits only affected `MutableClusterGrid` chunks, and performs targeted GPU
    /// `update_dirty_clusters` buffer uploads.
    pub fn apply_sculpt_brush(&mut self, norm_x: f32, norm_y: f32, raise: bool) -> bool {
        if self.vis_scene_source != VisBufferSceneSource::Terrain {
            return false;
        }
        if !norm_x.is_finite() || !norm_y.is_finite() {
            return false;
        }
        let view = self.compute_camera_view();
        let ray_dir = viewport_ray_dir(&view, norm_x.clamp(0.0, 1.0), norm_y.clamp(0.0, 1.0));
        let Some((hx, hz)) = intersect_terrain_ray(
            &self.sculpt_positions,
            view.eye,
            ray_dir,
            self.camera_distance(),
        ) else {
            return false;
        };

        let should_push_undo = !self.sculpt_drag_active || !self.drag_sculpt_undo_pushed;
        let pre_snapshot = if should_push_undo {
            Some(SculptSnapshot::capture(
                &self.sculpt_positions,
                &self.sculpt_normals,
                &self.sculpt_stamps,
                &self.mutable_grid,
                Vec::new(),
            ))
        } else {
            None
        };

        let mut effective_brush = self.brush;
        let pressure_scale = (0.25 + 0.75 * self.pen_pressure.clamp(0.05, 1.0)).clamp(0.25, 1.0);
        effective_brush.strength = self.brush.strength * pressure_scale;

        let Some(res) = apply_brush_at_world(
            effective_brush,
            hx,
            hz,
            raise,
            &mut self.sculpt_positions,
            &mut self.sculpt_normals,
            &mut self.mutable_grid,
            self.gpu_vis.as_mut(),
            &mut self.sculpt_stamps,
        ) else {
            return false;
        };

        if let Some(mut snap) = pre_snapshot {
            snap.dirty_chunks = res.dirty_chunks;
            if self.sculpt_undo_stack.len() >= MAX_SCULPT_UNDO_STEPS {
                self.sculpt_undo_stack.remove(0);
                if let Some(idx) = self
                    .edit_undo_stack
                    .iter()
                    .position(|op| *op == EditOp::Sculpt)
                {
                    self.edit_undo_stack.remove(idx);
                }
            }
            self.sculpt_undo_stack.push(snap);
            self.edit_undo_stack.push(EditOp::Sculpt);
            self.sculpt_redo_stack.clear();
            self.entity_redo_stack.clear();
            self.edit_redo_stack.clear();
            if self.sculpt_drag_active {
                self.drag_sculpt_undo_pushed = true;
            }
        } else if let Some(top) = self.sculpt_undo_stack.last_mut() {
            top.merge_dirty_chunks(&res.dirty_chunks);
        }

        self.sculpt_refit_count += 1;
        self.last_refit_us = res.refit_us;
        true
    }

    pub fn undo_sculpt(&mut self) -> bool {
        let Some(prev) = self.sculpt_undo_stack.pop() else {
            return false;
        };
        let dirty_chunks = prev.dirty_chunks.clone();
        let current = SculptSnapshot::capture(
            &self.sculpt_positions,
            &self.sculpt_normals,
            &self.sculpt_stamps,
            &self.mutable_grid,
            dirty_chunks.clone(),
        );
        self.sculpt_redo_stack.push(current);

        let is_terrain = self.vis_scene_source == VisBufferSceneSource::Terrain;
        restore_sculpt_snapshot(
            &prev,
            &dirty_chunks,
            &mut self.sculpt_positions,
            &mut self.sculpt_normals,
            &mut self.sculpt_stamps,
            &mut self.mutable_grid,
            if is_terrain {
                self.gpu_vis.as_mut()
            } else {
                None
            },
        );
        if !is_terrain {
            self.restore_terrain_to_visbuffer();
        }
        if let Some(idx) = self
            .edit_undo_stack
            .iter()
            .rposition(|op| *op == EditOp::Sculpt)
        {
            self.edit_undo_stack.remove(idx);
        }
        self.edit_redo_stack.push(EditOp::Sculpt);
        true
    }

    pub fn redo_sculpt(&mut self) -> bool {
        let Some(next) = self.sculpt_redo_stack.pop() else {
            return false;
        };
        let dirty_chunks = next.dirty_chunks.clone();
        let current = SculptSnapshot::capture(
            &self.sculpt_positions,
            &self.sculpt_normals,
            &self.sculpt_stamps,
            &self.mutable_grid,
            dirty_chunks.clone(),
        );
        self.sculpt_undo_stack.push(current);

        let is_terrain = self.vis_scene_source == VisBufferSceneSource::Terrain;
        restore_sculpt_snapshot(
            &next,
            &dirty_chunks,
            &mut self.sculpt_positions,
            &mut self.sculpt_normals,
            &mut self.sculpt_stamps,
            &mut self.mutable_grid,
            if is_terrain {
                self.gpu_vis.as_mut()
            } else {
                None
            },
        );
        if !is_terrain {
            self.restore_terrain_to_visbuffer();
        }
        if let Some(idx) = self
            .edit_redo_stack
            .iter()
            .rposition(|op| *op == EditOp::Sculpt)
        {
            self.edit_redo_stack.remove(idx);
        }
        self.edit_undo_stack.push(EditOp::Sculpt);
        true
    }

    pub fn sculpt_undo_len(&self) -> usize {
        self.sculpt_undo_stack.len()
    }

    pub fn sculpt_redo_len(&self) -> usize {
        self.sculpt_redo_stack.len()
    }

    pub fn undo(&mut self) -> bool {
        match self.edit_undo_stack.last().copied() {
            Some(EditOp::Entity) => self.undo_entity_edit(),
            Some(EditOp::Sculpt) => self.undo_sculpt(),
            None => {
                if !self.entity_undo_stack.is_empty() {
                    self.undo_entity_edit()
                } else if !self.sculpt_undo_stack.is_empty() {
                    self.undo_sculpt()
                } else {
                    false
                }
            }
        }
    }

    pub fn redo(&mut self) -> bool {
        match self.edit_redo_stack.last().copied() {
            Some(EditOp::Entity) => self.redo_entity_edit(),
            Some(EditOp::Sculpt) => self.redo_sculpt(),
            None => {
                if !self.entity_redo_stack.is_empty() {
                    self.redo_entity_edit()
                } else if !self.sculpt_redo_stack.is_empty() {
                    self.redo_sculpt()
                } else {
                    false
                }
            }
        }
    }

    fn push_entity_undo(&mut self) {
        if self.entity_undo_stack.len() >= MAX_ENTITY_UNDO_STEPS {
            self.entity_undo_stack.remove(0);
            if let Some(idx) = self
                .edit_undo_stack
                .iter()
                .position(|op| *op == EditOp::Entity)
            {
                self.edit_undo_stack.remove(idx);
            }
        }
        self.entity_undo_stack.push(self.placed_entities.clone());
        self.edit_undo_stack.push(EditOp::Entity);
        self.entity_redo_stack.clear();
        self.sculpt_redo_stack.clear();
        self.edit_redo_stack.clear();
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
        let (hx, hz) = intersect_terrain_ray(
            &self.sculpt_positions,
            view.eye,
            ray_dir,
            self.camera_distance(),
        )?;
        let hy = sample_terrain_height(&self.sculpt_positions, hx, hz);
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
        if let Some(idx) = self
            .edit_undo_stack
            .iter()
            .rposition(|op| *op == EditOp::Entity)
        {
            self.edit_undo_stack.remove(idx);
        }
        self.edit_redo_stack.push(EditOp::Entity);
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
        if let Some(idx) = self
            .edit_redo_stack
            .iter()
            .rposition(|op| *op == EditOp::Entity)
        {
            self.edit_redo_stack.remove(idx);
        }
        self.edit_undo_stack.push(EditOp::Entity);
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
        let Some((hx, hz)) = intersect_terrain_ray(
            &self.sculpt_positions,
            view.eye,
            ray_dir,
            self.camera_distance(),
        ) else {
            return false;
        };
        let hy = sample_terrain_height(&self.sculpt_positions, hx, hz);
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

    pub fn apply_playable_level(&mut self, level: &PlayableLevel) -> Result<(), String> {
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

        sculpt::recompute_terrain_normals(
            &base.positions,
            &mut base.normals,
            0,
            TERRAIN_NX,
            0,
            TERRAIN_NZ,
        );

        self.sculpt_positions = base.positions.clone();
        self.sculpt_normals = base.normals.clone();
        self.mutable_grid = MutableClusterGrid::with_chunks(base, TERRAIN_CHUNKS, TERRAIN_CHUNKS);
        self.gi_grid = build_terrain_gi_grid(&self.mutable_grid.dag);
        self.active_instanced_scene = None;
        self.model_visible = false;
        self.imported_dag = None;
        self.imported_focus = None;
        self.hero_mesh_active = false;
        self.vis_scene_source = VisBufferSceneSource::Terrain;
        self.last_gpu_cut_stats = None;
        if let Some(ref mut vis) = self.gpu_vis {
            vis.upload_scene(&self.mutable_grid.dag, Some(&self.gi_grid));
        }

        self.sculpt_stamps = level.sculpt_stamps.clone();
        self.placed_entities = level.entities.clone();
        self.loaded_heightfield = level.heightfield.clone();
        self.authored_level_name = Some(level.name.clone());
        self.active_biome = level.biome;
        self.next_entity_id = self
            .placed_entities
            .iter()
            .map(|e| e.id)
            .max()
            .unwrap_or(0)
            + 1;
        self.entity_undo_stack.clear();
        self.entity_redo_stack.clear();
        self.sculpt_undo_stack.clear();
        self.sculpt_redo_stack.clear();
        self.edit_undo_stack.clear();
        self.edit_redo_stack.clear();
        self.drag_entity_undo_pushed = false;
        self.sculpt_drag_active = false;
        self.drag_sculpt_undo_pushed = false;
        self.selected_entity_id = None;
        self.playtest = None;

        let view = self.compute_camera_view();
        self.last_cut = self.mutable_grid.dag.select_cut(&view, &self.cut_config);
        Ok(())
    }

    pub fn load_level_from_path(&mut self, path: &Path) -> Result<PlayableLevel, String> {
        let level = PlayableLevel::load_from_path(path).map_err(|e| e.to_string())?;
        self.apply_playable_level(&level)?;
        self.cli_level_input = Some(
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("level.bslevel")
                .to_string(),
        );
        self.last_level_status = format!("loaded {}", path.display());
        self.mark_level_saved();
        Ok(level)
    }

    fn activate_imported_dag(&mut self, dag: ClusterDag, hero_active: bool, status: String) {
        self.model_visible = false;
        let focus = compute_dag_focus(&dag);
        self.active_instanced_scene = None;
        self.imported_focus = Some(focus);
        self.vis_scene_source = VisBufferSceneSource::ImportedMesh;
        self.hero_mesh_active = hero_active;
        if !hero_active
            && let Some(ref mut vis) = self.gpu_vis
        {
            vis.clear_albedo_texture();
        }
        self.sculpt_mode = false;
        if self.placement_tool == PlacementTool::Sculpt {
            self.placement_tool = PlacementTool::Orbit;
        }
        self.last_gpu_cut_stats = None;
        if let Some(ref mut vis) = self.gpu_vis {
            vis.upload_scene(&dag, Some(&self.gi_grid));
        }
        self.imported_dag = Some(dag);
        let view = self.compute_camera_view();
        self.last_cut = self.dag().select_cut(&view, &self.cut_config);
        self.mode_status = status;
    }

    /// Loads a Wavefront `.obj` mesh from disk directly into the Studio GPU VisBuffer (`AG-7`/`AG-8`).
    pub fn load_obj_from_path(&mut self, path: &Path) -> Result<(), String> {
        let mesh = SourceMesh::from_obj_path(path)?;
        let tri_count = mesh.indices.len();
        let dag = ClusterDag::build(&mesh);
        let fname = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("mesh.obj");
        self.imported_glb_bytes = None;
        self.imported_mesh_source = Some((fname.to_string(), mesh));
        self.cli_obj_input = Some(fname.to_string());
        self.activate_imported_dag(dag, false, format!("obj {fname} ({tri_count} tris)"));
        Ok(())
    }

    /// Imports a binary glTF 2.0 (`.glb`) mesh directly into the Studio GPU VisBuffer (`4.3`).
    pub fn load_glb_from_path(&mut self, path: &Path) -> Result<usize, String> {
        let bytes = std::fs::read(path)
            .map_err(|e| format!("failed to read GLB {}: {e}", path.display()))?;
        let decoded = import_glb_mesh_bytes(&bytes)?;
        let tri_count = decoded.indices.len();
        let mesh = SourceMesh {
            positions: decoded.positions,
            normals: decoded.normals,
            colors: decoded.colors,
            indices: decoded.indices,
            is_foliage: false,
        };
        let dag = ClusterDag::build(&mesh);
        let fname = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("asset.glb")
            .to_string();
        self.imported_glb_bytes = Some(bytes);
        self.imported_mesh_source = None;
        self.cli_glb_input = Some(fname);
        self.activate_imported_dag(
            dag,
            false,
            format!("glb {} ({tri_count} tris)", decoded.name),
        );
        Ok(tri_count)
    }

    /// Upload the bound DCC image, or the standalone canvas before the preset is bound.
    pub fn sync_paint_albedo_to_gpu(&mut self) -> Result<(), String> {
        let paint = &self.workspace.interactive.paint;
        let Some(ref mut vis) = self.gpu_vis else {
            return Ok(());
        };
        let preview = paint.preview_pixels(&self.workspace.context.doc.db)?;
        if !self.hero_mesh_active || (preview.is_none() && paint.stroke_count == 0) {
            vis.clear_albedo_texture();
            return Ok(());
        }
        let (width, height, pixels) = match preview {
            Some(pixels) => (64, 64, pixels),
            None => (paint.width, paint.height, paint.pixels.as_slice()),
        };
        vis.set_albedo_texture_rgba8(
            width as u32, height as u32, pixels.as_flattened(), 0.72, 0.90,
        ).map_err(|error| format!("DCC texture upload failed: {error:?}"))
    }

    /// Cycles the directional sun preset and re-propagates `VoxelGiGrid` bounce irradiance to GPU.
    pub fn cycle_sun_angle(&mut self) {
        let material = self.workspace.context.doc.db.get_by_uri(session::SOURCE).is_some();
        self.apply_sun_preset(self.sun_angle_idx + 1, material);
    }

    fn apply_sun_preset(&mut self, idx: usize, material: bool) {
        self.sun_angle_idx = idx % SUN_PRESETS.len();
        let p = &SUN_PRESETS[self.sun_angle_idx];
        // The hero is lit by the same environment whether loaded before
        // or after the preset. Its painted albedo must not become the light.
        let environment = if material && self.hero_mesh_active {
            &self.mutable_grid.dag
        } else {
            self.dag()
        };
        let gi = build_terrain_gi_grid_with_sun(environment, p.dir, p.sun_col, p.sky_col);
        if let Some(ref mut vis) = self.gpu_vis {
            vis.set_sun_direction(p.dir);
            vis.update_gi_grid(&gi);
        }
        self.gi_grid = gi;
        self.mode_status = format!("sun: {}", p.label);
    }

    /// Cycles the active terrain biome (`Alpine -> Forest -> Volcanic -> Alpine`),
    /// re-tints terrain & GI palette, and re-uploads to GPU VisBuffer.
    pub fn cycle_biome(&mut self) -> LevelBiome {
        self.active_biome = match self.active_biome {
            LevelBiome::Alpine => LevelBiome::Forest,
            LevelBiome::Forest => LevelBiome::Volcanic,
            LevelBiome::Volcanic => LevelBiome::Alpine,
        };
        self.apply_biome_palette();
        self.active_biome
    }

    fn apply_biome_palette(&mut self) {
        let mut min_y = f32::INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for p in &self.sculpt_positions {
            min_y = min_y.min(p[1]);
            max_y = max_y.max(p[1]);
        }
        let inv_span = 1.0 / (max_y - min_y).max(0.25);
        let mut colors = Vec::with_capacity(self.sculpt_positions.len());
        for p in &self.sculpt_positions {
            let h = ((p[1] - min_y) * inv_span).clamp(0.0, 1.0);
            let col = match self.active_biome {
                LevelBiome::Alpine => {
                    if h < 0.35 {
                        lerp3([0.16, 0.34, 0.22], [0.38, 0.42, 0.48], h / 0.35)
                    } else if h < 0.72 {
                        lerp3([0.38, 0.42, 0.48], [0.58, 0.62, 0.68], (h - 0.35) / 0.37)
                    } else {
                        lerp3([0.58, 0.62, 0.68], [0.90, 0.93, 0.98], (h - 0.72) / 0.28)
                    }
                }
                LevelBiome::Forest => {
                    if h < 0.45 {
                        lerp3([0.12, 0.34, 0.14], [0.22, 0.48, 0.19], h / 0.45)
                    } else {
                        lerp3([0.22, 0.48, 0.19], [0.42, 0.36, 0.24], (h - 0.45) / 0.55)
                    }
                }
                LevelBiome::Volcanic => {
                    if h < 0.55 {
                        lerp3([0.14, 0.13, 0.15], [0.28, 0.22, 0.20], h / 0.55)
                    } else {
                        lerp3([0.28, 0.22, 0.20], [0.82, 0.30, 0.12], (h - 0.55) / 0.45)
                    }
                }
            };
            colors.push(col);
        }

        let mesh = SourceMesh {
            positions: self.sculpt_positions.clone(),
            normals: self.sculpt_normals.clone(),
            colors,
            indices: self.mutable_grid.mesh.indices.clone(),
            is_foliage: false,
        };
        self.mutable_grid = MutableClusterGrid::with_chunks(mesh, TERRAIN_CHUNKS, TERRAIN_CHUNKS);
        let (sun_dir, sun_col, sky_col) = match self.active_biome {
            LevelBiome::Alpine => ([0.45, 0.85, 0.30], [2.4, 2.25, 1.95], [0.45, 0.65, 0.95]),
            LevelBiome::Forest => ([0.38, 0.82, -0.42], [2.4, 2.15, 1.55], [0.36, 0.62, 0.48]),
            LevelBiome::Volcanic => ([-0.62, 0.52, 0.58], [2.5, 1.35, 0.75], [0.42, 0.24, 0.28]),
        };
        self.gi_grid =
            build_terrain_gi_grid_with_sun(&self.mutable_grid.dag, sun_dir, sun_col, sky_col);
        if self.vis_scene_source == VisBufferSceneSource::Terrain
            && let Some(ref mut vis) = self.gpu_vis
        {
            vis.set_sun_direction(sun_dir);
            vis.upload_scene(&self.mutable_grid.dag, Some(&self.gi_grid));
        }
        let view = self.compute_camera_view();
        self.last_cut = self.dag().select_cut(&view, &self.cut_config);
        self.mode_status = format!("biome: {}", self.active_biome.as_str().to_ascii_uppercase());
    }

    fn refresh_canvas_from_proc_graph(&mut self, action_label: &str) -> Result<(), String> {
        self.activate_paint_tools();
        let paint = &mut self.workspace.interactive.paint;
        if self.proc_graph.authored {
            let tint = self.proc_graph.applied_tint.ok_or("missing material tint")?;
            paint.rebase_paint(&self.proc_graph.evaluate_rgba(tint)?);
        } else {
            let tint = paint.brush_color;
            let rgba = self.proc_graph.evaluate_rgba(tint)?;
            self.proc_graph.applied_tint = Some(tint);
            paint.begin_stroke();
            paint.pixels = rgba;
        }
        let ver = self
            .workspace
            .interactive
            .paint
            .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
        self.workspace.context.selected_uri =
            Some("textures://hero/painted_albedo.png".to_string());
        self.refresh_active_hero();
        self.mode_status = format!("{action_label} -> v{ver}");
        Ok(())
    }

    /// Evaluates `ProceduralTextureGraph` (`groups/shell/nodegraph`), fills `TexturePaintCanvas`,
    /// commits to `AssetDb`, and refreshes hero 3D albedo if active.
    pub fn apply_procedural_nodegraph_to_canvas(&mut self) -> Result<f64, String> {
        self.check_graph_edit()?;
        let factor = self.proc_graph.cycle_blend_factor()?;
        self.refresh_canvas_from_proc_graph(&format!("nodegraph B={factor:.2}"))?;
        Ok(factor)
    }

    pub fn cycle_procedural_nodegraph_solid(&mut self) -> Result<f64, String> {
        self.check_graph_edit()?;
        let luma = self.proc_graph.cycle_solid_luma()?;
        self.refresh_canvas_from_proc_graph(&format!("nodegraph SLD={luma:.2}"))?;
        Ok(luma)
    }

    pub fn undo_procedural_nodegraph(&mut self) -> Result<bool, String> {
        self.check_graph_edit()?;
        if !self.proc_graph.undo()? {
            self.mode_status = "nodegraph: nothing to undo".to_string();
            return Ok(false);
        }
        let label = format!(
            "nodegraph undo B={:.2} S={:.2}",
            self.proc_graph.blend_factor(),
            self.proc_graph.solid_luma()
        );
        self.refresh_canvas_from_proc_graph(&label)?;
        Ok(true)
    }

    pub fn redo_procedural_nodegraph(&mut self) -> Result<bool, String> {
        self.check_graph_edit()?;
        if !self.proc_graph.redo()? {
            self.mode_status = "nodegraph: nothing to redo".to_string();
            return Ok(false);
        }
        let label = format!(
            "nodegraph redo B={:.2} S={:.2}",
            self.proc_graph.blend_factor(),
            self.proc_graph.solid_luma()
        );
        self.refresh_canvas_from_proc_graph(&label)?;
        Ok(true)
    }

    /// Capture settings for legacy imports. Use `capture_project` to include authored artwork.
    pub fn capture_session(&self) -> StudioSessionData {
        let active_studio_idx = STUDIO_ORDER
            .iter()
            .position(|&s| s == self.active_studio)
            .unwrap_or(0);
        StudioSessionData {
            active_studio_idx,
            biome: self.active_biome,
            sun_angle_idx: self.sun_angle_idx,
            cad_solid_idx: self.workspace.interactive.cad.solid_kind_idx,
            cad_fillet_r_m: self.workspace.interactive.cad.fillet_r_m,
            geo_preset_idx: self.workspace.interactive.geo.preset_idx,
            geo_elev_scale: self.workspace.interactive.geo.elevation_scale,
            audio_bpm: self.workspace.interactive.audio.bpm,
            audio_stereo: self.workspace.interactive.audio.stereo_export,
            audio_steps: self.workspace.interactive.audio.steps,
            audio_muted: self.workspace.interactive.audio.track_muted,
            audio_gain: self.workspace.interactive.audio.track_gain,
            audio_fx: self.workspace.interactive.audio.master_fx,
            media_playhead_sec: self.workspace.interactive.media.playhead_sec,
            nodegraph_blend: self.proc_graph.blend_factor(),
            nodegraph_solid: self.proc_graph.solid_luma(),
            material: None,
            model: None,
            graph_draft: None,
            studio_docs: self.project_docs(),
        }
    }

    pub fn capture_project(&self) -> Result<StudioSessionData, String> {
        let mut data = self.capture_material_project()?;
        data.model = self.model.as_ref().map(|m| (self.model_visible, m.serialize()));
        project_docs::capture_all(self, &mut data)?;
        Ok(data)
    }

    /// Returns the active live OCCT CAD workspace, if one is loaded.
    pub fn cad_workspace(&self) -> Option<&cad_workspace::CadWorkspace> {
        self.cad_part
            .as_ref()
            .and_then(cad_workspace::ActiveCadPart::as_live)
    }

    /// Returns a mutable reference to the active live OCCT CAD workspace, if one is loaded.
    /// Invalidates the cached OCCT VisBuffer mesh so subsequent renders reflect edits.
    pub fn cad_workspace_mut(&mut self) -> Option<&mut cad_workspace::CadWorkspace> {
        self.cached_occt_cad_vis_mesh = None;
        self.cad_part
            .as_mut()
            .and_then(cad_workspace::ActiveCadPart::as_live_mut)
    }

    /// Installs a live OCCT CAD workspace on this Studio session.
    pub fn set_cad_workspace(&mut self, ws: cad_workspace::CadWorkspace) {
        self.cad_part = Some(cad_workspace::ActiveCadPart::live(ws));
        self.cached_occt_cad_vis_mesh = None;
    }

    /// Returns the active CAD part (live OCCT or pure-Rust deferred validated state).
    pub fn active_cad_part(&self) -> Option<&cad_workspace::ActiveCadPart> {
        self.cad_part.as_ref()
    }

    /// Installs or clears the active CAD part (live OCCT or deferred validated state).
    pub fn set_active_cad_part(&mut self, part: Option<cad_workspace::ActiveCadPart>) {
        self.cad_part = part;
        self.cached_occt_cad_vis_mesh = None;
    }

    fn capture_material_project(&self) -> Result<StudioSessionData, String> {
        self.check_graph_edit()?;
        let mut data = self.capture_session();
        data.attach_material(
            &self.proc_graph,
            &self.workspace.interactive.paint,
            &self.workspace.context.doc.db,
            &self.material_library_dir(),
        )?;
        self.note_material_capture(&data);
        Ok(data)
    }

    /// Applies a project, resolving linked material groups from the current
    /// material library folder.
    pub fn apply_session(&mut self, data: &StudioSessionData) -> Result<(), String> {
        let library_dir = self.material_library_dir();
        self.apply_session_in(data, &library_dir)
    }

    /// Applies a project, resolving linked `.bsg` material groups strictly
    /// from `library_dir` (normally the project's folder).
    fn apply_session_in(
        &mut self,
        data: &StudioSessionData,
        library_dir: &Path,
    ) -> Result<(), String> {
        if self.graph_draft.is_some() {
            return Err("assign or abort the graph draft before loading".into());
        }
        // Phase 1: Pure validation & reconstruction. Do NOT mutate `self` until
        // every project section (draft, model, studio docs, material, graph) passes.
        let draft = data
            .graph_draft
            .as_deref()
            .map(|text| material_graph::open_graph_in_dir(text, library_dir))
            .transpose()?;
        let model = self.prepare_project_model(data.model.as_ref())?;
        let prepared_docs = project_docs::prepare_all(data)?;
        let asset_gen_profiles = asset_gen::studio::prepare_profiles(data)?;
        let math_graph = material_graph::prepare_math_graph(data)?;
        let loading_material = data.material.is_some();
        let restored_material = data.restored_material(library_dir)?;
        let next_generation = if restored_material.is_some() {
            Some(
                self.material_generation
                    .checked_add(1)
                    .ok_or("generation exhausted")?,
            )
        } else {
            None
        };
        let fallback_graph = if restored_material.is_none()
            && self
                .workspace
                .context
                .doc
                .db
                .get_by_uri(session::SOURCE)
                .is_none()
        {
            // A settings-only import has no artwork to replace an active graph or canvas.
            let mut graph = ProceduralTextureGraph::new();
            graph.set_blend_factor(data.nodegraph_blend)?;
            graph.set_solid_luma(data.nodegraph_solid)?;
            Some(graph)
        } else {
            None
        };
        if let Some(material) = &restored_material {
            self.workspace
                .context
                .doc
                .db
                .restore_source(&material.pin, material.paint.pixels.as_flattened().to_vec())
                .map_err(|e| e.to_string())?;
        }

        // Phase 2: Infallible installation into `self`.
        if let (Some(material), Some(generation)) = (restored_material, next_generation) {
            self.proc_graph = material.graph;
            let mut paint = material.paint;
            paint.resume_preview(
                &mut self.workspace.interactive.paint,
                generation,
                &mut self.workspace.context.doc.db,
            );
            self.workspace.interactive.paint = paint;
            self.workspace.context.selected_uri = Some(material.pin.uri);
            self.install_material_generation(generation);
            if !self.proc_graph.authored {
                self.refresh_active_hero();
            }
        } else if let Some(graph) = fallback_graph {
            self.proc_graph = graph;
        }
        if let Some(studio) = STUDIO_ORDER.get(data.active_studio_idx).copied() {
            self.select_studio(studio);
        }
        let rebuild = data.is_settings_only() || self.active_biome != data.biome;
        if rebuild {
            self.active_biome = data.biome;
            self.apply_biome_palette();
        }
        if rebuild || self.sun_angle_idx != data.sun_angle_idx {
            self.apply_sun_preset(data.sun_angle_idx, !data.is_settings_only());
        }
        self.workspace.interactive.cad.solid_kind_idx = data.cad_solid_idx;
        self.workspace.interactive.cad.fillet_r_m = data.cad_fillet_r_m.clamp(0.0, 0.03);
        self.workspace.interactive.geo.preset_idx = data.geo_preset_idx % 3;
        self.workspace.interactive.geo.elevation_scale = data.geo_elev_scale.clamp(1.0, 80.0);
        self.workspace.interactive.geo.loaded_dem_name =
            self.workspace.interactive.geo.preset_name().to_string();
        let audio = &mut self.workspace.interactive.audio;
        audio.bpm = data.audio_bpm.clamp(40.0, 240.0);
        audio.stereo_export = data.audio_stereo;
        audio.steps = data.audio_steps;
        audio.track_muted = data.audio_muted;
        audio.track_gain = data.audio_gain;
        audio.master_fx = data.audio_fx;
        self.workspace
            .interactive
            .media
            .scrub_to(data.media_playhead_sec);
        self.sync_timeline_playhead_from_media();
        if self.model_visible {
            self.restore_terrain_to_visbuffer();
        }
        self.mode_status = format!(
            "{} ({})",
            if data.is_settings_only() { "settings only imported" } else { "session loaded" },
            self.active_biome.as_str().to_ascii_uppercase()
        );
        if loading_material && self.proc_graph.authored && !matches!(data.model, Some((true, _))) {
            self.show_authored_hero();
        }
        if let Some(model) = model {
            self.install_project_model(model);
        }
        if let Some(draft) = draft {
            self.graph_draft = Some(draft);
            self.mode_status = "Recovered graph draft. Assign or abort it before saving.".into();
        }
        project_docs::install_all(self, prepared_docs);
        self.install_asset_gen_profiles(asset_gen_profiles);
        self.math_graph = math_graph;
        self.apply_project_docs(data);
        Ok(())
    }

    /// Capture for an explicit save. Unlike [`Self::capture_project`], an open
    /// unassigned graph draft is kept: it is written in the `BSSESSION 5 draft=`
    /// envelope beside the live material and reopens as the same draft.
    fn capture_project_for_save(&self) -> Result<StudioSessionData, String> {
        let Some(draft) = &self.graph_draft else {
            return self.capture_project();
        };
        let dir = self.material_library_dir();
        let mut base = self.capture_session();
        if self.proc_graph.authored {
            self.workspace
                .interactive
                .paint
                .check_source(&self.workspace.context.doc.db)?;
        }
        base.attach_material(
            &self.proc_graph,
            &self.workspace.interactive.paint,
            &self.workspace.context.doc.db,
            &dir,
        )?;
        base.model = self
            .model
            .as_ref()
            .map(|m| (self.model_visible, m.serialize()));
        project_docs::capture_all(self, &mut base)?;
        let envelope = material_graph_session::capture_with_draft(&base, draft, &dir)?;
        let data = StudioSessionData::from_text_in(&envelope, &dir)?;
        self.note_material_capture(&data);
        Ok(data)
    }

    /// Write the project to `path` without changing the current project.
    /// Refuses to replace a file this session did not open, or one that
    /// changed on disk since it was opened or saved.
    pub fn save_session_to_path(&self, path: &Path) -> Result<(), String> {
        let data = self.capture_project_for_save()?;
        self.session_files.save(path, &data)?;
        self.note_project_model(&data);
        Ok(())
    }

    /// Save or Save As: only the open project may be replaced.
    fn write_project(&self, path: &Path) -> Result<StudioSessionData, String> {
        let data = self.capture_project_for_save()?;
        self.session_files
            .save_project(path, self.project_path().as_deref(), &data)?;
        self.note_project_model(&data);
        Ok(data)
    }

    fn note_project_model(&self, data: &StudioSessionData) {
        self.project_model_digest.set(
            data.model
                .as_ref()
                .map(|(_, text)| foundation::sha256::sha256(text.as_bytes())),
        );
    }

    pub fn load_session_from_path(&mut self, path: &Path) -> Result<StudioSessionData, String> {
        let (data, key, digest) = session::storage::Projects::open(path)?;
        let folder = key.parent().ok_or("Missing project folder")?;
        self.apply_session_in(&data, folder)?;
        self.material_panel.beside(&key);
        self.session_files.remember(key, digest);
        if let Some((_, text)) = &data.model {
            self.project_model_digest.set(Some(foundation::sha256::sha256(text.as_bytes())));
        }
        self.cli_session_input = Some(
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("session.bssession")
                .to_string(),
        );
        self.set_project_target(path);
        self.mark_project_saved();
        Ok(data)
    }

    /// Populates a structured 8-entity playable course (1 spawn, 4 crystals, 2 drones, 1 landmark)
    /// across the terrain when no custom entities have been placed yet.
    pub fn populate_authored_demo_course(&mut self) {
        if !self.placed_entities.is_empty() {
            return;
        }
        let specs = [
            (0.50_f32, 0.50_f32, LevelEntityKind::PlayerSpawn),
            (0.36, 0.42, LevelEntityKind::Crystal),
            (0.64, 0.40, LevelEntityKind::Crystal),
            (0.62, 0.64, LevelEntityKind::Crystal),
            (0.38, 0.66, LevelEntityKind::Crystal),
            (0.50, 0.34, LevelEntityKind::PatrolDrone),
            (0.50, 0.68, LevelEntityKind::PatrolDrone),
            (0.74, 0.52, LevelEntityKind::Prop),
        ];
        for (nx, ny, kind) in specs {
            if self.place_entity_at_norm(nx, ny, kind).is_none() {
                let hx = (nx - 0.5) * (TERRAIN_WORLD_SIZE * 0.45);
                let hz = (ny - 0.5) * (TERRAIN_WORLD_SIZE * 0.45);
                let hy = sample_terrain_height(&self.sculpt_positions, hx, hz);
                let id = self.next_entity_id;
                self.next_entity_id += 1;
                let speed = match kind {
                    LevelEntityKind::PatrolDrone => 5.5,
                    _ => 0.0,
                };
                self.placed_entities.push(LevelEntity {
                    id,
                    name: format!("{}_{}", kind.as_str(), id),
                    kind,
                    pos: [hx, hy, hz],
                    yaw: 0.0,
                    speed,
                });
            }
        }
    }

    pub fn run_script_text(&mut self, script: &str) -> Result<studio_shell::ScriptOutput, String> {
        let mut out = studio_shell::ScriptOutput::default();
        for (idx, raw_line) in script.lines().enumerate() {
            let line_no = idx + 1;
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let tokens: Vec<&str> = line.split_whitespace().collect();
            if self.showing_habit() && !matches!(tokens[0], "query" | "switch_mode") {
                return Err(format!("script line {line_no}: leave Level Editor first"));
            }
            if tokens[0].starts_with("study_") || tokens == ["query", "study"] {
                let reply = self.study_command(line)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                if tokens[0] == "query" {
                    out.queries.push(("study".into(), reply));
                }
                out.executed_commands += 1;
                continue;
            }
            if self.showing_study() && !matches!(tokens[0], "query" | "switch_mode") {
                return Err(format!("script line {line_no}: use study_hide to return to CAD first"));
            }
            if iw8_script::bridge_verb(tokens[0]).is_some() {
                let reply = self
                    .iw8_bridge_command(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if iw8_script::is_iw8_workflow_command(&tokens) {
                let reply = self
                    .iw8_workflow_command(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if iw6_script::IW6_BRIDGE_VERBS.contains(&tokens[0]) {
                let reply = self
                    .iw6_bridge_command(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if iw6_script::IW6_WORKFLOW_VERBS.contains(&tokens[0]) {
                let reply = self
                    .iw6_workflow_command(&tokens, &mut out)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if iw7_script::IW7_BRIDGE_VERBS.contains(&tokens[0]) {
                let reply = self
                    .iw7_bridge_command(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if iw7_script::IW7_WORKFLOW_VERBS.contains(&tokens[0]) {
                let reply = self
                    .iw7_workflow_command(&tokens, &mut out)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if tokens[0].starts_with("eda_")
                || tokens == ["query", "eda"]
                || tokens == ["query", "eda_doc"]
            {
                let reply = self.eda_command(line).map_err(|e| format!("script line {line_no}: {e}"))?;
                if tokens[0] == "query" {
                    let key = if tokens.get(1) == Some(&"eda_doc") {
                        "eda_doc"
                    } else {
                        "eda"
                    };
                    out.queries.push((key.into(), reply));
                }
                out.executed_commands += 1;
                continue;
            }
            if tokens.len() == 2 && tokens[0] == "run_studio" && tokens[1].eq_ignore_ascii_case("eda") {
                self.select_studio(StudioId::Eda);
                self.run_active_preset().map_err(|e| format!("script line {line_no}: {e}"))?;
                out.executed_commands += 1;
                continue;
            }
            if tokens[0].starts_with("model_") || tokens == ["query", "model"] {
                let reply = self.model_command(line)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                if tokens[0] == "query" {
                    out.queries.push(("model".into(), reply));
                }
                out.executed_commands += 1;
                continue;
            }
            if tokens[0].starts_with("daw_") || tokens == ["query", "daw"] {
                let reply = self
                    .daw_command(line)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                if tokens[0] == "query" {
                    out.queries.push(("daw".into(), reply));
                }
                out.executed_commands += 1;
                continue;
            }
            if tokens[0].starts_with("asset_gen_")
                || tokens == ["query", "asset_gen"]
                || tokens == ["query", "asset_gen_panel"]
            {
                let reply = self
                    .asset_gen_command(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                let key = if tokens[0] == "query" {
                    tokens[1]
                } else {
                    tokens[0]
                };
                out.queries.push((key.into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if tokens[0].starts_with("math_graph_") || tokens == ["query", "math_graph"] {
                if let Some(reply) = self
                    .math_graph_script(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?
                {
                    let key = if tokens[0] == "query" {
                        "math_graph"
                    } else {
                        tokens[0]
                    };
                    out.queries.push((key.into(), reply));
                }
                out.executed_commands += 1;
                continue;
            }
            if iw5_script::IW5_BRIDGE_VERBS.contains(&tokens[0]) {
                let reply = self
                    .iw5_bridge_command(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if tokens[0] == iw5_script::WORKFLOW_RUN_VERB {
                let reply = self
                    .workflow_run_command(&tokens, &mut out)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push((tokens[0].into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if tokens == ["query", "project_docs"] {
                let reply = self
                    .project_docs_query()
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push(("project_docs".into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if tokens[0] == "media_deliver" {
                let reply = self
                    .media_deliver_command(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?;
                out.queries.push(("media_deliver".into(), reply));
                out.executed_commands += 1;
                continue;
            }
            if tokens[0].starts_with("graph_") || tokens == ["query", "graph"] {
                if let Some(result) = self.graph_script(&tokens)
                    .map_err(|e| format!("script line {line_no}: {e}"))?
                {
                    out.queries.push((if tokens[0] == "query" { "graph" } else { tokens[0] }.into(), result));
                }
                out.executed_commands += 1;
                continue;
            }
            match tokens[0] {
                "load_session" if tokens.len() == 2 => {
                    self.load_session_from_path(Path::new(tokens[1]))?;
                    out.executed_commands += 1;
                }
                "project_new" | "project_open" | "project_save" | "project_save_as"
                | "save_workspace" => {
                    let reply = self
                        .project_command(&tokens)
                        .map_err(|e| format!("script line {line_no}: {e}"))?;
                    out.queries.push(("project".into(), reply));
                    out.executed_commands += 1;
                }
                "query" if tokens == ["query", "project"] => {
                    let reply = self.project_command(&tokens)?;
                    out.queries.push(("project".into(), reply));
                    out.executed_commands += 1;
                }
                "checkpoint_session" if tokens.len() == 2 => {
                    let mut recovery = session::recovery::Recovery::new(Path::new(tokens[1]));
                    recovery.checkpoint(self)?;
                    let copy = recovery.path().ok_or("missing recovery copy")?;
                    out.queries.push(("checkpoint".into(), copy.display().to_string()));
                    out.executed_commands += 1;
                }
                "set_biome" => {
                    if tokens.len() != 2 {
                        return Err(format!("script line {line_no}: usage: set_biome <alpine|forest|volcanic>"));
                    }
                    let biome = LevelBiome::parse(tokens[1])
                        .map_err(|e| format!("script line {line_no}: {e}"))?;
                    self.active_biome = biome;
                    self.apply_biome_palette();
                    out.executed_commands += 1;
                }
                "set_nodegraph" => {
                    if tokens.len() != 3 {
                        return Err(format!("script line {line_no}: usage: set_nodegraph <blend> <solid>"));
                    }
                    let blend: f64 = tokens[1]
                        .parse()
                        .map_err(|_| format!("script line {line_no}: bad blend '{}'", tokens[1]))?;
                    let solid: f64 = tokens[2]
                        .parse()
                        .map_err(|_| format!("script line {line_no}: bad solid '{}'", tokens[2]))?;
                    self.check_graph_edit()?;
                    if !blend.is_finite() || !solid.is_finite() {
                        return Err(format!("script line {line_no}: nonfinite graph parameters"));
                    }
                    if self.proc_graph.authored {
                        let graph = &mut self.proc_graph;
                        if !(0.0..=1.0).contains(&blend) || !(0.0..=1.0).contains(&solid) {
                            return Err(format!("script line {line_no}: graph parameters outside [0,1]"));
                        }
                        graph.document.edit(|e| {
                            e.set_param(graph.blend_node, "factor", nodegraph::value::Value::F64(blend))?;
                            e.set_param(graph.solid_node, "value", nodegraph::value::Value::F64(solid))
                        }).map_err(|e| format!("script line {line_no}: {e}"))?;
                    } else {
                        self.proc_graph.set_blend_factor(blend)?;
                        self.proc_graph.set_solid_luma(solid)?;
                    }
                    self.refresh_canvas_from_proc_graph(&format!(
                        "nodegraph B={:.2} S={:.2}",
                        self.proc_graph.blend_factor(),
                        self.proc_graph.solid_luma()
                    ))?;
                    self.sync_active_studio_from_workspace_mode();
                    out.executed_commands += 1;
                }
                "save_session" => {
                    if tokens.len() != 2 {
                        return Err(format!("script line {line_no}: usage: save_session <path>"));
                    }
                    self.save_session_to_path(Path::new(tokens[1]))?;
                    out.executed_commands += 1;
                }
                "package_game" => {
                    if tokens.len() != 2 {
                        return Err(format!("script line {line_no}: usage: package_game <dir>"));
                    }
                    let _ = self.export_portable_game_package(Path::new(tokens[1]), None)?;
                    out.executed_commands += 1;
                }
                "query" if tokens.len() == 2 && tokens[1] == "biome" => {
                    out.queries
                        .push(("biome".to_string(), self.active_biome.as_str().to_string()));
                    out.executed_commands += 1;
                }
                "query" if tokens.len() == 2 && tokens[1] == "nodegraph" => {
                    let summary = format!(
                        "blend={:.2};solid={:.2};evals={}",
                        self.proc_graph.blend_factor(),
                        self.proc_graph.solid_luma(),
                        self.proc_graph.eval_calls()
                    );
                    out.queries.push(("nodegraph".to_string(), summary));
                    out.executed_commands += 1;
                }
                _ => {
                    let sub = studio_shell::exec_script(&mut self.workspace, line)
                        .map_err(|e| format!("script line {line_no}: {e}"))?;
                    self.sync_active_studio_from_workspace_mode();
                    out.executed_commands += sub.executed_commands;
                    out.queries.extend(sub.queries);
                }
            }
        }
        self.sync_active_studio_from_workspace_mode();
        self.verify_invariants()?;
        Ok(out)
    }

    /// Evaluates `groups/shell/timeline` `AnimationDriver`, `AudioDriver`, and `VideoDriver` at the current playhead.
    pub fn evaluate_live_timeline(&mut self) {
        let len_ticks =
            (self.workspace.interactive.media.timeline_len_sec.max(1.0) as f64 * TICKS_PER_SECOND as f64)
                .round() as i64;
        let clamped_ticks = self
            .timeline_view
            .playhead
            .0
            .clamp(0, (len_ticks - 1).max(0));
        let eval_range = Time(clamped_ticks)..Time(clamped_ticks + 1);

        let mut anim_val = self.timeline_sample.anim_value;
        if let Some(track0) = self.timeline_view.timeline.tracks.first()
            && let Some(clip) = track0
                .clips
                .iter()
                .find(|c| clamped_ticks >= c.start.0 && clamped_ticks < c.start.0 + c.len.0)
                .or_else(|| track0.clips.first())
            && !track0.channels.is_empty()
            && let Ok(driver) = AnimationDriver::new(clip.clone(), track0.channels.clone())
        {
            let mut out = [0.0_f64; 1];
            let range = if clamped_ticks >= clip.start.0 && clamped_ticks < clip.start.0 + clip.len.0
            {
                eval_range.clone()
            } else {
                clip.start..Time(clip.start.0 + 1)
            };
            if driver.evaluate(range, &mut out).is_ok() {
                anim_val = out[0];
            }
        }

        let mut audio_val = 0.0_f64;
        if let Some(track1) = self.timeline_view.timeline.tracks.get(1)
            && let Ok(mut adriver) = AudioDriver::new(22_050)
        {
            for (idx, clip) in track1.clips.iter().enumerate() {
                let end = Time(clip.start.0.saturating_add(clip.len.0));
                let freq = 220.0 + (idx as f64) * 110.0;
                if let Ok(src) = tone(freq, 0.35) {
                    let _ = adriver.add_clip(clip.start..end, src, 0, 0);
                }
            }
            let sample_idx =
                ((i128::from(clamped_ticks) * 22_050) / i128::from(TICKS_PER_SECOND)) as i64;
            let mut abuf = [0.0_f64; 1];
            if adriver.render(sample_idx, &mut abuf).is_ok() {
                audio_val = abuf[0];
            }
        }

        let mut video_frame = self.timeline_sample.video_frame;
        if let Some(track2) = self.timeline_view.timeline.tracks.get(2)
            && let Some(clip) = track2
                .clips
                .iter()
                .find(|c| clamped_ticks >= c.start.0 && clamped_ticks < c.start.0 + c.len.0)
                .or_else(|| track2.clips.first())
            && let Ok(rate) = Rate::new(30, 1)
            && let Ok(vdriver) = VideoDriver::new(rate, clip.start, clip.len, clip.source_offset)
        {
            let sample_t =
                Time(clamped_ticks.clamp(clip.start.0, (clip.start.0 + clip.len.0 - 1).max(clip.start.0)));
            if let Ok(frame) = vdriver.frame_at(sample_t) {
                video_frame = u64::from_le_bytes(frame.pixels);
            }
        }

        self.timeline_sample = TimelineDriverSample {
            anim_value: anim_val,
            audio_sample: audio_val,
            video_frame,
            undo_depth: self.media_history.depth(),
        };
        if self.active_studio == StudioId::Media {
            self.hero_anim_phase = anim_val as f32;
        }
    }

    pub fn sync_timeline_playhead_from_media(&mut self) {
        let secs = self.workspace.interactive.media.playhead_sec.max(0.0) as f64;
        let ticks = (secs * TICKS_PER_SECOND as f64).round() as i64;
        self.timeline_view.scrub_to(Time(ticks));
        self.evaluate_live_timeline();
    }

    pub fn apply_timeline_edit(&mut self, edit: Edit) -> Result<(), String> {
        self.record_media_edit(Some(edit), None)
    }

    pub fn media_timeline_undo(&mut self) -> Result<bool, String> {
        self.move_media_history(false)
    }

    pub fn media_timeline_redo(&mut self) -> Result<bool, String> {
        self.move_media_history(true)
    }

    fn refresh_active_hero(&mut self) {
        // A failed upload remains pending and is retried on the next frame.
        if self.hero_mesh_active && self.workspace.interactive.paint.pending_preview_upload() {
            let _ = self.load_hero_mesh_to_visbuffer();
        }
    }

    /// Uploads the stylized hero rig colored by `TexturePaintCanvas` into the Studio VisBuffer.
    pub fn load_hero_mesh_to_visbuffer(&mut self) -> Result<usize, String> {
        let paint = &mut self.workspace.interactive.paint;
        paint.sync_dcc_preview(&mut self.workspace.context.doc.db)?;
        let preview = paint.preview_pixels(&self.workspace.context.doc.db)?;
        let (mesh, _) = build_dcc_hero_mesh(paint, self.hero_anim_phase, preview);
        let tri_count = mesh.indices.len();
        let dag = ClusterDag::build(&mesh);
        self.activate_imported_dag(
            dag,
            true,
            format!("hero -> 3D ({tri_count} tris)"),
        );
        self.sync_paint_albedo_to_gpu()?;
        self.workspace.interactive.paint.mark_preview_uploaded();
        Ok(tri_count)
    }

    /// Tessellates the active CAD parametric solid and uploads its `ClusterDag` into the GPU VisBuffer.
    pub fn load_parametric_cad_to_visbuffer(&mut self) -> Result<(), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let cad = &mut self.workspace.interactive.cad;
        let kind = match cad.solid_kind_idx % 3 {
            0 => ParametricSolidKind::FilletedBracket,
            1 => ParametricSolidKind::FlangedPlate,
            _ => ParametricSolidKind::ChamferedBlock,
        };
        let mesh = SourceMesh::parametric_solid(kind, cad.dims_m, cad.fillet_r_m, 6)?;
        let tri_count = mesh.indices.len();
        cad.last_tri_count = tri_count;
        let solid_name = cad.solid_name().to_string();

        let dag = ClusterDag::build(&mesh);
        self.activate_imported_dag(
            dag,
            false,
            format!("cad {solid_name} -> GPU ({tri_count} tris)"),
        );
        Ok(())
    }

    /// Uploads an instanced `DagScene` directly to the Studio GPU VisBuffer (`AG-8`).
    pub fn load_instanced_scene_to_visbuffer(&mut self, scene: DagScene) {
        self.model_visible = false;
        let focus = compute_scene_focus(&scene);
        if let Some(ref mut vis) = self.gpu_vis {
            vis.upload_instanced_scene(&scene, Some(&self.gi_grid));
        }
        self.active_instanced_scene = Some(scene);
        self.imported_dag = None;
        self.imported_focus = Some(focus);
        self.vis_scene_source = VisBufferSceneSource::ImportedMesh;
        self.hero_mesh_active = false;
        self.sculpt_mode = false;
        if self.placement_tool == PlacementTool::Sculpt {
            self.placement_tool = PlacementTool::Orbit;
        }
        self.last_gpu_cut_stats = None;
    }

    /// Re-uploads `&self.mutable_grid.dag` to `gpu_vis` and restores `VisBufferSceneSource::Terrain`.
    pub fn restore_terrain_to_visbuffer(&mut self) {
        self.model_visible = false;
        self.vis_scene_source = VisBufferSceneSource::Terrain;
        self.active_instanced_scene = None;
        self.imported_dag = None;
        self.imported_focus = None;
        self.hero_mesh_active = false;
        self.last_gpu_cut_stats = None;
        if let Some(ref mut vis) = self.gpu_vis {
            vis.clear_albedo_texture();
            vis.upload_scene(&self.mutable_grid.dag, Some(&self.gi_grid));
        }
        let view = self.compute_camera_view();
        self.last_cut = self.mutable_grid.dag.select_cut(&view, &self.cut_config);
        self.mode_status = "scene: terrain".to_string();
    }

    /// Generates the active Geo DEM preset via `gis-core`, applies it to the Studio terrain, and exports `BSLEVEL 1`.
    pub fn apply_geo_dem_to_terrain(&mut self) -> Result<PlayableLevel, String> {
        let level = capability_pipeline::build_real_geo_level(
            &mut self.workspace.interactive.geo,
            &mut self.workspace.context.doc,
        )?;
        self.apply_playable_level(&level)?;
        let out_path = resolve_scratch_file("geo-terrain.bslevel");
        level.save_to_path(&out_path).map_err(|e| e.to_string())?;
        self.last_level_status = format!("geo DEM saved {}", out_path.display());
        self.mode_status = format!("DEM {} -> terrain", level.name);
        Ok(level)
    }

    /// Exports the active CAD solid to STEP AP214 via real `brep-kernel`, converts physical bounds
    /// through `SpatialFrame::cad_brep()` -> `SpatialFrame::rigid_body()`, writes to scratch, and publishes to `LiveDocument`.
    pub fn export_cad_step_to_scratch(&mut self) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        self.workspace.switch_mode(StudioMode::Cad);
        let res = capability_pipeline::execute_real_cad_solid(
            &mut self.workspace.interactive.cad,
            &mut self.workspace.context.doc,
            live_link::MaterialSpec::aluminum_6061(),
        )?;
        let uri = format!("cad://exports/{}.step", res.part_id);
        self.workspace.context.selected_uri = Some(uri.clone());
        let out_path = write_scratch_text(&format!("{}.step", res.part_id), &res.step_text)?;
        self.last_step_export_path = Some(out_path.clone());
        self.mode_status = format!(
            "STEP {} ({}B, {} faces)",
            uri,
            res.step_text.len(),
            res.face_count
        );
        Ok((out_path, res.step_text))
    }

    /// Exports the active CAD parametric solid to a binary `.stl` file inside scratch and `AssetDb`.
    pub fn export_cad_stl_to_scratch(&mut self) -> Result<(PathBuf, usize), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let cad = &mut self.workspace.interactive.cad;
        let kind = match cad.solid_kind_idx % 3 {
            0 => ParametricSolidKind::FilletedBracket,
            1 => ParametricSolidKind::FlangedPlate,
            _ => ParametricSolidKind::ChamferedBlock,
        };
        let mesh = SourceMesh::parametric_solid(kind, cad.dims_m, cad.fillet_r_m, 6)?;
        let tri_count = mesh.indices.len();
        let solid_name = cad.solid_name();
        let stl = export_binary_stl_bytes(solid_name, &mesh.positions, &mesh.indices)?;
        let byte_len = stl.len();
        cad.last_stl_bytes = byte_len;
        cad.last_tri_count = tri_count;

        let uri = format!("cad://mfg/{solid_name}.stl");
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("format".into(), "binary_stl".into());
        meta.insert("tris".into(), tri_count.to_string());
        self.workspace.context.doc.db.upsert(
            &uri,
            asset_db::AssetKind::Generic,
            stl.clone(),
            meta,
        );
        self.workspace.context.selected_uri = Some(uri.clone());
        let out_path = write_scratch_bytes(&format!("{solid_name}.stl"), &stl)?;
        self.mode_status = format!("STL {} ({byte_len}B)", uri);
        Ok((out_path, byte_len))
    }

    /// Exports the active CAD parametric solid as backplot-verified 2.5D RS-274 CNC G-code
    /// via `domains/cad/cam` into scratch and `AssetDb`.
    pub fn export_cad_gcode_to_scratch(&mut self) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let (uri, gcode, backplot) = capability_pipeline::execute_real_cad_gcode(
            &mut self.workspace.interactive.cad,
            &mut self.workspace.context.doc,
        )?;
        let part_name = self.workspace.interactive.cad.solid_name();
        let out_path = write_scratch_text(&format!("{part_name}.nc"), &gcode)?;
        self.workspace.context.selected_uri = Some(uri.clone());
        self.mode_status = format!(
            "GCODE {} ({}B, {} cuts, gouges={})",
            uri,
            gcode.len(),
            backplot.cut_move_count,
            backplot.gouge_count
        );
        Ok((out_path, gcode))
    }

    /// Additive OCCT B-rep mode: tessellates an explicit [`cad_workspace::OcctBrepPreset`]
    /// from ONE live OCCT `CadWorkspace` and uploads its `ClusterDag` into the GPU VisBuffer.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn load_occt_brep_cad_to_visbuffer(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
    ) -> Result<(), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let cad = &mut self.workspace.interactive.cad;
        let cache_key = (preset, cad.dims_m.map(f32::to_bits), cad.fillet_r_m.to_bits());
        let (solid_name, mesh) = match &self.cached_occt_cad_vis_mesh {
            Some(cached) if cached.key == cache_key => (cached.name.clone(), cached.mesh.clone()),
            _ => {
                let cad_ws = cad_workspace::CadWorkspace::from_occt_brep_preset(preset, cad)?;
                let built = cad_ws.build_visbuffer_mesh()?;
                let name = cad_ws.part_id().to_string();
                self.cached_occt_cad_vis_mesh = Some(CachedOcctCadVisMesh {
                    key: cache_key,
                    name: name.clone(),
                    mesh: built.clone(),
                });
                (name, built)
            }
        };
        let tri_count = mesh.indices.len();
        cad.last_tri_count = tri_count;
        cad.last_vert_count = mesh.positions.len();

        let dag = ClusterDag::build(&mesh);
        self.activate_imported_dag(
            dag,
            false,
            format!("occt-brep {solid_name} -> GPU ({tri_count} tris)"),
        );
        Ok(())
    }

    /// Additive OCCT B-rep mode: exports STEP AP214 for an explicit
    /// [`cad_workspace::OcctBrepPreset`] into scratch and `LiveDocument`, and installs the
    /// matching live [`cad_workspace::CadWorkspace`] so the exported part persists in saved
    /// project sessions.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_step_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
    ) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let res = capability_pipeline::execute_occt_brep_cad_solid(
            preset,
            &mut self.workspace.interactive.cad,
            &mut self.workspace.context.doc,
            live_link::MaterialSpec::aluminum_6061(),
        )?;
        let ws = cad_workspace::CadWorkspace::from_occt_brep_preset(
            preset,
            &self.workspace.interactive.cad,
        )?;
        let out_path = write_scratch_text(&format!("{}.step", res.part_id), &res.step_text)?;
        self.set_cad_workspace(ws);
        self.workspace.switch_mode(StudioMode::Cad);
        let uri = format!("cad://exports/{}.step", res.part_id);
        self.workspace.context.selected_uri = Some(uri.clone());
        self.last_step_export_path = Some(out_path.clone());
        self.mode_status = format!(
            "OCCT STEP {} ({}B, {} faces)",
            uri,
            res.step_text.len(),
            res.face_count
        );
        Ok((out_path, res.step_text))
    }

    /// Additive OCCT B-rep mode: exports binary STL for an explicit
    /// [`cad_workspace::OcctBrepPreset`] with explicit [`cad_workspace::StlExportOptions`]
    /// into scratch and `AssetDb`.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_stl_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
        opts: cad_workspace::StlExportOptions,
    ) -> Result<(PathBuf, usize), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let cad = &mut self.workspace.interactive.cad;
        let cad_ws = cad_workspace::CadWorkspace::from_occt_brep_preset(preset, cad)?;
        let stl_art = cad_ws.export_stl_with_options(opts)?;
        let tri_count = stl_art.triangle_count;
        let solid_name = stl_art.part_id;
        let stl = stl_art.stl_bytes;
        let byte_len = stl.len();
        cad.last_stl_bytes = byte_len;
        cad.last_tri_count = tri_count;
        cad.last_vert_count = stl_art.vertex_count;

        let uri = format!("cad://mfg/{solid_name}.stl");
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("format".into(), "binary_stl".into());
        meta.insert("engine".into(), "brep-kernel::occt_native".into());
        meta.insert("unit".into(), stl_art.coord_frame.unit_tag().into());
        meta.insert("up_axis".into(), stl_art.coord_frame.up_axis_tag().into());
        meta.insert("verts".into(), stl_art.vertex_count.to_string());
        meta.insert("tris".into(), tri_count.to_string());
        meta.insert(
            "signed_volume_mm3".into(),
            format!("{:.6}", stl_art.signed_volume_mm3),
        );
        self.workspace.context.doc.db.upsert(
            &uri,
            asset_db::AssetKind::Generic,
            stl.clone(),
            meta,
        );
        self.workspace.context.selected_uri = Some(uri.clone());
        let out_path = write_scratch_bytes(&format!("{solid_name}.stl"), &stl)?;
        self.mode_status = format!("OCCT STL {} ({byte_len}B)", uri);
        Ok((out_path, byte_len))
    }

    /// Additive OCCT B-rep mode: exports an orthographic DXF R12 engineering drawing for an
    /// explicit [`cad_workspace::OcctBrepPreset`] into scratch and `AssetDb`.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_dxf_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
    ) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let cad_ws = cad_workspace::CadWorkspace::from_occt_brep_preset(
            preset,
            &self.workspace.interactive.cad,
        )?;
        let dxf_art = cad_ws.export_dxf_r12(
            &[
                assemblies_drawings::ViewKind::Top,
                assemblies_drawings::ViewKind::Front,
                assemblies_drawings::ViewKind::Right,
            ],
            &assemblies_drawings::OcctProjectionOptions::default(),
        )?;
        let solid_name = dxf_art.part_id;
        let uri = format!("cad://drawings/{solid_name}.dxf");
        let mut meta = std::collections::BTreeMap::new();
        meta.insert("format".into(), "DXF-R12".into());
        meta.insert("engine".into(), "assemblies-drawings".into());
        meta.insert("unit".into(), "mm".into());
        meta.insert("views".into(), dxf_art.sheet.views.len().to_string());
        self.workspace.context.doc.db.upsert(
            &uri,
            asset_db::AssetKind::Generic,
            dxf_art.dxf_text.as_bytes().to_vec(),
            meta,
        );
        self.workspace.context.selected_uri = Some(uri.clone());
        let out_path = write_scratch_text(&format!("{solid_name}.dxf"), &dxf_art.dxf_text)?;
        self.mode_status = format!("OCCT DXF {} ({}B)", uri, dxf_art.dxf_text.len());
        Ok((out_path, dxf_art.dxf_text))
    }

    /// Additive OCCT B-rep mode: exports backplot-verified RS-274 CNC G-code for an explicit
    /// [`cad_workspace::OcctBrepPreset`] into scratch and `AssetDb`.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_gcode_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
        cam_mode: cad_workspace::CamPlanMode,
    ) -> Result<(PathBuf, String), String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let (uri, gcode, backplot) = capability_pipeline::execute_occt_brep_cad_gcode(
            preset,
            &mut self.workspace.interactive.cad,
            &mut self.workspace.context.doc,
            cam_mode,
        )?;
        let part_name = preset.name();
        let out_path = write_scratch_text(&format!("{part_name}.nc"), &gcode)?;
        self.workspace.context.selected_uri = Some(uri.clone());
        self.mode_status = format!(
            "OCCT GCODE {} ({}B, {} cuts, gouges={})",
            uri,
            gcode.len(),
            backplot.cut_move_count,
            backplot.gouge_count
        );
        Ok((out_path, gcode))
    }

    /// Additive OCCT B-rep mode: generates and publishes all five single-truth deliverables
    /// (VisBuffer, STL, STEP AP214, DXF R12, CAM G-code + backplot) from ONE `CadWorkspace`.
    ///
    /// Fails closed with a clear error when OCCT is absent.
    pub fn export_occt_brep_bundle_to_scratch(
        &mut self,
        preset: cad_workspace::OcctBrepPreset,
        stl_opts: cad_workspace::StlExportOptions,
        cam_mode: cad_workspace::CamPlanMode,
    ) -> Result<cad_workspace::CadAllDeliverables, String> {
        if self.showing_study() {
            return Err("Use Study CAM for this project or return to the CAD preset".into());
        }
        let cad = &mut self.workspace.interactive.cad;
        let cad_ws = cad_workspace::CadWorkspace::from_occt_brep_preset(preset, cad)?;
        let cam_opts = cad_ws.recommended_cam_options()?;
        let deliverables = cad_ws.generate_all_deliverables_with_options(
            &[
                assemblies_drawings::ViewKind::Top,
                assemblies_drawings::ViewKind::Front,
                assemblies_drawings::ViewKind::Right,
            ],
            &assemblies_drawings::OcctProjectionOptions::default(),
            &cam_opts,
            stl_opts,
            cam_mode,
        )?;
        cad_ws.publish_deliverables(
            &deliverables,
            &mut self.workspace.context.doc,
            live_link::MaterialSpec::aluminum_6061(),
        )?;
        cad.apply_real_brep_metrics(
            deliverables.counts.faces as usize,
            deliverables.stl.vertex_count,
            deliverables.stl.triangle_count,
            deliverables.step.step_text.len(),
        );
        cad.last_stl_bytes = deliverables.stl.stl_bytes.len();
        cad.last_gcode_bytes = deliverables.cam.plan.gcode.len();
        self.workspace.switch_mode(StudioMode::Cad);

        let part_id = &deliverables.part_id;
        let step_path = write_scratch_text(&format!("{part_id}.step"), &deliverables.step.step_text)?;
        let _ = write_scratch_bytes(&format!("{part_id}.stl"), &deliverables.stl.stl_bytes)?;
        let _ = write_scratch_text(&format!("{part_id}.dxf"), &deliverables.dxf.dxf_text)?;
        let _ = write_scratch_text(&format!("{part_id}.nc"), &deliverables.cam.plan.gcode)?;
        self.last_step_export_path = Some(step_path);
        let uri = format!("cad://exports/{part_id}.step");
        self.workspace.context.selected_uri = Some(uri.clone());
        self.mode_status = format!(
            "OCCT BUNDLE {part_id} ({} faces, {} tris, gouges={})",
            deliverables.counts.faces,
            deliverables.stl.triangle_count,
            deliverables.cam.backplot.gouge_count
        );
        Ok(deliverables)
    }

    /// Exports the active Geo DEM preset via `domains/geo/gis-core` as a print-ready contour `.svg`
    /// sheet into scratch and `AssetDb`.
    pub fn export_geo_svg_to_scratch(&mut self) -> Result<(PathBuf, String), String> {
        let geo_res = capability_pipeline::execute_real_geo_deliverable(
            &mut self.workspace.interactive.geo,
            &mut self.workspace.context.doc,
        )?;
        let preset = self.workspace.interactive.geo.preset_name();
        self.workspace.context.selected_uri = Some(geo_res.svg_uri.clone());
        let out_path = write_scratch_text(&format!("{preset}_map.svg"), &geo_res.svg_text)?;
        self.mode_status = format!(
            "SVG {} ({}B, UTM Z{})",
            geo_res.svg_uri,
            geo_res.svg_text.len(),
            geo_res.utm_zone
        );
        Ok((out_path, geo_res.svg_text))
    }

    /// Imports a real GeoTIFF DEM + OSM/GeoJSON vector dataset via `gis_core::facade`,
    /// renders print-ready SVG + PNG cartography via `vector2d`, hands off the real DEM
    /// heightfield into `game-runtime` and the studio terrain, and publishes `AssetDb` records.
    pub fn import_real_geo_and_export_map(
        &mut self,
        config: &geo_real_import::GeoImportConfig,
    ) -> Result<geo_real_import::GeoRealImportSummary, String> {
        let (_dataset, map, handoff, summary) = geo_real_import::run_geo_real_pipeline(
            config,
            &geo_real_import::PrintMapOptions::default(),
            &mut self.workspace.context.doc,
        )?;
        self.apply_playable_level(&handoff.level)?;
        self.workspace.interactive.geo.loaded_dem_name = summary.name.clone();
        self.workspace.interactive.geo.last_dem_dims = summary.dims;
        self.workspace.interactive.geo.last_svg_bytes = summary.svg_bytes;
        self.workspace.context.selected_uri = Some(summary.svg_uri.clone());
        let _ = write_scratch_text(&format!("{}_print.svg", summary.name), &map.svg_text);
        let _ = write_scratch_bytes(&format!("{}_print.png", summary.name), &map.png_bytes);
        self.mode_status = format!(
            "REAL GEO {} ({}x{}, {} ovl, err {:.3}m)",
            summary.name,
            summary.dims.0,
            summary.dims.1,
            summary.overlay_features,
            summary.max_terrain_err_m
        );
        Ok(summary)
    }

    /// Exports the active ImageTexture paint canvas as a standalone PNG inside scratch and `AssetDb`.
    pub fn export_image_png_to_scratch(&mut self) -> Result<(PathBuf, usize), String> {
        self.activate_paint_tools();
        let png = self
            .workspace
            .interactive
            .paint
            .export_png_and_publish(&mut self.workspace.context.doc.db)?;
        let byte_len = png.len();
        self.workspace.context.selected_uri =
            Some("textures://hero/painted_albedo.png".to_string());
        let out_path = write_scratch_bytes("hero_albedo.png", &png)?;
        self.mode_status = format!("PNG exported {} ({byte_len}B)", studio_shell::interactive::EXPORTED_PNG);
        Ok((out_path, byte_len))
    }

    /// Exports a procedural stylized hero character rig assembly as binary glTF 2.0 (`.glb`),
    /// embedding the live painted `TexturePaintCanvas` albedo PNG texture.
    pub fn export_dcc_hero_glb(&mut self, out_path: &Path) -> Result<usize, String> {
        let paint = &mut self.workspace.interactive.paint;
        let mut meta = paint.export_binding(&mut self.workspace.context.doc.db)?;
        let (mesh, uvs) = build_dcc_hero_mesh(paint, self.hero_anim_phase, None);
        let png = export_rgba_png_bytes(
            paint.width as u32, paint.height as u32, paint.pixels.as_flattened(),
        )?;
        let tri_count = mesh.indices.len();
        let glb = export_glb_textured_bytes(
            "hero_character",
            &mesh.positions,
            &mesh.normals,
            &mesh.colors,
            &uvs,
            &mesh.indices,
            Some(&png),
        )?;
        let len = glb.len();
        if let Some(parent) = out_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create GLB output dir: {e}"))?;
        }
        std::fs::write(out_path, &glb)
            .map_err(|e| format!("failed to write GLB {}: {e}", out_path.display()))?;
        meta.insert("format".into(), "glb_2_0_textured".into());
        meta.insert("tris".into(), tri_count.to_string());
        self.workspace.context.doc.db.upsert(
            "dcc://hero/character_rig.glb",
            asset_db::AssetKind::Mesh,
            glb,
            meta,
        );
        Ok(len)
    }

    pub fn is_dev_text_editing(&self) -> bool {
        self.active_studio == StudioId::DevSelfHost && self.workspace.interactive.dev.editing
    }

    /// Scans the `projects/forge` workspace crates & files for the Dev Self-Host panel.
    pub fn scan_dev_workspace(&mut self) -> Result<usize, String> {
        let Some((forge_root, _)) = resolve_forge_and_repo_roots() else {
            return Err("could not locate projects/forge workspace root".to_string());
        };
        let count = self.workspace.interactive.dev.scan_workspace(&forge_root)?;
        self.mode_status = format!("dev: {count} crates");
        Ok(count)
    }

    fn edit_simulation(
        &mut self,
        edit: impl FnOnce(&mut studio_shell::SimStudioState),
    ) -> Result<(), String> {
        let mut next = self.workspace.interactive.sim.clone();
        edit(&mut next);
        capability_pipeline::execute_real_fem_solve(&mut next, &mut self.workspace.context.doc)?;
        self.workspace.interactive.sim = next;
        Ok(())
    }

    /// Executes a mode-specific interactive UI action cleanly with `core_copies == 0`.
    pub fn execute_mode_ui_action(&mut self, action: ModeUiAction) -> Result<(), String> {
        if self.showing_habit() && !matches!(action, ModeUiAction::Habit(_)) {
            return Err("Return to Preview or switch Studio first".into());
        }
        if self.showing_notebook() && !matches!(action, ModeUiAction::Notebook(_)) {
            return Err("Return to FEM or switch Studio first".into());
        }
        if self.showing_cut() {
            return self.cut_action(action);
        }
        if self.cut_editor.is_some() && matches!(action,
            ModeUiAction::MediaTogglePlay | ModeUiAction::MediaNextClip
            | ModeUiAction::MediaTrimSelected(_) | ModeUiAction::MediaSplitClip
            | ModeUiAction::MediaAdjustGain(_) | ModeUiAction::MediaScrub(_)
            | ModeUiAction::MediaExportEdl | ModeUiAction::MediaExportMp4)
        {
            return Err("Close the cut before editing the timeline".into());
        }
        if self.showing_mix() {
            return self.mix_action(action);
        }
        if self.showing_daw_workspace() && !matches!(action, ModeUiAction::AudioDaw(_)) {
            return Err("Close DAW v2 Workspace or switch Studio first".into());
        }
        if self.mix.is_some() && matches!(action,
            ModeUiAction::AudioToggleMute(_) | ModeUiAction::AudioAdjustSelectedGain(_)
            | ModeUiAction::AudioSelectNextTrack | ModeUiAction::AudioAdjustBpm(_)
            | ModeUiAction::AudioTogglePlay | ModeUiAction::AudioCycleMasterFx
            | ModeUiAction::AudioToggleStereo | ModeUiAction::AudioToggleStep { .. }
            | ModeUiAction::AudioPublishWav)
        {
            return Err("Return to Audio Studio to edit the mix".into());
        }
        if matches!(action, ModeUiAction::EdaToggleLayer | ModeUiAction::EdaToggleCell { .. }
            | ModeUiAction::EdaClearTraces | ModeUiAction::EdaRunDrc | ModeUiAction::EdaExportGerber)
        {
            if !self.showing_eda() {
                return Err("Switch to EDA before editing the board".into());
            }
            eda_project::validate(&self.workspace.interactive.eda)?;
        }
        if self.showing_study() && !matches!(action, ModeUiAction::StudyCommand(_)) {
            return Err("Leave Study first".into());
        }
        if self.proc_graph.authored {
            let needs_source_guard = match action {
                ModeUiAction::ImageCommitAssetDb
                | ModeUiAction::ImageSyncToHabit
                | ModeUiAction::ImageApplyToHero3d
                | ModeUiAction::ImageExportPng => true,
                ModeUiAction::ImageToggleLayerMode => {
                    self.workspace.interactive.image_doc_has_pending_sync()
                }
                ModeUiAction::ImagePaintStart { .. }
                | ModeUiAction::ImagePaintDrag { .. }
                | ModeUiAction::ImageUndo
                | ModeUiAction::ImageRedo => !self.workspace.interactive.image_doc_active(),
                _ => false,
            };
            if needs_source_guard {
                self.workspace
                    .interactive
                    .paint
                    .check_source(&self.workspace.context.doc.db)?;
            }
        }
        match action {
            ModeUiAction::Habit(action) => self.habit_action_tracked(action)?,
            ModeUiAction::StudyCommand(command) => {
                self.study_command(command)?;
            }
            ModeUiAction::ModelCommand(command) => {
                self.model_command(command)?;
            }
            ModeUiAction::DccStageScrubNext => {
                let _ = self.dcc_stage_scrub_next()?;
            }
            ModeUiAction::DccStageToggleFootIk => {
                let _ = self.dcc_stage_toggle_foot_ik()?;
            }
            ModeUiAction::DccStageInspectUsd => {
                let _ = self.dcc_stage_inspect_default_usd()?;
            }
            ModeUiAction::DccStageRenderLookdev => {
                let _ = self.dcc_stage_render_lookdev_to_scratch()?;
            }
            ModeUiAction::CadCycleSolid => {
                let name = apply_studio_action(&mut self.workspace, StudioAction::CadCycleSolid)?;
                self.mode_status = format!("solid: {name}");
            }
            ModeUiAction::CadAdjustFillet(delta) => {
                self.workspace.interactive.cad.adjust_fillet(delta);
                let mm = self.workspace.interactive.cad.fillet_r_m * 1000.0;
                self.mode_status = format!("fillet: {mm:.1}mm");
            }
            ModeUiAction::CadExportStep => {
                let _ = self.export_cad_step_to_scratch()?;
            }
            ModeUiAction::CadExportStl => {
                let _ = self.export_cad_stl_to_scratch()?;
            }
            ModeUiAction::CadExportGcode => {
                let _ = self.export_cad_gcode_to_scratch()?;
            }
            ModeUiAction::CadImportVisBuffer => {
                self.load_parametric_cad_to_visbuffer()?;
            }
            ModeUiAction::ReturnToTerrain => {
                self.restore_terrain_to_visbuffer();
            }
            ModeUiAction::GeoCyclePreset => {
                let name = apply_studio_action(&mut self.workspace, StudioAction::GeoCyclePreset)?;
                self.mode_status = format!("preset: {name}");
            }
            ModeUiAction::GeoAdjustElevation(delta) => {
                self.workspace.interactive.geo.adjust_elevation(delta);
                self.mode_status = format!(
                    "elev scale: {:.1}m",
                    self.workspace.interactive.geo.elevation_scale
                );
            }
            ModeUiAction::GeoApplyDemToTerrain => {
                let _ = self.apply_geo_dem_to_terrain()?;
            }
            ModeUiAction::GeoExportSvg => {
                let _ = self.export_geo_svg_to_scratch()?;
            }
            ModeUiAction::GeoCycleBiome => {
                let _ = self.cycle_biome();
            }
            ModeUiAction::GeoPackageGame => {
                let summary = self.export_portable_game_package(&resolve_scratch_file("studio_game_pkg"), None)?;
                self.mode_status = summary;
            }
            ModeUiAction::GeoImportRealDem => {
                let cfg = geo_real_import::default_fixture_config_auto().ok_or_else(|| {
                    "no real GeoTIFF fixture found in domains/geo/gis-core/test_data".to_string()
                })?;
                let _ = self.import_real_geo_and_export_map(&cfg)?;
            }
            ModeUiAction::ImagePaintStart { u, v } => {
                self.activate_paint_tools();
                if self.workspace.interactive.image_doc_active() {
                    self.paint_image_doc_dab(u, v, true)?;
                } else {
                    self.workspace.interactive.paint.begin_stroke();
                    self.workspace.interactive.paint.paint_dab_with_pressure(
                        u,
                        v,
                        self.pen_pressure,
                    );
                    let ver = self
                        .workspace
                        .interactive
                        .paint
                        .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                    self.workspace.context.selected_uri =
                        Some("textures://hero/painted_albedo.png".to_string());
                    self.refresh_active_hero();
                    self.mode_status = format!("paint stroke -> v{ver}");
                }
            }
            ModeUiAction::ImagePaintDrag { u, v } => {
                self.activate_paint_tools();
                if self.workspace.interactive.image_doc_active() {
                    self.paint_image_doc_dab(u, v, false)?;
                } else {
                    self.workspace.interactive.paint.paint_dab_with_pressure(
                        u,
                        v,
                        self.pen_pressure,
                    );
                    let ver = self
                        .workspace
                        .interactive
                        .paint
                        .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                    self.refresh_active_hero();
                    self.mode_status = format!("paint dab -> v{ver}");
                }
            }
            ModeUiAction::ImageCycleColor => {
                self.workspace.interactive.paint.cycle_color();
                self.mode_status = "cycled paint color".to_string();
            }
            ModeUiAction::ImageUndo => {
                if let Some(doc) = self.workspace.interactive.image_doc.as_mut() {
                    if doc.has_active_stroke() {
                        let _ = doc.finish_interactive_stroke();
                    }
                    if doc.undo().is_some() {
                        self.mode_status = format!(
                            "image layer undo (undo={} redo={})",
                            doc.undo_len(),
                            doc.redo_len()
                        );
                    }
                } else if self.workspace.interactive.paint.undo() {
                    let ver = self
                        .workspace
                        .interactive
                        .paint
                        .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                    self.refresh_active_hero();
                    self.mode_status = format!("paint undo -> v{ver}");
                }
            }
            ModeUiAction::ImageRedo => {
                if let Some(doc) = self.workspace.interactive.image_doc.as_mut() {
                    if doc.has_active_stroke() {
                        let _ = doc.finish_interactive_stroke();
                    }
                    if doc.redo().is_some() {
                        self.mode_status = format!(
                            "image layer redo (undo={} redo={})",
                            doc.undo_len(),
                            doc.redo_len()
                        );
                    }
                } else if self.workspace.interactive.paint.redo() {
                    let ver = self
                        .workspace
                        .interactive
                        .paint
                        .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                    self.refresh_active_hero();
                    self.mode_status = format!("paint redo -> v{ver}");
                }
            }
            ModeUiAction::ImageAdjustRadius(delta) => {
                self.workspace.interactive.paint.adjust_radius(delta);
                self.mode_status = format!(
                    "brush radius {:.0}px",
                    self.workspace.interactive.paint.brush_radius
                );
            }
            ModeUiAction::ImageToggleEraser => {
                self.workspace.interactive.paint.toggle_eraser();
                self.mode_status = if self.workspace.interactive.paint.eraser {
                    "eraser active".to_string()
                } else {
                    "brush active".to_string()
                };
            }
            ModeUiAction::ImageCommitAssetDb => {
                if self.workspace.interactive.image_doc_active() {
                    self.workspace
                        .interactive
                        .sync_image_doc_to_habit_canvas()?;
                }
                let ver = self
                    .workspace
                    .interactive
                    .paint
                    .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                self.workspace.context.selected_uri =
                    Some("textures://hero/painted_albedo.png".to_string());
                self.mode_status = format!("committed AssetDb v{ver}");
            }
            ModeUiAction::ImageExportPng => {
                if self.workspace.interactive.image_doc_active() {
                    self.workspace
                        .interactive
                        .paint
                        .check_source(&self.workspace.context.doc.db)?;
                    let synced = self
                        .workspace
                        .interactive
                        .sync_image_doc_to_habit_canvas_returning_changed()?;
                    if synced {
                        let _ = self
                            .workspace
                            .interactive
                            .paint
                            .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                        self.refresh_active_hero();
                    }
                }
                let _ = self.export_image_png_to_scratch()?;
            }
            ModeUiAction::ImageToggleGamePreview => {
                let enabled = !self.game_preview().is_some_and(|p| p.enabled());
                self.select_view(if enabled { StudioMode::Engine } else { StudioMode::Paint });
                self.mode_status = if enabled {
                    if self.playtest.is_some() { "End playtest to view the runner" } else { "Game view on" }
                } else {
                    "Game view off"
                }.into();
            }
            ModeUiAction::ImageApplyToHero3d => {
                if self.workspace.interactive.image_doc_active() {
                    self.workspace
                        .interactive
                        .sync_image_doc_to_habit_canvas()?;
                    let _ = self
                        .workspace
                        .interactive
                        .paint
                        .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                }
                self.select_view(StudioMode::Paint);
                let _ = self.load_hero_mesh_to_visbuffer()?;
            }
            ModeUiAction::ImageApplyProcGraph => {
                let _ = self.apply_procedural_nodegraph_to_canvas()?;
            }
            ModeUiAction::ImageCycleProcSolid => {
                let _ = self.cycle_procedural_nodegraph_solid()?;
            }
            ModeUiAction::ImageProcUndo => {
                let _ = self.undo_procedural_nodegraph()?;
            }
            ModeUiAction::ImageProcRedo => {
                let _ = self.redo_procedural_nodegraph()?;
            }
            ModeUiAction::ImageToggleLayerMode => {
                if self.workspace.interactive.image_doc_active() {
                    let synced = self
                        .workspace
                        .interactive
                        .disable_image_doc_returning_synced()?;
                    if synced {
                        let ver = self
                            .workspace
                            .interactive
                            .paint
                            .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                        self.workspace.context.selected_uri =
                            Some("textures://hero/painted_albedo.png".to_string());
                        self.refresh_active_hero();
                        self.mode_status = format!("64x64 Habit canvas mode (synced v{ver})");
                    } else {
                        self.mode_status = "64x64 Habit canvas mode".to_string();
                    }
                } else {
                    let dim = studio_shell::DEFAULT_IMAGE_DOC_DIM;
                    self.workspace.interactive.ensure_image_doc(dim, dim)?;
                    self.workspace.interactive.sync_image_doc_preview()?;
                    self.mode_status = format!("multi-layer {dim}x{dim} active");
                }
            }
            ModeUiAction::ImageLayerAdd => {
                let idx = self.workspace.interactive.add_image_layer(
                    None,
                    raster::layer::BlendMode::Normal,
                    1.0,
                )?;
                let name = self
                    .workspace
                    .interactive
                    .image_doc
                    .as_ref()
                    .and_then(|d| d.layer(idx))
                    .map_or("Layer", |l| l.name.as_str())
                    .to_string();
                self.mode_status = format!("added layer #{idx} ({name})");
            }
            ModeUiAction::ImageLayerPrev => {
                if self.workspace.interactive.image_doc_active() {
                    let idx = self.workspace.interactive.cycle_image_layer(-1)?;
                    self.mode_status = format!("active layer #{idx}");
                }
            }
            ModeUiAction::ImageLayerNext => {
                if self.workspace.interactive.image_doc_active() {
                    let idx = self.workspace.interactive.cycle_image_layer(1)?;
                    self.mode_status = format!("active layer #{idx}");
                }
            }
            ModeUiAction::ImageLayerSelect(index) => {
                let idx = self.workspace.interactive.select_image_layer(index)?;
                self.mode_status = format!("active layer #{idx}");
            }
            ModeUiAction::ImageLayerToggleVisible => {
                if self.workspace.interactive.image_doc_active() {
                    let visible = self
                        .workspace
                        .interactive
                        .toggle_active_image_layer_visibility()?;
                    let idx = self.workspace.interactive.active_image_layer_index();
                    self.mode_status = format!(
                        "layer #{idx} {}",
                        if visible { "visible" } else { "hidden" }
                    );
                }
            }
            ModeUiAction::ImageCyclePbrChannel => {
                let ch = self.workspace.interactive.cycle_image_preview_channel();
                self.mode_status = format!("preview channel: {}", ch.label());
            }
            ModeUiAction::ImageSetPbrChannel(channel) => {
                self.workspace
                    .interactive
                    .set_image_preview_channel(channel);
                self.mode_status = format!("preview channel: {}", channel.label());
            }
            ModeUiAction::ImageSyncToHabit => {
                if self.workspace.interactive.image_doc_active() {
                    self.workspace
                        .interactive
                        .sync_image_doc_to_habit_canvas()?;
                    let ver = self
                        .workspace
                        .interactive
                        .paint
                        .commit_to_asset_db(&mut self.workspace.context.doc.db)?;
                    self.refresh_active_hero();
                    self.mode_status = format!("synced multi-layer -> Habit v{ver}");
                }
            }
            ModeUiAction::DevScanWorkspace => {
                let _ = self.scan_dev_workspace()?;
            }
            ModeUiAction::DevBuildDebug | ModeUiAction::DevDiff
            | ModeUiAction::DevBookmark | ModeUiAction::DevReopen
            | ModeUiAction::DevGoToDefinition | ModeUiAction::DevSafeRename => self.dev_session_action(action)?,
            ModeUiAction::DevPrevCrate => {
                if let Some((forge_root, _)) = resolve_forge_and_repo_roots() {
                    let dev = &mut self.workspace.interactive.dev;
                    if !dev.crates.is_empty() {
                        let next = if dev.selected_crate_idx == 0 {
                            dev.crates.len() - 1
                        } else {
                            dev.selected_crate_idx - 1
                        };
                        dev.select_crate(next, &forge_root);
                    }
                }
            }
            ModeUiAction::DevNextCrate => {
                if let Some((forge_root, _)) = resolve_forge_and_repo_roots() {
                    let dev = &mut self.workspace.interactive.dev;
                    if !dev.crates.is_empty() {
                        let next = (dev.selected_crate_idx + 1) % dev.crates.len();
                        dev.select_crate(next, &forge_root);
                    }
                }
            }
            ModeUiAction::DevPrevFile => {
                if let Some((forge_root, _)) = resolve_forge_and_repo_roots() {
                    let dev = &mut self.workspace.interactive.dev;
                    if !dev.files.is_empty() {
                        let next = if dev.selected_file_idx == 0 {
                            dev.files.len() - 1
                        } else {
                            dev.selected_file_idx - 1
                        };
                        dev.select_file(next, &forge_root);
                    }
                }
            }
            ModeUiAction::DevNextFile => {
                if let Some((forge_root, _)) = resolve_forge_and_repo_roots() {
                    let dev = &mut self.workspace.interactive.dev;
                    if !dev.files.is_empty() {
                        let next = (dev.selected_file_idx + 1) % dev.files.len();
                        dev.select_file(next, &forge_root);
                    }
                }
            }
            ModeUiAction::DevJumpNextSymbol => {
                if let Some((line_idx, sym)) = self.workspace.interactive.dev.jump_next_symbol() {
                    self.mode_status = format!("sym: {sym} L{}", line_idx + 1);
                } else {
                    self.mode_status = "no rust symbol in file".to_string();
                }
            }
            ModeUiAction::DevJumpError => {
                let Some((forge_root, _)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate projects/forge root for error jump".to_string());
                };
                match self.workspace.interactive.dev.jump_to_first_error(&forge_root) {
                    Ok((path, line, col)) => {
                        self.mode_status = format!("jump {path}:{line}:{col}");
                    }
                    Err(msg) => {
                        self.mode_status = msg;
                    }
                }
            }
            ModeUiAction::DevRunCheck => {
                let Some((_, repo_root)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate repository root for check".to_string());
                };
                if self.workspace.interactive.dev.crates.is_empty() {
                    let _ = self.scan_dev_workspace()?;
                }
                self.start_dev_cargo(repo_root, dev_jobs::DevCargoKind::Check)?;
            }
            ModeUiAction::DevRunTest => {
                let Some((_, repo_root)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate repository root for test".to_string());
                };
                if self.workspace.interactive.dev.crates.is_empty() {
                    let _ = self.scan_dev_workspace()?;
                }
                self.start_dev_cargo(repo_root, dev_jobs::DevCargoKind::Test)?;
            }
            ModeUiAction::DevRunClippy => {
                let Some((_, repo_root)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate repository root for clippy".to_string());
                };
                if self.workspace.interactive.dev.crates.is_empty() {
                    let _ = self.scan_dev_workspace()?;
                }
                self.start_dev_cargo(repo_root, dev_jobs::DevCargoKind::Clippy)?;
            }
            ModeUiAction::DevToggleEdit => {
                self.workspace.interactive.dev.toggle_editing();
                self.mode_status = if self.workspace.interactive.dev.editing {
                    "dev: editing (Ctrl+S save)".to_string()
                } else {
                    "dev: read-only".to_string()
                };
            }
            ModeUiAction::DevToggleLog => {
                self.workspace.interactive.dev.toggle_output_view();
                self.mode_status = if self.workspace.interactive.dev.show_output {
                    "dev: build/test log".to_string()
                } else {
                    "dev: source editor".to_string()
                };
            }
            ModeUiAction::DevCursorUp => {
                self.workspace.interactive.dev.move_cursor(-1);
            }
            ModeUiAction::DevCursorDown => {
                self.workspace.interactive.dev.move_cursor(1);
            }
            ModeUiAction::DevSaveFile => {
                let Some((forge_root, _)) = resolve_forge_and_repo_roots() else {
                    return Err("could not locate projects/forge root for save".to_string());
                };
                let saved = self
                    .workspace
                    .interactive
                    .dev
                    .save_current_file(&forge_root)?;
                let name = saved.file_name().and_then(|s| s.to_str()).unwrap_or("file");
                self.mode_status = format!("saved {name}");
            }
            ModeUiAction::AudioOpenMix | ModeUiAction::AudioRenderMix
            | ModeUiAction::AudioCloseMix => return self.mix_action(action),
            ModeUiAction::AudioDaw(sub) => return self.daw_action(sub),
            ModeUiAction::AudioTogglePlay => {
                self.workspace.interactive.audio.toggle_play();
                self.mode_status = if self.workspace.interactive.audio.playing {
                    "audio playing".to_string()
                } else {
                    "audio stopped".to_string()
                };
            }
            ModeUiAction::AudioAdjustBpm(delta) => {
                let audio = &mut self.workspace.interactive.audio;
                audio.bpm = (audio.bpm + delta).clamp(40.0, 240.0);
                self.mode_status = format!("bpm {:.0}", audio.bpm);
            }
            ModeUiAction::AudioToggleMute(track) => {
                self.workspace.interactive.audio.toggle_track_mute(track);
                let muted = self
                    .workspace
                    .interactive
                    .audio
                    .track_muted
                    .get(track)
                    .copied()
                    .unwrap_or(false);
                self.mode_status = if muted {
                    format!("track T{track} muted")
                } else {
                    format!("track T{track} active")
                };
            }
            ModeUiAction::AudioSelectNextTrack => {
                self.workspace.interactive.audio.select_next_track();
                let t = self.workspace.interactive.audio.selected_track;
                self.mode_status = format!(
                    "audio track: {} ({:.0}%)",
                    studio_shell::AudioPatternState::track_name(t),
                    self.workspace.interactive.audio.track_gain[t] * 100.0
                );
            }
            ModeUiAction::AudioAdjustSelectedGain(delta) => {
                let t = self.workspace.interactive.audio.selected_track;
                self.workspace.interactive.audio.adjust_track_gain(t, delta);
                self.mode_status = format!(
                    "{} gain {:.0}%",
                    studio_shell::AudioPatternState::track_name(t),
                    self.workspace.interactive.audio.track_gain[t] * 100.0
                );
            }
            ModeUiAction::AudioCycleMasterFx => {
                let fx = self.workspace.interactive.audio.cycle_master_fx();
                self.mode_status = format!("audio fx: {}", fx.as_str());
            }
            ModeUiAction::AudioToggleStereo => {
                self.workspace.interactive.audio.toggle_stereo_export();
                self.mode_status = if self.workspace.interactive.audio.stereo_export {
                    "audio: STEREO".to_string()
                } else {
                    "audio: MONO".to_string()
                };
            }
            ModeUiAction::AudioToggleStep { track, step } => {
                let _ = apply_studio_action(
                    &mut self.workspace,
                    StudioAction::AudioToggleStep { track, step },
                )?;
                self.mode_status = format!("pad T{track}:S{step}");
            }
            ModeUiAction::AudioPublishWav => {
                if self.workspace.interactive.audio.stereo_export {
                    let dsp = capability_pipeline::execute_real_audio_dsp_wav(
                        &mut self.workspace.interactive.audio,
                        &mut self.workspace.context.doc.db,
                    )?;
                    self.workspace.context.selected_uri =
                        Some("audio://masters/track_01_master.wav".to_string());
                    self.mode_status = format!(
                        "audio-dsp wav ({}B, {} nodes)",
                        dsp.wav_bytes.len(),
                        dsp.graph_eval_order.len()
                    );
                } else {
                    let uri =
                        apply_studio_action(&mut self.workspace, StudioAction::AudioSynthesizeWav)?;
                    self.mode_status = format!(
                        "wav {} ({}B)",
                        uri, self.workspace.interactive.audio.last_wav_bytes
                    );
                }
            }
            ModeUiAction::MediaOpenCut | ModeUiAction::MediaCloseCut
            | ModeUiAction::MediaSelectShot(_) | ModeUiAction::MediaAdjustDissolve(_)
            | ModeUiAction::MediaCutUndo | ModeUiAction::MediaCutRedo
            | ModeUiAction::MediaSaveCut | ModeUiAction::MediaRenderCut => return self.cut_action(action),
            ModeUiAction::MediaTogglePlay => {
                self.workspace.interactive.media.toggle_play();
                self.mode_status = if self.workspace.interactive.media.playing {
                    "media playing".to_string()
                } else {
                    "media paused".to_string()
                };
            }
            ModeUiAction::MediaNextClip => {
                self.workspace.interactive.media.select_next_clip();
                if let Some(c) = self
                    .workspace
                    .interactive
                    .media
                    .clips
                    .get(self.workspace.interactive.media.selected_clip_idx)
                {
                    self.mode_status = format!("clip: {}", c.name);
                }
            }
            ModeUiAction::MediaTrimSelected(delta) => {
                self.adjust_media_clip(|media| media.trim_selected(delta))?;
                if let Some(c) = self
                    .workspace
                    .interactive
                    .media
                    .clips
                    .get(self.workspace.interactive.media.selected_clip_idx)
                {
                    self.mode_status = format!("trim {} -> {:.1}s", c.name, c.duration_sec);
                }
            }
            ModeUiAction::MediaSplitClip => {
                if self.split_media_clip()? {
                    self.mode_status = format!(
                        "split -> {} clips",
                        self.workspace.interactive.media.clips.len()
                    );
                } else {
                    self.mode_status = "clip too short to split".to_string();
                }
            }
            ModeUiAction::MediaAdjustGain(delta) => {
                self.adjust_media_clip(|media| media.adjust_gain(delta))?;
                if let Some(c) = self
                    .workspace
                    .interactive
                    .media
                    .clips
                    .get(self.workspace.interactive.media.selected_clip_idx)
                {
                    self.mode_status = format!("gain {:+.1} dB", c.gain_db);
                }
            }
            ModeUiAction::MediaScrub(norm) => {
                let len = self.workspace.interactive.media.timeline_len_sec;
                self.workspace.interactive.media.scrub_to(norm * len);
                self.sync_timeline_playhead_from_media();
                self.mode_status = format!(
                    "playhead {:.2}s",
                    self.workspace.interactive.media.playhead_sec
                );
            }
            ModeUiAction::MediaExportEdl => {
                let (uri, edl) = self
                    .workspace
                    .interactive
                    .media
                    .export_edl_and_publish(&mut self.workspace.context.doc)?;
                self.workspace.context.selected_uri = Some(uri.clone());
                let _ = write_scratch_text("media-master.edl", &edl)?;
                self.mode_status = format!("EDL {} ({}B)", uri, edl.len());
            }
            ModeUiAction::MediaExportMp4 => {
                let mp4_path = resolve_scratch_file("reel_master.mp4");
                let bytes = self.export_media_mp4(&mp4_path, 30)?;
                self.mode_status = format!("MP4 exported ({bytes}B)");
            }
            ModeUiAction::EdaProject(command) => {
                self.eda_command(command)?;
            }
            ModeUiAction::EdaToggleLayer => {
                self.workspace.interactive.eda.toggle_layer();
                self.mode_status = if self.workspace.interactive.eda.active_layer == 0 {
                    "EDA layer: TOP".to_string()
                } else {
                    "EDA layer: BOT".to_string()
                };
            }
            ModeUiAction::EdaToggleCell { gx, gy } => {
                if self.workspace.interactive.eda.toggle_trace(gx, gy) {
                    let _ = capability_pipeline::execute_real_eda_drc(
                        &mut self.workspace.interactive.eda,
                    )?;
                    self.workspace.interactive.eda.last_gerber_bytes = 0;
                    self.mode_status = format!("trace ({gx},{gy})");
                } else {
                    return Err("Expected an editable board cell".into());
                }
            }
            ModeUiAction::EdaRunDrc => {
                let v = capability_pipeline::execute_real_eda_drc(
                    &mut self.workspace.interactive.eda,
                )?;
                self.mode_status = format!("DRC: {v} violations (eda-pcb)");
            }
            ModeUiAction::EdaClearTraces => {
                self.workspace.interactive.eda.clear_traces();
                let _ = capability_pipeline::execute_real_eda_drc(
                    &mut self.workspace.interactive.eda,
                )?;
                self.workspace.interactive.eda.last_gerber_bytes = 0;
                self.mode_status = "EDA traces cleared".to_string();
            }
            ModeUiAction::EdaExportGerber => {
                self.eda_command("eda_export")?;
            }
            ModeUiAction::Notebook(command) => self.notebook_action(command)?,
            ModeUiAction::Motor(command) => {
                if self.active_studio != StudioId::SimAnalysis || self.playtest.is_some() {
                    return Err("switch to Sim to edit a motor diagram".into());
                }
                self.mode_status = self.workspace.interactive.motor.apply(command)?;
            }
            ModeUiAction::SimSuite(action) => {
                if self.active_studio != StudioId::SimAnalysis || self.playtest.is_some() {
                    return Err("switch to Sim to use the Simulation Suite".into());
                }
                let status = self
                    .workspace
                    .interactive
                    .sim_suite
                    .apply(action, &mut self.workspace.context.doc)?;
                if matches!(action, sim_suite_panel::SimSuiteAction::RunSuite) {
                    self.workspace.context.selected_uri =
                        Some(sim_suite_panel::SIM_SUITE_REPORT_URI.to_string());
                }
                self.mode_status = status;
            }
            ModeUiAction::SimCyclePreset => {
                self.edit_simulation(|sim| sim.cycle_preset())?;
                self.mode_status = format!("sim: {}", self.workspace.interactive.sim.preset_name());
            }
            ModeUiAction::SimToggleFootprint => {
                if self.workspace.interactive.sim.preset_idx == 1 {
                    self.edit_simulation(|sim| sim.supported_strip = !sim.supported_strip)?;
                    self.mode_status = if self.workspace.interactive.sim.supported_strip {
                        "Uniform load over middle quarter".into()
                    } else {
                        "Midspan line load".into()
                    };
                }
            }
            ModeUiAction::SimCheckMesh => {
                self.workspace.switch_mode(StudioMode::Sim);
                let res = capability_pipeline::check_fem_mesh(
                    &mut self.workspace.interactive.sim,
                    &mut self.workspace.context.doc,
                )?;
                self.workspace.context.selected_uri = Some(res.asset_uri);
                let check = res.refinement.ok_or("missing mesh comparison")?;
                self.mode_status = match (check.peak_change_pct, check.rms_change_pct) {
                    (Some(p), Some(r)) => format!("2X MESH PEAK {p:+.1}% RMS {r:+.1}%"),
                    _ => "2X MESH ZERO LOAD".into(),
                };
            }
            ModeUiAction::SimAdjustLoad(delta) => {
                self.edit_simulation(|sim| sim.adjust_load(delta))?;
                self.mode_status = format!("load: {:.0} kN", self.workspace.interactive.sim.load_kn);
            }
            ModeUiAction::SimAdjustStiffness(delta) => {
                self.edit_simulation(|sim| sim.adjust_stiffness(delta))?;
                self.mode_status = format!("E: {:.0} GPa", self.workspace.interactive.sim.stiffness_gpa);
            }
            ModeUiAction::SimSolveAndPublish => {
                self.workspace.switch_mode(StudioMode::Sim);
                let res = capability_pipeline::execute_real_fem_solve(
                    &mut self.workspace.interactive.sim,
                    &mut self.workspace.context.doc,
                )?;
                self.workspace.context.selected_uri = Some(res.asset_uri.clone());
                self.mode_status = format!(
                    "FEM 3D {} (d={:.2}mm, {} tets)",
                    res.asset_uri,
                    self.workspace.interactive.sim.max_deflection_mm,
                    res.tet_count
                );
            }
        }
        Ok(())
    }

    // A failed save must not unwind the window loop and strand other drafts.
    // Keep the programmatic action fallible for scripts and callers.
    fn dispatch_ui_action(&mut self, action: ModeUiAction) -> Result<(), String> {
        match self.execute_mode_ui_action(action) {
            Err(message) if self.graph_draft.is_some() && matches!(action,
                ModeUiAction::ImageApplyProcGraph | ModeUiAction::ImageCycleProcSolid
                | ModeUiAction::ImageProcUndo | ModeUiAction::ImageProcRedo) => {
                self.mode_status = message;
                Ok(())
            }
            Err(message) if matches!(action, ModeUiAction::Habit(_)) => {
                self.mode_status = format!("Level error: {message}");
                Ok(())
            }
            Err(message) if matches!(action, ModeUiAction::Notebook(_)) => {
                self.mode_status = format!("Notebook error: {message}");
                Ok(())
            }
            Err(message) if self.showing_cut() || action == ModeUiAction::MediaOpenCut => {
                self.mode_status = format!("Cut error: {message}");
                Ok(())
            }
            Err(message) if self.showing_mix() || action == ModeUiAction::AudioOpenMix => {
                self.mode_status = format!("Mix error: {message}");
                Ok(())
            }
            Err(message) if matches!(action, ModeUiAction::AudioDaw(_)) => {
                self.mode_status = format!("DAW error: {message}");
                Ok(())
            }
            Err(message) if self.showing_eda() => {
                self.mode_status = format!("Board error: {message}");
                Ok(())
            }
            Err(message) if matches!(action, ModeUiAction::Motor(_)) => {
                self.mode_status = format!("Motor error: {message}");
                Ok(())
            }
            Err(message) if matches!(
                action,
                ModeUiAction::ModelCommand(_)
                    | ModeUiAction::StudyCommand(_)
                    | ModeUiAction::DccStageScrubNext
                    | ModeUiAction::DccStageToggleFootIk
                    | ModeUiAction::DccStageInspectUsd
                    | ModeUiAction::DccStageRenderLookdev
            ) => {
                self.mode_status = message;
                Ok(())
            }
            Err(message) if action == ModeUiAction::DevSaveFile => {
                self.mode_status = format!("Save failed: {message}");
                self.workspace.interactive.dev.save_error = Some(self.mode_status.clone());
                Ok(())
            }
            Err(message) if self.active_studio == StudioId::DevSelfHost => {
                self.mode_status = format!("Dev error: {message}");
                Ok(())
            }
            result => result,
        }
    }

    fn paint_image_doc_dab(&mut self, u: f32, v: f32, start_stroke: bool) -> Result<(), String> {
        let active_pen = self.pointer.active_pen();
        let brush_color = if self.workspace.interactive.paint.eraser {
            [216, 198, 174, 255]
        } else {
            self.workspace.interactive.paint.brush_color
        };
        let brush_radius = self.workspace.interactive.paint.brush_radius;
        let stabilize = self.workspace.interactive.image_stabilize;
        let layer_idx = self.workspace.interactive.active_image_layer_index();
        let canvas = self.mode_ui_frame().rect(modes_ui::IMG_CANVAS_RECT);
        let Some(doc) = self.workspace.interactive.image_doc.as_mut() else {
            return Ok(());
        };
        let doc_w = doc.width();
        let doc_h = doc.height();
        let dab = active_pen
            .and_then(|pen| pen_input::pen_sample_to_stylus_dab_auto(pen, canvas, doc_w, doc_h))
            .unwrap_or_else(|| {
                let cx = f64::from(u.clamp(0.0, 1.0)) * f64::from(doc_w.saturating_sub(1));
                let cy = f64::from(v.clamp(0.0, 1.0)) * f64::from(doc_h.saturating_sub(1));
                let pressure = if self.pen_pressure.is_finite() {
                    self.pen_pressure.clamp(0.05, 1.0)
                } else {
                    1.0
                };
                raster::paint::StylusDab::new([cx, cy], pressure, 0.0, 0.0, 0.0)
            });
        let min_dim = f64::from(doc_w.min(doc_h));
        let size_scale =
            (f64::from(brush_radius.max(0.5)) / 4.0) * (min_dim / 256.0).clamp(0.15, 2.0) * 0.45;
        let options = raster::paint::BrushOptions {
            size_scale,
            hardness: 0.75,
            opacity_scale: 0.95,
            stabilize,
        };
        if start_stroke {
            if doc.has_active_stroke() {
                let _ = doc.finish_interactive_stroke();
            }
            doc.begin_interactive_stroke(layer_idx, brush_color, options)
                .map_err(|e| e.to_string())?;
        } else if !doc.has_active_stroke() {
            doc.begin_interactive_stroke(layer_idx, brush_color, options)
                .map_err(|e| e.to_string())?;
        }
        let change = doc.push_interactive_dab(dab).map_err(|e| e.to_string())?;
        self.mode_status = format!(
            "layer #{layer_idx} {} ({} tiles)",
            if start_stroke { "stroke" } else { "dab" },
            change.tiles.len()
        );
        Ok(())
    }

    pub fn click_mode_ui(&mut self, x: i32, y: i32) -> Result<bool, String> {
        if self.material_click(x, y) {
            return Ok(true);
        }
        if self.active_studio == StudioId::DevSelfHost && self.debug.is_some() {
            self.click_debug_panel(x, y);
            return Ok(true);
        }
        let action = if self.showing_habit() {
            self.habit.as_deref().and_then(|editor| habit_editor::hit(editor, x, y)).map(ModeUiAction::Habit)
        } else if self.showing_game() && habit_editor::ENTRY.contains(x, y) {
            Some(ModeUiAction::Habit(habit_editor::Action::Enter))
        } else if self.showing_notebook() {
            sim_notebook::hit(x, y).map(ModeUiAction::Notebook)
        } else if self.showing_cut() {
            media_cut::hit(x, y)
        } else if self.showing_mix() {
            audio_mix::AudioMix::hit(x, y)
        } else if self.showing_daw_workspace() {
            daw_workspace::hit(x, y).map(ModeUiAction::AudioDaw)
        } else if self.showing_study() {
            study_panel::StudyPanel::hit(x, y).map(ModeUiAction::StudyCommand)
        } else if self.showing_sim_suite() {
            sim_suite_panel::hit(x, y).map(ModeUiAction::SimSuite)
        } else if self.showing_motor() {
            motor_panel::hit(x, y).map(ModeUiAction::Motor)
        } else {
            hit_test_mode_ui_in(self.mode_ui_frame(), self.active_studio, x, y, false).filter(|act| {
                !((self.showing_game() || !self.workspace.interactive.image_doc_active())
                    && matches!(
                        act,
                        ModeUiAction::ImageLayerAdd
                            | ModeUiAction::ImageLayerPrev
                            | ModeUiAction::ImageLayerNext
                            | ModeUiAction::ImageLayerToggleVisible
                            | ModeUiAction::ImageCyclePbrChannel
                            | ModeUiAction::ImageSyncToHabit
                    ))
            })
        };
        if let Some(action) = action {
            self.dispatch_ui_action(action)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Syncs the active DCC stage's deterministic `dcc_stage=v1;...` descriptor into both
    /// the paint canvas metadata and `AssetDb` (`MESH`). Upserting on each scrub, IK toggle,
    /// USD inspection, or asset/state reload is intentional so downstream AssetDb revision
    /// observers (e.g. Game Preview) stay synchronized with the current pose and bounds.
    fn sync_dcc_stage_mesh_descriptor(&mut self) {
        let bytes = self
            .workspace
            .interactive
            .dcc
            .deterministic_mesh_descriptor_bytes();
        self.workspace
            .interactive
            .paint
            .set_dcc_mesh_descriptor(bytes.clone());
        let db = &mut self.workspace.context.doc.db;
        if db.get_by_uri(studio_shell::interactive::MESH).is_some() {
            let mut meta = std::collections::BTreeMap::new();
            meta.insert("studio".to_owned(), "DCC Studio".to_owned());
            meta.insert("node".to_owned(), "4.3".to_owned());
            db.upsert(
                studio_shell::interactive::MESH,
                asset_db::AssetKind::Mesh,
                bytes,
                meta,
            );
        }
    }

    /// Returns mutable access to the active DCC Stage session (`GAP2-04`), initializing it lazily.
    pub fn dcc_stage_session(&mut self) -> Result<&mut dcc_stage::DccStageSession, String> {
        self.workspace.interactive.dcc.ensure_session()
    }

    /// Scrubs the active DCC Stage rig/clip to `time_sec`, updating IK/DQS pose and mesh descriptor.
    pub fn dcc_stage_scrub_pose(&mut self, time_sec: f64) -> Result<String, String> {
        let summary = self.workspace.interactive.dcc.scrub_pose(time_sec)?;
        self.sync_dcc_stage_mesh_descriptor();
        self.mode_status = format!("dcc scrub -> t={time_sec:.2}s");
        Ok(summary)
    }

    /// Advances the active DCC Stage scrub timestamp by one step and updates the mesh descriptor.
    pub fn dcc_stage_scrub_next(&mut self) -> Result<String, String> {
        let summary = self.workspace.interactive.dcc.scrub_next_step()?;
        self.sync_dcc_stage_mesh_descriptor();
        let t = self
            .workspace
            .interactive
            .dcc
            .session()
            .map(|s| s.state.scrub_time_sec)
            .unwrap_or(0.0);
        self.mode_status = format!("dcc scrub -> t={t:.2}s");
        Ok(summary)
    }

    /// Toggles bipedal foot IK on the active DCC Stage session and re-evaluates the current pose.
    pub fn dcc_stage_toggle_foot_ik(&mut self) -> Result<bool, String> {
        let enabled = self.workspace.interactive.dcc.toggle_foot_ik()?;
        self.sync_dcc_stage_mesh_descriptor();
        self.mode_status = format!("dcc foot_ik -> {}", if enabled { "on" } else { "off" });
        Ok(enabled)
    }

    /// Inspects an OpenUSD stage via `scene::usd_backend` and updates DCC Stage state.
    pub fn dcc_stage_inspect_usd(
        &mut self,
        path: &Path,
        preferred_backend: Option<dcc_stage::UsdBackendKind>,
        time_code: Option<f64>,
    ) -> Result<dcc_stage::UsdStageInspection, String> {
        let inspection = self
            .workspace
            .interactive
            .dcc
            .open_usd_stage(path, preferred_backend, time_code)?;
        self.sync_dcc_stage_mesh_descriptor();
        self.mode_status = format!(
            "usd {:?}: {} prims ({} meshes)",
            inspection.active_backend,
            inspection.prims.len(),
            inspection.mesh_count
        );
        Ok(inspection)
    }

    /// Inspects the currently loaded USD stage, or the tracked Forge fixture (`transforms.usda`).
    pub fn dcc_stage_inspect_default_usd(&mut self) -> Result<dcc_stage::UsdStageInspection, String> {
        let existing = self
            .workspace
            .interactive
            .dcc
            .session()
            .and_then(|s| s.state.usd_stage_path.as_deref())
            .map(PathBuf::from)
            .filter(|p| p.is_file());
        let usd_path = if let Some(path) = existing {
            path
        } else {
            let forge_root = resolve_forge_and_repo_roots()
                .map(|(forge, _)| forge)
                .ok_or_else(|| "unable to locate forge root for USD fixture".to_owned())?;
            let primary = forge_root.join("core/scene/tests/fixtures/usd/transforms.usda");
            if primary.is_file() {
                primary
            } else {
                let alt = forge_root.join("core/scene/tests/fixtures/usd/hierarchy.usda");
                if alt.is_file() {
                    alt
                } else {
                    return Err("no tracked USD fixture found in core/scene/tests/fixtures/usd".to_owned());
                }
            }
        };
        self.dcc_stage_inspect_usd(&usd_path, None, None)
    }

    /// Loads a rigged glTF character (e.g. `rigged_biped.gltf`) into the active DCC Stage session.
    pub fn dcc_stage_load_rig_gltf(&mut self, path: &Path) -> Result<String, String> {
        let summary = self.workspace.interactive.dcc.load_rig_gltf(path)?;
        self.sync_dcc_stage_mesh_descriptor();
        self.mode_status = format!(
            "dcc rig loaded: {}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("rig.gltf")
        );
        Ok(summary)
    }

    /// Ingests an artist-authored `.glb` or `.vrm` character via `open_human::load_open_character`.
    pub fn dcc_stage_load_open_character(
        &mut self,
        path: &Path,
    ) -> Result<dcc_stage::DccCharacterSummary, String> {
        let summary = self.workspace.interactive.dcc.load_open_character(path)?;
        self.sync_dcc_stage_mesh_descriptor();
        let label = summary
            .vrm_title
            .as_deref()
            .or_else(|| path.file_name().and_then(|n| n.to_str()))
            .unwrap_or("character");
        self.mode_status = format!("dcc char: {label} ({} tris)", summary.triangle_count);
        Ok(summary)
    }

    /// Saves the active DCC Stage state JSON to `path`.
    pub fn dcc_stage_save_state(&mut self, path: &Path) -> Result<(), String> {
        self.workspace.interactive.dcc.save_state(path)?;
        self.mark_dcc_stage_saved();
        self.mode_status = format!(
            "dcc stage saved: {}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("stage.json")
        );
        Ok(())
    }

    /// Reloads DCC Stage state JSON from `path` and syncs the deterministic mesh descriptor.
    pub fn dcc_stage_load_state(&mut self, path: &Path) -> Result<(), String> {
        self.workspace.interactive.dcc.load_state(path)?;
        self.mark_dcc_stage_saved();
        self.sync_dcc_stage_mesh_descriptor();
        self.mode_status = format!(
            "dcc stage loaded: {}",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("stage.json")
        );
        Ok(())
    }

    /// Renders a headless single-frame lookdev PNG of the active DCC Stage geometry via `studio-render`.
    pub fn dcc_stage_render_lookdev_png(
        &mut self,
        out_png: &Path,
        config: Option<&dcc_lookdev::LookdevTurnaroundConfig>,
    ) -> Result<dcc_lookdev::LookdevFrameResult, String> {
        let result = self
            .workspace
            .interactive
            .dcc
            .render_lookdev_png(out_png, config)?;
        self.mode_status = format!(
            "lookdev {}x{} {}",
            result.verification.width,
            result.verification.height,
            if result.verification.is_non_blank {
                "ok"
            } else {
                "blank"
            }
        );
        Ok(result)
    }

    /// Renders a headless preview lookdev PNG to `scratch/dcc_stage_lookdev.png`.
    ///
    /// Runs synchronously with [`dcc_lookdev::LookdevTurnaroundConfig::preview_from_camera_state`]
    /// (capped at `128x128`, `1 spp`) so UI clicks stay responsive; higher-resolution lookdev
    /// exports should be passed an explicit config or dispatched off the UI thread.
    pub fn dcc_stage_render_lookdev_to_scratch(
        &mut self,
    ) -> Result<dcc_lookdev::LookdevFrameResult, String> {
        let out_png = resolve_scratch_file("dcc_stage_lookdev.png");
        self.dcc_stage_render_lookdev_png(&out_png, None)
    }

    /// Renders a headless multi-angle turnaround sequence of the active DCC Stage geometry via `studio-render`.
    pub fn dcc_stage_render_turnaround(
        &mut self,
        out_dir: &Path,
        config: Option<&dcc_lookdev::LookdevTurnaroundConfig>,
    ) -> Result<dcc_lookdev::LookdevTurnaroundResult, String> {
        let result = self
            .workspace
            .interactive
            .dcc
            .render_lookdev_turnaround(out_dir, config)?;
        self.mode_status = format!("turnaround {} frames", result.frames.len());
        Ok(result)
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
            .unwrap_or([0.0, sample_terrain_height(&self.sculpt_positions, 0.0, 0.0), 0.0]);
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
        pie.player_pos[1] =
            sample_terrain_height(&self.sculpt_positions, pie.player_pos[0], pie.player_pos[2]);

        pie.drone_phase += dt;
        let drone_delta = 1.8 * dt;
        for ent in &mut pie.active_entities {
            if ent.kind == LevelEntityKind::PatrolDrone {
                let ang = pie.drone_phase * 2.2 + ent.id as f32;
                let half = TERRAIN_WORLD_SIZE * 0.5 - 1.0;
                ent.pos[0] = (ent.pos[0] + ang.cos() * drone_delta).clamp(-half, half);
                ent.pos[2] = (ent.pos[2] + ang.sin() * drone_delta).clamp(-half, half);
                ent.pos[1] = sample_terrain_height(&self.sculpt_positions, ent.pos[0], ent.pos[2]);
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
        if !newly_collected.is_empty() {
            pie.collected_ids.extend(newly_collected);
            let all_done = pie.collected_ids.len() >= pie.total_crystals && pie.total_crystals > 0;
            self.pie_audio_trigger = Some(if all_done { 2 } else { 1 });
        }
        self.playtest = Some(pie);
        true
    }

    pub fn export_playable_level(&self, name: &str) -> PlayableLevel {
        let mut lvl = PlayableLevel::new(name);
        lvl.biome = self.active_biome;
        lvl.terrain_world_size = TERRAIN_WORLD_SIZE;
        lvl.terrain_height_scale = TERRAIN_HEIGHT_SCALE;
        lvl.player_spawn = self
            .placed_entities
            .iter()
            .find(|e| e.kind == LevelEntityKind::PlayerSpawn)
            .map(|e| e.pos)
            .unwrap_or([0.0, sample_terrain_height(&self.sculpt_positions, 0.0, 0.0), 0.0]);
        lvl.sculpt_stamps = self.sculpt_stamps.clone();
        lvl.entities = self.placed_entities.clone();
        lvl.heightfield = self.loaded_heightfield.clone();
        lvl
    }

    pub fn export_level_to_path(&self, path: &Path) -> Result<PlayableLevel, String> {
        if self.showing_habit() {
            return Err("Use Save Copy for Habit levels".into());
        }
        let level = self.export_playable_level("studio_authored");
        level.save_to_path(path).map_err(|e| e.to_string())?;
        self.mark_level_saved();
        Ok(level)
    }

    pub fn export_and_launch_level(&mut self) -> Result<PathBuf, String> {
        let out_path = resolve_scratch_file("studio-level.bslevel");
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
                        self.last_level_status =
                            format!("saved {}, spawn err: {e}", out_path.display());
                        return Ok(out_path);
                    }
                }
            }
        }
        self.last_level_status = format!("exported {}", out_path.display());
        Ok(out_path)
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

    // =========================================================================
    // Wave 3 Interactive GPU Viewport, Ray-Picking, Gizmo, Watcher & Bg Jobs
    // =========================================================================

    /// Lazily initializes the Wave 3 `LiveViewportEngine` (`GpuPathTracer`, `RayQueryService`,
    /// OCIO ACES 2.0 `GpuLut3D`, `GpuHdriEnvMap`), using `DerivedCache` when available.
    pub fn ensure_live_viewport(&mut self) -> Result<&mut LiveViewportEngine, String> {
        if self.live_viewport.is_none() {
            let cache_opt = self.asset_sync.as_mut().map(|s| &mut s.derived_cache);
            let engine = LiveViewportEngine::new(cache_opt)?;
            self.viewport_inspector.accum.active_rt_backend =
                engine.active_rt_backend_label().to_string();
            self.viewport_inspector.accum_dirty = true;
            if let Some(ref sync) = self.asset_sync {
                sync.sync_cache_telemetry(&mut self.viewport_inspector);
            }
            self.live_viewport = Some(engine);
        }
        Ok(self.live_viewport.as_mut().expect("initialized above"))
    }

    pub fn set_viewport_quality_mode(&mut self, mode: ViewportQualityMode) -> Result<(), String> {
        if mode == ViewportQualityMode::PathTraced {
            if self.vis_scene_source == VisBufferSceneSource::ImportedMesh {
                return Err("Live path tracing cannot display this mesh. Use Preview for model renders.".into());
            }
            let _ = self.ensure_live_viewport()?;
            self.viewport_inspector.quality_mode = mode;
            self.viewport_inspector.reset_accumulation();
            if self.viewport_inspector.selected_object_id.is_none() {
                self.select_viewport_object(Some(2)); // Default focus on GoldSphere
            }
            self.mode_status = format!(
                "viewport: PATHTRACED ({})",
                self.viewport_inspector.accum.active_rt_backend
            );
        } else {
            self.viewport_inspector.quality_mode = mode;
            self.mode_status = "viewport: PREVIEW".to_string();
        }
        Ok(())
    }

    pub fn set_viewport_aov_mode(&mut self, aov: ViewportAovMode) {
        self.viewport_inspector.aov_mode = aov;
        self.viewport_inspector.reset_accumulation();
        self.mode_status = format!("aov: {}", aov.label());
    }

    pub fn set_gizmo_mode(&mut self, mode: TransformGizmoMode) {
        self.viewport_inspector.gizmo_mode = mode;
        self.mode_status = format!("gizmo: {}", mode.label());
    }

    pub fn pan_viewport(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        self.viewport_inspector.camera.pan_immediate(dx, dy);
        let cam_view = self.compute_camera_view();
        let f = normalize3(cam_view.forward);
        let up_ref = if f[1].abs() > 0.99 {
            [0.0, 0.0, 1.0]
        } else {
            [0.0, 1.0, 0.0]
        };
        let right = normalize3(cross3(f, up_ref));
        let up = cross3(right, f);
        let scale = self.camera_distance() * 0.002;
        for k in 0..3 {
            self.camera_pan_offset[k] += -right[k] * dx * scale + up[k] * dy * scale;
        }
        if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
            self.viewport_inspector.mark_camera_moved();
        }
    }

    /// Click ray-picks an object in the interactive 3D viewport via `RayQueryService::batch_closest_hit`.
    pub fn pick_viewport_object_at_norm(
        &mut self,
        norm_x: f32,
        norm_y: f32,
    ) -> Result<Option<u64>, String> {
        let cam = self.viewport_inspector.camera.clone();
        let aspect = (VIEWPORT_3D_W.max(1) as f32) / (VIEWPORT_3D_H.max(1) as f32);
        let _ = self.ensure_live_viewport()?;
        let (picked, pick_ms) = {
            let engine = self.live_viewport.as_mut().unwrap();
            engine.pick_object_at_norm(&cam, aspect, norm_x, norm_y)?
        };
        self.viewport_inspector.accum.last_pick_ms = pick_ms;
        self.select_viewport_object(picked);
        Ok(picked)
    }

    pub fn select_viewport_object(&mut self, object_id: Option<u64>) {
        self.viewport_inspector.selected_object_id = object_id;
        if let Some(ref engine) = self.live_viewport {
            engine.refresh_inspector_selection(&mut self.viewport_inspector);
        }
        if let Some(ref tr) = self.viewport_inspector.selected_transform {
            self.mode_status = format!("picked {} (#{})", tr.name, tr.object_id);
        }
    }

    /// Edits the selected object's translation / rotation / scale and queues an incremental
    /// TLAS refit (without rebuilding BLAS or source meshes).
    pub fn transform_selected_object(
        &mut self,
        dpos: [f32; 3],
        drot: [f32; 3],
        dscale: [f32; 3],
    ) -> Result<bool, String> {
        let Some(sel_id) = self.viewport_inspector.selected_object_id else {
            return Ok(false);
        };
        let _ = self.ensure_live_viewport()?;
        let Some(engine) = self.live_viewport.as_mut() else {
            return Ok(false);
        };
        let Some(obj) = engine.find_object_mut(sel_id) else {
            return Ok(false);
        };
        for k in 0..3 {
            obj.transform.translation[k] += dpos[k];
            obj.transform.rotation_euler[k] += drot[k];
            obj.transform.scale[k] = (obj.transform.scale[k] + dscale[k]).clamp(0.05, 20.0);
        }
        engine.refresh_inspector_selection(&mut self.viewport_inspector);
        self.viewport_inspector.mark_scene_transform_changed();
        Ok(true)
    }

    /// Edits the selected object's material properties (albedo, roughness, metallic, emission)
    /// without rebuilding geometry or BVH.
    pub fn set_selected_material_properties(
        &mut self,
        albedo: Option<[f32; 3]>,
        roughness: Option<f32>,
        metallic: Option<f32>,
        emission: Option<[f32; 3]>,
    ) -> Result<bool, String> {
        let Some(sel_id) = self.viewport_inspector.selected_object_id else {
            return Ok(false);
        };
        let _ = self.ensure_live_viewport()?;
        let Some(engine) = self.live_viewport.as_mut() else {
            return Ok(false);
        };
        let Some(mat_id) = engine.find_object(sel_id).map(|o| o.transform.material_id as usize) else {
            return Ok(false);
        };
        let Some(mat) = engine.rt_scene.materials.get_mut(mat_id) else {
            return Ok(false);
        };
        if let Some(rgb) = albedo {
            mat.base_color = [
                rgb[0].clamp(0.0, 1.0),
                rgb[1].clamp(0.0, 1.0),
                rgb[2].clamp(0.0, 1.0),
            ];
        }
        if let Some(r) = roughness {
            mat.roughness = r.clamp(0.02, 1.0);
        }
        if let Some(m) = metallic {
            mat.metallic = m.clamp(0.0, 1.0);
        }
        if let Some(em) = emission {
            mat.emission = [em[0].max(0.0), em[1].max(0.0), em[2].max(0.0)];
            if let Some(base) = engine.base_emissions.get_mut(mat_id) {
                *base = mat.emission;
            }
        }
        engine.refresh_inspector_selection(&mut self.viewport_inspector);
        self.viewport_inspector.mark_material_or_lighting_changed();
        Ok(true)
    }

    pub fn set_viewport_lighting(
        &mut self,
        light_intensity: Option<f32>,
        exposure_ev: Option<f32>,
        aces_ocio: Option<bool>,
    ) {
        if let Some(int) = light_intensity {
            self.viewport_inspector.lighting.light_intensity = int.clamp(0.0, 20.0);
            self.viewport_inspector.mark_material_or_lighting_changed();
        }
        if let Some(ev) = exposure_ev {
            self.viewport_inspector.lighting.exposure_ev = ev.clamp(-8.0, 8.0);
            self.viewport_inspector.reset_accumulation();
        }
        if let Some(aces) = aces_ocio {
            self.viewport_inspector.lighting.aces_ocio_enabled = aces;
            self.viewport_inspector.reset_accumulation();
        }
    }

    /// Enables live `AssetWatcher` + `DerivedCache` + disk-persisted `AssetDb` polling.
    pub fn enable_asset_watcher(&mut self, watch_root: &Path, cache_root: &Path) -> Result<(), String> {
        let mut sync = StudioAssetSync::open(watch_root, cache_root)?;
        let _ = sync.poll_changes(&mut self.viewport_inspector)?;
        self.asset_sync = Some(sync);
        Ok(())
    }

    /// Polls `AssetWatcher`, reloads modified `.ppm`/`.png`/material files seamlessly into the GPU
    /// viewport, invalidates `DerivedCache`, and persists `AssetDb` to disk.
    pub fn poll_asset_watcher(&mut self) -> Result<usize, String> {
        let Some(ref mut sync) = self.asset_sync else {
            return Ok(0);
        };
        let changes = if sync.unified {
            sync.poll_changes_into(
                Some(&mut self.workspace.context.doc.db),
                &mut self.viewport_inspector,
            )?
        } else {
            sync.poll_changes(&mut self.viewport_inspector)?
        };
        if changes.is_empty() {
            return Ok(0);
        }

        let mut applied = 0usize;
        for (uri, kind, path) in &changes {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if (*kind == asset_db::AssetKind::Texture || ext == "ppm")
                && ext == "ppm"
                && let Ok(bytes) = std::fs::read(path)
                && let Ok((w, h, rgba)) = decode_ppm_rgba8(&bytes)
            {
                if let Some(ref mut engine) = self.live_viewport {
                    engine.reload_albedo_texture_rgba8(w, h, &rgba)?;
                }
                self.viewport_inspector.reset_accumulation();
                self.mode_status = format!("reloaded tex {uri}");
                applied += 1;
            } else if ext == "png" {
                if self.apply_watched_png(uri, path)? {
                    applied += 1;
                }
            } else if ext == "mat" || ext == "txt" {
                if let Ok(text) = std::fs::read_to_string(path) {
                    self.apply_watched_material_override(&text)?;
                    self.mode_status = format!("reloaded mat {uri}");
                    applied += 1;
                }
            } else {
                self.viewport_inspector.reset_accumulation();
                applied += 1;
            }
        }
        Ok(applied)
    }

    fn apply_watched_material_override(&mut self, text: &str) -> Result<(), String> {
        let mut albedo: Option<[f32; 3]> = None;
        let mut roughness: Option<f32> = None;
        let mut metallic: Option<f32> = None;
        let mut exposure: Option<f32> = None;
        let mut intensity: Option<f32> = None;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim();
                let val = v.trim();
                match key {
                    "albedo" => {
                        let parts: Vec<f32> = val
                            .split(',')
                            .filter_map(|p| p.trim().parse::<f32>().ok())
                            .collect();
                        if parts.len() == 3 {
                            albedo = Some([parts[0], parts[1], parts[2]]);
                        }
                    }
                    "roughness" => roughness = val.parse().ok(),
                    "metallic" => metallic = val.parse().ok(),
                    "exposure" => exposure = val.parse().ok(),
                    "intensity" => intensity = val.parse().ok(),
                    _ => {}
                }
            }
        }
        if self.viewport_inspector.selected_object_id.is_none() {
            self.viewport_inspector.selected_object_id = Some(2);
        }
        if albedo.is_some() || roughness.is_some() || metallic.is_some() {
            let _ = self.set_selected_material_properties(albedo, roughness, metallic, None)?;
        }
        if intensity.is_some() || exposure.is_some() {
            self.set_viewport_lighting(intensity, exposure, None);
        }
        Ok(())
    }

    /// Spawns a decoupled background `rigid-body` simulation job surviving window minimize/close.
    pub fn spawn_background_sim_job(&mut self, steps: usize) -> Result<u64, String> {
        let steps = steps.max(1);
        let job_id = self.bg_pool.spawn_job(format!("bg-sim-{steps}"), move |ctx| {
            use rigid_body::body::BodyDesc;
            use rigid_body::step::World;
            use rigid_body::Vec3;

            let mut world = World::new(
                capability_pipeline::default_rigid_settings()?,
                Vec3::new(0.0, -9.81, 0.0),
            )
            .map_err(|e| e.to_string())?;
            world
                .add_body(&BodyDesc::static_box(
                    Vec3::new(25.0, 0.5, 25.0),
                    Vec3::new(0.0, -0.5, 0.0),
                ))
                .map_err(|e| e.to_string())?;
            let body_id = world
                .add_body(&BodyDesc::dynamic_box(
                    12.5,
                    Vec3::new(0.10, 0.10, 0.10),
                    Vec3::new(0.0, 1.5, 0.0),
                ))
                .map_err(|e| e.to_string())?;

            for step in 0..steps {
                if ctx.is_cancelled() {
                    return Ok("cancelled".to_string());
                }
                world.step(1.0 / 60.0).map_err(|e| e.to_string())?;
                ctx.set_progress(
                    (step + 1) as f32 / steps as f32,
                    format!("rigid-body step {}/{}", step + 1, steps),
                );
            }
            let body = world.arena.get(body_id).map_err(|e| e.to_string())?;
            Ok(format!(
                "rigid-body solved {steps} steps (y={:.4}m vy={:.4}m/s)",
                body.position.y, body.linear_velocity.y
            ))
        })?;
        self.viewport_inspector.background_jobs = self.bg_pool.snapshot();
        Ok(job_id)
    }

    pub fn game_preview(&self) -> Option<&game_preview::GamePreview> {
        self.game_preview.as_deref()
    }

    fn showing_game(&self) -> bool {
        self.active_studio == StudioId::ImageTexture
            && self.playtest.is_none()
            && self.game_preview().is_some_and(|preview| preview.enabled())
    }

    fn install_material_generation(&mut self, generation: u64) {
        self.material_generation = generation;
        if let Some(preview) = self.game_preview.as_mut() {
            preview.invalidate();
        }
    }

    fn showing_fem(&self) -> bool {
        self.active_studio == StudioId::SimAnalysis && self.playtest.is_none()
    }

    fn showing_motor(&self) -> bool {
        self.showing_fem() && self.workspace.interactive.motor.visible()
    }

    pub fn showing_sim_suite(&self) -> bool {
        self.showing_fem() && self.workspace.interactive.sim_suite.visible()
    }

    pub fn select_studio(&mut self, studio: StudioId) {
        self.select_view(self.provider_mode(studio));
    }

    pub fn run_active_preset(&mut self) -> Result<WorkflowOutcome, String> {
        if self.showing_habit() {
            return Err("Return to Preview before publishing a preset".into());
        }
        if self.showing_notebook() {
            return Err("Return to FEM before publishing a Sim preset".into());
        }
        if self.showing_cut() {
            return Err("Return to the timeline before running a preset".into());
        }
        if self.showing_mix() {
            return Err("Return to the pattern before running a preset".into());
        }
        if self.showing_daw_workspace() {
            return Err("Return to the pattern before running a preset".into());
        }
        if self.showing_study() {
            return Err("Return to CAD before running a preset".into());
        }
        if self.showing_motor() {
            return Err("return to FEM before publishing a Sim preset".into());
        }
        if self.active_studio == StudioId::Dcc {
            let game_source = self.game_preview().and_then(|preview| preview.bound());
            if let Some(generation) = self.workspace.interactive.paint.rebind_generation(
                &self.workspace.context.doc.db, game_source,
            )? {
                self.install_material_generation(generation);
            }
        }
        let outcome = match self.active_studio {
            StudioId::Cad => {
                self.workspace.switch_mode(StudioMode::Cad);
                let res = capability_pipeline::execute_real_cad_solid(
                    &mut self.workspace.interactive.cad,
                    &mut self.workspace.context.doc,
                    live_link::MaterialSpec::aluminum_6061(),
                )?;
                let uri = format!("cad://exports/{}.step", res.part_id);
                self.workspace.context.selected_uri = Some(uri.clone());
                let rec = self
                    .workspace
                    .context
                    .doc
                    .db
                    .get_by_uri(&uri)
                    .ok_or("missing stored CAD STEP artifact")?;
                WorkflowOutcome {
                    studio: StudioId::Cad,
                    node: "4.5",
                    artifact_uri: uri,
                    asset_version: rec.version,
                    content_hash: rec.content_hash,
                }
            }
            StudioId::SimAnalysis => {
                self.workspace.switch_mode(StudioMode::Sim);
                let res = capability_pipeline::execute_real_fem_solve(
                    &mut self.workspace.interactive.sim,
                    &mut self.workspace.context.doc,
                )?;
                self.workspace.context.selected_uri = Some(res.asset_uri.clone());
                let rec = self
                    .workspace
                    .context
                    .doc
                    .db
                    .get_by_uri(&res.asset_uri)
                    .ok_or("missing stored FEM artifact")?;
                WorkflowOutcome {
                    studio: StudioId::SimAnalysis,
                    node: "4.8",
                    artifact_uri: res.asset_uri,
                    asset_version: rec.version,
                    content_hash: rec.content_hash,
                }
            }
            StudioId::Eda => {
                self.workspace.switch_mode(StudioMode::Eda);
                let (uri, _, _) = capability_pipeline::execute_real_eda_gerber(
                    &mut self.workspace.interactive.eda,
                    &mut self.workspace.context.doc,
                )?;
                self.workspace.context.selected_uri = Some(uri.clone());
                let rec = self
                    .workspace
                    .context
                    .doc
                    .db
                    .get_by_uri(&uri)
                    .ok_or("missing stored EDA artifact")?;
                WorkflowOutcome {
                    studio: StudioId::Eda,
                    node: "4.10",
                    artifact_uri: uri,
                    asset_version: rec.version,
                    content_hash: rec.content_hash,
                }
            }
            StudioId::Audio => {
                self.workspace.switch_mode(StudioMode::Audio);
                let _ = capability_pipeline::execute_real_audio_dsp_wav(
                    &mut self.workspace.interactive.audio,
                    &mut self.workspace.context.doc.db,
                )?;
                let uri = "audio://masters/track_01_master.wav".to_string();
                self.workspace.context.selected_uri = Some(uri.clone());
                let rec = self
                    .workspace
                    .context
                    .doc
                    .db
                    .get_by_uri(&uri)
                    .ok_or("missing stored audio-dsp WAV artifact")?;
                WorkflowOutcome {
                    studio: StudioId::Audio,
                    node: "4.7",
                    artifact_uri: uri,
                    asset_version: rec.version,
                    content_hash: rec.content_hash,
                }
            }
            StudioId::Geo => {
                self.workspace.switch_mode(StudioMode::Geo);
                let geo_res = capability_pipeline::execute_real_geo_deliverable(
                    &mut self.workspace.interactive.geo,
                    &mut self.workspace.context.doc,
                )?;
                self.workspace.context.selected_uri = Some(geo_res.svg_uri.clone());
                let rec = self
                    .workspace
                    .context
                    .doc
                    .db
                    .get_by_uri(&geo_res.svg_uri)
                    .ok_or("missing stored Geo SVG artifact")?;
                WorkflowOutcome {
                    studio: StudioId::Geo,
                    node: "4.11",
                    artifact_uri: geo_res.svg_uri,
                    asset_version: rec.version,
                    content_hash: rec.content_hash,
                }
            }
            _ => execute_studio_preset(&mut self.workspace, self.active_studio)?,
        };
        if self.active_studio == StudioId::Dcc
            && (!self.hero_mesh_active || self.workspace.interactive.paint.pending_preview_upload())
        {
            self.load_hero_mesh_to_visbuffer()?;
        }
        self.last_outcome = Some(outcome.clone());
        self.verify_invariants()?;
        Ok(outcome)
    }

    pub fn handle_click(&mut self, x: i32, y: i32) -> Option<StudioId> {
        if (self.showing_cut()
            || self.showing_notebook()
            || self.showing_habit()
            || self.showing_material()
            || self.showing_sim_suite()
            || self.showing_daw_workspace())
            && y >= 52
        {
            return None; // These panels cover the bottom view shortcuts.
        }
        if let Some(mode) = shell_context::view_at(self.framebuffer.layout(), x, y) {
            self.select_view(mode);
            return Some(self.active_studio);
        }
        let hit = hit_test_tab(x, y)?;
        self.select_studio(hit);
        Some(hit)
    }

    /// Processes a single window host event. Returns `Ok(false)` when close is requested.
    fn dispatch_host_event(&mut self, ev: HostEvent) -> Result<bool, String> {
        if let Some(keep_running) = self.project_event(ev)? {
            return Ok(keep_running);
        }
        if self.showing_material() && self.material_event(ev) {
            return Ok(true);
        }
        if self.showing_habit() && self.habit_event(ev)? {
            return Ok(true);
        }
        if self.showing_notebook() && self.notebook_event(ev)? {
            return Ok(true);
        }
        if self.showing_cut() || self.showing_mix() || self.showing_daw_workspace() {
            match ev {
                HostEvent::SelectStudio(_) | HostEvent::FunctionKey(_) | HostEvent::Click { .. }
                | HostEvent::Close => {}
                HostEvent::ViewportPointerDown { x, y, right_button: false, .. } => {
                    self.click_mode_ui(x,y)?;
                    return Ok(true);
                }
                HostEvent::Undo | HostEvent::Redo if self.showing_cut() => {
                    self.dispatch_ui_action(if ev == HostEvent::Undo {
                        ModeUiAction::MediaCutUndo
                    } else {
                        ModeUiAction::MediaCutRedo
                    })?;
                    return Ok(true);
                }
                // The DAW v2 workspace has no mix to render here.
                HostEvent::SaveLevel if self.showing_cut() || self.showing_mix() => {
                    self.dispatch_ui_action(if self.showing_cut() {
                        ModeUiAction::MediaSaveCut
                    } else {
                        ModeUiAction::AudioRenderMix
                    })?;
                    return Ok(true);
                }
                _ => return Ok(true),
            }
        }
        if self.showing_eda() {
            let action = match ev {
                HostEvent::SelectStudio(_) | HostEvent::FunctionKey(_) | HostEvent::Click { .. }
                | HostEvent::Close => None,
                HostEvent::ViewportPointerDown { x, y, right_button: false, .. } => {
                    self.click_mode_ui(x, y)?;
                    return Ok(true);
                }
                HostEvent::SaveLevel => Some(ModeUiAction::EdaProject("eda_save")),
                HostEvent::LoadLevel => Some(ModeUiAction::EdaProject("eda_open")),
                HostEvent::RunPreset => Some(ModeUiAction::EdaRunDrc),
                _ => return Ok(true),
            };
            if let Some(action) = action {
                self.dispatch_ui_action(action)?;
                return Ok(true);
            }
        }
        if self.showing_study() {
            // Do not forward gestures, saves or hotkeys to the hidden terrain.
            let command = match ev {
                HostEvent::SelectStudio(_) | HostEvent::FunctionKey(_) | HostEvent::Click { .. }
                | HostEvent::Close => None,
                HostEvent::ViewportPointerDown { x, y, right_button: false, .. } => {
                    self.click_mode_ui(x, y)?;
                    return Ok(true);
                }
                HostEvent::SaveLevel => Some("study_save"),
                HostEvent::LoadLevel => Some("study_open"),
                HostEvent::TogglePause | HostEvent::TogglePlaytest => Some("study_play"),
                HostEvent::RunPreset => Some("study_step 1"),
                HostEvent::PackagePortableGame | HostEvent::ExportAndPlayLevel => {
                    self.mode_status = "Use Quick Save for a study project".into();
                    return Ok(true);
                }
                _ => return Ok(true),
            };
            if let Some(command) = command {
                self.dispatch_ui_action(ModeUiAction::StudyCommand(command))?;
                return Ok(true);
            }
        }
        match ev {
            HostEvent::Pen(_) | HostEvent::PointerCancel => unreachable!("routed by pen_input"),
            HostEvent::Close => return Ok(false),
            HostEvent::ViewportPointerDrag { .. }
            | HostEvent::ViewportPointerDown { right_button: true, .. }
            | HostEvent::DevSaveFile
            | HostEvent::DevJumpError
                if self.active_studio == StudioId::DevSelfHost && self.debug.is_some() => return Ok(true),
            HostEvent::PackagePortableGame if self.model_visible => {
                self.mode_status = "Hide model before packaging the level".into();
            }
            HostEvent::ToggleAdaptive | HostEvent::TogglePathTraced | HostEvent::ToggleSculptMode
            | HostEvent::DeleteSelected | HostEvent::CyclePlacementTool | HostEvent::TransformSelected { .. }
            | HostEvent::TogglePlaytest | HostEvent::ExportAndPlayLevel
                if self.model_visible => {
                    self.mode_status = "Use Terrain to leave model preview".into();
                }
            // The runner must not forward clicks to hidden sculpt and placement tools.
            HostEvent::ViewportPointerDown { x, y, .. }
            | HostEvent::ViewportPointerDrag { x, y, .. }
                if self.showing_game() && point_in_viewport(x, y) => return Ok(true),
            HostEvent::OrbitDelta { .. } | HostEvent::PanDelta { .. } | HostEvent::ZoomFactor(_)
                if self.showing_game() => return Ok(true),
            HostEvent::FunctionKey(n) => self.function_key(n),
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
                if !right_button && self.click_mode_ui(x, y)? {
                    self.pointer.painting = self.active_studio == StudioId::ImageTexture
                        && self.mode_ui_frame().rect(modes_ui::IMG_CANVAS_RECT).contains(x, y);
                    return Ok(true);
                }
                if !self.model_visible && !self.showing_fem() && self.adaptive_enabled && point_in_viewport(x, y) {
                    let (norm_x, norm_y) = viewport_norm_coords(x, y);
                    match self.placement_tool {
                        PlacementTool::PlaceCrystal if !right_button => {
                            let _ =
                                self.place_entity_at_norm(norm_x, norm_y, LevelEntityKind::Crystal);
                        }
                        PlacementTool::PlaceDrone if !right_button => {
                            let _ = self.place_entity_at_norm(
                                norm_x,
                                norm_y,
                                LevelEntityKind::PatrolDrone,
                            );
                        }
                        PlacementTool::PlaceSpawn if !right_button => {
                            let _ = self.place_entity_at_norm(
                                norm_x,
                                norm_y,
                                LevelEntityKind::PlayerSpawn,
                            );
                        }
                        PlacementTool::PlaceProp if !right_button => {
                            let _ =
                                self.place_entity_at_norm(norm_x, norm_y, LevelEntityKind::Prop);
                        }
                        PlacementTool::Sculpt => {
                            self.begin_sculpt_stroke();
                            let raise = !right_button && !shift;
                            let _ = self.apply_sculpt_brush(norm_x, norm_y, raise);
                        }
                        PlacementTool::Orbit
                            if !self.sculpt_mode && !right_button && self.playtest.is_none() =>
                        {
                            if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
                                let _ = self.pick_viewport_object_at_norm(norm_x, norm_y)?;
                            } else {
                                let _ = self.select_entity_at_norm(norm_x, norm_y);
                            }
                        }
                        _ if self.sculpt_mode => {
                            self.begin_sculpt_stroke();
                            let raise = !right_button && !shift;
                            let _ = self.apply_sculpt_brush(norm_x, norm_y, raise);
                        }
                        _ => {}
                    }
                }
            }
            HostEvent::ViewportPointerUp => {
                self.end_sculpt_stroke();
                self.drag_entity_undo_pushed = false;
            }
            HostEvent::Undo => match self.active_studio {
                StudioId::Dcc if self.model_visible => self.dispatch_ui_action(ModeUiAction::ModelCommand("model_undo"))?,
                StudioId::ImageTexture => self.execute_mode_ui_action(ModeUiAction::ImageUndo)?,
                StudioId::DevSelfHost => {
                    if self.workspace.interactive.dev.undo_edit() {
                        self.mode_status = "dev edit undo".into();
                    }
                }
                StudioId::Media => {
                    if self.media_timeline_undo()? {
                        self.mode_status = format!("timeline undo ({})", self.media_history.depth());
                    }
                }
                _ => { let _ = self.undo(); }
            },
            HostEvent::Redo => match self.active_studio {
                StudioId::Dcc if self.model_visible => self.dispatch_ui_action(ModeUiAction::ModelCommand("model_redo"))?,
                StudioId::ImageTexture => self.execute_mode_ui_action(ModeUiAction::ImageRedo)?,
                StudioId::DevSelfHost => {
                    if self.workspace.interactive.dev.redo_edit() {
                        self.mode_status = "dev edit redo".into();
                    }
                }
                StudioId::Media => {
                    if self.media_timeline_redo()? {
                        self.mode_status = format!("timeline redo ({})", self.media_history.depth());
                    }
                }
                _ => { let _ = self.redo(); }
            },
            HostEvent::DeleteSelected => {
                let _ = self.delete_selected_entity();
            }
            HostEvent::SaveLevel => {
                let out_path = resolve_scratch_file("studio-level.bslevel");
                let _ = self.export_level_to_path(&out_path)?;
                self.last_level_status = format!("saved {}", out_path.display());
            }
            HostEvent::LoadLevel => {
                let out_path = resolve_scratch_file("studio-level.bslevel");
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
                if self.pointer.painting
                    && !self
                        .mode_ui_frame()
                        .rect(modes_ui::IMG_CANVAS_RECT)
                        .contains(x, y)
                {
                    return Ok(true);
                }
                if !right_button
                    && let Some(action) =
                        hit_test_mode_ui_in(self.mode_ui_frame(), self.active_studio, x, y, true)
                {
                    if matches!(action, ModeUiAction::ImagePaintDrag { .. }) && !self.pointer.painting {
                        return Ok(true);
                    }
                    self.dispatch_ui_action(action)?;
                    return Ok(true);
                }
                if (self.sculpt_mode || self.placement_tool == PlacementTool::Sculpt)
                    && !right_button
                    && self.adaptive_enabled
                    && !self.showing_fem()
                {
                    if point_in_viewport(x, y) {
                        let (norm_x, norm_y) = viewport_norm_coords(x, y);
                        let _ = self.apply_sculpt_brush(norm_x, norm_y, !shift);
                    }
                } else if shift
                    && !self.model_visible
                    && !right_button
                    && self.placement_tool == PlacementTool::Orbit
                    && !self.sculpt_mode
                    && self.playtest.is_none()
                    && self.selected_entity_id.is_some()
                    && self.adaptive_enabled
                    && !self.showing_fem()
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
                    self.viewport_inspector
                        .camera
                        .orbit_immediate(dx as f32 * 0.008, dy as f32 * 0.008);
                    if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
                        self.viewport_inspector.mark_camera_moved();
                    }
                }
            }
            HostEvent::OrbitDelta { dyaw, dpitch } => {
                self.orbit_yaw += dyaw;
                self.orbit_pitch = (self.orbit_pitch + dpitch).clamp(-1.25, 1.25);
                self.viewport_inspector.camera.orbit_immediate(dyaw, dpitch);
                if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
                    self.viewport_inspector.mark_camera_moved();
                }
            }
            HostEvent::PanDelta { dx, dy } => {
                self.pan_viewport(dx, dy);
            }
            HostEvent::ZoomFactor(factor) => {
                if factor.is_finite() && factor > 0.0 {
                    self.camera_zoom = (self.camera_zoom * factor).clamp(ZOOM_MIN, ZOOM_MAX);
                    self.viewport_inspector.camera.zoom_immediate(factor);
                    if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
                        self.viewport_inspector.mark_camera_moved();
                    }
                }
            }
            HostEvent::ResetViewportCamera => {
                self.camera_pan_offset = [0.0, 0.0, 0.0];
                self.viewport_inspector.camera = Default::default();
                if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
                    self.viewport_inspector.mark_camera_moved();
                }
            }
            HostEvent::TogglePathTraced => {
                let next = self.viewport_inspector.quality_mode.next();
                self.set_viewport_quality_mode(next)?;
            }
            HostEvent::CycleViewportAov => {
                let next = self.viewport_inspector.aov_mode.next();
                self.set_viewport_aov_mode(next);
            }
            HostEvent::CycleGizmoMode => {
                let next = self.viewport_inspector.gizmo_mode.next();
                self.set_gizmo_mode(next);
            }
            HostEvent::AdjustExposureEv(delta) => {
                let ev = self.viewport_inspector.lighting.exposure_ev + delta;
                self.set_viewport_lighting(None, Some(ev), None);
            }
            HostEvent::AdjustLightingIntensity(delta) => {
                let int = self.viewport_inspector.lighting.light_intensity + delta;
                self.set_viewport_lighting(Some(int), None, None);
            }
            HostEvent::TransformSelected { dpos, drot, dscale } => {
                let _ = self.transform_selected_object(dpos, drot, dscale)?;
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
                    if self.vis_scene_source == VisBufferSceneSource::ImportedMesh {
                        self.restore_terrain_to_visbuffer();
                    }
                    PlacementTool::Sculpt
                } else {
                    PlacementTool::Orbit
                };
            }
            HostEvent::CyclePlacementTool => {
                self.placement_tool = self.placement_tool.next();
                self.sculpt_mode = self.placement_tool == PlacementTool::Sculpt;
                if self.sculpt_mode && self.vis_scene_source == VisBufferSceneSource::ImportedMesh {
                    self.restore_terrain_to_visbuffer();
                }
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
            HostEvent::AdjustBrushRadius(delta) => {
                self.adjust_brush_radius(delta);
            }
            HostEvent::AdjustBrushStrength(delta) => {
                self.adjust_brush_strength(delta);
            }
            HostEvent::RunPreset if self.showing_motor() => {
                self.dispatch_ui_action(ModeUiAction::Motor(motor_panel::MotorAction::Run))?;
            }
            HostEvent::RunPreset => {
                let _ = self.run_active_preset()?;
            }
            HostEvent::TogglePause => {
                self.paused = !self.paused;
            }
            HostEvent::TextChar(ch) => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.insert_char(ch);
                }
            }
            HostEvent::TextBackspace => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.backspace();
                }
            }
            HostEvent::TextEnter => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.insert_newline();
                }
            }
            HostEvent::TextEscape => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.toggle_editing();
                    self.mode_status = "dev: read-only".to_string();
                }
            }
            HostEvent::TextCursorMove(delta) => {
                if self.active_studio == StudioId::DevSelfHost {
                    self.workspace.interactive.dev.move_cursor(delta);
                }
            }
            HostEvent::TextColMove(delta) => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.move_col(delta);
                }
            }
            HostEvent::TextHome => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.cursor_home();
                }
            }
            HostEvent::TextEnd => {
                if self.is_dev_text_editing() {
                    self.workspace.interactive.dev.cursor_end();
                }
            }
            HostEvent::DevFindNext => {
                if self.active_studio == StudioId::DevSelfHost {
                    let q = if self.workspace.interactive.dev.search_query.is_empty() {
                        "fn ".to_string()
                    } else {
                        self.workspace.interactive.dev.search_query.clone()
                    };
                    if let Some(ln) = self.workspace.interactive.dev.find_next(&q) {
                        self.mode_status = format!("match '{q}' line {}", ln + 1);
                    } else {
                        self.mode_status = format!("no match for '{q}'");
                    }
                }
            }
            HostEvent::DevSaveFile => {
                if self.active_studio == StudioId::DevSelfHost {
                    self.dispatch_ui_action(ModeUiAction::DevSaveFile)?;
                }
            }
            HostEvent::DevJumpError => {
                if self.active_studio == StudioId::DevSelfHost {
                    self.execute_mode_ui_action(ModeUiAction::DevJumpError)?;
                }
            }
            HostEvent::ToggleHeroAnim => {
                self.hero_anim_playing = !self.hero_anim_playing;
                if self.hero_anim_playing && !self.hero_mesh_active {
                    let _ = self.load_hero_mesh_to_visbuffer()?;
                }
                self.mode_status = if self.hero_anim_playing {
                    "hero anim playing".to_string()
                } else {
                    "hero anim paused".to_string()
                };
            }
            HostEvent::CycleSunAngle => {
                self.cycle_sun_angle();
            }
            HostEvent::CycleBiome => {
                let _ = self.cycle_biome();
            }
            HostEvent::QuickSaveSession => self.quick_save(),
            HostEvent::QuickLoadSession if self.graph_draft.is_some() => {
                self.mode_status = "Assign or discard the graph draft first".into();
            }
            HostEvent::QuickLoadSession => self.quick_load()?,
            // Handled by `project_event` before any studio sees them.
            HostEvent::SaveProject
            | HostEvent::SaveProjectAs
            | HostEvent::OpenProject
            | HostEvent::NewProject => {}
            HostEvent::PackagePortableGame => {
                let summary = self.export_portable_game_package(&resolve_scratch_file("studio_game_pkg"), None)?;
                self.mode_status = summary;
            }
            HostEvent::PenPressure {
                pressure,
                tilt_x: _,
                tilt_y: _,
                is_pen,
            } => {
                if pressure.is_finite() {
                    self.pen_pressure = pressure.clamp(0.05, 1.0);
                }
                self.pen_active = is_pen;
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
        let expected_mode = match (self.active_studio, self.workspace.active_mode) {
            (StudioId::Media, StudioMode::Edit) => StudioMode::Edit,
            _ => self.provider_mode(self.active_studio),
        };
        if self.workspace.active_mode != expected_mode || self.workspace.mounted_modes() != [expected_mode] {
            return Err(format!(
                "studio mode mismatch: active_mode={:?} expected={:?}",
                self.workspace.active_mode, expected_mode
            ));
        }
        Ok(())
    }

    pub fn step_and_render(&mut self) -> Result<u64, String> {
        let hash = self.step_and_render_frame()?;
        if self.project_prompt_active() && !self.confirming_close() {
            return Ok(self.draw_project_prompt());
        }
        Ok(hash)
    }

    fn step_and_render_frame(&mut self) -> Result<u64, String> {
        if self.confirming_close() {
            self.frame_index += 1;
            return Ok(self.draw_close_prompt());
        }
        self.poll_debug_panel();
        self.poll_dev_cargo();
        self.poll_media_workspace_export();
        if self.showing_eda()
            || self.showing_mix()
            || self.showing_daw_workspace()
            || self.showing_cut()
            || self.showing_habit()
            || self.showing_material()
        {
            self.verify_invariants()?;
            self.frame_index += 1;
            return self.render_current_frame();
        }
        if self.showing_study() {
            self.verify_invariants()?;
            self.study.render(true)?;
            self.frame_index += 1;
            return self.render_current_frame();
        }
        match self.workspace.interactive.paint.sync_dcc_preview(&mut self.workspace.context.doc.db) {
            Err(error) => self.mode_status = format!("DCC preview stale: {error}"),
            Ok(_) if self.hero_mesh_active
                && self.workspace.interactive.paint.pending_preview_upload()
                && self.workspace.interactive.paint.preview_pixels(&self.workspace.context.doc.db)?.is_some() =>
            {
                self.load_hero_mesh_to_visbuffer()?;
            }
            _ => {}
        }
        if self.corrupt_mode {
            self.workspace.context.core_copies += 1;
        }
        self.verify_invariants()?;
        if !self.paused && self.playtest.is_none() && !self.showing_fem() && !self.showing_game() {
            self.orbit_yaw += 0.04;
            if self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
                self.viewport_inspector.camera.orbit_immediate(0.04, 0.0);
                self.viewport_inspector.mark_camera_moved();
            }
        }
        if self.viewport_inspector.camera.step_smooth(1.0 / 60.0)
            && self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced
        {
            self.viewport_inspector.mark_camera_moved();
        }
        if self.asset_sync.is_some() && self.frame_index.saturating_sub(self.last_watched_poll_frame) >= 15 {
            self.last_watched_poll_frame = self.frame_index;
            let _ = self.poll_asset_watcher();
        }
        self.viewport_inspector.background_jobs = self.bg_pool.snapshot();
        if self.playtest.is_some() {
            let _ = self.step_playtest(0.0, 0.0, 1.0 / 60.0);
        }
        if self.workspace.interactive.audio.playing {
            self.workspace.interactive.audio.advance(1.0 / 60.0);
        }
        if self.workspace.interactive.media.playing {
            self.workspace.interactive.media.advance(1.0 / 60.0);
            self.sync_timeline_playhead_from_media();
        }
        if self.hero_anim_playing && self.hero_mesh_active && !self.paused && !self.showing_game()
            && self.workspace.interactive.paint.dcc_preview_error().is_none()
        {
            self.hero_anim_phase += 0.14;
            let paint = &self.workspace.interactive.paint;
            let preview = paint.preview_pixels(&self.workspace.context.doc.db)?;
            let (mesh, _) = build_dcc_hero_mesh(paint, self.hero_anim_phase, preview);
            let dag = ClusterDag::build(&mesh);
            if let Some(ref mut vis) = self.gpu_vis {
                vis.upload_scene(&dag, Some(&self.gi_grid));
            }
            self.imported_dag = Some(dag);
        }
        if self.active_studio == StudioId::ImageTexture
            && self.workspace.interactive.image_doc_active()
        {
            let _ = self.workspace.interactive.sync_image_doc_preview()?;
        }
        self.frame_index += 1;
        self.render_current_frame()
    }

    fn render_current_frame(&mut self) -> Result<u64, String> {
        let camera_view = self.compute_camera_view();
        if self.showing_material() {
            self.compose_current_frame(&camera_view);
            self.present_material();
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_habit() {
            self.compose_current_frame(&camera_view);
            if let Some(editor) = &self.habit {
                editor.present(&mut self.framebuffer, &self.mode_status);
            }
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_notebook() {
            self.compose_current_frame(&camera_view);
            if let Some(editor) = &self.notebook {
                editor.present(&mut self.framebuffer, &self.mode_status);
            }
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_sim_suite() {
            self.compose_current_frame(&camera_view);
            sim_suite_panel::present(
                &mut self.framebuffer,
                &self.workspace.interactive.sim_suite,
                &self.mode_status,
            );
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_cut() {
            self.compose_current_frame(&camera_view);
            if let Some(cut) = &self.cut_editor {
                cut.present(&mut self.framebuffer, &self.mode_status);
            }
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_media_workspace() {
            self.compose_current_frame(&camera_view);
            self.present_media_workspace();
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_mix() {
            self.compose_current_frame(&camera_view);
            if let Some(mix) = &self.mix {
                mix.present(&mut self.framebuffer, &self.mode_status);
            }
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_daw_workspace() {
            self.compose_current_frame(&camera_view);
            if let Some(daw) = &self.daw_ws {
                daw.present(&mut self.framebuffer, &self.mode_status);
            }
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_eda() {
            self.compose_current_frame(&camera_view);
            return Ok(self.framebuffer.fnv1a_hash());
        }
        if self.showing_study() {
            self.study.render(false)?;
            self.compose_current_frame(&camera_view);
            return Ok(self.framebuffer.fnv1a_hash());
        }
        self.last_cut = self.dag().select_cut(&camera_view, &self.cut_config);

        self.gpu_rgba_scratch.clear();
        let game_visible = self.showing_game();
        if game_visible {
            self.game_preview.as_mut().expect("enabled preview").frame(
                &mut self.workspace.context.doc,
                self.material_generation,
                self.paused,
            );
        } else if !self.showing_fem() && self.viewport_inspector.quality_mode == ViewportQualityMode::PathTraced {
            let _ = self.ensure_live_viewport()?;
            if let Some(ref mut engine) = self.live_viewport {
                let (rw, rh, rgba) = engine.render_step(
                    &mut self.viewport_inspector,
                    VIEWPORT_3D_W,
                    VIEWPORT_3D_H,
                )?;
                if rw == VIEWPORT_3D_W && rh == VIEWPORT_3D_H {
                    self.gpu_rgba_scratch.extend_from_slice(rgba);
                } else {
                    upscale_rgba8_bilinear(rgba, rw, rh, VIEWPORT_3D_W, VIEWPORT_3D_H, &mut self.gpu_rgba_scratch);
                }
            }
        } else if !self.showing_fem() && self.adaptive_enabled
            && self.use_gpu_visbuffer
            && let Some(ref mut vis) = self.gpu_vis
        {
            let vis_mode = match self.adaptive_viz {
                AdaptiveVizMode::LitGi => VisDebugMode::Shaded,
                AdaptiveVizMode::ClusterIds => VisDebugMode::ClusterIds,
                AdaptiveVizMode::VoxelFarField => VisDebugMode::VoxelBricks,
                AdaptiveVizMode::GiRadiance => VisDebugMode::GiRadiance,
            };
            if self.use_gpu_two_pass {
                let two_pass_res = if let Some(ref scene) = self.active_instanced_scene {
                    vis.render_instanced_two_pass(
                        scene,
                        &camera_view,
                        &self.cut_config,
                        vis_mode,
                        VIEWPORT_3D_W,
                        VIEWPORT_3D_H,
                    )
                } else {
                    vis.render_gpu_driven_two_pass(
                        &camera_view,
                        &self.cut_config,
                        vis_mode,
                        VIEWPORT_3D_W,
                        VIEWPORT_3D_H,
                    )
                };
                match two_pass_res {
                    Ok((pixels, stats)) => {
                        self.gpu_rgba_scratch = pixels;
                        self.last_gpu_cut_stats = Some(stats);
                    }
                    Err(_) => {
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
                }
            } else if let Ok(pixels) = vis.render(
                &camera_view,
                &self.last_cut,
                vis_mode,
                VIEWPORT_3D_W,
                VIEWPORT_3D_H,
            ) {
                self.gpu_rgba_scratch = pixels;
            }
        }

        self.compose_current_frame(&camera_view);
        // Keep debugger locals out of the offline export compositor.
        if self.active_studio == StudioId::DevSelfHost && let Some(panel) = &self.debug {
            panel.render(&mut self.framebuffer, &self.workspace.interactive.dev);
        }
        Ok(self.framebuffer.fnv1a_hash())
    }

    // Offline export can composite the current scene without advancing a game,
    // submitting GPU work, changing the live cut statistics or tracing a new sample.
    fn compose_current_frame(&mut self, camera_view: &CameraView) {
        let game_visible = self.showing_game();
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
        let active_dag = if self.vis_scene_source == VisBufferSceneSource::ImportedMesh
            && let Some(ref dag) = self.imported_dag
        {
            dag
        } else {
            &self.mutable_grid.dag
        };
        let state = ViewportRenderState {
            study: self.showing_study().then_some(&self.study),
            game_preview: self.game_preview.as_deref().filter(|_| game_visible),
            active_studio: self.active_studio,
            active_mode: self.workspace.active_mode,
            preset: &preset,
            asset_count: self.workspace.context.doc.db.asset_count(),
            core_copies: self.workspace.context.core_copies,
            mounted_modes: &mounted,
            last_outcome: self.last_outcome.as_ref().filter(|out| out.studio == self.active_studio),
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
            brush: self.brush,
            is_imported_mesh: self.vis_scene_source == VisBufferSceneSource::ImportedMesh,
            use_gpu_two_pass: self.use_gpu_two_pass,
            last_gpu_cut_stats: self.last_gpu_cut_stats,
            interactive: &self.workspace.interactive,
            sculpt_stamp_count: self.sculpt_stamps.len(),
            mode_status: &self.mode_status,
            active_biome_label: match self.active_biome {
                LevelBiome::Alpine => "ALPINE",
                LevelBiome::Forest => "FOREST",
                LevelBiome::Volcanic => "VOLCANIC",
            },
            timeline_view: &self.timeline_view,
            timeline_sample: self.timeline_sample,
            pen_pressure: self.pen_pressure,
            pen_active: self.pen_active,
            last_input_latency_ms: self.last_input_latency_ms,
            proc_graph_blend: self.proc_graph.blend_factor(),
            proc_graph_solid: self.proc_graph.solid_luma(),
            proc_graph_evals: self.proc_graph.eval_calls(),
            proc_graph_undo_len: self.proc_graph.undo_len(),
            proc_graph_redo_len: self.proc_graph.redo_len(),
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
            viewport_inspector: Some(&self.viewport_inspector),
            dag: active_dag,
            gi_grid: &self.gi_grid,
            cut: &self.last_cut,
            camera_view,
        };
        render_studio_frame(&mut self.framebuffer, &state);
    }
}

struct SunPreset {
    label: &'static str,
    dir: [f32; 3],
    sun_col: [f32; 3],
    sky_col: [f32; 3],
}
const SUN_PRESETS: [SunPreset; 4] = [
    SunPreset {
        label: "MORNING",
        dir: [0.45, 0.85, 0.30],
        sun_col: [2.4, 2.25, 1.95],
        sky_col: [0.45, 0.65, 0.95],
    },
    SunPreset {
        label: "NOON",
        dir: [0.10, 0.98, 0.15],
        sun_col: [2.8, 2.75, 2.65],
        sky_col: [0.55, 0.72, 1.00],
    },
    SunPreset {
        label: "GOLDEN",
        dir: [-0.78, 0.42, -0.46],
        sun_col: [2.5, 1.65, 0.95],
        sky_col: [0.40, 0.48, 0.78],
    },
    SunPreset {
        label: "SUNSET",
        dir: [0.85, 0.24, -0.47],
        sun_col: [2.2, 1.15, 0.65],
        sky_col: [0.28, 0.35, 0.68],
    },
];

fn build_terrain_gi_grid(dag: &ClusterDag) -> VoxelGiGrid {
    build_terrain_gi_grid_with_sun(
        dag,
        [0.45, 0.85, 0.30],
        [2.4, 2.25, 1.95],
        [0.45, 0.65, 0.95],
    )
}

fn build_terrain_gi_grid_with_sun(
    dag: &ClusterDag,
    sun_dir: [f32; 3],
    sun_col: [f32; 3],
    sky_col: [f32; 3],
) -> VoxelGiGrid {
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
        gi_grid.propagate_sun_sky_bounce(sun_dir, sun_col, sky_col, 2);
    }
    gi_grid
}

pub(crate) fn build_studio_timeline() -> Timeline {
    Timeline {
        tracks: vec![
            Track {
                id: 1,
                kind: "animation".to_string(),
                name: "HeroAnim".to_string(),
                clips: vec![Clip {
                    start: Time(0),
                    len: Time(16 * TICKS_PER_SECOND),
                    source: "hero_walk_cycle".to_string(),
                    source_offset: Time(0),
                    name: "HERO_ANIM".to_string(),
                }],
                channels: vec![Channel {
                    target: "hero.stride".to_string(),
                    keys: vec![
                        Keyframe {
                            time: Time(0),
                            value: 0.0,
                            interp: Interp::Linear,
                            handles: None,
                        },
                        Keyframe {
                            time: Time(4 * TICKS_PER_SECOND),
                            value: std::f64::consts::FRAC_PI_2,
                            interp: Interp::Linear,
                            handles: None,
                        },
                        Keyframe {
                            time: Time(8 * TICKS_PER_SECOND),
                            value: std::f64::consts::PI,
                            interp: Interp::Linear,
                            handles: None,
                        },
                        Keyframe {
                            time: Time(12 * TICKS_PER_SECOND),
                            value: 3.0 * std::f64::consts::FRAC_PI_2,
                            interp: Interp::Linear,
                            handles: None,
                        },
                        Keyframe {
                            time: Time(16 * TICKS_PER_SECOND),
                            value: std::f64::consts::TAU,
                            interp: Interp::Linear,
                            handles: None,
                        },
                    ],
                }],
            },
            Track {
                id: 2,
                kind: "audio".to_string(),
                name: "Score".to_string(),
                clips: vec![Clip {
                    start: Time(0),
                    len: Time(16 * TICKS_PER_SECOND),
                    source: "score_main".to_string(),
                    source_offset: Time(0),
                    name: "SCORE_BED".to_string(),
                }],
                channels: Vec::new(),
            },
            Track {
                id: 3,
                kind: "video".to_string(),
                name: "CameraReel".to_string(),
                clips: vec![
                    Clip {
                        start: Time(0),
                        len: Time(5 * TICKS_PER_SECOND),
                        source: "camera_intro".to_string(),
                        source_offset: Time(0),
                        name: "INTRO_CUT".to_string(),
                    },
                    Clip {
                        start: Time(5 * TICKS_PER_SECOND),
                        len: Time(5 * TICKS_PER_SECOND),
                        source: "camera_sculpt".to_string(),
                        source_offset: Time(5 * TICKS_PER_SECOND),
                        name: "SCULPT_FX".to_string(),
                    },
                    Clip {
                        start: Time(10 * TICKS_PER_SECOND),
                        len: Time(6 * TICKS_PER_SECOND),
                        source: "camera_pie".to_string(),
                        source_offset: Time(10 * TICKS_PER_SECOND),
                        name: "FINALE".to_string(),
                    },
                ],
                channels: Vec::new(),
            },
        ],
    }
}

#[inline]
fn upscale_rgba8_bilinear(
    src: &[u8],
    sw: u32,
    sh: u32,
    dw: u32,
    dh: u32,
    out: &mut Vec<u8>,
) {
    out.clear();
    out.resize((dw * dh * 4) as usize, 255);
    if sw == 0 || sh == 0 || src.len() < (sw * sh * 4) as usize {
        return;
    }
    let sx_scale = sw as f32 / dw.max(1) as f32;
    let sy_scale = sh as f32 / dh.max(1) as f32;
    for y in 0..dh {
        let fy = ((y as f32 + 0.5) * sy_scale - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = fy.floor() as u32;
        let y1 = (y0 + 1).min(sh - 1);
        let ty = fy - y0 as f32;
        for x in 0..dw {
            let fx = ((x as f32 + 0.5) * sx_scale - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = fx.floor() as u32;
            let x1 = (x0 + 1).min(sw - 1);
            let tx = fx - x0 as f32;

            let i00 = ((y0 * sw + x0) * 4) as usize;
            let i10 = ((y0 * sw + x1) * 4) as usize;
            let i01 = ((y1 * sw + x0) * 4) as usize;
            let i11 = ((y1 * sw + x1) * 4) as usize;
            let di = ((y * dw + x) * 4) as usize;
            for c in 0..4 {
                let a = f32::from(src[i00 + c]) + (f32::from(src[i10 + c]) - f32::from(src[i00 + c])) * tx;
                let b = f32::from(src[i01 + c]) + (f32::from(src[i11 + c]) - f32::from(src[i01 + c])) * tx;
                out[di + c] = (a + (b - a) * ty).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let u = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * u,
        a[1] + (b[1] - a[1]) * u,
        a[2] + (b[2] - a[2]) * u,
    ]
}

fn compute_dag_focus(dag: &ClusterDag) -> ([f32; 3], f32) {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for c in &dag.clusters {
        for k in 0..3 {
            min[k] = min[k].min(c.sphere_center[k] - c.sphere_radius);
            max[k] = max[k].max(c.sphere_center[k] + c.sphere_radius);
        }
    }
    if !min[0].is_finite() {
        return ([0.0, 0.0, 0.0], 1.0);
    }
    let center = [
        0.5 * (min[0] + max[0]),
        0.5 * (min[1] + max[1]),
        0.5 * (min[2] + max[2]),
    ];
    let dx = max[0] - min[0];
    let dy = max[1] - min[1];
    let dz = max[2] - min[2];
    let radius = 0.5 * (dx * dx + dy * dy + dz * dz).sqrt();
    (center, radius.max(0.05))
}

fn compute_scene_focus(scene: &DagScene) -> ([f32; 3], f32) {
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for inst in &scene.instances {
        for k in 0..3 {
            min[k] = min[k].min(inst.world_bounds_center[k] - inst.world_bounds_radius);
            max[k] = max[k].max(inst.world_bounds_center[k] + inst.world_bounds_radius);
        }
    }
    if !min[0].is_finite() {
        return ([0.0, 0.0, 0.0], 1.0);
    }
    let center = [
        0.5 * (min[0] + max[0]),
        0.5 * (min[1] + max[1]),
        0.5 * (min[2] + max[2]),
    ];
    let dx = max[0] - min[0];
    let dy = max[1] - min[1];
    let dz = max[2] - min[2];
    let radius = 0.5 * (dx * dx + dy * dy + dz * dz).sqrt();
    (center, radius.max(0.1))
}

fn viewport_norm_coords(x: i32, y: i32) -> (f32, f32) {
    let nx = ((x - VIEWPORT_RECT.0) as f32 + 0.5) / VIEWPORT_RECT.2 as f32;
    let ny = ((y - VIEWPORT_RECT.1) as f32 + 0.5) / VIEWPORT_RECT.3 as f32;
    (nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0))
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
    pub window_backend: String,
    pub presenter_mode: String,
    pub presenter_adapter: String,
    pub ui_composite_us: u64,
    pub frame_p50_us: u64,
    pub frame_p95_us: u64,
    pub frame_p99_us: u64,
    pub last_uri: String,
}

/// Runs an off-screen Win32 window smoke session cycling through all 9 studios
/// while exercising GPU VisBuffer rendering, `U` CPU/GPU toggling, live terrain
/// sculpting (`apply_sculpt_brush`), and `camera_zoom` (near -> mid -> far).
pub fn run_smoke_session(frames: usize, corrupt: bool) -> Result<SmokeReport, String> {
    run_smoke_session_with_options(None, None, None, false, frames, corrupt)
}

/// Runs a headless or Win32 smoke session with optional packaged `.bslevel`, `.glb`, `.bssession`, and `--play`.
pub fn run_smoke_session_with_options(
    level_path: Option<&Path>,
    glb_path: Option<&Path>,
    session_path: Option<&Path>,
    start_playtest: bool,
    frames: usize,
    corrupt: bool,
) -> Result<SmokeReport, String> {
    if frames == 0 {
        return Err("smoke session requires frames >= 1".to_string());
    }
    let custom_scene = level_path.is_some()
        || glb_path.is_some()
        || session_path.is_some()
        || start_playtest;
    let smoke_placement = if cfg!(target_os = "linux") {
        Placement::Headless
    } else {
        Placement::OffScreen
    };
    let mut window = Win32Window::open(
        "Broadsword Studio (Smoke)",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        smoke_placement,
    )?;
    let mut app = DesktopStudioApp::with_corrupt(corrupt);
    let mut hashes = BTreeSet::new();
    let mut studios = BTreeSet::new();
    let mut max_far_voxels = 0usize;
    let frame_clock = QpcClock::new();
    let mut frame_recorder = LatencyRecorder::new();
    let mut ui_recorder = LatencyRecorder::new();
    let viz_cycle = [
        AdaptiveVizMode::LitGi,
        AdaptiveVizMode::ClusterIds,
        AdaptiveVizMode::VoxelFarField,
    ];

    if !corrupt && custom_scene {
        if let Some(p) = session_path {
            let _ = app.load_session_from_path(p)?;
        }
        if let Some(p) = level_path {
            let _ = app.load_level_from_path(p)?;
        }
        if let Some(p) = glb_path {
            let _ = app.load_glb_from_path(p)?;
        }
        if start_playtest {
            let _ = app.toggle_playtest();
        }
    }

    // Exercise live interactive sculpt + partial dirty-cluster GPU upload with pixel-change check.
    if !corrupt && !custom_scene {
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
        if (i == 1 || i == 2) && app.gpu_vis.is_some() && !custom_scene {
            // Frame 1: Toggle U -> CPU fallback; Frame 2: Toggle U -> back to GPU VisBuffer.
            let _ = app.handle_event(HostEvent::ToggleGpuVisBuffer)?;
        }

        if custom_scene {
            let t0 = frame_clock.now_us();
            if start_playtest {
                let _ = app.step_playtest(0.35, 0.0, 1.0 / 60.0);
            }
            let hash = trace::scope("smoke_frame", || app.step_and_render())?;
            window.present(app.framebuffer())?;
            let t1 = frame_clock.now_us();
            frame_recorder.record(t0, t1);
            let ui_us = (app.last_ui_composite_ms() * 1000.0).round().max(0.0) as u64;
            ui_recorder.record(0, ui_us);
            hashes.insert(hash);
            studios.insert(app.active_studio);
            max_far_voxels = max_far_voxels.max(app.last_cut.voxel_bricks.len());
            continue;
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

        let t0 = frame_clock.now_us();
        let outcome = app.run_active_preset()?;
        if outcome.studio != studio {
            return Err(format!(
                "workflow studio mismatch: got {:?}, expected {:?}",
                outcome.studio, studio
            ));
        }
        let hash = trace::scope("smoke_frame", || app.step_and_render())?;
        window.present(app.framebuffer())?;
        let t1 = frame_clock.now_us();
        frame_recorder.record(t0, t1);
        let ui_us = (app.last_ui_composite_ms() * 1000.0).round().max(0.0) as u64;
        ui_recorder.record(0, ui_us);
        hashes.insert(hash);
        studios.insert(studio);
        max_far_voxels = max_far_voxels.max(app.last_cut.voxel_bricks.len());
    }

    if !custom_scene && app.sculpt_refit_count == 0 {
        return Err("expected sculpt_refit_count > 0 after smoke session".to_string());
    }
    app.verify_invariants()?;
    let last_uri = app
        .last_outcome
        .as_ref()
        .map(|o| o.artifact_uri.clone())
        .unwrap_or_default();
    let frame_summary = frame_recorder.summary();
    let frame_p95_us = {
        let mut sorted = frame_recorder.samples().to_vec();
        if sorted.is_empty() {
            0
        } else {
            sorted.sort_unstable();
            let idx = (sorted.len() - 1) * 95 / 100;
            sorted[idx]
        }
    };
    let ui_composite_us = ui_recorder.summary().map(|s| s.p50_us).unwrap_or(0);
    Ok(SmokeReport {
        frames,
        studios_visited: studios.len(),
        distinct_hashes: hashes.len(),
        core_copies: app.workspace.context.core_copies,
        adaptive_source_tris: app.mutable_grid.dag.source_tri_count,
        max_far_voxels,
        sculpt_refits: app.sculpt_refit_count,
        gpu_active: app.use_gpu_visbuffer,
        window_backend: window.backend_name().to_string(),
        presenter_mode: window.presenter_mode().as_str().to_string(),
        presenter_adapter: window
            .presenter_adapter_name()
            .unwrap_or(match window.presenter_mode() {
                win32_host::PresenterMode::GdiFallback => "gdi-stretchdibits",
                other => other.as_str(),
            })
            .to_string(),
        ui_composite_us,
        frame_p50_us: frame_summary.map(|s| s.p50_us).unwrap_or(0),
        frame_p95_us,
        frame_p99_us: frame_summary.map(|s| s.p99_us).unwrap_or(0),
        last_uri,
    })
}

/// Opens the interactive visible `1280 x 720` Broadsword Studio desktop window.
pub fn run_interactive() -> Result<(), String> {
    run_interactive_with_args(None, None)
}

/// Opens the interactive `1280 x 720` Broadsword Studio window, optionally preloading a `.bslevel`.
pub fn run_interactive_with_level(level_path: Option<&Path>) -> Result<(), String> {
    run_interactive_with_args(level_path, None)
}

/// Opens the interactive `1280 x 720` Broadsword Studio window, optionally preloading a `.bslevel` and/or `.obj`.
pub fn run_interactive_with_args(
    level_path: Option<&Path>,
    obj_path: Option<&Path>,
) -> Result<(), String> {
    run_interactive_with_options(level_path, obj_path, None, false)
}

/// Recovery copies follow the current project through New, Open and Save As.
fn follow_project_recovery(
    app: &mut DesktopStudioApp,
    recovery: &mut Option<session::recovery::Recovery>,
) {
    let current = app.project_path();
    if recovery.as_ref().map(|r| r.project()) == current.as_deref() {
        return;
    }
    if let Some(r) = recovery
        && let Err(message) = r.retire()
    {
        app.mode_status = format!("Recovery failed  /  {message}");
    }
    *recovery = current.as_deref().map(session::recovery::Recovery::new);
    if let Some(copy) = recovery.as_ref().and_then(|r| r.previous()) {
        app.mode_status = format!(
            "Recovery available. Open with --session \"{}\"",
            copy.display()
        );
    }
}

/// Runs after every window event. New, Open and Save As switch the recovery
/// copy at once, so a Close later in the same batch never acts on the
/// previous project. The window closes only when nothing is unsaved or the
/// user chose Discard: either way the project file stays as it is on disk
/// and only our own recovery copy is removed.
fn recovery_after_event(
    app: &mut DesktopStudioApp,
    recovery: &mut Option<session::recovery::Recovery>,
    keep_running: bool,
) -> Result<(), String> {
    follow_project_recovery(app, recovery);
    if !keep_running && let Some(r) = recovery {
        r.retire()?;
    }
    Ok(())
}

impl DesktopStudioApp {
    /// Show a contained failure in the status line and on stderr. A failure
    /// that repeats on every event is printed once.
    pub(crate) fn show_ui_error(&mut self, what: &str, message: &str) {
        let status = format!("{what}: {message}");
        if self.mode_status != status {
            eprintln!("broadsword_studio: {status}");
            self.mode_status = status;
        }
    }

    /// The latency trace is a diagnostic. Losing it must not close the window.
    fn log_latency(
        &mut self,
        logger: &mut Option<LatencyCsvLogger>,
        write: impl FnOnce(&mut LatencyCsvLogger, u64) -> Result<(), String>,
    ) {
        if let Some(log) = logger
            && let Err(message) = write(log, self.input_latency_samples)
        {
            *logger = None;
            self.show_ui_error("Latency log stopped", &message);
        }
    }

    /// The window is about to exit on a render or present failure. Write a
    /// recovery copy first and return `error` with the outcome appended.
    /// An untitled project, or one whose folder cannot be written, is copied
    /// to the scratch folder, then to the system temp folder. A failing or
    /// panicking copy never hides `error`.
    pub fn recover_before_fatal(
        &self,
        recovery: Option<&mut session::recovery::Recovery>,
        error: String,
    ) -> String {
        const UNTITLED: &str = "studio-untitled.bssession";
        use session::recovery::Recovery;
        let checkpoint = |r: &mut Recovery| -> Result<PathBuf, String> {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                r.checkpoint(self)?;
                r.path()
                    .map(Path::to_path_buf)
                    .ok_or_else(|| "missing recovery copy".to_string())
            }))
            .unwrap_or_else(|_| Err("the recovery writer panicked".into()))
        };
        let mut failures = Vec::new();
        let mut result = None;
        if let Some(r) = recovery {
            match checkpoint(r) {
                Ok(path) => result = Some(path),
                Err(message) => failures.push(message),
            }
        }
        for project in [
            resolve_scratch_file(UNTITLED),
            std::env::temp_dir().join(UNTITLED),
        ] {
            if result.is_some() {
                break;
            }
            match checkpoint(&mut Recovery::new(&project)) {
                Ok(path) => result = Some(path),
                Err(message) => failures.push(message),
            }
        }
        match result {
            Some(copy) => format!(
                "{error}. Open the recovery copy with --session \"{}\"",
                copy.display()
            ),
            None => format!("{error}. Recovery also failed: {}", failures.join("; ")),
        }
    }
}

/// Project inputs named on the command line. Headless modes load them before
/// they run, exactly as the interactive window does.
#[derive(Clone, Copy, Debug, Default)]
pub struct StudioCliInputs<'a> {
    pub session: Option<&'a Path>,
    pub level: Option<&'a Path>,
    pub obj: Option<&'a Path>,
    pub glb: Option<&'a Path>,
    pub assets: Option<&'a Path>,
}

impl DesktopStudioApp {
    /// Load `--session`, `--level`, `--obj`, `--glb` and `--assets`. A named
    /// session must exist: headless runs never start from an empty project
    /// in place of the one asked for.
    pub fn load_cli_inputs(&mut self, inputs: StudioCliInputs<'_>) -> Result<(), String> {
        if let Some(path) = inputs.session {
            if !path.is_file() {
                return Err(format!(
                    "--session {}: no such project file",
                    path.display()
                ));
            }
            self.load_session_from_path(path)
                .map_err(|e| format!("--session {}: {e}", path.display()))?;
        }
        if let Some(path) = inputs.level {
            self.load_level_from_path(path)
                .map_err(|e| format!("--level {}: {e}", path.display()))?;
        }
        if let Some(path) = inputs.obj {
            self.load_obj_from_path(path)
                .map_err(|e| format!("--obj {}: {e}", path.display()))?;
        }
        if let Some(path) = inputs.glb {
            self.load_glb_from_path(path)
                .map_err(|e| format!("--glb {}: {e}", path.display()))?;
        }
        if let Some(dir) = inputs.assets {
            self.attach_assets_dir(Some(dir))?;
        }
        Ok(())
    }
}

/// Executes a headless `.bs` studio automation script against a fresh `DesktopStudioApp`.
pub fn run_studio_script_file(path: &Path) -> Result<String, String> {
    run_studio_script_file_with_inputs(path, StudioCliInputs::default())
}

/// Like [`run_studio_script_file`], after loading the CLI project inputs.
/// `project_save` in the script then writes back to `--session`.
pub fn run_studio_script_file_with_inputs(
    path: &Path,
    inputs: StudioCliInputs<'_>,
) -> Result<String, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read script {}: {e}", path.display()))?;
    let mut app = DesktopStudioApp::new();
    app.load_cli_inputs(inputs)?;
    let out = app.run_script_text(&text)?;
    let queries: Vec<String> = out
        .queries
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    Ok(format!(
        "script_ok cmds={} core_copies={} queries=[{}]",
        out.executed_commands,
        app.workspace.context.core_copies,
        queries.join(",")
    ))
}

/// Opens the interactive `1280 x 720` Broadsword Studio window with optional `.bslevel`, `.obj`, `.glb`, and auto-PIE `--play`.
pub fn run_interactive_with_options(
    level_path: Option<&Path>,
    obj_path: Option<&Path>,
    glb_path: Option<&Path>,
    start_playtest: bool,
) -> Result<(), String> {
    run_interactive_with_cli(level_path, obj_path, glb_path, None, None, start_playtest)
}

/// Opens the interactive `1280 x 720` Broadsword Studio window with full CLI asset, session, and latency CSV options.
pub fn run_interactive_with_cli(
    level_path: Option<&Path>,
    obj_path: Option<&Path>,
    glb_path: Option<&Path>,
    session_path: Option<&Path>,
    latency_csv_path: Option<&Path>,
    start_playtest: bool,
) -> Result<(), String> {
    run_window(WindowOptions {
        level_path,
        obj_path,
        glb_path,
        session_path,
        latency_csv_path,
        start_playtest,
        ..Default::default()
    })
}

/// Like [`run_interactive_with_cli`], and additionally live-syncs `assets_dir` (S05). With
/// `None`, `./.broadsword-assets` is watched when it exists.
pub fn run_interactive_with_assets(
    level_path: Option<&Path>,
    obj_path: Option<&Path>,
    glb_path: Option<&Path>,
    session_path: Option<&Path>,
    latency_csv_path: Option<&Path>,
    start_playtest: bool,
    assets_dir: Option<&Path>,
) -> Result<(), String> {
    run_window(WindowOptions {
        level_path,
        obj_path,
        glb_path,
        session_path,
        latency_csv_path,
        start_playtest,
        assets_dir,
        ..Default::default()
    })
}

/// Opens the selected files for review. Execution requires an explicit panel click.
pub fn run_rust_debug(program: &Path, source: &Path) -> Result<(), String> {
    run_window(WindowOptions {
        debug: Some((program, source)),
        ..Default::default()
    })
}

/// Start a CPU-only offline mix without opening an audio device.
pub fn run_offline_mix(path: &Path) -> Result<(), String> {
    run_offline(Offline::Mix(path))
}

/// Open a trusted local film cut before creating the window. No live audio device.
pub fn run_offline_cut(dir: &Path) -> Result<(), String> {
    run_offline(Offline::Cut(dir))
}

/// Execute the explicit local Matrix Lang document before opening the Sim panel.
pub fn run_notebook(path: &Path) -> Result<(), String> {
    run_offline(Offline::Notebook(path))
}

pub fn run_trails(dir: &Path) -> Result<(), String> {
    run_offline(Offline::Trails(dir))
}

#[derive(Clone, Copy)]
enum Offline<'a> {
    Trails(&'a Path),
    Notebook(&'a Path),
    Mix(&'a Path),
    Cut(&'a Path),
}

fn run_offline(file: Offline<'_>) -> Result<(), String> {
    run_window(WindowOptions {
        offline: Some(file),
        ..Default::default()
    })
}

#[derive(Default)]
struct WindowOptions<'a> {
    level_path: Option<&'a Path>,
    obj_path: Option<&'a Path>,
    glb_path: Option<&'a Path>,
    session_path: Option<&'a Path>,
    latency_csv_path: Option<&'a Path>,
    start_playtest: bool,
    debug: Option<(&'a Path, &'a Path)>,
    offline: Option<Offline<'a>>,
    assets_dir: Option<&'a Path>,
}

fn run_window(options: WindowOptions<'_>) -> Result<(), String> {
    let WindowOptions {
        level_path,
        obj_path,
        glb_path,
        session_path,
        latency_csv_path,
        start_playtest,
        debug,
        offline,
        assets_dir,
    } = options;
    let mut app = if let Some(file) = offline {
        let mut app = DesktopStudioApp::new_cpu_preview();
        match file {
            Offline::Trails(dir) => app.open_trail_folder(dir)?,
            Offline::Notebook(path) => {
                app.select_studio(StudioId::SimAnalysis);
                app.open_notebook(path)?;
            }
            Offline::Mix(path) => {
                app.select_studio(StudioId::Audio);
                app.open_mix(path)?;
            }
            Offline::Cut(dir) => {
                app.select_studio(StudioId::Media);
                app.open_cut(dir)?;
            }
        }
        app
    } else {
        DesktopStudioApp::new()
    };
    let mut window = Win32Window::open(
        "Broadsword Studio",
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT,
        Placement::Normal,
    )?;
    eprintln!(
        "broadsword_studio: window={} presenter_mode={} adapter=\"{}\" present_mode={} size={}x{}",
        window.backend_name(),
        window.presenter_mode().as_str(),
        window
            .presenter_adapter_name()
            .unwrap_or(window.presenter_mode().as_str()),
        window.presenter_present_mode_name().unwrap_or("none"),
        VIEWPORT_WIDTH,
        VIEWPORT_HEIGHT
    );
    if let Some(p) = session_path
        && p.is_file()
    {
        let _ = app.load_session_from_path(p)?;
    }
    if let Some(p) = level_path {
        let _ = app.load_level_from_path(p)?;
    }
    if let Some(p) = obj_path {
        app.load_obj_from_path(p)?;
    }
    if let Some(p) = glb_path {
        let _ = app.load_glb_from_path(p)?;
    }
    if start_playtest {
        let _ = app.toggle_playtest();
    }
    if let Some((program, source)) = debug {
        app.prepare_rust_debug(program, source)?;
    } else if offline.is_none() {
        app.run_startup_preset()?;
        if let Some(dir) = app.attach_assets_dir(assets_dir)? {
            eprintln!("broadsword_studio: watching assets {}", dir.display());
        }
    }
    if let Some(path) = session_path {
        app.material_panel.beside(path);
        // A missing --session file names the project that Save creates.
        if app.project_path().is_none() {
            app.set_project_target(path);
        }
    }
    // Startup content (the demo dab, CLI imports) is the clean baseline.
    app.mark_startup_baseline();
    let mut recovery = app
        .project_path()
        .map(|p| session::recovery::Recovery::new(&p));
    if let Some(copy) = recovery.as_ref().and_then(|r| r.previous()) {
        app.mode_status = format!("Recovery available. Open with --session \"{}\"", copy.display());
        eprintln!("{}", app.mode_status);
    }
    let mut latency_logger = latency_csv_path
        .map(LatencyCsvLogger::create_trace)
        .transpose()?;
    let mut audio_out = if offline.is_none() {
        StudioAudioOut::try_open(22_050, 2).ok()
    } else {
        None
    };
    let mut trail_stream = None;
    let mut last_audio_step: Option<usize> = None;
    let mut presented_frames: u64 = 0;
    let mut handled_inputs: u64 = 0;

    // Always dispatch close requests, including those arriving during present.
    loop {
        let dialog = app.confirming_close() || app.project_prompt_active();
        window.set_text_capture(dialog || app.is_dev_text_editing() || app.showing_notebook());
        let mut painted = Vec::new();
        let events = app.trail_events(&mut window);
        let input = !events.is_empty();
        handled_inputs += events.len() as u64;
        for ev in events {
            let (keep_running, dab) = app.handle_window_event(ev, window.clock());
            if ev == HostEvent::Close && keep_running {
                window.cancel_close();
            }
            if let Some(dab) = dab {
                painted.push(dab);
            }
            if let Err(message) = recovery_after_event(&mut app, &mut recovery, keep_running) {
                app.show_ui_error("Recovery failed", &message);
            }
            if !keep_running {
                eprintln!(
                    "broadsword_studio: closed window={} presenter_mode={} adapter=\"{}\" frames={} skipped_frames={} input_events={}",
                    window.backend_name(),
                    window.presenter_mode().as_str(),
                    window
                        .presenter_adapter_name()
                        .unwrap_or(window.presenter_mode().as_str()),
                    presented_frames,
                    window.presenter_skipped_frames(),
                    handled_inputs,
                );
                return Ok(());
            }
        }
        if let Some(r) = &mut recovery
            && let Err(message) = r.update(&app, std::time::Instant::now(), input)
        {
            app.mode_status = format!("Recovery failed  /  {message}");
        }
        app.monitor_trail(&window, &mut trail_stream);
        if let Err(error) = app.step_and_render() {
            return Err(app.recover_before_fatal(recovery.as_mut(), error));
        }
        if let Some(kind) = app.pie_audio_trigger.take()
            && let Some(ref mut ao) = audio_out
        {
            let pcm = synthesize_pie_chime_stereo_pcm16(kind, 22_050);
            let _ = ao.write_pcm16(&pcm);
        }
        if app.workspace.interactive.audio.playing {
            let cur = app.workspace.interactive.audio.playhead_step;
            if last_audio_step != Some(cur) {
                last_audio_step = Some(cur);
                if let Some(ref mut ao) = audio_out {
                    let pcm = app
                        .workspace
                        .interactive
                        .audio
                        .synthesize_step_stereo_pcm16(cur, 22_050);
                    let _ = ao.write_pcm16(&pcm);
                }
            }
        } else {
            last_audio_step = None;
        }
        if let Err(error) = window.present(app.framebuffer()) {
            return Err(app.recover_before_fatal(recovery.as_mut(), error));
        }
        presented_frames += 1;
        let present_us = window.clock().now_us();
        for dab in painted {
            // A device timestamp ahead of the window clock has no latency to report.
            if dab.sample.t0_us > dab.painted_us || dab.painted_us > present_us {
                continue;
            }
            app.record_input_latency_ms((present_us - dab.sample.t0_us) as f32 / 1000.0);
            app.log_latency(&mut latency_logger, |logger, index| {
                logger.log_painted(index, dab, present_us)
            });
        }
        if let Some(ms) = window.take_last_present_latency_ms() {
            app.record_input_latency_ms(ms);
            app.log_latency(&mut latency_logger, |logger, index| {
                logger.log_sample(index, ms, 1.0, false)
            });
        }
        std::thread::sleep(Duration::from_millis(16));
    }
}

/// Synthesizes a stereo interleaved crystal pickup chime (`kind == 1`) or victory triad (`kind == 2`).
pub fn synthesize_pie_chime_stereo_pcm16(kind: u8, sample_rate: u32) -> Vec<i16> {
    let mono = synthesize_pie_chime_pcm16(kind, sample_rate);
    let mut stereo = Vec::with_capacity(mono.len() * 2);
    for (idx, s) in mono.into_iter().enumerate() {
        let v = f32::from(s);
        let l = (v * if kind >= 2 { 0.86 } else { 0.92 }).round() as i16;
        let r = (v * if kind >= 2 || idx % 2 == 0 { 0.92 } else { 0.82 }).round() as i16;
        stereo.push(l);
        stereo.push(r);
    }
    stereo
}

/// Synthesizes a crystal pickup chime (`kind == 1`) or victory triad (`kind == 2`) for Studio PIE.
pub fn synthesize_pie_chime_pcm16(kind: u8, sample_rate: u32) -> Vec<i16> {
    if sample_rate == 0 {
        return Vec::new();
    }
    let dur = if kind >= 2 { 0.36_f32 } else { 0.22_f32 };
    let count = (dur * sample_rate as f32).round() as usize;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let t = i as f32 / sample_rate as f32;
        let progress = t / dur;
        let env = (1.0 - progress).powi(2);
        let freq = if kind >= 2 {
            if progress < 0.33 {
                523.25
            } else if progress < 0.66 {
                659.25
            } else {
                783.99
            }
        } else {
            880.0 * (1.0 + 0.35 * progress)
        };
        let s = (std::f32::consts::TAU * freq * t).sin() * env * 0.45;
        out.push((s * i16::MAX as f32).round() as i16);
    }
    out
}

/// Builds the articulated procedural hero mesh + UVs, sampling painted strokes onto torso & armor.
fn build_dcc_hero_mesh(
    paint: &studio_shell::interactive::TexturePaintCanvas,
    anim_phase: f32,
    preview: Option<&[[u8; 4]]>,
) -> (SourceMesh, Vec<[f32; 2]>) {
    let mut positions = Vec::new();
    let mut normals = Vec::new();
    let mut colors = Vec::new();
    let mut uvs = Vec::new();
    let mut indices = Vec::new();

    let bob = (anim_phase * 2.0).sin().abs() * 0.04;
    let stride = anim_phase.sin() * 0.22;
    let arm_swing = anim_phase.sin() * 0.18;
    let use_paint = preview.is_some() || paint.stroke_count > 0;

    let mut push_part =
        |mesh: SourceMesh, offset: [f32; 3], scale: [f32; 3], tint: [f32; 3], textured: bool| {
            let base = positions.len() as u32;
            for p in mesh.positions {
                let wp = [
                    p[0] * scale[0] + offset[0],
                    p[1] * scale[1] + offset[1],
                    p[2] * scale[2] + offset[2],
                ];
                let u = ((wp[0] + 0.55) / 1.10).clamp(0.0, 1.0);
                let v = (1.0 - (wp[1] / 1.85)).clamp(0.0, 1.0);
                let col = if textured && use_paint {
                    let s = match preview {
                        Some(pixels) => studio_shell::TexturePaintCanvas::sample_pixels(pixels, 64, 64, u, v),
                        None => paint.sample_rgb_f32(u, v),
                    };
                    [
                        tint[0] * 0.25 + s[0] * 0.75,
                        tint[1] * 0.25 + s[1] * 0.75,
                        tint[2] * 0.25 + s[2] * 0.75,
                    ]
                } else {
                    tint
                };
                positions.push(wp);
                uvs.push([u, v]);
                colors.push(col);
            }
            normals.extend_from_slice(&mesh.normals);
            for &[a, b, c] in &mesh.indices {
                indices.push([base + a, base + b, base + c]);
            }
        };

    // Torso & helmet
    push_part(
        SourceMesh::icosphere(2, 0.35),
        [0.0, 0.95 + bob, 0.0],
        [1.0, 1.35, 0.72],
        [0.24, 0.56, 0.92],
        true,
    );
    push_part(
        SourceMesh::icosphere(2, 0.22),
        [0.0, 1.62 + bob, 0.0],
        [1.0, 1.0, 1.0],
        [0.88, 0.92, 0.96],
        false,
    );
    // Shoulder armor bracket
    if let Ok(bracket) = SourceMesh::parametric_solid(
        ParametricSolidKind::FilletedBracket,
        [0.78, 0.16, 0.26],
        0.03,
        4,
    ) {
        push_part(
            bracket,
            [0.0, 1.24 + bob, 0.0],
            [1.0, 1.0, 1.0],
            [0.92, 0.52, 0.18],
            true,
        );
    }
    // Articulated arms (swing opposite legs)
    if let Ok(arm) = SourceMesh::parametric_solid(
        ParametricSolidKind::ChamferedBlock,
        [0.16, 0.54, 0.16],
        0.02,
        2,
    ) {
        push_part(
            arm.clone(),
            [0.44, 0.94 + bob, -arm_swing],
            [1.0, 1.0, 1.0],
            [0.72, 0.78, 0.86],
            true,
        );
        push_part(
            arm,
            [-0.44, 0.94 + bob, arm_swing],
            [1.0, 1.0, 1.0],
            [0.72, 0.78, 0.86],
            true,
        );
    }
    // Articulated legs
    if let Ok(leg) = SourceMesh::parametric_solid(
        ParametricSolidKind::ChamferedBlock,
        [0.20, 0.72, 0.22],
        0.02,
        2,
    ) {
        push_part(
            leg.clone(),
            [0.16, 0.36 + bob * 0.5, stride],
            [1.0, 1.0, 1.0],
            [0.16, 0.20, 0.28],
            false,
        );
        push_part(
            leg,
            [-0.16, 0.36 + bob * 0.5, -stride],
            [1.0, 1.0, 1.0],
            [0.16, 0.20, 0.28],
            false,
        );
    }

    (
        SourceMesh {
            positions,
            normals,
            colors,
            indices,
            is_foliage: false,
        },
        uvs,
    )
}

fn write_scratch_bytes(filename: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let out_path = resolve_scratch_file(filename);
    if let Some(parent) = out_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create scratch output dir: {e}"))?;
    }
    std::fs::write(&out_path, bytes)
        .map_err(|e| format!("failed to write {}: {e}", out_path.display()))?;
    Ok(out_path)
}

fn write_scratch_text(filename: &str, contents: &str) -> Result<PathBuf, String> {
    write_scratch_bytes(filename, contents.as_bytes())
}

/// Exports end-user studio deliverables across `4.5-cad`, `4.6-media`, `4.7-audio`, `4.10-eda`, and `4.11-geo`.
pub fn export_deliverables_bundle(out_dir: &Path) -> Result<String, String> {
    export_deliverables_bundle_with_session(out_dir, None)
}

/// Exports the deliverables of a saved project. Without a session the bundle
/// uses the built-in demo canvas.
pub fn export_deliverables_bundle_with_session(
    out_dir: &Path,
    session: Option<&Path>,
) -> Result<String, String> {
    let mut app = DesktopStudioApp::new();
    app.load_cli_inputs(StudioCliInputs {
        session,
        ..Default::default()
    })?;

    let dcc_dir = out_dir.join("4.3-dcc");
    let img_dir = out_dir.join("4.4-image");
    let cad_dir = out_dir.join("4.5-cad");
    let media_dir = out_dir.join("4.6-media");
    let audio_dir = out_dir.join("4.7-audio");
    let eda_dir = out_dir.join("4.10-eda");
    let geo_dir = out_dir.join("4.11-geo");
    for d in [
        &dcc_dir,
        &img_dir,
        &cad_dir,
        &media_dir,
        &audio_dir,
        &eda_dir,
        &geo_dir,
    ] {
        std::fs::create_dir_all(d)
            .map_err(|e| format!("failed to create deliverables dir {}: {e}", d.display()))?;
    }

    // 4.4 Image/Texture: painted hero albedo PNG (authored first so 4.3 GLB embeds it).
    // A saved project exports its own canvas, never the demo strokes.
    app.select_studio(StudioId::ImageTexture);
    if session.is_none() {
        app.workspace.interactive.paint.begin_stroke();
        app.workspace.interactive.paint.paint_dab(0.42, 0.48);
        app.workspace.interactive.paint.cycle_color();
        app.workspace.interactive.paint.begin_stroke();
        app.workspace.interactive.paint.paint_dab(0.58, 0.52);
    }
    let png_bytes = app
        .workspace
        .interactive
        .paint
        .export_png_and_publish(&mut app.workspace.context.doc.db)?;
    std::fs::write(img_dir.join("hero_albedo.png"), &png_bytes).map_err(|e| e.to_string())?;

    // 4.3 DCC: stylized hero character rig binary glTF 2.0 with embedded painted albedo
    app.select_studio(StudioId::Dcc);
    let glb_len = app.export_dcc_hero_glb(&dcc_dir.join("hero_character.glb"))?;

    // 4.5 CAD: real brep-kernel STEP AP214 + binary STL + cam RS-274 G-code (+ backplot verification)
    app.select_studio(StudioId::Cad);
    let cad_cam = capability_pipeline::execute_real_cad_cam_bundle(
        &mut app.workspace.interactive.cad,
        &mut app.workspace.context.doc,
        live_link::MaterialSpec::aluminum_6061(),
    )?;
    let part_id = &cad_cam.cad.part_id;
    let step_txt = &cad_cam.cad.step_text;
    let stl_bytes = &cad_cam.stl_bytes;
    let nc_txt = &cad_cam.gcode_text;
    let step_path = cad_dir.join(format!("{part_id}.step"));
    let stl_path = cad_dir.join(format!("{part_id}.stl"));
    let nc_path = cad_dir.join(format!("{part_id}.nc"));
    std::fs::write(&step_path, step_txt.as_bytes()).map_err(|e| e.to_string())?;
    std::fs::write(&stl_path, stl_bytes).map_err(|e| e.to_string())?;
    std::fs::write(&nc_path, nc_txt.as_bytes()).map_err(|e| e.to_string())?;

    // 4.7 Audio: real audio-dsp multi-node MixerGraph stereo WAV soundtrack
    app.select_studio(StudioId::Audio);
    let audio_res = capability_pipeline::execute_real_audio_dsp_wav(
        &mut app.workspace.interactive.audio,
        &mut app.workspace.context.doc.db,
    )?;
    let wav_bytes = &audio_res.wav_bytes;
    let wav_path = audio_dir.join("track_01_master.wav");
    std::fs::write(&wav_path, wav_bytes).map_err(|e| e.to_string())?;

    // 4.6 Media: EDL + real muxed H.264/AAC MP4
    app.select_studio(StudioId::Media);
    let (_, edl_txt) = app
        .workspace
        .interactive
        .media
        .export_edl_and_publish(&mut app.workspace.context.doc)?;
    std::fs::write(media_dir.join("master.edl"), edl_txt.as_bytes()).map_err(|e| e.to_string())?;
    let mp4_path = media_dir.join("reel_master.mp4");
    let mp4_len = app.export_media_mp4(&mp4_path, 30)?;

    // 4.10 EDA: real eda-pcb DRC + RS-274X Gerber + Excellon drill
    app.select_studio(StudioId::Eda);
    let (_, gbr_txt, drl_txt) = capability_pipeline::execute_real_eda_gerber(
        &mut app.workspace.interactive.eda,
        &mut app.workspace.context.doc,
    )?;
    std::fs::write(eda_dir.join("ctrl_board.gbr"), gbr_txt.as_bytes()).map_err(|e| e.to_string())?;
    std::fs::write(eda_dir.join("ctrl_board.drl"), drl_txt.as_bytes()).map_err(|e| e.to_string())?;

    // 4.11 Geo: real gis-core DemGrid + WGS84/UTM provenance + contour SVG + BSLEVEL heightfield
    app.select_studio(StudioId::Geo);
    let geo_res = capability_pipeline::execute_real_geo_deliverable(
        &mut app.workspace.interactive.geo,
        &mut app.workspace.context.doc,
    )?;
    let level = &geo_res.level;
    let svg_txt = &geo_res.svg_text;
    std::fs::write(
        geo_dir.join(format!("{}_map.svg", level.name)),
        svg_txt.as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    level
        .save_to_path(&geo_dir.join("geo_terrain.bslevel"))
        .map_err(|e| e.to_string())?;

    app.verify_invariants()?;
    Ok(format!(
        "deliverables: glb={}B png={}B step={}B stl={}B nc={}B cam_cuts={} cam_gouges={} wav={}B dsp_nodes={} edl={}B mp4={}B gbr={}B drl={}B svg={}B utm_zone={} core_copies={}",
        glb_len,
        png_bytes.len(),
        step_txt.len(),
        stl_bytes.len(),
        nc_txt.len(),
        cad_cam.backplot.cut_move_count,
        cad_cam.backplot.gouge_count,
        wav_bytes.len(),
        audio_res.graph_eval_order.len(),
        edl_txt.len(),
        mp4_len,
        gbr_txt.len(),
        drl_txt.len(),
        svg_txt.len(),
        geo_res.utm_zone,
        app.workspace.context.core_copies
    ))
}

impl DesktopStudioApp {
    /// Exports this active authored workspace (`--level`/`--glb`/`--obj`/`--session` or interactive
    /// scene edits) as a self-contained portable game package with `PACKAGE_MANIFEST.txt` and
    /// `export_manifest.json`. Falls back to the 8-entity demo course only when no authored scene
    /// geometry, entities, imported mesh, or CLI inputs are present, and records the fallback
    /// explicitly in `export_manifest.json`.
    pub fn export_portable_game_package(
        &mut self,
        out_dir: &Path,
        exe_override: Option<&Path>,
    ) -> Result<String, String> {
        if self.showing_habit() {
            return Err("Use Save Copy for Habit levels. Packaging requires the Habit player.".into());
        }
        if self.showing_study() {
            return Err("Study projects require study_save, game packaging is unsupported".into());
        }
        if self.model_visible {
            return Err("editable models need model_save, game packaging is unsupported".into());
        }
        let assets_dir = out_dir.join("assets");
        std::fs::create_dir_all(&assets_dir)
            .map_err(|e| format!("failed to create game package dir {}: {e}", assets_dir.display()))?;

        let has_authored_scene = !self.placed_entities.is_empty()
            || !self.sculpt_stamps.is_empty()
            || self.loaded_heightfield.is_some()
            || self.authored_level_name.is_some()
            || self.imported_glb_bytes.is_some()
            || self.imported_mesh_source.is_some()
            || self.imported_dag.is_some()
            || self.cli_level_input.is_some()
            || self.cli_obj_input.is_some()
            || self.cli_glb_input.is_some()
            || self.cli_session_input.is_some();
        let is_demo_fallback = !has_authored_scene;

        let png_bytes = self
            .workspace
            .interactive
            .paint
            .export_png_and_publish(&mut self.workspace.context.doc.db)?;
        std::fs::write(assets_dir.join("hero_albedo.png"), &png_bytes)
            .map_err(|e| e.to_string())?;

        let glb_out = assets_dir.join("hero_character.glb");
        let glb_bytes = if let Some(ref imported_glb) = self.imported_glb_bytes {
            std::fs::write(&glb_out, imported_glb).map_err(|e| e.to_string())?;
            let mut meta = std::collections::BTreeMap::new();
            meta.insert("format".into(), "glb_2_0_imported".into());
            self.workspace.context.doc.db.upsert(
                "dcc://hero/character_rig.glb",
                asset_db::AssetKind::Mesh,
                imported_glb.clone(),
                meta,
            );
            imported_glb.clone()
        } else if let Some((ref name, ref mesh)) = self.imported_mesh_source {
            let uvs = vec![[0.0_f32, 0.0_f32]; mesh.positions.len()];
            let encoded = export_glb_textured_bytes(
                name,
                &mesh.positions,
                &mesh.normals,
                &mesh.colors,
                &uvs,
                &mesh.indices,
                None,
            )?;
            std::fs::write(&glb_out, &encoded).map_err(|e| e.to_string())?;
            let mut meta = std::collections::BTreeMap::new();
            meta.insert("format".into(), "glb_2_0_from_obj".into());
            meta.insert("tris".into(), mesh.indices.len().to_string());
            self.workspace.context.doc.db.upsert(
                "dcc://hero/character_rig.glb",
                asset_db::AssetKind::Mesh,
                encoded.clone(),
                meta,
            );
            encoded
        } else {
            let _ = self.export_dcc_hero_glb(&glb_out)?;
            std::fs::read(&glb_out).map_err(|e| e.to_string())?
        };

        let wav_bytes = capability_pipeline::execute_real_audio_dsp_wav(
            &mut self.workspace.interactive.audio,
            &mut self.workspace.context.doc.db,
        )?
        .wav_bytes;
        std::fs::write(assets_dir.join("soundtrack.wav"), &wav_bytes)
            .map_err(|e| e.to_string())?;

        let level_name = self
            .authored_level_name
            .as_deref()
            .unwrap_or(if is_demo_fallback {
                "demo_fallback_course"
            } else {
                "studio_authored"
            });
        let mut level = self.export_playable_level(level_name);
        if is_demo_fallback && level.entities.is_empty() {
            level.entities = self.build_demo_fallback_entities();
            if let Some(spawn) = level
                .entities
                .iter()
                .find(|e| e.kind == LevelEntityKind::PlayerSpawn)
            {
                level.player_spawn = spawn.pos;
            }
        }
        level
            .save_to_path(&assets_dir.join("level.bslevel"))
            .map_err(|e| e.to_string())?;
        let level_bytes =
            std::fs::read(assets_dir.join("level.bslevel")).map_err(|e| e.to_string())?;

        // A hidden editor may still contain unrelated, private source geometry.
        self.capture_material_project()?.save_to_path(&assets_dir.join("session.bssession"))?;
        let sess_bytes =
            std::fs::read(assets_dir.join("session.bssession")).map_err(|e| e.to_string())?;

        let mut manifest_entries: Vec<(&'static str, &'static str, Vec<u8>)> = vec![
            ("assets/hero_albedo.png", "texture", png_bytes),
            ("assets/hero_character.glb", "mesh", glb_bytes),
            ("assets/soundtrack.wav", "audio", wav_bytes),
            ("assets/level.bslevel", "level", level_bytes),
            ("assets/session.bssession", "session", sess_bytes),
        ];

        let src_exe = resolve_broadsword_game_exe(exe_override)?;
        let exe_bytes = std::fs::read(&src_exe)
            .map_err(|e| format!("failed to read game exe {}: {e}", src_exe.display()))?;
        let exe_sha = asset_db::sha256_hex(&exe_bytes);
        let exe_size = exe_bytes.len();
        let exe_name = src_exe
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(session::GAME_EXE_PACKAGE_NAME)
            .to_string();
        let dest_exe = out_dir.join(session::GAME_EXE_PACKAGE_NAME);
        std::fs::write(&dest_exe, &exe_bytes).map_err(|e| {
            format!(
                "failed to copy {} into package: {e}",
                session::GAME_EXE_PACKAGE_NAME
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let src_mode = std::fs::metadata(&src_exe)
                .map(|m| m.permissions().mode())
                .unwrap_or(0o755);
            let mode = (src_mode & 0o777) | 0o111;
            std::fs::set_permissions(&dest_exe, std::fs::Permissions::from_mode(mode)).map_err(
                |e| {
                    format!(
                        "failed to set execute permission on {}: {e}",
                        dest_exe.display()
                    )
                },
            )?;
        }
        let bundled_exe_info = Some((exe_name, exe_size, exe_sha));
        manifest_entries.push((session::GAME_EXE_PACKAGE_NAME, "executable", exe_bytes));

        let launcher_body = if cfg!(windows) {
            "@echo off\r\n\"%~dp0broadsword-game.exe\" --manifest \"%~dp0export_manifest.json\"\r\n"
        } else {
            "#!/bin/sh\nset -eu\nDIR=$(CDPATH= cd -- \"$(dirname -- \"$0\")\" && pwd)\nexec \"$DIR/broadsword-game\" --manifest \"$DIR/export_manifest.json\" \"$@\"\n"
        };
        let launcher_path = out_dir.join(session::LAUNCHER_SCRIPT_NAME);
        std::fs::write(&launcher_path, launcher_body.as_bytes()).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&launcher_path, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| {
                    format!(
                        "failed to set execute permission on {}: {e}",
                        launcher_path.display()
                    )
                })?;
        }
        manifest_entries.push((
            session::LAUNCHER_SCRIPT_NAME,
            "launcher",
            launcher_body.as_bytes().to_vec(),
        ));

        let mut manifest = String::new();
        manifest.push_str(session::GAME_PKG_HEADER);
        manifest.push('\n');
        for (rel, _kind, bytes) in &manifest_entries {
            manifest.push_str(&format!(
                "{rel}|{}|{:016x}\n",
                bytes.len(),
                fnv1a64(bytes)
            ));
        }
        std::fs::write(out_dir.join("PACKAGE_MANIFEST.txt"), manifest.as_bytes())
            .map_err(|e| e.to_string())?;

        let invoker_exe = std::env::current_exe().ok().and_then(|p| {
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown")
                .to_string();
            std::fs::read(&p)
                .ok()
                .map(|bytes| (name, bytes.len(), asset_db::sha256_hex(&bytes)))
        });

        let export_json = self.build_export_manifest_json(
            has_authored_scene,
            is_demo_fallback,
            &level,
            &manifest_entries,
            bundled_exe_info.as_ref(),
            invoker_exe.as_ref(),
        );
        std::fs::write(out_dir.join("export_manifest.json"), export_json.as_bytes())
            .map_err(|e| e.to_string())?;

        let verified = verify_portable_game_package(out_dir)?;
        self.verify_invariants()?;
        Ok(format!(
            "game_pkg_ok files={verified} authored={has_authored_scene} core_copies={}",
            self.workspace.context.core_copies
        ))
    }

    fn build_demo_fallback_entities(&self) -> Vec<LevelEntity> {
        let specs = [
            (0.50_f32, 0.50_f32, LevelEntityKind::PlayerSpawn),
            (0.36, 0.42, LevelEntityKind::Crystal),
            (0.64, 0.40, LevelEntityKind::Crystal),
            (0.62, 0.64, LevelEntityKind::Crystal),
            (0.38, 0.66, LevelEntityKind::Crystal),
            (0.50, 0.34, LevelEntityKind::PatrolDrone),
            (0.50, 0.68, LevelEntityKind::PatrolDrone),
            (0.74, 0.52, LevelEntityKind::Prop),
        ];
        specs
            .into_iter()
            .enumerate()
            .map(|(idx, (nx, ny, kind))| {
                let id = (idx + 1) as u64;
                let hx = (nx - 0.5) * (TERRAIN_WORLD_SIZE * 0.45);
                let hz = (ny - 0.5) * (TERRAIN_WORLD_SIZE * 0.45);
                let hy = sample_terrain_height(&self.sculpt_positions, hx, hz);
                let speed = match kind {
                    LevelEntityKind::PatrolDrone => 5.5,
                    _ => 0.0,
                };
                LevelEntity {
                    id,
                    name: format!("{}_{}", kind.as_str(), id),
                    kind,
                    pos: [hx, hy, hz],
                    yaw: 0.0,
                    speed,
                }
            })
            .collect()
    }

    fn build_export_manifest_json(
        &self,
        is_authored_scene: bool,
        is_demo_fallback: bool,
        level: &PlayableLevel,
        manifest_entries: &[(&str, &str, Vec<u8>)],
        bundled_exe: Option<&(String, usize, String)>,
        invoker_exe: Option<&(String, usize, String)>,
    ) -> String {
        use std::fmt::Write as _;

        let mut out = String::with_capacity(4096);
        out.push_str("{\n");
        let _ = writeln!(
            out,
            "  \"schema_version\": {},",
            session::EXPORT_MANIFEST_SCHEMA_VERSION
        );
        let _ = writeln!(
            out,
            "  \"package_format\": {},",
            json_escape(session::GAME_PKG_HEADER)
        );
        let _ = writeln!(out, "  \"is_authored_scene\": {is_authored_scene},");
        let _ = writeln!(out, "  \"is_demo_fallback\": {is_demo_fallback},");

        out.push_str("  \"executable\": {\n");
        if let Some((name, size, sha)) = bundled_exe {
            let _ = writeln!(out, "    \"present\": true,");
            let _ = writeln!(out, "    \"file_name\": {},", json_escape(name));
            let _ = writeln!(
                out,
                "    \"package_path\": {},",
                json_escape(session::GAME_EXE_PACKAGE_NAME)
            );
            let _ = writeln!(out, "    \"size_bytes\": {size},");
            let _ = writeln!(out, "    \"sha256\": {}", json_escape(sha));
        } else {
            out.push_str("    \"present\": false,\n");
            out.push_str("    \"file_name\": null,\n");
            out.push_str("    \"package_path\": null,\n");
            out.push_str("    \"size_bytes\": null,\n");
            out.push_str("    \"sha256\": null\n");
        }
        out.push_str("  },\n");

        out.push_str("  \"invoker_executable\": {\n");
        if let Some((name, size, sha)) = invoker_exe {
            let _ = writeln!(out, "    \"file_name\": {},", json_escape(name));
            let _ = writeln!(out, "    \"size_bytes\": {size},");
            let _ = writeln!(out, "    \"sha256\": {}", json_escape(sha));
        } else {
            out.push_str("    \"file_name\": null,\n");
            out.push_str("    \"size_bytes\": null,\n");
            out.push_str("    \"sha256\": null\n");
        }
        out.push_str("  },\n");

        out.push_str("  \"scene\": {\n");
        let _ = writeln!(out, "    \"level_name\": {},", json_escape(&level.name));
        let _ = writeln!(out, "    \"biome\": {},", json_escape(level.biome.as_str()));
        let _ = writeln!(out, "    \"entity_count\": {},", level.entities.len());
        let _ = writeln!(
            out,
            "    \"sculpt_stamp_count\": {},",
            level.sculpt_stamps.len()
        );
        let _ = writeln!(
            out,
            "    \"has_heightfield\": {},",
            level.heightfield.is_some()
        );
        let _ = writeln!(
            out,
            "    \"imported_mesh\": {},",
            self.imported_glb_bytes.is_some()
                || self.imported_mesh_source.is_some()
                || self.imported_dag.is_some()
        );
        let _ = writeln!(
            out,
            "    \"paint_stroke_count\": {},",
            self.workspace.interactive.paint.stroke_count
        );
        out.push_str("    \"cli_inputs\": {\n");
        let opt_json = |v: &Option<String>| match v {
            Some(s) => json_escape(s),
            None => "null".to_string(),
        };
        let _ = writeln!(out, "      \"level\": {},", opt_json(&self.cli_level_input));
        let _ = writeln!(out, "      \"obj\": {},", opt_json(&self.cli_obj_input));
        let _ = writeln!(out, "      \"glb\": {},", opt_json(&self.cli_glb_input));
        let _ = writeln!(out, "      \"session\": {}", opt_json(&self.cli_session_input));
        out.push_str("    },\n");

        out.push_str("    \"entities\": [\n");
        for (idx, ent) in level.entities.iter().enumerate() {
            let comma = if idx + 1 < level.entities.len() { "," } else { "" };
            let _ = writeln!(
                out,
                "      {{\"id\": {}, \"name\": {}, \"kind\": {}, \"pos\": [{:.4}, {:.4}, {:.4}], \"yaw\": {:.4}, \"speed\": {:.4}}}{comma}",
                ent.id,
                json_escape(&ent.name),
                json_escape(ent.kind.as_str()),
                ent.pos[0],
                ent.pos[1],
                ent.pos[2],
                ent.yaw,
                ent.speed
            );
        }
        out.push_str("    ]\n");
        out.push_str("  },\n");

        out.push_str("  \"assets\": [\n");
        for (idx, (rel, kind, bytes)) in manifest_entries.iter().enumerate() {
            let comma = if idx + 1 < manifest_entries.len() { "," } else { "" };
            let sha = asset_db::sha256_hex(bytes);
            let fnv = format!("{:016x}", fnv1a64(bytes));
            let _ = writeln!(
                out,
                "    {{\"path\": {}, \"kind\": {}, \"size_bytes\": {}, \"sha256\": {}, \"fnv1a64\": {}}}{comma}",
                json_escape(rel),
                json_escape(kind),
                bytes.len(),
                json_escape(&sha),
                json_escape(&fnv)
            );
        }
        out.push_str("  ],\n");

        let mut db_records: Vec<_> = self.workspace.context.doc.db.records().collect();
        db_records.sort_by(|a, b| a.uri.cmp(&b.uri));
        out.push_str("  \"asset_db_inventory\": [\n");
        for (idx, rec) in db_records.iter().enumerate() {
            let comma = if idx + 1 < db_records.len() { "," } else { "" };
            let sha = asset_db::sha256_hex(&rec.payload);
            let _ = writeln!(
                out,
                "    {{\"id\": {}, \"uri\": {}, \"kind\": {}, \"version\": {}, \"size_bytes\": {}, \"sha256\": {}}}{comma}",
                rec.id.0,
                json_escape(&rec.uri),
                json_escape(rec.kind.as_str()),
                rec.version,
                rec.payload.len(),
                json_escape(&sha)
            );
        }
        out.push_str("  ]\n");
        out.push_str("}\n");
        out
    }
}

/// Bundles a self-contained, relocatable game package from explicit CLI asset/scene inputs
/// (`--level`, `--obj`, `--glb`, `--session`), or falls back to a default workspace if none are given.
pub fn export_portable_game_package_with_cli(
    out_dir: &Path,
    exe_override: Option<&Path>,
    level_path: Option<&Path>,
    obj_path: Option<&Path>,
    glb_path: Option<&Path>,
    session_path: Option<&Path>,
) -> Result<String, String> {
    let mut app = DesktopStudioApp::new();
    if let Some(p) = session_path {
        let _ = app.load_session_from_path(p)?;
    }
    if let Some(p) = level_path {
        let _ = app.load_level_from_path(p)?;
    }
    if let Some(p) = obj_path {
        app.load_obj_from_path(p)?;
    }
    if let Some(p) = glb_path {
        let _ = app.load_glb_from_path(p)?;
    }
    app.export_portable_game_package(out_dir, exe_override)
}

pub fn resolve_broadsword_game_exe(exe_override: Option<&Path>) -> Result<PathBuf, String> {
    if let Some(p) = exe_override {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        return Err(format!(
            "explicit game executable not found at {}",
            p.display()
        ));
    }
    let names = [session::GAME_EXE_PACKAGE_NAME];
    let mut search_dirs: Vec<PathBuf> = Vec::new();
    let cur_exe = std::env::current_exe().ok();
    let is_release = cur_exe
        .as_ref()
        .map(|p| {
            p.components()
                .any(|c| c.as_os_str().eq_ignore_ascii_case("release"))
        })
        .unwrap_or(false);
    let (primary_profile, secondary_profile) = if is_release {
        ("release", "debug")
    } else {
        ("debug", "release")
    };
    if let Some(cur) = cur_exe {
        // Cargo 1.100 places test binaries at `<target>/<profile>/build/<pkg>/<hash>/out/<exe>`.
        for anc in cur.ancestors().skip(1).take(6) {
            search_dirs.push(anc.to_path_buf());
            search_dirs.push(anc.join(primary_profile));
            search_dirs.push(anc.join(secondary_profile));
        }
    }
    if let Ok(target_dir) = std::env::var("CARGO_TARGET_DIR") {
        let td = PathBuf::from(target_dir);
        search_dirs.push(td.join(primary_profile));
        search_dirs.push(td.join(secondary_profile));
    }
    for base in [
        std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from),
        std::env::current_dir().ok(),
    ]
    .into_iter()
    .flatten()
    {
        for anc in base.ancestors().take(4) {
            let build_root = anc.join("build");
            search_dirs.push(build_root.join(primary_profile));
            search_dirs.push(build_root.join(secondary_profile));
        }
    }
    for dir in &search_dirs {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Ok(cand);
            }
        }
    }
    Err(format!(
        "standalone {} not found (refusing to package {} or ship executable.present=false)",
        session::GAME_EXE_PACKAGE_NAME,
        session::STUDIO_EXE_NAME
    ))
}

/// Bundles a self-contained, relocatable game package (`assets/` + optional executable + `%~dp0`
/// launcher + `BSGAMEPKG 1` checksum manifest + `export_manifest.json`) and verifies every entry cleanly.
pub fn export_portable_game_package(
    out_dir: &Path,
    exe_override: Option<&Path>,
) -> Result<String, String> {
    export_portable_game_package_with_cli(out_dir, exe_override, None, None, None, None)
}
