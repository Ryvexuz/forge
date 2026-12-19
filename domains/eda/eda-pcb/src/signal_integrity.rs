use std::collections::{BTreeMap, BTreeSet};

use crate::board::{Layer, PcbBoard, check_finite, check_pos_finite, dist_point_point};
use crate::error::EdaError;
use crate::schematic::NetId;

/// Exact millimeter-to-mil conversion factor (`1 mil = 0.0254 mm`).
pub const MM_PER_MIL: f64 = 0.0254;

/// Nominal copper foil thickness in millimeters per oz/ft² (`1 oz/ft² = 0.035 mm ≈ 1.378 mil`).
pub const COPPER_THICKNESS_MM_PER_OZ: f64 = 0.035;

const IPC2221_K_EXTERNAL: f64 = 0.048;
const IPC2221_K_INTERNAL: f64 = 0.024;
const IPC2221_TEMP_EXPONENT: f64 = 0.44;
const IPC2221_AREA_EXPONENT: f64 = 0.725;

const MIN_COPPER_OZ: f64 = 0.25;
const MAX_COPPER_OZ: f64 = 6.0;
const MIN_STACKUP_ER: f64 = 1.0;
const MAX_STACKUP_ER: f64 = 15.0;
const MIN_MICROSTRIP_W_OVER_H: f64 = 0.1;
const MAX_MICROSTRIP_W_OVER_H: f64 = 2.0;

/// Two-layer PCB stackup parameters used for impedance and current-capacity analysis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stackup {
    /// Copper weight in oz/ft² for `[Layer::TopCopper, Layer::BottomCopper]`.
    pub copper_oz: [f64; 2],
    /// Dielectric thickness between copper layers in millimeters.
    pub dielectric_thickness_mm: f64,
    /// Relative permittivity (dielectric constant, εr) of the substrate.
    pub er: f64,
}

impl Stackup {
    /// Creates and validates a two-layer stackup.
    pub fn new(
        copper_oz: [f64; 2],
        dielectric_thickness_mm: f64,
        er: f64,
    ) -> Result<Self, EdaError> {
        let stackup = Self {
            copper_oz,
            dielectric_thickness_mm,
            er,
        };
        stackup.validate()?;
        Ok(stackup)
    }

    /// Validates that all fields are finite, `copper_oz` entries lie in `[0.25, 6.0]`,
    /// `dielectric_thickness_mm > 0.0`, and `er` lies in `[1.0, 15.0]`.
    pub fn validate(&self) -> Result<(), EdaError> {
        for (idx, &oz) in self.copper_oz.iter().enumerate() {
            let ctx = if idx == 0 {
                "stackup.copper_oz[TopCopper]"
            } else {
                "stackup.copper_oz[BottomCopper]"
            };
            check_finite(oz, ctx)?;
            if !(MIN_COPPER_OZ..=MAX_COPPER_OZ).contains(&oz) {
                return Err(EdaError::invalid_input(
                    ctx,
                    format!("{ctx} must be in [{MIN_COPPER_OZ}, {MAX_COPPER_OZ}], got {oz}"),
                ));
            }
        }
        check_pos_finite(
            self.dielectric_thickness_mm,
            "stackup.dielectric_thickness_mm",
        )?;
        check_finite(self.er, "stackup.er")?;
        if !(MIN_STACKUP_ER..=MAX_STACKUP_ER).contains(&self.er) {
            return Err(EdaError::invalid_input(
                "stackup.er",
                format!(
                    "stackup.er must be in [{MIN_STACKUP_ER}, {MAX_STACKUP_ER}], got {}",
                    self.er
                ),
            ));
        }
        Ok(())
    }

    /// Returns the copper thickness on `layer` in millimeters.
    pub fn copper_thickness_mm(&self, layer: Layer) -> f64 {
        self.copper_oz[layer.index()] * COPPER_THICKNESS_MM_PER_OZ
    }
}

/// Computes single-ended microstrip characteristic impedance in ohms using IPC-2141A:
/// `Z0 = (87 / sqrt(er + 1.41)) * ln(5.98 * h / (0.8 * w + t))`.
///
/// Rejects non-finite inputs, `w_mm <= 0`, `h_mm <= 0`, `t_mm < 0`,
/// `w_mm / h_mm` outside `(0.1, 2.0)`, `er` outside `(1.0, 15.0)`,
/// and non-positive or non-finite logarithm arguments.
pub fn microstrip_z0_ohms(w_mm: f64, h_mm: f64, t_mm: f64, er: f64) -> Result<f64, EdaError> {
    check_pos_finite(w_mm, "microstrip w_mm")?;
    check_pos_finite(h_mm, "microstrip h_mm")?;
    check_finite(t_mm, "microstrip t_mm")?;
    if t_mm < 0.0 {
        return Err(EdaError::invalid_input(
            "microstrip t_mm",
            format!("microstrip t_mm must be >= 0, got {t_mm}"),
        ));
    }
    check_finite(er, "microstrip er")?;
    if !(er > MIN_STACKUP_ER && er < MAX_STACKUP_ER) {
        return Err(EdaError::invalid_input(
            "microstrip er",
            format!("microstrip er must be in ({MIN_STACKUP_ER}, {MAX_STACKUP_ER}), got {er}"),
        ));
    }

    let w_over_h = w_mm / h_mm;
    check_finite(w_over_h, "microstrip w/h")?;
    if !(w_over_h > MIN_MICROSTRIP_W_OVER_H && w_over_h < MAX_MICROSTRIP_W_OVER_H) {
        return Err(EdaError::invalid_input(
            "microstrip w/h",
            format!(
                "microstrip w/h must be in ({MIN_MICROSTRIP_W_OVER_H}, {MAX_MICROSTRIP_W_OVER_H}), got {w_over_h}"
            ),
        ));
    }

    let denom = 0.8 * w_mm + t_mm;
    let log_arg = 5.98 * h_mm / denom;
    check_pos_finite(log_arg, "microstrip log argument")?;

    let z0 = 87.0 / (er + 1.41).sqrt() * log_arg.ln();
    check_finite(z0, "microstrip z0_ohms")?;
    Ok(z0)
}

/// Computes maximum continuous trace current in amperes using IPC-2221:
/// `I = k * ΔT^0.44 * A^0.725`, where `A` is cross-sectional area in mil²
/// and `k = 0.048` (external layers) or `0.024` (internal layers).
///
/// Uses [`MM_PER_MIL`] (`0.0254`) and [`COPPER_THICKNESS_MM_PER_OZ`] (`0.035`).
/// Rejects non-finite or non-positive inputs.
pub fn ipc2221_max_current_a(
    width_mm: f64,
    copper_oz: f64,
    temp_rise_c: f64,
    external: bool,
) -> Result<f64, EdaError> {
    check_pos_finite(width_mm, "ipc2221 width_mm")?;
    check_pos_finite(copper_oz, "ipc2221 copper_oz")?;
    check_pos_finite(temp_rise_c, "ipc2221 temp_rise_c")?;

    let k = if external {
        IPC2221_K_EXTERNAL
    } else {
        IPC2221_K_INTERNAL
    };
    let width_mil = width_mm / MM_PER_MIL;
    let thickness_mil = copper_oz * COPPER_THICKNESS_MM_PER_OZ / MM_PER_MIL;
    let area_mil2 = width_mil * thickness_mil;
    let current_a =
        k * temp_rise_c.powf(IPC2221_TEMP_EXPONENT) * area_mil2.powf(IPC2221_AREA_EXPONENT);
    check_pos_finite(current_a, "ipc2221 current_a")?;
    Ok(current_a)
}

/// Computes minimum trace width in millimeters required for `current_a` under IPC-2221.
///
/// This is the exact algebraic inverse of [`ipc2221_max_current_a`] using the same
/// [`MM_PER_MIL`] (`0.0254`) and [`COPPER_THICKNESS_MM_PER_OZ`] (`0.035`) constants.
/// Rejects non-finite or non-positive inputs.
pub fn ipc2221_min_width_mm(
    current_a: f64,
    copper_oz: f64,
    temp_rise_c: f64,
    external: bool,
) -> Result<f64, EdaError> {
    check_pos_finite(current_a, "ipc2221 current_a")?;
    check_pos_finite(copper_oz, "ipc2221 copper_oz")?;
    check_pos_finite(temp_rise_c, "ipc2221 temp_rise_c")?;

    let k = if external {
        IPC2221_K_EXTERNAL
    } else {
        IPC2221_K_INTERNAL
    };
    let area_mil2 = (current_a / (k * temp_rise_c.powf(IPC2221_TEMP_EXPONENT)))
        .powf(1.0 / IPC2221_AREA_EXPONENT);
    let thickness_mil = copper_oz * COPPER_THICKNESS_MM_PER_OZ / MM_PER_MIL;
    let width_mm = (area_mil2 / thickness_mil) * MM_PER_MIL;
    check_pos_finite(width_mm, "ipc2221 width_mm")?;
    Ok(width_mm)
}

/// Routed trace length, segment count, and via count summary for a single net.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct NetLength {
    /// Total Euclidean routed trace length across both layers in millimeters.
    pub routed_mm: f64,
    /// Number of trace segments belonging to the net.
    pub segments: usize,
    /// Number of vias belonging to the net.
    pub vias: usize,
    /// Routed trace length per layer `[Layer::TopCopper, Layer::BottomCopper]` in millimeters.
    pub per_layer_mm: [f64; 2],
}

/// Reports routed length, segment count, via count, and per-layer lengths for every net.
///
/// Seeds every net declared in `board.netlist.nets` with zeroed counters so unrouted
/// nets are explicitly represented alongside routed nets, and also accumulates any
/// trace or via referencing a net ID not yet in the map.
pub fn net_length_report(board: &PcbBoard) -> BTreeMap<NetId, NetLength> {
    let mut report: BTreeMap<NetId, NetLength> = BTreeMap::new();
    for net in &board.netlist.nets {
        report.entry(net.id).or_default();
    }
    for trace in &board.traces {
        let entry = report.entry(trace.net_id).or_default();
        let len = dist_point_point(trace.start, trace.end);
        entry.routed_mm += len;
        entry.per_layer_mm[trace.layer.index()] += len;
        entry.segments += 1;
    }
    for via in &board.vias {
        let entry = report.entry(via.net_id).or_default();
        entry.vias += 1;
    }
    report
}

/// Result of checking routed length matching across a group of nets.
#[derive(Debug, Clone, PartialEq)]
pub struct LengthMatchReport {
    /// Net with the longest routed length and its length in millimeters.
    pub longest: (NetId, f64),
    /// Net with the shortest routed length and its length in millimeters.
    pub shortest: (NetId, f64),
    /// Difference `longest.1 - shortest.1` in millimeters.
    pub skew_mm: f64,
    /// Nets whose routed length exceeds `shortest.1 + tolerance_mm`.
    pub violations: Vec<NetId>,
}

/// Checks routed length matching across `group` against `tolerance_mm`.
///
/// Rejects non-finite or negative `tolerance_mm`, empty `group`, and unknown `NetId`s
/// not present in `board.netlist.nets` or board copper. A net passes when
/// `length - shortest.1 <= tolerance_mm` (exact equality passes).
pub fn check_length_match(
    board: &PcbBoard,
    group: &[NetId],
    tolerance_mm: f64,
) -> Result<LengthMatchReport, EdaError> {
    check_finite(tolerance_mm, "check_length_match tolerance_mm")?;
    if tolerance_mm < 0.0 {
        return Err(EdaError::invalid_input(
            "check_length_match tolerance_mm",
            format!("tolerance_mm must be >= 0, got {tolerance_mm}"),
        ));
    }
    if group.is_empty() {
        return Err(EdaError::invalid_input(
            "check_length_match",
            "net group cannot be empty",
        ));
    }

    let lengths = net_length_report(board);
    let mut group_lengths = Vec::with_capacity(group.len());
    let mut seen = BTreeSet::new();
    for &net_id in group {
        let Some(info) = lengths.get(&net_id) else {
            return Err(EdaError::invalid_input(
                "check_length_match",
                format!("unknown net {}", net_id.0),
            ));
        };
        if !info.routed_mm.is_finite() {
            return Err(EdaError::non_finite(format!(
                "check_length_match net {} routed_mm",
                net_id.0
            )));
        }
        if seen.insert(net_id) {
            group_lengths.push((net_id, info.routed_mm));
        }
    }

    let mut longest = group_lengths[0];
    let mut shortest = group_lengths[0];
    for &(net_id, len) in &group_lengths[1..] {
        if len > longest.1 {
            longest = (net_id, len);
        }
        if len < shortest.1 {
            shortest = (net_id, len);
        }
    }

    let skew_mm = longest.1 - shortest.1;
    let violations = group_lengths
        .into_iter()
        .filter_map(|(net_id, len)| (len - shortest.1 > tolerance_mm).then_some(net_id))
        .collect();

    Ok(LengthMatchReport {
        longest,
        shortest,
        skew_mm,
        violations,
    })
}

/// A trace segment narrower than the IPC-2221 minimum width for its net current.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurrentViolation {
    /// Index of the violating trace segment in `board.traces`.
    pub trace_index: usize,
    /// Net owning the violating trace segment.
    pub net: NetId,
    /// Actual trace width in millimeters.
    pub width_mm: f64,
    /// Required minimum trace width in millimeters.
    pub required_width_mm: f64,
}

/// Checks every trace segment whose net appears in `net_currents` against the IPC-2221
/// minimum width for `max_rise_c`.
///
/// Both layers of a two-layer [`PcbBoard`] (`TopCopper`, `BottomCopper`) are external
/// layers (`external = true`). If `stackup` or `max_rise_c` is invalid, returns an empty
/// vector. Traces whose net is absent from `net_currents`, or whose assigned current is
/// non-finite or non-positive, are skipped.
pub fn check_trace_currents(
    board: &PcbBoard,
    stackup: &Stackup,
    net_currents: &BTreeMap<NetId, f64>,
    max_rise_c: f64,
) -> Vec<CurrentViolation> {
    if stackup.validate().is_err() || !max_rise_c.is_finite() || max_rise_c <= 0.0 {
        return Vec::new();
    }

    let mut violations = Vec::new();
    for (trace_index, trace) in board.traces.iter().enumerate() {
        let Some(&current_a) = net_currents.get(&trace.net_id) else {
            continue;
        };
        let copper_oz = stackup.copper_oz[trace.layer.index()];
        let Ok(required_width_mm) = ipc2221_min_width_mm(current_a, copper_oz, max_rise_c, true)
        else {
            continue;
        };
        if !trace.width_mm.is_finite() || trace.width_mm < required_width_mm {
            violations.push(CurrentViolation {
                trace_index,
                net: trace.net_id,
                width_mm: trace.width_mm,
                required_width_mm,
            });
        }
    }
    violations
}

/// Computes single-ended microstrip impedance `(trace_index, z0_ohms)` for every trace
/// segment within the IPC-2141A validity range.
///
/// Returns an empty vector if `stackup` is invalid. Traces whose geometry falls outside
/// the IPC-2141A validity range (e.g. `w/h` outside `(0.1, 2.0)` or `er` outside
/// `(1.0, 15.0)`) are omitted.
pub fn trace_impedance_report(board: &PcbBoard, stackup: &Stackup) -> Vec<(usize, f64)> {
    if stackup.validate().is_err() {
        return Vec::new();
    }

    let mut out = Vec::new();
    for (trace_index, trace) in board.traces.iter().enumerate() {
        let t_mm = stackup.copper_thickness_mm(trace.layer);
        if let Ok(z0) = microstrip_z0_ohms(
            trace.width_mm,
            stackup.dielectric_thickness_mm,
            t_mm,
            stackup.er,
        ) {
            out.push((trace_index, z0));
        }
    }
    out
}
