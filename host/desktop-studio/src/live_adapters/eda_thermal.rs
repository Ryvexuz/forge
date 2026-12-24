//! Adapts the open EDA board document ([`EdaBoardDocument`]) to the
//! thermal and enclosure bridge specification ([`EdaThermalBridgeSpec`]).
//!
//! Geometry, placements, mounting holes, keepouts, design rules, nets and
//! routed traces come directly from the live board document. Per-component
//! power dissipation and body height must be supplied explicitly by the
//! caller; missing values for any placed component fail closed with an error
//! naming that component.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;

use asset_db::AssetDb;
use eda_pcb::{Layer, NetId, Netlist, PadLayers, PadShape, compile_netlist};

use crate::eda_board_doc::EdaBoardDocument;
use crate::eda_cad_thermal_bridge::{
    ComponentSpec, EdaThermalBridgeError, EdaThermalBridgeReport, EdaThermalBridgeSpec,
    EnclosureSpec, GRID_RANGE, KeepoutSpec, MAX_BOARD_DIM_MM, MAX_COMPONENT_POWER_W,
    MAX_COMPONENTS, MAX_NET_CURRENT_A, MAX_PADS, MAX_RULE_MM, MAX_TRACE_POINTS, MIN_BOARD_DIM_MM,
    MountingHoleSpec, NetSpec, PadSpec, ThermalSpec, TraceSpec, ViaSpec,
    run_eda_cad_thermal_bridge, validate_bridge_name,
};

/// Geometric tolerance used for document consistency and trace chaining (mm).
const GEOM_TOL_MM: f64 = 1e-9;
/// Tolerance for matching consecutive trace widths when coalescing polylines.
const WIDTH_TOL_MM: f64 = 1e-12;
/// Default two-layer FR-4 board thickness, in millimetres.
pub const DEFAULT_BOARD_THICKNESS_MM: f64 = 1.6;
/// Default outer copper weight, in oz/ft^2.
pub const DEFAULT_COPPER_OZ: f64 = 1.0;

/// Caller-supplied thermal load and mechanical envelope for one placed component.
///
/// Both `power_w` and `height_mm` are required for every placed component on
/// the board. Omitting either returns [`EdaThermalAdapterError::MissingComponentThermal`]
/// naming the component rather than guessing a default.
#[derive(Debug, Clone, PartialEq)]
pub struct ComponentThermalInput {
    /// Steady-state power dissipated in the component body, in watts (`0.0..=1000.0`).
    pub power_w: Option<f64>,
    /// Body height above (top side) or below (bottom side) the board, in millimetres.
    pub height_mm: Option<f64>,
    /// Optional explicit `(body_width_mm, body_depth_mm)` in local unrotated
    /// coordinates. When `None`, derived deterministically from the placed pads.
    pub body_size_mm: Option<(f64, f64)>,
}

impl ComponentThermalInput {
    /// Constructs a component thermal input with required power (W) and body
    /// height (mm), deriving the planar body footprint from the placed pads.
    pub fn new(power_w: f64, height_mm: f64) -> Self {
        Self {
            power_w: Some(power_w),
            height_mm: Some(height_mm),
            body_size_mm: None,
        }
    }

    /// Constructs a component thermal input with explicit power (W), body
    /// height (mm) and unrotated package `(width_mm, depth_mm)`.
    pub fn with_body_size(
        power_w: f64,
        height_mm: f64,
        body_width_mm: f64,
        body_depth_mm: f64,
    ) -> Self {
        Self {
            power_w: Some(power_w),
            height_mm: Some(height_mm),
            body_size_mm: Some((body_width_mm, body_depth_mm)),
        }
    }
}

/// Caller-supplied stackup, enclosure, thermal solver and load inputs for
/// adapting an [`EdaBoardDocument`] to [`EdaThermalBridgeSpec`].
#[derive(Debug, Clone, PartialEq)]
pub struct EdaThermalAdapterConfig {
    /// Optional bridge run name override. When `None`, uses `doc.name`.
    pub name_override: Option<String>,
    /// Finished board thickness, in millimetres (`0.2..=10.0`).
    pub board_thickness_mm: f64,
    /// Outer copper weight on both layers, in oz/ft^2 (`0.5..=3.0`).
    pub copper_oz: f64,
    /// Required thermal load and body height per placed component, keyed by refdes.
    pub component_loads: BTreeMap<String, ComponentThermalInput>,
    /// Optional per-net DC currents in amperes, keyed by net name.
    /// The bridge applies the whole current to each trace segment, including
    /// parallel paths. Omitted nets default to zero. Unknown names are errors.
    pub net_currents_a: BTreeMap<String, f64>,
    /// Enclosure keepout clearances around the board.
    pub enclosure: EnclosureSpec,
    /// Thermal model parameters and solver grid.
    pub thermal: ThermalSpec,
}

impl Default for EdaThermalAdapterConfig {
    fn default() -> Self {
        Self {
            name_override: None,
            board_thickness_mm: DEFAULT_BOARD_THICKNESS_MM,
            copper_oz: DEFAULT_COPPER_OZ,
            component_loads: BTreeMap::new(),
            net_currents_a: BTreeMap::new(),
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
                mount_conductance_w_k: 0.5,
                max_component_temp_c: 105.0,
                max_trace_rise_c: 20.0,
                grid_nx: 60,
                grid_ny: 40,
            },
        }
    }
}

impl EdaThermalAdapterConfig {
    /// Creates a config with default stackup, enclosure and thermal parameters
    /// sized to a 1 mm cell grid for `board_width_mm x board_height_mm`, clamped
    /// to [`GRID_RANGE`].
    pub fn for_board_size(board_width_mm: f64, board_height_mm: f64) -> Self {
        let mut cfg = Self::default();
        if board_width_mm.is_finite() && board_width_mm > 0.0 {
            cfg.thermal.grid_nx =
                (board_width_mm.round() as usize).clamp(GRID_RANGE.0, GRID_RANGE.1);
        }
        if board_height_mm.is_finite() && board_height_mm > 0.0 {
            cfg.thermal.grid_ny =
                (board_height_mm.round() as usize).clamp(GRID_RANGE.0, GRID_RANGE.1);
        }
        cfg
    }

    /// Inserts or replaces the thermal input for `refdes`.
    #[allow(dead_code)]
    pub fn with_component_load(
        mut self,
        refdes: impl Into<String>,
        input: ComponentThermalInput,
    ) -> Self {
        self.component_loads.insert(refdes.into(), input);
        self
    }

    /// Inserts or replaces the DC current (amperes) for `net_name`.
    #[allow(dead_code)]
    pub fn with_net_current(mut self, net_name: impl Into<String>, current_a: f64) -> Self {
        self.net_currents_a.insert(net_name.into(), current_a);
        self
    }

    /// Keep an omitted load distinct from an explicit zero after validation.
    pub(crate) fn default_zero_amp_nets(&self, spec: &EdaThermalBridgeSpec) -> Vec<String> {
        spec.nets
            .iter()
            .filter(|net| !self.net_currents_a.contains_key(&net.name))
            .map(|net| net.name.clone())
            .collect()
    }
}

/// Every failure mode of the EDA-document-to-thermal adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EdaThermalAdapterError {
    /// A placed component is missing its caller-supplied power dissipation,
    /// body height, or both.
    MissingComponentThermal {
        refdes: String,
        missing: &'static str,
    },
    /// Caller supplied a component load or net current for an unknown refdes/net.
    UnknownReference(String),
    /// The source [`EdaBoardDocument`] is inconsistent or invalid.
    InvalidDocument(String),
    /// A caller-supplied or mapped value failed validation.
    InvalidInput(String),
    /// Running the underlying thermal bridge failed.
    Bridge(EdaThermalBridgeError),
}

impl fmt::Display for EdaThermalAdapterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingComponentThermal { refdes, missing } => {
                write!(f, "component `{refdes}` is missing required {missing}")
            }
            Self::UnknownReference(msg) => write!(f, "unknown reference: {msg}"),
            Self::InvalidDocument(msg) => write!(f, "invalid EDA board document: {msg}"),
            Self::InvalidInput(msg) => write!(f, "invalid thermal adapter input: {msg}"),
            Self::Bridge(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for EdaThermalAdapterError {}

impl From<EdaThermalBridgeError> for EdaThermalAdapterError {
    fn from(err: EdaThermalBridgeError) -> Self {
        Self::Bridge(err)
    }
}

/// Maps an open [`EdaBoardDocument`] and caller-supplied thermal/enclosure
/// inputs into a validated [`EdaThermalBridgeSpec`].
///
/// Fails closed on any inconsistency in the document, missing per-component
/// power or height, unknown component/net overrides, or bridge validation error.
pub fn eda_thermal_spec_from_document(
    doc: &EdaBoardDocument,
    config: &EdaThermalAdapterConfig,
) -> Result<EdaThermalBridgeSpec, EdaThermalAdapterError> {
    let name = config.name_override.as_deref().unwrap_or(&doc.name);
    validate_bridge_name(name).map_err(|e| EdaThermalAdapterError::InvalidInput(e.to_string()))?;

    validate_dimensions(doc)?;
    validate_design_rules(doc)?;

    // Validate board-level pad geometry, rotations, and net ownership via eda_pcb.
    doc.board.resolved_pads().map_err(|e| {
        EdaThermalAdapterError::InvalidDocument(format!("board pad/net check failed: {e}"))
    })?;

    let netlist = resolve_netlist(doc)?;
    let (components, placed_pins) = map_components(doc, config)?;
    let mounting_holes = map_mounting_holes(doc);
    let keepouts = map_keepouts(doc);
    let (nets, net_id_to_name) = map_nets(&netlist, &placed_pins, config)?;
    let traces = map_traces(doc, &net_id_to_name)?;
    let vias = map_vias(doc, &net_id_to_name)?;

    let spec = EdaThermalBridgeSpec {
        name: name.to_string(),
        board_width_mm: doc.board.width_mm,
        board_height_mm: doc.board.height_mm,
        board_thickness_mm: config.board_thickness_mm,
        copper_oz: config.copper_oz,
        clearance_mm: doc.rules.min_clearance_mm,
        min_trace_width_mm: doc.rules.min_trace_width_mm,
        design_rules: Some(doc.rules.clone()),
        mounting_holes,
        keepouts,
        components,
        nets,
        traces,
        vias,
        enclosure: config.enclosure.clone(),
        thermal: config.thermal.clone(),
    };

    spec.validate()
        .map_err(|e| EdaThermalAdapterError::InvalidInput(e.to_string()))?;
    Ok(spec)
}

/// Convenience helper that maps `doc` to [`EdaThermalBridgeSpec`] and runs
/// [`run_eda_cad_thermal_bridge`], writing artifacts to `out_dir/<name>/` and
/// publishing them into `db`.
#[allow(dead_code)]
pub fn run_eda_thermal_on_document(
    doc: &EdaBoardDocument,
    config: &EdaThermalAdapterConfig,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<EdaThermalBridgeReport, EdaThermalAdapterError> {
    let spec = eda_thermal_spec_from_document(doc, config)?;
    let report = run_eda_cad_thermal_bridge(&spec, out_dir, db)?;
    Ok(report)
}

fn validate_dimensions(doc: &EdaBoardDocument) -> Result<(), EdaThermalAdapterError> {
    if !doc.width_mm.is_finite()
        || !doc.height_mm.is_finite()
        || !doc.board.width_mm.is_finite()
        || !doc.board.height_mm.is_finite()
    {
        return Err(EdaThermalAdapterError::InvalidDocument(
            "board dimensions must be finite".into(),
        ));
    }
    if (doc.width_mm - doc.board.width_mm).abs() > GEOM_TOL_MM
        || (doc.height_mm - doc.board.height_mm).abs() > GEOM_TOL_MM
    {
        return Err(EdaThermalAdapterError::InvalidDocument(format!(
            "document outline ({} x {} mm) does not match board outline ({} x {} mm)",
            doc.width_mm, doc.height_mm, doc.board.width_mm, doc.board.height_mm
        )));
    }
    if !(MIN_BOARD_DIM_MM..=MAX_BOARD_DIM_MM).contains(&doc.board.width_mm)
        || !(MIN_BOARD_DIM_MM..=MAX_BOARD_DIM_MM).contains(&doc.board.height_mm)
    {
        return Err(EdaThermalAdapterError::InvalidDocument(format!(
            "board outline ({} x {} mm) outside supported range {MIN_BOARD_DIM_MM}..={MAX_BOARD_DIM_MM} mm",
            doc.board.width_mm, doc.board.height_mm
        )));
    }
    Ok(())
}

fn validate_design_rules(doc: &EdaBoardDocument) -> Result<(), EdaThermalAdapterError> {
    let cl = doc.rules.min_clearance_mm;
    let tw = doc.rules.min_trace_width_mm;
    let dr = doc.rules.min_drill_mm;
    let ar = doc.rules.min_annular_ring_mm;
    let d2c = doc.rules.min_drill_to_copper_mm;
    let d2d = doc.rules.min_drill_to_drill_mm;
    let edge = doc.rules.min_edge_clearance_mm;
    if !cl.is_finite() || cl <= 0.0 || cl > MAX_RULE_MM {
        return Err(EdaThermalAdapterError::InvalidDocument(format!(
            "rules.min_clearance_mm ({cl}) must be finite and in (0, {MAX_RULE_MM}]"
        )));
    }
    if !tw.is_finite() || tw <= 0.0 || tw > MAX_RULE_MM {
        return Err(EdaThermalAdapterError::InvalidDocument(format!(
            "rules.min_trace_width_mm ({tw}) must be finite and in (0, {MAX_RULE_MM}]"
        )));
    }
    if !dr.is_finite() || dr <= 0.0 || dr > 20.0 {
        return Err(EdaThermalAdapterError::InvalidDocument(format!(
            "rules.min_drill_mm ({dr}) must be finite and in (0, 20.0]"
        )));
    }
    for (field, val) in [
        ("min_annular_ring_mm", ar),
        ("min_drill_to_copper_mm", d2c),
        ("min_drill_to_drill_mm", d2d),
        ("min_edge_clearance_mm", edge),
    ] {
        if !val.is_finite() || !(0.0..=MAX_RULE_MM).contains(&val) {
            return Err(EdaThermalAdapterError::InvalidDocument(format!(
                "rules.{field} ({val}) must be finite and in 0.0..={MAX_RULE_MM}"
            )));
        }
    }
    Ok(())
}

fn resolve_netlist(doc: &EdaBoardDocument) -> Result<Netlist, EdaThermalAdapterError> {
    let has_schematic = !doc.schematic.components.is_empty() || !doc.schematic.nets.is_empty();
    if has_schematic {
        let compiled = compile_netlist(&doc.schematic).map_err(|e| {
            EdaThermalAdapterError::InvalidDocument(format!(
                "schematic ERC/netlist compilation failed: {e}"
            ))
        })?;
        if doc.board.netlist.nets.is_empty() {
            if !doc.board.traces.is_empty() || !doc.board.vias.is_empty() {
                return Err(EdaThermalAdapterError::InvalidDocument(
                    "board has routed traces or vias but an empty compiled netlist".into(),
                ));
            }
            return Ok(compiled);
        }
        if doc.board.netlist != compiled {
            return Err(EdaThermalAdapterError::InvalidDocument(
                "board netlist is out of sync with schematic; recompile netlist first".into(),
            ));
        }
    }
    Ok(doc.board.netlist.clone())
}

/// Set of placed `(refdes, pin)` pairs on the board.
type PlacedPinSet = BTreeSet<(String, String)>;
/// Convenience result alias for adapter helpers.
type AdapterResult<T> = Result<T, EdaThermalAdapterError>;

fn map_components(
    doc: &EdaBoardDocument,
    config: &EdaThermalAdapterConfig,
) -> AdapterResult<(Vec<ComponentSpec>, PlacedPinSet)> {
    if doc.board.placements.is_empty() || doc.board.placements.len() > MAX_COMPONENTS {
        return Err(EdaThermalAdapterError::InvalidDocument(format!(
            "board must have 1..={MAX_COMPONENTS} placed components (found {})",
            doc.board.placements.len()
        )));
    }

    let placed_refdes: BTreeSet<&str> = doc
        .board
        .placements
        .iter()
        .map(|p| p.refdes.as_str())
        .collect();
    for refdes in config.component_loads.keys() {
        if !placed_refdes.contains(refdes.as_str()) {
            return Err(EdaThermalAdapterError::UnknownReference(format!(
                "thermal load provided for unplaced or unknown component `{refdes}`"
            )));
        }
    }

    let mut components = Vec::with_capacity(doc.board.placements.len());
    let mut placed_pins = BTreeSet::new();

    for pl in &doc.board.placements {
        let Some(load) = config.component_loads.get(&pl.refdes) else {
            return Err(EdaThermalAdapterError::MissingComponentThermal {
                refdes: pl.refdes.clone(),
                missing: "power_w and height_mm",
            });
        };
        let (power_w, height_mm) = match (load.power_w, load.height_mm) {
            (Some(p), Some(h)) => (p, h),
            (None, None) => {
                return Err(EdaThermalAdapterError::MissingComponentThermal {
                    refdes: pl.refdes.clone(),
                    missing: "power_w and height_mm",
                });
            }
            (None, Some(_)) => {
                return Err(EdaThermalAdapterError::MissingComponentThermal {
                    refdes: pl.refdes.clone(),
                    missing: "power_w",
                });
            }
            (Some(_), None) => {
                return Err(EdaThermalAdapterError::MissingComponentThermal {
                    refdes: pl.refdes.clone(),
                    missing: "height_mm",
                });
            }
        };

        if !power_w.is_finite() || !(0.0..=MAX_COMPONENT_POWER_W).contains(&power_w) {
            return Err(EdaThermalAdapterError::InvalidInput(format!(
                "component `{}` power_w ({power_w}) must be finite and in 0.0..={MAX_COMPONENT_POWER_W}",
                pl.refdes
            )));
        }
        if !height_mm.is_finite() || height_mm <= 0.0 || height_mm > 500.0 {
            return Err(EdaThermalAdapterError::InvalidInput(format!(
                "component `{}` height_mm ({height_mm}) must be finite and in (0, 500.0]",
                pl.refdes
            )));
        }

        if pl.pads.is_empty() || pl.pads.len() > MAX_PADS {
            return Err(EdaThermalAdapterError::InvalidDocument(format!(
                "component `{}` must have 1..={MAX_PADS} pads (found {})",
                pl.refdes,
                pl.pads.len()
            )));
        }

        let default_layers = match pl.side {
            Layer::TopCopper => PadLayers::TopOnly,
            Layer::BottomCopper => PadLayers::BottomOnly,
        };
        let mut pads = Vec::with_capacity(pl.pads.len());
        for pad in &pl.pads {
            let (width_mm, height_mm, shape) = match pad.shape {
                PadShape::Circle { diameter_mm } => (diameter_mm, diameter_mm, Some(pad.shape)),
                PadShape::Rect {
                    width_mm,
                    height_mm,
                } => (width_mm, height_mm, None),
                PadShape::Oblong {
                    width_mm,
                    height_mm,
                } => (width_mm, height_mm, Some(pad.shape)),
            };
            let layers = (pad.layers != default_layers).then_some(pad.layers);
            placed_pins.insert((pl.refdes.clone(), pad.pin.clone()));
            pads.push(PadSpec {
                pin: pad.pin.clone(),
                rel_x_mm: pad.rel_x_mm,
                rel_y_mm: pad.rel_y_mm,
                width_mm,
                height_mm,
                drill_mm: pad.drill_mm,
                layers,
                shape,
            });
        }

        let (body_width_mm, body_depth_mm) = match load.body_size_mm {
            Some((bw, bd)) => {
                if !bw.is_finite() || bw <= 0.0 || bw > MAX_BOARD_DIM_MM {
                    return Err(EdaThermalAdapterError::InvalidInput(format!(
                        "component `{}` body_width_mm ({bw}) must be finite and in (0, {MAX_BOARD_DIM_MM}]",
                        pl.refdes
                    )));
                }
                if !bd.is_finite() || bd <= 0.0 || bd > MAX_BOARD_DIM_MM {
                    return Err(EdaThermalAdapterError::InvalidInput(format!(
                        "component `{}` body_depth_mm ({bd}) must be finite and in (0, {MAX_BOARD_DIM_MM}]",
                        pl.refdes
                    )));
                }
                (bw, bd)
            }
            None => derive_body_size_from_pads(&pads),
        };

        components.push(ComponentSpec {
            refdes: pl.refdes.clone(),
            x_mm: pl.x_mm,
            y_mm: pl.y_mm,
            rotation_deg: pl.rotation_deg,
            side: pl.side,
            body_width_mm,
            body_depth_mm,
            height_mm,
            power_w,
            pads,
        });
    }

    Ok((components, placed_pins))
}

/// Computes the deterministic unrotated planar envelope enclosing all pads of a
/// component.
fn derive_body_size_from_pads(pads: &[PadSpec]) -> (f64, f64) {
    let mut min_x = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for pad in pads {
        let hw = pad.width_mm * 0.5;
        let hh = pad.height_mm * 0.5;
        min_x = min_x.min(pad.rel_x_mm - hw);
        max_x = max_x.max(pad.rel_x_mm + hw);
        min_y = min_y.min(pad.rel_y_mm - hh);
        max_y = max_y.max(pad.rel_y_mm + hh);
    }
    (max_x - min_x, max_y - min_y)
}

fn map_mounting_holes(doc: &EdaBoardDocument) -> Vec<MountingHoleSpec> {
    doc.board
        .mounting_holes
        .iter()
        .map(|h| MountingHoleSpec {
            x_mm: h.x_mm,
            y_mm: h.y_mm,
            drill_mm: h.drill_mm,
        })
        .collect()
}

fn map_keepouts(doc: &EdaBoardDocument) -> Vec<KeepoutSpec> {
    doc.board
        .keepouts
        .iter()
        .map(|k| KeepoutSpec {
            min_x_mm: k.min_x_mm,
            min_y_mm: k.min_y_mm,
            max_x_mm: k.max_x_mm,
            max_y_mm: k.max_y_mm,
            layer: k.layer,
        })
        .collect()
}

fn map_nets(
    netlist: &Netlist,
    placed_pins: &PlacedPinSet,
    config: &EdaThermalAdapterConfig,
) -> AdapterResult<(Vec<NetSpec>, BTreeMap<NetId, String>)> {
    let mut net_id_to_name = BTreeMap::new();
    let mut known_nets = BTreeSet::new();
    for entry in &netlist.nets {
        net_id_to_name.insert(entry.id, entry.name.clone());
        known_nets.insert(entry.name.as_str());
    }

    for (net_name, &current_a) in &config.net_currents_a {
        if !known_nets.contains(net_name.as_str()) {
            return Err(EdaThermalAdapterError::UnknownReference(format!(
                "DC current provided for unknown net `{net_name}`"
            )));
        }
        if !current_a.is_finite() || !(0.0..=MAX_NET_CURRENT_A).contains(&current_a) {
            return Err(EdaThermalAdapterError::InvalidInput(format!(
                "net `{net_name}` current_a ({current_a}) must be finite and in 0.0..={MAX_NET_CURRENT_A}"
            )));
        }
    }

    let mut nets = Vec::with_capacity(netlist.nets.len());
    for entry in &netlist.nets {
        let mut pins = Vec::with_capacity(entry.pins.len());
        for pr in &entry.pins {
            let key = (pr.refdes.clone(), pr.pin.clone());
            if !placed_pins.contains(&key) {
                return Err(EdaThermalAdapterError::InvalidDocument(format!(
                    "net `{}` references pin `{}.{}` which is not on any placed component",
                    entry.name, pr.refdes, pr.pin
                )));
            }
            pins.push(key);
        }
        let current_a = config
            .net_currents_a
            .get(&entry.name)
            .copied()
            .unwrap_or(0.0);
        nets.push(NetSpec {
            name: entry.name.clone(),
            pins,
            current_a,
        });
    }

    Ok((nets, net_id_to_name))
}

fn map_traces(
    doc: &EdaBoardDocument,
    net_id_to_name: &BTreeMap<NetId, String>,
) -> Result<Vec<TraceSpec>, EdaThermalAdapterError> {
    let mut traces: Vec<TraceSpec> = Vec::new();
    for (idx, seg) in doc.board.traces.iter().enumerate() {
        let Some(net_name) = net_id_to_name.get(&seg.net_id) else {
            return Err(EdaThermalAdapterError::InvalidDocument(format!(
                "traces[{idx}] references unknown net_id {}",
                seg.net_id.0
            )));
        };
        if !seg.start[0].is_finite()
            || !seg.start[1].is_finite()
            || !seg.end[0].is_finite()
            || !seg.end[1].is_finite()
        {
            return Err(EdaThermalAdapterError::InvalidDocument(format!(
                "traces[{idx}] on net `{net_name}` has non-finite endpoint"
            )));
        }
        if !seg.width_mm.is_finite() || seg.width_mm <= 0.0 {
            return Err(EdaThermalAdapterError::InvalidDocument(format!(
                "traces[{idx}] on net `{net_name}` has invalid width_mm {}",
                seg.width_mm
            )));
        }
        if dist_2d(seg.start, seg.end) <= GEOM_TOL_MM {
            return Err(EdaThermalAdapterError::InvalidDocument(format!(
                "traces[{idx}] on net `{net_name}` has zero length"
            )));
        }

        let can_chain = traces.last().is_some_and(|prev| {
            prev.net == *net_name
                && prev.layer == seg.layer
                && (prev.width_mm - seg.width_mm).abs() <= WIDTH_TOL_MM
                && prev.points_mm.len() < MAX_TRACE_POINTS
                && prev
                    .points_mm
                    .last()
                    .is_some_and(|&end_pt| dist_2d(end_pt, seg.start) <= GEOM_TOL_MM)
        });

        if can_chain {
            if let Some(prev) = traces.last_mut() {
                prev.points_mm.push(seg.end);
            }
        } else {
            traces.push(TraceSpec {
                net: net_name.clone(),
                layer: seg.layer,
                points_mm: vec![seg.start, seg.end],
                width_mm: seg.width_mm,
            });
        }
    }
    Ok(traces)
}

fn map_vias(
    doc: &EdaBoardDocument,
    net_id_to_name: &BTreeMap<NetId, String>,
) -> Result<Vec<ViaSpec>, EdaThermalAdapterError> {
    let mut vias = Vec::with_capacity(doc.board.vias.len());
    for (idx, via) in doc.board.vias.iter().enumerate() {
        let Some(net_name) = net_id_to_name.get(&via.net_id) else {
            return Err(EdaThermalAdapterError::InvalidDocument(format!(
                "vias[{idx}] references unknown net_id {}",
                via.net_id.0
            )));
        };
        if !via.x_mm.is_finite() || !via.y_mm.is_finite() {
            return Err(EdaThermalAdapterError::InvalidDocument(format!(
                "vias[{idx}] on net `{net_name}` has non-finite coordinates"
            )));
        }
        if !via.pad_diameter_mm.is_finite() || via.pad_diameter_mm <= 0.0 {
            return Err(EdaThermalAdapterError::InvalidDocument(format!(
                "vias[{idx}] on net `{net_name}` has invalid pad_diameter_mm {}",
                via.pad_diameter_mm
            )));
        }
        if !via.drill_mm.is_finite() || via.drill_mm <= 0.0 {
            return Err(EdaThermalAdapterError::InvalidDocument(format!(
                "vias[{idx}] on net `{net_name}` has invalid drill_mm {}",
                via.drill_mm
            )));
        }
        vias.push(ViaSpec {
            net: net_name.clone(),
            x_mm: via.x_mm,
            y_mm: via.y_mm,
            pad_diameter_mm: via.pad_diameter_mm,
            drill_mm: via.drill_mm,
        });
    }
    Ok(vias)
}

fn dist_2d(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}
