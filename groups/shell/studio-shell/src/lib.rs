//! Broadsword Studio UI Shell & Studio Presets (`groups/shell/studio-shell`, Nodes 4.3–4.11 & 5.4).

pub mod shell;
pub mod studios;

pub use shell::{
    Keymap, PanelLifecycle, SharedCoreContext, StudioMode, StudioTheme, StudioWorkspace,
};
pub use studios::{
    StudioId, StudioPreset, WorkflowOutcome, all_studio_presets, execute_studio_preset,
};
