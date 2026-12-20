//! Studio asset-generation UI state, panel snapshot/dispatch, and safe artifact import.

pub mod import;
pub mod panel;
pub mod state;

pub use import::{
    ArtifactImportError, ArtifactImporter, AssetImportRecord, MAX_SAVED_ARTIFACT_BYTES,
    SavedArtifactRef, StudioImportTarget,
};
pub use panel::{
    AssetGenPanelAction, AssetGenPanelEvent, AssetGenPanelSnapshot, JobRowView, ProviderBadge,
};
pub use state::{
    AssetGenDraftForm, AssetGenPanelTab, AssetGenStudioController, TrackedAssetGenJob,
};
