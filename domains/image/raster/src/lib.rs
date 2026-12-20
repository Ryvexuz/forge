//! Standard-library-only raster data, maths, edits, and future integration points.
//!
//! This skeleton declares documentation-only modules; pixel APIs come in later briefs.

pub use brush_engine;

pub mod adjust;
pub mod blend;
pub mod connected_label;
pub mod dither;
pub mod gpu_compose;
pub mod graph_bridge;
pub mod histogram;
pub mod integral_image;
pub mod layer;
pub mod mask;
pub mod morphology;
pub mod otsu_threshold;
pub mod paint;
pub mod tile;
