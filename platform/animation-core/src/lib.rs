//! Skeletal animation: glTF skin and clip import, curves, IK, and the runtime
//! that plays clips on characters: blend spaces, state machines, layers, root
//! motion and events. A [`graph_def::GraphDef`] is compiled into a shared
//! [`graph::AnimGraph`], and each character drives it with an
//! [`animator::Animator`].

pub mod aim;
pub mod animator;
pub mod arc_length_table;
pub mod bezier_fit;
pub mod blend_space;
pub mod catmull_rom;
pub mod clip;
pub mod curve;
pub mod dangle;
pub mod dual_quat;
pub mod easing;
pub mod feet;
pub mod figure;
pub mod gltf_import;
pub mod graph;
pub mod graph_def;
pub mod graph_edit;
pub mod ik;
mod inertial;
pub mod math;
mod mirror;
mod motion;
pub mod recording;
pub mod retarget;
mod seek;
pub mod skeleton;
pub mod spring_damper;
pub mod squad;
mod turns;
mod warp;

pub use motion::{RootMotion, RootMotionDef, rotate_yaw};
pub use warp::Warping;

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
