pub mod board;
pub mod config;
pub mod drc;
pub mod error;
pub mod fab;
pub mod router;
pub mod schematic;

pub use board::{
    FootprintPlacement, KeepoutZone, Layer, PadDef, PadLayers, PadShape, PcbBoard, ResolvedPad,
    TraceSegment, Via,
};
pub use config::{
    discover_broadsword_scratch_dir, read_scratch_artifact, write_scratch_artifact, EdaConfig,
};
pub use drc::{enforce_drc, run_drc, DesignRules, DrcReport, DrcViolation, DrcViolationKind};
pub use error::EdaError;
pub use fab::{
    export_fab_files, export_fab_files_with_rules, parse_excellon, parse_gerber_rs274x,
    verify_fab_round_trip, DrillHit,
    FabOutputs, FabVerificationReport, GerberPrimitive, ParsedExcellon, ParsedGerber,
};
pub use router::{route_board, RouteSummary, RouterOptions};
pub use schematic::{
    compile_netlist, run_erc, NetId, Netlist, NetlistEntry, PinDirection, PinRef, Schematic,
    SchematicComponent, SchematicNet, SchematicPin,
};
