pub mod board;
pub mod config;
pub mod drc;
pub mod error;
pub mod fab;
pub mod router;
pub mod schematic;

pub use board::{
    ComponentMetadata, FootprintPlacement, KeepoutZone, Layer, MountingHole, PadDef, PadLayers,
    PadShape, PcbBoard, ResolvedPad, TraceSegment, Via,
};
pub use config::{
    EdaConfig, discover_broadsword_scratch_dir, read_scratch_artifact, write_scratch_artifact,
};
pub use drc::{DesignRules, DrcReport, DrcViolation, DrcViolationKind, enforce_drc, run_drc};
pub use error::EdaError;
pub use fab::{
    DrillHit, FabOutputs, FabPackage, FabPackageOptions, FabPackageVerificationReport,
    FabVerificationReport, GerberPrimitive, MaskBridgeViolation, ParsedExcellon, ParsedGerber,
    check_solder_mask_bridges, export_fab_files, export_fab_files_with_rules, export_fab_package,
    parse_excellon, parse_gerber_rs274x, verify_fab_package, verify_fab_round_trip,
};
pub use router::{RouteSummary, RouterOptions, route_board};
pub use schematic::{
    NetId, Netlist, NetlistEntry, PinDirection, PinRef, Schematic, SchematicComponent,
    SchematicNet, SchematicPin, compile_netlist, run_erc,
};
