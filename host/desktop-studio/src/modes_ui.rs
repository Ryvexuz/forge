//! Interactive Studio mode UI panels, hit-testing, and workspace/scratch resolvers
//! for `Cad`, `Geo`, `ImageTexture`, `DevSelfHost`, `Audio`, `Media`, `Eda`, and `SimAnalysis`.

mod dev;
mod engineering;
mod geo;
mod jobs;
mod layers;
mod media;

pub(crate) use dev::{RENAME_ADVANCE, RENAME_CANCEL, RENAME_TOGGLE, rename_row_at, render_rename};
pub use jobs::{render_command_palette, render_jobs_panel};
pub use layers::{
    render_image_doc_cached_preview, render_image_doc_channel_preview, render_image_doc_preview,
    render_image_layer_pbr_card,
};

use std::path::{Path, PathBuf};

use crate::command_palette::CommandPaletteState;
use crate::jobs_panel::{JobStatus, JobsPanelState, JobsPanelTab};
use crate::path_requests::{AuthoringPathKind, PathKind, PathRequestKind};
use crate::studio_shell::{AudioPatternState, StudioId, StudioInteractiveState};
use timeline::time::TICKS_PER_SECOND;
use timeline::view::TimelineView;

use crate::viewport::{StudioFramebuffer, rgb};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UiRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl UiRect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub const fn contains(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ModeUiAction {
    // Shell, available over every studio
    ToggleCommandPalette,
    JobsPanel(JobsPanelAction),
    /// Open the typed path prompt with a suggested path.
    RequestPath(PathRequestKind),
    /// The same prompt for the document edited in an authoring studio.
    RequestAuthoringPath(AuthoringPathKind),
    /// Undo or redo the open CAD, EDA, Sim or Audio pattern document.
    DocumentUndo,
    DocumentRedo,
    /// Run the live verb of the open document.
    RunOnDocument,
    /// The path traced 3D viewport.
    Viewport(ViewportAction),
    /// Run mesh imports, MP4 exports, game packages and beam solves in the
    /// background, or wait for them.
    BackgroundJobs(bool),
    ModelCommand(&'static str),
    DccStageScrubNext,
    DccStageToggleFootIk,
    DccStageInspectUsd,
    DccStageRenderLookdev,
    StudyCommand(&'static str),
    // CAD
    CadPart(CadPartAction),
    CadCycleSolid,
    CadAdjustFillet(f32),
    CadExportStep,
    CadExportStl,
    CadExportGcode,
    CadImportVisBuffer,
    ReturnToTerrain,
    // Geo
    GeoCyclePreset,
    GeoAdjustElevation(f32),
    GeoApplyDemToTerrain,
    GeoExportSvg,
    GeoCycleBiome,
    GeoPackageGame,
    GeoImportRealDem,
    GeoPrintSetup,
    // Image
    ImagePaintStart {
        u: f32,
        v: f32,
    },
    ImagePaintDrag {
        u: f32,
        v: f32,
    },
    ImageCycleColor,
    ImageUndo,
    ImageRedo,
    ImageAdjustRadius(f32),
    ImageToggleEraser,
    ImageCommitAssetDb,
    ImageExportPng,
    ImageApplyToHero3d,
    ImageToggleGamePreview,
    ImageApplyProcGraph,
    ImageCycleProcSolid,
    ImageProcUndo,
    ImageProcRedo,
    ImageToggleLayerMode,
    ImageLayerAdd,
    ImageLayerPrev,
    ImageLayerNext,
    ImageLayerSelect(usize),
    ImageLayerToggleVisible,
    ImageCyclePbrChannel,
    ImageSetPbrChannel(crate::studio_shell::ImagePreviewChannel),
    ImageSyncToHabit,
    // Dev
    DevScanWorkspace,
    DevPrevCrate,
    DevNextCrate,
    DevPrevFile,
    DevNextFile,
    DevJumpNextSymbol,
    DevJumpError,
    DevRunCheck,
    DevRunTest,
    DevRunClippy,
    DevToggleEdit,
    DevToggleLog,
    DevCursorUp,
    DevCursorDown,
    DevSaveFile,
    DevBuildDebug,
    DevDiff,
    DevBookmark,
    DevReopen,
    /// Jump to the definition of the identifier under the cursor (`semantic-index`).
    DevGoToDefinition,
    /// Review a workspace rename in Studio. Explicit programmatic execution
    /// retains the caller-supplied FIND destination for compatibility.
    DevSafeRename,
    DevDeadCode,
    // Audio
    AudioOpenMix,
    AudioRenderMix,
    AudioCloseMix,
    AudioDaw(crate::daw_workspace::DawAction),
    AudioTogglePlay,
    AudioAdjustBpm(f32),
    AudioToggleMute(usize),
    AudioSelectNextTrack,
    AudioAdjustSelectedGain(f32),
    AudioCycleMasterFx,
    AudioToggleStereo,
    AudioToggleStep {
        track: usize,
        step: usize,
    },
    AudioPublishWav,
    // Media
    MediaOpenCut,
    MediaCloseCut,
    MediaSelectShot(usize),
    MediaAdjustDissolve(i8),
    MediaCutUndo,
    MediaCutRedo,
    MediaSaveCut,
    MediaRenderCut,
    MediaTogglePlay,
    MediaNextClip,
    MediaTrimSelected(f32),
    MediaSplitClip,
    MediaAdjustGain(f32),
    MediaScrub(f32),
    MediaExportEdl,
    MediaExportMp4,
    // Eda
    EdaBoard(EdaBoardAction),
    EdaProject(&'static str),
    EdaToggleLayer,
    EdaToggleCell {
        gx: usize,
        gy: usize,
    },
    EdaRunDrc,
    EdaClearTraces,
    EdaExportGerber,
    // Sim
    Notebook(crate::sim_notebook::Action),
    Habit(crate::habit_editor::Action),
    Motor(crate::motor_panel::MotorAction),
    SimSuite(crate::sim_suite_panel::SimSuiteAction),
    SimCyclePreset,
    SimToggleFootprint,
    SimCheckMesh,
    SimAdjustLoad(f32),
    SimAdjustStiffness(f32),
    SimSolveAndPublish,
}

/// Controls of the open CAD part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CadPartAction {
    /// Ask for the preset of a new part.
    New,
    /// Ask for a dimension and its new value.
    EditDimension,
    /// Close the part. Unsaved edits take a second click.
    Close,
}

/// Controls of the `.bspcb2` board document. All but [`Self::Route`] and
/// [`Self::Drc`] open the command palette with values that fit the board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdaBoardAction {
    New,
    AddComponent,
    Place,
    AddNet,
    Move,
    Rotate,
    Keepout,
    MountingHole,
    Route,
    Drc,
}

/// Controls of the path traced 3D viewport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewportAction {
    /// Switch between the preview and path tracing.
    TogglePathTrace,
    /// Return from a loaded EXR environment to the studio lighting.
    ClearEnvironment,
    Material(ViewportMaterial),
}

/// Where the path tracer takes the scene's material from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewportMaterial {
    /// The normal, roughness, metallic and coat layers of the Image document.
    Image,
    /// The material of the DCC stage.
    Lookdev,
    /// The mesh's own vertex colors.
    Default,
}

impl ViewportMaterial {
    /// The name `viewport_material` accepts.
    pub fn parse(text: &str) -> Result<Self, String> {
        match text {
            "image" => Ok(Self::Image),
            "lookdev" => Ok(Self::Lookdev),
            "default" => Ok(Self::Default),
            _ => Err(format!(
                "bad material '{text}' (expected image|lookdev|default)"
            )),
        }
    }
}

/// Controls of the jobs and artifacts panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobsPanelAction {
    Toggle,
    ShowJobs,
    ShowArtifacts,
    /// Read the job list and the artifact files again.
    Refresh,
    /// Hash every artifact file and compare it with the project's index.
    Verify,
    /// Ask the selected job to stop.
    Cancel,
    SelectPrevious,
    SelectNext,
    /// Select a row by its index in the active tab.
    SelectRow(usize),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TimelineDriverSample {
    pub anim_value: f64,
    pub audio_sample: f64,
    pub video_frame: u64,
    pub undo_depth: usize,
}

pub struct ModePanelView<'a> {
    pub active_studio: StudioId,
    pub game_visible: bool,
    pub interactive: &'a StudioInteractiveState,
    pub is_imported_mesh: bool,
    pub imported_geo_overlays: Option<usize>,
    pub sculpt_stamp_count: usize,
    pub mode_status: &'a str,
    pub active_biome_label: &'a str,
    pub timeline_view: &'a TimelineView,
    pub timeline_sample: TimelineDriverSample,
    pub proc_graph_blend: f64,
    pub proc_graph_solid: f64,
    pub proc_graph_evals: u64,
    pub proc_graph_undo_len: usize,
    pub proc_graph_redo_len: usize,
}

// Shared layout rectangles inside the Left Inspector (`x = 24..318, y = 122..346`).
pub const MODE_PANEL_RECT: UiRect = UiRect::new(24, 136, 294, 208);

const MODEL_CONTROLS: [(UiRect, &str, &str); 8] = [
    (UiRect::new(32, 148, 134, 24), "NEW BUILDING", "model_new"),
    (
        UiRect::new(176, 148, 134, 24),
        "SUBDIVIDE",
        "model_subdivide 1",
    ),
    (UiRect::new(32, 180, 134, 24), "UNDO", "model_undo"),
    (UiRect::new(176, 180, 134, 24), "REDO", "model_redo"),
    (UiRect::new(32, 212, 134, 24), "SHOW MODEL", "model_show"),
    (UiRect::new(176, 212, 134, 24), "TERRAIN", "model_hide"),
    (UiRect::new(32, 244, 134, 24), "QUICK SAVE", "model_save"),
    (UiRect::new(176, 244, 134, 24), "QUICK OPEN", "model_open"),
];

// DCC Stage rects (GAP2-04, strictly below MODEL_CONTROLS inside MODE_PANEL_RECT)
pub const DCC_STAGE_SCRUB_BTN: UiRect = UiRect::new(32, 274, 66, 20);
pub const DCC_STAGE_IK_BTN: UiRect = UiRect::new(102, 274, 66, 20);
pub const DCC_STAGE_USD_BTN: UiRect = UiRect::new(172, 274, 66, 20);
pub const DCC_STAGE_LOOKDEV_BTN: UiRect = UiRect::new(242, 274, 68, 20);

// CAD rects
pub const CAD_CYCLE_BTN: UiRect = UiRect::new(232, 144, 78, 22);
pub const CAD_FILLET_DEC_BTN: UiRect = UiRect::new(232, 172, 36, 22);
pub const CAD_FILLET_INC_BTN: UiRect = UiRect::new(274, 172, 36, 22);
pub const CAD_EXPORT_STEP_BTN: UiRect = UiRect::new(32, 202, 88, 26);
pub const CAD_EXPORT_STL_BTN: UiRect = UiRect::new(126, 202, 88, 26);
pub const CAD_EXPORT_GCODE_BTN: UiRect = UiRect::new(220, 202, 90, 26);
pub const CAD_IMPORT_VIS_BTN: UiRect = UiRect::new(32, 234, 278, 26);
pub const CAD_RETURN_TERRAIN_BTN: UiRect = UiRect::new(32, 266, 192, 24);
pub const CAD_STUDY_BTN: UiRect = UiRect::new(232, 266, 78, 24);

/// A button that imports, saves or edits the document of a studio.
#[derive(Clone, Copy, Debug)]
pub struct DocumentButton {
    pub rect: UiRect,
    pub label: &'static str,
    pub action: ModeUiAction,
}

const fn document_button(
    (x, y, w, h): (i32, i32, i32, i32),
    label: &'static str,
    action: ModeUiAction,
) -> DocumentButton {
    DocumentButton {
        rect: UiRect::new(x, y, w, h),
        label,
        action,
    }
}

const fn authoring_button(
    rect: (i32, i32, i32, i32),
    label: &'static str,
    kind: AuthoringPathKind,
) -> DocumentButton {
    document_button(rect, label, ModeUiAction::RequestAuthoringPath(kind))
}

const fn files_button(rect: (i32, i32, i32, i32)) -> DocumentButton {
    document_button(
        rect,
        "FILES",
        ModeUiAction::JobsPanel(JobsPanelAction::Toggle),
    )
}

// Slots on the right of the studio header, two by two.
const HEAD_A: (i32, i32, i32, i32) = (194, 75, 58, 17);
const HEAD_B: (i32, i32, i32, i32) = (256, 75, 58, 17);
const HEAD_C: (i32, i32, i32, i32) = (194, 96, 58, 17);
const HEAD_D: (i32, i32, i32, i32) = (256, 96, 58, 17);

/// Cell of the board document buttons, below the grid board's own controls.
const fn board_cell(column: i32, row: i32) -> (i32, i32, i32, i32) {
    (32 + column * 94, 528 + row * 24, 90, 20)
}

const CAD_DOCUMENT: &[DocumentButton] = &[
    document_button(
        HEAD_A,
        "NEW PART",
        ModeUiAction::CadPart(CadPartAction::New),
    ),
    document_button(HEAD_B, "CLOSE", ModeUiAction::CadPart(CadPartAction::Close)),
    document_button(HEAD_C, "UNDO", ModeUiAction::DocumentUndo),
    document_button(HEAD_D, "REDO", ModeUiAction::DocumentRedo),
    document_button(
        (194, 117, 58, 16),
        "EDIT DIM",
        ModeUiAction::CadPart(CadPartAction::EditDimension),
    ),
    files_button((256, 117, 58, 16)),
    authoring_button(
        (32, 326, 136, 16),
        "SAVE PART AS STEP",
        AuthoringPathKind::ExportCadPartStep,
    ),
    authoring_button(
        (174, 326, 136, 16),
        "SAVE PART AS DXF",
        AuthoringPathKind::ExportCadPartDxf,
    ),
];

const EDA_DOCUMENT: &[DocumentButton] = &[
    files_button(HEAD_D),
    document_button(
        board_cell(0, 0),
        "NEW BOARD",
        ModeUiAction::EdaBoard(EdaBoardAction::New),
    ),
    authoring_button(
        board_cell(1, 0),
        "OPEN BOARD",
        AuthoringPathKind::OpenEdaBoard,
    ),
    authoring_button(board_cell(2, 0), "SAVE AS", AuthoringPathKind::SaveEdaBoard),
    document_button(
        board_cell(0, 1),
        "ADD PART",
        ModeUiAction::EdaBoard(EdaBoardAction::AddComponent),
    ),
    document_button(
        board_cell(1, 1),
        "PLACE",
        ModeUiAction::EdaBoard(EdaBoardAction::Place),
    ),
    document_button(
        board_cell(2, 1),
        "ADD NET",
        ModeUiAction::EdaBoard(EdaBoardAction::AddNet),
    ),
    document_button(
        board_cell(0, 2),
        "MOVE",
        ModeUiAction::EdaBoard(EdaBoardAction::Move),
    ),
    document_button(
        board_cell(1, 2),
        "ROTATE",
        ModeUiAction::EdaBoard(EdaBoardAction::Rotate),
    ),
    document_button(
        board_cell(2, 2),
        "KEEPOUT",
        ModeUiAction::EdaBoard(EdaBoardAction::Keepout),
    ),
    document_button(
        board_cell(0, 3),
        "HOLE",
        ModeUiAction::EdaBoard(EdaBoardAction::MountingHole),
    ),
    document_button(
        board_cell(1, 3),
        "ROUTE",
        ModeUiAction::EdaBoard(EdaBoardAction::Route),
    ),
    document_button(
        board_cell(2, 3),
        "BOARD DRC",
        ModeUiAction::EdaBoard(EdaBoardAction::Drc),
    ),
    authoring_button(
        board_cell(0, 4),
        "GERBER",
        AuthoringPathKind::ExportEdaGerber,
    ),
    document_button(board_cell(1, 4), "UNDO", ModeUiAction::DocumentUndo),
    document_button(board_cell(2, 4), "REDO", ModeUiAction::DocumentRedo),
];

/// The document buttons a studio's panel shows. FILES opens the list of every
/// file the studio can import, open, save or export, which also works over the
/// DAW workspace.
pub const fn document_buttons(studio: StudioId) -> &'static [DocumentButton] {
    use AuthoringPathKind as A;
    match studio {
        StudioId::Cad => CAD_DOCUMENT,
        StudioId::Eda => EDA_DOCUMENT,
        StudioId::Audio => {
            const {
                &[
                    files_button((186, 84, 44, 20)),
                    authoring_button((186, 117, 72, 16), "IMPORT WAV", A::ImportDawWav),
                    authoring_button((262, 117, 52, 16), "OPEN", A::OpenDawSong),
                ]
            }
        }
        StudioId::Media => {
            const {
                &[
                    authoring_button(HEAD_A, "IMPORT", A::ImportFootage),
                    files_button(HEAD_B),
                    authoring_button(HEAD_C, "MP4 AS", A::ExportMediaMp4),
                    authoring_button(HEAD_D, "EDL AS", A::ExportMediaEdl),
                ]
            }
        }
        StudioId::ImageTexture => {
            const {
                &[
                    authoring_button(HEAD_C, "IMPORT", A::ImportPicture),
                    files_button(HEAD_D),
                ]
            }
        }
        StudioId::Dcc => {
            const {
                &[
                    authoring_button(HEAD_A, "OPEN", A::OpenModel),
                    authoring_button(HEAD_B, "SAVE AS", A::SaveModel),
                    document_button(
                        HEAD_C,
                        "IMPORT",
                        ModeUiAction::RequestPath(PathRequestKind::ImportGlb),
                    ),
                    files_button(HEAD_D),
                ]
            }
        }
        StudioId::Geo => {
            const {
                &[
                    authoring_button(HEAD_A, "OVERLAY", A::ImportGeoOverlay),
                    document_button(HEAD_B, "SHEET", ModeUiAction::GeoPrintSetup),
                    document_button(
                        HEAD_C,
                        "IMPORT",
                        ModeUiAction::RequestPath(PathRequestKind::ImportDem),
                    ),
                    files_button(HEAD_D),
                ]
            }
        }
        StudioId::SimAnalysis => {
            const {
                &[
                    authoring_button(HEAD_C, "MSH", A::ImportMshMesh),
                    files_button(HEAD_D),
                ]
            }
        }
        StudioId::DevSelfHost => const { &[files_button(HEAD_D)] },
    }
}

/// The document button at `(x, y)`.
pub fn hit_test_document_button(
    f: ModeUiFrame,
    studio: StudioId,
    x: i32,
    y: i32,
) -> Option<ModeUiAction> {
    document_buttons(studio)
        .iter()
        .find(|button| f.rect(button.rect).contains(x, y))
        .map(|button| button.action)
}

// Geo rects
pub const GEO_CYCLE_BTN: UiRect = UiRect::new(232, 144, 78, 22);
pub const GEO_ELEV_DEC_BTN: UiRect = UiRect::new(232, 172, 36, 22);
pub const GEO_ELEV_INC_BTN: UiRect = UiRect::new(274, 172, 36, 22);
pub const GEO_APPLY_TERRAIN_BTN: UiRect = UiRect::new(32, 202, 278, 24);
pub const GEO_EXPORT_SVG_BTN: UiRect = UiRect::new(32, 230, 278, 22);
pub const GEO_BIOME_BTN: UiRect = UiRect::new(32, 256, 174, 22);
pub const GEO_PKG_GAME_BTN: UiRect = UiRect::new(210, 256, 100, 22);
pub const GEO_IMPORT_REAL_BTN: UiRect = UiRect::new(138, 172, 88, 22);

// Image rects
pub const IMG_CANVAS_RECT: UiRect = UiRect::new(32, 144, 128, 128);
pub const IMG_COLOR_BTN: UiRect = UiRect::new(204, 144, 106, 22);
pub const IMG_UNDO_BTN: UiRect = UiRect::new(170, 172, 44, 22);
pub const IMG_REDO_BTN: UiRect = UiRect::new(218, 172, 44, 22);
pub const IMG_ERASER_BTN: UiRect = UiRect::new(266, 172, 44, 22);
pub const IMG_RAD_DEC_BTN: UiRect = UiRect::new(170, 198, 32, 20);
pub const IMG_RAD_INC_BTN: UiRect = UiRect::new(206, 198, 32, 20);
pub const IMG_COMMIT_BTN: UiRect = UiRect::new(170, 224, 66, 22);
pub const IMG_EXPORT_PNG_BTN: UiRect = UiRect::new(242, 224, 68, 22);
pub const IMG_VIEW_HERO_BTN: UiRect = UiRect::new(170, 250, 76, 22);
pub const IMG_PROC_GRAPH_BTN: UiRect = UiRect::new(250, 250, 60, 22);
pub const IMG_GAME_PREVIEW_BTN: UiRect = UiRect::new(212, 275, 98, 17);
pub const IMG_NODE_SOLID_BTN: UiRect = UiRect::new(32, 294, 78, 18);
pub const IMG_NODE_UNDO_BTN: UiRect = UiRect::new(114, 294, 46, 18);
pub const IMG_NODE_REDO_BTN: UiRect = UiRect::new(164, 294, 46, 18);
pub const IMG_LAYER_MODE_BTN: UiRect = UiRect::new(272, 198, 38, 20);
pub const IMG_LAYER_ADD_BTN: UiRect = UiRect::new(32, 448, 56, 20);
pub const IMG_LAYER_PREV_BTN: UiRect = UiRect::new(92, 448, 28, 20);
pub const IMG_LAYER_NEXT_BTN: UiRect = UiRect::new(124, 448, 28, 20);
pub const IMG_LAYER_VIS_BTN: UiRect = UiRect::new(156, 448, 52, 20);
pub const IMG_PBR_CHANNEL_BTN: UiRect = UiRect::new(212, 448, 98, 20);
pub const IMG_SYNC_HABIT_BTN: UiRect = UiRect::new(32, 474, 134, 20);

// Dev rects
const DEV_BUILD_DEBUG: UiRect = UiRect::new(32, 358, 170, 22);
const DEV_DIFF: UiRect = UiRect::new(206, 358, 104, 22);
const DEV_BOOKMARK: UiRect = UiRect::new(32, 385, 136, 22);
const DEV_REOPEN: UiRect = UiRect::new(172, 385, 138, 22);
pub const DEV_GOTO_DEF: UiRect = UiRect::new(32, 336, 136, 20);
pub const DEV_RENAME: UiRect = UiRect::new(172, 336, 138, 20);
pub const DEV_DEAD_CODE: UiRect = UiRect::new(32, 412, 278, 22);
pub const DEV_CRATE_PREV_BTN: UiRect = UiRect::new(204, 142, 26, 20);
pub const DEV_CRATE_NEXT_BTN: UiRect = UiRect::new(234, 142, 26, 20);
pub const DEV_SCAN_BTN: UiRect = UiRect::new(264, 142, 46, 20);
pub const DEV_SYM_NEXT_BTN: UiRect = UiRect::new(168, 166, 38, 20);
pub const DEV_JMP_ERR_BTN: UiRect = UiRect::new(210, 166, 40, 20);
pub const DEV_FILE_PREV_BTN: UiRect = UiRect::new(254, 166, 26, 20);
pub const DEV_FILE_NEXT_BTN: UiRect = UiRect::new(284, 166, 26, 20);
pub const DEV_RUN_CHECK_BTN: UiRect = UiRect::new(32, 190, 32, 20);
pub const DEV_RUN_TEST_BTN: UiRect = UiRect::new(67, 190, 36, 20);
pub const DEV_RUN_CLIPPY_BTN: UiRect = UiRect::new(106, 190, 34, 20);
pub const DEV_EDIT_BTN: UiRect = UiRect::new(143, 190, 38, 20);
pub const DEV_SAVE_BTN: UiRect = UiRect::new(184, 190, 38, 20);
pub const DEV_LOG_BTN: UiRect = UiRect::new(225, 190, 32, 20);
pub const DEV_LINE_UP_BTN: UiRect = UiRect::new(261, 190, 22, 20);
pub const DEV_LINE_DOWN_BTN: UiRect = UiRect::new(287, 190, 23, 20);

// Audio rects
const AUDIO_OPEN_MIX: UiRect = UiRect::new(217, 312, 93, 20);
// Placed in free space on the right side of the Audio Studio header strip (22..320, 72..116)
// so it stays completely disjoint from MODE_PANEL_RECT and the bottom Audio readout line.
pub const AUDIO_DAW_V2_BTN: UiRect = UiRect::new(234, 84, 78, 20);
pub const AUDIO_PLAY_BTN: UiRect = UiRect::new(32, 142, 62, 20);
pub const AUDIO_BPM_DEC_BTN: UiRect = UiRect::new(154, 142, 24, 20);
pub const AUDIO_BPM_INC_BTN: UiRect = UiRect::new(182, 142, 24, 20);
pub const AUDIO_WAV_BTN: UiRect = UiRect::new(214, 142, 96, 20);
pub const AUDIO_SEL_TRACK_BTN: UiRect = UiRect::new(32, 241, 66, 18);
pub const AUDIO_GAIN_DEC_BTN: UiRect = UiRect::new(102, 241, 20, 18);
pub const AUDIO_GAIN_INC_BTN: UiRect = UiRect::new(125, 241, 20, 18);
pub const AUDIO_FX_BTN: UiRect = UiRect::new(190, 241, 56, 18);
pub const AUDIO_STEREO_BTN: UiRect = UiRect::new(250, 241, 60, 18);
pub const AUDIO_GRID_X0: i32 = 46;
pub const AUDIO_GRID_Y0: i32 = 168;
pub const AUDIO_PAD_W: i32 = 13;
pub const AUDIO_PAD_H: i32 = 15;
pub const AUDIO_PAD_PITCH_X: i32 = 16;
pub const AUDIO_PAD_PITCH_Y: i32 = 18;

pub const fn audio_track_mute_rect(track: usize) -> UiRect {
    UiRect::new(
        28,
        AUDIO_GRID_Y0 + track as i32 * AUDIO_PAD_PITCH_Y,
        15,
        AUDIO_PAD_H,
    )
}

// Media rects
const MEDIA_CUT_BTN: UiRect = UiRect::new(218, 308, 92, 18);
pub const MEDIA_PLAY_BTN: UiRect = UiRect::new(32, 142, 50, 22);
pub const MEDIA_CLIP_BTN: UiRect = UiRect::new(86, 142, 50, 22);
pub const MEDIA_SPLIT_BTN: UiRect = UiRect::new(140, 142, 48, 22);
pub const MEDIA_EDL_BTN: UiRect = UiRect::new(192, 142, 56, 22);
pub const MEDIA_MP4_BTN: UiRect = UiRect::new(252, 142, 58, 22);
pub const MEDIA_TRIM_DEC_BTN: UiRect = UiRect::new(138, 170, 26, 20);
pub const MEDIA_TRIM_INC_BTN: UiRect = UiRect::new(168, 170, 26, 20);
pub const MEDIA_GAIN_DEC_BTN: UiRect = UiRect::new(254, 170, 26, 20);
pub const MEDIA_GAIN_INC_BTN: UiRect = UiRect::new(284, 170, 26, 20);
pub const MEDIA_TIMELINE_RECT: UiRect = UiRect::new(32, 198, 278, 78);

// Eda rects
const EDA_CONTROLS: [(UiRect, &str, &str); 6] = [
    (UiRect::new(32, 352, 134, 24), "QUICK SAVE", "eda_save"),
    (UiRect::new(176, 352, 134, 24), "QUICK OPEN", "eda_open"),
    (
        UiRect::new(32, 396, 134, 24),
        "VCC TOP",
        "eda_route vcc top",
    ),
    (
        UiRect::new(176, 396, 134, 24),
        "VCC BOTTOM",
        "eda_route vcc bottom",
    ),
    (
        UiRect::new(32, 426, 134, 24),
        "GND TOP",
        "eda_route gnd top",
    ),
    (
        UiRect::new(176, 426, 134, 24),
        "GND BOTTOM",
        "eda_route gnd bottom",
    ),
];
pub const EDA_LAYER_BTN: UiRect = UiRect::new(32, 142, 74, 20);
pub const EDA_DRC_BTN: UiRect = UiRect::new(112, 142, 52, 20);
pub const EDA_CLEAR_BTN: UiRect = UiRect::new(170, 142, 46, 20);
pub const EDA_GERBER_BTN: UiRect = UiRect::new(222, 142, 88, 20);
pub const EDA_GRID_RECT: UiRect = UiRect::new(32, 170, 272, 130);

// SimAnalysis rects
pub const SIM_PRESET_BTN: UiRect = UiRect::new(174, 142, 52, 22);
pub const SIM_FOOTPRINT_BTN: UiRect = UiRect::new(144, 170, 82, 20);
pub const SIM_LOAD_DEC_BTN: UiRect = UiRect::new(232, 170, 36, 20);
pub const SIM_LOAD_INC_BTN: UiRect = UiRect::new(274, 170, 36, 20);
pub const SIM_STIFF_DEC_BTN: UiRect = UiRect::new(232, 196, 36, 20);
pub const SIM_STIFF_INC_BTN: UiRect = UiRect::new(274, 196, 36, 20);
pub const SIM_SOLVE_BTN: UiRect = UiRect::new(32, 224, 165, 22);
pub const SIM_CHECK_MESH_BTN: UiRect = UiRect::new(203, 224, 107, 22);

/// Inspector column (`StudioDockLayout::inspector`) at the 1280×720 reference layout. Every
/// literal mode-panel rect above was authored against it.
pub const REFERENCE_INSPECTOR: UiRect = UiRect::new(0, 52, 336, 620);

/// Places the reference mode-panel hitboxes inside the current inspector column.
///
/// Each rect edge is mapped with the same monotone floor map, so rects that are disjoint (or
/// inside the column) at the reference stay disjoint (and inside) at any column size, and the
/// map is the identity at the reference layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModeUiFrame {
    pub inspector: UiRect,
}

impl ModeUiFrame {
    pub const REFERENCE: Self = Self {
        inspector: REFERENCE_INSPECTOR,
    };

    pub fn from_layout(layout: &crate::ui_compositor::StudioDockLayout) -> Self {
        let r = layout.inspector;
        Self {
            inspector: UiRect::new(r.x, r.y, r.w, r.h),
        }
    }

    const fn map(v: i32, from0: i32, from_len: i32, to0: i32, to_len: i32) -> i32 {
        to0 + ((v - from0) as i64 * to_len as i64).div_euclid(from_len as i64) as i32
    }

    /// Where the reference rect `r` lies in this frame.
    pub const fn rect(self, r: UiRect) -> UiRect {
        let (f, t) = (REFERENCE_INSPECTOR, self.inspector);
        let x0 = Self::map(r.x, f.x, f.w, t.x, t.w);
        let x1 = Self::map(r.x + r.w, f.x, f.w, t.x, t.w);
        let y0 = Self::map(r.y, f.y, f.h, t.y, t.h);
        let y1 = Self::map(r.y + r.h, f.y, f.h, t.y, t.h);
        UiRect::new(x0, y0, x1 - x0, y1 - y0)
    }
}

fn audio_pad_rect(track: usize, step: usize) -> UiRect {
    UiRect::new(
        AUDIO_GRID_X0 + step as i32 * AUDIO_PAD_PITCH_X,
        AUDIO_GRID_Y0 + track as i32 * AUDIO_PAD_PITCH_Y,
        AUDIO_PAD_W,
        AUDIO_PAD_H,
    )
}

/// Every reference click target `hit_test_mode_ui` resolves for `studio` (the Image canvas, the
/// Media timeline and the EDA grid count as one target each).
pub fn mode_ui_hitboxes(studio: StudioId) -> Vec<UiRect> {
    let mut hitboxes = panel_hitboxes(studio);
    hitboxes.extend(document_buttons(studio).iter().map(|button| button.rect));
    hitboxes
}

fn panel_hitboxes(studio: StudioId) -> Vec<UiRect> {
    match studio {
        StudioId::Dcc => {
            let mut v: Vec<UiRect> = MODEL_CONTROLS.iter().map(|c| c.0).collect();
            v.extend([
                DCC_STAGE_SCRUB_BTN,
                DCC_STAGE_IK_BTN,
                DCC_STAGE_USD_BTN,
                DCC_STAGE_LOOKDEV_BTN,
            ]);
            v
        }
        StudioId::Cad => vec![
            CAD_CYCLE_BTN,
            CAD_FILLET_DEC_BTN,
            CAD_FILLET_INC_BTN,
            CAD_EXPORT_STEP_BTN,
            CAD_EXPORT_STL_BTN,
            CAD_EXPORT_GCODE_BTN,
            CAD_IMPORT_VIS_BTN,
            CAD_RETURN_TERRAIN_BTN,
            CAD_STUDY_BTN,
        ],
        StudioId::Geo => vec![
            GEO_CYCLE_BTN,
            GEO_ELEV_DEC_BTN,
            GEO_ELEV_INC_BTN,
            GEO_APPLY_TERRAIN_BTN,
            GEO_EXPORT_SVG_BTN,
            GEO_BIOME_BTN,
            GEO_PKG_GAME_BTN,
            GEO_IMPORT_REAL_BTN,
        ],
        StudioId::ImageTexture => vec![
            IMG_CANVAS_RECT,
            IMG_COLOR_BTN,
            IMG_UNDO_BTN,
            IMG_REDO_BTN,
            IMG_ERASER_BTN,
            IMG_RAD_DEC_BTN,
            IMG_RAD_INC_BTN,
            IMG_COMMIT_BTN,
            IMG_EXPORT_PNG_BTN,
            IMG_VIEW_HERO_BTN,
            IMG_PROC_GRAPH_BTN,
            IMG_GAME_PREVIEW_BTN,
            IMG_NODE_SOLID_BTN,
            IMG_NODE_UNDO_BTN,
            IMG_NODE_REDO_BTN,
            IMG_LAYER_MODE_BTN,
            IMG_LAYER_ADD_BTN,
            IMG_LAYER_PREV_BTN,
            IMG_LAYER_NEXT_BTN,
            IMG_LAYER_VIS_BTN,
            IMG_PBR_CHANNEL_BTN,
            IMG_SYNC_HABIT_BTN,
        ],
        StudioId::DevSelfHost => vec![
            DEV_CRATE_PREV_BTN,
            DEV_CRATE_NEXT_BTN,
            DEV_SCAN_BTN,
            DEV_SYM_NEXT_BTN,
            DEV_JMP_ERR_BTN,
            DEV_FILE_PREV_BTN,
            DEV_FILE_NEXT_BTN,
            DEV_RUN_CHECK_BTN,
            DEV_RUN_TEST_BTN,
            DEV_RUN_CLIPPY_BTN,
            DEV_EDIT_BTN,
            DEV_SAVE_BTN,
            DEV_LOG_BTN,
            DEV_LINE_UP_BTN,
            DEV_LINE_DOWN_BTN,
            DEV_BUILD_DEBUG,
            DEV_DIFF,
            DEV_BOOKMARK,
            DEV_REOPEN,
            DEV_GOTO_DEF,
            DEV_RENAME,
            DEV_DEAD_CODE,
        ],
        StudioId::Media => vec![
            MEDIA_TIMELINE_RECT,
            MEDIA_CUT_BTN,
            MEDIA_PLAY_BTN,
            MEDIA_CLIP_BTN,
            MEDIA_SPLIT_BTN,
            MEDIA_EDL_BTN,
            MEDIA_MP4_BTN,
            MEDIA_TRIM_DEC_BTN,
            MEDIA_TRIM_INC_BTN,
            MEDIA_GAIN_DEC_BTN,
            MEDIA_GAIN_INC_BTN,
        ],
        StudioId::Eda => {
            let mut v: Vec<UiRect> = EDA_CONTROLS.iter().map(|c| c.0).collect();
            v.extend([
                EDA_LAYER_BTN,
                EDA_DRC_BTN,
                EDA_CLEAR_BTN,
                EDA_GERBER_BTN,
                EDA_GRID_RECT,
            ]);
            v
        }
        StudioId::SimAnalysis => vec![
            crate::sim_notebook::REOPEN,
            crate::motor_panel::TOGGLE,
            crate::sim_suite_panel::TOGGLE_BTN,
            SIM_PRESET_BTN,
            SIM_FOOTPRINT_BTN,
            SIM_CHECK_MESH_BTN,
            SIM_LOAD_DEC_BTN,
            SIM_LOAD_INC_BTN,
            SIM_STIFF_DEC_BTN,
            SIM_STIFF_INC_BTN,
            SIM_SOLVE_BTN,
        ],
        StudioId::Audio => {
            let mut v = vec![
                AUDIO_OPEN_MIX,
                AUDIO_DAW_V2_BTN,
                AUDIO_PLAY_BTN,
                AUDIO_BPM_DEC_BTN,
                AUDIO_BPM_INC_BTN,
                AUDIO_WAV_BTN,
                AUDIO_SEL_TRACK_BTN,
                AUDIO_GAIN_DEC_BTN,
                AUDIO_GAIN_INC_BTN,
                AUDIO_FX_BTN,
                AUDIO_STEREO_BTN,
            ];
            for track in 0..4 {
                v.push(audio_track_mute_rect(track));
                v.extend((0..16).map(|step| audio_pad_rect(track, step)));
            }
            v
        }
    }
}

pub const fn has_interactive_panel(studio: StudioId) -> bool {
    matches!(
        studio,
        StudioId::Dcc
            | StudioId::Cad
            | StudioId::Geo
            | StudioId::ImageTexture
            | StudioId::DevSelfHost
            | StudioId::Audio
            | StudioId::Media
            | StudioId::Eda
            | StudioId::SimAnalysis
    )
}

pub fn hit_test_mode_ui(studio: StudioId, x: i32, y: i32, is_drag: bool) -> Option<ModeUiAction> {
    hit_test_mode_ui_in(ModeUiFrame::REFERENCE, studio, x, y, is_drag)
}

/// Hit-test the mode panel with every hitbox placed by `f` (see [`ModeUiFrame`]).
pub fn hit_test_mode_ui_in(
    f: ModeUiFrame,
    studio: StudioId,
    x: i32,
    y: i32,
    is_drag: bool,
) -> Option<ModeUiAction> {
    if !is_drag && let Some(action) = hit_test_document_button(f, studio, x, y) {
        return Some(action);
    }
    match studio {
        StudioId::Dcc if !is_drag => MODEL_CONTROLS
            .iter()
            .find_map(|(rect, _, cmd)| {
                f.rect(*rect)
                    .contains(x, y)
                    .then_some(ModeUiAction::ModelCommand(cmd))
            })
            .or_else(|| {
                if f.rect(DCC_STAGE_SCRUB_BTN).contains(x, y) {
                    Some(ModeUiAction::DccStageScrubNext)
                } else if f.rect(DCC_STAGE_IK_BTN).contains(x, y) {
                    Some(ModeUiAction::DccStageToggleFootIk)
                } else if f.rect(DCC_STAGE_USD_BTN).contains(x, y) {
                    Some(ModeUiAction::DccStageInspectUsd)
                } else if f.rect(DCC_STAGE_LOOKDEV_BTN).contains(x, y) {
                    Some(ModeUiAction::DccStageRenderLookdev)
                } else {
                    None
                }
            }),
        StudioId::Cad if !is_drag => {
            if f.rect(CAD_CYCLE_BTN).contains(x, y) {
                Some(ModeUiAction::CadCycleSolid)
            } else if f.rect(CAD_FILLET_DEC_BTN).contains(x, y) {
                Some(ModeUiAction::CadAdjustFillet(-0.004))
            } else if f.rect(CAD_FILLET_INC_BTN).contains(x, y) {
                Some(ModeUiAction::CadAdjustFillet(0.004))
            } else if f.rect(CAD_EXPORT_STEP_BTN).contains(x, y) {
                Some(ModeUiAction::CadExportStep)
            } else if f.rect(CAD_EXPORT_STL_BTN).contains(x, y) {
                Some(ModeUiAction::CadExportStl)
            } else if f.rect(CAD_EXPORT_GCODE_BTN).contains(x, y) {
                Some(ModeUiAction::CadExportGcode)
            } else if f.rect(CAD_IMPORT_VIS_BTN).contains(x, y) {
                Some(ModeUiAction::CadImportVisBuffer)
            } else if f.rect(CAD_STUDY_BTN).contains(x, y) {
                Some(ModeUiAction::StudyCommand("study_show"))
            } else if f.rect(CAD_RETURN_TERRAIN_BTN).contains(x, y) {
                Some(ModeUiAction::ReturnToTerrain)
            } else {
                None
            }
        }
        StudioId::Geo if !is_drag => {
            if f.rect(GEO_CYCLE_BTN).contains(x, y) {
                Some(ModeUiAction::GeoCyclePreset)
            } else if f.rect(GEO_ELEV_DEC_BTN).contains(x, y) {
                Some(ModeUiAction::GeoAdjustElevation(-2.0))
            } else if f.rect(GEO_ELEV_INC_BTN).contains(x, y) {
                Some(ModeUiAction::GeoAdjustElevation(2.0))
            } else if f.rect(GEO_APPLY_TERRAIN_BTN).contains(x, y) {
                Some(ModeUiAction::GeoApplyDemToTerrain)
            } else if f.rect(GEO_EXPORT_SVG_BTN).contains(x, y) {
                Some(ModeUiAction::GeoExportSvg)
            } else if f.rect(GEO_BIOME_BTN).contains(x, y) {
                Some(ModeUiAction::GeoCycleBiome)
            } else if f.rect(GEO_PKG_GAME_BTN).contains(x, y) {
                Some(ModeUiAction::GeoPackageGame)
            } else if f.rect(GEO_IMPORT_REAL_BTN).contains(x, y) {
                Some(ModeUiAction::GeoImportRealDem)
            } else {
                None
            }
        }
        StudioId::ImageTexture => {
            let canvas = f.rect(IMG_CANVAS_RECT);
            if canvas.contains(x, y) {
                // blit_rgba_2x displays each texel in a 2×2 square (at the reference size).
                // Dabs use UV × (size − 1).
                let (tw, th) = (IMG_CANVAS_RECT.w / 2, IMG_CANVAS_RECT.h / 2);
                let u = ((x - canvas.x) * tw / canvas.w) as f32 / (tw - 1) as f32;
                let v = ((y - canvas.y) * th / canvas.h) as f32 / (th - 1) as f32;
                if is_drag {
                    Some(ModeUiAction::ImagePaintDrag {
                        u: u.clamp(0.0, 1.0),
                        v: v.clamp(0.0, 1.0),
                    })
                } else {
                    Some(ModeUiAction::ImagePaintStart {
                        u: u.clamp(0.0, 1.0),
                        v: v.clamp(0.0, 1.0),
                    })
                }
            } else if is_drag {
                None
            } else if f.rect(IMG_COLOR_BTN).contains(x, y) {
                Some(ModeUiAction::ImageCycleColor)
            } else if f.rect(IMG_UNDO_BTN).contains(x, y) {
                Some(ModeUiAction::ImageUndo)
            } else if f.rect(IMG_REDO_BTN).contains(x, y) {
                Some(ModeUiAction::ImageRedo)
            } else if f.rect(IMG_ERASER_BTN).contains(x, y) {
                Some(ModeUiAction::ImageToggleEraser)
            } else if f.rect(IMG_RAD_DEC_BTN).contains(x, y) {
                Some(ModeUiAction::ImageAdjustRadius(-1.0))
            } else if f.rect(IMG_RAD_INC_BTN).contains(x, y) {
                Some(ModeUiAction::ImageAdjustRadius(1.0))
            } else if f.rect(IMG_COMMIT_BTN).contains(x, y) {
                Some(ModeUiAction::ImageCommitAssetDb)
            } else if f.rect(IMG_EXPORT_PNG_BTN).contains(x, y) {
                Some(ModeUiAction::ImageExportPng)
            } else if f.rect(IMG_VIEW_HERO_BTN).contains(x, y) {
                Some(ModeUiAction::ImageApplyToHero3d)
            } else if f.rect(IMG_GAME_PREVIEW_BTN).contains(x, y) {
                Some(ModeUiAction::ImageToggleGamePreview)
            } else if f.rect(IMG_PROC_GRAPH_BTN).contains(x, y) {
                Some(ModeUiAction::ImageApplyProcGraph)
            } else if f.rect(IMG_NODE_SOLID_BTN).contains(x, y) {
                Some(ModeUiAction::ImageCycleProcSolid)
            } else if f.rect(IMG_NODE_UNDO_BTN).contains(x, y) {
                Some(ModeUiAction::ImageProcUndo)
            } else if f.rect(IMG_NODE_REDO_BTN).contains(x, y) {
                Some(ModeUiAction::ImageProcRedo)
            } else if f.rect(IMG_LAYER_MODE_BTN).contains(x, y) {
                Some(ModeUiAction::ImageToggleLayerMode)
            } else if f.rect(IMG_LAYER_ADD_BTN).contains(x, y) {
                Some(ModeUiAction::ImageLayerAdd)
            } else if f.rect(IMG_LAYER_PREV_BTN).contains(x, y) {
                Some(ModeUiAction::ImageLayerPrev)
            } else if f.rect(IMG_LAYER_NEXT_BTN).contains(x, y) {
                Some(ModeUiAction::ImageLayerNext)
            } else if f.rect(IMG_LAYER_VIS_BTN).contains(x, y) {
                Some(ModeUiAction::ImageLayerToggleVisible)
            } else if f.rect(IMG_PBR_CHANNEL_BTN).contains(x, y) {
                Some(ModeUiAction::ImageCyclePbrChannel)
            } else if f.rect(IMG_SYNC_HABIT_BTN).contains(x, y) {
                Some(ModeUiAction::ImageSyncToHabit)
            } else {
                None
            }
        }
        StudioId::DevSelfHost if !is_drag => {
            if f.rect(DEV_CRATE_PREV_BTN).contains(x, y) {
                Some(ModeUiAction::DevPrevCrate)
            } else if f.rect(DEV_CRATE_NEXT_BTN).contains(x, y) {
                Some(ModeUiAction::DevNextCrate)
            } else if f.rect(DEV_SCAN_BTN).contains(x, y) {
                Some(ModeUiAction::DevScanWorkspace)
            } else if f.rect(DEV_SYM_NEXT_BTN).contains(x, y) {
                Some(ModeUiAction::DevJumpNextSymbol)
            } else if f.rect(DEV_JMP_ERR_BTN).contains(x, y) {
                Some(ModeUiAction::DevJumpError)
            } else if f.rect(DEV_FILE_PREV_BTN).contains(x, y) {
                Some(ModeUiAction::DevPrevFile)
            } else if f.rect(DEV_FILE_NEXT_BTN).contains(x, y) {
                Some(ModeUiAction::DevNextFile)
            } else if f.rect(DEV_RUN_CHECK_BTN).contains(x, y) {
                Some(ModeUiAction::DevRunCheck)
            } else if f.rect(DEV_RUN_TEST_BTN).contains(x, y) {
                Some(ModeUiAction::DevRunTest)
            } else if f.rect(DEV_RUN_CLIPPY_BTN).contains(x, y) {
                Some(ModeUiAction::DevRunClippy)
            } else if f.rect(DEV_EDIT_BTN).contains(x, y) {
                Some(ModeUiAction::DevToggleEdit)
            } else if f.rect(DEV_SAVE_BTN).contains(x, y) {
                Some(ModeUiAction::DevSaveFile)
            } else if f.rect(DEV_LOG_BTN).contains(x, y) {
                Some(ModeUiAction::DevToggleLog)
            } else if f.rect(DEV_LINE_UP_BTN).contains(x, y) {
                Some(ModeUiAction::DevCursorUp)
            } else if f.rect(DEV_LINE_DOWN_BTN).contains(x, y) {
                Some(ModeUiAction::DevCursorDown)
            } else if f.rect(DEV_BUILD_DEBUG).contains(x, y) {
                Some(ModeUiAction::DevBuildDebug)
            } else if f.rect(DEV_DIFF).contains(x, y) {
                Some(ModeUiAction::DevDiff)
            } else if f.rect(DEV_BOOKMARK).contains(x, y) {
                Some(ModeUiAction::DevBookmark)
            } else if f.rect(DEV_REOPEN).contains(x, y) {
                Some(ModeUiAction::DevReopen)
            } else if f.rect(DEV_GOTO_DEF).contains(x, y) {
                Some(ModeUiAction::DevGoToDefinition)
            } else if f.rect(DEV_RENAME).contains(x, y) {
                Some(ModeUiAction::DevSafeRename)
            } else if f.rect(DEV_DEAD_CODE).contains(x, y) {
                Some(ModeUiAction::DevDeadCode)
            } else {
                None
            }
        }
        StudioId::Media => {
            let timeline = f.rect(MEDIA_TIMELINE_RECT);
            if timeline.contains(x, y) {
                let norm = ((x - timeline.x) as f32 + 0.5) / timeline.w as f32;
                Some(ModeUiAction::MediaScrub(norm.clamp(0.0, 1.0)))
            } else if is_drag {
                None
            } else if f.rect(MEDIA_CUT_BTN).contains(x, y) {
                Some(ModeUiAction::MediaOpenCut)
            } else if f.rect(MEDIA_PLAY_BTN).contains(x, y) {
                Some(ModeUiAction::MediaTogglePlay)
            } else if f.rect(MEDIA_CLIP_BTN).contains(x, y) {
                Some(ModeUiAction::MediaNextClip)
            } else if f.rect(MEDIA_SPLIT_BTN).contains(x, y) {
                Some(ModeUiAction::MediaSplitClip)
            } else if f.rect(MEDIA_EDL_BTN).contains(x, y) {
                Some(ModeUiAction::MediaExportEdl)
            } else if f.rect(MEDIA_MP4_BTN).contains(x, y) {
                Some(ModeUiAction::MediaExportMp4)
            } else if f.rect(MEDIA_TRIM_DEC_BTN).contains(x, y) {
                Some(ModeUiAction::MediaTrimSelected(-0.5))
            } else if f.rect(MEDIA_TRIM_INC_BTN).contains(x, y) {
                Some(ModeUiAction::MediaTrimSelected(0.5))
            } else if f.rect(MEDIA_GAIN_DEC_BTN).contains(x, y) {
                Some(ModeUiAction::MediaAdjustGain(-2.0))
            } else if f.rect(MEDIA_GAIN_INC_BTN).contains(x, y) {
                Some(ModeUiAction::MediaAdjustGain(2.0))
            } else {
                None
            }
        }
        StudioId::Eda if !is_drag => {
            if let Some((_, _, cmd)) = EDA_CONTROLS
                .iter()
                .find(|(r, _, _)| f.rect(*r).contains(x, y))
            {
                Some(ModeUiAction::EdaProject(cmd))
            } else if f.rect(EDA_LAYER_BTN).contains(x, y) {
                Some(ModeUiAction::EdaToggleLayer)
            } else if f.rect(EDA_DRC_BTN).contains(x, y) {
                Some(ModeUiAction::EdaRunDrc)
            } else if f.rect(EDA_CLEAR_BTN).contains(x, y) {
                Some(ModeUiAction::EdaClearTraces)
            } else if f.rect(EDA_GERBER_BTN).contains(x, y) {
                Some(ModeUiAction::EdaExportGerber)
            } else if f.rect(EDA_GRID_RECT).contains(x, y) {
                let grid = f.rect(EDA_GRID_RECT);
                let gx = (((x - grid.x) * 16) / grid.w).clamp(0, 15) as usize;
                let gy = (((y - grid.y) * 10) / grid.h).clamp(0, 9) as usize;
                Some(ModeUiAction::EdaToggleCell { gx, gy })
            } else {
                None
            }
        }
        StudioId::SimAnalysis if !is_drag => {
            if f.rect(crate::sim_notebook::REOPEN).contains(x, y) {
                Some(ModeUiAction::Notebook(crate::sim_notebook::Action::Reopen))
            } else if f.rect(crate::motor_panel::TOGGLE).contains(x, y) {
                Some(ModeUiAction::Motor(crate::motor_panel::MotorAction::Toggle))
            } else if f.rect(crate::sim_suite_panel::TOGGLE_BTN).contains(x, y) {
                Some(ModeUiAction::SimSuite(
                    crate::sim_suite_panel::SimSuiteAction::Toggle,
                ))
            } else if f.rect(SIM_PRESET_BTN).contains(x, y) {
                Some(ModeUiAction::SimCyclePreset)
            } else if f.rect(SIM_FOOTPRINT_BTN).contains(x, y) {
                Some(ModeUiAction::SimToggleFootprint)
            } else if f.rect(SIM_CHECK_MESH_BTN).contains(x, y) {
                Some(ModeUiAction::SimCheckMesh)
            } else if f.rect(SIM_LOAD_DEC_BTN).contains(x, y) {
                Some(ModeUiAction::SimAdjustLoad(-4.0))
            } else if f.rect(SIM_LOAD_INC_BTN).contains(x, y) {
                Some(ModeUiAction::SimAdjustLoad(4.0))
            } else if f.rect(SIM_STIFF_DEC_BTN).contains(x, y) {
                Some(ModeUiAction::SimAdjustStiffness(-25.0))
            } else if f.rect(SIM_STIFF_INC_BTN).contains(x, y) {
                Some(ModeUiAction::SimAdjustStiffness(25.0))
            } else if f.rect(SIM_SOLVE_BTN).contains(x, y) {
                Some(ModeUiAction::SimSolveAndPublish)
            } else {
                None
            }
        }
        StudioId::Audio if !is_drag => {
            if f.rect(AUDIO_OPEN_MIX).contains(x, y) {
                Some(ModeUiAction::AudioOpenMix)
            } else if f.rect(AUDIO_DAW_V2_BTN).contains(x, y) {
                Some(ModeUiAction::AudioDaw(
                    crate::daw_workspace::DawAction::Open,
                ))
            } else if f.rect(AUDIO_PLAY_BTN).contains(x, y) {
                Some(ModeUiAction::AudioTogglePlay)
            } else if f.rect(AUDIO_BPM_DEC_BTN).contains(x, y) {
                Some(ModeUiAction::AudioAdjustBpm(-5.0))
            } else if f.rect(AUDIO_BPM_INC_BTN).contains(x, y) {
                Some(ModeUiAction::AudioAdjustBpm(5.0))
            } else if f.rect(AUDIO_WAV_BTN).contains(x, y) {
                Some(ModeUiAction::AudioPublishWav)
            } else if f.rect(AUDIO_SEL_TRACK_BTN).contains(x, y) {
                Some(ModeUiAction::AudioSelectNextTrack)
            } else if f.rect(AUDIO_GAIN_DEC_BTN).contains(x, y) {
                Some(ModeUiAction::AudioAdjustSelectedGain(-0.15))
            } else if f.rect(AUDIO_GAIN_INC_BTN).contains(x, y) {
                Some(ModeUiAction::AudioAdjustSelectedGain(0.15))
            } else if f.rect(AUDIO_FX_BTN).contains(x, y) {
                Some(ModeUiAction::AudioCycleMasterFx)
            } else if f.rect(AUDIO_STEREO_BTN).contains(x, y) {
                Some(ModeUiAction::AudioToggleStereo)
            } else {
                for track in 0..4 {
                    if f.rect(audio_track_mute_rect(track)).contains(x, y) {
                        return Some(ModeUiAction::AudioToggleMute(track));
                    }
                    for step in 0..16 {
                        if f.rect(audio_pad_rect(track, step)).contains(x, y) {
                            return Some(ModeUiAction::AudioToggleStep { track, step });
                        }
                    }
                }
                None
            }
        }
        _ => None,
    }
}

pub fn render_mode_panel(fb: &mut StudioFramebuffer, view: &ModePanelView<'_>, accent: u32) {
    let px = 12;
    let cy = 124;

    let title = match view.active_studio {
        StudioId::Dcc => "MODEL / GENERATOR AND SCULPT",
        StudioId::Cad => "CAD SOLID AND PART",
        StudioId::Geo => "GEO DEM + BSLEVEL BRIDGE",
        StudioId::ImageTexture => layers::image_panel_title(view.interactive),
        StudioId::DevSelfHost => "DEV SELF-HOST IDE (IN-PLACE EDIT)",
        StudioId::Audio => "AUDIO 16x4 STEP SEQUENCER",
        StudioId::Media => "MEDIA NLE TIMELINE + EDL",
        StudioId::Eda => "EDA 2-LAYER PCB + DRC + GERBER",
        StudioId::SimAnalysis if view.interactive.motor.visible() => "SIM / MOTOR CONTROL",
        StudioId::SimAnalysis => "SIM FEM BEAM & TRUSS SOLVER",
    };
    fb.draw_text(px + 14, cy, 1, title, accent);
    fb.fill_rounded_rect(
        MODE_PANEL_RECT.x,
        MODE_PANEL_RECT.y,
        MODE_PANEL_RECT.w,
        MODE_PANEL_RECT.h,
        6,
        rgb(27, 33, 46),
    );
    fb.stroke_rounded_rect(
        MODE_PANEL_RECT.x,
        MODE_PANEL_RECT.y,
        MODE_PANEL_RECT.w,
        MODE_PANEL_RECT.h,
        6,
        rgb(48, 58, 78),
    );

    match view.active_studio {
        StudioId::Dcc => engineering::render_dcc_panel(fb, view, accent),
        StudioId::Cad => engineering::render_cad_panel(fb, view, accent),
        StudioId::Geo => geo::render_geo_panel(fb, view, accent),
        StudioId::ImageTexture => layers::render_image_panel(fb, view, accent),
        StudioId::DevSelfHost => dev::render_dev_panel(fb, view, accent),
        StudioId::Audio => media::render_audio_panel(fb, view, accent),
        StudioId::Media => media::render_media_panel(fb, view, accent),
        StudioId::Eda => engineering::render_eda_panel(fb, view, accent),
        StudioId::SimAnalysis => engineering::render_sim_panel(fb, view, accent),
    }
    for button in document_buttons(view.active_studio) {
        draw_button(fb, button.rect, button.label, accent, false);
    }
}

pub(crate) fn draw_button(
    fb: &mut StudioFramebuffer,
    rect: UiRect,
    label: &str,
    accent: u32,
    highlighted: bool,
) {
    let bg = if highlighted {
        rgb(42, 52, 72)
    } else {
        rgb(32, 39, 54)
    };
    let border = if highlighted { accent } else { rgb(64, 76, 98) };
    fb.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 4, bg);
    fb.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, 4, border);
    let text_w = fb.measure_text_w(label, 1);
    let tx = rect.x + ((rect.w - text_w) / 2).max(4);
    let ty = rect.y + ((rect.h - 7) / 2).max(2);
    fb.draw_text(tx, ty, 1, label, rgb(240, 245, 255));
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

/// Resolves a scratch output path via `foundation::native::resolve_scratch_dir`.
pub fn resolve_scratch_file(filename: &str) -> PathBuf {
    foundation::native::resolve_scratch_dir(None).join(filename)
}

/// Locates `(forge_root, repo_root)` by walking ancestors from CWD or the running executable.
pub fn resolve_forge_and_repo_roots() -> Option<(PathBuf, PathBuf)> {
    let mut seeds = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        seeds.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        seeds.push(dir.to_path_buf());
    }

    for seed in seeds {
        let mut cur: &Path = &seed;
        for _ in 0..10 {
            let proj_forge = cur.join("projects").join("forge");
            if proj_forge.join("Cargo.toml").is_file() && proj_forge.join("core").is_dir() {
                return Some((proj_forge, cur.to_path_buf()));
            }
            if cur.join("Cargo.toml").is_file()
                && cur.join("core").is_dir()
                && cur.join("platform").is_dir()
                && cur.join("domains").is_dir()
                && cur.join("host").is_dir()
            {
                let repo_root = cur
                    .parent()
                    .and_then(|p| p.parent())
                    .filter(|p| {
                        p.join("projects")
                            .join("forge")
                            .join("Cargo.toml")
                            .is_file()
                    })
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| cur.to_path_buf());
                return Some((cur.to_path_buf(), repo_root));
            }
            let Some(parent) = cur.parent() else {
                break;
            };
            cur = parent;
        }
    }
    None
}

// Overlays drawn over any studio at the 1280x720 reference layout.
const OVERLAY_RECT: UiRect = UiRect::new(300, 104, 680, 512);
const OVERLAY_INK: u32 = rgb(237, 242, 250);
const OVERLAY_MUTED: u32 = rgb(173, 195, 221);
const OVERLAY_ACCENT: u32 = rgb(255, 188, 63);
const OVERLAY_ERROR: u32 = rgb(255, 135, 114);

/// Verb rows shown at once in the command palette.
pub const PALETTE_ROWS: usize = 14;
/// Rows shown at once in the jobs and artifacts panel.
pub const JOBS_PANEL_ROWS: usize = 10;

pub const JOBS_TAB_BTN: UiRect = UiRect::new(324, 162, 100, 24);
pub const ARTIFACTS_TAB_BTN: UiRect = UiRect::new(430, 162, 120, 24);
pub const JOBS_REFRESH_BTN: UiRect = UiRect::new(570, 162, 110, 24);
pub const JOBS_VERIFY_BTN: UiRect = UiRect::new(686, 162, 100, 24);
pub const JOBS_CANCEL_BTN: UiRect = UiRect::new(792, 162, 100, 24);
pub const JOBS_CLOSE_BTN: UiRect = UiRect::new(898, 162, 58, 24);
pub const RUN_ON_DOCUMENT_BTN: UiRect = UiRect::new(324, 440, 632, 26);

// Beside the "RUN ON THIS DOCUMENT" and "FILES" headings of the jobs panel.
const BACKGROUND_BUTTONS: &[DocumentButton] = &[
    document_button(
        (500, 419, 116, 17),
        "BACKGROUND ON",
        ModeUiAction::BackgroundJobs(true),
    ),
    document_button(
        (622, 419, 116, 17),
        "BACKGROUND OFF",
        ModeUiAction::BackgroundJobs(false),
    ),
];
const SONG_BUTTONS: &[DocumentButton] = &[
    document_button((798, 419, 76, 17), "UNDO", ModeUiAction::DocumentUndo),
    document_button((880, 419, 76, 17), "REDO", ModeUiAction::DocumentRedo),
];
const VIEWPORT_BUTTONS: &[DocumentButton] = &[
    document_button(
        (380, 468, 88, 16),
        "PATH TRACE",
        ModeUiAction::Viewport(ViewportAction::TogglePathTrace),
    ),
    authoring_button(
        (474, 468, 84, 16),
        "EXR LIGHT",
        AuthoringPathKind::ImportEnvironment,
    ),
    document_button(
        (564, 468, 104, 16),
        "DEFAULT LIGHT",
        ModeUiAction::Viewport(ViewportAction::ClearEnvironment),
    ),
    document_button(
        (674, 468, 90, 16),
        "IMAGE MAT",
        ModeUiAction::Viewport(ViewportAction::Material(ViewportMaterial::Image)),
    ),
    document_button(
        (770, 468, 92, 16),
        "LOOKDEV MAT",
        ModeUiAction::Viewport(ViewportAction::Material(ViewportMaterial::Lookdev)),
    ),
    document_button(
        (868, 468, 88, 16),
        "DEFAULT MAT",
        ModeUiAction::Viewport(ViewportAction::Material(ViewportMaterial::Default)),
    ),
];

/// Buttons the jobs panel shows over `studio` besides its files: background
/// work, the song's history over Audio and the DAW workspace, and the path
/// traced viewport where a studio shows a mesh.
pub fn jobs_panel_buttons(studio: StudioId) -> impl Iterator<Item = &'static DocumentButton> {
    let own = match studio {
        StudioId::Audio => SONG_BUTTONS,
        StudioId::Cad | StudioId::Geo | StudioId::ImageTexture | StudioId::Dcc => VIEWPORT_BUTTONS,
        _ => &[],
    };
    BACKGROUND_BUTTONS.iter().chain(own)
}

/// Opens the file list of the typed path prompt.
pub const PATH_BROWSE_BTN: UiRect = UiRect::new(830, 400, 120, 40);

/// Whether an overlay covers `(x, y)`.
pub const fn overlay_contains(x: i32, y: i32) -> bool {
    OVERLAY_RECT.contains(x, y)
}

pub const fn palette_row_rect(row: usize) -> UiRect {
    UiRect::new(320, 196 + row as i32 * 24, 640, 22)
}

pub const fn jobs_panel_row_rect(row: usize) -> UiRect {
    UiRect::new(320, 196 + row as i32 * 22, 640, 20)
}

/// Button of the `index`-th entry of [`document_path_requests`]. The entries of
/// [`document_authoring_requests`] follow on.
pub const fn path_request_btn(index: usize) -> UiRect {
    UiRect::new(
        324 + (index % 3) as i32 * 214,
        486 + (index / 3) as i32 * 25,
        204,
        22,
    )
}

/// Button of `kind` in the file list of `studio`, if it is listed there.
pub fn authoring_path_btn(studio: StudioId, kind: AuthoringPathKind) -> Option<UiRect> {
    file_requests(studio)
        .position(|listed| listed == kind)
        .map(path_request_btn)
}

fn file_requests(studio: StudioId) -> impl Iterator<Item = PathKind> {
    let project = document_path_requests(studio).iter().copied();
    let authoring = document_authoring_requests(studio).iter().copied();
    project
        .map(PathKind::Studio)
        .chain(authoring.map(PathKind::Authoring))
}

/// First visible row that keeps `selected` in view.
fn first_visible(selected: usize, total: usize, rows: usize) -> usize {
    selected
        .saturating_sub(rows / 2)
        .min(total.saturating_sub(rows))
}

/// Files the open document can be written to or read from, then the project.
pub const fn document_path_requests(studio: StudioId) -> &'static [PathRequestKind] {
    use PathRequestKind as P;
    match studio {
        StudioId::Cad => &[
            P::ExportCadStep,
            P::ExportCadStl,
            P::ExportCadGcode,
            P::ProjectSaveAs,
            P::ProjectOpen,
        ],
        StudioId::Geo => &[
            P::ExportGeoSvg,
            P::ExportPlayableLevel,
            P::ImportDem,
            P::ProjectSaveAs,
            P::ProjectOpen,
        ],
        StudioId::ImageTexture => &[
            P::ExportImagePng,
            P::ExportDccHeroGlb,
            P::ExportPlayableLevel,
            P::ProjectSaveAs,
            P::ProjectOpen,
        ],
        StudioId::Dcc => &[
            P::ExportDccHeroGlb,
            P::ExportPlayableLevel,
            P::ImportObj,
            P::ImportGlb,
            P::ProjectSaveAs,
            P::ProjectOpen,
        ],
        _ => &[P::ProjectSaveAs, P::ProjectOpen],
    }
}

/// Files of the document edited in an authoring studio.
pub const fn document_authoring_requests(studio: StudioId) -> &'static [AuthoringPathKind] {
    use AuthoringPathKind as A;
    match studio {
        StudioId::Cad => &[A::ExportCadPartStep, A::ExportCadPartDxf],
        StudioId::Audio => &[
            A::ImportDawWav,
            A::OpenDawSong,
            A::SaveDawSong,
            A::ExportDawWav,
            A::ExportDawStems,
        ],
        StudioId::Media => &[A::ImportFootage, A::ExportMediaMp4, A::ExportMediaEdl],
        StudioId::ImageTexture => &[A::ImportPicture],
        StudioId::Eda => &[A::OpenEdaBoard, A::SaveEdaBoard, A::ExportEdaGerber],
        StudioId::Dcc => &[A::OpenModel, A::SaveModel, A::ExportGamePackage],
        StudioId::Geo => &[A::ImportGeoOverlay, A::ExportGamePackage],
        StudioId::SimAnalysis => &[A::ImportMshMesh],
        StudioId::DevSelfHost => &[],
    }
}

/// As [`path_request_for`], for the buttons of the authoring studios.
pub const fn authoring_path_for(action: ModeUiAction) -> Option<AuthoringPathKind> {
    use crate::daw_workspace::DawAction;
    Some(match action {
        ModeUiAction::MediaExportMp4 => AuthoringPathKind::ExportMediaMp4,
        ModeUiAction::MediaExportEdl => AuthoringPathKind::ExportMediaEdl,
        ModeUiAction::AudioDaw(DawAction::Bounce) => AuthoringPathKind::ExportDawWav,
        ModeUiAction::AudioDaw(DawAction::ExportWavs) => AuthoringPathKind::ExportDawStems,
        _ => return None,
    })
}

/// The path prompt Shift+click opens on a button that otherwise uses the
/// scratch folder or the bundled sample.
pub const fn path_request_for(action: ModeUiAction) -> Option<PathRequestKind> {
    Some(match action {
        ModeUiAction::CadExportStep => PathRequestKind::ExportCadStep,
        ModeUiAction::CadExportStl => PathRequestKind::ExportCadStl,
        ModeUiAction::CadExportGcode => PathRequestKind::ExportCadGcode,
        ModeUiAction::GeoExportSvg => PathRequestKind::ExportGeoSvg,
        ModeUiAction::GeoImportRealDem => PathRequestKind::ImportDem,
        ModeUiAction::ImageExportPng => PathRequestKind::ExportImagePng,
        _ => return None,
    })
}

/// Index into the palette's results of the row at `(x, y)`.
pub fn hit_test_palette_row(palette: &CommandPaletteState, x: i32, y: i32) -> Option<usize> {
    if palette.argument_entry().is_some() {
        return None;
    }
    let total = palette.results().len();
    let first = first_visible(palette.selected(), total, PALETTE_ROWS);
    (0..PALETTE_ROWS)
        .find(|&row| palette_row_rect(row).contains(x, y))
        .map(|row| first + row)
        .filter(|&index| index < total)
}

/// Rows in the active tab and the index of the selected one.
pub(crate) fn jobs_panel_rows(panel: &JobsPanelState) -> (usize, Option<usize>) {
    match panel.active_tab() {
        JobsPanelTab::Jobs => (
            panel.jobs().len(),
            panel
                .selected_job_id()
                .and_then(|id| panel.jobs().iter().position(|row| row.job_id == id)),
        ),
        JobsPanelTab::Artifacts => (
            panel.artifacts().len(),
            panel
                .selected_artifact_uri()
                .and_then(|uri| panel.artifacts().iter().position(|row| row.uri == uri)),
        ),
    }
}

/// The jobs panel control at `(x, y)`.
pub fn hit_test_jobs_panel(
    panel: &JobsPanelState,
    studio: StudioId,
    x: i32,
    y: i32,
) -> Option<ModeUiAction> {
    let buttons = [
        (JOBS_TAB_BTN, JobsPanelAction::ShowJobs),
        (ARTIFACTS_TAB_BTN, JobsPanelAction::ShowArtifacts),
        (JOBS_REFRESH_BTN, JobsPanelAction::Refresh),
        (JOBS_VERIFY_BTN, JobsPanelAction::Verify),
        (JOBS_CANCEL_BTN, JobsPanelAction::Cancel),
        (JOBS_CLOSE_BTN, JobsPanelAction::Toggle),
    ];
    if let Some((_, action)) = buttons.iter().find(|(rect, _)| rect.contains(x, y)) {
        if *action == JobsPanelAction::Cancel && !panel.can_cancel_selected() {
            return None;
        }
        return Some(ModeUiAction::JobsPanel(*action));
    }
    if RUN_ON_DOCUMENT_BTN.contains(x, y) {
        return Some(ModeUiAction::RunOnDocument);
    }
    if let Some(button) = jobs_panel_buttons(studio).find(|button| button.rect.contains(x, y)) {
        return Some(button.action);
    }
    if let Some((_, kind)) = file_requests(studio)
        .enumerate()
        .find(|(index, _)| path_request_btn(*index).contains(x, y))
    {
        return Some(match kind {
            PathKind::Studio(kind) => ModeUiAction::RequestPath(kind),
            PathKind::Authoring(kind) => ModeUiAction::RequestAuthoringPath(kind),
        });
    }
    let (total, selected) = jobs_panel_rows(panel);
    let first = first_visible(selected.unwrap_or(0), total, JOBS_PANEL_ROWS);
    (0..JOBS_PANEL_ROWS)
        .find(|&row| jobs_panel_row_rect(row).contains(x, y))
        .map(|row| first + row)
        .filter(|&index| index < total)
        .map(|index| ModeUiAction::JobsPanel(JobsPanelAction::SelectRow(index)))
}
