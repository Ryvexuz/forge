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
mod level_io;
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
mod stage_inspection;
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
use app::frame::{SUN_PRESETS, build_terrain_gi_grid, compute_dag_focus};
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
use live_link::level::{LevelBiome, LevelEntity, SculptStamp, TerrainHeightfield};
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
    SculptSnapshot, TERRAIN_CHUNKS, TERRAIN_HEIGHT_SCALE, TERRAIN_NX, TERRAIN_NZ, TERRAIN_WORLD_SIZE,
};
pub use viewport::AdaptiveVizMode;
use viewport::{StudioFramebuffer, VIEWPORT_HEIGHT, VIEWPORT_WIDTH};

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

/// Process-local identity retained by work that outlives its originating Studio.
/// Keeping a clone alive makes a later application distinguishable even if the
/// allocator reuses the application's address or a project path is reopened.
#[derive(Clone, Debug, Default)]
struct SessionIdentity(std::sync::Arc<()>);

impl PartialEq for SessionIdentity {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SessionIdentity {}

pub struct DesktopStudioApp {
    session_identity: SessionIdentity,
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
    level_source: Option<level_io::LevelSource>,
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
            session_identity: SessionIdentity::default(),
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
            level_source: None,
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
