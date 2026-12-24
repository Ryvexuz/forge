//! EDA PCB <-> CAD/Sim thermal and enclosure bridge.
//!
//! [`run_eda_cad_thermal_bridge`] takes an [`EdaThermalBridgeSpec`] (board
//! outline, mounting holes, keepouts, placed components with thermal loads,
//! nets with DC currents and routed traces) and:
//!
//! 1. validates every field, failing closed before anything runs;
//! 2. builds a real `eda_pcb::PcbBoard` from a compiled, ERC-checked
//!    schematic netlist and runs `eda_pcb::run_drc`;
//! 3. checks every trace segment against IPC-2221 with
//!    `eda_pcb::check_trace_currents` and `eda_pcb::trace_ampacity`
//!    (required width, DC resistance, voltage drop, Joule heat);
//! 4. checks the mechanical enclosure keepout: component heights against the
//!    lid / floor clearance, component bodies and traces against the
//!    mounting-hole standoff clearances, and component bodies against
//!    mechanical keepout zones;
//! 5. builds closed triangle meshes for the drilled board, the component
//!    bodies, the standoff clearance cylinders and the enclosure keepout
//!    volume, verifies each with `mesh_kernel` (watertight, Euler
//!    characteristic, analytic volume) and writes them as one OBJ;
//! 6. solves a 2D steady-state heat balance on a cell grid over the board
//!    (in-plane FR-4 + copper conduction, two-sided convection, conductance
//!    to the enclosure through the mounting holes; vertical heat flow through
//!    vias is not modelled and is reported explicitly as ignored) with a
//!    Jacobi preconditioned conjugate gradient, renders a heatmap PNG and
//!    writes a hotspot JSON + CSV summary;
//! 7. writes every artifact under `out_dir/<name>/` and publishes it into an
//!    [`AssetDb`] under `eda://thermal_bridge/<name>/...` with dependency
//!    edges back to the board description.
//!
//! Nothing is written or published unless every stage succeeded, and the
//! same spec always produces byte-identical artifacts.
//!
//! Uses `crate::bridge_support` for shared JSON string quoting.

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::TAU;
use std::fmt::{self, Write as _};
use std::path::{Path, PathBuf};

use crate::bridge_support::json_quoted;

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use eda_pcb::trace_ampacity::{self, Layer as AmpLayer, Trace as AmpTrace};
use eda_pcb::{
    COPPER_THICKNESS_MM_PER_OZ, DesignRules, DrcViolationKind, FootprintPlacement, KeepoutZone,
    Layer, MountingHole, NetId, PadDef, PadLayers, PadShape, PcbBoard, PinDirection, PinRef,
    Schematic, SchematicComponent, SchematicNet, SchematicPin, Stackup, TraceSegment, Via,
    check_trace_currents, compile_netlist, run_drc,
};
use mesh_kernel::halfedge::Mesh;
use mesh_kernel::vec3::Vec3;

/// URI prefix of every published artifact.
pub const URI_PREFIX: &str = "eda://thermal_bridge";
/// Longest accepted bridge name, in bytes.
pub const MAX_NAME_LEN: usize = 64;
/// Longest accepted refdes, pin or net identifier, in bytes.
pub const MAX_IDENT_LEN: usize = 32;
/// Smallest accepted board edge, in millimetres.
pub const MIN_BOARD_DIM_MM: f64 = 5.0;
/// Largest accepted board edge, in millimetres.
pub const MAX_BOARD_DIM_MM: f64 = 1000.0;
/// Accepted board thickness range, in millimetres.
pub const BOARD_THICKNESS_RANGE_MM: (f64, f64) = (0.2, 10.0);
/// Largest accepted copper clearance / minimum trace width, in millimetres.
pub const MAX_RULE_MM: f64 = 10.0;
/// Accepted thermal grid size range (cells per axis).
pub const GRID_RANGE: (usize, usize) = (4, 160);
/// Largest accepted per-component power dissipation, in watts.
pub const MAX_COMPONENT_POWER_W: f64 = 1000.0;
/// Largest accepted total board power dissipation, in watts.
pub const MAX_TOTAL_POWER_W: f64 = 5000.0;
/// Largest accepted net current (IPC-2221 validity limit), in amperes.
pub const MAX_NET_CURRENT_A: f64 = 35.0;
/// Most components accepted per board.
pub const MAX_COMPONENTS: usize = 256;
/// Most pads accepted per component.
pub const MAX_PADS: usize = 64;
/// Most mounting holes accepted per board.
pub const MAX_MOUNTING_HOLES: usize = 64;
/// Most keepout zones accepted per board.
pub const MAX_KEEPOUTS: usize = 64;
/// Most nets accepted per board.
pub const MAX_NETS: usize = 256;
/// Most trace polylines accepted per board.
pub const MAX_TRACES: usize = 1024;
/// Most points accepted per trace polyline.
pub const MAX_TRACE_POINTS: usize = 64;
/// Most vias accepted per board.
pub const MAX_VIAS: usize = 1024;
/// Polygon segments used for drilled holes and standoff cylinders.
pub const HOLE_SEGMENTS: usize = 16;
/// Longest heatmap edge, in pixels.
pub const HEATMAP_MAX_PX: u32 = 384;

/// In-plane thermal conductivity of copper, W/(m K).
const COPPER_CONDUCTIVITY_W_MK: f64 = 385.0;
/// Geometry snapping tolerance, in millimetres.
const SNAP_MM: f64 = 1e-9;
/// Relative tolerance of the mesh volume self-check.
const VOLUME_REL_TOL: f64 = 1e-9;
/// Relative residual target of the conjugate-gradient solve.
const CG_REL_TOL: f64 = 1e-12;
/// Largest accepted relative energy-balance error of the thermal solution.
const ENERGY_REL_TOL: f64 = 1e-6;

/// One mounting hole, positioned by its centre in board coordinates (board
/// lower-left corner at the origin).
#[derive(Debug, Clone, PartialEq)]
pub struct MountingHoleSpec {
    pub x_mm: f64,
    pub y_mm: f64,
    pub drill_mm: f64,
}

/// A rectangular keepout zone. `layer: None` keeps out both sides.
#[derive(Debug, Clone, PartialEq)]
pub struct KeepoutSpec {
    pub min_x_mm: f64,
    pub min_y_mm: f64,
    pub max_x_mm: f64,
    pub max_y_mm: f64,
    pub layer: Option<Layer>,
}

/// A pad on a component, relative to its centre before rotation.
///
/// Leaving `drill_mm`, `layers` and `shape` as `None` describes a rectangular
/// SMD pad (`width_mm x height_mm`) on the component's mounting side.
#[derive(Debug, Clone, PartialEq)]
pub struct PadSpec {
    pub pin: String,
    pub rel_x_mm: f64,
    pub rel_y_mm: f64,
    pub width_mm: f64,
    pub height_mm: f64,
    /// Optional finished drill diameter in millimetres (`None` for SMD pads).
    pub drill_mm: Option<f64>,
    /// Optional copper-layer span (`None` defaults to a single-sided pad on
    /// the component's mounting side).
    pub layers: Option<PadLayers>,
    /// Optional explicit pad shape (`None` defaults to `PadShape::Rect` with
    /// `width_mm` and `height_mm`).
    pub shape: Option<PadShape>,
}

/// A placed component with a rectangular body and a thermal load.
#[derive(Debug, Clone, PartialEq)]
pub struct ComponentSpec {
    pub refdes: String,
    pub x_mm: f64,
    pub y_mm: f64,
    /// One of `0`, `90`, `180` or `270`.
    pub rotation_deg: f64,
    pub side: Layer,
    /// Body extent along x before rotation.
    pub body_width_mm: f64,
    /// Body extent along y before rotation.
    pub body_depth_mm: f64,
    /// Body height above (top side) or below (bottom side) the board.
    pub height_mm: f64,
    /// Steady-state power dissipated in the body, in watts.
    pub power_w: f64,
    pub pads: Vec<PadSpec>,
}

/// A net connecting component pins and carrying a DC current.
#[derive(Debug, Clone, PartialEq)]
pub struct NetSpec {
    pub name: String,
    /// `(refdes, pin)` pairs.
    pub pins: Vec<(String, String)>,
    /// DC current in amperes, applied to every trace segment of the net.
    pub current_a: f64,
}

/// A routed trace polyline on one copper layer.
#[derive(Debug, Clone, PartialEq)]
pub struct TraceSpec {
    pub net: String,
    pub layer: Layer,
    pub points_mm: Vec<[f64; 2]>,
    pub width_mm: f64,
}

/// A plated through-hole via connecting top and bottom copper layers on a net.
///
/// Vias are included in the generated `eda_pcb::PcbBoard` and checked by DRC
/// (connectivity, drill size, annular ring, clearances and keepouts); vertical
/// heat flow through vias is ignored in the 2D thermal solver.
#[derive(Debug, Clone, PartialEq)]
pub struct ViaSpec {
    pub net: String,
    pub x_mm: f64,
    pub y_mm: f64,
    pub pad_diameter_mm: f64,
    pub drill_mm: f64,
}

/// Enclosure keepout volume around the board.
#[derive(Debug, Clone, PartialEq)]
pub struct EnclosureSpec {
    /// Gap between the board edge and the enclosure side walls.
    pub wall_clearance_mm: f64,
    /// Space between the board top surface and the lid.
    pub top_clearance_mm: f64,
    /// Space between the board bottom surface and the floor.
    pub bottom_clearance_mm: f64,
    /// Radial clearance kept free around each mounting hole for the
    /// standoff and screw head.
    pub standoff_clearance_mm: f64,
}

/// Thermal model parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct ThermalSpec {
    pub ambient_c: f64,
    /// Convective film coefficient applied to both board faces, W/(m^2 K).
    pub convection_w_m2k: f64,
    /// In-plane conductivity of the bare laminate, W/(m K).
    pub board_conductivity_w_mk: f64,
    /// Thermal conductance from each mounting hole to the enclosure, W/K.
    pub mount_conductance_w_k: f64,
    /// Highest allowed component case temperature, deg C.
    pub max_component_temp_c: f64,
    /// IPC-2221 allowed trace temperature rise, deg C (10..=100).
    pub max_trace_rise_c: f64,
    pub grid_nx: usize,
    pub grid_ny: usize,
}

/// Full description of one bridge run.
#[derive(Debug, Clone, PartialEq)]
pub struct EdaThermalBridgeSpec {
    /// `[A-Za-z0-9_-]{1,64}`; used verbatim in paths and URIs.
    pub name: String,
    pub board_width_mm: f64,
    pub board_height_mm: f64,
    pub board_thickness_mm: f64,
    /// Copper weight of both layers, oz/ft^2 (0.5..=3.0).
    pub copper_oz: f64,
    /// Minimum copper-to-copper clearance enforced by DRC.
    pub clearance_mm: f64,
    /// Minimum trace width enforced by DRC.
    pub min_trace_width_mm: f64,
    /// Optional full `eda_pcb::DesignRules` override (drill, annular ring,
    /// edge clearance, orphan-trace checking). When `None`, defaults to
    /// `DesignRules::default()` with `min_clearance_mm` and
    /// `min_trace_width_mm` populated from the fields above.
    pub design_rules: Option<DesignRules>,
    pub mounting_holes: Vec<MountingHoleSpec>,
    pub keepouts: Vec<KeepoutSpec>,
    pub components: Vec<ComponentSpec>,
    pub nets: Vec<NetSpec>,
    pub traces: Vec<TraceSpec>,
    pub vias: Vec<ViaSpec>,
    pub enclosure: EnclosureSpec,
    pub thermal: ThermalSpec,
}

/// Every failure mode of the bridge. Nothing is written or published when
/// any of them is returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EdaThermalBridgeError {
    /// The spec failed validation.
    InvalidSpec(String),
    /// `eda_pcb` rejected the board or a check could not run.
    Eda(String),
    /// Mesh generation or its self-check failed.
    Geometry(String),
    /// The thermal solve failed or violated its energy balance.
    Thermal(String),
    /// Heatmap encoding failed.
    Render(String),
    /// Writing an artifact failed.
    Io { path: String, message: String },
    /// Publishing into the asset database failed.
    AssetDb(String),
}

impl fmt::Display for EdaThermalBridgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(m) => write!(f, "invalid thermal bridge spec: {m}"),
            Self::Eda(m) => write!(f, "EDA stage failed: {m}"),
            Self::Geometry(m) => write!(f, "enclosure mesh failed: {m}"),
            Self::Thermal(m) => write!(f, "thermal solve failed: {m}"),
            Self::Render(m) => write!(f, "heatmap render failed: {m}"),
            Self::Io { path, message } => write!(f, "cannot write `{path}`: {message}"),
            Self::AssetDb(m) => write!(f, "asset database publish failed: {m}"),
        }
    }
}

impl std::error::Error for EdaThermalBridgeError {}

type BridgeResult<T> = Result<T, EdaThermalBridgeError>;

/// A finished body: summary, vertices and triangles.
type BodyMesh = (MeshBody, Vec<Vec3>, Vec<[usize; 3]>);

fn invalid(msg: impl Into<String>) -> EdaThermalBridgeError {
    EdaThermalBridgeError::InvalidSpec(msg.into())
}

/// One DRC violation reported by `eda_pcb::run_drc`.
#[derive(Debug, Clone, PartialEq)]
pub struct DrcFinding {
    pub kind: DrcViolationKind,
    pub layer: Option<Layer>,
    pub location_mm: [f64; 2],
    pub measured_mm: f64,
    pub required_mm: f64,
    pub detail: String,
}

/// DRC outcome of the generated board.
#[derive(Debug, Clone, PartialEq)]
pub struct DrcSummary {
    pub passed: bool,
    pub routed_nets: usize,
    pub total_nets: usize,
    pub violations: Vec<DrcFinding>,
}

impl DrcSummary {
    /// Number of violations of `kind`.
    pub fn count(&self, kind: DrcViolationKind) -> usize {
        self.violations.iter().filter(|v| v.kind == kind).count()
    }
}

/// IPC-2221 evaluation of one trace segment.
#[derive(Debug, Clone, PartialEq)]
pub struct TraceAmpacity {
    /// Index into `PcbBoard::traces`.
    pub segment_index: usize,
    /// Index into [`EdaThermalBridgeSpec::traces`].
    pub trace_index: usize,
    pub net: String,
    pub layer: Layer,
    pub width_mm: f64,
    pub length_mm: f64,
    pub current_a: f64,
    /// Width needed for `current_a` at the allowed rise (`None` at 0 A).
    pub required_width_mm: Option<f64>,
    /// Current the actual width carries at the allowed rise (`None` when it
    /// exceeds the IPC-2221 validity range).
    pub max_current_a: Option<f64>,
    pub resistance_ohm: f64,
    pub voltage_drop_v: f64,
    pub joule_w: f64,
    pub within_rating: bool,
}

/// Segment flagged by `eda_pcb::check_trace_currents`.
#[derive(Debug, Clone, PartialEq)]
pub struct AmpacityViolation {
    pub segment_index: usize,
    pub net: String,
    pub width_mm: f64,
    pub required_width_mm: f64,
}

/// Mechanical enclosure / keepout finding kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EnclosureFindingKind {
    /// Component taller than the lid or floor clearance.
    ComponentTooTall,
    /// Component body inside a mounting-hole standoff clearance.
    ComponentInMountingClearance,
    /// Component body overlapping a keepout zone on its side.
    ComponentInKeepout,
    /// Trace copper inside a mounting-hole standoff clearance.
    TraceInMountingClearance,
}

impl EnclosureFindingKind {
    /// Stable identifier used in reports.
    pub const fn id(self) -> &'static str {
        match self {
            Self::ComponentTooTall => "component_too_tall",
            Self::ComponentInMountingClearance => "component_in_mounting_clearance",
            Self::ComponentInKeepout => "component_in_keepout",
            Self::TraceInMountingClearance => "trace_in_mounting_clearance",
        }
    }
}

/// One mechanical enclosure / keepout finding.
#[derive(Debug, Clone, PartialEq)]
pub struct EnclosureFinding {
    pub kind: EnclosureFindingKind,
    /// Refdes, or `trace<N>` for trace findings.
    pub subject: String,
    pub detail: String,
}

/// One closed body of the enclosure OBJ.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshBody {
    pub name: String,
    pub vertices: usize,
    pub triangles: usize,
    pub watertight: bool,
    pub euler_characteristic: i128,
    pub volume_mm3: f64,
}

/// Summary of the generated PCB + enclosure keepout OBJ.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshSummary {
    pub bodies: Vec<MeshBody>,
    pub total_vertices: usize,
    pub total_triangles: usize,
    /// `[min_x, min_y, min_z, max_x, max_y, max_z]` of the enclosure keepout
    /// volume, in millimetres.
    pub enclosure_bounds_mm: [f64; 6],
}

/// Thermal result for one component.
#[derive(Debug, Clone, PartialEq)]
pub struct ComponentThermal {
    pub refdes: String,
    pub power_w: f64,
    pub max_temp_c: f64,
    pub mean_temp_c: f64,
    pub rise_c: f64,
    pub over_limit: bool,
}

/// The solved temperature field: `nx x ny` cell-centred samples, row-major
/// with `j = 0` along the board's `y = 0` edge.
#[derive(Debug, Clone, PartialEq)]
pub struct ThermalField {
    pub nx: usize,
    pub ny: usize,
    pub cell_width_mm: f64,
    pub cell_height_mm: f64,
    pub temps_c: Vec<f64>,
}

impl ThermalField {
    /// Temperature of cell `(i, j)`.
    pub fn at(&self, i: usize, j: usize) -> f64 {
        self.temps_c[j * self.nx + i]
    }

    /// Board coordinates of the centre of cell `(i, j)`, in millimetres.
    pub fn cell_center_mm(&self, i: usize, j: usize) -> [f64; 2] {
        [
            (i as f64 + 0.5) * self.cell_width_mm,
            (j as f64 + 0.5) * self.cell_height_mm,
        ]
    }
}

/// Thermal solve summary.
#[derive(Debug, Clone, PartialEq)]
pub struct ThermalSummary {
    pub ambient_c: f64,
    pub min_c: f64,
    pub max_c: f64,
    pub mean_c: f64,
    pub hotspot_mm: [f64; 2],
    pub component_power_w: f64,
    pub trace_joule_w: f64,
    pub total_power_w: f64,
    /// Heat leaving through convection and mounts, in watts.
    pub heat_out_w: f64,
    pub energy_balance_rel_error: f64,
    pub cg_iterations: usize,
    /// Whether via heat flow (through-board conduction and via Joule heating)
    /// is modelled in the 2D thermal solver. Currently `false` (vias are
    /// preserved for PCB DRC and board reporting, while via heat flow is
    /// ignored by the 2D in-plane solver).
    pub via_heat_flow_modelled: bool,
    /// Components sorted by descending peak temperature, then refdes.
    pub components: Vec<ComponentThermal>,
}

/// One published artifact.
#[derive(Debug, Clone, PartialEq)]
pub struct BridgeArtifact {
    /// Stable role (`board`, `mesh`, `drc`, `heatmap`, `hotspots_json`,
    /// `hotspots_csv`, `manifest`).
    pub role: &'static str,
    pub uri: String,
    pub path: PathBuf,
    pub asset_id: AssetId,
    pub kind: AssetKind,
    pub sha256: String,
    pub byte_len: usize,
}

/// Everything produced by one bridge run.
#[derive(Debug, Clone, PartialEq)]
pub struct EdaThermalBridgeReport {
    pub name: String,
    pub out_dir: PathBuf,
    pub board: PcbBoard,
    pub drc: DrcSummary,
    pub trace_ampacity: Vec<TraceAmpacity>,
    pub ampacity_violations: Vec<AmpacityViolation>,
    pub enclosure_findings: Vec<EnclosureFinding>,
    pub mesh: MeshSummary,
    pub thermal: ThermalSummary,
    pub field: ThermalField,
    pub heatmap_size: (u32, u32),
    pub heatmap_rgba: Vec<u8>,
    pub artifacts: Vec<BridgeArtifact>,
    /// DRC clean, all traces within rating, no enclosure findings and every
    /// component under its temperature limit.
    pub passed: bool,
}

impl EdaThermalBridgeReport {
    /// The artifact with `role`, if published.
    pub fn artifact(&self, role: &str) -> Option<&BridgeArtifact> {
        self.artifacts.iter().find(|a| a.role == role)
    }
}

/// AssetDb URI prefix for a bridge name.
pub fn bridge_uri_prefix(name: &str) -> String {
    format!("{URI_PREFIX}/{name}")
}

// ---------------------------------------------------------------- validation

/// Rejects empty, over-long, path-like or non-portable names.
pub fn validate_bridge_name(name: &str) -> BridgeResult<()> {
    if name.is_empty() || name.len() > MAX_NAME_LEN {
        return Err(invalid(format!("name must be 1..={MAX_NAME_LEN} bytes")));
    }
    if name.contains("..") || name.contains('/') || name.contains('\\') {
        return Err(invalid(format!("name {name:?} must not contain a path")));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(invalid(format!(
            "name {name:?} may only use ASCII letters, digits, '_' and '-'"
        )));
    }
    Ok(())
}

fn validate_ident(what: &str, s: &str) -> BridgeResult<()> {
    if s.is_empty() || s.len() > MAX_IDENT_LEN {
        return Err(invalid(format!("{what} must be 1..={MAX_IDENT_LEN} bytes")));
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+'))
    {
        return Err(invalid(format!(
            "{what} {s:?} may only use ASCII letters, digits, '_', '-' and '+'"
        )));
    }
    Ok(())
}

fn finite(what: &str, v: f64) -> BridgeResult<f64> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(invalid(format!("{what} must be finite (got {v})")))
    }
}

fn in_range(what: &str, v: f64, lo: f64, hi: f64) -> BridgeResult<()> {
    finite(what, v)?;
    if !(lo..=hi).contains(&v) {
        return Err(invalid(format!("{what} {v} outside {lo}..={hi}")));
    }
    Ok(())
}

fn positive_up_to(what: &str, v: f64, hi: f64) -> BridgeResult<()> {
    finite(what, v)?;
    if v <= 0.0 || v > hi {
        return Err(invalid(format!("{what} {v} must be in (0, {hi}]")));
    }
    Ok(())
}

fn quarter_turns(rotation_deg: f64) -> Option<u8> {
    [0.0, 90.0, 180.0, 270.0]
        .iter()
        .position(|r| (rotation_deg - r).abs() <= 1e-9)
        .and_then(|q| u8::try_from(q).ok())
}

impl ComponentSpec {
    /// Body footprint `[min_x, min_y, max_x, max_y]` after rotation.
    pub fn body_rect_mm(&self) -> [f64; 4] {
        let (w, d) = match quarter_turns(self.rotation_deg) {
            Some(1 | 3) => (self.body_depth_mm, self.body_width_mm),
            _ => (self.body_width_mm, self.body_depth_mm),
        };
        [
            self.x_mm - w / 2.0,
            self.y_mm - d / 2.0,
            self.x_mm + w / 2.0,
            self.y_mm + d / 2.0,
        ]
    }
}

impl EdaThermalBridgeSpec {
    /// Half edge of the square board region reserved around mounting hole
    /// `hole` (drill radius plus standoff clearance).
    pub fn standoff_radius_mm(&self, hole: &MountingHoleSpec) -> f64 {
        hole.drill_mm / 2.0 + self.enclosure.standoff_clearance_mm
    }

    /// Strict, fail-closed validation of every field.
    pub fn validate(&self) -> BridgeResult<()> {
        validate_bridge_name(&self.name)?;
        let (w, h) = (self.board_width_mm, self.board_height_mm);
        in_range("board_width_mm", w, MIN_BOARD_DIM_MM, MAX_BOARD_DIM_MM)?;
        in_range("board_height_mm", h, MIN_BOARD_DIM_MM, MAX_BOARD_DIM_MM)?;
        let (tlo, thi) = BOARD_THICKNESS_RANGE_MM;
        in_range("board_thickness_mm", self.board_thickness_mm, tlo, thi)?;
        in_range("copper_oz", self.copper_oz, 0.5, 3.0)?;
        positive_up_to("clearance_mm", self.clearance_mm, MAX_RULE_MM)?;
        positive_up_to("min_trace_width_mm", self.min_trace_width_mm, MAX_RULE_MM)?;
        self.validate_design_rules()?;

        let e = &self.enclosure;
        in_range(
            "enclosure.wall_clearance_mm",
            e.wall_clearance_mm,
            0.0,
            100.0,
        )?;
        positive_up_to("enclosure.top_clearance_mm", e.top_clearance_mm, 500.0)?;
        positive_up_to(
            "enclosure.bottom_clearance_mm",
            e.bottom_clearance_mm,
            500.0,
        )?;
        positive_up_to(
            "enclosure.standoff_clearance_mm",
            e.standoff_clearance_mm,
            50.0,
        )?;

        let t = &self.thermal;
        in_range("thermal.ambient_c", t.ambient_c, -55.0, 125.0)?;
        positive_up_to("thermal.convection_w_m2k", t.convection_w_m2k, 1000.0)?;
        positive_up_to(
            "thermal.board_conductivity_w_mk",
            t.board_conductivity_w_mk,
            500.0,
        )?;
        in_range(
            "thermal.mount_conductance_w_k",
            t.mount_conductance_w_k,
            0.0,
            100.0,
        )?;
        in_range(
            "thermal.max_component_temp_c",
            t.max_component_temp_c,
            -55.0,
            200.0,
        )?;
        if t.max_component_temp_c <= t.ambient_c {
            return Err(invalid(format!(
                "thermal.max_component_temp_c {} must exceed ambient_c {}",
                t.max_component_temp_c, t.ambient_c
            )));
        }
        in_range("thermal.max_trace_rise_c", t.max_trace_rise_c, 10.0, 100.0)?;
        let (glo, ghi) = GRID_RANGE;
        for (axis, n) in [("grid_nx", t.grid_nx), ("grid_ny", t.grid_ny)] {
            if !(glo..=ghi).contains(&n) {
                return Err(invalid(format!("thermal.{axis} {n} outside {glo}..={ghi}")));
            }
        }

        self.validate_holes()?;
        self.validate_keepouts()?;
        let pins = self.validate_components()?;
        self.validate_nets_and_traces(&pins)
    }

    fn validate_design_rules(&self) -> BridgeResult<()> {
        let Some(rules) = &self.design_rules else {
            return Ok(());
        };
        positive_up_to(
            "design_rules.min_trace_width_mm",
            rules.min_trace_width_mm,
            MAX_RULE_MM,
        )?;
        positive_up_to(
            "design_rules.min_clearance_mm",
            rules.min_clearance_mm,
            MAX_RULE_MM,
        )?;
        if (rules.min_clearance_mm - self.clearance_mm).abs() > SNAP_MM {
            return Err(invalid(format!(
                "design_rules.min_clearance_mm {} does not match clearance_mm {}",
                rules.min_clearance_mm, self.clearance_mm
            )));
        }
        if (rules.min_trace_width_mm - self.min_trace_width_mm).abs() > SNAP_MM {
            return Err(invalid(format!(
                "design_rules.min_trace_width_mm {} does not match min_trace_width_mm {}",
                rules.min_trace_width_mm, self.min_trace_width_mm
            )));
        }
        positive_up_to("design_rules.min_drill_mm", rules.min_drill_mm, 20.0)?;
        in_range(
            "design_rules.min_annular_ring_mm",
            rules.min_annular_ring_mm,
            0.0,
            MAX_RULE_MM,
        )?;
        in_range(
            "design_rules.min_drill_to_copper_mm",
            rules.min_drill_to_copper_mm,
            0.0,
            MAX_RULE_MM,
        )?;
        in_range(
            "design_rules.min_drill_to_drill_mm",
            rules.min_drill_to_drill_mm,
            0.0,
            MAX_RULE_MM,
        )?;
        in_range(
            "design_rules.min_edge_clearance_mm",
            rules.min_edge_clearance_mm,
            0.0,
            MAX_RULE_MM,
        )?;
        Ok(())
    }

    fn validate_holes(&self) -> BridgeResult<()> {
        if self.mounting_holes.len() > MAX_MOUNTING_HOLES {
            return Err(invalid(format!(
                "at most {MAX_MOUNTING_HOLES} mounting holes are accepted"
            )));
        }
        let (w, h) = (self.board_width_mm, self.board_height_mm);
        let mut squares: Vec<[f64; 4]> = Vec::new();
        for (n, hole) in self.mounting_holes.iter().enumerate() {
            let what = format!("mounting_holes[{n}]");
            finite(&format!("{what}.x_mm"), hole.x_mm)?;
            finite(&format!("{what}.y_mm"), hole.y_mm)?;
            positive_up_to(&format!("{what}.drill_mm"), hole.drill_mm, 20.0)?;
            let s = self.standoff_radius_mm(hole);
            let sq = [hole.x_mm - s, hole.y_mm - s, hole.x_mm + s, hole.y_mm + s];
            if sq[0] <= SNAP_MM || sq[1] <= SNAP_MM || sq[2] >= w - SNAP_MM || sq[3] >= h - SNAP_MM
            {
                return Err(invalid(format!(
                    "{what} standoff clearance ({s} mm around ({}, {})) leaves the board",
                    hole.x_mm, hole.y_mm
                )));
            }
            if let Some(other) = squares.iter().position(|o| {
                sq[0] < o[2] + SNAP_MM
                    && o[0] < sq[2] + SNAP_MM
                    && sq[1] < o[3] + SNAP_MM
                    && o[1] < sq[3] + SNAP_MM
            }) {
                return Err(invalid(format!(
                    "{what} standoff clearance overlaps mounting_holes[{other}]"
                )));
            }
            squares.push(sq);
        }
        Ok(())
    }

    fn validate_keepouts(&self) -> BridgeResult<()> {
        if self.keepouts.len() > MAX_KEEPOUTS {
            return Err(invalid(format!(
                "at most {MAX_KEEPOUTS} keepouts are accepted"
            )));
        }
        for (n, k) in self.keepouts.iter().enumerate() {
            let what = format!("keepouts[{n}]");
            in_range(
                &format!("{what}.min_x_mm"),
                k.min_x_mm,
                0.0,
                self.board_width_mm,
            )?;
            in_range(
                &format!("{what}.max_x_mm"),
                k.max_x_mm,
                0.0,
                self.board_width_mm,
            )?;
            in_range(
                &format!("{what}.min_y_mm"),
                k.min_y_mm,
                0.0,
                self.board_height_mm,
            )?;
            in_range(
                &format!("{what}.max_y_mm"),
                k.max_y_mm,
                0.0,
                self.board_height_mm,
            )?;
            if k.min_x_mm >= k.max_x_mm || k.min_y_mm >= k.max_y_mm {
                return Err(invalid(format!(
                    "{what} must satisfy min < max on both axes"
                )));
            }
        }
        Ok(())
    }

    /// Returns every declared `(refdes, pin)`.
    fn validate_components(&self) -> BridgeResult<BTreeSet<(String, String)>> {
        if self.components.is_empty() || self.components.len() > MAX_COMPONENTS {
            return Err(invalid(format!(
                "components must hold 1..={MAX_COMPONENTS} entries"
            )));
        }
        let (w, h) = (self.board_width_mm, self.board_height_mm);
        let mut refdes = BTreeSet::new();
        let mut pins = BTreeSet::new();
        let mut total_power = 0.0;
        for (n, c) in self.components.iter().enumerate() {
            let what = format!("components[{n}]");
            validate_ident(&format!("{what}.refdes"), &c.refdes)?;
            if !refdes.insert(c.refdes.as_str()) {
                return Err(invalid(format!("duplicate refdes {:?}", c.refdes)));
            }
            in_range(&format!("{what}.x_mm"), c.x_mm, 0.0, w)?;
            in_range(&format!("{what}.y_mm"), c.y_mm, 0.0, h)?;
            finite(&format!("{what}.rotation_deg"), c.rotation_deg)?;
            if quarter_turns(c.rotation_deg).is_none() {
                return Err(invalid(format!(
                    "{what}.rotation_deg {} must be 0, 90, 180 or 270",
                    c.rotation_deg
                )));
            }
            positive_up_to(
                &format!("{what}.body_width_mm"),
                c.body_width_mm,
                MAX_BOARD_DIM_MM,
            )?;
            positive_up_to(
                &format!("{what}.body_depth_mm"),
                c.body_depth_mm,
                MAX_BOARD_DIM_MM,
            )?;
            positive_up_to(&format!("{what}.height_mm"), c.height_mm, 500.0)?;
            in_range(
                &format!("{what}.power_w"),
                c.power_w,
                0.0,
                MAX_COMPONENT_POWER_W,
            )?;
            total_power += c.power_w;
            let r = c.body_rect_mm();
            if r[0] < -SNAP_MM || r[1] < -SNAP_MM || r[2] > w + SNAP_MM || r[3] > h + SNAP_MM {
                return Err(invalid(format!(
                    "{what} ({}) body [{}, {}]..[{}, {}] leaves the board",
                    c.refdes, r[0], r[1], r[2], r[3]
                )));
            }
            if c.pads.is_empty() || c.pads.len() > MAX_PADS {
                return Err(invalid(format!(
                    "{what}.pads must hold 1..={MAX_PADS} pads"
                )));
            }
            for (p, pad) in c.pads.iter().enumerate() {
                let pw = format!("{what}.pads[{p}]");
                validate_ident(&format!("{pw}.pin"), &pad.pin)?;
                if !pins.insert((c.refdes.clone(), pad.pin.clone())) {
                    return Err(invalid(format!("duplicate pin {}.{}", c.refdes, pad.pin)));
                }
                in_range(&format!("{pw}.rel_x_mm"), pad.rel_x_mm, -100.0, 100.0)?;
                in_range(&format!("{pw}.rel_y_mm"), pad.rel_y_mm, -100.0, 100.0)?;
                positive_up_to(&format!("{pw}.width_mm"), pad.width_mm, 50.0)?;
                positive_up_to(&format!("{pw}.height_mm"), pad.height_mm, 50.0)?;
                if let Some(drill) = pad.drill_mm {
                    positive_up_to(&format!("{pw}.drill_mm"), drill, 20.0)?;
                }
                if let Some(shape) = pad.shape {
                    match shape {
                        PadShape::Circle { diameter_mm } => {
                            positive_up_to(&format!("{pw}.shape.diameter_mm"), diameter_mm, 50.0)?;
                        }
                        PadShape::Rect {
                            width_mm,
                            height_mm,
                        }
                        | PadShape::Oblong {
                            width_mm,
                            height_mm,
                        } => {
                            positive_up_to(&format!("{pw}.shape.width_mm"), width_mm, 50.0)?;
                            positive_up_to(&format!("{pw}.shape.height_mm"), height_mm, 50.0)?;
                        }
                    }
                }
            }
        }
        if total_power > MAX_TOTAL_POWER_W {
            return Err(invalid(format!(
                "total component power {total_power} W exceeds {MAX_TOTAL_POWER_W} W"
            )));
        }
        Ok(pins)
    }

    fn validate_nets_and_traces(&self, pins: &BTreeSet<(String, String)>) -> BridgeResult<()> {
        if self.nets.len() > MAX_NETS {
            return Err(invalid(format!("at most {MAX_NETS} nets are accepted")));
        }
        let mut names = BTreeSet::new();
        let mut used = BTreeSet::new();
        for (n, net) in self.nets.iter().enumerate() {
            let what = format!("nets[{n}]");
            validate_ident(&format!("{what}.name"), &net.name)?;
            if !names.insert(net.name.as_str()) {
                return Err(invalid(format!("duplicate net {:?}", net.name)));
            }
            in_range(
                &format!("{what}.current_a"),
                net.current_a,
                0.0,
                MAX_NET_CURRENT_A,
            )?;
            if net.pins.len() < 2 {
                return Err(invalid(format!("{what} needs at least two pins")));
            }
            for pin in &net.pins {
                if !pins.contains(pin) {
                    return Err(invalid(format!(
                        "{what} references unknown pin {}.{}",
                        pin.0, pin.1
                    )));
                }
                if !used.insert(pin) {
                    return Err(invalid(format!(
                        "pin {}.{} is on more than one net",
                        pin.0, pin.1
                    )));
                }
            }
        }
        if self.traces.len() > MAX_TRACES {
            return Err(invalid(format!("at most {MAX_TRACES} traces are accepted")));
        }
        let (w, h) = (self.board_width_mm, self.board_height_mm);
        for (n, t) in self.traces.iter().enumerate() {
            let what = format!("traces[{n}]");
            if !names.contains(t.net.as_str()) {
                return Err(invalid(format!(
                    "{what} references unknown net {:?}",
                    t.net
                )));
            }
            positive_up_to(&format!("{what}.width_mm"), t.width_mm, 20.0)?;
            if !(2..=MAX_TRACE_POINTS).contains(&t.points_mm.len()) {
                return Err(invalid(format!(
                    "{what} must have 2..={MAX_TRACE_POINTS} points"
                )));
            }
            for (p, pt) in t.points_mm.iter().enumerate() {
                in_range(&format!("{what}.points_mm[{p}].x"), pt[0], 0.0, w)?;
                in_range(&format!("{what}.points_mm[{p}].y"), pt[1], 0.0, h)?;
            }
            if t.points_mm.windows(2).any(|s| dist(s[0], s[1]) <= SNAP_MM) {
                return Err(invalid(format!("{what} has a zero-length segment")));
            }
        }
        if self.vias.len() > MAX_VIAS {
            return Err(invalid(format!("at most {MAX_VIAS} vias are accepted")));
        }
        for (n, v) in self.vias.iter().enumerate() {
            let what = format!("vias[{n}]");
            if !names.contains(v.net.as_str()) {
                return Err(invalid(format!(
                    "{what} references unknown net {:?}",
                    v.net
                )));
            }
            in_range(&format!("{what}.x_mm"), v.x_mm, 0.0, w)?;
            in_range(&format!("{what}.y_mm"), v.y_mm, 0.0, h)?;
            positive_up_to(&format!("{what}.pad_diameter_mm"), v.pad_diameter_mm, 50.0)?;
            positive_up_to(&format!("{what}.drill_mm"), v.drill_mm, 20.0)?;
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ board

fn eda_err(stage: &'static str) -> impl Fn(eda_pcb::EdaError) -> EdaThermalBridgeError {
    move |e| EdaThermalBridgeError::Eda(format!("{stage}: {e}"))
}

fn build_board(spec: &EdaThermalBridgeSpec) -> BridgeResult<PcbBoard> {
    let mut schematic = Schematic::new();
    for c in &spec.components {
        schematic
            .add_component(SchematicComponent {
                refdes: c.refdes.clone(),
                footprint: footprint_name(c),
                value: format!("{}W", fmt_num(c.power_w)),
                pins: c
                    .pads
                    .iter()
                    .map(|p| SchematicPin {
                        name: p.pin.clone(),
                        direction: PinDirection::Passive,
                    })
                    .collect(),
            })
            .map_err(eda_err("schematic component"))?;
    }
    for net in &spec.nets {
        schematic
            .add_net(SchematicNet {
                name: net.name.clone(),
                pins: net.pins.iter().map(|(r, p)| PinRef::new(r, p)).collect(),
            })
            .map_err(eda_err("schematic net"))?;
    }
    let netlist = compile_netlist(&schematic).map_err(eda_err("netlist"))?;
    let net_ids: BTreeMap<&str, NetId> = netlist
        .nets
        .iter()
        .map(|n| (n.name.as_str(), n.id))
        .collect();

    let mut board = PcbBoard::new(spec.board_width_mm, spec.board_height_mm, netlist.clone())
        .map_err(eda_err("board"))?;
    board.attach_schematic_metadata(&schematic);
    for c in &spec.components {
        let default_layers = match c.side {
            Layer::TopCopper => PadLayers::TopOnly,
            Layer::BottomCopper => PadLayers::BottomOnly,
        };
        board
            .add_placement(FootprintPlacement {
                refdes: c.refdes.clone(),
                x_mm: c.x_mm,
                y_mm: c.y_mm,
                rotation_deg: c.rotation_deg,
                side: c.side,
                pads: c
                    .pads
                    .iter()
                    .map(|p| PadDef {
                        pin: p.pin.clone(),
                        rel_x_mm: p.rel_x_mm,
                        rel_y_mm: p.rel_y_mm,
                        shape: p.shape.unwrap_or(PadShape::Rect {
                            width_mm: p.width_mm,
                            height_mm: p.height_mm,
                        }),
                        drill_mm: p.drill_mm,
                        layers: p.layers.unwrap_or(default_layers),
                    })
                    .collect(),
            })
            .map_err(eda_err("placement"))?;
    }
    for hole in &spec.mounting_holes {
        board
            .add_mounting_hole(MountingHole {
                x_mm: hole.x_mm,
                y_mm: hole.y_mm,
                drill_mm: hole.drill_mm,
            })
            .map_err(eda_err("mounting hole"))?;
    }
    for k in &spec.keepouts {
        board
            .add_keepout(KeepoutZone {
                min_x_mm: k.min_x_mm,
                min_y_mm: k.min_y_mm,
                max_x_mm: k.max_x_mm,
                max_y_mm: k.max_y_mm,
                layer: k.layer,
            })
            .map_err(eda_err("keepout"))?;
    }
    for t in &spec.traces {
        let net_id = *net_ids
            .get(t.net.as_str())
            .ok_or_else(|| invalid(format!("trace references unknown net {:?}", t.net)))?;
        for seg in t.points_mm.windows(2) {
            board.traces.push(TraceSegment {
                net_id,
                layer: t.layer,
                start: seg[0],
                end: seg[1],
                width_mm: t.width_mm,
            });
        }
    }
    for v in &spec.vias {
        let net_id = *net_ids
            .get(v.net.as_str())
            .ok_or_else(|| invalid(format!("via references unknown net {:?}", v.net)))?;
        board.vias.push(Via {
            net_id,
            x_mm: v.x_mm,
            y_mm: v.y_mm,
            pad_diameter_mm: v.pad_diameter_mm,
            drill_mm: v.drill_mm,
        });
    }
    // Validates net ownership and every pad end to end.
    board.resolved_pads().map_err(eda_err("pad resolution"))?;
    Ok(board)
}

fn footprint_name(c: &ComponentSpec) -> String {
    format!(
        "BODY_{}x{}x{}",
        fmt_num(c.body_width_mm),
        fmt_num(c.body_depth_mm),
        fmt_num(c.height_mm)
    )
}

fn run_board_drc(spec: &EdaThermalBridgeSpec, board: &PcbBoard) -> BridgeResult<DrcSummary> {
    let rules = spec.design_rules.clone().unwrap_or_else(|| DesignRules {
        min_trace_width_mm: spec.min_trace_width_mm,
        min_clearance_mm: spec.clearance_mm,
        ..DesignRules::default()
    });
    let report = run_drc(board, &rules).map_err(eda_err("DRC"))?;
    Ok(DrcSummary {
        passed: report.passed,
        routed_nets: report.routed_nets,
        total_nets: report.total_nets,
        violations: report
            .violations
            .into_iter()
            .map(|v| DrcFinding {
                kind: v.kind,
                layer: v.layer,
                location_mm: v.location_mm,
                measured_mm: v.measured_mm,
                required_mm: v.required_mm,
                detail: v.detail,
            })
            .collect(),
    })
}

/// `(spec trace index)` for every board segment, in board order.
fn segment_owners(spec: &EdaThermalBridgeSpec) -> Vec<usize> {
    spec.traces
        .iter()
        .enumerate()
        .flat_map(|(n, t)| std::iter::repeat_n(n, t.points_mm.len() - 1))
        .collect()
}

fn evaluate_ampacity(
    spec: &EdaThermalBridgeSpec,
    board: &PcbBoard,
) -> BridgeResult<(Vec<TraceAmpacity>, Vec<AmpacityViolation>)> {
    let owners = segment_owners(spec);
    let currents: BTreeMap<&str, f64> = spec
        .nets
        .iter()
        .map(|n| (n.name.as_str(), n.current_a))
        .collect();
    let oz = spec.copper_oz;
    let rise = spec.thermal.max_trace_rise_c;
    let amp_err = |e: trace_ampacity::AmpacityError| {
        EdaThermalBridgeError::Eda(format!("trace ampacity: {e}"))
    };
    let mut rows = Vec::with_capacity(board.traces.len());
    for (segment_index, (seg, &trace_index)) in board.traces.iter().zip(&owners).enumerate() {
        let tspec = &spec.traces[trace_index];
        let current_a = currents.get(tspec.net.as_str()).copied().unwrap_or(0.0);
        let length_mm = dist(seg.start, seg.end);
        let width_mil = trace_ampacity::mm_to_mil(seg.width_mm);
        // Both copper layers of a two-layer board are external layers.
        let required_width_mm = if current_a > 0.0 {
            Some(trace_ampacity::mil_to_mm(
                trace_ampacity::required_width_mil(AmpLayer::External, current_a, oz, rise)
                    .map_err(amp_err)?,
            ))
        } else {
            None
        };
        let max_current_a =
            trace_ampacity::max_current(AmpLayer::External, width_mil, oz, rise).ok();
        let resistance_ohm = trace_ampacity::dc_resistance_ohm(
            &AmpTrace {
                width_mil,
                thickness_oz: oz,
                length_mm,
            },
            spec.thermal.ambient_c,
        )
        .map_err(amp_err)?;
        let voltage_drop_v = current_a * resistance_ohm;
        let joule_w = current_a * current_a * resistance_ohm;
        let within_rating = required_width_mm.is_none_or(|req| seg.width_mm >= req);
        rows.push(TraceAmpacity {
            segment_index,
            trace_index,
            net: tspec.net.clone(),
            layer: seg.layer,
            width_mm: seg.width_mm,
            length_mm,
            current_a,
            required_width_mm,
            max_current_a,
            resistance_ohm,
            voltage_drop_v,
            joule_w,
            within_rating,
        });
    }

    let stackup =
        Stackup::new([oz, oz], spec.board_thickness_mm, 4.5).map_err(eda_err("stackup"))?;
    let net_names: BTreeMap<NetId, &str> = board
        .netlist
        .nets
        .iter()
        .map(|n| (n.id, n.name.as_str()))
        .collect();
    let net_currents: BTreeMap<NetId, f64> = board
        .netlist
        .nets
        .iter()
        .filter_map(|n| currents.get(n.name.as_str()).map(|&a| (n.id, a)))
        .collect();
    let violations = check_trace_currents(board, &stackup, &net_currents, rise)
        .into_iter()
        .map(|v| AmpacityViolation {
            segment_index: v.trace_index,
            net: net_names.get(&v.net).copied().unwrap_or("?").to_string(),
            width_mm: v.width_mm,
            required_width_mm: v.required_width_mm,
        })
        .collect();
    Ok((rows, violations))
}

fn dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn point_segment_distance(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    dist(p, [a[0] + t * dx, a[1] + t * dy])
}

fn rect_point_distance(r: [f64; 4], p: [f64; 2]) -> f64 {
    let dx = (r[0] - p[0]).max(0.0).max(p[0] - r[2]);
    let dy = (r[1] - p[1]).max(0.0).max(p[1] - r[3]);
    dx.hypot(dy)
}

fn check_enclosure(spec: &EdaThermalBridgeSpec) -> Vec<EnclosureFinding> {
    let e = &spec.enclosure;
    let mut out = Vec::new();
    for c in &spec.components {
        let limit = match c.side {
            Layer::TopCopper => e.top_clearance_mm,
            Layer::BottomCopper => e.bottom_clearance_mm,
        };
        if c.height_mm > limit {
            out.push(EnclosureFinding {
                kind: EnclosureFindingKind::ComponentTooTall,
                subject: c.refdes.clone(),
                detail: format!(
                    "height {} mm exceeds the {} mm enclosure clearance on its side",
                    fmt_num(c.height_mm),
                    fmt_num(limit)
                ),
            });
        }
        let r = c.body_rect_mm();
        for (n, hole) in spec.mounting_holes.iter().enumerate() {
            let rs = spec.standoff_radius_mm(hole);
            let d = rect_point_distance(r, [hole.x_mm, hole.y_mm]);
            if d < rs {
                out.push(EnclosureFinding {
                    kind: EnclosureFindingKind::ComponentInMountingClearance,
                    subject: c.refdes.clone(),
                    detail: format!(
                        "body is {} mm from mounting hole {n}; standoff clearance is {} mm",
                        fmt_num(d),
                        fmt_num(rs)
                    ),
                });
            }
        }
        for (n, k) in spec.keepouts.iter().enumerate() {
            if k.layer.is_some_and(|l| l != c.side) {
                continue;
            }
            if r[0] < k.max_x_mm && k.min_x_mm < r[2] && r[1] < k.max_y_mm && k.min_y_mm < r[3] {
                out.push(EnclosureFinding {
                    kind: EnclosureFindingKind::ComponentInKeepout,
                    subject: c.refdes.clone(),
                    detail: format!("body overlaps keepout {n}"),
                });
            }
        }
    }
    for (n, t) in spec.traces.iter().enumerate() {
        for (h, hole) in spec.mounting_holes.iter().enumerate() {
            let rs = spec.standoff_radius_mm(hole);
            let d = t
                .points_mm
                .windows(2)
                .map(|s| point_segment_distance([hole.x_mm, hole.y_mm], s[0], s[1]))
                .fold(f64::INFINITY, f64::min)
                - t.width_mm / 2.0;
            if d < rs {
                out.push(EnclosureFinding {
                    kind: EnclosureFindingKind::TraceInMountingClearance,
                    subject: format!("trace{n}"),
                    detail: format!(
                        "net {} copper is {} mm from mounting hole {h}; standoff clearance is {} mm",
                        t.net,
                        fmt_num(d),
                        fmt_num(rs)
                    ),
                });
            }
        }
    }
    out
}

// ------------------------------------------------------------------- mesh

/// Indexed triangle soup of one body under construction.
#[derive(Default)]
struct BodyBuilder {
    vertices: Vec<Vec3>,
    lookup: BTreeMap<[u64; 3], usize>,
    triangles: Vec<[usize; 3]>,
}

impl BodyBuilder {
    fn vertex(&mut self, x: f64, y: f64, z: f64) -> usize {
        let key = [x.to_bits(), y.to_bits(), z.to_bits()];
        if let Some(&i) = self.lookup.get(&key) {
            return i;
        }
        let i = self.vertices.len();
        self.vertices.push(Vec3::new(x, y, z));
        self.lookup.insert(key, i);
        i
    }

    /// Adds a planar triangle at height `z`, oriented so its normal points
    /// up (`up = true`) or down.
    fn flat_tri(
        &mut self,
        a: [f64; 2],
        b: [f64; 2],
        c: [f64; 2],
        z: f64,
        up: bool,
    ) -> BridgeResult<()> {
        let area2 = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if area2.abs() <= 1e-12 {
            return Err(EdaThermalBridgeError::Geometry(format!(
                "degenerate triangle at ({}, {})",
                a[0], a[1]
            )));
        }
        let (ia, ib, ic) = (
            self.vertex(a[0], a[1], z),
            self.vertex(b[0], b[1], z),
            self.vertex(c[0], c[1], z),
        );
        if (area2 > 0.0) == up {
            self.triangles.push([ia, ib, ic]);
        } else {
            self.triangles.push([ia, ic, ib]);
        }
        Ok(())
    }

    /// Adds a vertical wall quad along `a -> b` whose outward normal is
    /// `(b - a) x z` (to the right of the travel direction).
    fn wall(&mut self, a: [f64; 2], b: [f64; 2], z0: f64, z1: f64) {
        let a0 = self.vertex(a[0], a[1], z0);
        let b0 = self.vertex(b[0], b[1], z0);
        let a1 = self.vertex(a[0], a[1], z1);
        let b1 = self.vertex(b[0], b[1], z1);
        self.triangles.push([a0, b0, b1]);
        self.triangles.push([a0, b1, a1]);
    }

    /// Fans a convex CCW polygon at height `z` around its centroid.
    fn convex_cap(&mut self, ring: &[[f64; 2]], z: f64, up: bool) -> BridgeResult<()> {
        if ring.len() == 4 {
            self.flat_tri(ring[0], ring[1], ring[2], z, up)?;
            return self.flat_tri(ring[0], ring[2], ring[3], z, up);
        }
        let n = ring.len() as f64;
        let c = [
            ring.iter().map(|p| p[0]).sum::<f64>() / n,
            ring.iter().map(|p| p[1]).sum::<f64>() / n,
        ];
        for (k, &a) in ring.iter().enumerate() {
            self.flat_tri(c, a, ring[(k + 1) % ring.len()], z, up)?;
        }
        Ok(())
    }

    fn finish(
        self,
        name: String,
        expected_euler: i128,
        expected_volume: f64,
    ) -> BridgeResult<BodyMesh> {
        let mesh = Mesh::from_triangles(self.vertices.clone(), &self.triangles)
            .map_err(|e| EdaThermalBridgeError::Geometry(format!("{name}: {e}")))?;
        let watertight = mesh.is_watertight();
        let euler = mesh.euler_characteristic();
        let volume = signed_volume(&self.vertices, &self.triangles);
        if !watertight {
            return Err(EdaThermalBridgeError::Geometry(format!(
                "{name} is not watertight"
            )));
        }
        if euler != expected_euler {
            return Err(EdaThermalBridgeError::Geometry(format!(
                "{name} Euler characteristic {euler} != {expected_euler}"
            )));
        }
        if !volume.is_finite()
            || (volume - expected_volume).abs() > VOLUME_REL_TOL * expected_volume.abs().max(1.0)
        {
            return Err(EdaThermalBridgeError::Geometry(format!(
                "{name} volume {volume} mm^3 != expected {expected_volume} mm^3"
            )));
        }
        Ok((
            MeshBody {
                name,
                vertices: self.vertices.len(),
                triangles: self.triangles.len(),
                watertight,
                euler_characteristic: euler,
                volume_mm3: volume,
            },
            self.vertices,
            self.triangles,
        ))
    }
}

fn signed_volume(v: &[Vec3], tris: &[[usize; 3]]) -> f64 {
    tris.iter()
        .map(|&[a, b, c]| v[a].dot(v[b].cross(v[c])))
        .sum::<f64>()
        / 6.0
}

fn polygon_area(radius: f64) -> f64 {
    0.5 * HOLE_SEGMENTS as f64 * radius * radius * (TAU / HOLE_SEGMENTS as f64).sin()
}

/// Exact polygon vertex `k` of radius `r` around `c`; axis-aligned vertices
/// are produced exactly.
fn ring_point(c: [f64; 2], r: f64, k: usize) -> [f64; 2] {
    match k % HOLE_SEGMENTS {
        0 => [c[0] + r, c[1]],
        4 => [c[0], c[1] + r],
        8 => [c[0] - r, c[1]],
        12 => [c[0], c[1] - r],
        k => {
            let a = TAU * k as f64 / HOLE_SEGMENTS as f64;
            [c[0] + r * a.cos(), c[1] + r * a.sin()]
        }
    }
}

/// Radial projection of polygon direction `k` onto the square of half edge
/// `s` around `c`; corners and edge midpoints are exact.
fn square_point(c: [f64; 2], s: f64, k: usize) -> [f64; 2] {
    match k % HOLE_SEGMENTS {
        2 => [c[0] + s, c[1] + s],
        6 => [c[0] - s, c[1] + s],
        10 => [c[0] - s, c[1] - s],
        14 => [c[0] + s, c[1] - s],
        0 => [c[0] + s, c[1]],
        4 => [c[0], c[1] + s],
        8 => [c[0] - s, c[1]],
        12 => [c[0], c[1] - s],
        k => {
            let a = TAU * k as f64 / HOLE_SEGMENTS as f64;
            let (cs, sn) = (a.cos(), a.sin());
            if cs.abs() >= sn.abs() {
                [c[0] + s * cs.signum(), c[1] + s * sn / cs.abs()]
            } else {
                [c[0] + s * cs / sn.abs(), c[1] + s * sn.signum()]
            }
        }
    }
}

/// Sorted, snapped coordinate list with merged near-duplicates.
fn snapped(mut v: Vec<f64>) -> Vec<f64> {
    v.sort_by(f64::total_cmp);
    let mut out: Vec<f64> = Vec::with_capacity(v.len());
    for x in v {
        if out.last().is_none_or(|&l| x - l > SNAP_MM) {
            out.push(x);
        }
    }
    out
}

fn snap_to(list: &[f64], x: f64) -> f64 {
    let i = list.partition_point(|&v| v < x - SNAP_MM);
    match list.get(i) {
        Some(&v) if (v - x).abs() <= SNAP_MM => v,
        _ => x,
    }
}

fn line_index(list: &[f64], x: f64) -> BridgeResult<usize> {
    let i = list.partition_point(|&v| v < x - SNAP_MM);
    match list.get(i) {
        Some(&v) if (v - x).abs() <= SNAP_MM => Ok(i),
        _ => Err(EdaThermalBridgeError::Geometry(format!(
            "coordinate {x} is not on a grid line"
        ))),
    }
}

/// Planar subdivision of the board face: grid lines through the board edges
/// and every standoff square, with the extra vertices lying on each line.
struct BoardGrid {
    xs: Vec<f64>,
    ys: Vec<f64>,
    /// Sorted y values of the vertices on vertical line `xs[i]`.
    vlines: Vec<Vec<f64>>,
    /// Sorted x values of the vertices on horizontal line `ys[j]`.
    hlines: Vec<Vec<f64>>,
}

impl BoardGrid {
    /// CCW boundary of the rectangle between grid lines `x[ia]..x[ib]`,
    /// `y[jc]..y[jd]`, including every vertex on its edges.
    fn boundary(&self, ia: usize, ib: usize, jc: usize, jd: usize) -> Vec<[f64; 2]> {
        let (x0, x1, y0, y1) = (self.xs[ia], self.xs[ib], self.ys[jc], self.ys[jd]);
        let span = |list: &[f64], lo: f64, hi: f64| -> Vec<f64> {
            let a = list.partition_point(|&v| v < lo);
            let b = list.partition_point(|&v| v <= hi);
            list[a..b].to_vec()
        };
        let mut ring = Vec::new();
        for x in span(&self.hlines[jc], x0, x1) {
            if x < x1 {
                ring.push([x, y0]);
            }
        }
        for y in span(&self.vlines[ib], y0, y1) {
            if y < y1 {
                ring.push([x1, y]);
            }
        }
        for x in span(&self.hlines[jd], x0, x1).into_iter().rev() {
            if x > x0 {
                ring.push([x, y1]);
            }
        }
        for y in span(&self.vlines[ia], y0, y1).into_iter().rev() {
            if y > y0 {
                ring.push([x0, y]);
            }
        }
        ring
    }
}

fn build_board_body(spec: &EdaThermalBridgeSpec) -> BridgeResult<BodyMesh> {
    let (w, h, t) = (
        spec.board_width_mm,
        spec.board_height_mm,
        spec.board_thickness_mm,
    );
    let holes: Vec<([f64; 2], f64, f64)> = spec
        .mounting_holes
        .iter()
        .map(|m| {
            (
                [m.x_mm, m.y_mm],
                m.drill_mm / 2.0,
                spec.standoff_radius_mm(m),
            )
        })
        .collect();

    let mut xs = vec![0.0, w];
    let mut ys = vec![0.0, h];
    for &(c, _, s) in &holes {
        xs.extend([c[0] - s, c[0] + s]);
        ys.extend([c[1] - s, c[1] + s]);
    }
    let xs = snapped(xs);
    let ys = snapped(ys);
    let mut vlines: Vec<Vec<f64>> = vec![ys.clone(); xs.len()];
    let mut hlines: Vec<Vec<f64>> = vec![xs.clone(); ys.len()];
    // Square index bounds and outer projection points per hole.
    let mut squares = Vec::with_capacity(holes.len());
    for &(c, _, s) in &holes {
        let ia = line_index(&xs, c[0] - s)?;
        let ib = line_index(&xs, c[0] + s)?;
        let jc = line_index(&ys, c[1] - s)?;
        let jd = line_index(&ys, c[1] + s)?;
        for k in 0..HOLE_SEGMENTS {
            if k % 4 == 2 {
                continue; // corners are grid nodes
            }
            let p = square_point(c, s, k);
            match k {
                15 | 0 | 1 => vlines[ib].push(p[1]),
                3..=5 => hlines[jd].push(p[0]),
                7..=9 => vlines[ia].push(p[1]),
                _ => hlines[jc].push(p[0]),
            }
        }
        squares.push((ia, ib, jc, jd));
    }
    let grid = BoardGrid {
        vlines: vlines.into_iter().map(snapped).collect(),
        hlines: hlines.into_iter().map(snapped).collect(),
        xs,
        ys,
    };

    let mut body = BodyBuilder::default();
    // Faces outside the standoff squares.
    for ja in 0..grid.ys.len() - 1 {
        for ia in 0..grid.xs.len() - 1 {
            let inside = squares
                .iter()
                .any(|&(a, b, c, d)| a <= ia && ia < b && c <= ja && ja < d);
            if inside {
                continue;
            }
            let ring = grid.boundary(ia, ia + 1, ja, ja + 1);
            body.convex_cap(&ring, t, true)?;
            body.convex_cap(&ring, 0.0, false)?;
        }
    }
    // Annulus between each standoff square and its drilled polygon, fanned
    // per 1/16 sector (each sector is a convex quadrilateral whose outer side
    // may carry extra collinear vertices).
    for (&(c, r, s), &(ia, ib, jc, jd)) in holes.iter().zip(&squares) {
        let ring = grid.boundary(ia, ib, jc, jd);
        let q_index = |k: usize| -> BridgeResult<usize> {
            let mut q = square_point(c, s, k);
            q = [snap_to(&grid.xs, q[0]), snap_to(&grid.ys, q[1])];
            ring.iter()
                .position(|p| dist(*p, q) <= 2.0 * SNAP_MM)
                .ok_or_else(|| {
                    EdaThermalBridgeError::Geometry(format!(
                        "standoff projection {k} missing from its ring"
                    ))
                })
        };
        let qs = (0..HOLE_SEGMENTS)
            .map(q_index)
            .collect::<BridgeResult<Vec<_>>>()?;
        for k in 0..HOLE_SEGMENTS {
            let p0 = ring_point(c, r, k);
            let p1 = ring_point(c, r, k + 1);
            let (start, end) = (qs[k], qs[(k + 1) % HOLE_SEGMENTS]);
            let mut j = start;
            while j != end {
                let next = (j + 1) % ring.len();
                for (z, up) in [(t, true), (0.0, false)] {
                    body.flat_tri(p0, ring[j], ring[next], z, up)?;
                }
                j = next;
            }
            for (z, up) in [(t, true), (0.0, false)] {
                body.flat_tri(p0, ring[end], p1, z, up)?;
            }
            // Hole wall faces the hole axis: travel the polygon clockwise.
            body.wall(p1, p0, 0.0, t);
        }
    }
    // Outer board edge.
    let outline = grid.boundary(0, grid.xs.len() - 1, 0, grid.ys.len() - 1);
    for (k, &a) in outline.iter().enumerate() {
        body.wall(a, outline[(k + 1) % outline.len()], 0.0, t);
    }

    let hole_area: f64 = holes.iter().map(|&(_, r, _)| polygon_area(r)).sum();
    let expected_volume = (w * h - hole_area) * t;
    let genus = i128::try_from(holes.len()).unwrap_or(i128::MAX);
    body.finish("pcb_board".to_string(), 2 - 2 * genus, expected_volume)
}

fn box_body(name: String, min: [f64; 3], max: [f64; 3]) -> BridgeResult<BodyMesh> {
    let mut b = BodyBuilder::default();
    let ring = [
        [min[0], min[1]],
        [max[0], min[1]],
        [max[0], max[1]],
        [min[0], max[1]],
    ];
    b.convex_cap(&ring, max[2], true)?;
    b.convex_cap(&ring, min[2], false)?;
    for (k, &a) in ring.iter().enumerate() {
        b.wall(a, ring[(k + 1) % ring.len()], min[2], max[2]);
    }
    let volume = (max[0] - min[0]) * (max[1] - min[1]) * (max[2] - min[2]);
    b.finish(name, 2, volume)
}

fn prism_body(name: String, c: [f64; 2], r: f64, z0: f64, z1: f64) -> BridgeResult<BodyMesh> {
    let mut b = BodyBuilder::default();
    let ring: Vec<[f64; 2]> = (0..HOLE_SEGMENTS).map(|k| ring_point(c, r, k)).collect();
    b.convex_cap(&ring, z1, true)?;
    b.convex_cap(&ring, z0, false)?;
    for (k, &a) in ring.iter().enumerate() {
        b.wall(a, ring[(k + 1) % ring.len()], z0, z1);
    }
    b.finish(name, 2, polygon_area(r) * (z1 - z0))
}

fn build_mesh(spec: &EdaThermalBridgeSpec) -> BridgeResult<(MeshSummary, String)> {
    let t = spec.board_thickness_mm;
    let e = &spec.enclosure;
    let mut bodies = vec![build_board_body(spec)?];
    for c in &spec.components {
        let r = c.body_rect_mm();
        let (z0, z1) = match c.side {
            Layer::TopCopper => (t, t + c.height_mm),
            Layer::BottomCopper => (-c.height_mm, 0.0),
        };
        bodies.push(box_body(
            format!("component_{}", c.refdes),
            [r[0], r[1], z0],
            [r[2], r[3], z1],
        )?);
    }
    let (zf, zl) = (-e.bottom_clearance_mm, t + e.top_clearance_mm);
    for (n, hole) in spec.mounting_holes.iter().enumerate() {
        bodies.push(prism_body(
            format!("mount_clearance_{n}"),
            [hole.x_mm, hole.y_mm],
            spec.standoff_radius_mm(hole),
            zf,
            zl,
        )?);
    }
    let wc = e.wall_clearance_mm;
    let bounds = [
        -wc,
        -wc,
        zf,
        spec.board_width_mm + wc,
        spec.board_height_mm + wc,
        zl,
    ];
    bodies.push(box_body(
        "enclosure_keepout".to_string(),
        [bounds[0], bounds[1], bounds[2]],
        [bounds[3], bounds[4], bounds[5]],
    )?);

    let mut obj = String::new();
    let _ = writeln!(
        obj,
        "# Forge EDA thermal bridge: PCB + enclosure keepout volume"
    );
    let _ = writeln!(obj, "# board {} units mm", spec.name);
    let mut offset = 1usize;
    let mut summaries = Vec::with_capacity(bodies.len());
    for (summary, verts, tris) in bodies {
        let _ = writeln!(obj, "o {}", summary.name);
        for v in &verts {
            let _ = writeln!(obj, "v {:.6} {:.6} {:.6}", v.x, v.y, v.z);
        }
        for tri in &tris {
            let _ = writeln!(
                obj,
                "f {} {} {}",
                tri[0] + offset,
                tri[1] + offset,
                tri[2] + offset
            );
        }
        offset += verts.len();
        summaries.push(summary);
    }
    let total_vertices = summaries.iter().map(|b| b.vertices).sum();
    let total_triangles = summaries.iter().map(|b| b.triangles).sum();
    Ok((
        MeshSummary {
            bodies: summaries,
            total_vertices,
            total_triangles,
            enclosure_bounds_mm: bounds,
        },
        obj,
    ))
}

// ---------------------------------------------------------------- thermal

struct ThermalSolve {
    field: ThermalField,
    summary: ThermalSummary,
}

fn rect_overlap(a: [f64; 4], b: [f64; 4]) -> f64 {
    let w = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
    let h = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
    w * h
}

/// Cells overlapped by `r` with their overlap areas (mm^2).
fn cell_overlaps(r: [f64; 4], nx: usize, ny: usize, dx: f64, dy: f64) -> Vec<(usize, f64)> {
    let clamp_i = |v: f64, n: usize| ((v.max(0.0)) as usize).min(n - 1);
    let (i0, i1) = (clamp_i(r[0] / dx, nx), clamp_i(r[2] / dx, nx));
    let (j0, j1) = (clamp_i(r[1] / dy, ny), clamp_i(r[3] / dy, ny));
    let mut out = Vec::new();
    for j in j0..=j1 {
        for i in i0..=i1 {
            let cell = [
                i as f64 * dx,
                j as f64 * dy,
                (i + 1) as f64 * dx,
                (j + 1) as f64 * dy,
            ];
            let a = rect_overlap(r, cell);
            if a > 0.0 {
                out.push((j * nx + i, a));
            }
        }
    }
    out
}

/// Exact grid traversal of the segment `start -> end` on an `nx x ny` grid of
/// `dx x dy` cells anchored at the origin: returns each cell the segment
/// crosses with the fraction of the segment length inside it. Visits at most
/// `nx + ny + 1` cells and the fractions sum to 1 (up to rounding).
pub fn trace_cell_fractions(
    start: [f64; 2],
    end: [f64; 2],
    nx: usize,
    ny: usize,
    dx: f64,
    dy: f64,
) -> Vec<(usize, f64)> {
    let cell_of = |p: [f64; 2]| -> usize {
        let i = ((p[0] / dx).max(0.0) as usize).min(nx - 1);
        let j = ((p[1] / dy).max(0.0) as usize).min(ny - 1);
        j * nx + i
    };
    // Parameters in (0, 1) where the segment crosses an interior grid line,
    // each list ascending in t.
    let crossings = |a: f64, b: f64, h: f64, n: usize| -> Vec<f64> {
        let d = b - a;
        if d == 0.0 {
            return Vec::new();
        }
        let (lo, hi) = (a.min(b), a.max(b));
        let first = ((lo / h).floor() as i64 + 1).max(1);
        let last = ((hi / h).ceil() as i64 - 1).min(n as i64 - 1);
        let mut ts: Vec<f64> = (first..=last)
            .map(|k| (k as f64 * h - a) / d)
            .filter(|t| *t > 0.0 && *t < 1.0)
            .collect();
        if d < 0.0 {
            ts.reverse();
        }
        ts
    };
    let tx = crossings(start[0], end[0], dx, nx);
    let ty = crossings(start[1], end[1], dy, ny);
    let mut out = Vec::with_capacity(tx.len() + ty.len() + 1);
    let (mut ix, mut iy, mut t0) = (0, 0, 0.0_f64);
    loop {
        let t1 = match (tx.get(ix), ty.get(iy)) {
            (Some(&a), Some(&b)) if a <= b => {
                ix += 1;
                a
            }
            (Some(_), Some(&b)) | (None, Some(&b)) => {
                iy += 1;
                b
            }
            (Some(&a), None) => {
                ix += 1;
                a
            }
            (None, None) => 1.0,
        };
        if t1 > t0 {
            let u = 0.5 * (t0 + t1);
            let p = [
                start[0] + (end[0] - start[0]) * u,
                start[1] + (end[1] - start[1]) * u,
            ];
            let idx = cell_of(p);
            match out.last_mut() {
                Some((last, frac)) if *last == idx => *frac += t1 - t0,
                _ => out.push((idx, t1 - t0)),
            }
            t0 = t1;
        }
        if t1 >= 1.0 {
            return out;
        }
    }
}

fn solve_thermal(
    spec: &EdaThermalBridgeSpec,
    board: &PcbBoard,
    amps: &[TraceAmpacity],
) -> BridgeResult<ThermalSolve> {
    let th = &spec.thermal;
    let (nx, ny) = (th.grid_nx, th.grid_ny);
    let n = nx * ny;
    let dx = spec.board_width_mm / nx as f64;
    let dy = spec.board_height_mm / ny as f64;
    let cell_area = dx * dy;
    let cell_of = |p: [f64; 2]| -> usize {
        let i = ((p[0] / dx) as usize).min(nx - 1);
        let j = ((p[1] / dy) as usize).min(ny - 1);
        j * nx + i
    };

    let mut power = vec![0.0_f64; n];
    let mut coverage = [vec![0.0_f64; n], vec![0.0_f64; n]];
    let mut component_power_w = 0.0;
    let mut overlaps = Vec::with_capacity(spec.components.len());
    for c in &spec.components {
        let r = c.body_rect_mm();
        let cells = cell_overlaps(r, nx, ny, dx, dy);
        // Normalise by the on-board overlap, not the body area: a body that
        // overhangs the board edge (by up to SNAP_MM) must still deposit
        // all of its power.
        let on_board: f64 = cells.iter().map(|&(_, a)| a).sum();
        if !(on_board > 0.0 && on_board.is_finite()) {
            return Err(EdaThermalBridgeError::Thermal(format!(
                "component {} body does not overlap the board grid",
                c.refdes
            )));
        }
        for &(idx, a) in &cells {
            power[idx] += c.power_w * a / on_board;
        }
        component_power_w += c.power_w;
        overlaps.push(cells);
    }
    // Trace copper coverage and Joule heat, split exactly at the grid lines
    // each segment crosses (at most nx + ny cells per segment).
    let mut trace_joule_w = 0.0;
    for (seg, amp) in board.traces.iter().zip(amps) {
        let len = dist(seg.start, seg.end);
        for (idx, frac) in trace_cell_fractions(seg.start, seg.end, nx, ny, dx, dy) {
            coverage[seg.layer.index()][idx] += seg.width_mm * len * frac;
            power[idx] += amp.joule_w * frac;
        }
        trace_joule_w += amp.joule_w;
    }

    // Sheet conductance per cell, W/K per square.
    let t_board_m = spec.board_thickness_mm * 1e-3;
    let t_cu_m = spec.copper_oz * COPPER_THICKNESS_MM_PER_OZ * 1e-3;
    let sheet: Vec<f64> = (0..n)
        .map(|i| {
            let cu = (coverage[0][i] / cell_area).min(1.0) + (coverage[1][i] / cell_area).min(1.0);
            th.board_conductivity_w_mk * t_board_m + COPPER_CONDUCTIVITY_W_MK * t_cu_m * cu
        })
        .collect();
    let harmonic = |a: f64, b: f64| 2.0 * a * b / (a + b);
    let gx: Vec<f64> = (0..ny)
        .flat_map(|j| (0..nx - 1).map(move |i| (i, j)))
        .map(|(i, j)| harmonic(sheet[j * nx + i], sheet[j * nx + i + 1]) * dy / dx)
        .collect();
    let gy: Vec<f64> = (0..ny - 1)
        .flat_map(|j| (0..nx).map(move |i| (i, j)))
        .map(|(i, j)| harmonic(sheet[j * nx + i], sheet[(j + 1) * nx + i]) * dx / dy)
        .collect();
    // Convection from both faces plus mounting-hole conductance to the enclosure.
    let mut sink = vec![th.convection_w_m2k * 2.0 * cell_area * 1e-6; n];
    for hole in &spec.mounting_holes {
        let rs = spec.standoff_radius_mm(hole);
        let c = [hole.x_mm, hole.y_mm];
        let mut cells: Vec<usize> = (0..n)
            .filter(|&k| {
                let p = [((k % nx) as f64 + 0.5) * dx, ((k / nx) as f64 + 0.5) * dy];
                dist(p, c) <= rs
            })
            .collect();
        if cells.is_empty() {
            cells.push(cell_of(c));
        }
        let share = th.mount_conductance_w_k / cells.len() as f64;
        for k in cells {
            sink[k] += share;
        }
    }
    let mut diag = sink.clone();
    for j in 0..ny {
        for i in 0..nx - 1 {
            let g = gx[j * (nx - 1) + i];
            diag[j * nx + i] += g;
            diag[j * nx + i + 1] += g;
        }
    }
    for j in 0..ny - 1 {
        for i in 0..nx {
            let g = gy[j * nx + i];
            diag[j * nx + i] += g;
            diag[(j + 1) * nx + i] += g;
        }
    }
    let apply = |x: &[f64], out: &mut [f64]| {
        for ((o, d), v) in out.iter_mut().zip(&diag).zip(x) {
            *o = d * v;
        }
        for j in 0..ny {
            for i in 0..nx - 1 {
                let (a, b) = (j * nx + i, j * nx + i + 1);
                let g = gx[j * (nx - 1) + i];
                out[a] -= g * x[b];
                out[b] -= g * x[a];
            }
        }
        for j in 0..ny - 1 {
            for i in 0..nx {
                let (a, b) = (j * nx + i, (j + 1) * nx + i);
                let g = gy[j * nx + i];
                out[a] -= g * x[b];
                out[b] -= g * x[a];
            }
        }
    };
    let (rise, cg_iterations) = conjugate_gradient(&apply, &diag, &power)?;

    // Balance against the injected sources, not the deposited grid power, so
    // any power dropped while depositing onto the grid fails the check.
    let total_power_w = component_power_w + trace_joule_w;
    let heat_out_w: f64 = sink.iter().zip(&rise).map(|(g, t)| g * t).sum();
    let energy_balance_rel_error = if total_power_w > 0.0 {
        (heat_out_w - total_power_w).abs() / total_power_w
    } else {
        heat_out_w.abs()
    };
    if !energy_balance_rel_error.is_finite() || energy_balance_rel_error > ENERGY_REL_TOL {
        return Err(EdaThermalBridgeError::Thermal(format!(
            "energy balance error {energy_balance_rel_error:e} exceeds {ENERGY_REL_TOL:e}"
        )));
    }
    let temps_c: Vec<f64> = rise.iter().map(|r| th.ambient_c + r).collect();
    if let Some(k) = temps_c.iter().position(|v| !v.is_finite()) {
        return Err(EdaThermalBridgeError::Thermal(format!(
            "cell {k} temperature is not finite"
        )));
    }
    let field = ThermalField {
        nx,
        ny,
        cell_width_mm: dx,
        cell_height_mm: dy,
        temps_c,
    };
    let (mut hot_k, mut min_c, mut max_c) = (0, f64::INFINITY, f64::NEG_INFINITY);
    for (k, &v) in field.temps_c.iter().enumerate() {
        min_c = min_c.min(v);
        if v > max_c {
            max_c = v;
            hot_k = k;
        }
    }
    let mean_c = field.temps_c.iter().sum::<f64>() / n as f64;
    let mut components: Vec<ComponentThermal> = spec
        .components
        .iter()
        .zip(&overlaps)
        .map(|(c, cells)| {
            let area: f64 = cells.iter().map(|&(_, a)| a).sum();
            let max_temp_c = cells
                .iter()
                .map(|&(k, _)| field.temps_c[k])
                .fold(f64::NEG_INFINITY, f64::max);
            let mean_temp_c = cells
                .iter()
                .map(|&(k, a)| field.temps_c[k] * a)
                .sum::<f64>()
                / area;
            ComponentThermal {
                refdes: c.refdes.clone(),
                power_w: c.power_w,
                max_temp_c,
                mean_temp_c,
                rise_c: max_temp_c - th.ambient_c,
                over_limit: max_temp_c > th.max_component_temp_c,
            }
        })
        .collect();
    components.sort_by(|a, b| {
        b.max_temp_c
            .total_cmp(&a.max_temp_c)
            .then_with(|| a.refdes.cmp(&b.refdes))
    });
    let hotspot_mm = field.cell_center_mm(hot_k % nx, hot_k / nx);
    Ok(ThermalSolve {
        summary: ThermalSummary {
            ambient_c: th.ambient_c,
            min_c,
            max_c,
            mean_c,
            hotspot_mm,
            component_power_w,
            trace_joule_w,
            total_power_w,
            heat_out_w,
            energy_balance_rel_error,
            cg_iterations,
            via_heat_flow_modelled: false,
            components,
        },
        field,
    })
}

/// Jacobi-preconditioned conjugate gradient for the SPD conductance matrix.
fn conjugate_gradient(
    apply: &dyn Fn(&[f64], &mut [f64]),
    diag: &[f64],
    b: &[f64],
) -> BridgeResult<(Vec<f64>, usize)> {
    let n = b.len();
    let mut x = vec![0.0; n];
    let b_norm = b.iter().map(|v| v * v).sum::<f64>().sqrt();
    if b_norm == 0.0 {
        return Ok((x, 0));
    }
    let mut r = b.to_vec();
    let mut z: Vec<f64> = r.iter().zip(diag).map(|(r, d)| r / d).collect();
    let mut p = z.clone();
    let mut ap = vec![0.0; n];
    let mut rz: f64 = r.iter().zip(&z).map(|(a, b)| a * b).sum();
    let max_iters = 4 * n + 100;
    for it in 1..=max_iters {
        apply(&p, &mut ap);
        let pap: f64 = p.iter().zip(&ap).map(|(a, b)| a * b).sum();
        if !pap.is_finite() || pap <= 0.0 {
            return Err(EdaThermalBridgeError::Thermal(format!(
                "conductance matrix lost positive definiteness at iteration {it}"
            )));
        }
        let alpha = rz / pap;
        for (((xk, rk), pk), apk) in x.iter_mut().zip(r.iter_mut()).zip(&p).zip(&ap) {
            *xk += alpha * pk;
            *rk -= alpha * apk;
        }
        let r_norm = r.iter().map(|v| v * v).sum::<f64>().sqrt();
        if !r_norm.is_finite() {
            return Err(EdaThermalBridgeError::Thermal(
                "residual diverged".to_string(),
            ));
        }
        if r_norm <= CG_REL_TOL * b_norm {
            return Ok((x, it));
        }
        for ((zk, rk), dk) in z.iter_mut().zip(&r).zip(diag) {
            *zk = rk / dk;
        }
        let rz_new: f64 = r.iter().zip(&z).map(|(a, b)| a * b).sum();
        let beta = rz_new / rz;
        rz = rz_new;
        for (pk, zk) in p.iter_mut().zip(&z) {
            *pk = zk + beta * *pk;
        }
    }
    Err(EdaThermalBridgeError::Thermal(format!(
        "conjugate gradient did not converge in {max_iters} iterations"
    )))
}

// ---------------------------------------------------------------- heatmap

const INFERNO_STOPS: [[u8; 3]; 9] = [
    [0, 0, 4],
    [31, 12, 72],
    [85, 15, 109],
    [136, 34, 106],
    [186, 54, 85],
    [227, 89, 51],
    [249, 140, 10],
    [249, 201, 50],
    [252, 255, 164],
];

/// Maps `t` in `0..=1` onto the inferno colormap (clamped; NaN maps low).
pub fn inferno(t: f64) -> [u8; 4] {
    let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
    let pos = t * (INFERNO_STOPS.len() - 1) as f64;
    let lo = (pos.floor() as usize).min(INFERNO_STOPS.len() - 2);
    let frac = pos - lo as f64;
    let (a, b) = (INFERNO_STOPS[lo], INFERNO_STOPS[lo + 1]);
    let mix = |c: usize| {
        (f64::from(a[c]) + (f64::from(b[c]) - f64::from(a[c])) * frac)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    [mix(0), mix(1), mix(2), 255]
}

/// Heatmap size preserving the board aspect ratio, longest edge
/// [`HEATMAP_MAX_PX`].
pub fn heatmap_size(width_mm: f64, height_mm: f64) -> (u32, u32) {
    let m = f64::from(HEATMAP_MAX_PX);
    let scale = m / width_mm.max(height_mm);
    let px = |v: f64| ((v * scale).round() as u32).clamp(16, HEATMAP_MAX_PX);
    (px(width_mm), px(height_mm))
}

/// Bilinear sample of the cell-centred field at board point `(x, y)` mm.
fn sample_field(f: &ThermalField, x: f64, y: f64) -> f64 {
    let gx = (x / f.cell_width_mm - 0.5).clamp(0.0, (f.nx - 1) as f64);
    let gy = (y / f.cell_height_mm - 0.5).clamp(0.0, (f.ny - 1) as f64);
    let i0 = (gx.floor() as usize).min(f.nx - 2);
    let j0 = (gy.floor() as usize).min(f.ny - 2);
    let (fx, fy) = (gx - i0 as f64, gy - j0 as f64);
    let bottom = f.at(i0, j0) * (1.0 - fx) + f.at(i0 + 1, j0) * fx;
    let top = f.at(i0, j0 + 1) * (1.0 - fx) + f.at(i0 + 1, j0 + 1) * fx;
    bottom * (1.0 - fy) + top * fy
}

fn render_heatmap(
    spec: &EdaThermalBridgeSpec,
    field: &ThermalField,
    summary: &ThermalSummary,
) -> ((u32, u32), Vec<u8>) {
    let (w, h) = heatmap_size(spec.board_width_mm, spec.board_height_mm);
    let (wu, hu) = (w as usize, h as usize);
    let sx = spec.board_width_mm / f64::from(w);
    let sy = spec.board_height_mm / f64::from(h);
    let span = summary.max_c - summary.min_c;
    let mut rgba = Vec::with_capacity(wu * hu * 4);
    for row in 0..hu {
        let y = spec.board_height_mm - (row as f64 + 0.5) * sy;
        for col in 0..wu {
            let x = (col as f64 + 0.5) * sx;
            let t = if span > 0.0 {
                (sample_field(field, x, y) - summary.min_c) / span
            } else {
                0.0
            };
            rgba.extend_from_slice(&inferno(t));
        }
    }
    let to_px = |x: f64, y: f64| -> (i64, i64) {
        (
            (x / sx).floor() as i64,
            ((spec.board_height_mm - y) / sy).floor() as i64,
        )
    };
    let mut put = |c: i64, r: i64, color: [u8; 4]| {
        if (0..w as i64).contains(&c) && (0..h as i64).contains(&r) {
            let o = (r as usize * wu + c as usize) * 4;
            rgba[o..o + 4].copy_from_slice(&color);
        }
    };
    let mut outline = |r: [f64; 4], color: [u8; 4]| {
        let (c0, r1) = to_px(r[0], r[1]);
        let (c1, r0) = to_px(r[2], r[3]);
        let (c1, r1) = (c1.min(w as i64 - 1), r1.min(h as i64 - 1));
        for c in c0..=c1 {
            put(c, r0, color);
            put(c, r1, color);
        }
        for r in r0..=r1 {
            put(c0, r, color);
            put(c1, r, color);
        }
    };
    for k in &spec.keepouts {
        outline(
            [k.min_x_mm, k.min_y_mm, k.max_x_mm, k.max_y_mm],
            [0, 200, 255, 255],
        );
    }
    for c in &spec.components {
        outline(c.body_rect_mm(), [255, 255, 255, 255]);
    }
    for hole in &spec.mounting_holes {
        let rpx = hole.drill_mm / 2.0 / sx.min(sy);
        let (cc, cr) = to_px(hole.x_mm, hole.y_mm);
        let reach = rpx.ceil() as i64 + 1;
        for r in cr - reach..=cr + reach {
            for c in cc - reach..=cc + reach {
                let d = ((c - cc) as f64).hypot((r - cr) as f64);
                if d <= rpx {
                    put(c, r, [0, 0, 0, 255]);
                }
            }
        }
    }
    ((w, h), rgba)
}

// ---------------------------------------------------------------- reports

/// Shortest round-trip notation; deterministic and lossless.
fn fmt_num(v: f64) -> String {
    format!("{v}")
}

/// JSON number (finite values only reach the reports).
fn jnum(v: f64) -> String {
    if v.is_finite() {
        format!("{v:e}")
    } else {
        "null".to_string()
    }
}

fn layer_id(l: Layer) -> &'static str {
    match l {
        Layer::TopCopper => "top",
        Layer::BottomCopper => "bottom",
    }
}

/// Stable identifier of a DRC violation kind.
pub fn drc_kind_id(k: DrcViolationKind) -> &'static str {
    match k {
        DrcViolationKind::ShortCircuit => "short_circuit",
        DrcViolationKind::CopperClearance => "copper_clearance",
        DrcViolationKind::TraceWidth => "trace_width",
        DrcViolationKind::DrillSize => "drill_size",
        DrcViolationKind::AnnularRing => "annular_ring",
        DrcViolationKind::DrillToCopperClearance => "drill_to_copper_clearance",
        DrcViolationKind::DrillToDrillClearance => "drill_to_drill_clearance",
        DrcViolationKind::KeepoutViolation => "keepout_violation",
        DrcViolationKind::BoardEdgeClearance => "board_edge_clearance",
        DrcViolationKind::UnroutedNet => "unrouted_net",
        DrcViolationKind::OrphanTrace => "orphan_trace",
    }
}

fn board_json(spec: &EdaThermalBridgeSpec, board: &PcbBoard) -> String {
    let mut o = String::from("{\n  \"schema\": \"forge.eda_thermal_board.v1\",\n");
    let _ = writeln!(o, "  \"name\": {},", json_quoted(&spec.name));
    let _ = writeln!(
        o,
        "  \"outline_mm\": {{\"width\": {}, \"height\": {}, \"thickness\": {}}},",
        jnum(board.width_mm),
        jnum(board.height_mm),
        jnum(spec.board_thickness_mm)
    );
    let _ = writeln!(o, "  \"copper_oz\": {},", jnum(spec.copper_oz));
    let list = |items: Vec<String>| -> String {
        if items.is_empty() {
            "[]".to_string()
        } else {
            format!("[\n    {}\n  ]", items.join(",\n    "))
        }
    };
    let holes = board
        .mounting_holes
        .iter()
        .map(|m| {
            format!(
                "{{\"x\": {}, \"y\": {}, \"drill\": {}}}",
                jnum(m.x_mm),
                jnum(m.y_mm),
                jnum(m.drill_mm)
            )
        })
        .collect();
    let _ = writeln!(o, "  \"mounting_holes\": {},", list(holes));
    let keepouts = board
        .keepouts
        .iter()
        .map(|k| {
            format!(
                "{{\"min\": [{}, {}], \"max\": [{}, {}], \"layer\": {}}}",
                jnum(k.min_x_mm),
                jnum(k.min_y_mm),
                jnum(k.max_x_mm),
                jnum(k.max_y_mm),
                k.layer
                    .map_or("\"both\"".to_string(), |l| json_quoted(layer_id(l)))
            )
        })
        .collect();
    let _ = writeln!(o, "  \"keepouts\": {},", list(keepouts));
    let placements = spec
        .components
        .iter()
        .map(|c| {
            let r = c.body_rect_mm();
            format!(
                "{{\"refdes\": {}, \"footprint\": {}, \"x\": {}, \"y\": {}, \"rotation_deg\": {}, \"side\": {}, \"body\": [{}, {}, {}, {}], \"height\": {}, \"power_w\": {}, \"pads\": {}}}",
                json_quoted(&c.refdes),
                json_quoted(&footprint_name(c)),
                jnum(c.x_mm),
                jnum(c.y_mm),
                jnum(c.rotation_deg),
                json_quoted(layer_id(c.side)),
                jnum(r[0]),
                jnum(r[1]),
                jnum(r[2]),
                jnum(r[3]),
                jnum(c.height_mm),
                jnum(c.power_w),
                c.pads.len()
            )
        })
        .collect();
    let _ = writeln!(o, "  \"components\": {},", list(placements));
    let nets = spec
        .nets
        .iter()
        .map(|n| {
            let pins: Vec<String> = n
                .pins
                .iter()
                .map(|(r, p)| json_quoted(&format!("{r}.{p}")))
                .collect();
            format!(
                "{{\"name\": {}, \"current_a\": {}, \"pins\": [{}]}}",
                json_quoted(&n.name),
                jnum(n.current_a),
                pins.join(", ")
            )
        })
        .collect();
    let _ = writeln!(o, "  \"nets\": {},", list(nets));
    let traces = board
        .traces
        .iter()
        .map(|t| {
            format!(
                "{{\"net\": {}, \"layer\": {}, \"start\": [{}, {}], \"end\": [{}, {}], \"width\": {}}}",
                t.net_id.0,
                json_quoted(layer_id(t.layer)),
                jnum(t.start[0]),
                jnum(t.start[1]),
                jnum(t.end[0]),
                jnum(t.end[1]),
                jnum(t.width_mm)
            )
        })
        .collect();
    if board.vias.is_empty() {
        let _ = writeln!(o, "  \"trace_segments\": {}", list(traces));
    } else {
        let _ = writeln!(o, "  \"trace_segments\": {},", list(traces));
        let vias = board
            .vias
            .iter()
            .map(|v| {
                format!(
                    "{{\"net\": {}, \"x\": {}, \"y\": {}, \"pad_diameter\": {}, \"drill\": {}}}",
                    v.net_id.0,
                    jnum(v.x_mm),
                    jnum(v.y_mm),
                    jnum(v.pad_diameter_mm),
                    jnum(v.drill_mm)
                )
            })
            .collect();
        let _ = writeln!(o, "  \"vias\": {}", list(vias));
    }
    o.push_str("}\n");
    o
}

fn drc_json(
    spec: &EdaThermalBridgeSpec,
    drc: &DrcSummary,
    amps: &[TraceAmpacity],
    amp_violations: &[AmpacityViolation],
    findings: &[EnclosureFinding],
    mesh: &MeshSummary,
) -> String {
    let mut o = String::from("{\n  \"schema\": \"forge.eda_thermal_checks.v1\",\n");
    let _ = writeln!(o, "  \"name\": {},", json_quoted(&spec.name));
    let _ = writeln!(
        o,
        "  \"rules\": {{\"min_clearance_mm\": {}, \"min_trace_width_mm\": {}, \"copper_oz\": {}, \"max_trace_rise_c\": {}}},",
        jnum(spec.clearance_mm),
        jnum(spec.min_trace_width_mm),
        jnum(spec.copper_oz),
        jnum(spec.thermal.max_trace_rise_c)
    );
    let viol: Vec<String> = drc
        .violations
        .iter()
        .map(|v| {
            format!(
                "{{\"kind\": {}, \"layer\": {}, \"at\": [{}, {}], \"measured_mm\": {}, \"required_mm\": {}, \"detail\": {}}}",
                json_quoted(drc_kind_id(v.kind)),
                v.layer.map_or("null".to_string(), |l| json_quoted(layer_id(l))),
                jnum(v.location_mm[0]),
                jnum(v.location_mm[1]),
                jnum(v.measured_mm),
                jnum(v.required_mm),
                json_quoted(&v.detail)
            )
        })
        .collect();
    let _ = writeln!(
        o,
        "  \"drc\": {{\"passed\": {}, \"routed_nets\": {}, \"total_nets\": {}, \"violations\": [{}]}},",
        drc.passed,
        drc.routed_nets,
        drc.total_nets,
        viol.join(", ")
    );
    let rows: Vec<String> = amps
        .iter()
        .map(|a| {
            format!(
                "{{\"segment\": {}, \"net\": {}, \"layer\": {}, \"width_mm\": {}, \"length_mm\": {}, \"current_a\": {}, \"required_width_mm\": {}, \"max_current_a\": {}, \"resistance_ohm\": {}, \"voltage_drop_v\": {}, \"joule_w\": {}, \"within_rating\": {}}}",
                a.segment_index,
                json_quoted(&a.net),
                json_quoted(layer_id(a.layer)),
                jnum(a.width_mm),
                jnum(a.length_mm),
                jnum(a.current_a),
                a.required_width_mm.map_or("null".to_string(), jnum),
                a.max_current_a.map_or("null".to_string(), jnum),
                jnum(a.resistance_ohm),
                jnum(a.voltage_drop_v),
                jnum(a.joule_w),
                a.within_rating
            )
        })
        .collect();
    let _ = writeln!(o, "  \"trace_ampacity\": [{}],", rows.join(", "));
    let av: Vec<String> = amp_violations
        .iter()
        .map(|v| {
            format!(
                "{{\"segment\": {}, \"net\": {}, \"width_mm\": {}, \"required_width_mm\": {}}}",
                v.segment_index,
                json_quoted(&v.net),
                jnum(v.width_mm),
                jnum(v.required_width_mm)
            )
        })
        .collect();
    let _ = writeln!(o, "  \"ampacity_violations\": [{}],", av.join(", "));
    let ef: Vec<String> = findings
        .iter()
        .map(|f| {
            format!(
                "{{\"kind\": {}, \"subject\": {}, \"detail\": {}}}",
                json_quoted(f.kind.id()),
                json_quoted(&f.subject),
                json_quoted(&f.detail)
            )
        })
        .collect();
    let _ = writeln!(o, "  \"enclosure_findings\": [{}],", ef.join(", "));
    let bodies: Vec<String> = mesh
        .bodies
        .iter()
        .map(|b| {
            format!(
                "{{\"name\": {}, \"vertices\": {}, \"triangles\": {}, \"watertight\": {}, \"euler\": {}, \"volume_mm3\": {}}}",
                json_quoted(&b.name),
                b.vertices,
                b.triangles,
                b.watertight,
                b.euler_characteristic,
                jnum(b.volume_mm3)
            )
        })
        .collect();
    let eb = mesh.enclosure_bounds_mm;
    let _ = writeln!(
        o,
        "  \"mesh\": {{\"enclosure_bounds_mm\": [{}, {}, {}, {}, {}, {}], \"bodies\": [{}]}}",
        jnum(eb[0]),
        jnum(eb[1]),
        jnum(eb[2]),
        jnum(eb[3]),
        jnum(eb[4]),
        jnum(eb[5]),
        bodies.join(", ")
    );
    o.push_str("}\n");
    o
}

/// Provenance available only for runs made from an open board document.
pub(crate) struct BoardSource {
    pub revision_sha256: String,
    pub default_zero_amp_nets: Vec<String>,
}

fn hotspots_json(
    spec: &EdaThermalBridgeSpec,
    field: &ThermalField,
    s: &ThermalSummary,
    heatmap: (u32, u32),
    png: &[u8],
    source: Option<&BoardSource>,
) -> String {
    let mut o = String::from("{\n  \"schema\": \"forge.eda_thermal_hotspots.v1\",\n");
    let _ = writeln!(o, "  \"name\": {},", json_quoted(&spec.name));
    let th = &spec.thermal;
    let mut via_suffix = if spec.vias.is_empty() && source.is_none() {
        String::new()
    } else {
        format!(
            ", \"via_count\": {}, \"via_heat_flow_modelled\": {}, \"via_heat_flow\": \"ignored\"",
            spec.vias.len(),
            s.via_heat_flow_modelled
        )
    };
    if let Some(source) = source {
        let defaults = source
            .default_zero_amp_nets
            .iter()
            .map(|name| json_quoted(name))
            .collect::<Vec<_>>()
            .join(", ");
        let _ = write!(
            via_suffix,
            ", \"source\": \"authored_board\", \"board_sha256\": {}, \"current_model\": \"full_net_per_segment\", \"default_zero_amp_nets\": [{defaults}]",
            json_quoted(&source.revision_sha256),
        );
    }
    let _ = writeln!(
        o,
        "  \"model\": {{\"solver\": \"jacobi_pcg_2d_steady\", \"grid\": [{}, {}], \"cell_mm\": [{}, {}], \"ambient_c\": {}, \"convection_w_m2k\": {}, \"board_conductivity_w_mk\": {}, \"mount_conductance_w_k\": {}, \"cg_iterations\": {}{}}},",
        field.nx,
        field.ny,
        jnum(field.cell_width_mm),
        jnum(field.cell_height_mm),
        jnum(th.ambient_c),
        jnum(th.convection_w_m2k),
        jnum(th.board_conductivity_w_mk),
        jnum(th.mount_conductance_w_k),
        s.cg_iterations,
        via_suffix
    );
    let _ = writeln!(
        o,
        "  \"power_w\": {{\"components\": {}, \"trace_joule\": {}, \"total\": {}, \"heat_out\": {}, \"energy_balance_rel_error\": {}}},",
        jnum(s.component_power_w),
        jnum(s.trace_joule_w),
        jnum(s.total_power_w),
        jnum(s.heat_out_w),
        jnum(s.energy_balance_rel_error)
    );
    let _ = writeln!(
        o,
        "  \"field_c\": {{\"min\": {}, \"max\": {}, \"mean\": {}, \"hotspot_mm\": [{}, {}]}},",
        jnum(s.min_c),
        jnum(s.max_c),
        jnum(s.mean_c),
        jnum(s.hotspot_mm[0]),
        jnum(s.hotspot_mm[1])
    );
    let _ = writeln!(
        o,
        "  \"heatmap\": {{\"width\": {}, \"height\": {}, \"colormap\": \"inferno\", \"png_sha256\": {}}},",
        heatmap.0,
        heatmap.1,
        json_quoted(&sha256_hex(png))
    );
    let _ = writeln!(
        o,
        "  \"max_component_temp_c\": {},",
        jnum(th.max_component_temp_c)
    );
    let rows: Vec<String> = s
        .components
        .iter()
        .map(|c| {
            format!(
                "{{\"refdes\": {}, \"power_w\": {}, \"max_temp_c\": {}, \"mean_temp_c\": {}, \"rise_c\": {}, \"over_limit\": {}}}",
                json_quoted(&c.refdes),
                jnum(c.power_w),
                jnum(c.max_temp_c),
                jnum(c.mean_temp_c),
                jnum(c.rise_c),
                c.over_limit
            )
        })
        .collect();
    let _ = writeln!(o, "  \"components\": [\n    {}\n  ]", rows.join(",\n    "));
    o.push_str("}\n");
    o
}

fn hotspots_csv(s: &ThermalSummary) -> String {
    let mut o = String::from("refdes,power_w,max_temp_c,mean_temp_c,rise_c,over_limit\n");
    for c in &s.components {
        let _ = writeln!(
            o,
            "{},{},{},{},{},{}",
            c.refdes,
            jnum(c.power_w),
            jnum(c.max_temp_c),
            jnum(c.mean_temp_c),
            jnum(c.rise_c),
            c.over_limit
        );
    }
    o
}

fn manifest_json(name: &str, entries: &[(&'static str, String, AssetKind, Vec<u8>)]) -> String {
    let mut o = String::from("{\n  \"schema\": \"forge.eda_thermal_bridge.v1\",\n");
    let _ = writeln!(o, "  \"name\": {},", json_quoted(name));
    let rows: Vec<String> = entries
        .iter()
        .map(|(role, file, kind, bytes)| {
            format!(
                "{{\"role\": {}, \"file\": {}, \"kind\": {}, \"bytes\": {}, \"sha256\": {}}}",
                json_quoted(role),
                json_quoted(file),
                json_quoted(kind.as_str()),
                bytes.len(),
                json_quoted(&sha256_hex(bytes))
            )
        })
        .collect();
    let _ = writeln!(o, "  \"artifacts\": [\n    {}\n  ]", rows.join(",\n    "));
    o.push_str("}\n");
    o
}

// ------------------------------------------------------------ artifact I/O

fn io_err(path: &Path, e: std::io::Error) -> EdaThermalBridgeError {
    EdaThermalBridgeError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    }
}

fn io_msg(path: &Path, message: &str) -> EdaThermalBridgeError {
    EdaThermalBridgeError::Io {
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

/// Rebuilds `path` from its components, dropping trailing `/` and `/.`.
///
/// POSIX resolves a trailing `/` or `/.` through a final symlink, so
/// `lstat("link/")` reports the target directory; every path checked for
/// symlinks must go through here first. An empty result is refused.
fn normalize_path(path: &Path) -> BridgeResult<PathBuf> {
    let normalized: PathBuf = path.components().collect();
    if normalized.as_os_str().is_empty() {
        return Err(io_msg(path, "empty path"));
    }
    Ok(normalized)
}

/// `symlink_metadata` of `path` without following links, `None` if absent.
fn lstat(path: &Path) -> BridgeResult<Option<std::fs::Metadata>> {
    let path = normalize_path(path)?;
    match std::fs::symlink_metadata(&path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err(&path, e)),
    }
}

/// Fails unless `path` is a real directory (not a symlink to one).
fn require_real_dir(path: &Path, meta: &std::fs::Metadata) -> BridgeResult<()> {
    if meta.file_type().is_symlink() {
        return Err(io_msg(
            path,
            "refusing to use a symbolic link as a directory",
        ));
    }
    if !meta.is_dir() {
        return Err(io_msg(path, "exists and is not a directory"));
    }
    Ok(())
}

/// Creates `dir` and any missing parents one level at a time. `dir` itself
/// and every component created here must end up a real directory, never a
/// symlink; pre-existing ancestors above `dir` are the caller's choice.
fn create_real_dir_all(dir: &Path) -> BridgeResult<()> {
    let dir = normalize_path(dir)?;
    let mut missing: Vec<&Path> = Vec::new();
    let mut cur = dir.as_path();
    loop {
        match lstat(cur)? {
            Some(meta) => {
                if missing.is_empty() {
                    require_real_dir(cur, &meta)?;
                }
                break;
            }
            None => {
                missing.push(cur);
                match cur.parent() {
                    Some(p) if !p.as_os_str().is_empty() => cur = p,
                    _ => break,
                }
            }
        }
    }
    for d in missing.into_iter().rev() {
        match std::fs::create_dir(d) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_err(d, e)),
        }
        match lstat(d)? {
            Some(meta) => require_real_dir(d, &meta)?,
            None => return Err(io_msg(d, "vanished after creation")),
        }
    }
    Ok(())
}

/// Creates a fresh, uniquely named staging directory inside `out_dir`.
fn create_staging_dir(out_dir: &Path, name: &str) -> BridgeResult<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = out_dir.join(format!(".{name}.staging-{pid}-{n}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_err(&dir, e)),
        }
    }
    Err(io_msg(
        out_dir,
        "could not create a unique staging directory",
    ))
}

/// Record files actually acquired by this attempt. A recovery directory can
/// also hold un-restored originals and entries deposited by other writers.
#[derive(Clone)]
struct TrackedFile {
    id: foundation::file_id::FileId,
    meta: std::fs::Metadata,
}

impl TrackedFile {
    fn from_path(path: &Path) -> std::io::Result<Self> {
        let meta = std::fs::symlink_metadata(path)?;
        let id = foundation::file_id::FileId::from_path(path)?;
        Ok(Self { id, meta })
    }

    fn from_file(file: &std::fs::File) -> std::io::Result<Self> {
        let meta = file.metadata()?;
        let id = foundation::file_id::FileId::from_file(file)?;
        Ok(Self { id, meta })
    }
}

#[derive(Default)]
struct StageCleanup {
    files: BTreeMap<PathBuf, TrackedFile>,
    previous: bool,
    retain: bool,
}

fn check_publication_dir(path: &Path) -> BridgeResult<()> {
    let meta = lstat(path)?.ok_or_else(|| io_msg(path, "directory vanished during publication"))?;
    require_real_dir(path, &meta)
}

fn same_file(a: &TrackedFile, b: &TrackedFile) -> bool {
    a.id == b.id && a.meta.is_file() && b.meta.is_file()
}

fn unchanged_file(a: &TrackedFile, b: &TrackedFile) -> bool {
    same_file(a, b)
        && a.meta.len() == b.meta.len()
        && a.meta.modified().ok() == b.meta.modified().ok()
        && a.meta.permissions() == b.meta.permissions()
}

fn capture_renamed(path: &Path, owner: &mut TrackedFile) -> std::io::Result<()> {
    let current = TrackedFile::from_path(path)?;
    if !unchanged_file(&current, owner) {
        return Err(std::io::Error::other("artifact changed during rename"));
    }
    *owner = current;
    Ok(())
}

impl StageCleanup {
    fn check_file(&self, path: &Path) -> BridgeResult<()> {
        let changed = || io_msg(path, "staging file missing or changed");
        let expected = self.files.get(path).ok_or_else(changed)?;
        let Some(_) = lstat(path)? else {
            return Err(changed());
        };
        if !TrackedFile::from_path(path).is_ok_and(|current| unchanged_file(expected, &current)) {
            return Err(changed());
        }
        Ok(())
    }

    fn finish(&self, staging: &Path) -> BridgeResult<()> {
        if self.retain {
            return Ok(());
        }
        check_publication_dir(staging)?;
        let backup = staging.join(".previous");
        if self.previous {
            check_publication_dir(&backup)?;
        }
        for file in self.files.keys() {
            if lstat(file)?.is_some() {
                self.check_file(file)?;
                std::fs::remove_file(file).map_err(|e| io_err(file, e))?;
            }
        }
        if self.previous {
            std::fs::remove_dir(&backup).map_err(|e| io_err(&backup, e))?;
        }
        std::fs::remove_dir(staging).map_err(|e| io_err(staging, e))
    }
}

fn write_new_file(path: &Path, bytes: &[u8], cleanup: &mut StageCleanup) -> BridgeResult<()> {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| io_err(path, e))?;
    let written = f.write_all(bytes).and_then(|()| f.sync_all());
    let identity = TrackedFile::from_file(&f).map_err(|e| io_err(path, e))?;
    drop(f);
    let _ = lstat(path)?.ok_or_else(|| io_msg(path, "staging file disappeared"))?;
    let current = TrackedFile::from_path(path).map_err(|e| io_err(path, e))?;
    if !same_file(&identity, &current) {
        return Err(io_msg(path, "staging file replaced"));
    }
    cleanup.files.insert(path.to_owned(), current);
    written.map_err(|e| io_err(path, e))
}

/// Writes `files` into `out_dir/<name>/` all-or-nothing.
///
/// Symlinks are refused on `out_dir`, the job directory, every directory
/// created under `out_dir` and every artifact target. All files are first
/// written into a private staging directory; a fresh job directory is then
/// renamed into place in one step, while an existing one has each target
/// swapped in by rename with the previous file kept as a backup, so any
/// failed restore leaves its backup in place and reports the recovery path.
fn write_artifacts_atomically(
    out_dir: &Path,
    job_dir: &Path,
    name: &str,
    files: &[(&str, &[u8])],
) -> BridgeResult<()> {
    let out_dir = normalize_path(out_dir)?;
    let out_dir = out_dir.as_path();
    create_real_dir_all(out_dir)?;
    let job_exists = match lstat(job_dir)? {
        Some(meta) => {
            require_real_dir(job_dir, &meta)?;
            true
        }
        None => false,
    };
    if job_exists {
        for (file, _) in files {
            let target = job_dir.join(file);
            if let Some(meta) = lstat(&target)? {
                if meta.file_type().is_symlink() {
                    return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
                }
                if !meta.is_file() {
                    return Err(io_msg(&target, "exists and is not a regular file"));
                }
            }
        }
    }

    let staging = create_staging_dir(out_dir, name)?;
    #[cfg(test)]
    tests::before_writes(&staging);
    let mut cleanup = StageCleanup::default();
    let mut result = stage_and_commit(&staging, job_dir, job_exists, files, &mut cleanup);
    // A successful fresh rename consumes the stage. Never clean a reused path.
    if (job_exists || result.is_err())
        && let Err(error) = cleanup.finish(&staging)
    {
        if let Err(EdaThermalBridgeError::Io { message, .. }) = &mut result {
            message.push_str(&format!(" (cleanup failed: {error})"));
        } else {
            // The new files are committed. Keep DB adoption possible even if
            // cleanup or the diagnostic stream itself is unavailable.
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "PCB thermal published, cleanup failed: {error}"
            );
        }
    }

    result
}

fn stage_and_commit(
    staging: &Path,
    job_dir: &Path,
    job_exists: bool,
    files: &[(&str, &[u8])],
    cleanup: &mut StageCleanup,
) -> BridgeResult<()> {
    check_publication_dir(staging)?;
    for &(file, bytes) in files {
        write_new_file(&staging.join(file), bytes, cleanup)?;
    }
    if !job_exists {
        if lstat(job_dir)?.is_some() {
            return Err(io_msg(job_dir, "target appeared during publication"));
        }
        for &(file, _) in files {
            cleanup.check_file(&staging.join(file))?;
        }
        if std::fs::read_dir(staging)
            .map_err(|e| io_err(staging, e))?
            .count()
            != files.len()
        {
            return Err(io_msg(staging, "unexpected files in staging directory"));
        }
        return std::fs::rename(staging, job_dir).map_err(|e| io_err(job_dir, e));
    }
    let backup = staging.join(".previous");
    std::fs::create_dir(&backup).map_err(|e| io_err(&backup, e))?;
    cleanup.previous = true;
    let mut done = Vec::with_capacity(files.len());
    let mut failure = None;
    for &(file, bytes) in files {
        let target = job_dir.join(file);
        let previous = backup.join(file);
        let staged = staging.join(file);
        let mut install = || {
            check_publication_dir(job_dir)?;
            check_publication_dir(&backup)?;
            let old = match lstat(&target)? {
                Some(meta) => Some(TrackedFile {
                    id: foundation::file_id::FileId::from_path(&target)
                        .map_err(|e| io_err(&target, e))?,
                    meta,
                }),
                None => None,
            };
            let had_previous = old.is_some();
            if let Some(entry) = &old {
                let meta = &entry.meta;
                if meta.file_type().is_symlink() {
                    return Err(io_msg(&target, "refusing to overwrite a symbolic link"));
                }
                if !meta.is_file() {
                    return Err(io_msg(&target, "exists and is not a regular file"));
                }
                if lstat(&previous)?.is_some() {
                    return Err(io_msg(&previous, "backup path occupied"));
                }
                std::fs::rename(&target, &previous).map_err(|e| io_err(&target, e))?;
            }
            // Track even the final member between backup and installation.
            done.push((file, had_previous, None));
            if let Some(meta) = old {
                let owner = cleanup.files.entry(previous.clone()).or_insert(meta);
                capture_renamed(&previous, owner).map_err(|e| io_err(&previous, e))?;
            }
            #[cfg(test)]
            if done.len() == files.len() {
                tests::before_last_install(staging, &target);
            }
            check_publication_dir(job_dir)?;
            if lstat(&target)?.is_some() {
                return Err(io_msg(&target, "target appeared during publication"));
            }
            check_publication_dir(staging)?;
            cleanup.check_file(&staged)?;
            std::fs::rename(&staged, &target).map_err(|e| io_err(&target, e))?;
            let installed = cleanup.files.remove(&staged).expect("checked staged file");
            let (_, owner) = done
                .last_mut()
                .expect("tracked install")
                .2
                .insert((bytes, installed));
            capture_renamed(&target, owner).map_err(|e| io_err(&target, e))?;
            Ok(())
        };
        if let Err(error) = install() {
            failure = Some(error);
            break;
        }
    }
    let Some(mut err) = failure else {
        return Ok(());
    };
    for (file, had_previous, installed) in done.into_iter().rev() {
        if !had_previous && installed.is_none() {
            continue;
        }
        let target = job_dir.join(file);
        let previous = backup.join(file);
        let mut restore = || {
            check_publication_dir(job_dir)?;
            let current = lstat(&target)?;
            if lstat(&target)?.is_some() {
                let changed = || io_msg(&target, "target occupied or edited");
                let (expected, installed) = installed.as_ref().ok_or_else(changed)?;
                let current = TrackedFile::from_path(&target).map_err(|e| io_err(&target, e))?;
                if !unchanged_file(&current, installed) {
                    return Err(changed());
                }
                use std::io::Read as _;
                let mut input = std::fs::File::open(&target).map_err(|e| io_err(&target, e))?;
                let mut buf = [0; 8192];
                for part in expected.chunks(buf.len()) {
                    input
                        .read_exact(&mut buf[..part.len()])
                        .map_err(|e| io_err(&target, e))?;
                    if &buf[..part.len()] != part {
                        return Err(changed());
                    }
                }
            }
            if had_previous {
                check_publication_dir(&backup)?;
                cleanup.check_file(&previous)?;
                // Never unlink the current file to force a replacement.
                std::fs::rename(&previous, &target).map_err(|e| io_err(&target, e))?;
                cleanup.files.remove(&previous);
            } else if current.is_some() {
                std::fs::remove_file(&target).map_err(|e| io_err(&target, e))?;
            }
            Ok(())
        };
        if let Err(problem) = restore() {
            let detail = if had_previous {
                cleanup.retain = true;
                format!(
                    "restore of {} failed: {problem}. Recovery backup: {}",
                    target.display(),
                    previous.display()
                )
            } else {
                format!("rollback of {} failed: {problem}", target.display())
            };
            if let EdaThermalBridgeError::Io { message, .. } = &mut err {
                message.push_str(&format!(" ({detail})"));
            }
        }
    }
    Err(err)
}

// -------------------------------------------------------------- entry point

/// Runs the full EDA -> DRC/ampacity -> enclosure mesh -> thermal pipeline,
/// writes the artifacts to `out_dir/<name>/` and publishes them into `db`.
///
/// Fails closed: every input is validated and every artifact is computed
/// and self-checked before anything is written. Publishing is staged on a
/// copy of `db` (so a dependency cycle leaves `db` untouched), the files are
/// written all-or-nothing without following symlinks, and `db` is only
/// replaced once every file is in place.
pub fn run_eda_cad_thermal_bridge(
    spec: &EdaThermalBridgeSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<EdaThermalBridgeReport, EdaThermalBridgeError> {
    run_board_thermal(spec, out_dir, db, None)
}

pub(crate) fn run_board_thermal(
    spec: &EdaThermalBridgeSpec,
    out_dir: &Path,
    db: &mut AssetDb,
    source: Option<&BoardSource>,
) -> Result<EdaThermalBridgeReport, EdaThermalBridgeError> {
    spec.validate()?;
    // Strip trailing `/` and `/.` so the symlink guard sees `out_dir` itself.
    let out_dir = normalize_path(out_dir)?;
    let out_dir = out_dir.as_path();
    let board = build_board(spec)?;
    let drc = run_board_drc(spec, &board)?;
    let (trace_ampacity, ampacity_violations) = evaluate_ampacity(spec, &board)?;
    let enclosure_findings = check_enclosure(spec);
    let (mesh, obj) = build_mesh(spec)?;
    let thermal = solve_thermal(spec, &board, &trace_ampacity)?;
    let (heatmap_size, heatmap_rgba) = render_heatmap(spec, &thermal.field, &thermal.summary);
    let png = mediaio::export_rgba_png_bytes(heatmap_size.0, heatmap_size.1, &heatmap_rgba)
        .map_err(EdaThermalBridgeError::Render)?;

    let board_doc = board_json(spec, &board);
    let checks = drc_json(
        spec,
        &drc,
        &trace_ampacity,
        &ampacity_violations,
        &enclosure_findings,
        &mesh,
    );
    let hot_json = hotspots_json(
        spec,
        &thermal.field,
        &thermal.summary,
        heatmap_size,
        &png,
        source,
    );
    let hot_csv = hotspots_csv(&thermal.summary);

    let mut entries: Vec<(&'static str, String, AssetKind, Vec<u8>)> = vec![
        (
            "board",
            "board.json".into(),
            AssetKind::Generic,
            board_doc.into_bytes(),
        ),
        (
            "mesh",
            "pcb_enclosure.obj".into(),
            AssetKind::Mesh,
            obj.into_bytes(),
        ),
        (
            "drc",
            "drc_report.json".into(),
            AssetKind::Generic,
            checks.into_bytes(),
        ),
        (
            "heatmap",
            "thermal_heatmap.png".into(),
            AssetKind::Texture,
            png,
        ),
        (
            "hotspots_json",
            "thermal_hotspots.json".into(),
            AssetKind::Generic,
            hot_json.into_bytes(),
        ),
        (
            "hotspots_csv",
            "thermal_hotspots.csv".into(),
            AssetKind::Generic,
            hot_csv.into_bytes(),
        ),
    ];
    let manifest = manifest_json(&spec.name, &entries);
    entries.push((
        "manifest",
        "manifest.json".into(),
        AssetKind::Generic,
        manifest.into_bytes(),
    ));

    let job_dir = out_dir.join(&spec.name);
    let prefix = bridge_uri_prefix(&spec.name);
    let passed = drc.passed
        && ampacity_violations.is_empty()
        && trace_ampacity.iter().all(|a| a.within_rating)
        && enclosure_findings.is_empty()
        && thermal.summary.components.iter().all(|c| !c.over_limit);

    // Publish into a staged copy of `db` first: a dependency cycle (or any
    // other publish failure) leaves the caller's database untouched.
    let mut staged = db.clone();
    let mut artifacts = Vec::with_capacity(entries.len());
    for &(role, ref file, kind, ref bytes) in &entries {
        let sha256 = sha256_hex(bytes);
        let uri = format!("{prefix}/{file}");
        let metadata = BTreeMap::from([
            (
                "format".to_string(),
                file.rsplit('.').next().unwrap_or("").to_string(),
            ),
            ("bridge".to_string(), spec.name.clone()),
            ("role".to_string(), role.to_string()),
            ("sha256".to_string(), sha256.clone()),
            ("source".to_string(), "eda_pcb".to_string()),
        ]);
        let asset_id = staged.upsert(uri.clone(), kind, bytes.clone(), metadata);
        artifacts.push(BridgeArtifact {
            role,
            uri,
            path: job_dir.join(file),
            asset_id,
            kind,
            sha256,
            byte_len: bytes.len(),
        });
    }
    let id = |role: &str| {
        artifacts
            .iter()
            .find(|a| a.role == role)
            .map(|a| a.asset_id)
            .ok_or_else(|| EdaThermalBridgeError::AssetDb(format!("{role} not published")))
    };
    let board_id = id("board")?;
    let mut edges = vec![
        (id("mesh")?, board_id),
        (id("drc")?, board_id),
        (id("heatmap")?, board_id),
        (id("hotspots_json")?, board_id),
        (id("hotspots_json")?, id("heatmap")?),
        (id("hotspots_csv")?, id("hotspots_json")?),
    ];
    let manifest_id = id("manifest")?;
    edges.extend(
        artifacts
            .iter()
            .filter(|a| a.role != "manifest")
            .map(|a| (manifest_id, a.asset_id)),
    );
    for (dependent, depends_on) in edges {
        staged
            .add_dependency(dependent, depends_on)
            .map_err(|e| EdaThermalBridgeError::AssetDb(e.to_string()))?;
    }
    for a in &artifacts {
        let ok = staged
            .get_by_uri(&a.uri)
            .is_some_and(|rec| rec.id == a.asset_id && sha256_hex(&rec.payload) == a.sha256);
        if !ok {
            return Err(EdaThermalBridgeError::AssetDb(format!(
                "{} does not match its digest after publish",
                a.uri
            )));
        }
    }

    // Then write every file atomically, and only then commit the database.
    let files: Vec<(&str, &[u8])> = entries
        .iter()
        .map(|(_, file, _, bytes)| (file.as_str(), bytes.as_slice()))
        .collect();
    write_artifacts_atomically(out_dir, &job_dir, &spec.name, &files)?;
    *db = staged;

    Ok(EdaThermalBridgeReport {
        name: spec.name.clone(),
        out_dir: job_dir,
        board,
        drc,
        trace_ampacity,
        ampacity_violations,
        enclosure_findings,
        mesh,
        thermal: thermal.summary,
        field: thermal.field,
        heatmap_size,
        heatmap_rgba,
        artifacts,
        passed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_layer_via_spec(name: &str) -> EdaThermalBridgeSpec {
        EdaThermalBridgeSpec {
            name: name.to_string(),
            board_width_mm: 40.0,
            board_height_mm: 30.0,
            board_thickness_mm: 1.6,
            copper_oz: 1.0,
            clearance_mm: 0.2,
            min_trace_width_mm: 0.25,
            design_rules: Some(DesignRules::fab_ready()),
            mounting_holes: vec![],
            keepouts: vec![],
            components: vec![
                ComponentSpec {
                    refdes: "J1".to_string(),
                    x_mm: 10.0,
                    y_mm: 15.0,
                    rotation_deg: 0.0,
                    side: Layer::TopCopper,
                    body_width_mm: 4.0,
                    body_depth_mm: 8.0,
                    height_mm: 5.0,
                    power_w: 0.05,
                    pads: vec![
                        PadSpec {
                            pin: "1".to_string(),
                            rel_x_mm: 0.0,
                            rel_y_mm: -2.0,
                            width_mm: 1.5,
                            height_mm: 1.5,
                            drill_mm: Some(0.8),
                            layers: Some(PadLayers::ThroughHole),
                            shape: Some(PadShape::Circle { diameter_mm: 1.5 }),
                        },
                        PadSpec {
                            pin: "2".to_string(),
                            rel_x_mm: 0.0,
                            rel_y_mm: 2.0,
                            width_mm: 1.5,
                            height_mm: 1.5,
                            drill_mm: Some(0.8),
                            layers: Some(PadLayers::ThroughHole),
                            shape: Some(PadShape::Circle { diameter_mm: 1.5 }),
                        },
                    ],
                },
                ComponentSpec {
                    refdes: "U1".to_string(),
                    x_mm: 28.0,
                    y_mm: 15.0,
                    rotation_deg: 0.0,
                    side: Layer::TopCopper,
                    body_width_mm: 6.0,
                    body_depth_mm: 8.0,
                    height_mm: 2.0,
                    power_w: 0.25,
                    pads: vec![
                        PadSpec {
                            pin: "1".to_string(),
                            rel_x_mm: -2.0,
                            rel_y_mm: -2.0,
                            width_mm: 1.2,
                            height_mm: 1.2,
                            drill_mm: None,
                            layers: None,
                            shape: None,
                        },
                        PadSpec {
                            pin: "2".to_string(),
                            rel_x_mm: -2.0,
                            rel_y_mm: 2.0,
                            width_mm: 1.2,
                            height_mm: 1.2,
                            drill_mm: None,
                            layers: None,
                            shape: None,
                        },
                    ],
                },
            ],
            nets: vec![
                NetSpec {
                    name: "SIG".to_string(),
                    pins: vec![
                        ("J1".to_string(), "1".to_string()),
                        ("U1".to_string(), "1".to_string()),
                    ],
                    current_a: 0.2,
                },
                NetSpec {
                    name: "GND".to_string(),
                    pins: vec![
                        ("J1".to_string(), "2".to_string()),
                        ("U1".to_string(), "2".to_string()),
                    ],
                    current_a: 0.2,
                },
            ],
            traces: vec![
                // SIG: BottomCopper from J1.1 (PTH) to via at (18, 13), then TopCopper to U1.1.
                TraceSpec {
                    net: "SIG".to_string(),
                    layer: Layer::BottomCopper,
                    points_mm: vec![[10.0, 13.0], [18.0, 13.0]],
                    width_mm: 0.5,
                },
                TraceSpec {
                    net: "SIG".to_string(),
                    layer: Layer::TopCopper,
                    points_mm: vec![[18.0, 13.0], [26.0, 13.0]],
                    width_mm: 0.5,
                },
                // GND: TopCopper direct from J1.2 to U1.2.
                TraceSpec {
                    net: "GND".to_string(),
                    layer: Layer::TopCopper,
                    points_mm: vec![[10.0, 17.0], [26.0, 17.0]],
                    width_mm: 0.5,
                },
            ],
            vias: vec![ViaSpec {
                net: "SIG".to_string(),
                x_mm: 18.0,
                y_mm: 13.0,
                pad_diameter_mm: 0.8,
                drill_mm: 0.4,
            }],
            enclosure: EnclosureSpec {
                wall_clearance_mm: 2.0,
                top_clearance_mm: 10.0,
                bottom_clearance_mm: 5.0,
                standoff_clearance_mm: 2.0,
            },
            thermal: ThermalSpec {
                ambient_c: 25.0,
                convection_w_m2k: 15.0,
                board_conductivity_w_mk: 0.8,
                mount_conductance_w_k: 0.0,
                max_component_temp_c: 105.0,
                max_trace_rise_c: 20.0,
                grid_nx: 40,
                grid_ny: 30,
            },
        }
    }

    #[test]
    fn vias_and_pth_pads_pass_drc_and_report_unmodelled_via_heat_flow() {
        let dir =
            std::env::temp_dir().join(format!("forge_eda_bridge_unit_vias_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let spec = two_layer_via_spec("via_unit");
        let mut db = AssetDb::new();
        let report = run_eda_cad_thermal_bridge(&spec, &dir, &mut db).expect("bridge run");
        assert!(report.passed, "report failed: {:#?}", report.drc.violations);
        assert!(report.drc.passed);
        assert_eq!((report.drc.routed_nets, report.drc.total_nets), (2, 2));
        assert_eq!(report.board.vias.len(), 1);
        assert!(!report.thermal.via_heat_flow_modelled);

        let board_doc = std::fs::read_to_string(&report.artifact("board").unwrap().path).unwrap();
        assert!(board_doc.contains("\"vias\": ["));
        let hotspots_doc =
            std::fs::read_to_string(&report.artifact("hotspots_json").unwrap().path).unwrap();
        assert!(hotspots_doc.contains("\"via_count\": 1"));
        assert!(hotspots_doc.contains("\"via_heat_flow_modelled\": false"));
        assert!(hotspots_doc.contains("\"via_heat_flow\": \"ignored\""));

        // Removing the via breaks SIG connectivity.
        let mut broken = spec.clone();
        broken.vias.clear();
        let broken_report = run_eda_cad_thermal_bridge(&broken, &dir, &mut db).expect("broken run");
        assert!(!broken_report.drc.passed);
        assert!(!broken_report.passed);
        assert_eq!(broken_report.drc.count(DrcViolationKind::UnroutedNet), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn via_pad_drill_and_design_rule_validation_fails_closed() {
        type Mutation = Box<dyn Fn(&mut EdaThermalBridgeSpec)>;
        let cases: Vec<(&str, Mutation)> = vec![
            (
                "unknown via net",
                Box::new(|s| s.vias[0].net = "NOPE".to_string()),
            ),
            ("via out of board", Box::new(|s| s.vias[0].x_mm = 45.0)),
            ("via nan y", Box::new(|s| s.vias[0].y_mm = f64::NAN)),
            (
                "via zero pad",
                Box::new(|s| s.vias[0].pad_diameter_mm = 0.0),
            ),
            ("via zero drill", Box::new(|s| s.vias[0].drill_mm = 0.0)),
            (
                "too many vias",
                Box::new(|s| {
                    let v = s.vias[0].clone();
                    s.vias = vec![v; MAX_VIAS + 1];
                }),
            ),
            (
                "pad zero drill",
                Box::new(|s| s.components[0].pads[0].drill_mm = Some(0.0)),
            ),
            (
                "pad nan drill",
                Box::new(|s| s.components[0].pads[0].drill_mm = Some(f64::NAN)),
            ),
            (
                "pad bad shape",
                Box::new(|s| {
                    s.components[0].pads[0].shape = Some(PadShape::Circle { diameter_mm: -1.0 });
                }),
            ),
            (
                "design_rules clearance mismatch",
                Box::new(|s| {
                    s.design_rules.as_mut().unwrap().min_clearance_mm = 0.5;
                }),
            ),
            (
                "design_rules width mismatch",
                Box::new(|s| {
                    s.design_rules.as_mut().unwrap().min_trace_width_mm = 0.5;
                }),
            ),
            (
                "design_rules negative annular ring",
                Box::new(|s| {
                    s.design_rules.as_mut().unwrap().min_annular_ring_mm = -0.1;
                }),
            ),
        ];
        for (label, mutate) in cases {
            let mut spec = two_layer_via_spec("bad");
            mutate(&mut spec);
            let err = spec
                .validate()
                .expect_err(&format!("{label} must fail validation"));
            assert!(
                matches!(err, EdaThermalBridgeError::InvalidSpec(_)),
                "{label}: {err:?}"
            );
        }
    }

    // Synchronize a real filesystem change with a precise publication phase.
    // No operation or result in the bridge is stubbed.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Obstruction {
        LastWrite,
        MissingStage,
        Directory,
        RegularFile,
        EditedEarlier,
        Cleanup,
    }
    thread_local! { static CHANGE: std::cell::Cell<Option<Obstruction>> = const { std::cell::Cell::new(None) }; }
    const LAST: &str = "manifest.json";
    const EARLIER: &str = "board.json";
    const PREVIOUS: &str = ".previous";
    pub(super) fn before_writes(stage: &Path) {
        if CHANGE.get() == Some(Obstruction::LastWrite) {
            CHANGE.take();
            std::fs::write(stage.join(LAST), b"another writer").unwrap();
        }
    }
    pub(super) fn before_last_install(stage: &Path, target: &Path) {
        use std::fs;
        if let Some(change) = CHANGE.take() {
            assert_eq!(target.file_name().unwrap(), LAST);
            match change {
                Obstruction::Directory => {
                    fs::create_dir(target).unwrap();
                    fs::write(target.join("notes"), b"another writer").unwrap();
                }
                Obstruction::RegularFile => fs::write(target, b"another writer").unwrap(),
                Obstruction::EditedEarlier | Obstruction::MissingStage => {
                    if change == Obstruction::EditedEarlier {
                        fs::write(target.with_file_name(EARLIER), b"another writer").unwrap();
                    }
                    fs::rename(stage.join(LAST), stage.parent().unwrap().join("held")).unwrap();
                }
                Obstruction::Cleanup => {
                    fs::write(stage.join(PREVIOUS).join("notes"), b"another writer").unwrap()
                }
                Obstruction::LastWrite => unreachable!(),
            }
        }
    }
    struct RollbackScratch(PathBuf);
    impl Drop for RollbackScratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn exercise_rollback(change: Obstruction) {
        use std::fs;
        let root = RollbackScratch(crate::scratch::create_dir(
            std::env::temp_dir(),
            "pcb-rollback",
        ));
        let mut spec = two_layer_via_spec("thermal");
        let mut db = AssetDb::new();
        let first = run_eda_cad_thermal_bridge(&spec, &root.0, &mut db).unwrap();
        let notes = first.out_dir.join("unrelated");
        fs::write(&notes, b"user notes").unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::fs::FileTimesExt;
            // Give the old file a distinct creation time so NTFS tunneling can
            // make it observably different from the fresh staged file.
            fs::OpenOptions::new()
                .write(true)
                .open(&first.artifact("board").unwrap().path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_created(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000),
                ))
                .unwrap();
        }
        let old = db.clone();
        let modes: Vec<_> = first
            .artifacts
            .iter()
            .map(|a| fs::metadata(&a.path).unwrap().permissions())
            .collect();
        spec.components[0].power_w += 0.3;
        spec.nets[0].current_a += 0.1;
        CHANGE.set(Some(change));
        let result = run_eda_cad_thermal_bridge(&spec, &root.0, &mut db);
        assert_eq!(CHANGE.take(), None, "did not reach the requested phase");
        let stages: Vec<_> = fs::read_dir(&root.0)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("."))
            .collect();
        let mut retained = None;
        if change == Obstruction::Cleanup {
            let published = result.unwrap();
            assert_eq!(stages.len(), 1);
            let foreign = stages[0].join(PREVIOUS).join("notes");
            assert_eq!(fs::read(&foreign).unwrap(), b"another writer");
            for art in &published.artifacts {
                assert!(
                    fs::read(&art.path).unwrap()
                        == db.get(art.asset_id).unwrap().payload.as_slice()
                );
            }
            retained = Some((foreign, b"another writer".to_vec()));
        } else {
            let error = result.expect_err("publication should have failed");
            assert!(matches!(error, EdaThermalBridgeError::Io { .. }));
            assert!(db.records().eq(old.records()));
            for record in old.records() {
                assert_eq!(db.dependencies(record.id), old.dependencies(record.id));
            }
            let blocked = match change {
                Obstruction::Directory | Obstruction::RegularFile => Some(LAST),
                Obstruction::EditedEarlier => Some(EARLIER),
                _ => None,
            };
            for (art, mode) in first.artifacts.iter().zip(modes) {
                let old_data = old.get(art.asset_id).unwrap().payload.as_slice();
                let file = art.path.file_name().unwrap();
                let original = if Some(file) == blocked.map(std::ffi::OsStr::new) {
                    let occupied = if art.path.is_dir() {
                        art.path.join("notes")
                    } else {
                        art.path.clone()
                    };
                    assert_eq!(fs::read(&occupied).unwrap(), b"another writer");
                    assert_eq!(stages.len(), 1, "lost original: {error}");
                    let backup = stages[0].join(PREVIOUS).join(file);
                    assert!(
                        error.to_string().contains(&backup.display().to_string()),
                        "{error}"
                    );
                    assert!(
                        error.to_string().contains(&art.path.display().to_string()),
                        "{error}"
                    );
                    fs::rename(&art.path, root.0.join("moved")).unwrap();
                    retained = Some((backup.clone(), old_data.to_vec()));
                    backup
                } else {
                    art.path.clone()
                };
                assert!(
                    fs::read(&original).unwrap() == old_data,
                    "{}",
                    art.path.display()
                );
                assert_eq!(fs::metadata(&original).unwrap().permissions(), mode);
            }
            if change == Obstruction::LastWrite {
                assert_eq!(stages.len(), 1, "removed another writer’s file");
                let path = stages[0].join(LAST);
                assert_eq!(fs::read(&path).unwrap(), b"another writer");
                assert!(
                    error.to_string().contains(&path.display().to_string()),
                    "{error}"
                );
                retained = Some((path, b"another writer".to_vec()));
            } else if change == Obstruction::MissingStage {
                assert!(stages.is_empty());
            }
        }
        assert_eq!(fs::read(&notes).unwrap(), b"user notes");
        let retry = run_eda_cad_thermal_bridge(&spec, &root.0, &mut db).unwrap();
        assert_ne!(first.thermal.total_power_w, retry.thermal.total_power_w);
        for art in &retry.artifacts {
            let bytes = fs::read(&art.path).unwrap();
            assert_eq!(sha256_hex(&bytes), art.sha256);
            assert!(bytes == db.get_by_uri(&art.uri).unwrap().payload.as_slice());
        }
        if let Some((path, bytes)) = retained {
            assert!(fs::read(path).unwrap() == bytes);
        }
        assert_eq!(fs::read(&notes).unwrap(), b"user notes");
    }

    #[test]
    fn pcb_rollback_last_write_keeps_unrelated_stage_file() {
        exercise_rollback(Obstruction::LastWrite);
    }
    #[test]
    fn pcb_rollback_missing_final_install_restores_all_members() {
        exercise_rollback(Obstruction::MissingStage);
    }
    #[test]
    fn pcb_rollback_blocked_restore_retains_old_report() {
        exercise_rollback(Obstruction::Directory);
    }
    #[test]
    fn pcb_rollback_late_file_survives_install() {
        exercise_rollback(Obstruction::RegularFile);
    }
    #[test]
    fn pcb_rollback_earlier_edit_and_backup_survive_rollback() {
        exercise_rollback(Obstruction::EditedEarlier);
    }
    #[test]
    fn pcb_rollback_cleanup_retains_notes_after_success() {
        exercise_rollback(Obstruction::Cleanup);
    }
}
