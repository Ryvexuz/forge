//! Unified Studio UI Shell & Studio Presets (Nodes 4.3–4.11 & 5.4), hosted in `host/desktop-studio`.

pub mod image_doc;
pub mod interactive;
pub mod mix;
pub mod schema;
pub mod script;
pub mod shell;
pub mod studios;

pub use image_doc::{
    DEFAULT_VIEWPORT_PBR_TARGETS, ImageDocError, ImageDocument, ImageLayer, ImagePreviewCache,
    ImagePreviewChannel, LiveViewportSyncResult, PbrAuthoringConfig, PbrChannelStats,
    PbrChannelSummary, PbrExport, default_studio_bake_meshes,
};
pub use interactive::{
    AudioMasterFx, AudioPatternState, CadStudioState, DEFAULT_IMAGE_DOC_DIM, DevWorkspaceState,
    EdaPad, EdaStudioState, GeoStudioState, MediaClip, MediaStudioState, SimStudioState,
    StudioInteractiveState, TexturePaintCanvas,
};
pub use schema::{StudioSchema, UiParamSchema, UiParamWidget, studio_parameter_schemas};
pub use script::{ScriptError, ScriptOutput, exec_script};
pub use shell::{
    Keymap, PanelLifecycle, SharedCoreContext, StudioMode, StudioTheme, StudioWorkspace,
};
pub use studios::{
    StudioAction, StudioId, StudioPreset, WorkflowOutcome, all_studio_presets, apply_studio_action,
    execute_studio_preset,
};
