//! Broadsword Node 3.7 Sculpting (`sculpt`).
//!
//! Strict Rust `std`-only manifold sculpt mesh, dynamic topology split/collapse, multiresolution
//! subdivision detail preservation, `dab_stream_v1` brush replay, and canonical undo history.

pub mod brush;
pub mod config;
pub mod dyntopo;
pub mod falloff_curve;
pub mod gpu_sculpt;
pub mod mesh;
pub mod model_scene;
pub mod multires;
pub mod symmetry;
pub mod taubin_smooth;
pub mod tri_closest_point;
pub mod tri_quality;
pub mod vertex_weld;
