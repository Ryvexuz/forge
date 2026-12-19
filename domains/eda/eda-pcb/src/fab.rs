use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::board::{
    FootprintPlacement, Geom2D, Layer, PadLayers, PadShape, PcbBoard, ResolvedPad, check_finite,
    check_pos_finite, dist_point_point, geom_distance,
};
use crate::copper_zone::compute_board_zone_fills;
use crate::drc::{DesignRules, enforce_drc};
use crate::error::EdaError;
use crate::schematic::{NetId, Schematic};

const GERBER_SCALE: f64 = 1_000_000.0; // FSLAX36Y36 in mm => 1e-6 mm per unit

#[derive(Debug, Clone, PartialEq)]
pub enum GerberPrimitive {
    Draw {
        start: [f64; 2],
        end: [f64; 2],
        width_mm: f64,
    },
    Flash {
        center: [f64; 2],
        shape: PadShape,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedGerber {
    pub unit_mm: bool,
    pub primitives: Vec<GerberPrimitive>,
    pub aperture_count: usize,
    pub file_attributes: BTreeMap<String, String>,
    /// Gerber X2 aperture attributes (`%TA*%`) attached to each aperture D-code when
    /// its `%ADD*%` was parsed (spec rev. 2024.05, §5.3). Apertures defined with an
    /// empty attribute dictionary map to an empty set. Standard names keep no leading
    /// dot, matching `file_attributes` (e.g. `"AperFunction"`).
    pub aperture_attributes: BTreeMap<u32, BTreeMap<String, String>>,
    /// D-code that created each entry of `primitives` (parallel vector).
    pub primitive_apertures: Vec<u32>,
    /// Closed polygon contours parsed from `G36*`..`G37*` region statements (copper zone pours).
    pub regions: Vec<Vec<[f64; 2]>>,
}

impl ParsedGerber {
    pub fn file_function(&self) -> Option<&str> {
        self.file_attributes.get("FileFunction").map(String::as_str)
    }

    /// `%TF.FilePolarity*%` value (spec rev. 2024.05, §5.6.4), if present.
    pub fn file_polarity(&self) -> Option<&str> {
        self.file_attributes.get("FilePolarity").map(String::as_str)
    }

    /// `.AperFunction` attached to aperture `d_code` (spec rev. 2024.05, §5.6.10).
    pub fn aperture_function(&self, d_code: u32) -> Option<&str> {
        self.aperture_attributes
            .get(&d_code)
            .and_then(|attrs| attrs.get("AperFunction"))
            .map(String::as_str)
    }

    /// `.AperFunction` of the aperture that created `primitives[idx]`.
    pub fn primitive_function(&self, idx: usize) -> Option<&str> {
        self.primitive_apertures
            .get(idx)
            .and_then(|&d| self.aperture_function(d))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrillHit {
    pub x_mm: f64,
    pub y_mm: f64,
    pub diameter_mm: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedExcellon {
    pub unit_mm: bool,
    pub tool_count: usize,
    pub hits: Vec<DrillHit>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FabOutputs {
    pub top_copper_gbr: String,
    pub bottom_copper_gbr: String,
    pub drill_excellon: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FabVerificationReport {
    pub top_draws: usize,
    pub top_flashes: usize,
    pub bottom_draws: usize,
    pub bottom_flashes: usize,
    pub drill_hits: usize,
    pub max_coord_error_mm: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ApertureKey {
    Circle(u64),
    Rect(u64, u64),
    Oblong(u64, u64),
}

impl ApertureKey {
    fn from_circle(d_mm: f64) -> Self {
        Self::Circle(quantize_um(d_mm))
    }

    fn from_shape(shape: PadShape) -> Self {
        match shape {
            PadShape::Circle { diameter_mm } => Self::Circle(quantize_um(diameter_mm)),
            PadShape::Rect {
                width_mm,
                height_mm,
            } => Self::Rect(quantize_um(width_mm), quantize_um(height_mm)),
            PadShape::Oblong {
                width_mm,
                height_mm,
            } => Self::Oblong(quantize_um(width_mm), quantize_um(height_mm)),
        }
    }

    fn format_add(self, d_code: u32) -> String {
        match self {
            Self::Circle(d) => format!("%ADD{d_code}C,{:.6}*%\n", unquantize_um(d)),
            Self::Rect(w, h) => {
                format!(
                    "%ADD{d_code}R,{:.6}X{:.6}*%\n",
                    unquantize_um(w),
                    unquantize_um(h)
                )
            }
            Self::Oblong(w, h) => {
                format!(
                    "%ADD{d_code}O,{:.6}X{:.6}*%\n",
                    unquantize_um(w),
                    unquantize_um(h)
                )
            }
        }
    }
}

/// Gerber X2 `.AperFunction` aperture attribute values emitted by the fab package
/// (Ucamco Gerber Layer Format Specification rev. 2024.05, §5.6.10).
///
/// "One function, one aperture" (§5.6.10): objects with different functions are
/// always created with different apertures, even when shape and size coincide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AperFunction {
    /// Copper tracks (copper layers).
    Conductor,
    /// Pads around a plated component hole (copper layers).
    ComponentPad,
    /// Copper-defined SMD pad (outer copper layers). The package always opens the
    /// solder mask at `pad + 2 * expansion` with `expansion >= 0`, so pads are CuDef.
    SmdPadCuDef,
    /// Via pads (copper layers).
    ViaPad,
    /// The proper content of a non-copper data layer (solder mask openings, paste,
    /// legend). Extra layers cannot take pad values (§5.6.10, "Functions on extra layers").
    Material,
    /// Draws that exactly define the board profile (all data layers, §6.5).
    Profile,
}

impl AperFunction {
    const fn attribute_value(self) -> &'static str {
        match self {
            Self::Conductor => "Conductor",
            Self::ComponentPad => "ComponentPad",
            Self::SmdPadCuDef => "SMDPad,CuDef",
            Self::ViaPad => "ViaPad",
            Self::Material => "Material",
            Self::Profile => "Profile",
        }
    }
}

/// Gerber X2 `.FilePolarity` (spec rev. 2024.05, §5.6.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilePolarity {
    /// The image represents the presence of material (copper, legend ink, paste, profile).
    Positive,
    /// The image represents the absence of material: solder mask images draw the
    /// openings, so they are negative (§5.6.3 `Soldermask`, §5.6.4 warning).
    Negative,
}

impl FilePolarity {
    const fn attribute_value(self) -> &'static str {
        match self {
            Self::Positive => "Positive",
            Self::Negative => "Negative",
        }
    }
}

/// X2 header of one fab-package Gerber layer.
#[derive(Debug, Clone, Copy)]
struct X2Layer {
    file_function: &'static str,
    polarity: FilePolarity,
}

/// `%TF.GenerationSoftware,<vendor>,<application>,<version>*%` (spec rev. 2024.05, §5.6.7),
/// with the version taken from this crate's manifest.
const X2_GENERATION_SOFTWARE: &str = concat!(
    "%TF.GenerationSoftware,Broadsword,eda-pcb,",
    env!("CARGO_PKG_VERSION"),
    "*%\n"
);

fn quantize_um(v_mm: f64) -> u64 {
    (v_mm * 1_000_000.0).round().max(1.0) as u64
}

fn unquantize_um(q: u64) -> f64 {
    q as f64 / 1_000_000.0
}

fn encode_gerber_coord(v_mm: f64) -> Result<i64, EdaError> {
    check_finite(v_mm, "gerber coordinate")?;
    let scaled = (v_mm * GERBER_SCALE).round();
    if scaled.abs() > 999_999_999.0 {
        return Err(EdaError::invalid_input(
            "export_fab_files",
            format!("coordinate {v_mm} mm exceeds FSLAX36Y36 range"),
        ));
    }
    Ok(scaled as i64)
}

struct LayerExportInput<'a> {
    traces: Vec<(&'a [f64; 2], &'a [f64; 2], f64)>,
    flashes: Vec<([f64; 2], PadShape)>,
    /// Closed polygon contours emitted as `G36*`..`G37*` region statements when non-empty.
    regions: Vec<Vec<[f64; 2]>>,
    /// `.AperFunction` of every trace aperture. Only emitted on the X2 path.
    trace_function: AperFunction,
    /// `.AperFunction` of each flash, parallel to `flashes`. Only emitted on the X2
    /// path; flashes beyond its length use `AperFunction::Material`.
    flash_functions: Vec<AperFunction>,
}

impl LayerExportInput<'_> {
    fn new(trace_function: AperFunction) -> Self {
        Self {
            traces: Vec::new(),
            flashes: Vec::new(),
            regions: Vec::new(),
            trace_function,
            flash_functions: Vec::new(),
        }
    }

    fn push_flash(&mut self, pos: [f64; 2], shape: PadShape, function: AperFunction) {
        self.flashes.push((pos, shape));
        self.flash_functions.push(function);
    }

    fn flash_function(&self, idx: usize) -> AperFunction {
        self.flash_functions
            .get(idx)
            .copied()
            .unwrap_or(AperFunction::Material)
    }
}

fn export_single_gerber(input: &LayerExportInput<'_>) -> Result<String, EdaError> {
    export_single_gerber_with_x2(input, None)
}

/// With `x2 == None` this is the legacy RS-274X writer and its output must stay
/// byte-identical (no attributes, apertures keyed by shape only). With `Some`, it
/// writes the X2 header (spec rev. 2024.05 §5.2, §5.6.2–§5.6.7) and one
/// `%TA.AperFunction*%` before every aperture definition (§5.3, §5.6.10), keying
/// apertures by `(function, shape)` and clearing the dictionary with `%TD*%` (§5.5)
/// once the aperture list is complete.
fn export_single_gerber_with_x2(
    input: &LayerExportInput<'_>,
    x2: Option<X2Layer>,
) -> Result<String, EdaError> {
    let fn_key = |f: AperFunction| x2.map(|_| f);
    let mut apertures: BTreeMap<(Option<AperFunction>, ApertureKey), u32> = BTreeMap::new();
    let mut keys = BTreeSet::new();

    for &(_, _, w) in &input.traces {
        check_pos_finite(w, "trace width_mm")?;
        keys.insert((fn_key(input.trace_function), ApertureKey::from_circle(w)));
    }
    for (idx, &(_, shape)) in input.flashes.iter().enumerate() {
        shape.validate("pad/via shape")?;
        keys.insert((
            fn_key(input.flash_function(idx)),
            ApertureKey::from_shape(shape),
        ));
    }

    for (next_d, k) in (10u32..).zip(keys) {
        apertures.insert(k, next_d);
    }

    let mut out = String::new();
    if let Some(layer) = x2 {
        out.push_str(X2_GENERATION_SOFTWARE);
        let _ = writeln!(out, "%TF.FileFunction,{}*%", layer.file_function);
        let _ = writeln!(
            out,
            "%TF.FilePolarity,{}*%",
            layer.polarity.attribute_value()
        );
        out.push_str("%TF.Part,Single*%\n");
        out.push_str("%TF.SameCoordinates,Original*%\n");
    }
    out.push_str("%FSLAX36Y36*%\n");
    out.push_str("%MOMM*%\n");
    out.push_str("%LPD*%\n");
    for ((function, key), d_code) in &apertures {
        if let Some(function) = function {
            let _ = writeln!(out, "%TA.AperFunction,{}*%", function.attribute_value());
        }
        out.push_str(&key.format_add(*d_code));
    }
    if x2.is_some() && !apertures.is_empty() {
        out.push_str("%TD*%\n");
    }
    out.push_str("G01*\n");

    let mut active_d: Option<u32> = None;

    for &(start, end, w) in &input.traces {
        let key = (fn_key(input.trace_function), ApertureKey::from_circle(w));
        let d_code = apertures[&key];
        if active_d != Some(d_code) {
            let _ = writeln!(out, "D{d_code}*");
            active_d = Some(d_code);
        }
        let x0 = encode_gerber_coord(start[0])?;
        let y0 = encode_gerber_coord(start[1])?;
        let x1 = encode_gerber_coord(end[0])?;
        let y1 = encode_gerber_coord(end[1])?;
        let _ = writeln!(out, "X{x0}Y{y0}D02*");
        let _ = writeln!(out, "X{x1}Y{y1}D01*");
    }

    for (idx, &(center, shape)) in input.flashes.iter().enumerate() {
        let key = (
            fn_key(input.flash_function(idx)),
            ApertureKey::from_shape(shape),
        );
        let d_code = apertures[&key];
        if active_d != Some(d_code) {
            let _ = writeln!(out, "D{d_code}*");
            active_d = Some(d_code);
        }
        let cx = encode_gerber_coord(center[0])?;
        let cy = encode_gerber_coord(center[1])?;
        let _ = writeln!(out, "X{cx}Y{cy}D03*");
    }

    for contour in &input.regions {
        if contour.len() < 3 {
            return Err(EdaError::invalid_input(
                "export_single_gerber",
                "Gerber G36 region contour requires at least 3 vertices",
            ));
        }
        out.push_str("G36*\n");
        let x0 = encode_gerber_coord(contour[0][0])?;
        let y0 = encode_gerber_coord(contour[0][1])?;
        let _ = writeln!(out, "X{x0}Y{y0}D02*");
        for pt in &contour[1..] {
            let xi = encode_gerber_coord(pt[0])?;
            let yi = encode_gerber_coord(pt[1])?;
            let _ = writeln!(out, "X{xi}Y{yi}D01*");
        }
        let _ = writeln!(out, "X{x0}Y{y0}D01*");
        out.push_str("G37*\n");
    }

    out.push_str("M02*\n");
    Ok(out)
}

/// Rectangular board perimeter on a separate metric drawing layer.
/// The board edge follows the center of the stroke.
pub fn export_outline(board: &PcbBoard) -> Result<String, EdaError> {
    let (w, h) = (board.width_mm, board.height_mm);
    check_pos_finite(w, "board width")?;
    check_pos_finite(h, "board height")?;
    if encode_gerber_coord(w)? == 0 || encode_gerber_coord(h)? == 0 {
        return Err(EdaError::invalid_input(
            "outline",
            "edge below coordinate resolution",
        ));
    }
    let points = [[0., 0.], [w, 0.], [w, h], [0., h], [0., 0.]];
    export_single_gerber(&LayerExportInput {
        traces: points.windows(2).map(|p| (&p[0], &p[1], 0.1)).collect(),
        ..LayerExportInput::new(AperFunction::Profile)
    })
}

/// Emit a board only after it passes the default design rules.
pub fn export_fab_files(board: &PcbBoard) -> Result<FabOutputs, EdaError> {
    export_fab_files_with_rules(board, &DesignRules::default())
}

/// Recheck the live board at export, even if an earlier revision passed DRC.
pub fn export_fab_files_with_rules(
    board: &PcbBoard,
    rules: &DesignRules,
) -> Result<FabOutputs, EdaError> {
    enforce_drc(board, rules)?;
    let pads = board.resolved_pads()?;

    let mut top = LayerExportInput::new(AperFunction::Conductor);
    let mut bottom = LayerExportInput::new(AperFunction::Conductor);
    let mut drill_hits: Vec<DrillHit> = Vec::new();

    for trace in &board.traces {
        match trace.layer {
            Layer::TopCopper => top.traces.push((&trace.start, &trace.end, trace.width_mm)),
            Layer::BottomCopper => bottom
                .traces
                .push((&trace.start, &trace.end, trace.width_mm)),
        }
    }

    for pad in &pads {
        check_finite(pad.x_mm, "pad.x_mm")?;
        check_finite(pad.y_mm, "pad.y_mm")?;
        let pos = [pad.x_mm, pad.y_mm];
        match pad.layers {
            PadLayers::TopOnly => top.flashes.push((pos, pad.shape)),
            PadLayers::BottomOnly => bottom.flashes.push((pos, pad.shape)),
            PadLayers::ThroughHole => {
                top.flashes.push((pos, pad.shape));
                bottom.flashes.push((pos, pad.shape));
                let Some(d) = pad.drill_mm else {
                    return Err(EdaError::invalid_input(
                        "export_fab_files",
                        format!(
                            "ThroughHole pad `{}.{}` is missing drill_mm",
                            pad.pin_ref.refdes, pad.pin_ref.pin
                        ),
                    ));
                };
                check_pos_finite(d, "pad.drill_mm")?;
                drill_hits.push(DrillHit {
                    x_mm: pad.x_mm,
                    y_mm: pad.y_mm,
                    diameter_mm: d,
                });
            }
        }
        if pad.layers != PadLayers::ThroughHole
            && let Some(d) = pad.drill_mm
        {
            check_pos_finite(d, "pad.drill_mm")?;
            drill_hits.push(DrillHit {
                x_mm: pad.x_mm,
                y_mm: pad.y_mm,
                diameter_mm: d,
            });
        }
    }

    for via in &board.vias {
        let pos = [via.x_mm, via.y_mm];
        let shape = PadShape::Circle {
            diameter_mm: via.pad_diameter_mm,
        };
        top.flashes.push((pos, shape));
        bottom.flashes.push((pos, shape));
        drill_hits.push(DrillHit {
            x_mm: via.x_mm,
            y_mm: via.y_mm,
            diameter_mm: via.drill_mm,
        });
    }

    if !board.copper_zones.is_empty() {
        let filled_zones = compute_board_zone_fills(board, true)?;
        for (zone, filled) in board.copper_zones.iter().zip(filled_zones) {
            let polys = filled.gerber_polygons();
            match zone.layer {
                Layer::TopCopper => top.regions.extend(polys),
                Layer::BottomCopper => bottom.regions.extend(polys),
            }
        }
    }

    let top_copper_gbr = export_single_gerber(&top)?;
    let bottom_copper_gbr = export_single_gerber(&bottom)?;
    let drill_excellon = export_excellon(&drill_hits)?;

    Ok(FabOutputs {
        top_copper_gbr,
        bottom_copper_gbr,
        drill_excellon,
    })
}

fn export_excellon(hits: &[DrillHit]) -> Result<String, EdaError> {
    export_excellon_tagged(hits, None)
}

fn export_excellon_tagged(
    hits: &[DrillHit],
    plating_type: Option<&str>,
) -> Result<String, EdaError> {
    let mut by_tool: BTreeMap<u64, Vec<&DrillHit>> = BTreeMap::new();
    for hit in hits {
        check_finite(hit.x_mm, "drill.x_mm")?;
        check_finite(hit.y_mm, "drill.y_mm")?;
        check_pos_finite(hit.diameter_mm, "drill.diameter_mm")?;
        let qd = (hit.diameter_mm * 1000.0).round().max(1.0) as u64;
        by_tool.entry(qd).or_default().push(hit);
    }

    let mut out = String::new();
    out.push_str("M48\n");
    out.push_str("METRIC,TZ\n");
    if let Some(tag) = plating_type {
        let _ = writeln!(out, ";TYPE={tag}");
    }

    let mut tool_ids: BTreeMap<u64, u32> = BTreeMap::new();
    for (idx, &qd) in by_tool.keys().enumerate() {
        let t_num = (idx + 1) as u32;
        tool_ids.insert(qd, t_num);
        let _ = writeln!(out, "T{t_num:02}C{:.3}", qd as f64 / 1000.0);
    }

    out.push_str("%\n");
    out.push_str("G90\n");
    out.push_str("M71\n");

    for (qd, tool_hits) in &by_tool {
        let t_num = tool_ids[qd];
        let _ = writeln!(out, "T{t_num:02}");
        for hit in tool_hits {
            let _ = writeln!(out, "X{:.3}Y{:.3}", hit.x_mm, hit.y_mm);
        }
    }

    out.push_str("M30\n");
    Ok(out)
}

pub fn parse_gerber_rs274x(input: &str) -> Result<ParsedGerber, EdaError> {
    if input.trim().is_empty() {
        return Err(EdaError::GerberFormat {
            line: 1,
            detail: "empty Gerber input".to_string(),
        });
    }

    let mut unit_mm = false;
    let mut seen_unit = false;
    let mut seen_fs = false;
    let mut seen_lpd = false;
    let mut seen_eof = false;
    let mut x_dec: u32 = 6;
    let mut y_dec: u32 = 6;
    let mut apertures: BTreeMap<u32, PadShape> = BTreeMap::new();
    let mut active_aperture: Option<u32> = None;
    let mut cur_x: f64 = 0.0;
    let mut cur_y: f64 = 0.0;
    let mut primitives = Vec::new();
    let mut file_attributes: BTreeMap<String, String> = BTreeMap::new();
    let mut aperture_dictionary: BTreeMap<String, String> = BTreeMap::new();
    let mut aperture_attributes: BTreeMap<u32, BTreeMap<String, String>> = BTreeMap::new();
    let mut primitive_apertures: Vec<u32> = Vec::new();
    let mut regions: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut in_region = false;
    let mut current_contour: Vec<[f64; 2]> = Vec::new();

    for (idx, raw_line) in input.lines().enumerate() {
        let line_num = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if seen_eof {
            return Err(EdaError::GerberFormat {
                line: line_num,
                detail: format!("unexpected trailing content `{line}` after M02*"),
            });
        }

        if line.starts_with('%') {
            if !line.ends_with("*%") || line.len() < 4 {
                return Err(EdaError::GerberFormat {
                    line: line_num,
                    detail: format!("malformed extended Gerber command `{line}`"),
                });
            }
            let inner = &line[1..line.len() - 2];
            if let Some(fs_body) = inner.strip_prefix("FSLA") {
                let (xd, yd) = parse_gerber_fs(fs_body, line_num)?;
                x_dec = xd;
                y_dec = yd;
                seen_fs = true;
            } else if inner == "MOMM" {
                unit_mm = true;
                seen_unit = true;
            } else if inner == "MOIN" {
                return Err(EdaError::GerberFormat {
                    line: line_num,
                    detail: "inch Gerber units (%MOIN*%) are not supported; expected %MOMM*%"
                        .to_string(),
                });
            } else if inner == "LPD" {
                seen_lpd = true;
            } else if let Some(tf_body) = inner.strip_prefix("TF.") {
                let (attr_name, attr_val) = match tf_body.split_once(',') {
                    Some((name, val)) => (name, val),
                    None => (tf_body, ""),
                };
                if attr_name.trim().is_empty() {
                    return Err(EdaError::GerberFormat {
                        line: line_num,
                        detail: format!("empty Gerber X2 TF attribute name in `%{inner}*%`"),
                    });
                }
                file_attributes.insert(attr_name.to_string(), attr_val.to_string());
            } else if let Some(ta_body) = inner.strip_prefix("TA.") {
                // Standard aperture attribute: add or replace in the dictionary (§5.3).
                let (attr_name, attr_val) = ta_body.split_once(',').unwrap_or((ta_body, ""));
                if attr_name.trim().is_empty() {
                    return Err(EdaError::GerberFormat {
                        line: line_num,
                        detail: format!("empty Gerber X2 TA attribute name in `%{inner}*%`"),
                    });
                }
                aperture_dictionary.insert(attr_name.to_string(), attr_val.to_string());
            } else if let Some(td_body) = inner.strip_prefix("TD") {
                // Delete one (`%TD<name>*%`) or all (`%TD*%`) aperture attributes (§5.5).
                if td_body.is_empty() {
                    aperture_dictionary.clear();
                } else {
                    aperture_dictionary.remove(td_body.strip_prefix('.').unwrap_or(td_body));
                }
            } else if let Some(add_body) = inner.strip_prefix("ADD") {
                let (d_code, shape) = parse_gerber_add(add_body, line_num)?;
                if apertures.insert(d_code, shape).is_some() {
                    return Err(EdaError::GerberFormat {
                        line: line_num,
                        detail: format!("duplicate aperture D{d_code}"),
                    });
                }
                aperture_attributes.insert(d_code, aperture_dictionary.clone());
            } else {
                return Err(EdaError::GerberFormat {
                    line: line_num,
                    detail: format!("unsupported Gerber extended command `%{inner}*%`"),
                });
            }
            continue;
        }

        if !line.ends_with('*') {
            return Err(EdaError::GerberFormat {
                line: line_num,
                detail: format!("Gerber statement missing `*` terminator: `{line}`"),
            });
        }
        let stmt = &line[..line.len() - 1];
        if stmt.starts_with("G04") {
            continue;
        }
        if stmt == "G01" {
            continue;
        }
        if stmt == "G36" {
            if in_region {
                return Err(EdaError::GerberFormat {
                    line: line_num,
                    detail: "nested G36* region start before closing G37*".to_string(),
                });
            }
            in_region = true;
            current_contour.clear();
            continue;
        }
        if stmt == "G37" {
            if !in_region {
                return Err(EdaError::GerberFormat {
                    line: line_num,
                    detail: "G37* region end without matching G36*".to_string(),
                });
            }
            finalize_gerber_contour(&mut current_contour, &mut regions, line_num)?;
            in_region = false;
            continue;
        }
        if stmt == "M02" {
            if in_region {
                return Err(EdaError::GerberFormat {
                    line: line_num,
                    detail: "unclosed G36* region before M02*".to_string(),
                });
            }
            seen_eof = true;
            continue;
        }

        if let Some(d_str) = stmt.strip_prefix('D')
            && d_str.chars().all(|c| c.is_ascii_digit())
            && !d_str.is_empty()
        {
            let d_code: u32 = d_str.parse().map_err(|_| EdaError::GerberFormat {
                line: line_num,
                detail: format!("invalid D-code `{stmt}`"),
            })?;
            if !apertures.contains_key(&d_code) {
                return Err(EdaError::GerberFormat {
                    line: line_num,
                    detail: format!("undefined aperture D{d_code}"),
                });
            }
            active_aperture = Some(d_code);
            continue;
        }

        if stmt.starts_with('X') || stmt.starts_with('Y') {
            let (nx, ny, d_op) = parse_gerber_coord_op(stmt, cur_x, cur_y, x_dec, y_dec, line_num)?;
            if in_region {
                match d_op {
                    1 => {
                        if current_contour.is_empty() {
                            current_contour.push([cur_x, cur_y]);
                        }
                        current_contour.push([nx, ny]);
                    }
                    2 => {
                        if !current_contour.is_empty() {
                            finalize_gerber_contour(&mut current_contour, &mut regions, line_num)?;
                        }
                        current_contour.push([nx, ny]);
                    }
                    3 => {
                        return Err(EdaError::GerberFormat {
                            line: line_num,
                            detail: "D03 flash is not allowed inside a G36*/G37* region"
                                .to_string(),
                        });
                    }
                    other => {
                        return Err(EdaError::GerberFormat {
                            line: line_num,
                            detail: format!("unsupported D{other:02} operation inside region"),
                        });
                    }
                }
                cur_x = nx;
                cur_y = ny;
                continue;
            }
            let d_code = active_aperture.ok_or_else(|| EdaError::GerberFormat {
                line: line_num,
                detail: "coordinate operation before selecting an aperture".to_string(),
            })?;
            let shape = apertures[&d_code];

            match d_op {
                1 => {
                    let width_mm = match shape {
                        PadShape::Circle { diameter_mm } => diameter_mm,
                        _ => {
                            return Err(EdaError::GerberFormat {
                                line: line_num,
                                detail: "D01 draw requires a circular aperture".to_string(),
                            });
                        }
                    };
                    primitives.push(GerberPrimitive::Draw {
                        start: [cur_x, cur_y],
                        end: [nx, ny],
                        width_mm,
                    });
                    primitive_apertures.push(d_code);
                }
                2 => {}
                3 => {
                    primitives.push(GerberPrimitive::Flash {
                        center: [nx, ny],
                        shape,
                    });
                    primitive_apertures.push(d_code);
                }
                other => {
                    return Err(EdaError::GerberFormat {
                        line: line_num,
                        detail: format!("unsupported D{other:02} operation"),
                    });
                }
            }
            cur_x = nx;
            cur_y = ny;
            continue;
        }

        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: format!("unrecognized Gerber statement `{line}`"),
        });
    }

    if !seen_fs || !seen_unit || !seen_lpd || !seen_eof {
        return Err(EdaError::GerberFormat {
            line: 1,
            detail: format!(
                "incomplete Gerber RS-274X file (fs={seen_fs}, unit={seen_unit}, lpd={seen_lpd}, m02={seen_eof})"
            ),
        });
    }

    Ok(ParsedGerber {
        unit_mm,
        primitives,
        aperture_count: apertures.len(),
        file_attributes,
        aperture_attributes,
        primitive_apertures,
        regions,
    })
}

fn finalize_gerber_contour(
    contour: &mut Vec<[f64; 2]>,
    regions: &mut Vec<Vec<[f64; 2]>>,
    line_num: usize,
) -> Result<(), EdaError> {
    if contour.is_empty() {
        return Ok(());
    }
    if contour.len() < 4 {
        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: format!(
                "Gerber region contour has too few points ({}) to form a closed polygon",
                contour.len()
            ),
        });
    }
    let first = contour[0];
    let last = *contour.last().unwrap();
    if (first[0] - last[0]).abs() > 1e-5 || (first[1] - last[1]).abs() > 1e-5 {
        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: "Gerber region contour is not closed back to its starting vertex".to_string(),
        });
    }
    contour.pop();
    if contour.len() < 3 {
        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: "Gerber region contour must have at least 3 distinct vertices".to_string(),
        });
    }
    regions.push(std::mem::take(contour));
    Ok(())
}

fn parse_gerber_fs(body: &str, line_num: usize) -> Result<(u32, u32), EdaError> {
    // Expect X<int><dec>Y<int><dec>, e.g. X36Y36
    let Some(rest) = body.strip_prefix('X') else {
        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: format!("invalid FSLA format `{body}`"),
        });
    };
    let Some((x_part, y_part)) = rest.split_once('Y') else {
        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: format!("invalid FSLA format `{body}`"),
        });
    };
    if x_part.len() != 2 || y_part.len() != 2 {
        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: format!("expected 2-digit X/Y format specifiers in `{body}`"),
        });
    }
    let x_dec = x_part.as_bytes()[1].wrapping_sub(b'0') as u32;
    let y_dec = y_part.as_bytes()[1].wrapping_sub(b'0') as u32;
    if !(1..=9).contains(&x_dec) || !(1..=9).contains(&y_dec) {
        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: format!("unsupported decimal digits in `{body}`"),
        });
    }
    Ok((x_dec, y_dec))
}

fn parse_gerber_add(body: &str, line_num: usize) -> Result<(u32, PadShape), EdaError> {
    let mut split_idx = 0usize;
    for (i, ch) in body.char_indices() {
        if !ch.is_ascii_digit() {
            split_idx = i;
            break;
        }
    }
    if split_idx == 0 {
        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: format!("missing aperture id in `ADD{body}`"),
        });
    }
    let d_code: u32 = body[..split_idx]
        .parse()
        .map_err(|_| EdaError::GerberFormat {
            line: line_num,
            detail: format!("invalid aperture id in `ADD{body}`"),
        })?;
    if d_code < 10 {
        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: format!("aperture id D{d_code} must be >= 10"),
        });
    }
    let rest = &body[split_idx..];
    let Some((kind, params)) = rest.split_once(',') else {
        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: format!("malformed aperture definition `ADD{body}`"),
        });
    };

    let parse_pos = |s: &str| -> Result<f64, EdaError> {
        let v: f64 = s.parse().map_err(|_| EdaError::GerberFormat {
            line: line_num,
            detail: format!("invalid aperture numeric parameter `{s}`"),
        })?;
        if !v.is_finite() || v <= 0.0 {
            return Err(EdaError::GerberFormat {
                line: line_num,
                detail: format!("aperture parameter `{s}` must be finite and > 0"),
            });
        }
        Ok(v)
    };

    let shape = match kind {
        "C" => PadShape::Circle {
            diameter_mm: parse_pos(params)?,
        },
        "R" => {
            let Some((w, h)) = params.split_once('X') else {
                return Err(EdaError::GerberFormat {
                    line: line_num,
                    detail: format!("rect aperture missing `X`: `{params}`"),
                });
            };
            PadShape::Rect {
                width_mm: parse_pos(w)?,
                height_mm: parse_pos(h)?,
            }
        }
        "O" => {
            let Some((w, h)) = params.split_once('X') else {
                return Err(EdaError::GerberFormat {
                    line: line_num,
                    detail: format!("oblong aperture missing `X`: `{params}`"),
                });
            };
            PadShape::Oblong {
                width_mm: parse_pos(w)?,
                height_mm: parse_pos(h)?,
            }
        }
        _ => {
            return Err(EdaError::GerberFormat {
                line: line_num,
                detail: format!("unsupported aperture shape `{kind}`"),
            });
        }
    };

    Ok((d_code, shape))
}

fn parse_gerber_coord_op(
    stmt: &str,
    cur_x: f64,
    cur_y: f64,
    x_dec: u32,
    y_dec: u32,
    line_num: usize,
) -> Result<(f64, f64, u32), EdaError> {
    let Some(d_pos) = stmt.rfind('D') else {
        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: format!("coordinate statement missing D-operation: `{stmt}`"),
        });
    };
    let d_op: u32 = stmt[d_pos + 1..]
        .parse()
        .map_err(|_| EdaError::GerberFormat {
            line: line_num,
            detail: format!("invalid D-operation in `{stmt}`"),
        })?;
    let coords = &stmt[..d_pos];

    let mut nx = cur_x;
    let mut ny = cur_y;

    let x_scale = 10f64.powi(x_dec as i32);
    let y_scale = 10f64.powi(y_dec as i32);

    if let Some(after_x) = coords.strip_prefix('X') {
        if let Some((xs, ys)) = after_x.split_once('Y') {
            nx = parse_scaled_int(xs, x_scale, line_num)?;
            ny = parse_scaled_int(ys, y_scale, line_num)?;
        } else {
            nx = parse_scaled_int(after_x, x_scale, line_num)?;
        }
    } else if let Some(after_y) = coords.strip_prefix('Y') {
        ny = parse_scaled_int(after_y, y_scale, line_num)?;
    } else {
        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: format!("invalid coordinate prefix in `{stmt}`"),
        });
    }

    Ok((nx, ny, d_op))
}

fn parse_scaled_int(s: &str, scale: f64, line_num: usize) -> Result<f64, EdaError> {
    if s.is_empty() {
        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: "empty Gerber coordinate value".to_string(),
        });
    }
    let v: i64 = s.parse().map_err(|_| EdaError::GerberFormat {
        line: line_num,
        detail: format!("invalid integer Gerber coordinate `{s}`"),
    })?;
    let f = v as f64 / scale;
    if !f.is_finite() {
        return Err(EdaError::GerberFormat {
            line: line_num,
            detail: format!("non-finite Gerber coordinate `{s}`"),
        });
    }
    Ok(f)
}

pub fn parse_excellon(input: &str) -> Result<ParsedExcellon, EdaError> {
    if input.trim().is_empty() {
        return Err(EdaError::ExcellonFormat {
            line: 1,
            detail: "empty Excellon drill input".to_string(),
        });
    }

    let mut seen_m48 = false;
    let mut in_header = false;
    let mut header_closed = false;
    let mut unit_mm = false;
    let mut seen_g90 = false;
    let mut seen_m30 = false;
    let mut tools: BTreeMap<u32, f64> = BTreeMap::new();
    let mut active_tool: Option<u32> = None;
    let mut hits = Vec::new();

    for (idx, raw_line) in input.lines().enumerate() {
        let line_num = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if seen_m30 {
            return Err(EdaError::ExcellonFormat {
                line: line_num,
                detail: format!("unexpected trailing content `{line}` after M30"),
            });
        }

        if !seen_m48 {
            if line == "M48" {
                seen_m48 = true;
                in_header = true;
                continue;
            }
            return Err(EdaError::ExcellonFormat {
                line: line_num,
                detail: format!("expected M48 header start, got `{line}`"),
            });
        }

        if in_header {
            if line == "%" {
                in_header = false;
                header_closed = true;
                continue;
            }
            if line == "METRIC,TZ" || line == "METRIC" || line == "METRIC,LZ" {
                unit_mm = true;
                continue;
            }
            if line.starts_with("INCH") {
                return Err(EdaError::ExcellonFormat {
                    line: line_num,
                    detail: "inch Excellon units are not supported; expected METRIC,TZ".to_string(),
                });
            }
            if let Some(rest) = line.strip_prefix('T')
                && let Some((t_str, c_str)) = rest.split_once('C')
            {
                let t_num: u32 = t_str.parse().map_err(|_| EdaError::ExcellonFormat {
                    line: line_num,
                    detail: format!("invalid tool number in `{line}`"),
                })?;
                let diam: f64 = c_str.parse().map_err(|_| EdaError::ExcellonFormat {
                    line: line_num,
                    detail: format!("invalid tool diameter in `{line}`"),
                })?;
                if t_num == 0 || !diam.is_finite() || diam <= 0.0 {
                    return Err(EdaError::ExcellonFormat {
                        line: line_num,
                        detail: format!("invalid tool definition `{line}`"),
                    });
                }
                if tools.insert(t_num, diam).is_some() {
                    return Err(EdaError::ExcellonFormat {
                        line: line_num,
                        detail: format!("duplicate tool T{t_num:02}"),
                    });
                }
                continue;
            }
            return Err(EdaError::ExcellonFormat {
                line: line_num,
                detail: format!("unrecognized Excellon header line `{line}`"),
            });
        }

        if line == "G90" {
            seen_g90 = true;
            continue;
        }
        if line == "M71" {
            unit_mm = true;
            continue;
        }
        if line == "M30" {
            seen_m30 = true;
            continue;
        }
        if let Some(t_str) = line.strip_prefix('T')
            && !t_str.is_empty()
            && t_str.chars().all(|c| c.is_ascii_digit())
        {
            let t_num: u32 = t_str.parse().map_err(|_| EdaError::ExcellonFormat {
                line: line_num,
                detail: format!("invalid tool selection `{line}`"),
            })?;
            if !tools.contains_key(&t_num) {
                return Err(EdaError::ExcellonFormat {
                    line: line_num,
                    detail: format!("undefined tool T{t_num:02}"),
                });
            }
            active_tool = Some(t_num);
            continue;
        }
        if let Some(after_x) = line.strip_prefix('X') {
            let Some((xs, ys)) = after_x.split_once('Y') else {
                return Err(EdaError::ExcellonFormat {
                    line: line_num,
                    detail: format!("expected X<mm>Y<mm> coordinate, got `{line}`"),
                });
            };
            let x_mm: f64 = xs.parse().map_err(|_| EdaError::ExcellonFormat {
                line: line_num,
                detail: format!("invalid X coordinate `{xs}`"),
            })?;
            let y_mm: f64 = ys.parse().map_err(|_| EdaError::ExcellonFormat {
                line: line_num,
                detail: format!("invalid Y coordinate `{ys}`"),
            })?;
            if !x_mm.is_finite() || !y_mm.is_finite() {
                return Err(EdaError::ExcellonFormat {
                    line: line_num,
                    detail: format!("non-finite drill coordinate `{line}`"),
                });
            }
            let t_num = active_tool.ok_or_else(|| EdaError::ExcellonFormat {
                line: line_num,
                detail: "drill hit before tool selection".to_string(),
            })?;
            hits.push(DrillHit {
                x_mm,
                y_mm,
                diameter_mm: tools[&t_num],
            });
            continue;
        }

        return Err(EdaError::ExcellonFormat {
            line: line_num,
            detail: format!("unrecognized Excellon body line `{line}`"),
        });
    }

    if !seen_m48 || !header_closed || !unit_mm || !seen_g90 || !seen_m30 {
        return Err(EdaError::ExcellonFormat {
            line: 1,
            detail: format!(
                "incomplete Excellon file (m48={seen_m48}, header_closed={header_closed}, unit_mm={unit_mm}, g90={seen_g90}, m30={seen_m30})"
            ),
        });
    }

    Ok(ParsedExcellon {
        unit_mm,
        tool_count: tools.len(),
        hits,
    })
}

pub fn verify_fab_round_trip(
    board: &PcbBoard,
    fab: &FabOutputs,
    tol_mm: f64,
) -> Result<FabVerificationReport, EdaError> {
    check_pos_finite(tol_mm, "verify_fab_round_trip tol_mm")?;

    let top = parse_gerber_rs274x(&fab.top_copper_gbr)?;
    let bottom = parse_gerber_rs274x(&fab.bottom_copper_gbr)?;
    let drill = parse_excellon(&fab.drill_excellon)?;

    if !top.unit_mm || !bottom.unit_mm || !drill.unit_mm {
        return Err(EdaError::RoundTripMismatch {
            detail: "fabrication outputs must use millimeter units".to_string(),
        });
    }

    let pads = board.resolved_pads()?;

    let mut exp_top_draws = Vec::new();
    let mut exp_bottom_draws = Vec::new();
    let mut exp_top_flashes = Vec::new();
    let mut exp_bottom_flashes = Vec::new();
    let mut exp_drills = Vec::new();

    // Validate the expected geometry too. f64::max can otherwise hide a NaN
    // while accumulating the largest coordinate or width difference.
    for t in &board.traces {
        for x in t.start.into_iter().chain(t.end) {
            check_finite(x, "trace coordinate")?;
        }
        check_pos_finite(t.width_mm, "trace.width_mm")?;
        match t.layer {
            Layer::TopCopper => exp_top_draws.push((t.start, t.end, t.width_mm)),
            Layer::BottomCopper => exp_bottom_draws.push((t.start, t.end, t.width_mm)),
        }
    }

    for pad in &pads {
        let pos = [pad.x_mm, pad.y_mm];
        match pad.layers {
            PadLayers::TopOnly => exp_top_flashes.push((pos, pad.shape)),
            PadLayers::BottomOnly => exp_bottom_flashes.push((pos, pad.shape)),
            PadLayers::ThroughHole => {
                exp_top_flashes.push((pos, pad.shape));
                exp_bottom_flashes.push((pos, pad.shape));
            }
        }
        if let Some(d) = pad.drill_mm {
            exp_drills.push(DrillHit {
                x_mm: pad.x_mm,
                y_mm: pad.y_mm,
                diameter_mm: d,
            });
        }
    }

    for via in &board.vias {
        check_finite(via.x_mm, "via.x_mm")?;
        check_finite(via.y_mm, "via.y_mm")?;
        check_pos_finite(via.pad_diameter_mm, "via.pad_diameter_mm")?;
        check_pos_finite(via.drill_mm, "via.drill_mm")?;
        let pos = [via.x_mm, via.y_mm];
        let shape = PadShape::Circle {
            diameter_mm: via.pad_diameter_mm,
        };
        exp_top_flashes.push((pos, shape));
        exp_bottom_flashes.push((pos, shape));
        exp_drills.push(DrillHit {
            x_mm: via.x_mm,
            y_mm: via.y_mm,
            diameter_mm: via.drill_mm,
        });
    }

    let mut max_err = 0.0f64;

    let (top_d_err, top_f_err) = verify_gerber_layer(
        "top",
        &exp_top_draws,
        &exp_top_flashes,
        &top.primitives,
        tol_mm,
    )?;
    let (bot_d_err, bot_f_err) = verify_gerber_layer(
        "bottom",
        &exp_bottom_draws,
        &exp_bottom_flashes,
        &bottom.primitives,
        tol_mm,
    )?;
    let (exp_top_regions, exp_bot_regions) = expected_board_zone_regions(board)?;
    let top_r_err = verify_gerber_regions("top", &exp_top_regions, &top.regions, tol_mm)?;
    let bot_r_err = verify_gerber_regions("bottom", &exp_bot_regions, &bottom.regions, tol_mm)?;
    let drill_err = verify_drills(&exp_drills, &drill.hits, tol_mm)?;

    max_err = max_err
        .max(top_d_err)
        .max(top_f_err)
        .max(bot_d_err)
        .max(bot_f_err)
        .max(top_r_err)
        .max(bot_r_err)
        .max(drill_err);

    Ok(FabVerificationReport {
        top_draws: exp_top_draws.len(),
        top_flashes: exp_top_flashes.len(),
        bottom_draws: exp_bottom_draws.len(),
        bottom_flashes: exp_bottom_flashes.len(),
        drill_hits: exp_drills.len(),
        max_coord_error_mm: max_err,
    })
}

fn verify_gerber_layer(
    layer_name: &str,
    exp_draws: &[([f64; 2], [f64; 2], f64)],
    exp_flashes: &[([f64; 2], PadShape)],
    parsed: &[GerberPrimitive],
    tol_mm: f64,
) -> Result<(f64, f64), EdaError> {
    let mut got_draws = Vec::new();
    let mut got_flashes = Vec::new();
    for prim in parsed {
        match prim {
            GerberPrimitive::Draw {
                start,
                end,
                width_mm,
            } => got_draws.push((*start, *end, *width_mm)),
            GerberPrimitive::Flash { center, shape } => got_flashes.push((*center, *shape)),
        }
    }

    if exp_draws.len() != got_draws.len() {
        return Err(EdaError::RoundTripMismatch {
            detail: format!(
                "{layer_name} copper draw count mismatch: expected {}, got {}",
                exp_draws.len(),
                got_draws.len()
            ),
        });
    }
    if exp_flashes.len() != got_flashes.len() {
        return Err(EdaError::RoundTripMismatch {
            detail: format!(
                "{layer_name} copper flash count mismatch: expected {}, got {}",
                exp_flashes.len(),
                got_flashes.len()
            ),
        });
    }

    let mut max_draw_err = 0.0f64;
    let mut used_draws = vec![false; got_draws.len()];
    for &(es, ee, ew) in exp_draws {
        let mut best_idx = None;
        let mut best_err = f64::INFINITY;
        for (i, &(gs, ge, gw)) in got_draws.iter().enumerate() {
            if used_draws[i] {
                continue;
            }
            let dir_err = (es[0] - gs[0])
                .abs()
                .max((es[1] - gs[1]).abs())
                .max((ee[0] - ge[0]).abs())
                .max((ee[1] - ge[1]).abs());
            let rev_err = (es[0] - ge[0])
                .abs()
                .max((es[1] - ge[1]).abs())
                .max((ee[0] - gs[0]).abs())
                .max((ee[1] - gs[1]).abs());
            let err = dir_err.min(rev_err).max((ew - gw).abs());
            if err < best_err {
                best_err = err;
                best_idx = Some(i);
            }
        }
        let Some(idx) = best_idx else {
            return Err(EdaError::RoundTripMismatch {
                detail: format!("{layer_name} draw missing"),
            });
        };
        if best_err > tol_mm {
            return Err(EdaError::RoundTripMismatch {
                detail: format!(
                    "{layer_name} draw mismatch error {best_err:.6} mm > tol {tol_mm:.6} mm"
                ),
            });
        }
        used_draws[idx] = true;
        max_draw_err = max_draw_err.max(best_err);
    }

    let mut max_flash_err = 0.0f64;
    let mut used_flashes = vec![false; got_flashes.len()];
    for &(ec, eshape) in exp_flashes {
        let mut best_idx = None;
        let mut best_err = f64::INFINITY;
        for (i, &(gc, gshape)) in got_flashes.iter().enumerate() {
            if used_flashes[i] {
                continue;
            }
            let Some(shape_err) = pad_shape_err(eshape, gshape) else {
                continue;
            };
            let err = (ec[0] - gc[0])
                .abs()
                .max((ec[1] - gc[1]).abs())
                .max(shape_err);
            if err < best_err {
                best_err = err;
                best_idx = Some(i);
            }
        }
        let Some(idx) = best_idx else {
            return Err(EdaError::RoundTripMismatch {
                detail: format!("{layer_name} flash shape missing or mismatched"),
            });
        };
        if best_err > tol_mm {
            return Err(EdaError::RoundTripMismatch {
                detail: format!(
                    "{layer_name} flash mismatch error {best_err:.6} mm > tol {tol_mm:.6} mm"
                ),
            });
        }
        used_flashes[idx] = true;
        max_flash_err = max_flash_err.max(best_err);
    }

    Ok((max_draw_err, max_flash_err))
}

type LayerRegionContours = (Vec<Vec<[f64; 2]>>, Vec<Vec<[f64; 2]>>);

fn expected_board_zone_regions(board: &PcbBoard) -> Result<LayerRegionContours, EdaError> {
    if board.copper_zones.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let filled_zones = compute_board_zone_fills(board, true)?;
    let mut top = Vec::new();
    let mut bot = Vec::new();
    for (zone, filled) in board.copper_zones.iter().zip(filled_zones) {
        let polys = filled.gerber_polygons();
        match zone.layer {
            Layer::TopCopper => top.extend(polys),
            Layer::BottomCopper => bot.extend(polys),
        }
    }
    Ok((top, bot))
}

fn verify_gerber_regions(
    layer_name: &str,
    exp_regions: &[Vec<[f64; 2]>],
    got_regions: &[Vec<[f64; 2]>],
    tol_mm: f64,
) -> Result<f64, EdaError> {
    if exp_regions.len() != got_regions.len() {
        return Err(EdaError::RoundTripMismatch {
            detail: format!(
                "{layer_name} region count mismatch: expected {}, got {}",
                exp_regions.len(),
                got_regions.len()
            ),
        });
    }
    let mut max_err = 0.0f64;
    for (idx, (exp, got)) in exp_regions.iter().zip(got_regions.iter()).enumerate() {
        if exp.len() != got.len() {
            return Err(EdaError::RoundTripMismatch {
                detail: format!(
                    "{layer_name} region #{idx} vertex count mismatch: expected {}, got {}",
                    exp.len(),
                    got.len()
                ),
            });
        }
        for (vi, (ep, gp)) in exp.iter().zip(got.iter()).enumerate() {
            let err = (ep[0] - gp[0]).abs().max((ep[1] - gp[1]).abs());
            if err > tol_mm {
                return Err(EdaError::RoundTripMismatch {
                    detail: format!(
                        "{layer_name} region #{idx} vertex #{vi} error {err:.6} mm > tol {tol_mm:.6} mm"
                    ),
                });
            }
            max_err = max_err.max(err);
        }
    }
    Ok(max_err)
}

fn pad_shape_err(a: PadShape, b: PadShape) -> Option<f64> {
    match (a, b) {
        (PadShape::Circle { diameter_mm: d1 }, PadShape::Circle { diameter_mm: d2 }) => {
            Some((d1 - d2).abs())
        }
        (
            PadShape::Rect {
                width_mm: w1,
                height_mm: h1,
            },
            PadShape::Rect {
                width_mm: w2,
                height_mm: h2,
            },
        )
        | (
            PadShape::Oblong {
                width_mm: w1,
                height_mm: h1,
            },
            PadShape::Oblong {
                width_mm: w2,
                height_mm: h2,
            },
        ) => Some((w1 - w2).abs().max((h1 - h2).abs())),
        _ => None,
    }
}

fn verify_drills(
    exp_drills: &[DrillHit],
    got_drills: &[DrillHit],
    tol_mm: f64,
) -> Result<f64, EdaError> {
    if exp_drills.len() != got_drills.len() {
        return Err(EdaError::RoundTripMismatch {
            detail: format!(
                "drill hit count mismatch: expected {}, got {}",
                exp_drills.len(),
                got_drills.len()
            ),
        });
    }
    let mut max_err = 0.0f64;
    let mut used = vec![false; got_drills.len()];
    for ed in exp_drills {
        let mut best_idx = None;
        let mut best_err = f64::INFINITY;
        for (i, gd) in got_drills.iter().enumerate() {
            if used[i] {
                continue;
            }
            let err = (ed.x_mm - gd.x_mm)
                .abs()
                .max((ed.y_mm - gd.y_mm).abs())
                .max((ed.diameter_mm - gd.diameter_mm).abs());
            if err < best_err {
                best_err = err;
                best_idx = Some(i);
            }
        }
        let Some(idx) = best_idx else {
            return Err(EdaError::RoundTripMismatch {
                detail: "drill hit missing".to_string(),
            });
        };
        if best_err > tol_mm {
            return Err(EdaError::RoundTripMismatch {
                detail: format!("drill hit mismatch error {best_err:.6} mm > tol {tol_mm:.6} mm"),
            });
        }
        used[idx] = true;
        max_err = max_err.max(best_err);
    }
    Ok(max_err)
}

// --- Fab-Ready Gerber X2 / Mask / Silk / Paste / Drills / BOM / Centroid Package ---

const FILE_FN_TOP_COPPER: &str = "Copper,L1,Top";
const FILE_FN_BOTTOM_COPPER: &str = "Copper,L2,Bot";
const FILE_FN_TOP_MASK: &str = "Soldermask,Top";
const FILE_FN_BOTTOM_MASK: &str = "Soldermask,Bot";
const FILE_FN_TOP_SILK: &str = "Legend,Top";
const FILE_FN_BOTTOM_SILK: &str = "Legend,Bot";
const FILE_FN_TOP_PASTE: &str = "Paste,Top";
const FILE_FN_BOTTOM_PASTE: &str = "Paste,Bot";
const FILE_FN_OUTLINE: &str = "Profile,NP";

const fn x2_layer(file_function: &'static str, polarity: FilePolarity) -> X2Layer {
    X2Layer {
        file_function,
        polarity,
    }
}

const X2_TOP_COPPER: X2Layer = x2_layer(FILE_FN_TOP_COPPER, FilePolarity::Positive);
const X2_BOTTOM_COPPER: X2Layer = x2_layer(FILE_FN_BOTTOM_COPPER, FilePolarity::Positive);
const X2_TOP_MASK: X2Layer = x2_layer(FILE_FN_TOP_MASK, FilePolarity::Negative);
const X2_BOTTOM_MASK: X2Layer = x2_layer(FILE_FN_BOTTOM_MASK, FilePolarity::Negative);
const X2_TOP_SILK: X2Layer = x2_layer(FILE_FN_TOP_SILK, FilePolarity::Positive);
const X2_BOTTOM_SILK: X2Layer = x2_layer(FILE_FN_BOTTOM_SILK, FilePolarity::Positive);
const X2_TOP_PASTE: X2Layer = x2_layer(FILE_FN_TOP_PASTE, FilePolarity::Positive);
const X2_BOTTOM_PASTE: X2Layer = x2_layer(FILE_FN_BOTTOM_PASTE, FilePolarity::Positive);
const X2_OUTLINE: X2Layer = x2_layer(FILE_FN_OUTLINE, FilePolarity::Positive);

/// Copper `.AperFunction` of a component pad (spec rev. 2024.05, §5.6.10): drilled
/// pads are `ComponentPad`; undrilled outer-layer pads are copper-defined SMD pads.
fn copper_pad_function(pad: &ResolvedPad) -> AperFunction {
    if pad.drill_mm.is_some() {
        AperFunction::ComponentPad
    } else {
        AperFunction::SmdPadCuDef
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FabPackageOptions {
    pub solder_mask_expansion_mm: f64,
    pub min_solder_mask_bridge_mm: f64,
    pub enforce_mask_bridge: bool,
    pub tent_vias: bool,
    pub solder_paste_margin_mm: f64,
    pub silk_stroke_width_mm: f64,
    pub silk_text_height_mm: f64,
    pub silk_to_mask_clearance_mm: f64,
    pub outline_width_mm: f64,
}

impl Default for FabPackageOptions {
    fn default() -> Self {
        Self {
            solder_mask_expansion_mm: 0.05,
            min_solder_mask_bridge_mm: 0.10,
            enforce_mask_bridge: true,
            tent_vias: true,
            solder_paste_margin_mm: 0.0,
            silk_stroke_width_mm: 0.15,
            silk_text_height_mm: 1.0,
            silk_to_mask_clearance_mm: 0.15,
            outline_width_mm: 0.10,
        }
    }
}

impl FabPackageOptions {
    fn validate(&self) -> Result<(), EdaError> {
        check_nonneg_finite_fab(
            self.solder_mask_expansion_mm,
            "options.solder_mask_expansion_mm",
        )?;
        check_nonneg_finite_fab(
            self.min_solder_mask_bridge_mm,
            "options.min_solder_mask_bridge_mm",
        )?;
        check_finite(
            self.solder_paste_margin_mm,
            "options.solder_paste_margin_mm",
        )?;
        check_pos_finite(self.silk_stroke_width_mm, "options.silk_stroke_width_mm")?;
        check_pos_finite(self.silk_text_height_mm, "options.silk_text_height_mm")?;
        check_nonneg_finite_fab(
            self.silk_to_mask_clearance_mm,
            "options.silk_to_mask_clearance_mm",
        )?;
        check_pos_finite(self.outline_width_mm, "options.outline_width_mm")?;
        Ok(())
    }
}

fn check_nonneg_finite_fab(v: f64, context: &str) -> Result<(), EdaError> {
    check_finite(v, context)?;
    if v < 0.0 {
        return Err(EdaError::invalid_input(
            context,
            format!("{context} must be >= 0, got {v}"),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq)]
pub struct MaskBridgeViolation {
    pub layer: Layer,
    pub opening_a: String,
    pub opening_b: String,
    pub location_mm: [f64; 2],
    pub bridge_mm: f64,
    pub required_mm: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FabPackage {
    pub top_copper_gtl: String,
    pub bottom_copper_gbl: String,
    pub top_solder_mask_gts: String,
    pub bottom_solder_mask_gbs: String,
    pub top_silkscreen_gto: String,
    pub bottom_silkscreen_gbo: String,
    pub top_solder_paste_gtp: String,
    pub bottom_solder_paste_gbp: String,
    pub board_outline_gko: String,
    pub pth_drill_excellon: String,
    pub npth_drill_excellon: String,
    pub bom_csv: String,
    pub centroid_csv: String,
}

impl FabPackage {
    /// Returns all package artifacts as `(filename, content)` pairs in deterministic order.
    pub fn named_files(&self) -> Vec<(&'static str, &str)> {
        vec![
            ("top_copper.gtl", self.top_copper_gtl.as_str()),
            ("bottom_copper.gbl", self.bottom_copper_gbl.as_str()),
            ("top_mask.gts", self.top_solder_mask_gts.as_str()),
            ("bottom_mask.gbs", self.bottom_solder_mask_gbs.as_str()),
            ("top_silk.gto", self.top_silkscreen_gto.as_str()),
            ("bottom_silk.gbo", self.bottom_silkscreen_gbo.as_str()),
            ("top_paste.gtp", self.top_solder_paste_gtp.as_str()),
            ("bottom_paste.gbp", self.bottom_solder_paste_gbp.as_str()),
            ("board_outline.gko", self.board_outline_gko.as_str()),
            ("drills_pth.drl", self.pth_drill_excellon.as_str()),
            ("drills_npth.drl", self.npth_drill_excellon.as_str()),
            ("bom.csv", self.bom_csv.as_str()),
            ("centroid.csv", self.centroid_csv.as_str()),
        ]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FabPackageVerificationReport {
    pub copper_top_draws: usize,
    pub copper_top_flashes: usize,
    pub copper_bottom_draws: usize,
    pub copper_bottom_flashes: usize,
    pub top_mask_openings: usize,
    pub bottom_mask_openings: usize,
    pub top_silk_primitives: usize,
    pub bottom_silk_primitives: usize,
    pub top_paste_flashes: usize,
    pub bottom_paste_flashes: usize,
    pub outline_draws: usize,
    pub pth_drill_hits: usize,
    pub npth_drill_hits: usize,
    pub bom_rows: usize,
    pub centroid_rows: usize,
    pub silk_over_pad_violations: usize,
    pub mask_bridge_violations: usize,
    pub max_coord_error_mm: f64,
}

struct MaskOpeningSpec {
    label: String,
    net_id: Option<NetId>,
    is_via: bool,
    center: [f64; 2],
    shape: PadShape,
    geom: Geom2D,
}

fn mask_pair_requires_bridge(
    a_via: bool,
    a_net: Option<NetId>,
    b_via: bool,
    b_net: Option<NetId>,
) -> bool {
    // Two distinct component pads always require a solder mask bridge.
    // An untented via adjacent to a pad/via on the *same* net is electrically
    // common copper (via-in-pad / fanout), not a solder-bridge short hazard.
    !((a_via || b_via) && a_net.is_some() && a_net == b_net)
}

fn expand_pad_shape(
    shape: PadShape,
    delta_per_side_mm: f64,
    context: &str,
) -> Result<PadShape, EdaError> {
    let d2 = 2.0 * delta_per_side_mm;
    let expanded = match shape {
        PadShape::Circle { diameter_mm } => PadShape::Circle {
            diameter_mm: diameter_mm + d2,
        },
        PadShape::Rect {
            width_mm,
            height_mm,
        } => PadShape::Rect {
            width_mm: width_mm + d2,
            height_mm: height_mm + d2,
        },
        PadShape::Oblong {
            width_mm,
            height_mm,
        } => PadShape::Oblong {
            width_mm: width_mm + d2,
            height_mm: height_mm + d2,
        },
    };
    expanded.validate(context)?;
    Ok(expanded)
}

fn collect_mask_openings(
    board: &PcbBoard,
    pads: &[ResolvedPad],
    layer: Layer,
    options: &FabPackageOptions,
) -> Result<Vec<MaskOpeningSpec>, EdaError> {
    let mut openings = Vec::new();
    for pad in pads {
        if !pad.layers.includes(layer) {
            continue;
        }
        let shape = expand_pad_shape(
            pad.shape,
            options.solder_mask_expansion_mm,
            "solder mask pad opening",
        )?;
        let center = [pad.x_mm, pad.y_mm];
        openings.push(MaskOpeningSpec {
            label: format!("pad {}.{}", pad.pin_ref.refdes, pad.pin_ref.pin),
            net_id: pad.net_id,
            is_via: false,
            center,
            shape,
            geom: Geom2D::from_pad_shape(center, shape),
        });
    }
    if !options.tent_vias {
        for (idx, via) in board.vias.iter().enumerate() {
            let base = PadShape::Circle {
                diameter_mm: via.pad_diameter_mm,
            };
            let shape = expand_pad_shape(
                base,
                options.solder_mask_expansion_mm,
                "solder mask via opening",
            )?;
            let center = [via.x_mm, via.y_mm];
            openings.push(MaskOpeningSpec {
                label: format!("via #{idx}"),
                net_id: Some(via.net_id),
                is_via: true,
                center,
                shape,
                geom: Geom2D::from_pad_shape(center, shape),
            });
        }
    }
    Ok(openings)
}

/// Checks every pair of solder mask openings on both top and bottom layers for
/// bridges narrower than `options.min_solder_mask_bridge_mm`.
pub fn check_solder_mask_bridges(
    board: &PcbBoard,
    options: &FabPackageOptions,
) -> Result<Vec<MaskBridgeViolation>, EdaError> {
    options.validate()?;
    let pads = board.resolved_pads()?;
    let mut violations = Vec::new();
    const BRIDGE_EPS: f64 = 1e-6;

    for layer in [Layer::TopCopper, Layer::BottomCopper] {
        let openings = collect_mask_openings(board, &pads, layer, options)?;
        for i in 0..openings.len() {
            for j in (i + 1)..openings.len() {
                let a = &openings[i];
                let b = &openings[j];
                if !mask_pair_requires_bridge(a.is_via, a.net_id, b.is_via, b.net_id) {
                    continue;
                }
                let bridge = geom_distance(a.geom, b.geom);
                if bridge < options.min_solder_mask_bridge_mm - BRIDGE_EPS {
                    violations.push(MaskBridgeViolation {
                        layer,
                        opening_a: a.label.clone(),
                        opening_b: b.label.clone(),
                        location_mm: [
                            (a.center[0] + b.center[0]) * 0.5,
                            (a.center[1] + b.center[1]) * 0.5,
                        ],
                        bridge_mm: bridge,
                        required_mm: options.min_solder_mask_bridge_mm,
                    });
                }
            }
        }
    }

    Ok(violations)
}

/// Exports a full manufacturing-ready Gerber X2 + PTH/NPTH Excellon + BOM + Centroid package.
///
/// Always enforces DRC with orphan-trace detection enabled, and enforces solder mask
/// bridge rules when `options.enforce_mask_bridge` is true.
pub fn export_fab_package(
    board: &PcbBoard,
    schematic: Option<&Schematic>,
    rules: &DesignRules,
    options: &FabPackageOptions,
) -> Result<FabPackage, EdaError> {
    options.validate()?;
    let strict_rules = rules.clone().with_orphan_trace_check(true);
    enforce_drc(board, &strict_rules)?;

    if options.enforce_mask_bridge {
        let bridge_violations = check_solder_mask_bridges(board, options)?;
        if !bridge_violations.is_empty() {
            let preview: Vec<String> = bridge_violations
                .iter()
                .take(5)
                .map(|v| {
                    format!(
                        "{:?} mask bridge {:.4} mm < {:.4} mm between {} and {}",
                        v.layer, v.bridge_mm, v.required_mm, v.opening_a, v.opening_b
                    )
                })
                .collect();
            return Err(EdaError::DrcViolation {
                violation_count: bridge_violations.len(),
                detail: preview.join("; "),
            });
        }
    }

    let pads = board.resolved_pads()?;

    // 1. Top & Bottom Copper (GTL / GBL) + PTH/NPTH Drills + Paste (GTP / GBP)
    let mut top_copper = LayerExportInput::new(AperFunction::Conductor);
    let mut bot_copper = LayerExportInput::new(AperFunction::Conductor);
    let mut top_paste_flashes: Vec<([f64; 2], PadShape)> = Vec::new();
    let mut bot_paste_flashes: Vec<([f64; 2], PadShape)> = Vec::new();
    let mut pth_drills: Vec<DrillHit> = Vec::new();
    let mut npth_drills: Vec<DrillHit> = Vec::new();

    for trace in &board.traces {
        match trace.layer {
            Layer::TopCopper => top_copper
                .traces
                .push((&trace.start, &trace.end, trace.width_mm)),
            Layer::BottomCopper => {
                bot_copper
                    .traces
                    .push((&trace.start, &trace.end, trace.width_mm))
            }
        }
    }

    for pad in &pads {
        check_finite(pad.x_mm, "pad.x_mm")?;
        check_finite(pad.y_mm, "pad.y_mm")?;
        let pos = [pad.x_mm, pad.y_mm];
        match pad.layers {
            PadLayers::TopOnly => {
                top_copper.push_flash(pos, pad.shape, copper_pad_function(pad));
                if pad.drill_mm.is_none() {
                    let paste_shape = expand_pad_shape(
                        pad.shape,
                        options.solder_paste_margin_mm,
                        "top solder paste opening",
                    )?;
                    top_paste_flashes.push((pos, paste_shape));
                }
            }
            PadLayers::BottomOnly => {
                bot_copper.push_flash(pos, pad.shape, copper_pad_function(pad));
                if pad.drill_mm.is_none() {
                    let paste_shape = expand_pad_shape(
                        pad.shape,
                        options.solder_paste_margin_mm,
                        "bottom solder paste opening",
                    )?;
                    bot_paste_flashes.push((pos, paste_shape));
                }
            }
            PadLayers::ThroughHole => {
                top_copper.push_flash(pos, pad.shape, AperFunction::ComponentPad);
                bot_copper.push_flash(pos, pad.shape, AperFunction::ComponentPad);
                let Some(d) = pad.drill_mm else {
                    return Err(EdaError::invalid_input(
                        "export_fab_package",
                        format!(
                            "ThroughHole pad `{}.{}` is missing drill_mm",
                            pad.pin_ref.refdes, pad.pin_ref.pin
                        ),
                    ));
                };
                check_pos_finite(d, "pad.drill_mm")?;
                pth_drills.push(DrillHit {
                    x_mm: pad.x_mm,
                    y_mm: pad.y_mm,
                    diameter_mm: d,
                });
            }
        }
        if pad.layers != PadLayers::ThroughHole
            && let Some(d) = pad.drill_mm
        {
            check_pos_finite(d, "pad.drill_mm")?;
            pth_drills.push(DrillHit {
                x_mm: pad.x_mm,
                y_mm: pad.y_mm,
                diameter_mm: d,
            });
        }
    }

    for via in &board.vias {
        let pos = [via.x_mm, via.y_mm];
        let shape = PadShape::Circle {
            diameter_mm: via.pad_diameter_mm,
        };
        top_copper.push_flash(pos, shape, AperFunction::ViaPad);
        bot_copper.push_flash(pos, shape, AperFunction::ViaPad);
        pth_drills.push(DrillHit {
            x_mm: via.x_mm,
            y_mm: via.y_mm,
            diameter_mm: via.drill_mm,
        });
    }

    for hole in &board.mounting_holes {
        check_finite(hole.x_mm, "mounting_hole.x_mm")?;
        check_finite(hole.y_mm, "mounting_hole.y_mm")?;
        check_pos_finite(hole.drill_mm, "mounting_hole.drill_mm")?;
        npth_drills.push(DrillHit {
            x_mm: hole.x_mm,
            y_mm: hole.y_mm,
            diameter_mm: hole.drill_mm,
        });
    }

    if !board.copper_zones.is_empty() {
        let filled_zones = compute_board_zone_fills(board, true)?;
        for (zone, filled) in board.copper_zones.iter().zip(filled_zones) {
            let polys = filled.gerber_polygons();
            match zone.layer {
                Layer::TopCopper => top_copper.regions.extend(polys),
                Layer::BottomCopper => bot_copper.regions.extend(polys),
            }
        }
    }

    let top_copper_gtl = export_single_gerber_with_x2(&top_copper, Some(X2_TOP_COPPER))?;
    let bottom_copper_gbl = export_single_gerber_with_x2(&bot_copper, Some(X2_BOTTOM_COPPER))?;

    // 2. Top & Bottom Solder Mask (GTS / GBS)
    let top_mask_openings = collect_mask_openings(board, &pads, Layer::TopCopper, options)?;
    let bot_mask_openings = collect_mask_openings(board, &pads, Layer::BottomCopper, options)?;
    let top_solder_mask_gts = export_single_gerber_with_x2(
        &LayerExportInput {
            flashes: top_mask_openings
                .iter()
                .map(|o| (o.center, o.shape))
                .collect(),
            ..LayerExportInput::new(AperFunction::Material)
        },
        Some(X2_TOP_MASK),
    )?;
    let bottom_solder_mask_gbs = export_single_gerber_with_x2(
        &LayerExportInput {
            flashes: bot_mask_openings
                .iter()
                .map(|o| (o.center, o.shape))
                .collect(),
            ..LayerExportInput::new(AperFunction::Material)
        },
        Some(X2_BOTTOM_MASK),
    )?;

    // 3. Top & Bottom Silkscreen (GTO / GBO) with 0 silk-over-pad / mask opening
    let top_silk_segs =
        generate_silkscreen_segments(board, &pads, &top_mask_openings, Layer::TopCopper, options);
    let bot_silk_segs = generate_silkscreen_segments(
        board,
        &pads,
        &bot_mask_openings,
        Layer::BottomCopper,
        options,
    );
    let top_silkscreen_gto = export_single_gerber_with_x2(
        &LayerExportInput {
            traces: top_silk_segs
                .iter()
                .map(|(a, b)| (a, b, options.silk_stroke_width_mm))
                .collect(),
            ..LayerExportInput::new(AperFunction::Material)
        },
        Some(X2_TOP_SILK),
    )?;
    let bottom_silkscreen_gbo = export_single_gerber_with_x2(
        &LayerExportInput {
            traces: bot_silk_segs
                .iter()
                .map(|(a, b)| (a, b, options.silk_stroke_width_mm))
                .collect(),
            ..LayerExportInput::new(AperFunction::Material)
        },
        Some(X2_BOTTOM_SILK),
    )?;

    // 4. Top & Bottom Solder Paste (GTP / GBP)
    let top_solder_paste_gtp = export_single_gerber_with_x2(
        &LayerExportInput {
            flashes: top_paste_flashes,
            ..LayerExportInput::new(AperFunction::Material)
        },
        Some(X2_TOP_PASTE),
    )?;
    let bottom_solder_paste_gbp = export_single_gerber_with_x2(
        &LayerExportInput {
            flashes: bot_paste_flashes,
            ..LayerExportInput::new(AperFunction::Material)
        },
        Some(X2_BOTTOM_PASTE),
    )?;

    // 5. Board Outline (GKO)
    let (w, h) = (board.width_mm, board.height_mm);
    check_pos_finite(w, "board width")?;
    check_pos_finite(h, "board height")?;
    let outline_pts = [[0.0, 0.0], [w, 0.0], [w, h], [0.0, h], [0.0, 0.0]];
    let board_outline_gko = export_single_gerber_with_x2(
        &LayerExportInput {
            traces: outline_pts
                .windows(2)
                .map(|p| (&p[0], &p[1], options.outline_width_mm))
                .collect(),
            ..LayerExportInput::new(AperFunction::Profile)
        },
        Some(X2_OUTLINE),
    )?;

    // 6. PTH & NPTH Excellon Drills
    let pth_drill_excellon = export_excellon_tagged(&pth_drills, Some("PLATED"))?;
    let npth_drill_excellon = export_excellon_tagged(&npth_drills, Some("NON_PLATED"))?;

    // 7. BOM & Centroid CSV
    let bom_csv = generate_bom_csv(board, schematic);
    let centroid_csv = generate_centroid_csv(board, &pads, schematic);

    Ok(FabPackage {
        top_copper_gtl,
        bottom_copper_gbl,
        top_solder_mask_gts,
        bottom_solder_mask_gbs,
        top_silkscreen_gto,
        bottom_silkscreen_gbo,
        top_solder_paste_gtp,
        bottom_solder_paste_gbp,
        board_outline_gko,
        pth_drill_excellon,
        npth_drill_excellon,
        bom_csv,
        centroid_csv,
    })
}

/// X2 attribute contract of one fab-package layer, looked up by `.FileFunction`:
/// `.FilePolarity` (spec rev. 2024.05, §5.6.4) and the `.AperFunction` values allowed
/// for draws and flashes on that layer (§5.6.10).
fn expected_x2_contract(
    file_function: &str,
) -> Option<(
    FilePolarity,
    &'static [AperFunction],
    &'static [AperFunction],
)> {
    const COPPER_PADS: &[AperFunction] = &[
        AperFunction::ComponentPad,
        AperFunction::SmdPadCuDef,
        AperFunction::ViaPad,
    ];
    match file_function {
        FILE_FN_TOP_COPPER | FILE_FN_BOTTOM_COPPER => Some((
            FilePolarity::Positive,
            &[AperFunction::Conductor],
            COPPER_PADS,
        )),
        FILE_FN_TOP_MASK | FILE_FN_BOTTOM_MASK => {
            Some((FilePolarity::Negative, &[], &[AperFunction::Material]))
        }
        FILE_FN_TOP_SILK | FILE_FN_BOTTOM_SILK => {
            Some((FilePolarity::Positive, &[AperFunction::Material], &[]))
        }
        FILE_FN_TOP_PASTE | FILE_FN_BOTTOM_PASTE => {
            Some((FilePolarity::Positive, &[], &[AperFunction::Material]))
        }
        FILE_FN_OUTLINE => Some((FilePolarity::Positive, &[AperFunction::Profile], &[])),
        _ => None,
    }
}

/// Checks `.FilePolarity` and that every draw/flash was made with an aperture whose
/// `.AperFunction` is allowed for the layer's draws/flashes.
fn verify_x2_layer_attributes(name: &str, parsed: &ParsedGerber) -> Result<(), EdaError> {
    let file_function = parsed.file_function().unwrap_or_default();
    let Some((polarity, draw_fns, flash_fns)) = expected_x2_contract(file_function) else {
        return Err(EdaError::RoundTripMismatch {
            detail: format!("{name} has no X2 contract for `.FileFunction` `{file_function}`"),
        });
    };
    if parsed.file_polarity() != Some(polarity.attribute_value()) {
        return Err(EdaError::RoundTripMismatch {
            detail: format!(
                "{name} %TF.FilePolarity*% mismatch: expected `{}`, got `{:?}`",
                polarity.attribute_value(),
                parsed.file_polarity()
            ),
        });
    }
    for (idx, prim) in parsed.primitives.iter().enumerate() {
        let (kind, allowed) = match prim {
            GerberPrimitive::Draw { .. } => ("draw", draw_fns),
            GerberPrimitive::Flash { .. } => ("flash", flash_fns),
        };
        let got = parsed.primitive_function(idx);
        if !allowed.iter().any(|f| Some(f.attribute_value()) == got) {
            return Err(EdaError::RoundTripMismatch {
                detail: format!(
                    "{name} {kind} #{idx} has `.AperFunction` {got:?}; allowed: {:?}",
                    allowed
                        .iter()
                        .map(|f| f.attribute_value())
                        .collect::<Vec<_>>()
                ),
            });
        }
    }
    Ok(())
}

/// Independently checks that each expected copper pad / via pad on `layer` is
/// flashed with the right `.AperFunction`: ComponentPad for drilled pads,
/// SMDPad,CuDef for SMD pads and ViaPad for vias (spec rev. 2024.05, §5.6.10).
fn verify_copper_pad_functions(
    board: &PcbBoard,
    pads: &[ResolvedPad],
    name: &str,
    parsed: &ParsedGerber,
    layer: Layer,
    tol_mm: f64,
) -> Result<(), EdaError> {
    let mut expected: Vec<([f64; 2], PadShape, AperFunction)> = pads
        .iter()
        .filter(|p| p.layers.includes(layer))
        .map(|p| ([p.x_mm, p.y_mm], p.shape, copper_pad_function(p)))
        .collect();
    expected.extend(board.vias.iter().map(|v| {
        (
            [v.x_mm, v.y_mm],
            PadShape::Circle {
                diameter_mm: v.pad_diameter_mm,
            },
            AperFunction::ViaPad,
        )
    }));
    let mut used = vec![false; expected.len()];
    for (idx, prim) in parsed.primitives.iter().enumerate() {
        let GerberPrimitive::Flash { center, shape } = *prim else {
            continue;
        };
        let got = parsed.primitive_function(idx);
        let hit = expected.iter().enumerate().position(|(ei, &(c, s, f))| {
            !used[ei]
                && Some(f.attribute_value()) == got
                && (c[0] - center[0]).abs() <= tol_mm
                && (c[1] - center[1]).abs() <= tol_mm
                && pad_shape_err(s, shape).is_some_and(|e| e <= tol_mm)
        });
        match hit {
            Some(ei) => used[ei] = true,
            None => {
                return Err(EdaError::RoundTripMismatch {
                    detail: format!(
                        "{name} flash at ({:.6}, {:.6}) with `.AperFunction` {got:?} matches no \
                         expected pad of that function",
                        center[0], center[1]
                    ),
                });
            }
        }
    }
    if let Some(ei) = used.iter().position(|u| !u) {
        return Err(EdaError::RoundTripMismatch {
            detail: format!(
                "{name} is missing the {} flash at ({:.6}, {:.6})",
                expected[ei].2.attribute_value(),
                expected[ei].0[0],
                expected[ei].0[1]
            ),
        });
    }
    Ok(())
}

/// Independently parses and verifies every Gerber X2 file, both PTH/NPTH Excellon files,
/// solder mask expansion & bridges, 0 silk-over-pad/mask clearance, paste SMD filtering,
/// outline geometry, and BOM/Centroid CSVs in a `FabPackage`.
pub fn verify_fab_package(
    board: &PcbBoard,
    package: &FabPackage,
    options: &FabPackageOptions,
    tol_mm: f64,
) -> Result<FabPackageVerificationReport, EdaError> {
    options.validate()?;
    check_pos_finite(tol_mm, "verify_fab_package tol_mm")?;

    let parse_checked =
        |name: &str, text: &str, expected_fn: &str| -> Result<ParsedGerber, EdaError> {
            let parsed = parse_gerber_rs274x(text)?;
            if !parsed.unit_mm {
                return Err(EdaError::RoundTripMismatch {
                    detail: format!("{name} must use millimeter units"),
                });
            }
            if parsed.file_function() != Some(expected_fn) {
                return Err(EdaError::RoundTripMismatch {
                    detail: format!(
                        "{name} %TF.FileFunction*% mismatch: expected `{expected_fn}`, got `{:?}`",
                        parsed.file_function()
                    ),
                });
            }
            verify_x2_layer_attributes(name, &parsed)?;
            Ok(parsed)
        };

    let gtl = parse_checked(
        "top_copper.gtl",
        &package.top_copper_gtl,
        FILE_FN_TOP_COPPER,
    )?;
    let gbl = parse_checked(
        "bottom_copper.gbl",
        &package.bottom_copper_gbl,
        FILE_FN_BOTTOM_COPPER,
    )?;
    let gts = parse_checked(
        "top_mask.gts",
        &package.top_solder_mask_gts,
        FILE_FN_TOP_MASK,
    )?;
    let gbs = parse_checked(
        "bottom_mask.gbs",
        &package.bottom_solder_mask_gbs,
        FILE_FN_BOTTOM_MASK,
    )?;
    let gto = parse_checked(
        "top_silk.gto",
        &package.top_silkscreen_gto,
        FILE_FN_TOP_SILK,
    )?;
    let gbo = parse_checked(
        "bottom_silk.gbo",
        &package.bottom_silkscreen_gbo,
        FILE_FN_BOTTOM_SILK,
    )?;
    let gtp = parse_checked(
        "top_paste.gtp",
        &package.top_solder_paste_gtp,
        FILE_FN_TOP_PASTE,
    )?;
    let gbp = parse_checked(
        "bottom_paste.gbp",
        &package.bottom_solder_paste_gbp,
        FILE_FN_BOTTOM_PASTE,
    )?;
    let gko = parse_checked(
        "board_outline.gko",
        &package.board_outline_gko,
        FILE_FN_OUTLINE,
    )?;

    let pth = parse_excellon(&package.pth_drill_excellon)?;
    let npth = parse_excellon(&package.npth_drill_excellon)?;
    if !pth.unit_mm || !npth.unit_mm {
        return Err(EdaError::RoundTripMismatch {
            detail: "Excellon drill files must use millimeter units".to_string(),
        });
    }

    let pads = board.resolved_pads()?;
    verify_copper_pad_functions(
        board,
        &pads,
        "top_copper.gtl",
        &gtl,
        Layer::TopCopper,
        tol_mm,
    )?;
    verify_copper_pad_functions(
        board,
        &pads,
        "bottom_copper.gbl",
        &gbl,
        Layer::BottomCopper,
        tol_mm,
    )?;

    let mut exp_top_draws = Vec::new();
    let mut exp_bot_draws = Vec::new();
    let mut exp_top_flashes = Vec::new();
    let mut exp_bot_flashes = Vec::new();
    let mut exp_top_paste = Vec::new();
    let mut exp_bot_paste = Vec::new();
    let mut exp_pth_drills = Vec::new();
    let mut exp_npth_drills = Vec::new();

    for t in &board.traces {
        for x in t.start.into_iter().chain(t.end) {
            check_finite(x, "trace coordinate")?;
        }
        check_pos_finite(t.width_mm, "trace.width_mm")?;
        match t.layer {
            Layer::TopCopper => exp_top_draws.push((t.start, t.end, t.width_mm)),
            Layer::BottomCopper => exp_bot_draws.push((t.start, t.end, t.width_mm)),
        }
    }

    for pad in &pads {
        let pos = [pad.x_mm, pad.y_mm];
        match pad.layers {
            PadLayers::TopOnly => {
                exp_top_flashes.push((pos, pad.shape));
                if pad.drill_mm.is_none() {
                    let ps = expand_pad_shape(
                        pad.shape,
                        options.solder_paste_margin_mm,
                        "expected top paste",
                    )?;
                    exp_top_paste.push((pos, ps));
                }
            }
            PadLayers::BottomOnly => {
                exp_bot_flashes.push((pos, pad.shape));
                if pad.drill_mm.is_none() {
                    let ps = expand_pad_shape(
                        pad.shape,
                        options.solder_paste_margin_mm,
                        "expected bottom paste",
                    )?;
                    exp_bot_paste.push((pos, ps));
                }
            }
            PadLayers::ThroughHole => {
                exp_top_flashes.push((pos, pad.shape));
                exp_bot_flashes.push((pos, pad.shape));
            }
        }
        if let Some(d) = pad.drill_mm {
            exp_pth_drills.push(DrillHit {
                x_mm: pad.x_mm,
                y_mm: pad.y_mm,
                diameter_mm: d,
            });
        }
    }

    for via in &board.vias {
        let pos = [via.x_mm, via.y_mm];
        let shape = PadShape::Circle {
            diameter_mm: via.pad_diameter_mm,
        };
        exp_top_flashes.push((pos, shape));
        exp_bot_flashes.push((pos, shape));
        exp_pth_drills.push(DrillHit {
            x_mm: via.x_mm,
            y_mm: via.y_mm,
            diameter_mm: via.drill_mm,
        });
    }

    for hole in &board.mounting_holes {
        exp_npth_drills.push(DrillHit {
            x_mm: hole.x_mm,
            y_mm: hole.y_mm,
            diameter_mm: hole.drill_mm,
        });
    }

    let mut max_err = 0.0f64;

    // Verify copper
    let (e1, e2) = verify_gerber_layer(
        "top copper",
        &exp_top_draws,
        &exp_top_flashes,
        &gtl.primitives,
        tol_mm,
    )?;
    let (e3, e4) = verify_gerber_layer(
        "bottom copper",
        &exp_bot_draws,
        &exp_bot_flashes,
        &gbl.primitives,
        tol_mm,
    )?;
    let (exp_top_regions, exp_bot_regions) = expected_board_zone_regions(board)?;
    let er1 = verify_gerber_regions("top copper", &exp_top_regions, &gtl.regions, tol_mm)?;
    let er2 = verify_gerber_regions("bottom copper", &exp_bot_regions, &gbl.regions, tol_mm)?;
    max_err = max_err.max(e1).max(e2).max(e3).max(e4).max(er1).max(er2);

    // Verify solder mask openings = pad + 2*exp
    let exp_top_mask_specs = collect_mask_openings(board, &pads, Layer::TopCopper, options)?;
    let exp_bot_mask_specs = collect_mask_openings(board, &pads, Layer::BottomCopper, options)?;
    let exp_top_mask: Vec<([f64; 2], PadShape)> = exp_top_mask_specs
        .iter()
        .map(|o| (o.center, o.shape))
        .collect();
    let exp_bot_mask: Vec<([f64; 2], PadShape)> = exp_bot_mask_specs
        .iter()
        .map(|o| (o.center, o.shape))
        .collect();
    let (em1, em2) = verify_gerber_layer("top mask", &[], &exp_top_mask, &gts.primitives, tol_mm)?;
    let (em3, em4) =
        verify_gerber_layer("bottom mask", &[], &exp_bot_mask, &gbs.primitives, tol_mm)?;
    max_err = max_err.max(em1).max(em2).max(em3).max(em4);

    // Independent parsed solder mask bridge check
    let mut mask_bridge_violations = 0usize;
    for (parsed_mask, specs) in [(&gts, &exp_top_mask_specs), (&gbs, &exp_bot_mask_specs)] {
        let mut used_spec = vec![false; specs.len()];
        let mask_items: Vec<(Geom2D, bool, Option<NetId>)> = parsed_mask
            .primitives
            .iter()
            .filter_map(|p| match *p {
                GerberPrimitive::Flash { center, shape } => {
                    let mut best = None;
                    let mut best_err = f64::INFINITY;
                    for (si, spec) in specs.iter().enumerate() {
                        if used_spec[si] {
                            continue;
                        }
                        if let Some(se) = pad_shape_err(spec.shape, shape) {
                            let err = (spec.center[0] - center[0])
                                .abs()
                                .max((spec.center[1] - center[1]).abs())
                                .max(se);
                            if err < best_err {
                                best_err = err;
                                best = Some(si);
                            }
                        }
                    }
                    let (is_via, net_id) = if let Some(si) = best {
                        used_spec[si] = true;
                        (specs[si].is_via, specs[si].net_id)
                    } else {
                        (false, None)
                    };
                    Some((Geom2D::from_pad_shape(center, shape), is_via, net_id))
                }
                GerberPrimitive::Draw { .. } => None,
            })
            .collect();
        for i in 0..mask_items.len() {
            for j in (i + 1)..mask_items.len() {
                if !mask_pair_requires_bridge(
                    mask_items[i].1,
                    mask_items[i].2,
                    mask_items[j].1,
                    mask_items[j].2,
                ) {
                    continue;
                }
                let d = geom_distance(mask_items[i].0, mask_items[j].0);
                if d < options.min_solder_mask_bridge_mm - 1e-6 - tol_mm {
                    mask_bridge_violations += 1;
                }
            }
        }
    }
    if options.enforce_mask_bridge && mask_bridge_violations > 0 {
        return Err(EdaError::RoundTripMismatch {
            detail: format!(
                "parsed solder mask has {mask_bridge_violations} bridge violation(s) < {:.4} mm",
                options.min_solder_mask_bridge_mm
            ),
        });
    }

    // Independent parsed silk-over-pad & silk-over-mask-opening check
    let mut silk_over_pad_violations = 0usize;
    for (layer, parsed_silk, parsed_mask) in [
        (Layer::TopCopper, &gto, &gts),
        (Layer::BottomCopper, &gbo, &gbs),
    ] {
        let mut forbidden: Vec<Geom2D> = Vec::new();
        for pad in &pads {
            if pad.layers.includes(layer) {
                forbidden.push(Geom2D::from_pad(pad));
            }
        }
        for prim in &parsed_mask.primitives {
            if let GerberPrimitive::Flash { center, shape } = *prim {
                forbidden.push(Geom2D::from_pad_shape(center, shape));
            }
        }
        for hole in &board.mounting_holes {
            forbidden.push(Geom2D::Disk {
                center: [hole.x_mm, hole.y_mm],
                radius: hole.drill_mm * 0.5,
            });
        }
        for prim in &parsed_silk.primitives {
            let silk_geom = match *prim {
                GerberPrimitive::Draw {
                    start,
                    end,
                    width_mm,
                } => Geom2D::Capsule {
                    a: start,
                    b: end,
                    radius: width_mm * 0.5,
                },
                GerberPrimitive::Flash { center, shape } => Geom2D::from_pad_shape(center, shape),
            };
            if forbidden
                .iter()
                .any(|&f| geom_distance(silk_geom, f) <= 0.0)
            {
                silk_over_pad_violations += 1;
            }
        }
    }
    if silk_over_pad_violations > 0 {
        return Err(EdaError::RoundTripMismatch {
            detail: format!(
                "silkscreen has {silk_over_pad_violations} silk-over-pad / mask overlap violation(s)"
            ),
        });
    }

    // Verify paste layers (SMD only)
    let (ep1, ep2) =
        verify_gerber_layer("top paste", &[], &exp_top_paste, &gtp.primitives, tol_mm)?;
    let (ep3, ep4) =
        verify_gerber_layer("bottom paste", &[], &exp_bot_paste, &gbp.primitives, tol_mm)?;
    max_err = max_err.max(ep1).max(ep2).max(ep3).max(ep4);

    // Verify outline
    let (w, h) = (board.width_mm, board.height_mm);
    let exp_outline_draws = vec![
        ([0.0, 0.0], [w, 0.0], options.outline_width_mm),
        ([w, 0.0], [w, h], options.outline_width_mm),
        ([w, h], [0.0, h], options.outline_width_mm),
        ([0.0, h], [0.0, 0.0], options.outline_width_mm),
    ];
    let (eo1, eo2) =
        verify_gerber_layer("outline", &exp_outline_draws, &[], &gko.primitives, tol_mm)?;
    max_err = max_err.max(eo1).max(eo2);

    // Verify PTH & NPTH drills separately
    let e_pth = verify_drills(&exp_pth_drills, &pth.hits, tol_mm)?;
    let e_npth = verify_drills(&exp_npth_drills, &npth.hits, tol_mm)?;
    max_err = max_err.max(e_pth).max(e_npth);

    // Verify BOM & Centroid CSV structure and completeness
    let (bom_rows, centroid_rows) =
        verify_bom_and_centroid(board, &package.bom_csv, &package.centroid_csv)?;

    Ok(FabPackageVerificationReport {
        copper_top_draws: exp_top_draws.len(),
        copper_top_flashes: exp_top_flashes.len(),
        copper_bottom_draws: exp_bot_draws.len(),
        copper_bottom_flashes: exp_bot_flashes.len(),
        top_mask_openings: exp_top_mask.len(),
        bottom_mask_openings: exp_bot_mask.len(),
        top_silk_primitives: gto.primitives.len(),
        bottom_silk_primitives: gbo.primitives.len(),
        top_paste_flashes: exp_top_paste.len(),
        bottom_paste_flashes: exp_bot_paste.len(),
        outline_draws: exp_outline_draws.len(),
        pth_drill_hits: exp_pth_drills.len(),
        npth_drill_hits: exp_npth_drills.len(),
        bom_rows,
        centroid_rows,
        silk_over_pad_violations,
        mask_bridge_violations,
        max_coord_error_mm: max_err,
    })
}

// --- Silkscreen generation (clipped body outlines + vector stroke font refdes) ---

fn generate_silkscreen_segments(
    board: &PcbBoard,
    pads: &[ResolvedPad],
    mask_openings: &[MaskOpeningSpec],
    side: Layer,
    options: &FabPackageOptions,
) -> Vec<([f64; 2], [f64; 2])> {
    let mut obstacles: Vec<Geom2D> = Vec::new();
    for pad in pads {
        if pad.layers.includes(side) {
            obstacles.push(Geom2D::from_pad(pad));
        }
    }
    for m in mask_openings {
        obstacles.push(m.geom);
    }
    for via in &board.vias {
        obstacles.push(Geom2D::Disk {
            center: [via.x_mm, via.y_mm],
            radius: via.drill_mm * 0.5,
        });
    }
    for hole in &board.mounting_holes {
        obstacles.push(Geom2D::Disk {
            center: [hole.x_mm, hole.y_mm],
            radius: hole.drill_mm * 0.5,
        });
    }

    let half_stroke = options.silk_stroke_width_mm * 0.5;
    let clip_clearance = half_stroke + options.silk_to_mask_clearance_mm + 1e-4;
    let edge_margin = half_stroke + 0.15;
    let mut segments: Vec<([f64; 2], [f64; 2])> = Vec::new();
    let mut placed_text_boxes: Vec<([f64; 2], [f64; 2])> = Vec::new();

    let mut side_placements: Vec<&FootprintPlacement> =
        board.placements.iter().filter(|p| p.side == side).collect();
    side_placements.sort_by(|a, b| a.refdes.cmp(&b.refdes));

    for placement in side_placements {
        let comp_pads: Vec<&ResolvedPad> = pads
            .iter()
            .filter(|p| p.pin_ref.refdes == placement.refdes)
            .collect();

        let (pad_min, pad_max) = component_pad_aabb(placement, &comp_pads);
        let body_expand = options.solder_mask_expansion_mm
            + options.silk_to_mask_clearance_mm
            + half_stroke
            + 0.20;
        let bx0 = (pad_min[0] - body_expand).clamp(edge_margin, board.width_mm - edge_margin);
        let by0 = (pad_min[1] - body_expand).clamp(edge_margin, board.height_mm - edge_margin);
        let bx1 = (pad_max[0] + body_expand).clamp(edge_margin, board.width_mm - edge_margin);
        let by1 = (pad_max[1] + body_expand).clamp(edge_margin, board.height_mm - edge_margin);

        if bx1 - bx0 >= 0.25 && by1 - by0 >= 0.25 {
            let rect_edges = [
                ([bx0, by0], [bx1, by0]),
                ([bx1, by0], [bx1, by1]),
                ([bx1, by1], [bx0, by1]),
                ([bx0, by1], [bx0, by0]),
            ];
            for (a, b) in rect_edges {
                for (sa, sb) in clip_segment_against_obstacles(a, b, &obstacles, clip_clearance) {
                    if segment_clears_obstacles(
                        sa,
                        sb,
                        half_stroke,
                        options.silk_to_mask_clearance_mm,
                        &obstacles,
                    ) {
                        segments.push((sa, sb));
                    }
                }
            }
        }

        // Place component refdes vector text with 0 silk-over-pad / mask overlap
        if let Some((text_segs, text_box)) = place_refdes_text(
            &placement.refdes,
            [bx0, by0],
            [bx1, by1],
            board.width_mm,
            board.height_mm,
            edge_margin,
            options,
            &obstacles,
            &placed_text_boxes,
        ) {
            segments.extend(text_segs);
            placed_text_boxes.push(text_box);
        }
    }

    segments
}

fn component_pad_aabb(
    placement: &FootprintPlacement,
    comp_pads: &[&ResolvedPad],
) -> ([f64; 2], [f64; 2]) {
    if comp_pads.is_empty() {
        return (
            [placement.x_mm - 0.8, placement.y_mm - 0.8],
            [placement.x_mm + 0.8, placement.y_mm + 0.8],
        );
    }
    let mut min = [f64::INFINITY, f64::INFINITY];
    let mut max = [f64::NEG_INFINITY, f64::NEG_INFINITY];
    for pad in comp_pads {
        let (pmin, pmax) = Geom2D::from_pad(pad).aabb();
        min[0] = min[0].min(pmin[0]);
        min[1] = min[1].min(pmin[1]);
        max[0] = max[0].max(pmax[0]);
        max[1] = max[1].max(pmax[1]);
    }
    (min, max)
}

fn segment_clears_obstacles(
    a: [f64; 2],
    b: [f64; 2],
    half_stroke: f64,
    min_clearance: f64,
    obstacles: &[Geom2D],
) -> bool {
    let cap = Geom2D::Capsule {
        a,
        b,
        radius: half_stroke,
    };
    let req = min_clearance.max(1e-5);
    obstacles.iter().all(|&obs| geom_distance(cap, obs) >= req)
}

fn clip_segment_against_obstacles(
    a: [f64; 2],
    b: [f64; 2],
    obstacles: &[Geom2D],
    clearance: f64,
) -> Vec<([f64; 2], [f64; 2])> {
    let seg_len = dist_point_point(a, b);
    if seg_len < 0.15 {
        return Vec::new();
    }

    let mut intervals: Vec<(f64, f64)> = vec![(0.0, 1.0)];
    let seg_zero = Geom2D::Capsule { a, b, radius: 0.0 };

    for &obs in obstacles {
        if geom_distance(seg_zero, obs) >= clearance {
            continue;
        }
        let Some((forbid_lo, forbid_hi)) = forbidden_t_interval(a, b, obs, clearance) else {
            continue;
        };
        let mut next = Vec::with_capacity(intervals.len() + 1);
        for (s, e) in intervals {
            if forbid_hi <= s || forbid_lo >= e {
                next.push((s, e));
            } else {
                if forbid_lo > s {
                    next.push((s, forbid_lo));
                }
                if forbid_hi < e {
                    next.push((forbid_hi, e));
                }
            }
        }
        intervals = next;
        if intervals.is_empty() {
            break;
        }
    }

    let lerp = |t: f64| [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])];
    let mut out = Vec::new();
    for (s, e) in intervals {
        let p0 = lerp(s);
        let p1 = lerp(e);
        if dist_point_point(p0, p1) >= 0.15 {
            out.push((p0, p1));
        }
    }
    out
}

fn forbidden_t_interval(
    a: [f64; 2],
    b: [f64; 2],
    obs: Geom2D,
    clearance: f64,
) -> Option<(f64, f64)> {
    let eval = |t: f64| -> f64 {
        let pt = [a[0] + t * (b[0] - a[0]), a[1] + t * (b[1] - a[1])];
        geom_distance(
            Geom2D::Disk {
                center: pt,
                radius: 0.0,
            },
            obs,
        )
    };

    // Golden-section minimization of convex function eval(t) on [0, 1].
    const INV_PHI: f64 = 0.618_033_988_749_894_9;
    let mut lo = 0.0f64;
    let mut hi = 1.0f64;
    let mut x1 = hi - INV_PHI * (hi - lo);
    let mut x2 = lo + INV_PHI * (hi - lo);
    let mut f1 = eval(x1);
    let mut f2 = eval(x2);
    for _ in 0..36 {
        if f1 < f2 {
            hi = x2;
            x2 = x1;
            f2 = f1;
            x1 = hi - INV_PHI * (hi - lo);
            f1 = eval(x1);
        } else {
            lo = x1;
            x1 = x2;
            f1 = f2;
            x2 = lo + INV_PHI * (hi - lo);
            f2 = eval(x2);
        }
    }
    let t_min = (lo + hi) * 0.5;
    if eval(t_min) >= clearance {
        return None;
    }

    let t_lo = if eval(0.0) < clearance {
        0.0
    } else {
        let mut l = 0.0;
        let mut r = t_min;
        for _ in 0..32 {
            let m = (l + r) * 0.5;
            if eval(m) < clearance {
                r = m;
            } else {
                l = m;
            }
        }
        l
    };

    let t_hi = if eval(1.0) < clearance {
        1.0
    } else {
        let mut l = t_min;
        let mut r = 1.0;
        for _ in 0..32 {
            let m = (l + r) * 0.5;
            if eval(m) < clearance {
                l = m;
            } else {
                r = m;
            }
        }
        r
    };

    Some((t_lo, t_hi))
}

type SilkSegment = ([f64; 2], [f64; 2]);
type Aabb2D = ([f64; 2], [f64; 2]);

#[allow(clippy::too_many_arguments)]
fn place_refdes_text(
    refdes: &str,
    body_min: [f64; 2],
    body_max: [f64; 2],
    board_w: f64,
    board_h: f64,
    edge_margin: f64,
    options: &FabPackageOptions,
    obstacles: &[Geom2D],
    placed_text_boxes: &[Aabb2D],
) -> Option<(Vec<SilkSegment>, Aabb2D)> {
    let half_stroke = options.silk_stroke_width_mm * 0.5;
    let gap = options.silk_stroke_width_mm + 0.30;
    let cx = (body_min[0] + body_max[0]) * 0.5;
    let cy = (body_min[1] + body_max[1]) * 0.5;

    for avoid_text_overlap in [true, false] {
        for scale in [1.0, 0.80, 0.65] {
            let char_h = options.silk_text_height_mm * scale;
            let (text_w, text_h) = measure_vector_text(refdes, char_h);
            if text_w <= 0.0 || text_h <= 0.0 {
                continue;
            }

            let mut candidates = vec![
                // Above body outline
                [cx - text_w * 0.5, body_max[1] + gap],
                // Below body outline
                [cx - text_w * 0.5, body_min[1] - gap - text_h],
                // Right of body outline
                [body_max[0] + gap, cy - text_h * 0.5],
                // Left of body outline
                [body_min[0] - gap - text_w, cy - text_h * 0.5],
                // Centered inside body outline (e.g. DIP/SOIC interior)
                [cx - text_w * 0.5, cy - text_h * 0.5],
            ];
            for ring in [1.0, 2.0, 3.0, 4.5] {
                candidates.push([cx - text_w * 0.5, body_max[1] + gap + ring]);
                candidates.push([cx - text_w * 0.5, body_min[1] - gap - text_h - ring]);
                candidates.push([body_max[0] + gap + ring, cy - text_h * 0.5]);
                candidates.push([body_min[0] - gap - text_w - ring, cy - text_h * 0.5]);
            }

            for origin in candidates {
                let tmin = [origin[0] - half_stroke, origin[1] - half_stroke];
                let tmax = [
                    origin[0] + text_w + half_stroke,
                    origin[1] + text_h + half_stroke,
                ];
                if tmin[0] < edge_margin
                    || tmin[1] < edge_margin
                    || tmax[0] > board_w - edge_margin
                    || tmax[1] > board_h - edge_margin
                {
                    continue;
                }
                if avoid_text_overlap
                    && placed_text_boxes.iter().any(|&(bmin, bmax)| {
                        !(tmax[0] + 0.15 < bmin[0]
                            || tmin[0] - 0.15 > bmax[0]
                            || tmax[1] + 0.15 < bmin[1]
                            || tmin[1] - 0.15 > bmax[1])
                    })
                {
                    continue;
                }

                let segs = render_vector_text(refdes, origin, char_h);
                if segs.is_empty() {
                    continue;
                }
                let ok = segs.iter().all(|&(a, b)| {
                    segment_clears_obstacles(
                        a,
                        b,
                        half_stroke,
                        options.silk_to_mask_clearance_mm + 1e-4,
                        obstacles,
                    )
                });
                if ok {
                    return Some((segs, (tmin, tmax)));
                }
            }
        }
    }

    None
}

fn measure_vector_text(text: &str, char_h: f64) -> (f64, f64) {
    let count = text.chars().count();
    if count == 0 {
        return (0.0, 0.0);
    }
    let char_w = char_h * 0.60;
    let step = char_h * 0.85;
    let total_w = (count - 1) as f64 * step + char_w;
    (total_w, char_h)
}

fn render_vector_text(text: &str, origin: [f64; 2], char_h: f64) -> Vec<([f64; 2], [f64; 2])> {
    let char_w = char_h * 0.60;
    let step = char_h * 0.85;
    let mut out = Vec::new();
    for (idx, ch) in text.chars().enumerate() {
        let ox = origin[0] + idx as f64 * step;
        let oy = origin[1];
        for &(x0, y0, x1, y1) in glyph_strokes(ch.to_ascii_uppercase()) {
            out.push((
                [ox + x0 * char_w, oy + y0 * char_h],
                [ox + x1 * char_w, oy + y1 * char_h],
            ));
        }
    }
    out
}

/// Minimal single-stroke vector font in normalized `[0, 1] x [0, 1]` glyph coordinates.
fn glyph_strokes(ch: char) -> &'static [(f64, f64, f64, f64)] {
    match ch {
        'A' => &[
            (0.0, 0.0, 0.5, 1.0),
            (0.5, 1.0, 1.0, 0.0),
            (0.2, 0.4, 0.8, 0.4),
        ],
        'B' => &[
            (0.0, 0.0, 0.0, 1.0),
            (0.0, 1.0, 0.75, 1.0),
            (0.75, 1.0, 1.0, 0.75),
            (1.0, 0.75, 0.75, 0.5),
            (0.0, 0.5, 0.75, 0.5),
            (0.75, 0.5, 1.0, 0.25),
            (1.0, 0.25, 0.75, 0.0),
            (0.75, 0.0, 0.0, 0.0),
        ],
        'C' => &[
            (1.0, 0.85, 0.7, 1.0),
            (0.7, 1.0, 0.25, 1.0),
            (0.25, 1.0, 0.0, 0.75),
            (0.0, 0.75, 0.0, 0.25),
            (0.0, 0.25, 0.25, 0.0),
            (0.25, 0.0, 0.7, 0.0),
            (0.7, 0.0, 1.0, 0.15),
        ],
        'D' => &[
            (0.0, 0.0, 0.0, 1.0),
            (0.0, 1.0, 0.65, 1.0),
            (0.65, 1.0, 1.0, 0.7),
            (1.0, 0.7, 1.0, 0.3),
            (1.0, 0.3, 0.65, 0.0),
            (0.65, 0.0, 0.0, 0.0),
        ],
        'E' => &[
            (1.0, 1.0, 0.0, 1.0),
            (0.0, 1.0, 0.0, 0.0),
            (0.0, 0.0, 1.0, 0.0),
            (0.0, 0.5, 0.75, 0.5),
        ],
        'F' => &[
            (1.0, 1.0, 0.0, 1.0),
            (0.0, 1.0, 0.0, 0.0),
            (0.0, 0.5, 0.75, 0.5),
        ],
        'G' => &[
            (1.0, 0.85, 0.7, 1.0),
            (0.7, 1.0, 0.25, 1.0),
            (0.25, 1.0, 0.0, 0.75),
            (0.0, 0.75, 0.0, 0.25),
            (0.0, 0.25, 0.25, 0.0),
            (0.25, 0.0, 0.8, 0.0),
            (0.8, 0.0, 1.0, 0.25),
            (1.0, 0.25, 1.0, 0.45),
            (1.0, 0.45, 0.55, 0.45),
        ],
        'H' => &[
            (0.0, 0.0, 0.0, 1.0),
            (1.0, 0.0, 1.0, 1.0),
            (0.0, 0.5, 1.0, 0.5),
        ],
        'I' => &[
            (0.2, 1.0, 0.8, 1.0),
            (0.5, 1.0, 0.5, 0.0),
            (0.2, 0.0, 0.8, 0.0),
        ],
        'J' => &[
            (0.2, 1.0, 1.0, 1.0),
            (0.75, 1.0, 0.75, 0.25),
            (0.75, 0.25, 0.5, 0.0),
            (0.5, 0.0, 0.2, 0.0),
            (0.2, 0.0, 0.0, 0.25),
        ],
        'K' => &[
            (0.0, 0.0, 0.0, 1.0),
            (1.0, 1.0, 0.0, 0.45),
            (0.25, 0.58, 1.0, 0.0),
        ],
        'L' => &[(0.0, 1.0, 0.0, 0.0), (0.0, 0.0, 1.0, 0.0)],
        'M' => &[
            (0.0, 0.0, 0.0, 1.0),
            (0.0, 1.0, 0.5, 0.45),
            (0.5, 0.45, 1.0, 1.0),
            (1.0, 1.0, 1.0, 0.0),
        ],
        'N' => &[
            (0.0, 0.0, 0.0, 1.0),
            (0.0, 1.0, 1.0, 0.0),
            (1.0, 0.0, 1.0, 1.0),
        ],
        'O' | '0' => &[
            (0.25, 1.0, 0.75, 1.0),
            (0.75, 1.0, 1.0, 0.75),
            (1.0, 0.75, 1.0, 0.25),
            (1.0, 0.25, 0.75, 0.0),
            (0.75, 0.0, 0.25, 0.0),
            (0.25, 0.0, 0.0, 0.25),
            (0.0, 0.25, 0.0, 0.75),
            (0.0, 0.75, 0.25, 1.0),
        ],
        'P' => &[
            (0.0, 0.0, 0.0, 1.0),
            (0.0, 1.0, 0.75, 1.0),
            (0.75, 1.0, 1.0, 0.75),
            (1.0, 0.75, 0.75, 0.5),
            (0.75, 0.5, 0.0, 0.5),
        ],
        'Q' => &[
            (0.25, 1.0, 0.75, 1.0),
            (0.75, 1.0, 1.0, 0.75),
            (1.0, 0.75, 1.0, 0.25),
            (1.0, 0.25, 0.75, 0.0),
            (0.75, 0.0, 0.25, 0.0),
            (0.25, 0.0, 0.0, 0.25),
            (0.0, 0.25, 0.0, 0.75),
            (0.0, 0.75, 0.25, 1.0),
            (0.6, 0.3, 1.0, 0.0),
        ],
        'R' => &[
            (0.0, 0.0, 0.0, 1.0),
            (0.0, 1.0, 0.75, 1.0),
            (0.75, 1.0, 1.0, 0.75),
            (1.0, 0.75, 0.75, 0.5),
            (0.75, 0.5, 0.0, 0.5),
            (0.55, 0.5, 1.0, 0.0),
        ],
        'S' | '5' => &[
            (1.0, 0.85, 0.75, 1.0),
            (0.75, 1.0, 0.25, 1.0),
            (0.25, 1.0, 0.0, 0.75),
            (0.0, 0.75, 0.25, 0.55),
            (0.25, 0.55, 0.75, 0.45),
            (0.75, 0.45, 1.0, 0.25),
            (1.0, 0.25, 0.75, 0.0),
            (0.75, 0.0, 0.25, 0.0),
            (0.25, 0.0, 0.0, 0.15),
        ],
        'T' => &[(0.0, 1.0, 1.0, 1.0), (0.5, 1.0, 0.5, 0.0)],
        'U' => &[
            (0.0, 1.0, 0.0, 0.25),
            (0.0, 0.25, 0.25, 0.0),
            (0.25, 0.0, 0.75, 0.0),
            (0.75, 0.0, 1.0, 0.25),
            (1.0, 0.25, 1.0, 1.0),
        ],
        'V' => &[(0.0, 1.0, 0.5, 0.0), (0.5, 0.0, 1.0, 1.0)],
        'W' => &[
            (0.0, 1.0, 0.2, 0.0),
            (0.2, 0.0, 0.5, 0.55),
            (0.5, 0.55, 0.8, 0.0),
            (0.8, 0.0, 1.0, 1.0),
        ],
        'X' => &[(0.0, 1.0, 1.0, 0.0), (0.0, 0.0, 1.0, 1.0)],
        'Y' => &[
            (0.0, 1.0, 0.5, 0.5),
            (1.0, 1.0, 0.5, 0.5),
            (0.5, 0.5, 0.5, 0.0),
        ],
        'Z' => &[
            (0.0, 1.0, 1.0, 1.0),
            (1.0, 1.0, 0.0, 0.0),
            (0.0, 0.0, 1.0, 0.0),
        ],
        '1' => &[
            (0.25, 0.8, 0.55, 1.0),
            (0.55, 1.0, 0.55, 0.0),
            (0.2, 0.0, 0.9, 0.0),
        ],
        '2' => &[
            (0.0, 0.75, 0.25, 1.0),
            (0.25, 1.0, 0.75, 1.0),
            (0.75, 1.0, 1.0, 0.75),
            (1.0, 0.75, 0.0, 0.0),
            (0.0, 0.0, 1.0, 0.0),
        ],
        '3' => &[
            (0.0, 0.85, 0.25, 1.0),
            (0.25, 1.0, 0.75, 1.0),
            (0.75, 1.0, 1.0, 0.75),
            (1.0, 0.75, 0.75, 0.5),
            (0.35, 0.5, 0.75, 0.5),
            (0.75, 0.5, 1.0, 0.25),
            (1.0, 0.25, 0.75, 0.0),
            (0.75, 0.0, 0.25, 0.0),
            (0.25, 0.0, 0.0, 0.15),
        ],
        '4' => &[
            (0.75, 0.0, 0.75, 1.0),
            (0.75, 1.0, 0.0, 0.35),
            (0.0, 0.35, 1.0, 0.35),
        ],
        '6' => &[
            (0.85, 1.0, 0.3, 1.0),
            (0.3, 1.0, 0.0, 0.65),
            (0.0, 0.65, 0.0, 0.25),
            (0.0, 0.25, 0.25, 0.0),
            (0.25, 0.0, 0.75, 0.0),
            (0.75, 0.0, 1.0, 0.25),
            (1.0, 0.25, 0.75, 0.5),
            (0.75, 0.5, 0.0, 0.5),
        ],
        '7' => &[(0.0, 1.0, 1.0, 1.0), (1.0, 1.0, 0.35, 0.0)],
        '8' => &[
            (0.25, 0.5, 0.75, 0.5),
            (0.75, 0.5, 1.0, 0.75),
            (1.0, 0.75, 0.75, 1.0),
            (0.75, 1.0, 0.25, 1.0),
            (0.25, 1.0, 0.0, 0.75),
            (0.0, 0.75, 0.25, 0.5),
            (0.25, 0.5, 0.0, 0.25),
            (0.0, 0.25, 0.25, 0.0),
            (0.25, 0.0, 0.75, 0.0),
            (0.75, 0.0, 1.0, 0.25),
            (1.0, 0.25, 0.75, 0.5),
        ],
        '9' => &[
            (0.15, 0.0, 0.7, 0.0),
            (0.7, 0.0, 1.0, 0.35),
            (1.0, 0.35, 1.0, 0.75),
            (1.0, 0.75, 0.75, 1.0),
            (0.75, 1.0, 0.25, 1.0),
            (0.25, 1.0, 0.0, 0.75),
            (0.0, 0.75, 0.25, 0.5),
            (0.25, 0.5, 1.0, 0.5),
        ],
        '-' => &[(0.15, 0.5, 0.85, 0.5)],
        '_' => &[(0.0, 0.0, 1.0, 0.0)],
        '.' => &[(0.4, 0.0, 0.6, 0.0)],
        '+' => &[(0.15, 0.5, 0.85, 0.5), (0.5, 0.15, 0.5, 0.85)],
        '/' => &[(0.1, 0.0, 0.9, 1.0)],
        ' ' => &[],
        _ => &[
            (0.1, 0.1, 0.9, 0.1),
            (0.9, 0.1, 0.9, 0.9),
            (0.9, 0.9, 0.1, 0.9),
            (0.1, 0.9, 0.1, 0.1),
        ],
    }
}

// --- BOM & Centroid CSV generation and verification ---

mod assembly_check;
pub use assembly_check::{AssemblyVerificationReport, verify_assembly_csvs};

mod ipc_d356;
pub use ipc_d356::{
    IpcD356Options, IpcD356Record, IpcD356RecordKind, IpcD356VerificationReport, ParsedIpcD356,
    export_ipc_d356, parse_ipc_d356, verify_ipc_d356_against_drills, verify_ipc_d356_round_trip,
};

fn resolve_component_meta(
    board: &PcbBoard,
    schematic: Option<&Schematic>,
    placement: &FootprintPlacement,
) -> (String, String) {
    if let Some(sch) = schematic
        && let Some(comp) = sch.components.iter().find(|c| c.refdes == placement.refdes)
    {
        return (comp.footprint.clone(), comp.value.clone());
    }
    if let Some(meta) = board.component_metadata.get(&placement.refdes) {
        return (meta.footprint.clone(), meta.value.clone());
    }
    (format!("FP_{}P", placement.pads.len()), String::new())
}

fn csv_escape(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

fn layer_side_label(layer: Layer) -> &'static str {
    match layer {
        Layer::TopCopper => "Top",
        Layer::BottomCopper => "Bottom",
    }
}

fn generate_bom_csv(board: &PcbBoard, schematic: Option<&Schematic>) -> String {
    // Group by (footprint, value, side) in deterministic order
    let mut groups: BTreeMap<(String, String, &'static str), Vec<String>> = BTreeMap::new();
    for placement in &board.placements {
        let (footprint, value) = resolve_component_meta(board, schematic, placement);
        let side = layer_side_label(placement.side);
        groups
            .entry((footprint, value, side))
            .or_default()
            .push(placement.refdes.clone());
    }

    let mut out = String::from("Designators,Quantity,Footprint,Value,Layer\n");
    for ((footprint, value, side), mut refdes_list) in groups {
        refdes_list.sort();
        let designators = refdes_list.join(" ");
        let _ = writeln!(
            out,
            "{},{},{},{},{}",
            csv_escape(&designators),
            refdes_list.len(),
            csv_escape(&footprint),
            csv_escape(&value),
            side
        );
    }
    out
}

fn generate_centroid_csv(
    board: &PcbBoard,
    pads: &[ResolvedPad],
    schematic: Option<&Schematic>,
) -> String {
    let mut placements: Vec<&FootprintPlacement> = board.placements.iter().collect();
    placements.sort_by(|a, b| a.refdes.cmp(&b.refdes));

    let mut out =
        String::from("Designator,Footprint,Value,Mid X (mm),Mid Y (mm),Rotation (deg),Layer\n");
    for placement in placements {
        let (footprint, value) = resolve_component_meta(board, schematic, placement);
        let comp_pads: Vec<&ResolvedPad> = pads
            .iter()
            .filter(|p| p.pin_ref.refdes == placement.refdes)
            .collect();
        let (mid_x, mid_y) = if comp_pads.is_empty() {
            (placement.x_mm, placement.y_mm)
        } else {
            let (pmin, pmax) = component_pad_aabb(placement, &comp_pads);
            ((pmin[0] + pmax[0]) * 0.5, (pmin[1] + pmax[1]) * 0.5)
        };
        let _ = writeln!(
            out,
            "{},{},{},{:.4},{:.4},{:.1},{}",
            csv_escape(&placement.refdes),
            csv_escape(&footprint),
            csv_escape(&value),
            mid_x,
            mid_y,
            placement.rotation_deg,
            layer_side_label(placement.side),
        );
    }
    out
}

fn parse_csv_line(line: &str) -> Result<Vec<String>, EdaError> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    let mut in_quotes = false;
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ',' {
            fields.push(std::mem::take(&mut cur));
        } else {
            cur.push(ch);
        }
    }
    if in_quotes {
        return Err(EdaError::RoundTripMismatch {
            detail: format!("unterminated CSV quote in `{line}`"),
        });
    }
    fields.push(cur);
    Ok(fields)
}

fn verify_bom_and_centroid(
    board: &PcbBoard,
    bom_csv: &str,
    centroid_csv: &str,
) -> Result<(usize, usize), EdaError> {
    let expected_refdes: BTreeSet<&str> =
        board.placements.iter().map(|p| p.refdes.as_str()).collect();

    let mut bom_lines = bom_csv.lines();
    let bom_hdr = bom_lines
        .next()
        .ok_or_else(|| EdaError::RoundTripMismatch {
            detail: "bom.csv is empty".to_string(),
        })?;
    if bom_hdr != "Designators,Quantity,Footprint,Value,Layer" {
        return Err(EdaError::RoundTripMismatch {
            detail: format!("unexpected bom.csv header `{bom_hdr}`"),
        });
    }
    let mut bom_rows = 0usize;
    let mut bom_seen = BTreeSet::new();
    for line in bom_lines {
        if line.trim().is_empty() {
            continue;
        }
        let cols = parse_csv_line(line)?;
        if cols.len() != 5 {
            return Err(EdaError::RoundTripMismatch {
                detail: format!("bom.csv row has {} columns, expected 5", cols.len()),
            });
        }
        let qty: usize = cols[1].parse().map_err(|_| EdaError::RoundTripMismatch {
            detail: format!("invalid bom.csv quantity `{}`", cols[1]),
        })?;
        let names: Vec<&str> = cols[0].split_whitespace().collect();
        if names.len() != qty {
            return Err(EdaError::RoundTripMismatch {
                detail: format!(
                    "bom.csv quantity {qty} does not match designator count {}",
                    names.len()
                ),
            });
        }
        for name in names {
            if !bom_seen.insert(name.to_string()) {
                return Err(EdaError::RoundTripMismatch {
                    detail: format!("duplicate designator `{name}` in bom.csv"),
                });
            }
        }
        bom_rows += 1;
    }
    let bom_seen_refs: BTreeSet<&str> = bom_seen.iter().map(String::as_str).collect();
    if bom_seen_refs != expected_refdes {
        return Err(EdaError::RoundTripMismatch {
            detail: "bom.csv designators do not match board placements".to_string(),
        });
    }

    let mut cen_lines = centroid_csv.lines();
    let cen_hdr = cen_lines
        .next()
        .ok_or_else(|| EdaError::RoundTripMismatch {
            detail: "centroid.csv is empty".to_string(),
        })?;
    if cen_hdr != "Designator,Footprint,Value,Mid X (mm),Mid Y (mm),Rotation (deg),Layer" {
        return Err(EdaError::RoundTripMismatch {
            detail: format!("unexpected centroid.csv header `{cen_hdr}`"),
        });
    }
    let mut centroid_rows = 0usize;
    let mut cen_seen = BTreeSet::new();
    for line in cen_lines {
        if line.trim().is_empty() {
            continue;
        }
        let cols = parse_csv_line(line)?;
        if cols.len() != 7 {
            return Err(EdaError::RoundTripMismatch {
                detail: format!("centroid.csv row has {} columns, expected 7", cols.len()),
            });
        }
        let mx: f64 = cols[3].parse().map_err(|_| EdaError::RoundTripMismatch {
            detail: format!("invalid centroid Mid X `{}`", cols[3]),
        })?;
        let my: f64 = cols[4].parse().map_err(|_| EdaError::RoundTripMismatch {
            detail: format!("invalid centroid Mid Y `{}`", cols[4]),
        })?;
        let rot: f64 = cols[5].parse().map_err(|_| EdaError::RoundTripMismatch {
            detail: format!("invalid centroid Rotation `{}`", cols[5]),
        })?;
        if !mx.is_finite() || !my.is_finite() || !rot.is_finite() {
            return Err(EdaError::RoundTripMismatch {
                detail: format!("non-finite numeric field in centroid.csv row `{line}`"),
            });
        }
        if cols[6] != "Top" && cols[6] != "Bottom" {
            return Err(EdaError::RoundTripMismatch {
                detail: format!("invalid centroid Layer `{}`", cols[6]),
            });
        }
        if !cen_seen.insert(cols[0].clone()) {
            return Err(EdaError::RoundTripMismatch {
                detail: format!("duplicate designator `{}` in centroid.csv", cols[0]),
            });
        }
        centroid_rows += 1;
    }
    let cen_seen_refs: BTreeSet<&str> = cen_seen.iter().map(String::as_str).collect();
    if cen_seen_refs != expected_refdes {
        return Err(EdaError::RoundTripMismatch {
            detail: "centroid.csv designators do not match board placements".to_string(),
        });
    }

    Ok((bom_rows, centroid_rows))
}
