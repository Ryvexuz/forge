pub mod assembly;
pub mod bolt_preload;
pub mod bom;
pub mod brep_convert;
pub mod config;
pub mod drawing;
pub mod dxf;
pub mod error;
pub mod helical_spring;
pub mod hlr;
pub mod interference;
pub mod limit_fit;
pub mod math;
pub mod mobility;
pub mod regenerated;
pub mod sheet_frame;
pub mod solver;
pub mod spur_gear;
pub mod tolerance_stack;

pub use assembly::{
    Assembly, BrepAnalyticSurface, BrepCurve3D, BrepMeshData, CoincidentAlignment, DistanceMode,
    LocalDatum, Mate, MateId, MateKind, PartId, PartShape, RigidPart,
};
pub use bom::{
    BOM_CSV_HEADERS, BillOfMaterials, BomGrouping, BomPartMetadata, BomRow,
    part_shape_envelope_mm, part_shape_geometry_metrics, part_shape_kind, part_shape_volume_mm3,
};
pub use brep_convert::{
    OcctProjectionOptions, generate_occt_drawing, generate_occt_drawing_dxf,
    generate_occt_drawing_with_projector,
};
pub use config::{
    AsmConfig, discover_broadsword_scratch_dir, read_scratch_artifact, write_scratch_artifact,
};
pub use drawing::{
    Dimension2D, DrawingSheet, DrawingText2D, EdgeVisibility, OrthographicView, ProjectedArc2D,
    ProjectedCircle2D, ProjectedEdge2D, ViewKind, generate_orthographic_drawing,
    generate_orthographic_drawing_with_projector,
};
pub use dxf::{
    DxfDocument, DxfEntity, RoundTripReport, export_dxf_r12, parse_dxf_r12, verify_dxf_round_trip,
};
pub use error::AsmError;
pub use hlr::{DrawingProjector, HlrConfig, RustHybridHlrProjector, ViewProjectionResult};
pub use interference::{
    InterferenceOptions, InterferenceReport, PartInterference, check_occt_assembly_interference,
};
pub use math::{Mat3, Se3, Vec2, Vec3};
pub use regenerated::{BrepPart, BrepPartSource, RegeneratedBrepDrawing, part_shape_from_session};
pub use sheet_frame::{
    FramedDrawingSheet, ProjectionStandard, SheetFrameOptions, SheetStandard, TitleBlockMetadata,
    compose_framed_drawing, export_framed_dxf_r12, verify_framed_dxf_round_trip,
};
pub use solver::{SolvedAssembly, SolverOptions, evaluate_mate_residuals, solve_assembly};
