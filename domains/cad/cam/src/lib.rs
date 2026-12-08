pub mod backplot;
pub mod config;
pub mod error;
pub mod gcode;
pub mod geometry;
pub mod toolpath;

pub use backplot::{BackplotConfig, BackplotReport, simulate_and_verify_gcode};
pub use config::{
    CamConfig, discover_broadsword_scratch_dir, read_scratch_artifact, write_scratch_artifact,
};
pub use error::CamError;
pub use gcode::{ParsedGcodeProgram, export_gcode_rs274, parse_gcode_rs274};
pub use geometry::{Polygon2D, Vec2};
pub use toolpath::{
    ContourSide, CuttingParams, Operation, PocketStrategy, StockSpec, ToolMove, ToolSpec,
    Toolpath, generate_toolpath,
};
