pub mod assembly;
pub mod config;
pub mod drawing;
pub mod dxf;
pub mod error;
pub mod math;
pub mod regenerated;
pub mod solver;

pub use assembly::{
    Assembly, CoincidentAlignment, DistanceMode, LocalDatum, Mate, MateId, MateKind, PartId,
    PartShape, RigidPart,
};
pub use config::{
    AsmConfig, discover_broadsword_scratch_dir, read_scratch_artifact, write_scratch_artifact,
};
pub use drawing::{
    Dimension2D, DrawingSheet, DrawingText2D, EdgeVisibility, OrthographicView, ProjectedArc2D,
    ProjectedCircle2D, ProjectedEdge2D, ViewKind, generate_orthographic_drawing,
};
pub use dxf::{
    DxfDocument, DxfEntity, RoundTripReport, export_dxf_r12, parse_dxf_r12, verify_dxf_round_trip,
};
pub use error::AsmError;
pub use math::{Mat3, Se3, Vec2, Vec3};
pub use solver::{SolvedAssembly, SolverOptions, evaluate_mate_residuals, solve_assembly};
