//! Table of script verbs with their name, usage, summary, area and permission
//! scope. It covers every verb `DesktopStudioApp::run_script_text` dispatches,
//! including those it forwards to `studio_shell::exec_script` and the editors.
//! `query` is one verb; its subjects are arguments.
//!
//! [`help`] answers the `help [area|verb]` verb from this table alone.

// `lib.rs` declares this module but does not call it yet; remove once it does.
#![allow(dead_code)]

use std::collections::HashSet;

/// The part of the studio a verb belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VerbArea {
    /// Workspace shell commands and queries.
    Shell,
    /// Project files.
    Project,
    /// Studio sessions and recovery.
    Session,
    /// Level editing and packaging.
    Level,
    /// CAD study panel.
    Study,
    /// The open CAD part.
    Cad,
    /// PCB editor and board documents.
    Eda,
    /// Editable building model.
    Model,
    /// DAW workspace.
    Daw,
    /// Asset generation.
    AssetGen,
    /// Image material graph.
    MaterialGraph,
    /// Scalar math graph.
    MathGraph,
    /// Pictures imported into the layered image.
    Image,
    /// Media footage and delivery.
    Media,
    /// IW5 studio bridges.
    Iw5Bridge,
    /// IW6 studio bridges.
    Iw6Bridge,
    /// IW7 studio bridges.
    Iw7Bridge,
    /// IW8 studio bridges.
    Iw8Bridge,
    /// `workflow_*` verbs of IW5 to IW8.
    Workflow,
    /// Bridges run on the open live documents.
    Live,
    /// The 3D viewport: its mesh, path tracing, lighting and materials.
    Viewport,
}

impl VerbArea {
    pub const ALL: &'static [Self] = &[
        Self::Shell,
        Self::Project,
        Self::Session,
        Self::Level,
        Self::Study,
        Self::Cad,
        Self::Eda,
        Self::Model,
        Self::Daw,
        Self::AssetGen,
        Self::MaterialGraph,
        Self::MathGraph,
        Self::Image,
        Self::Media,
        Self::Iw5Bridge,
        Self::Iw6Bridge,
        Self::Iw7Bridge,
        Self::Iw8Bridge,
        Self::Workflow,
        Self::Live,
        Self::Viewport,
    ];

    /// The name `help` lists and accepts. No verb has the same name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Shell => "shell",
            Self::Project => "project",
            Self::Session => "session",
            Self::Level => "level",
            Self::Study => "study",
            Self::Cad => "cad",
            Self::Eda => "eda",
            Self::Model => "model",
            Self::Daw => "daw",
            Self::AssetGen => "asset_gen",
            Self::MaterialGraph => "material_graph",
            Self::MathGraph => "math_graph",
            Self::Image => "image",
            Self::Media => "media",
            Self::Iw5Bridge => "iw5",
            Self::Iw6Bridge => "iw6",
            Self::Iw7Bridge => "iw7",
            Self::Iw8Bridge => "iw8",
            Self::Workflow => "workflow",
            Self::Live => "live",
            Self::Viewport => "viewport",
        }
    }
}

/// The most consequential effect a verb can have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PermissionScope {
    /// Changes nothing.
    ReadOnly,
    /// Changes only what is shown, selected or held for the session.
    ViewState,
    /// Creates, replaces or edits documents and assets in memory.
    MutateDocument,
    /// Writes files.
    WriteOutput,
    /// Reaches outside the studio: network providers, audio devices or plugins.
    External,
    /// Runs other verbs from a manifest, so it can do anything they can.
    RunWorkflow,
}

impl PermissionScope {
    /// The scope as `help` shows it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::ViewState => "view_state",
            Self::MutateDocument => "mutate_document",
            Self::WriteOutput => "write_output",
            Self::External => "external",
            Self::RunWorkflow => "run_workflow",
        }
    }
}

/// One script verb.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerbSpec {
    /// Canonical verb name.
    pub name: &'static str,
    /// Other names dispatched to the same verb.
    pub aliases: &'static [&'static str],
    /// The canonical name followed by its arguments.
    pub usage: &'static str,
    pub summary: &'static str,
    pub area: VerbArea,
    pub permission_scope: PermissionScope,
}

const fn verb(
    name: &'static str,
    usage: &'static str,
    summary: &'static str,
    area: VerbArea,
    permission_scope: PermissionScope,
) -> VerbSpec {
    VerbSpec {
        name,
        aliases: &[],
        usage,
        summary,
        area,
        permission_scope,
    }
}

const fn aliased(spec: VerbSpec, aliases: &'static [&'static str]) -> VerbSpec {
    VerbSpec { aliases, ..spec }
}

use PermissionScope::{External, MutateDocument, ReadOnly, RunWorkflow, ViewState, WriteOutput};

/// Every script verb, grouped by area.
pub const VERBS: &[VerbSpec] = &[
    verb(
        "query",
        "query <subject> [arg]",
        "Report a value from the shell or an editor",
        VerbArea::Shell,
        ReadOnly,
    ),
    verb(
        "help",
        "help [area|verb]",
        "List the areas, the verbs of one area, or describe one verb",
        VerbArea::Shell,
        ReadOnly,
    ),
    verb(
        "switch_mode",
        "switch_mode <mode>",
        "Switch the workspace mode",
        VerbArea::Shell,
        ViewState,
    ),
    verb(
        "set_theme",
        "set_theme <theme>",
        "Change the interface theme",
        VerbArea::Shell,
        ViewState,
    ),
    verb(
        "rebind_key",
        "rebind_key <key> <action>",
        "Bind a key to an action",
        VerbArea::Shell,
        ViewState,
    ),
    verb(
        "focus_asset",
        "focus_asset <uri> <x> <y> <z>",
        "Select an asset and point the camera at it",
        VerbArea::Shell,
        ViewState,
    ),
    verb(
        "create_asset",
        "create_asset <uri> <kind> <payload...>",
        "Create or replace an asset",
        VerbArea::Shell,
        MutateDocument,
    ),
    verb(
        "publish_cad",
        "publish_cad <part_id> <lx> <ly> <lz> <steel|aluminum>",
        "Publish a box part to the live document",
        VerbArea::Shell,
        MutateDocument,
    ),
    verb(
        "attach_fem",
        "attach_fem <part_id> <von_mises_pa> <sf> <disp_m> <freq_hz>",
        "Attach a FEM result to a part",
        VerbArea::Shell,
        MutateDocument,
    ),
    verb(
        "run_studio",
        "run_studio <studio>",
        "Run a studio's preset action",
        VerbArea::Shell,
        MutateDocument,
    ),
    verb(
        "set_audio_fx",
        "set_audio_fx <clean|warm|lowpass>",
        "Choose the master audio effect",
        VerbArea::Shell,
        MutateDocument,
    ),
    verb(
        "build_level",
        "build_level <brief...>",
        "Build a level from a text brief",
        VerbArea::Shell,
        MutateDocument,
    ),
    verb(
        "background_jobs",
        "background_jobs <on|off>",
        "Run mesh imports, MP4 exports, game packages and beam solves in the background",
        VerbArea::Shell,
        ViewState,
    ),
    verb(
        "background_cancel",
        "background_cancel <mesh|mp4|package|fem>",
        "Cancel a background import, export or solve",
        VerbArea::Shell,
        ViewState,
    ),
    verb(
        "project_new",
        "project_new",
        "Start an untitled project",
        VerbArea::Project,
        MutateDocument,
    ),
    verb(
        "project_open",
        "project_open <path>",
        "Open a project file",
        VerbArea::Project,
        MutateDocument,
    ),
    verb(
        "project_save",
        "project_save",
        "Save the current project",
        VerbArea::Project,
        WriteOutput,
    ),
    verb(
        "project_save_as",
        "project_save_as <path>",
        "Save the project under a new path",
        VerbArea::Project,
        WriteOutput,
    ),
    verb(
        "save_workspace",
        "save_workspace",
        "Save the current project (Ctrl+S action)",
        VerbArea::Project,
        WriteOutput,
    ),
    verb(
        "load_session",
        "load_session <path>",
        "Load a saved studio session",
        VerbArea::Session,
        MutateDocument,
    ),
    verb(
        "save_session",
        "save_session <path>",
        "Save the studio session",
        VerbArea::Session,
        WriteOutput,
    ),
    verb(
        "checkpoint_session",
        "checkpoint_session <path>",
        "Write a recovery copy of the session",
        VerbArea::Session,
        WriteOutput,
    ),
    verb(
        "set_biome",
        "set_biome <alpine|forest|volcanic>",
        "Set the level biome",
        VerbArea::Level,
        MutateDocument,
    ),
    verb(
        "set_nodegraph",
        "set_nodegraph <blend> <solid>",
        "Set the procedural material parameters",
        VerbArea::Level,
        MutateDocument,
    ),
    verb(
        "package_game",
        "package_game <dir>",
        "Export a portable game package",
        VerbArea::Level,
        WriteOutput,
    ),
    verb(
        "study_show",
        "study_show",
        "Show the CAD study panel",
        VerbArea::Study,
        ViewState,
    ),
    verb(
        "study_hide",
        "study_hide",
        "Return to the CAD tools",
        VerbArea::Study,
        ViewState,
    ),
    verb(
        "study_new",
        "study_new",
        "Start a new rail study",
        VerbArea::Study,
        MutateDocument,
    ),
    verb(
        "study_open",
        "study_open [path]",
        "Open a study file",
        VerbArea::Study,
        MutateDocument,
    ),
    verb(
        "study_save",
        "study_save [path]",
        "Save the study to a new file",
        VerbArea::Study,
        WriteOutput,
    ),
    verb(
        "study_edit",
        "study_edit <x_mm> <y_mm> <z_mm> <load_kn> <cantilever|pin-roller> <aluminum|steel>",
        "Replace the study's dimensions, load, support and material",
        VerbArea::Study,
        MutateDocument,
    ),
    verb(
        "study_length",
        "study_length <delta_mm>",
        "Change the rail length",
        VerbArea::Study,
        MutateDocument,
    ),
    verb(
        "study_depth",
        "study_depth <delta_mm>",
        "Change the rail depth",
        VerbArea::Study,
        MutateDocument,
    ),
    verb(
        "study_height",
        "study_height <delta_mm>",
        "Change the rail height",
        VerbArea::Study,
        MutateDocument,
    ),
    verb(
        "study_load",
        "study_load <delta_kn>",
        "Change the applied load",
        VerbArea::Study,
        MutateDocument,
    ),
    verb(
        "study_support",
        "study_support",
        "Toggle cantilever or pin-roller support",
        VerbArea::Study,
        MutateDocument,
    ),
    verb(
        "study_material",
        "study_material",
        "Toggle steel or aluminum",
        VerbArea::Study,
        MutateDocument,
    ),
    verb(
        "study_play",
        "study_play",
        "Play or pause the study level",
        VerbArea::Study,
        ViewState,
    ),
    verb(
        "study_step",
        "study_step <ticks>",
        "Advance the study level",
        VerbArea::Study,
        ViewState,
    ),
    verb(
        "study_walk",
        "study_walk <ticks>",
        "Advance the study level while walking forward",
        VerbArea::Study,
        ViewState,
    ),
    verb(
        "study_reset",
        "study_reset",
        "Reset the study level",
        VerbArea::Study,
        ViewState,
    ),
    verb(
        "study_cam",
        "study_cam [x_mm y_mm]",
        "Simulate machining the study part",
        VerbArea::Study,
        ViewState,
    ),
    verb(
        "study_cam_hide",
        "study_cam_hide",
        "Return from CAM to the playable level",
        VerbArea::Study,
        ViewState,
    ),
    verb(
        "study_cam_export",
        "study_cam_export [dir]",
        "Export the CAM simulation files",
        VerbArea::Study,
        WriteOutput,
    ),
    verb(
        "study_cam_verify",
        "study_cam_verify <dir>",
        "Check exported CAM files against the study",
        VerbArea::Study,
        ReadOnly,
    ),
    verb(
        "study_link",
        "study_link <path>",
        "Open a live-linked profile",
        VerbArea::Study,
        MutateDocument,
    ),
    verb(
        "study_link_reload",
        "study_link_reload",
        "Reload the linked profile",
        VerbArea::Study,
        MutateDocument,
    ),
    verb(
        "study_link_query",
        "study_link_query",
        "Report the live link state",
        VerbArea::Study,
        ReadOnly,
    ),
    verb(
        "study_link_close",
        "study_link_close",
        "Close the live link",
        VerbArea::Study,
        ViewState,
    ),
    verb(
        "cad_new",
        "cad_new <flanged_bracket_brep|boss_flanged_plate|occt_filleted_bracket|occt_flanged_plate|occt_chamfered_block>",
        "Open a new CAD part sized by the CAD panel",
        VerbArea::Cad,
        MutateDocument,
    ),
    verb(
        "cad_dimensions",
        "cad_dimensions",
        "List the named dimensions of the open part in millimetres",
        VerbArea::Cad,
        ReadOnly,
    ),
    verb(
        "cad_edit",
        "cad_edit <dimension> <value_mm>",
        "Set a named dimension of the open part",
        VerbArea::Cad,
        MutateDocument,
    ),
    verb(
        "cad_undo",
        "cad_undo",
        "Undo the last edit of the open part",
        VerbArea::Cad,
        MutateDocument,
    ),
    verb(
        "cad_redo",
        "cad_redo",
        "Redo the last undone edit of the open part",
        VerbArea::Cad,
        MutateDocument,
    ),
    verb(
        "cad_close",
        "cad_close",
        "Close the open part, dropping unsaved edits",
        VerbArea::Cad,
        MutateDocument,
    ),
    verb(
        "eda_route",
        "eda_route <vcc|gnd> <top|bottom>",
        "Route a net on one copper layer",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_layer",
        "eda_layer <top|bottom>",
        "Choose the editing layer",
        VerbArea::Eda,
        ViewState,
    ),
    verb(
        "eda_toggle",
        "eda_toggle <x> <y>",
        "Toggle one copper cell",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_clear",
        "eda_clear",
        "Clear all copper traces",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_drc",
        "eda_drc",
        "Run the board design-rule check",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_save",
        "eda_save [path]",
        "Save the board to a new file",
        VerbArea::Eda,
        WriteOutput,
    ),
    verb(
        "eda_open",
        "eda_open [path]",
        "Open a board file",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_export",
        "eda_export [dir]",
        "Export the board review bundle",
        VerbArea::Eda,
        WriteOutput,
    ),
    verb(
        "eda_verify",
        "eda_verify <dir>",
        "Check a review bundle against the board",
        VerbArea::Eda,
        ReadOnly,
    ),
    verb(
        "eda_doc_new_reference",
        "eda_doc_new_reference",
        "Create the reference board document",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_new",
        "eda_doc_new <name> <width_mm> <height_mm>",
        "Create an empty board document",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_add_comp",
        "eda_doc_add_comp <refdes> <footprint> <value> <pin[:direction]>...",
        "Add a component; directions are in, out, bidir, pwr_in, pwr_out and passive",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_add_net",
        "eda_doc_add_net <net> <pin_ref> <pin_ref>...",
        "Add a net joining pins written as refdes.pin",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_connect_pin",
        "eda_doc_connect_pin <net> <pin_ref>",
        "Join one more pin, written as refdes.pin, to a net",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_place",
        "eda_doc_place <refdes> <x_mm> <y_mm> <rotation_deg> <top|bottom>",
        "Place a component on the board",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_move",
        "eda_doc_move <refdes> <x_mm> <y_mm>",
        "Move a placed component to a position",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_translate",
        "eda_doc_translate <refdes> <dx_mm> <dy_mm>",
        "Move a placed component by an offset",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_rotate",
        "eda_doc_rotate <refdes> <rotation_deg>",
        "Turn a placed component to an angle",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_rotate_by",
        "eda_doc_rotate_by <refdes> <delta_deg>",
        "Turn a placed component by an angle",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_keepout",
        "eda_doc_keepout <min_x> <min_y> <max_x> <max_y> [top|bottom|all]",
        "Add a keepout rectangle in millimetres",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_mounting_hole",
        "eda_doc_mounting_hole <x_mm> <y_mm> <drill_mm>",
        "Add a mounting hole",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_erc",
        "eda_doc_erc",
        "Run the electrical-rule check",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_route",
        "eda_doc_route",
        "Autoroute the board document",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_drc",
        "eda_doc_drc",
        "Run the design-rule check on the board document",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_clear",
        "eda_doc_clear",
        "Clear the board document's routing",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_save",
        "eda_doc_save <path>",
        "Save the board document to a new file",
        VerbArea::Eda,
        WriteOutput,
    ),
    verb(
        "eda_doc_open",
        "eda_doc_open <path>",
        "Open a board document",
        VerbArea::Eda,
        MutateDocument,
    ),
    verb(
        "eda_doc_export",
        "eda_doc_export <dir>",
        "Export the fabrication bundle",
        VerbArea::Eda,
        WriteOutput,
    ),
    verb(
        "eda_doc_verify",
        "eda_doc_verify <dir>",
        "Verify a fabrication bundle",
        VerbArea::Eda,
        ReadOnly,
    ),
    verb(
        "model_new",
        "model_new",
        "Create a building model",
        VerbArea::Model,
        MutateDocument,
    ),
    verb(
        "model_open",
        "model_open [path]",
        "Open a model file",
        VerbArea::Model,
        MutateDocument,
    ),
    verb(
        "model_save",
        "model_save [path]",
        "Save the model",
        VerbArea::Model,
        WriteOutput,
    ),
    verb(
        "model_show",
        "model_show",
        "Show the current model",
        VerbArea::Model,
        ViewState,
    ),
    verb(
        "model_hide",
        "model_hide",
        "Hide the model and restore the terrain",
        VerbArea::Model,
        ViewState,
    ),
    verb(
        "model_set",
        "model_set <width|floors> <value>",
        "Set a building parameter",
        VerbArea::Model,
        MutateDocument,
    ),
    verb(
        "model_subdivide",
        "model_subdivide <levels>",
        "Subdivide the model mesh",
        VerbArea::Model,
        MutateDocument,
    ),
    verb(
        "model_dab",
        "model_dab <x> <y> <z> <radius> <strength> <pressure>",
        "Apply one sculpt dab",
        VerbArea::Model,
        MutateDocument,
    ),
    verb(
        "model_undo",
        "model_undo",
        "Undo the last model edit",
        VerbArea::Model,
        MutateDocument,
    ),
    verb(
        "model_redo",
        "model_redo",
        "Redo the last undone model edit",
        VerbArea::Model,
        MutateDocument,
    ),
    verb(
        "daw_open",
        "daw_open",
        "Open the DAW workspace",
        VerbArea::Daw,
        ViewState,
    ),
    verb(
        "daw_close",
        "daw_close",
        "Close the DAW workspace",
        VerbArea::Daw,
        ViewState,
    ),
    verb(
        "daw_add_take",
        "daw_add_take",
        "Add a demo audio take",
        VerbArea::Daw,
        MutateDocument,
    ),
    verb(
        "daw_add_midi",
        "daw_add_midi",
        "Add a MIDI clip",
        VerbArea::Daw,
        MutateDocument,
    ),
    verb(
        "daw_import",
        "daw_import <path>",
        "Import a WAV file at the song start, converted to 48 kHz",
        VerbArea::Daw,
        MutateDocument,
    ),
    verb(
        "daw_record",
        "daw_record",
        "Start recording from the default input, or stop and keep the take",
        VerbArea::Daw,
        External,
    ),
    verb(
        "daw_track_gain",
        "daw_track_gain <track> <gain>",
        "Set a track's linear gain",
        VerbArea::Daw,
        MutateDocument,
    ),
    verb(
        "daw_track_mute",
        "daw_track_mute <track> <on|off>",
        "Mute or unmute a track",
        VerbArea::Daw,
        MutateDocument,
    ),
    verb(
        "daw_scan_plugins",
        "daw_scan_plugins",
        "Discover installed CLAP plugins",
        VerbArea::Daw,
        External,
    ),
    verb(
        "daw_bounce",
        "daw_bounce",
        "Bounce the song and publish the master asset",
        VerbArea::Daw,
        MutateDocument,
    ),
    verb(
        "daw_export",
        "daw_export <dir>",
        "Bounce the song and write its master and stem WAVs",
        VerbArea::Daw,
        WriteOutput,
    ),
    verb(
        "daw_play_offline",
        "daw_play_offline",
        "Render playback without an audio device",
        VerbArea::Daw,
        ViewState,
    ),
    verb(
        "daw_play_live",
        "daw_play_live",
        "Play through the audio device",
        VerbArea::Daw,
        External,
    ),
    verb(
        "daw_save",
        "daw_save <path>",
        "Save the DAW song file",
        VerbArea::Daw,
        WriteOutput,
    ),
    verb(
        "daw_load",
        "daw_load <path>",
        "Load a DAW song file",
        VerbArea::Daw,
        MutateDocument,
    ),
    verb(
        "daw_undo",
        "daw_undo",
        "Undo the last take, clip or strip edit of the song",
        VerbArea::Daw,
        MutateDocument,
    ),
    verb(
        "daw_redo",
        "daw_redo",
        "Redo the last undone edit of the song",
        VerbArea::Daw,
        MutateDocument,
    ),
    verb(
        "asset_gen_config",
        "asset_gen_config <path>",
        "Load generation providers from a config file",
        VerbArea::AssetGen,
        MutateDocument,
    ),
    verb(
        "asset_gen_profiles_load",
        "asset_gen_profiles_load [path]",
        "Load provider profiles",
        VerbArea::AssetGen,
        MutateDocument,
    ),
    verb(
        "asset_gen_profiles_save",
        "asset_gen_profiles_save [path]",
        "Save provider profiles",
        VerbArea::AssetGen,
        WriteOutput,
    ),
    verb(
        "asset_gen_provider",
        "asset_gen_provider <id>",
        "Select the active provider",
        VerbArea::AssetGen,
        MutateDocument,
    ),
    verb(
        "asset_gen_generate",
        "asset_gen_generate <width> <height> <seed> <prompt...>",
        "Submit an image generation job",
        VerbArea::AssetGen,
        External,
    ),
    verb(
        "asset_gen_to_3d",
        "asset_gen_to_3d <job> [glb|obj]",
        "Submit an image-to-3D job",
        VerbArea::AssetGen,
        External,
    ),
    verb(
        "asset_gen_poll",
        "asset_gen_poll",
        "Poll generation jobs",
        VerbArea::AssetGen,
        External,
    ),
    verb(
        "asset_gen_import",
        "asset_gen_import <job> <index> <target>",
        "Import a generated artifact",
        VerbArea::AssetGen,
        MutateDocument,
    ),
    verb(
        "asset_gen_import_saved",
        "asset_gen_import_saved <root> <result> <index> <target>",
        "Import an artifact from a saved result",
        VerbArea::AssetGen,
        MutateDocument,
    ),
    verb(
        "asset_gen_apply_material",
        "asset_gen_apply_material <uri> [slot]",
        "Apply a generated texture to the material",
        VerbArea::AssetGen,
        MutateDocument,
    ),
    verb(
        "asset_gen_apply_scene",
        "asset_gen_apply_scene <uri>",
        "Place a generated mesh in the scene",
        VerbArea::AssetGen,
        MutateDocument,
    ),
    verb(
        "graph_library_dir",
        "graph_library_dir <dir>",
        "Set the material library folder",
        VerbArea::MaterialGraph,
        ViewState,
    ),
    verb(
        "graph_new",
        "graph_new [kind=math]",
        "Start a material graph draft, or a math graph",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_kinds",
        "graph_kinds",
        "List the registered graph kinds",
        VerbArea::MaterialGraph,
        ReadOnly,
    ),
    verb(
        "graph_add",
        "graph_add <type> <x> <y> [params...]",
        "Add a node to the draft",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_remove",
        "graph_remove <node>",
        "Remove a node from the draft",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_connect",
        "graph_connect <from> [from_port] <to> <to_port>",
        "Connect two nodes",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_rewire",
        "graph_rewire <from> [from_port] <to> <to_port>",
        "Replace the connection into a port",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_disconnect",
        "graph_disconnect <to> <port>",
        "Disconnect a draft input port",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_set",
        "graph_set <node> <value|factor|level> <number>",
        "Set a node parameter",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_ports",
        "graph_ports <node>",
        "List a node's ports",
        VerbArea::MaterialGraph,
        ReadOnly,
    ),
    verb(
        "graph_assign",
        "graph_assign <output_node> <solid_node>",
        "Assign the draft as the live material",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_abort",
        "graph_abort [kind=math]",
        "Discard the Image draft, or only the open Math graph with kind=math",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_undo",
        "graph_undo",
        "Undo the last graph edit",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_redo",
        "graph_redo",
        "Redo the last undone graph edit",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_list",
        "graph_list",
        "List saved material graphs",
        VerbArea::MaterialGraph,
        ReadOnly,
    ),
    verb(
        "graph_load",
        "graph_load <name>",
        "Load a saved graph as the draft",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_save",
        "graph_save <name>",
        "Save the graph to the library",
        VerbArea::MaterialGraph,
        WriteOutput,
    ),
    verb(
        "graph_reload",
        "graph_reload",
        "Reload linked material groups",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_group_list",
        "graph_group_list",
        "List saved node groups",
        VerbArea::MaterialGraph,
        ReadOnly,
    ),
    verb(
        "graph_group_load",
        "graph_group_load <name>",
        "Load a node group as the draft",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_group_save",
        "graph_group_save <name> [node...]",
        "Save nodes as a group",
        VerbArea::MaterialGraph,
        WriteOutput,
    ),
    verb(
        "graph_group_insert",
        "graph_group_insert <name> [x y]",
        "Insert a linked group",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_group_unlink",
        "graph_group_unlink <node>",
        "Replace a linked group with its nodes",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_slot_save_linked",
        "graph_slot_save_linked <slot> [node...]",
        "Save nodes to a linked material slot",
        VerbArea::MaterialGraph,
        WriteOutput,
    ),
    verb(
        "graph_slot_insert_linked",
        "graph_slot_insert_linked <slot> [x y]",
        "Insert a linked material slot",
        VerbArea::MaterialGraph,
        MutateDocument,
    ),
    verb(
        "graph_linked_scan",
        "graph_linked_scan",
        "Record the linked instances",
        VerbArea::MaterialGraph,
        ViewState,
    ),
    verb(
        "graph_linked_stale",
        "graph_linked_stale",
        "Report stale linked instances",
        VerbArea::MaterialGraph,
        ReadOnly,
    ),
    verb(
        "math_graph_new",
        "math_graph_new",
        "Start a math graph",
        VerbArea::MathGraph,
        MutateDocument,
    ),
    verb(
        "math_graph_open",
        "math_graph_open",
        "Open the project's math graph",
        VerbArea::MathGraph,
        MutateDocument,
    ),
    verb(
        "math_graph_close",
        "math_graph_close",
        "Close the math graph",
        VerbArea::MathGraph,
        ViewState,
    ),
    verb(
        "math_graph_add",
        "math_graph_add <kind> [number...]",
        "Add a math node",
        VerbArea::MathGraph,
        MutateDocument,
    ),
    verb(
        "math_graph_connect",
        "math_graph_connect <from> <to> <port>",
        "Connect two math nodes",
        VerbArea::MathGraph,
        MutateDocument,
    ),
    verb(
        "math_graph_set",
        "math_graph_set <node> <param> <number>",
        "Set a math node parameter",
        VerbArea::MathGraph,
        MutateDocument,
    ),
    verb(
        "math_graph_export",
        "math_graph_export <name> <node>",
        "Name a node as a graph output",
        VerbArea::MathGraph,
        MutateDocument,
    ),
    verb(
        "math_graph_eval",
        "math_graph_eval",
        "Evaluate the math graph",
        VerbArea::MathGraph,
        ReadOnly,
    ),
    verb(
        "math_graph_save",
        "math_graph_save",
        "Store the math graph in the project",
        VerbArea::MathGraph,
        MutateDocument,
    ),
    verb(
        "image_import",
        "image_import <path>",
        "Import a PNG, JPEG or OpenEXR picture as a new layer",
        VerbArea::Image,
        MutateDocument,
    ),
    verb(
        "image_import_undo",
        "image_import_undo",
        "Remove the last imported picture",
        VerbArea::Image,
        MutateDocument,
    ),
    verb(
        "media_footage",
        "media_footage",
        "List the media clips and the files they play",
        VerbArea::Media,
        ReadOnly,
    ),
    verb(
        "media_bind",
        "media_bind <clip_id> <path>",
        "Play a video or audio file in a media clip",
        VerbArea::Media,
        MutateDocument,
    ),
    verb(
        "media_unbind",
        "media_unbind <clip_id>",
        "Return a media clip to its generated content",
        VerbArea::Media,
        MutateDocument,
    ),
    verb(
        "media_deliver",
        "media_deliver <out.mp4|out.mov> [start_frame end_frame]",
        "Render the media timeline to a delivery file",
        VerbArea::Media,
        WriteOutput,
    ),
    verb(
        "cad_sketch_cam",
        "cad_sketch_cam <name> <w_mm> <h_mm> <t_mm>",
        "Run the sketch-to-CAM pipeline",
        VerbArea::Iw5Bridge,
        MutateDocument,
    ),
    verb(
        "dcc_character_bundle",
        "dcc_character_bundle <name> [frames]",
        "Build a rigged character bundle",
        VerbArea::Iw5Bridge,
        MutateDocument,
    ),
    verb(
        "sim_field_study",
        "sim_field_study <name> <cfd|thermal>",
        "Run a field simulation study",
        VerbArea::Iw5Bridge,
        MutateDocument,
    ),
    verb(
        "physics_sandbox",
        "physics_sandbox <name> [steps]",
        "Run a coupled physics sandbox",
        VerbArea::Iw5Bridge,
        MutateDocument,
    ),
    verb(
        "lookdev_turntable",
        "lookdev_turntable <name> [angles]",
        "Render a lookdev turntable",
        VerbArea::Iw5Bridge,
        MutateDocument,
    ),
    verb(
        "dev_intel_snapshot",
        "dev_intel_snapshot <name> [symbol...]",
        "Snapshot project code and bridge timings",
        VerbArea::Iw5Bridge,
        MutateDocument,
    ),
    verb(
        "media_mograph",
        "media_mograph <name> <title...>",
        "Render a motion-graphics title sequence",
        VerbArea::Iw5Bridge,
        MutateDocument,
    ),
    verb(
        "audio_game_cues",
        "audio_game_cues <name> [target_lufs]",
        "Build game audio cues",
        VerbArea::Iw6Bridge,
        WriteOutput,
    ),
    verb(
        "geo_terrain",
        "geo_terrain <name> [cells]",
        "Build game terrain from geo data",
        VerbArea::Iw6Bridge,
        WriteOutput,
    ),
    verb(
        "eda_thermal",
        "eda_thermal <name> [u1_power_w]",
        "Run the board-to-CAD thermal study",
        VerbArea::Iw6Bridge,
        WriteOutput,
    ),
    verb(
        "dcc_game_bundle",
        "dcc_game_bundle <name> [ticks]",
        "Build a game bundle from a character",
        VerbArea::Iw6Bridge,
        WriteOutput,
    ),
    verb(
        "texture_pbr_bake",
        "texture_pbr_bake <name> [size]",
        "Bake a PBR texture set",
        VerbArea::Iw6Bridge,
        WriteOutput,
    ),
    verb(
        "cad_assembly_bom",
        "cad_assembly_bom <name> [shaft_length_mm]",
        "Build a CAD assembly and its bill of materials",
        VerbArea::Iw6Bridge,
        WriteOutput,
    ),
    verb(
        "sim_control_study",
        "sim_control_study <name> <kp> <ki> <kd>",
        "Run a PID control study",
        VerbArea::Iw6Bridge,
        WriteOutput,
    ),
    verb(
        "dev_asset_lineage",
        "dev_asset_lineage <name>",
        "Report asset lineage",
        VerbArea::Iw6Bridge,
        WriteOutput,
    ),
    verb(
        "dev_asset_bundle_export",
        "dev_asset_bundle_export <bundle_id> [artifact...]",
        "Export a portable asset bundle",
        VerbArea::Iw6Bridge,
        WriteOutput,
    ),
    verb(
        "dev_asset_bundle_import",
        "dev_asset_bundle_import <bundle_id>",
        "Verify and import an asset bundle",
        VerbArea::Iw6Bridge,
        WriteOutput,
    ),
    verb(
        "media_nle_delivery",
        "media_nle_delivery <name> [target_lufs]",
        "Produce an edited media delivery",
        VerbArea::Iw7Bridge,
        WriteOutput,
    ),
    verb(
        "cad_fem_study",
        "cad_fem_study <name> [tip_force_n]",
        "Run a CAD-to-FEM study",
        VerbArea::Iw7Bridge,
        WriteOutput,
    ),
    verb(
        "dcc_lod_chain",
        "dcc_lod_chain <name> [subdivision_level]",
        "Build a level-of-detail chain",
        VerbArea::Iw7Bridge,
        WriteOutput,
    ),
    verb(
        "sim_matrix_sweep",
        "sim_matrix_sweep <name> [steps]",
        "Run a convergence parameter sweep",
        VerbArea::Iw7Bridge,
        WriteOutput,
    ),
    verb(
        "sim_crash_telemetry",
        "sim_crash_telemetry <name> [speed_mps]",
        "Simulate a crash and record telemetry",
        VerbArea::Iw7Bridge,
        WriteOutput,
    ),
    verb(
        "image_color_sheet",
        "image_color_sheet <name> [exposure_stops]",
        "Render a color reference sheet",
        VerbArea::Iw7Bridge,
        WriteOutput,
    ),
    verb(
        "audio_spectral",
        "audio_spectral <name> [pre_gain_db]",
        "Analyze an audio spectrum",
        VerbArea::Iw7Bridge,
        WriteOutput,
    ),
    verb(
        "dev_diagnostics",
        "dev_diagnostics <name>",
        "Run diagnostics on project sources",
        VerbArea::Iw7Bridge,
        WriteOutput,
    ),
    aliased(
        verb(
            "destruction_fracture_bridge",
            "destruction_fracture_bridge <name> [impactor_speed_mps]",
            "Simulate fracture from an impact",
            VerbArea::Iw8Bridge,
            WriteOutput,
        ),
        &["physics_destruction_fracture"],
    ),
    aliased(
        verb(
            "fluid_sim_bridge",
            "fluid_sim_bridge <name> [smoke|fire|flip|sph]",
            "Run a fluid simulation",
            VerbArea::Iw8Bridge,
            WriteOutput,
        ),
        &["sim_fluid"],
    ),
    aliased(
        verb(
            "adaptive_render_bridge",
            "adaptive_render_bridge <name> [triangle_budget]",
            "Render with an adaptive triangle budget",
            VerbArea::Iw8Bridge,
            WriteOutput,
        ),
        &["lookdev_adaptive_render"],
    ),
    aliased(
        verb(
            "crash_race_bridge",
            "crash_race_bridge <name> [laps]",
            "Run a race with crash damage",
            VerbArea::Iw8Bridge,
            WriteOutput,
        ),
        &["sim_crash_race"],
    ),
    aliased(
        verb(
            "crash_io_bridge",
            "crash_io_bridge <name> [steps]",
            "Round-trip a crash simulation through its file formats",
            VerbArea::Iw8Bridge,
            WriteOutput,
        ),
        &["sim_crash_io"],
    ),
    aliased(
        verb(
            "sculpt_path_tracer_bridge",
            "sculpt_path_tracer_bridge <name> [angles]",
            "Path-trace a sculpt turntable",
            VerbArea::Iw8Bridge,
            WriteOutput,
        ),
        &["dcc_sculpt_turntable"],
    ),
    aliased(
        verb(
            "gis_cam_bridge",
            "gis_cam_bridge <name> [vertical_exaggeration]",
            "Machine a terrain relief",
            VerbArea::Iw8Bridge,
            WriteOutput,
        ),
        &["geo_relief_cam"],
    ),
    aliased(
        verb(
            "daw_mixdown_bridge",
            "daw_mixdown_bridge <name> [target_lufs]",
            "Mix down and master stems",
            VerbArea::Iw8Bridge,
            WriteOutput,
        ),
        &["audio_daw_mixdown"],
    ),
    verb(
        "workflow_run",
        "workflow_run <manifest.json>",
        "Run a workflow manifest",
        VerbArea::Workflow,
        RunWorkflow,
    ),
    verb(
        "workflow_run_cached",
        "workflow_run_cached <manifest.json> <journal.json>",
        "Run a workflow with a resumable step cache",
        VerbArea::Workflow,
        RunWorkflow,
    ),
    verb(
        "workflow_diff",
        "workflow_diff [name] <before.json> <after.json>",
        "Compare two workflow runs; with a name, write a graded diff",
        VerbArea::Workflow,
        WriteOutput,
    ),
    verb(
        "workflow_inspect",
        "workflow_inspect <manifest.json>",
        "Validate a manifest and show its plan",
        VerbArea::Workflow,
        ReadOnly,
    ),
    verb(
        "workflow_schedule",
        "workflow_schedule <schedule.json>",
        "Run a parameter-matrix schedule",
        VerbArea::Workflow,
        RunWorkflow,
    ),
    verb(
        "workflow_report",
        "workflow_report <name> <manifest.json> [journal.json]",
        "Export a workflow execution report",
        VerbArea::Workflow,
        WriteOutput,
    ),
    verb(
        "workflow_catalog",
        "workflow_catalog <name> [recipe_id]",
        "Export the capability catalog and optionally a recipe",
        VerbArea::Workflow,
        WriteOutput,
    ),
    verb(
        "eda_live_thermal",
        "eda_live_thermal <name> <refdes=watts:height_mm|@net=amps>...",
        "Run the thermal study on the open board",
        VerbArea::Live,
        WriteOutput,
    ),
    verb(
        "geo_live_terrain",
        "geo_live_terrain <name> [dem.tif]",
        "Build game terrain from the imported terrain or a GeoTIFF",
        VerbArea::Live,
        WriteOutput,
    ),
    verb(
        "dcc_live_bundle",
        "dcc_live_bundle <name> [ticks]",
        "Build a game bundle from the open level",
        VerbArea::Live,
        WriteOutput,
    ),
    verb(
        "daw_live_mixdown",
        "daw_live_mixdown <name> [target_lufs]",
        "Mix down the open DAW song",
        VerbArea::Live,
        WriteOutput,
    ),
    verb(
        "image_live_pbr",
        "image_live_pbr <name> [layer=channel]...",
        "Bake the painted layers to PBR maps",
        VerbArea::Live,
        WriteOutput,
    ),
    verb(
        "media_live_delivery",
        "media_live_delivery <name> [target_lufs]",
        "Deliver the media timeline",
        VerbArea::Live,
        WriteOutput,
    ),
    verb(
        "dcc_live_lod",
        "dcc_live_lod <name> [ratio]...",
        "Build an LOD chain from the open model",
        VerbArea::Live,
        WriteOutput,
    ),
    verb(
        "cad_live_fem",
        "cad_live_fem <name> <material> <fix=side|side=fx:fy:fz|cells=n>...",
        "Run a FEM study on the open CAD part",
        VerbArea::Live,
        WriteOutput,
    ),
    verb(
        "sim_live_case",
        "sim_live_case <name> [check_mesh]",
        "Solve the open Sim beam, optionally on a finer mesh too",
        VerbArea::Live,
        WriteOutput,
    ),
    verb(
        "sim_live_msh",
        "sim_live_msh <name> <mesh.msh> <steel|aluminum|titanium> <unit=m|unit=mm|fix=side|side=fx:fy:fz>...",
        "Run an elastic study on a Gmsh tetrahedral mesh",
        VerbArea::Live,
        WriteOutput,
    ),
    verb(
        "viewport_mesh",
        "viewport_mesh <mesh.obj|mesh.glb>",
        "Import a mesh and show it in the 3D viewport",
        VerbArea::Viewport,
        MutateDocument,
    ),
    verb(
        "viewport_path_trace",
        "viewport_path_trace <on|off>",
        "Path trace the project's mesh, hero or model, or return to the preview",
        VerbArea::Viewport,
        ViewState,
    ),
    verb(
        "viewport_env",
        "viewport_env <sky.exr>",
        "Light the path traced viewport with a captured panorama",
        VerbArea::Viewport,
        ViewState,
    ),
    verb(
        "viewport_env_clear",
        "viewport_env_clear",
        "Return to the default studio lighting",
        VerbArea::Viewport,
        ViewState,
    ),
    verb(
        "viewport_material",
        "viewport_material <image|lookdev|default>",
        "Path trace the scene with the painted layers or the stage's lookdev material",
        VerbArea::Viewport,
        ViewState,
    ),
];

/// The verb that `name` refers to, by canonical name or alias.
pub fn find(name: &str) -> Option<&'static VerbSpec> {
    VERBS
        .iter()
        .find(|spec| spec.name == name || spec.aliases.contains(&name))
}

/// The verbs of one area, in table order.
pub fn in_area(area: VerbArea) -> impl Iterator<Item = &'static VerbSpec> {
    VERBS.iter().filter(move |spec| spec.area == area)
}

/// The one-line answer to `help [topic]`. A topic is an area, a verb or an alias.
pub fn help(topic: Option<&str>) -> Result<String, String> {
    let Some(topic) = topic else {
        let areas: Vec<_> = VerbArea::ALL
            .iter()
            .map(|&area| format!("{} ({})", area.name(), in_area(area).count()))
            .collect();
        return Ok(format!(
            "areas: {}; help <area> lists its verbs and help <verb> describes one",
            areas.join(", ")
        ));
    };
    if let Some(&area) = VerbArea::ALL.iter().find(|area| area.name() == topic) {
        let verbs: Vec<_> = in_area(area).map(|spec| spec.name).collect();
        return Ok(format!("{topic} verbs: {}", verbs.join(", ")));
    }
    let spec = find(topic)
        .ok_or_else(|| format!("no area or verb is named '{topic}'; help lists the areas"))?;
    let mut text = format!(
        "{}: {}; area {}, scope {}",
        spec.usage,
        spec.summary,
        spec.area.name(),
        spec.permission_scope.name()
    );
    if !spec.aliases.is_empty() {
        text.push_str(&format!("; also {}", spec.aliases.join(", ")));
    }
    Ok(text)
}

/// Fails on the first name or alias that appears twice.
pub fn validate_unique(specs: &[VerbSpec]) -> Result<(), String> {
    let mut seen = HashSet::new();
    for spec in specs {
        for name in std::iter::once(&spec.name).chain(spec.aliases) {
            if !seen.insert(*name) {
                return Err(format!("duplicate script verb '{name}'"));
            }
        }
    }
    Ok(())
}
