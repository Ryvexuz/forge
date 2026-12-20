pub mod arc_fit;
pub mod backplot;
pub mod brep_cam;
pub mod chip_thinning;
pub mod config;
pub mod error;
pub mod feeds_speeds;
pub mod fixture;
pub mod gcode;
pub mod geometry;
pub mod post;
pub mod scallop_height;
pub mod surfacing;
pub mod toolpath;
pub mod trochoidal;

pub use backplot::{BackplotConfig, BackplotReport, simulate_and_verify_gcode};
pub use brep_cam::{
    BrepCamFeatures, BrepCamOptions, BrepCamPlan, ExtractedHole, ExtractedPlanarStep,
    extract_cam_features_from_occt, extract_cam_plan_from_occt,
    simulate_and_verify_gcode_against_occt,
};
pub use config::{
    CamConfig, discover_broadsword_scratch_dir, read_scratch_artifact, write_scratch_artifact,
};
pub use error::CamError;
pub use fixture::{
    ClampBox, ClearanceOptions, FixtureClearanceReport, FixtureMoveKind, FixtureSet,
    FixtureViolation, HolderSpec, MAX_FIXTURE_BOXES, ToolBody, check_gcode_fixture_clearance,
    check_toolpath_fixture_clearance, enforce_fixture_clearance,
};
pub use gcode::{ParsedGcodeProgram, export_gcode_rs274, parse_gcode_rs274};
pub use geometry::{Polygon2D, Vec2};
pub use post::{
    CycleTimeOptions, CycleTimeReport, MAX_POST_MOVES, PostDialect, PostOptions, WorkOffset,
    estimate_gcode_cycle_time, estimate_toolpath_cycle_time, post_process_toolpath,
};
pub use surfacing::{
    SurfaceBackplotConfig, SurfaceBackplotReport, SurfaceIndex, SurfaceMesh, SurfaceStrategy,
    analyze_surface_gcode, ball_nose_stepover_for_scallop, simulate_and_verify_surface_gcode,
};
pub use toolpath::{
    ContourSide, CuttingParams, DrillCycle, DrillHole, DrillRetractMode, Operation, PocketStrategy,
    StockSpec, ToolMove, ToolProfile, ToolSpec, Toolpath, generate_toolpath,
};
