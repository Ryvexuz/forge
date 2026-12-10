//! Node 3.15: Node compositor, chroma keyer, color wheels grading, and planar tracker.

pub mod config;
pub mod grade;
pub mod graph;
pub mod image;
pub mod keyer;
pub mod tracker;

pub use config::{CompositorConfig, ConfigError};
pub use grade::{apply_color_grade, grade_pixel_scalar, ColorWheelsGrade};
pub use graph::{CompGraph, CompOp, GraphError, NodeId};
pub use image::{decode_png, encode_png, fnv1a64, ImageError, ImageRgba};
pub use keyer::{apply_chroma_key, chroma_key_pixel, ChromaKeyParams};
pub use tracker::{track_patch_ncc, TrackBox, TrackMatch};
