//! Core scene graph, character exchange, serialization, and interchange formats.
//!
//! - Foundations (`foundation`-backed math and transforms): [`math`], [`transform`], [`hierarchy`].
//! - Scene composition and exchange: [`scene`], [`instance`], [`layer`], [`character`] (`BSCHAR01`).
//! - Serialization and subsets: [`mod@format`], [`json`], [`gltf`], [`gltf_write`], [`usd`], [`usd_write`].
//! - Feature-gated OpenUSD (`openusd`, enabled by default): `openusd_bridge`, `usd_backend`,
//!   and `usd_skel_eval`.

pub mod character;
pub mod format;
pub mod gltf;
pub mod gltf_packed;
pub mod gltf_write;
pub mod hierarchy;
pub mod instance;
pub mod json;
pub mod layer;
pub mod math;
#[cfg(feature = "openusd")]
pub mod openusd_bridge;
pub mod scene;
pub mod transform;
pub mod usd;
#[cfg(feature = "openusd")]
pub mod usd_backend;
#[cfg(feature = "openusd")]
pub mod usd_skel_eval;
pub mod usd_write;

#[cfg(feature = "openusd")]
pub use crate::usd_skel_eval::{
    SkinnedMeshResult, UsdSkelEvalOptions, UsdSkelMethod, evaluate_skinned_mesh,
    evaluate_skinned_scene,
};
