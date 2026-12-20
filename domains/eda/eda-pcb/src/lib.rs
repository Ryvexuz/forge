pub mod annular_ring;
pub mod awg_gauge;
pub mod board;
pub mod config;
pub mod copper_zone;
pub mod drc;
pub mod drill_path;
pub mod error;
pub mod eseries_values;
pub mod fab;
pub mod gerber_verifier;
pub mod netlist_partition;
pub mod placement_anneal;
pub mod refdes_ranges;
pub mod router;
pub mod schematic;
pub mod signal_integrity;
pub mod trace_ampacity;

pub use board::{
    ComponentMetadata, FootprintPlacement, KeepoutZone, Layer, MountingHole, PadDef, PadLayers,
    PadShape, PcbBoard, ResolvedPad, TraceSegment, Via,
};
pub use config::{
    EdaConfig, discover_broadsword_scratch_dir, read_scratch_artifact, write_scratch_artifact,
};
pub use copper_zone::{
    CopperZone, FilledCopperZone, PouredRect, SpokeDirection, ThermalSpoke, ZoneConnection,
    ZonePourSummary, pour_board_zones,
};
pub use drc::{DesignRules, DrcReport, DrcViolation, DrcViolationKind, enforce_drc, run_drc};
pub use error::EdaError;
pub use fab::{AssemblyVerificationReport, verify_assembly_csvs};
pub use fab::{
    IpcD356Options, IpcD356Record, IpcD356RecordKind, IpcD356VerificationReport, ParsedIpcD356,
    export_ipc_d356, parse_ipc_d356, verify_ipc_d356_against_drills, verify_ipc_d356_round_trip,
};
pub use fab::{
    DrillHit, FabOutputs, FabPackage, FabPackageOptions, FabPackageVerificationReport,
    FabVerificationReport, GerberPrimitive, MaskBridgeViolation, ParsedExcellon, ParsedGerber,
    check_solder_mask_bridges, export_fab_files, export_fab_files_with_rules, export_fab_package,
    parse_excellon, parse_gerber_rs274x, verify_fab_package, verify_fab_round_trip,
};
pub use gerber_verifier::{
    CompositeSide, GerberLayerSet, LayerBitmap, RasterizedLayers, RgbaImage, VisualDefect,
    VisualDefectKind, VisualVerificationReport, VisualVerificationResult, VisualVerifyOptions,
    enforce_visual_verification, verify_fab_package_visually, verify_gerber_layers,
};
pub use router::{RouteSummary, RouterOptions, route_board};
pub use schematic::{
    NetId, Netlist, NetlistEntry, PinDirection, PinRef, Schematic, SchematicComponent,
    SchematicNet, SchematicPin, compile_netlist, run_erc,
};
pub use signal_integrity::{
    COPPER_THICKNESS_MM_PER_OZ, CurrentViolation, LengthMatchReport, MM_PER_MIL, NetLength,
    Stackup, check_length_match, check_trace_currents, ipc2221_max_current_a, ipc2221_min_width_mm,
    microstrip_z0_ohms, net_length_report, trace_impedance_report,
};
