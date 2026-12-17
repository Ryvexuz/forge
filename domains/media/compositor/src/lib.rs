//! Node 3.15: Node compositor, chroma keyer, color wheels grading, OCIO/LUT3D color pipeline,
//! float EXR I/O, merge/blur/planar warp ops, and 4-point homography planar tracker.

pub mod config;
pub mod grade;
pub mod graph;
pub mod image;
pub mod keyer;
pub mod tracker;

pub use color::{ColorPipeline, ColorPipelineBackend, ColorPipelineSpec};
pub use config::{CompositorConfig, ConfigError};
pub use grade::{
    ColorWheelsGrade, Lut3DInterpolation, Lut3DSource, apply_color_grade, apply_color_pipeline,
    apply_lut3d, apply_ocio_transform, grade_pixel_scalar,
};
pub use graph::{CompGraph, CompOp, GraphError, NodeId};
pub use image::{
    ImageError, ImageRgba, MergeMode, apply_gaussian_blur, decode_exr, decode_exr_with_limits,
    decode_png, encode_exr, encode_exr_with_compression, encode_png, fnv1a64, merge_pixel,
};
pub use keyer::{ChromaKeyParams, apply_chroma_key, chroma_key_pixel};
pub use tracker::{
    Homography, PlanarQuad, PlanarTrackParams, PlanarTrackResult, TrackBox, TrackMatch,
    apply_planar_warp, track_patch_ncc, track_planar_homography,
};
