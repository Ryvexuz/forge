//! Broadsword Studio desktop application host (`groups/shell/desktop-studio`).

pub mod agent_model_bridge;
pub mod agent_stdio;
pub mod agent_studio_tools;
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
pub mod command_palette;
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
pub mod jobs_panel;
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
pub mod path_requests;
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
pub mod shell_appearance;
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
pub mod live_runs;
pub mod document_undo;
pub mod studio_settings;
pub mod cad_authoring;
pub mod daw_io;
pub mod media_import;
pub mod image_import;
pub mod eda_authoring;
pub mod background_actions;
pub mod file_browser;
pub mod msh_study;

#[cfg(test)]
#[path = "../tests/scratch/mod.rs"]
mod scratch;

pub use app::exports::{export_deliverables_bundle, export_deliverables_bundle_with_session};
use app::frame::{
    SUN_PRESETS, build_terrain_gi_grid, build_terrain_gi_grid_with_sun, compute_dag_focus, cross3,
    dot3, viewport_ray_dir,
};
pub use app::package::{
    StudioCliInputs, export_portable_game_package, export_portable_game_package_with_cli,
    resolve_broadsword_game_exe,
};
pub use app::script_dispatch::{run_studio_script_file, run_studio_script_file_with_inputs};
#[cfg(test)]
pub(crate) use app::window_loop::recovery_after_event;
pub use app::window_loop::{
    SmokeReport, run_interactive, run_interactive_with_args, run_interactive_with_assets,
    run_interactive_with_cli, run_interactive_with_level, run_interactive_with_options,
    run_notebook, run_offline_cut, run_offline_mix, run_rust_debug, run_smoke_session,
    run_smoke_session_with_options, run_trails, synthesize_pie_chime_pcm16,
    synthesize_pie_chime_stereo_pcm16,
};
pub use capability_pipeline::CapabilityPipeline;
pub use project_lifecycle::StudioDoc;

pub use session::{
    GAME_EXE_PACKAGE_NAME, JsonValue, LAUNCHER_SCRIPT_NAME, LatencyCsvLogger, LatencyCsvReport,
    ProceduralTextureGraph, STUDIO_EXE_NAME, StudioSessionData, analyze_latency_csv_path,
    analyze_latency_csv_text, fnv1a64, json_escape, parse_json, verify_portable_game_package,
};

use std::path::{Path, PathBuf};

use adaptive_geom::{
    ClusterDag, CutConfig, CutSelection, DagScene, MutableClusterGrid, SourceMesh, VoxelGiGrid,
};
use background_jobs::BackgroundComputePool;
use editor_shell::viewport_state::{ViewportAovMode, ViewportInspectorState, ViewportQualityMode};
use live_viewport::{LiveViewportEngine, StudioAssetSync, decode_ppm_rgba8};
use gpu::visbuffer::{GpuDagCutStats, GpuVisBufferRenderer};
use live_link::import_glb_mesh_bytes;
use live_link::level::{
    LevelBiome, LevelEntity, LevelEntityKind, PlayableLevel, SculptStamp, TerrainHeightfield,
};
use crate::studio_shell::{
    StudioId, StudioMode, StudioPreset, StudioWorkspace, WorkflowOutcome, all_studio_presets,
    execute_studio_preset,
};

use timeline::anim::AnimationDriver;
use timeline::audio::{AudioDriver, tone};
use timeline::driver::TrackDriver;
use timeline::edit::{Edit, UndoStack};
use timeline::time::{Rate, TICKS_PER_SECOND, Time};
use timeline::track::{Channel, Clip, Interp, Keyframe, Timeline, Track};
use timeline::video::VideoDriver;
use timeline::view::TimelineView;

use modes_ui::{TimelineDriverSample, resolve_forge_and_repo_roots, resolve_scratch_file};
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
    StudioFramebuffer, VIEWPORT_3D_H, VIEWPORT_3D_W, VIEWPORT_HEIGHT, VIEWPORT_WIDTH,
};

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
    /// Set together with either of the two above.
    imported_mesh: Option<app::package::ImportedMeshInfo>,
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
    pub command_palette: command_palette::CommandPaletteState,
    pub jobs_panel: jobs_panel::JobsPanelState,
    pub path_requests: path_requests::PathRequestState,
    pub shell_appearance: shell_appearance::ShellAppearanceState,
    // Empty state for the Wave 15-17 modules, so their tracks need no edits here.
    #[allow(dead_code)]
    live_runs: live_runs::State,
    #[allow(dead_code)]
    document_undo: document_undo::State,
    #[allow(dead_code)]
    studio_settings: studio_settings::State,
    #[allow(dead_code)]
    cad_authoring: cad_authoring::State,
    #[allow(dead_code)]
    daw_io: daw_io::State,
    #[allow(dead_code)]
    media_import: media_import::State,
    #[allow(dead_code)]
    image_import: image_import::State,
    #[allow(dead_code)]
    eda_authoring: eda_authoring::State,
    #[allow(dead_code)]
    background_actions: background_actions::State,
    #[allow(dead_code)]
    file_browser: file_browser::State,
    #[allow(dead_code)]
    msh_study: msh_study::State,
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
            command_palette: Default::default(),
            jobs_panel: Default::default(),
            path_requests: Default::default(),
            shell_appearance: Default::default(),
            live_runs: Default::default(),
            document_undo: Default::default(),
            studio_settings: Default::default(),
            cad_authoring: Default::default(),
            daw_io: Default::default(),
            media_import: Default::default(),
            image_import: Default::default(),
            eda_authoring: Default::default(),
            background_actions: Default::default(),
            file_browser: Default::default(),
            msh_study: Default::default(),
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
            imported_mesh: None,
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
        self.note_imported_mesh(fname.to_string(), true);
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
        self.cli_glb_input = Some(fname.clone());
        self.activate_imported_dag(
            dag,
            false,
            format!("glb {} ({tri_count} tris)", decoded.name),
        );
        self.note_imported_mesh(fname, true);
        Ok(tri_count)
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

    pub fn active_preset(&self) -> &StudioPreset {
        self.presets
            .iter()
            .find(|p| p.id == self.active_studio)
            .expect("all 9 studio presets registered")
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

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    let u = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * u,
        a[1] + (b[1] - a[1]) * u,
        a[2] + (b[2] - a[2]) * u,
    ]
}
