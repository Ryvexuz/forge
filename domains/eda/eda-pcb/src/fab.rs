use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use crate::board::{check_finite, check_pos_finite, Layer, PadLayers, PadShape, PcbBoard};
use crate::drc::{enforce_drc, DesignRules};
use crate::error::EdaError;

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
}

fn export_single_gerber(input: &LayerExportInput<'_>) -> Result<String, EdaError> {
    let mut apertures: BTreeMap<ApertureKey, u32> = BTreeMap::new();
    let mut keys = BTreeSet::new();

    for &(_, _, w) in &input.traces {
        check_pos_finite(w, "trace width_mm")?;
        keys.insert(ApertureKey::from_circle(w));
    }
    for &(_, shape) in &input.flashes {
        shape.validate("pad/via shape")?;
        keys.insert(ApertureKey::from_shape(shape));
    }

    for (next_d, k) in (10u32..).zip(keys) {
        apertures.insert(k, next_d);
    }

    let mut out = String::new();
    out.push_str("%FSLAX36Y36*%\n");
    out.push_str("%MOMM*%\n");
    out.push_str("%LPD*%\n");
    for (key, d_code) in &apertures {
        out.push_str(&key.format_add(*d_code));
    }
    out.push_str("G01*\n");

    let mut active_d: Option<u32> = None;

    for &(start, end, w) in &input.traces {
        let key = ApertureKey::from_circle(w);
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

    for &(center, shape) in &input.flashes {
        let key = ApertureKey::from_shape(shape);
        let d_code = apertures[&key];
        if active_d != Some(d_code) {
            let _ = writeln!(out, "D{d_code}*");
            active_d = Some(d_code);
        }
        let cx = encode_gerber_coord(center[0])?;
        let cy = encode_gerber_coord(center[1])?;
        let _ = writeln!(out, "X{cx}Y{cy}D03*");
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
        return Err(EdaError::invalid_input("outline", "edge below coordinate resolution"));
    }
    let points = [[0., 0.], [w, 0.], [w, h], [0., h], [0., 0.]];
    export_single_gerber(&LayerExportInput {
        traces: points.windows(2).map(|p| (&p[0], &p[1], 0.1)).collect(),
        flashes: Vec::new(),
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

    let mut top = LayerExportInput {
        traces: Vec::new(),
        flashes: Vec::new(),
    };
    let mut bottom = LayerExportInput {
        traces: Vec::new(),
        flashes: Vec::new(),
    };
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
            } else if let Some(add_body) = inner.strip_prefix("ADD") {
                let (d_code, shape) = parse_gerber_add(add_body, line_num)?;
                if apertures.insert(d_code, shape).is_some() {
                    return Err(EdaError::GerberFormat {
                        line: line_num,
                        detail: format!("duplicate aperture D{d_code}"),
                    });
                }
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
        if stmt == "M02" {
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
            let (nx, ny, d_op) =
                parse_gerber_coord_op(stmt, cur_x, cur_y, x_dec, y_dec, line_num)?;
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
                }
                2 => {}
                3 => {
                    primitives.push(GerberPrimitive::Flash {
                        center: [nx, ny],
                        shape,
                    });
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
    })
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
    let drill_err = verify_drills(&exp_drills, &drill.hits, tol_mm)?;

    max_err = max_err
        .max(top_d_err)
        .max(top_f_err)
        .max(bot_d_err)
        .max(bot_f_err)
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
                detail: format!(
                    "drill hit mismatch error {best_err:.6} mm > tol {tol_mm:.6} mm"
                ),
            });
        }
        used[idx] = true;
        max_err = max_err.max(best_err);
    }
    Ok(max_err)
}
