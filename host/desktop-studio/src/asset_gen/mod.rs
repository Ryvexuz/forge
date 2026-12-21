//! Studio asset-generation UI state, panel snapshot/dispatch, safe artifact import, persisted
//! provider profiles, and the bridge that applies imported artifacts to live material slots and
//! scene objects. [`studio`] wires all of it into [`crate::DesktopStudioApp`] script verbs.

pub mod bridge;
pub mod import;
pub mod panel;
pub mod profiles;
pub mod state;
pub(crate) mod studio;

pub use bridge::{
    BridgeError, BridgeLimits, MaterialTexturePlan, MaterialTextureSlot, SceneMeshFormat,
    SceneObjectPlan, ScenePlacementTransform, plan_material_texture, plan_scene_object,
    read_staged_bytes, verify_digest,
};
pub use import::{
    ArtifactImportError, ArtifactImporter, AssetImportRecord, MAX_SAVED_ARTIFACT_BYTES,
    SavedArtifactRef, StudioImportTarget,
};
pub use panel::{
    AssetGenPanelAction, AssetGenPanelEvent, AssetGenPanelSnapshot, JobRowView, ProviderBadge,
};
pub use profiles::{
    AssetGenProfileError, AssetGenProfileStore, PROFILES_SIDECAR_FILENAME, PROFILES_STUDIO_DOC_KEY,
    ProfileKind, ProviderProfile,
};
pub use state::{
    AssetGenDraftForm, AssetGenPanelTab, AssetGenStudioController, TrackedAssetGenJob,
};
