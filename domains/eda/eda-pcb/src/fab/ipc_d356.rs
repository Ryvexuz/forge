//! IPC-D-356A electrical test netlist export, strict parser, and verifiers.
//!
//! Fixed-column 80-byte ASCII test records (`317` for plated/unplated drilled
//! holes, `327` for surface-mount pads) with standard header (`C  `, `P  UNITS`,
//! `P  JOB`, `P  CODE 00`) and `999` EOF marker.
//!
//! Unit convention (matching this crate's contract):
//! - `P  UNITS CUST 0`: metric (`units_metric = true`), 1 unit = `0.001 mm` (max quantization error `0.0005 mm`).
//! - `P  UNITS CUST 1`: imperial (`units_metric = false`), 1 unit = `0.0001 in = 0.00254 mm` (max quantization error `0.00127 mm`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use super::{DrillHit, parse_excellon, verify_drills};
use crate::board::{Layer, PadLayers, PadShape, PcbBoard, check_finite, check_pos_finite};
use crate::error::EdaError;

const NO_CONNECT_NET: &str = "N/C";
const VIA_REFDES: &str = "VIA";
const NPTH_REFDES: &str = "NPTH";

const MAX_NET_LEN: usize = 14;
const MAX_REFDES_LEN: usize = 6;
const MAX_PIN_LEN: usize = 4;
const MAX_SYNTHETIC_INDEX: usize = 9999;

const MM_PER_UNIT_METRIC: f64 = 0.001;
const MM_PER_UNIT_IMPERIAL: f64 = 0.00254;
const MAX_COORD_UNITS: i64 = 999_999;
const MAX_DIM_UNITS: u32 = 9_999;

const MIN_RECORD_LEN: usize = 75;
const RECORD_LEN: usize = 80;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcD356Options {
    pub units_metric: bool,
    pub include_vias: bool,
    pub include_mounting_holes: bool,
    pub include_unconnected_pads: bool,
    pub board_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IpcD356RecordKind {
    ThroughHole,
    SurfaceMount,
    NonPlatedHole,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IpcD356Record {
    pub kind: IpcD356RecordKind,
    pub plated: bool,
    pub net_name: String,
    pub refdes: String,
    pub pin: String,
    pub mid_access: bool,
    pub drill_mm: Option<f64>,
    pub access_side: PadLayers,
    pub x_mm: f64,
    pub y_mm: f64,
    pub width_mm: f64,
    pub height_mm: f64,
    pub rotation_deg: u16,
    pub solder_mask_side: Option<Layer>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedIpcD356 {
    pub units_metric: bool,
    pub records: Vec<IpcD356Record>,
    pub net_names: BTreeSet<String>,
    pub comments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IpcD356VerificationReport {
    pub record_count: usize,
    pub net_count: usize,
    pub tht_pad_count: usize,
    pub smd_pad_count: usize,
    pub via_count: usize,
    pub npth_count: usize,
    pub max_coord_error_mm: f64,
}

fn mm_per_unit(units_metric: bool) -> f64 {
    if units_metric {
        MM_PER_UNIT_METRIC
    } else {
        MM_PER_UNIT_IMPERIAL
    }
}

fn invalid_input(context: &str, detail: impl Into<String>) -> EdaError {
    EdaError::invalid_input(context, detail)
}

fn mismatch(detail: impl Into<String>) -> EdaError {
    EdaError::RoundTripMismatch {
        detail: detail.into(),
    }
}

fn validate_tolerance(tol_mm: f64, context: &str) -> Result<(), EdaError> {
    check_finite(tol_mm, context)?;
    if tol_mm < 0.0 {
        return Err(invalid_input(
            context,
            format!("tolerance must be non-negative, got {tol_mm}"),
        ));
    }
    Ok(())
}

fn validate_ascii_field(
    value: &str,
    field: &str,
    max_len: usize,
    context: &str,
) -> Result<(), EdaError> {
    if value.is_empty() {
        return Err(invalid_input(context, format!("{field} cannot be empty")));
    }
    if value.len() > max_len {
        return Err(invalid_input(
            context,
            format!("{field} `{value}` exceeds IPC-D-356A limit of {max_len} characters"),
        ));
    }
    if value != value.trim() {
        return Err(invalid_input(
            context,
            format!("{field} `{value}` cannot have leading or trailing whitespace"),
        ));
    }
    if !value.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        return Err(invalid_input(
            context,
            format!("{field} `{value}` must contain printable ASCII characters only"),
        ));
    }
    Ok(())
}

fn validate_header_text(value: &str, field: &str, context: &str) -> Result<(), EdaError> {
    if !value.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        return Err(invalid_input(
            context,
            format!("{field} must contain printable ASCII characters only"),
        ));
    }
    Ok(())
}

fn encode_signed_coord(v_mm: f64, units_metric: bool, context: &str) -> Result<i64, EdaError> {
    check_finite(v_mm, context)?;
    let scaled = (v_mm / mm_per_unit(units_metric)).round();
    if !scaled.is_finite() || scaled.abs() > MAX_COORD_UNITS as f64 {
        return Err(invalid_input(
            context,
            format!(
                "coordinate {v_mm} mm exceeds IPC-D-356A +/-{MAX_COORD_UNITS} unit range"
            ),
        ));
    }
    Ok(scaled as i64)
}

fn encode_positive_dim(v_mm: f64, units_metric: bool, context: &str) -> Result<u32, EdaError> {
    check_pos_finite(v_mm, context)?;
    let scaled = (v_mm / mm_per_unit(units_metric)).round();
    if !scaled.is_finite() || scaled > MAX_DIM_UNITS as f64 {
        return Err(invalid_input(
            context,
            format!("dimension {v_mm} mm exceeds IPC-D-356A {MAX_DIM_UNITS} unit range"),
        ));
    }
    let units = scaled as i64;
    if units <= 0 {
        return Err(invalid_input(
            context,
            format!("dimension {v_mm} mm rounds to zero at IPC-D-356A resolution"),
        ));
    }
    Ok(units as u32)
}

fn sort_key_mm(v_mm: f64) -> i64 {
    (v_mm * 1_000_000.0).round() as i64
}

fn record_kind_rank(rec: &IpcD356Record) -> u8 {
    match rec.kind {
        IpcD356RecordKind::ThroughHole if rec.refdes == VIA_REFDES => 2,
        IpcD356RecordKind::ThroughHole => 0,
        IpcD356RecordKind::SurfaceMount => 1,
        IpcD356RecordKind::NonPlatedHole => 3,
    }
}

fn pad_shape_dims(shape: PadShape) -> (f64, f64) {
    match shape {
        PadShape::Circle { diameter_mm } => (diameter_mm, diameter_mm),
        PadShape::Rect {
            width_mm,
            height_mm,
        }
        | PadShape::Oblong {
            width_mm,
            height_mm,
        } => (width_mm, height_mm),
    }
}

fn mask_side_for_layers(layers: PadLayers) -> Option<Layer> {
    match layers {
        PadLayers::TopOnly => Some(Layer::TopCopper),
        PadLayers::BottomOnly => Some(Layer::BottomCopper),
        PadLayers::ThroughHole => None,
    }
}

fn collect_expected_records(
    board: &PcbBoard,
    options: &IpcD356Options,
    context: &str,
) -> Result<Vec<IpcD356Record>, EdaError> {
    validate_header_text(options.board_name.trim(), "board_name", context)?;

    let net_by_id: BTreeMap<_, &str> = board
        .netlist
        .nets
        .iter()
        .map(|n| (n.id, n.name.as_str()))
        .collect();

    for &net_name in net_by_id.values() {
        validate_ascii_field(net_name, "net_name", MAX_NET_LEN, context)?;
        if net_name == NO_CONNECT_NET {
            return Err(invalid_input(
                context,
                format!("net name `{NO_CONNECT_NET}` is reserved for unconnected pads"),
            ));
        }
    }

    let pads = board.resolved_pads()?;
    let mut records = Vec::new();

    for pad in pads {
        let net_name = match pad.net_id {
            Some(net_id) => net_by_id
                .get(&net_id)
                .copied()
                .ok_or_else(|| {
                    invalid_input(
                        context,
                        format!(
                            "pad `{}.{}` references unknown net id {}",
                            pad.pin_ref.refdes, pad.pin_ref.pin, net_id.0
                        ),
                    )
                })?
                .to_string(),
            None => {
                if !options.include_unconnected_pads {
                    continue;
                }
                NO_CONNECT_NET.to_string()
            }
        };

        validate_ascii_field(&pad.pin_ref.refdes, "refdes", MAX_REFDES_LEN, context)?;
        validate_ascii_field(&pad.pin_ref.pin, "pin", MAX_PIN_LEN, context)?;
        if pad.pin_ref.refdes == VIA_REFDES || pad.pin_ref.refdes == NPTH_REFDES {
            return Err(invalid_input(
                context,
                format!(
                    "placement refdes `{}` is reserved for IPC-D-356A synthetic records",
                    pad.pin_ref.refdes
                ),
            ));
        }

        let (width_mm, height_mm) = pad_shape_dims(pad.shape);
        let (kind, drill_mm) = match pad.drill_mm {
            Some(d) => {
                check_pos_finite(d, "pad.drill_mm")?;
                (IpcD356RecordKind::ThroughHole, Some(d))
            }
            None => {
                if pad.layers == PadLayers::ThroughHole {
                    return Err(invalid_input(
                        context,
                        format!(
                            "ThroughHole pad `{}.{}` is missing drill_mm",
                            pad.pin_ref.refdes, pad.pin_ref.pin
                        ),
                    ));
                }
                (IpcD356RecordKind::SurfaceMount, None)
            }
        };

        records.push(IpcD356Record {
            kind,
            plated: true,
            net_name,
            refdes: pad.pin_ref.refdes,
            pin: pad.pin_ref.pin,
            mid_access: false,
            drill_mm,
            access_side: pad.layers,
            x_mm: pad.x_mm,
            y_mm: pad.y_mm,
            width_mm,
            height_mm,
            rotation_deg: 0,
            solder_mask_side: mask_side_for_layers(pad.layers),
        });
    }

    if options.include_vias {
        if board.vias.len() > MAX_SYNTHETIC_INDEX {
            return Err(invalid_input(
                context,
                format!(
                    "via count {} exceeds IPC-D-356A 4-digit pin limit ({MAX_SYNTHETIC_INDEX})",
                    board.vias.len()
                ),
            ));
        }
        let mut sorted_vias = Vec::with_capacity(board.vias.len());
        for via in &board.vias {
            check_finite(via.x_mm, "via.x_mm")?;
            check_finite(via.y_mm, "via.y_mm")?;
            check_pos_finite(via.pad_diameter_mm, "via.pad_diameter_mm")?;
            check_pos_finite(via.drill_mm, "via.drill_mm")?;
            let net_name = net_by_id
                .get(&via.net_id)
                .copied()
                .ok_or_else(|| {
                    invalid_input(
                        context,
                        format!("via references unknown net id {}", via.net_id.0),
                    )
                })?;
            sorted_vias.push((net_name, via));
        }
        sorted_vias.sort_by_key(|(net_name, v)| {
            (
                *net_name,
                sort_key_mm(v.x_mm),
                sort_key_mm(v.y_mm),
                sort_key_mm(v.drill_mm),
                sort_key_mm(v.pad_diameter_mm),
            )
        });
        for (idx, (net_name, via)) in sorted_vias.into_iter().enumerate() {
            records.push(IpcD356Record {
                kind: IpcD356RecordKind::ThroughHole,
                plated: true,
                net_name: net_name.to_string(),
                refdes: VIA_REFDES.to_string(),
                pin: format!("{}", idx + 1),
                mid_access: false,
                drill_mm: Some(via.drill_mm),
                access_side: PadLayers::ThroughHole,
                x_mm: via.x_mm,
                y_mm: via.y_mm,
                width_mm: via.pad_diameter_mm,
                height_mm: via.pad_diameter_mm,
                rotation_deg: 0,
                solder_mask_side: None,
            });
        }
    }

    if options.include_mounting_holes {
        if board.mounting_holes.len() > MAX_SYNTHETIC_INDEX {
            return Err(invalid_input(
                context,
                format!(
                    "mounting hole count {} exceeds IPC-D-356A 4-digit pin limit ({MAX_SYNTHETIC_INDEX})",
                    board.mounting_holes.len()
                ),
            ));
        }
        let mut sorted_holes = Vec::with_capacity(board.mounting_holes.len());
        for hole in &board.mounting_holes {
            check_finite(hole.x_mm, "mounting_hole.x_mm")?;
            check_finite(hole.y_mm, "mounting_hole.y_mm")?;
            check_pos_finite(hole.drill_mm, "mounting_hole.drill_mm")?;
            sorted_holes.push(hole);
        }
        sorted_holes.sort_by_key(|h| {
            (
                sort_key_mm(h.x_mm),
                sort_key_mm(h.y_mm),
                sort_key_mm(h.drill_mm),
            )
        });
        for (idx, hole) in sorted_holes.into_iter().enumerate() {
            records.push(IpcD356Record {
                kind: IpcD356RecordKind::NonPlatedHole,
                plated: false,
                net_name: NO_CONNECT_NET.to_string(),
                refdes: NPTH_REFDES.to_string(),
                pin: format!("{}", idx + 1),
                mid_access: false,
                drill_mm: Some(hole.drill_mm),
                access_side: PadLayers::ThroughHole,
                x_mm: hole.x_mm,
                y_mm: hole.y_mm,
                width_mm: hole.drill_mm,
                height_mm: hole.drill_mm,
                rotation_deg: 0,
                solder_mask_side: None,
            });
        }
    }

    records.sort_by(|a, b| {
        (
            record_kind_rank(a),
            a.net_name.as_str(),
            a.refdes.as_str(),
            a.pin.len(),
            a.pin.as_str(),
            sort_key_mm(a.x_mm),
            sort_key_mm(a.y_mm),
            sort_key_mm(a.width_mm),
            sort_key_mm(a.height_mm),
            a.drill_mm.map(sort_key_mm),
        )
            .cmp(&(
                record_kind_rank(b),
                b.net_name.as_str(),
                b.refdes.as_str(),
                b.pin.len(),
                b.pin.as_str(),
                sort_key_mm(b.x_mm),
                sort_key_mm(b.y_mm),
                sort_key_mm(b.width_mm),
                sort_key_mm(b.height_mm),
                b.drill_mm.map(sort_key_mm),
            ))
    });

    Ok(records)
}

fn format_record(rec: &IpcD356Record, units_metric: bool) -> Result<String, EdaError> {
    let context = "export_ipc_d356";
    let rec_type = match rec.kind {
        IpcD356RecordKind::ThroughHole | IpcD356RecordKind::NonPlatedHole => "317",
        IpcD356RecordKind::SurfaceMount => "327",
    };
    let mid_char = if rec.mid_access { 'M' } else { ' ' };
    let drill_field = match (rec.kind, rec.drill_mm) {
        (IpcD356RecordKind::SurfaceMount, None) => "     ".to_string(),
        (IpcD356RecordKind::ThroughHole | IpcD356RecordKind::NonPlatedHole, Some(d)) => {
            let du = encode_positive_dim(d, units_metric, "drill_mm")?;
            format!("D{du:04}")
        }
        _ => {
            return Err(invalid_input(
                context,
                format!("inconsistent drill field for `{}.{}`", rec.refdes, rec.pin),
            ));
        }
    };
    let plate_char = if rec.plated { 'P' } else { 'U' };
    let access_code = match rec.access_side {
        PadLayers::ThroughHole => "A00",
        PadLayers::TopOnly => "A01",
        PadLayers::BottomOnly => "A02",
    };
    let x_u = encode_signed_coord(rec.x_mm, units_metric, "x_mm")?;
    let y_u = encode_signed_coord(rec.y_mm, units_metric, "y_mm")?;
    let x_sign = if x_u < 0 { '-' } else { '+' };
    let y_sign = if y_u < 0 { '-' } else { '+' };
    let w_u = encode_positive_dim(rec.width_mm, units_metric, "width_mm")?;
    let h_u = encode_positive_dim(rec.height_mm, units_metric, "height_mm")?;
    if rec.rotation_deg >= 360 {
        return Err(invalid_input(
            context,
            format!("rotation {} exceeds 359 degrees", rec.rotation_deg),
        ));
    }
    let mask_code = match rec.solder_mask_side {
        None => "S0",
        Some(Layer::TopCopper) => "S1",
        Some(Layer::BottomCopper) => "S2",
    };

    let line = format!(
        "{rec_type}{:<14}   {:<6}-{:<4}{mid_char}{drill_field}{plate_char}{access_code} X{x_sign}{:06}Y{y_sign}{:06}X{w_u:04}Y{h_u:04}R{:03} {mask_code}     ",
        rec.net_name,
        rec.refdes,
        rec.pin,
        x_u.unsigned_abs(),
        y_u.unsigned_abs(),
        rec.rotation_deg,
    );
    debug_assert_eq!(line.len(), RECORD_LEN);
    Ok(line)
}

/// Exports a deterministic IPC-D-356A electrical test netlist for `board`.
pub fn export_ipc_d356(board: &PcbBoard, options: &IpcD356Options) -> Result<String, EdaError> {
    let records = collect_expected_records(board, options, "export_ipc_d356")?;
    let unit_code = if options.units_metric { 0 } else { 1 };
    let job_name = match options.board_name.trim() {
        "" => "BOARD",
        name => name,
    };

    let mut out = String::new();
    let _ = writeln!(out, "C  IPC-D-356A Electrical Test Netlist");
    let _ = writeln!(out, "C  Generated by Broadsword eda-pcb");
    let _ = writeln!(out, "P  UNITS CUST {unit_code}");
    let _ = writeln!(out, "P  JOB {job_name}");
    let _ = writeln!(out, "P  CODE 00");
    for rec in &records {
        let line = format_record(rec, options.units_metric)?;
        out.push_str(&line);
        out.push('\n');
    }
    out.push_str("999\n");
    Ok(out)
}

fn parse_ascii_uint(s: &str, line_num: usize, field: &str) -> Result<u32, EdaError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid_input(
            "parse_ipc_d356",
            format!("line {line_num}: invalid unsigned integer in {field}: `{s}`"),
        ));
    }
    s.parse::<u32>().map_err(|_| {
        invalid_input(
            "parse_ipc_d356",
            format!("line {line_num}: overflow in {field}: `{s}`"),
        )
    })
}

fn parse_signed_coord(
    s: &str,
    axis: u8,
    units_metric: bool,
    line_num: usize,
) -> Result<f64, EdaError> {
    let bytes = s.as_bytes();
    if bytes.len() != 8 || bytes[0] != axis {
        return Err(invalid_input(
            "parse_ipc_d356",
            format!("line {line_num}: invalid coordinate field `{s}`"),
        ));
    }
    let sign = match bytes[1] {
        b'+' => 1.0,
        b'-' => -1.0,
        _ => {
            return Err(invalid_input(
                "parse_ipc_d356",
                format!("line {line_num}: missing +/- sign in coordinate field `{s}`"),
            ));
        }
    };
    let mag_str = &s[2..8];
    let mag = parse_ascii_uint(mag_str, line_num, "coordinate")?;
    if mag as i64 > MAX_COORD_UNITS {
        return Err(invalid_input(
            "parse_ipc_d356",
            format!("line {line_num}: coordinate `{s}` out of range"),
        ));
    }
    let mm = sign * (mag as f64) * mm_per_unit(units_metric);
    check_finite(mm, "parse_ipc_d356 coordinate")?;
    Ok(mm)
}

fn parse_positive_dim(
    s: &str,
    prefix: u8,
    units_metric: bool,
    line_num: usize,
    field: &str,
) -> Result<f64, EdaError> {
    let bytes = s.as_bytes();
    if bytes.len() != 5 || bytes[0] != prefix {
        return Err(invalid_input(
            "parse_ipc_d356",
            format!("line {line_num}: invalid {field} field `{s}`"),
        ));
    }
    let mag = parse_ascii_uint(&s[1..5], line_num, field)?;
    if mag == 0 {
        return Err(invalid_input(
            "parse_ipc_d356",
            format!("line {line_num}: {field} must be positive, got `{s}`"),
        ));
    }
    let mm = (mag as f64) * mm_per_unit(units_metric);
    check_pos_finite(mm, field)?;
    Ok(mm)
}

fn parse_record_line(line: &str, units_metric: bool, line_num: usize) -> Result<IpcD356Record, EdaError> {
    let err = |msg: String| invalid_input("parse_ipc_d356", format!("line {line_num}: {msg}"));
    if !line.is_ascii() {
        return Err(err("non-ASCII byte in test record".to_string()));
    }
    if line.len() < MIN_RECORD_LEN || line.len() > RECORD_LEN {
        return Err(err(format!(
            "expected record length {MIN_RECORD_LEN}..={RECORD_LEN}, got {}",
            line.len()
        )));
    }
    if line.len() > MIN_RECORD_LEN && !line[MIN_RECORD_LEN..].bytes().all(|b| b == b' ') {
        return Err(err("unexpected non-space trailing characters".to_string()));
    }

    let rec_type = &line[0..3];
    let net_name = line[3..17].trim_end();
    if net_name.is_empty() || net_name.starts_with(' ') {
        return Err(err("empty or leading-space net name".to_string()));
    }
    if &line[17..20] != "   " {
        return Err(err("expected 3 blank columns at 18..=20".to_string()));
    }
    let refdes = line[20..26].trim_end();
    if refdes.is_empty() || refdes.starts_with(' ') {
        return Err(err("empty or leading-space refdes".to_string()));
    }
    if &line[26..27] != "-" {
        return Err(err("expected '-' separator at column 27".to_string()));
    }
    let pin = line[27..31].trim_end();
    if pin.is_empty() || pin.starts_with(' ') {
        return Err(err("empty or leading-space pin".to_string()));
    }
    let mid_access = match &line[31..32] {
        "M" => true,
        " " => false,
        other => return Err(err(format!("invalid midpoint indicator `{other}`"))),
    };

    let drill_field = &line[32..37];
    let plate_field = &line[37..38];
    let plated = match plate_field {
        "P" => true,
        "U" => false,
        other => return Err(err(format!("invalid plating indicator `{other}`"))),
    };

    let (kind, drill_mm) = match rec_type {
        "317" => {
            let d_mm = parse_positive_dim(drill_field, b'D', units_metric, line_num, "drill")?;
            let kind = if plated {
                IpcD356RecordKind::ThroughHole
            } else {
                IpcD356RecordKind::NonPlatedHole
            };
            (kind, Some(d_mm))
        }
        "327" => {
            if drill_field != "     " {
                return Err(err(format!(
                    "SMD record 327 must not specify drill field, got `{drill_field}`"
                )));
            }
            if !plated {
                return Err(err("SMD record 327 must be plated ('P')".to_string()));
            }
            (IpcD356RecordKind::SurfaceMount, None)
        }
        _ => return Err(err(format!("unsupported record type `{rec_type}`"))),
    };

    let access_side = match &line[38..41] {
        "A00" => PadLayers::ThroughHole,
        "A01" => PadLayers::TopOnly,
        "A02" => PadLayers::BottomOnly,
        other => return Err(err(format!("invalid access side code `{other}`"))),
    };
    if &line[41..42] != " " {
        return Err(err("expected blank separator at column 42".to_string()));
    }

    let x_mm = parse_signed_coord(&line[42..50], b'X', units_metric, line_num)?;
    let y_mm = parse_signed_coord(&line[50..58], b'Y', units_metric, line_num)?;
    let width_mm = parse_positive_dim(&line[58..63], b'X', units_metric, line_num, "pad width")?;
    let height_mm = parse_positive_dim(&line[63..68], b'Y', units_metric, line_num, "pad height")?;

    let rot_field = &line[68..72];
    if rot_field.as_bytes()[0] != b'R' {
        return Err(err(format!("invalid rotation field `{rot_field}`")));
    }
    let rot_u = parse_ascii_uint(&rot_field[1..4], line_num, "rotation")?;
    if rot_u >= 360 {
        return Err(err(format!(
            "rotation {rot_u} out of range (expected 000..=359)"
        )));
    }
    let rotation_deg = rot_u as u16;

    if &line[72..73] != " " {
        return Err(err("expected blank separator at column 73".to_string()));
    }
    let solder_mask_side = match &line[73..75] {
        "S0" => None,
        "S1" => Some(Layer::TopCopper),
        "S2" => Some(Layer::BottomCopper),
        other => return Err(err(format!("invalid solder mask code `{other}`"))),
    };

    Ok(IpcD356Record {
        kind,
        plated,
        net_name: net_name.to_string(),
        refdes: refdes.to_string(),
        pin: pin.to_string(),
        mid_access,
        drill_mm,
        access_side,
        x_mm,
        y_mm,
        width_mm,
        height_mm,
        rotation_deg,
        solder_mask_side,
    })
}

/// Strictly parses an IPC-D-356A electrical test netlist.
pub fn parse_ipc_d356(input: &str) -> Result<ParsedIpcD356, EdaError> {
    if input.trim().is_empty() {
        return Err(invalid_input("parse_ipc_d356", "empty IPC-D-356A input"));
    }
    let bytes = input.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        if b == 0 {
            return Err(invalid_input(
                "parse_ipc_d356",
                format!("NUL byte at offset {i}"),
            ));
        }
        if b == b'\r' {
            if bytes.get(i + 1) != Some(&b'\n') {
                return Err(invalid_input(
                    "parse_ipc_d356",
                    format!("bare CR control character at offset {i}"),
                ));
            }
            continue;
        }
        if (b < 0x20 && b != b'\n') || b == 0x7f {
            return Err(invalid_input(
                "parse_ipc_d356",
                format!("control character 0x{b:02x} at offset {i}"),
            ));
        }
    }

    let mut units_metric: Option<bool> = None;
    let mut seen_eof = false;
    let mut seen_records = false;
    let mut comments = Vec::new();
    let mut records = Vec::new();
    let mut net_names = BTreeSet::new();
    let mut seen_pins: BTreeMap<(String, String), String> = BTreeMap::new();

    for (idx, raw_line) in input.split('\n').enumerate() {
        let line_num = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        if seen_eof {
            return Err(invalid_input(
                "parse_ipc_d356",
                format!("line {line_num}: unexpected content after 999 EOF marker: `{line}`"),
            ));
        }
        if line == "999" {
            seen_eof = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("C  ") {
            comments.push(rest.trim_end().to_string());
            continue;
        }
        if line == "C" || line == "C " {
            comments.push(String::new());
            continue;
        }
        if line.starts_with("P  UNITS") {
            if seen_records {
                return Err(invalid_input(
                    "parse_ipc_d356",
                    format!("line {line_num}: P  UNITS must appear before test records"),
                ));
            }
            if units_metric.is_some() {
                return Err(invalid_input(
                    "parse_ipc_d356",
                    format!("line {line_num}: duplicate P  UNITS directive"),
                ));
            }
            match line.trim_end() {
                "P  UNITS CUST 0" => units_metric = Some(true),
                "P  UNITS CUST 1" => units_metric = Some(false),
                other => {
                    return Err(invalid_input(
                        "parse_ipc_d356",
                        format!("line {line_num}: invalid units directive `{other}`"),
                    ));
                }
            }
            continue;
        }
        if let Some(job) = line.strip_prefix("P  JOB ") {
            if seen_records {
                return Err(invalid_input(
                    "parse_ipc_d356",
                    format!("line {line_num}: P  JOB must appear before test records"),
                ));
            }
            validate_header_text(job, "P  JOB", "parse_ipc_d356")?;
            continue;
        }
        if let Some(code) = line.strip_prefix("P  CODE ") {
            if seen_records {
                return Err(invalid_input(
                    "parse_ipc_d356",
                    format!("line {line_num}: P  CODE must appear before test records"),
                ));
            }
            let code_trimmed = code.trim_end();
            if code_trimmed.len() != 2 || !code_trimmed.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid_input(
                    "parse_ipc_d356",
                    format!("line {line_num}: invalid P  CODE `{code_trimmed}`"),
                ));
            }
            continue;
        }
        if line.starts_with("317") || line.starts_with("327") {
            let Some(metric) = units_metric else {
                return Err(invalid_input(
                    "parse_ipc_d356",
                    format!("line {line_num}: test record appears before P  UNITS header"),
                ));
            };
            let rec = parse_record_line(line, metric, line_num)?;
            if rec.refdes != VIA_REFDES && rec.refdes != NPTH_REFDES {
                let key = (rec.refdes.clone(), rec.pin.clone());
                if let Some(prev_net) = seen_pins.insert(key, rec.net_name.clone()) {
                    if prev_net != rec.net_name {
                        return Err(invalid_input(
                            "parse_ipc_d356",
                            format!(
                                "line {line_num}: conflicting net names `{prev_net}` vs `{}` for `{}.{}`",
                                rec.net_name, rec.refdes, rec.pin
                            ),
                        ));
                    }
                    return Err(invalid_input(
                        "parse_ipc_d356",
                        format!(
                            "line {line_num}: duplicate pin `{}.{}`",
                            rec.refdes, rec.pin
                        ),
                    ));
                }
            }
            if rec.net_name != NO_CONNECT_NET {
                net_names.insert(rec.net_name.clone());
            }
            seen_records = true;
            records.push(rec);
            continue;
        }

        return Err(invalid_input(
            "parse_ipc_d356",
            format!("line {line_num}: unrecognized IPC-D-356A line `{line}`"),
        ));
    }

    let Some(units_metric) = units_metric else {
        return Err(invalid_input(
            "parse_ipc_d356",
            "missing required P  UNITS header",
        ));
    };
    if !seen_eof {
        return Err(invalid_input(
            "parse_ipc_d356",
            "missing required 999 EOF marker",
        ));
    }

    Ok(ParsedIpcD356 {
        units_metric,
        records,
        net_names,
        comments,
    })
}

fn record_geometry_error(expected: &IpcD356Record, actual: &IpcD356Record) -> Option<f64> {
    if expected.kind != actual.kind
        || expected.plated != actual.plated
        || expected.net_name != actual.net_name
        || expected.mid_access != actual.mid_access
        || expected.access_side != actual.access_side
        || expected.rotation_deg != actual.rotation_deg
        || expected.solder_mask_side != actual.solder_mask_side
    {
        return None;
    }
    let drill_err = match (expected.drill_mm, actual.drill_mm) {
        (Some(ed), Some(ad)) => (ed - ad).abs(),
        (None, None) => 0.0,
        _ => return None,
    };
    let err = (expected.x_mm - actual.x_mm)
        .abs()
        .max((expected.y_mm - actual.y_mm).abs())
        .max((expected.width_mm - actual.width_mm).abs())
        .max((expected.height_mm - actual.height_mm).abs())
        .max(drill_err);
    Some(err)
}

fn match_unordered_records(
    label: &str,
    expected: &[&IpcD356Record],
    actual: &[&IpcD356Record],
    coord_tol_mm: f64,
) -> Result<f64, EdaError> {
    if expected.len() != actual.len() {
        return Err(mismatch(format!(
            "{label} record count mismatch: expected {}, got {}",
            expected.len(),
            actual.len()
        )));
    }
    let mut used = vec![false; actual.len()];
    let mut max_err = 0.0f64;
    for exp in expected {
        let mut best_idx = None;
        let mut best_err = f64::INFINITY;
        for (i, act) in actual.iter().enumerate() {
            if used[i] {
                continue;
            }
            if let Some(err) = record_geometry_error(exp, act)
                && err < best_err
            {
                best_err = err;
                best_idx = Some(i);
            }
        }
        let Some(idx) = best_idx else {
            return Err(mismatch(format!(
                "missing or mismatched {label} record for net `{}` at ({:.4}, {:.4})",
                exp.net_name, exp.x_mm, exp.y_mm
            )));
        };
        if best_err > coord_tol_mm {
            return Err(mismatch(format!(
                "{label} coordinate/dimension error {best_err:.6} mm > tol {coord_tol_mm:.6} mm at ({:.4}, {:.4})",
                exp.x_mm, exp.y_mm
            )));
        }
        used[idx] = true;
        max_err = max_err.max(best_err);
    }
    Ok(max_err)
}

/// Verifies an IPC-D-356A netlist against `board` and `options` within `coord_tol_mm`.
pub fn verify_ipc_d356_round_trip(
    board: &PcbBoard,
    ipc_text: &str,
    options: &IpcD356Options,
    coord_tol_mm: f64,
) -> Result<IpcD356VerificationReport, EdaError> {
    validate_tolerance(coord_tol_mm, "verify_ipc_d356_round_trip coord_tol_mm")?;
    let parsed = parse_ipc_d356(ipc_text)?;
    if parsed.units_metric != options.units_metric {
        return Err(mismatch(format!(
            "units mismatch: expected units_metric={}, got {}",
            options.units_metric, parsed.units_metric
        )));
    }

    let expected = collect_expected_records(board, options, "verify_ipc_d356_round_trip")?;
    if expected.len() != parsed.records.len() {
        return Err(mismatch(format!(
            "record count mismatch: expected {}, got {}",
            expected.len(),
            parsed.records.len()
        )));
    }

    let mut expected_nets = BTreeSet::new();
    let mut exp_pads: BTreeMap<(&str, &str), &IpcD356Record> = BTreeMap::new();
    let mut exp_vias = Vec::new();
    let mut exp_npth = Vec::new();
    let mut tht_pad_count = 0usize;
    let mut smd_pad_count = 0usize;

    for rec in &expected {
        if rec.net_name != NO_CONNECT_NET {
            expected_nets.insert(rec.net_name.as_str());
        }
        if rec.refdes == VIA_REFDES {
            exp_vias.push(rec);
        } else if rec.refdes == NPTH_REFDES {
            exp_npth.push(rec);
        } else {
            match rec.kind {
                IpcD356RecordKind::ThroughHole => tht_pad_count += 1,
                IpcD356RecordKind::SurfaceMount => smd_pad_count += 1,
                IpcD356RecordKind::NonPlatedHole => {}
            }
            exp_pads.insert((rec.refdes.as_str(), rec.pin.as_str()), rec);
        }
    }

    let mut act_vias = Vec::new();
    let mut act_npth = Vec::new();
    let mut max_err = 0.0f64;

    for act in &parsed.records {
        if act.refdes == VIA_REFDES {
            act_vias.push(act);
            continue;
        }
        if act.refdes == NPTH_REFDES {
            act_npth.push(act);
            continue;
        }
        let Some(exp) = exp_pads.remove(&(act.refdes.as_str(), act.pin.as_str())) else {
            return Err(mismatch(format!(
                "unexpected pad record `{}.{}`",
                act.refdes, act.pin
            )));
        };
        let Some(err) = record_geometry_error(exp, act) else {
            return Err(mismatch(format!(
                "attribute/net mismatch for pad `{}.{}` (expected net `{}`, got `{}`)",
                act.refdes, act.pin, exp.net_name, act.net_name
            )));
        };
        if err > coord_tol_mm {
            return Err(mismatch(format!(
                "pad `{}.{}` coordinate/dimension error {err:.6} mm > tol {coord_tol_mm:.6} mm",
                act.refdes, act.pin
            )));
        }
        max_err = max_err.max(err);
    }

    if let Some(((refdes, pin), _)) = exp_pads.into_iter().next() {
        return Err(mismatch(format!("missing pad record `{refdes}.{pin}`")));
    }

    let via_err = match_unordered_records("VIA", &exp_vias, &act_vias, coord_tol_mm)?;
    let npth_err = match_unordered_records("NPTH", &exp_npth, &act_npth, coord_tol_mm)?;
    max_err = max_err.max(via_err).max(npth_err);

    let parsed_nets_ref: BTreeSet<&str> = parsed.net_names.iter().map(String::as_str).collect();
    if expected_nets != parsed_nets_ref {
        return Err(mismatch(format!(
            "net set mismatch: expected {expected_nets:?}, got {parsed_nets_ref:?}"
        )));
    }

    Ok(IpcD356VerificationReport {
        record_count: parsed.records.len(),
        net_count: parsed.net_names.len(),
        tht_pad_count,
        smd_pad_count,
        via_count: act_vias.len(),
        npth_count: act_npth.len(),
        max_coord_error_mm: max_err,
    })
}

/// Verifies all drilled holes in `ipc_text` against metric Excellon PTH/NPTH drill files.
/// Returns the total number of matched holes (PTH + NPTH).
pub fn verify_ipc_d356_against_drills(
    ipc_text: &str,
    pth_drill: &str,
    npth_drill: Option<&str>,
    coord_tol_mm: f64,
) -> Result<usize, EdaError> {
    validate_tolerance(coord_tol_mm, "verify_ipc_d356_against_drills coord_tol_mm")?;
    let parsed = parse_ipc_d356(ipc_text)?;
    let pth_parsed = parse_excellon(pth_drill)?;
    if !pth_parsed.unit_mm {
        return Err(mismatch("PTH Excellon drill file must be metric"));
    }

    let mut ipc_pth = Vec::new();
    let mut ipc_npth = Vec::new();
    for rec in &parsed.records {
        if let Some(diameter_mm) = rec.drill_mm {
            let hit = DrillHit {
                x_mm: rec.x_mm,
                y_mm: rec.y_mm,
                diameter_mm,
            };
            if rec.plated {
                ipc_pth.push(hit);
            } else {
                ipc_npth.push(hit);
            }
        }
    }

    verify_drills(&ipc_pth, &pth_parsed.hits, coord_tol_mm)?;

    match npth_drill {
        Some(npth_text) => {
            let npth_parsed = parse_excellon(npth_text)?;
            if !npth_parsed.unit_mm {
                return Err(mismatch("NPTH Excellon drill file must be metric"));
            }
            verify_drills(&ipc_npth, &npth_parsed.hits, coord_tol_mm)?;
        }
        None if !ipc_npth.is_empty() => {
            return Err(mismatch(format!(
                "IPC-D-356A contains {} NPTH hole(s) but no NPTH drill file was provided",
                ipc_npth.len()
            )));
        }
        None => {}
    }

    Ok(ipc_pth.len() + ipc_npth.len())
}
