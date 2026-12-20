//! Dependency-free brush engine for dab rasterization, pressure/tilt dynamics,
//! stroke stabilization, smudging, replay, tiled rendering, and latency tracking.

pub mod dab;
pub mod flood_fill;
pub mod lag;
pub mod ppm;
pub mod pressure;
pub mod replay;
pub mod smudge;
pub mod stabilizer;
pub mod stroke_spacing;
pub mod symmetry;
pub mod tiles;

pub use lag::{LagError, LagRecorder, LagSample, LagStats, StageStats};
pub use tiles::{
    DEFAULT_TILE_SIZE, DirtyTiles, TileClip, TileCoord, TileError, TileRect, TiledCanvas,
    TiledSmudgeStroke,
};
