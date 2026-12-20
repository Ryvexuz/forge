//! Core skeletal animation, keyframe curves, blending, two-bone/foot IK, and glTF skin/clip import.

pub mod arc_length_table;
pub mod bezier_fit;
pub mod catmull_rom;
pub mod clip;
pub mod curve;
pub mod dual_quat;
pub mod easing;
pub mod gltf_import;
pub mod ik;
pub mod math;
pub mod skeleton;
pub mod spring_damper;
pub mod squad;

use std::fmt;

/// Named error type for all `animation-core` operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnimError {
    InvalidInput(String),
    NonFinite(String),
    UnsupportedVersion(u32),
    UnsupportedExtension(String),
    MalformedFormat(String),
}

impl fmt::Display for AnimError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid input: {msg}"),
            Self::NonFinite(msg) => write!(f, "non-finite value: {msg}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported version: {v}"),
            Self::UnsupportedExtension(ext) => write!(f, "unsupported glTF extension: {ext}"),
            Self::MalformedFormat(msg) => write!(f, "malformed format: {msg}"),
        }
    }
}

impl std::error::Error for AnimError {}
