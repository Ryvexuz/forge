//! Provider-agnostic asset-generation contracts, offline/mock providers, and registry.

pub mod adapters;
pub mod config;
pub mod provider;
pub mod registry;
pub mod types;

pub use adapters::{
    ComfyUiAdapter, ComfyUiConfig, DiffusersAdapter, DiffusersConfig, DiffusersTransport,
    OnnxTrtAdapter, OnnxTrtConfig, OnnxTrtTransport,
};
pub use config::{
    ASSET_GEN_CONFIG_SCHEMA, AssetGenConfig, ENV_ASSET_GEN_CONFIG, ENV_ASSET_GEN_PROVIDER,
    MAX_CONFIG_FILE_BYTES, ProfileKind, ProviderProfile, fallback_policy_as_str, load_from_env,
    parse_fallback_policy,
};
pub use provider::{
    AssetGenProvider, DeterministicMockProvider, MockProviderConfig, OFFLINE_PROVIDER_ID,
    OfflineFallbackProvider,
};
pub use registry::{AssetGenRegistry, FallbackPolicy};
pub use types::{
    AssetGenArtifact, AssetGenArtifactKind, AssetGenCapabilities, AssetGenError,
    AssetGenErrorKind, AssetGenHealth, AssetGenHealthState, AssetGenJobId, AssetGenJobState,
    AssetGenJobStatus, AssetGenOperation, AssetGenProviderInfo, AssetGenResponse,
    EditImageRequest, GenerateImageRequest, ImageTo3dRequest, RemoveBgRequest, sha256_hex,
};
