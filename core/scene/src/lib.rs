//! Scene crate skeleton: foundational data, scene composition, and file formats.
//!
//! The public modules are documentation-only placeholders for later work.

pub mod character;
pub mod format;
pub mod gltf;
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
