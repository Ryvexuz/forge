use std::fmt::Write as _;

use crate::error::CamError;
use crate::toolpath::{DrillRetractMode, ToolMove, Toolpath};

const MAX_GCODE_BYTES: usize = 16 * 1024 * 1024;
const MAX_GCODE_MOVES: usize = 262_144;
const ARC_RADIUS_TOL_MM: f64 = 1e-3;

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedGcodeProgram {
    pub metric_mm: bool,
    pub absolute_mode: bool,
    pub has_program_end: bool,
    pub spindle_rpm: Option<u32>,
    pub moves: Vec<ToolMove>,
    pub line_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MotionMode {
    Rapid,
    Linear,
    ArcCw,
    ArcCcw,
    DrillStandard,
    DrillPeck,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ExportCycleState {
    Standard {
        z: f64,
        retract_z: f64,
        feed: f64,
        retract_mode: DrillRetractMode,
    },
    Peck {
        z: f64,
        retract_z: f64,
        peck_q: f64,
        feed: f64,
        retract_mode: DrillRetractMode,
    },
}

fn cz(v: f64) -> f64 {
    if v.abs() < 5e-6 { 0.0 } else { v }
}

pub fn export_gcode_rs274(toolpath: &Toolpath) -> Result<String, CamError> {
    if toolpath.tool.tool_number == 0
        || !toolpath.tool.diameter_mm.is_finite()
        || toolpath.tool.diameter_mm <= 0.0
    {
        return Err(CamError::invalid_input(
            "export_gcode_rs274",
            "invalid tool specification",
        ));
    }
    if !toolpath.safe_z_mm.is_finite() || toolpath.safe_z_mm <= toolpath.stock.top_z {
        return Err(CamError::invalid_input(
            "export_gcode_rs274",
            "safe_z_mm must be finite and > stock.top_z",
        ));
    }
    if toolpath.moves.is_empty() {
        return Err(CamError::invalid_input(
            "export_gcode_rs274",
            "toolpath contains no moves",
        ));
    }
    if toolpath.moves.len() > MAX_GCODE_MOVES {
        return Err(CamError::resource_limit(format!(
            "toolpath move count {} exceeds {MAX_GCODE_MOVES}",
            toolpath.moves.len()
        )));
    }

    let mut out = String::with_capacity(toolpath.moves.len() * 36 + 128);
    out.push_str("%\n");
    out.push_str("(BROADSWORD CAM RS-274)\n");
    out.push_str("G21\n");
    out.push_str("G90\n");
    out.push_str("G17\n");
    let _ = writeln!(out, "T{} M06", toolpath.tool.tool_number);

    let mut has_spindle_on = false;
    let mut has_spindle_off = false;
    let mut has_program_end = false;
    let mut active_cycle: Option<ExportCycleState> = None;
    let mut cur_x = 0.0_f64;
    let mut cur_y = 0.0_f64;

    for (idx, mv) in toolpath.moves.iter().enumerate() {
        match *mv {
            ToolMove::SpindleOn { rpm } => {
                if active_cycle.take().is_some() {
                    out.push_str("G80\n");
                }
                if rpm == 0 {
                    return Err(CamError::invalid_input(
                        "export_gcode_rs274",
                        "spindle_rpm must be > 0",
                    ));
                }
                has_spindle_on = true;
                let _ = writeln!(out, "M03 S{rpm}");
            }
            ToolMove::Rapid { x, y, z } => {
                if active_cycle.take().is_some() {
                    out.push_str("G80\n");
                }
                if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                    return Err(CamError::non_finite(format!("move {idx} Rapid")));
                }
                let _ = writeln!(out, "G00 X{:.5} Y{:.5} Z{:.5}", cz(x), cz(y), cz(z));
                cur_x = x;
                cur_y = y;
            }
            ToolMove::Linear { x, y, z, feed } => {
                if active_cycle.take().is_some() {
                    out.push_str("G80\n");
                }
                if !x.is_finite() || !y.is_finite() || !z.is_finite() || !feed.is_finite() {
                    return Err(CamError::non_finite(format!("move {idx} Linear")));
                }
                if feed <= 0.0 {
                    return Err(CamError::invalid_input(
                        "export_gcode_rs274",
                        format!("move {idx} Linear feed must be > 0"),
                    ));
                }
                let _ = writeln!(
                    out,
                    "G01 X{:.5} Y{:.5} Z{:.5} F{:.3}",
                    cz(x),
                    cz(y),
                    cz(z),
                    feed
                );
                cur_x = x;
                cur_y = y;
            }
            ToolMove::ArcCw {
                x,
                y,
                z,
                i,
                j,
                feed,
            } => {
                if active_cycle.take().is_some() {
                    out.push_str("G80\n");
                }
                validate_arc_move(idx, cur_x, cur_y, x, y, z, i, j, feed)?;
                let _ = writeln!(
                    out,
                    "G02 X{:.5} Y{:.5} Z{:.5} I{:.5} J{:.5} F{:.3}",
                    cz(x),
                    cz(y),
                    cz(z),
                    cz(i),
                    cz(j),
                    feed
                );
                cur_x = x;
                cur_y = y;
            }
            ToolMove::ArcCcw {
                x,
                y,
                z,
                i,
                j,
                feed,
            } => {
                if active_cycle.take().is_some() {
                    out.push_str("G80\n");
                }
                validate_arc_move(idx, cur_x, cur_y, x, y, z, i, j, feed)?;
                let _ = writeln!(
                    out,
                    "G03 X{:.5} Y{:.5} Z{:.5} I{:.5} J{:.5} F{:.3}",
                    cz(x),
                    cz(y),
                    cz(z),
                    cz(i),
                    cz(j),
                    feed
                );
                cur_x = x;
                cur_y = y;
            }
            ToolMove::DrillStandard {
                x,
                y,
                z,
                retract_z,
                retract_mode,
                feed,
            } => {
                if !x.is_finite()
                    || !y.is_finite()
                    || !z.is_finite()
                    || !retract_z.is_finite()
                    || !feed.is_finite()
                {
                    return Err(CamError::non_finite(format!("move {idx} DrillStandard")));
                }
                if feed <= 0.0 {
                    return Err(CamError::invalid_input(
                        "export_gcode_rs274",
                        format!("move {idx} DrillStandard feed must be > 0"),
                    ));
                }
                if retract_z <= z {
                    return Err(CamError::invalid_input(
                        "export_gcode_rs274",
                        format!("move {idx} DrillStandard retract_z={retract_z} must be > z={z}"),
                    ));
                }
                let want = ExportCycleState::Standard {
                    z,
                    retract_z,
                    feed,
                    retract_mode,
                };
                if active_cycle == Some(want) {
                    let _ = writeln!(out, "X{:.5} Y{:.5}", cz(x), cz(y));
                } else {
                    let g_ret = match retract_mode {
                        DrillRetractMode::InitialLevel => "G98",
                        DrillRetractMode::RPlane => "G99",
                    };
                    let _ = writeln!(
                        out,
                        "{g_ret} G81 X{:.5} Y{:.5} Z{:.5} R{:.5} F{:.3}",
                        cz(x),
                        cz(y),
                        cz(z),
                        cz(retract_z),
                        feed
                    );
                    active_cycle = Some(want);
                }
                cur_x = x;
                cur_y = y;
            }
            ToolMove::DrillPeck {
                x,
                y,
                z,
                retract_z,
                peck_q,
                retract_mode,
                feed,
            } => {
                if !x.is_finite()
                    || !y.is_finite()
                    || !z.is_finite()
                    || !retract_z.is_finite()
                    || !peck_q.is_finite()
                    || !feed.is_finite()
                {
                    return Err(CamError::non_finite(format!("move {idx} DrillPeck")));
                }
                if feed <= 0.0 {
                    return Err(CamError::invalid_input(
                        "export_gcode_rs274",
                        format!("move {idx} DrillPeck feed must be > 0"),
                    ));
                }
                if peck_q <= 0.0 {
                    return Err(CamError::invalid_input(
                        "export_gcode_rs274",
                        format!("move {idx} DrillPeck peck_q must be > 0"),
                    ));
                }
                if retract_z <= z {
                    return Err(CamError::invalid_input(
                        "export_gcode_rs274",
                        format!("move {idx} DrillPeck retract_z={retract_z} must be > z={z}"),
                    ));
                }
                let want = ExportCycleState::Peck {
                    z,
                    retract_z,
                    peck_q,
                    feed,
                    retract_mode,
                };
                if active_cycle == Some(want) {
                    let _ = writeln!(out, "X{:.5} Y{:.5}", cz(x), cz(y));
                } else {
                    let g_ret = match retract_mode {
                        DrillRetractMode::InitialLevel => "G98",
                        DrillRetractMode::RPlane => "G99",
                    };
                    let _ = writeln!(
                        out,
                        "{g_ret} G83 X{:.5} Y{:.5} Z{:.5} R{:.5} Q{:.5} F{:.3}",
                        cz(x),
                        cz(y),
                        cz(z),
                        cz(retract_z),
                        cz(peck_q),
                        feed
                    );
                    active_cycle = Some(want);
                }
                cur_x = x;
                cur_y = y;
            }
            ToolMove::CycleCancel => {
                active_cycle = None;
                out.push_str("G80\n");
            }
            ToolMove::SpindleOff => {
                if active_cycle.take().is_some() {
                    out.push_str("G80\n");
                }
                has_spindle_off = true;
                out.push_str("M05\n");
            }
            ToolMove::ProgramEnd => {
                if active_cycle.take().is_some() {
                    out.push_str("G80\n");
                }
                has_program_end = true;
                out.push_str("M30\n");
            }
        }
    }

    if !has_spindle_on {
        return Err(CamError::invalid_input(
            "export_gcode_rs274",
            "toolpath missing SpindleOn move",
        ));
    }
    if !has_spindle_off {
        out.push_str("M05\n");
    }
    if !has_program_end {
        out.push_str("M30\n");
    }
    out.push_str("%\n");
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn validate_arc_move(
    idx: usize,
    cur_x: f64,
    cur_y: f64,
    x: f64,
    y: f64,
    z: f64,
    i: f64,
    j: f64,
    feed: f64,
) -> Result<(), CamError> {
    if !x.is_finite()
        || !y.is_finite()
        || !z.is_finite()
        || !i.is_finite()
        || !j.is_finite()
        || !feed.is_finite()
    {
        return Err(CamError::non_finite(format!("move {idx} Arc")));
    }
    if feed <= 0.0 {
        return Err(CamError::invalid_input(
            "export_gcode_rs274",
            format!("move {idx} Arc feed must be > 0"),
        ));
    }
    let cx = cur_x + i;
    let cy = cur_y + j;
    let r_start = i.hypot(j);
    let r_end = (x - cx).hypot(y - cy);
    if r_start <= 1e-6 || (r_start - r_end).abs() > ARC_RADIUS_TOL_MM {
        return Err(CamError::invalid_input(
            "export_gcode_rs274",
            format!("move {idx} arc radius mismatch r_start={r_start:.6} r_end={r_end:.6}"),
        ));
    }
    Ok(())
}

pub fn parse_gcode_rs274(input: &str) -> Result<ParsedGcodeProgram, CamError> {
    if input.len() > MAX_GCODE_BYTES {
        return Err(CamError::resource_limit(format!(
            "G-code {} bytes exceeds limit {MAX_GCODE_BYTES}",
            input.len()
        )));
    }
    if input.contains('\0') {
        return Err(CamError::GcodeFormat {
            line: 1,
            detail: "NUL byte in G-code input".to_string(),
        });
    }
    if input.trim().is_empty() {
        return Err(CamError::GcodeFormat {
            line: 1,
            detail: "empty G-code program".to_string(),
        });
    }

    let mut metric_mm = false;
    let mut absolute_mode = false;
    let mut has_program_end = false;
    let mut spindle_on = false;
    let mut spindle_rpm: Option<u32> = None;
    let mut modal_motion: Option<MotionMode> = None;
    let mut modal_feed: Option<f64> = None;
    let mut modal_retract_mode = DrillRetractMode::InitialLevel;
    let mut cycle_initial_z: Option<f64> = None;
    let mut cycle_z: Option<f64> = None;
    let mut cycle_r: Option<f64> = None;
    let mut cycle_q: Option<f64> = None;
    let mut cur_x = 0.0_f64;
    let mut cur_y = 0.0_f64;
    let mut cur_z = 0.0_f64;
    let mut moves = Vec::new();
    let mut line_count = 0usize;

    for (idx, raw_line) in input.lines().enumerate() {
        let line_num = idx + 1;
        line_count = line_num;
        let stripped = strip_gcode_comments(raw_line, line_num)?;
        let trimmed = stripped.trim();
        if trimmed.is_empty() || trimmed == "%" {
            continue;
        }
        if has_program_end {
            return Err(CamError::GcodeFormat {
                line: line_num,
                detail: "unexpected command after M30 program end".to_string(),
            });
        }

        let words = tokenize_rs274_words(trimmed, line_num)?;
        if words.is_empty() {
            continue;
        }

        let mut line_motion: Option<MotionMode> = None;
        let mut line_cycle_cancel = false;
        let mut x_word: Option<f64> = None;
        let mut y_word: Option<f64> = None;
        let mut z_word: Option<f64> = None;
        let mut i_word: Option<f64> = None;
        let mut j_word: Option<f64> = None;
        let mut r_word: Option<f64> = None;
        let mut q_word: Option<f64> = None;
        let mut s_word: Option<u32> = None;
        let mut m_cmds: Vec<u32> = Vec::new();

        for (letter, num_str) in words {
            match letter {
                'N' => {
                    let _ = parse_u32_word(num_str, 'N', line_num)?;
                }
                'G' => {
                    let code = parse_u32_word(num_str, 'G', line_num)?;
                    match code {
                        0 => set_line_motion(&mut line_motion, MotionMode::Rapid, line_num)?,
                        1 => set_line_motion(&mut line_motion, MotionMode::Linear, line_num)?,
                        2 => set_line_motion(&mut line_motion, MotionMode::ArcCw, line_num)?,
                        3 => set_line_motion(&mut line_motion, MotionMode::ArcCcw, line_num)?,
                        17 => {}
                        20 => {
                            return Err(CamError::GcodeFormat {
                                line: line_num,
                                detail: "G20 inch mode is unsupported; G21 metric required"
                                    .to_string(),
                            });
                        }
                        21 => metric_mm = true,
                        80 => {
                            if line_cycle_cancel {
                                return Err(CamError::GcodeFormat {
                                    line: line_num,
                                    detail: "duplicate G80 on line".to_string(),
                                });
                            }
                            line_cycle_cancel = true;
                        }
                        81 => {
                            set_line_motion(&mut line_motion, MotionMode::DrillStandard, line_num)?
                        }
                        83 => set_line_motion(&mut line_motion, MotionMode::DrillPeck, line_num)?,
                        90 => absolute_mode = true,
                        91 => {
                            return Err(CamError::GcodeFormat {
                                line: line_num,
                                detail:
                                    "G91 incremental mode is unsupported; G90 absolute required"
                                        .to_string(),
                            });
                        }
                        98 => modal_retract_mode = DrillRetractMode::InitialLevel,
                        99 => modal_retract_mode = DrillRetractMode::RPlane,
                        other => {
                            return Err(CamError::GcodeFormat {
                                line: line_num,
                                detail: format!("unsupported G-code G{other:02}"),
                            });
                        }
                    }
                }
                'M' => {
                    let code = parse_u32_word(num_str, 'M', line_num)?;
                    m_cmds.push(code);
                }
                'T' => {
                    let t = parse_u32_word(num_str, 'T', line_num)?;
                    if t == 0 {
                        return Err(CamError::GcodeFormat {
                            line: line_num,
                            detail: "T tool number must be >= 1".to_string(),
                        });
                    }
                }
                'S' => {
                    if s_word.is_some() {
                        return Err(CamError::GcodeFormat {
                            line: line_num,
                            detail: "duplicate S word on line".to_string(),
                        });
                    }
                    let val = parse_f64_word(num_str, 'S', line_num)?;
                    if val <= 0.0 || val > u32::MAX as f64 {
                        return Err(CamError::GcodeFormat {
                            line: line_num,
                            detail: format!("invalid spindle speed S{val}"),
                        });
                    }
                    let rpm = val.round() as u32;
                    if rpm == 0 {
                        return Err(CamError::GcodeFormat {
                            line: line_num,
                            detail: "spindle speed S must be > 0".to_string(),
                        });
                    }
                    s_word = Some(rpm);
                    spindle_rpm = Some(rpm);
                }
                'F' => {
                    let f = parse_f64_word(num_str, 'F', line_num)?;
                    if f <= 0.0 {
                        return Err(CamError::GcodeFormat {
                            line: line_num,
                            detail: format!("feedrate F{f} must be > 0"),
                        });
                    }
                    modal_feed = Some(f);
                }
                'X' => set_unique_coord(&mut x_word, num_str, 'X', line_num)?,
                'Y' => set_unique_coord(&mut y_word, num_str, 'Y', line_num)?,
                'Z' => set_unique_coord(&mut z_word, num_str, 'Z', line_num)?,
                'I' => set_unique_coord(&mut i_word, num_str, 'I', line_num)?,
                'J' => set_unique_coord(&mut j_word, num_str, 'J', line_num)?,
                'R' => set_unique_coord(&mut r_word, num_str, 'R', line_num)?,
                'Q' => set_unique_coord(&mut q_word, num_str, 'Q', line_num)?,
                other => {
                    return Err(CamError::GcodeFormat {
                        line: line_num,
                        detail: format!("unsupported RS-274 word `{other}`"),
                    });
                }
            }
        }

        for m in m_cmds {
            match m {
                3 => {
                    let rpm = s_word
                        .or(spindle_rpm)
                        .ok_or_else(|| CamError::GcodeFormat {
                            line: line_num,
                            detail: "M03 requires positive spindle speed S".to_string(),
                        })?;
                    if rpm == 0 {
                        return Err(CamError::GcodeFormat {
                            line: line_num,
                            detail: "M03 spindle speed S must be > 0".to_string(),
                        });
                    }
                    spindle_on = true;
                    spindle_rpm = Some(rpm);
                    moves.push(ToolMove::SpindleOn { rpm });
                }
                5 => {
                    spindle_on = false;
                    moves.push(ToolMove::SpindleOff);
                }
                6 => {}
                30 => {
                    has_program_end = true;
                    moves.push(ToolMove::ProgramEnd);
                }
                other => {
                    return Err(CamError::GcodeFormat {
                        line: line_num,
                        detail: format!("unsupported M-code M{other:02}"),
                    });
                }
            }
        }

        let has_axis = x_word.is_some()
            || y_word.is_some()
            || z_word.is_some()
            || i_word.is_some()
            || j_word.is_some()
            || r_word.is_some()
            || q_word.is_some();

        if line_cycle_cancel {
            if line_motion.is_some() || has_axis {
                return Err(CamError::GcodeFormat {
                    line: line_num,
                    detail: "G80 cycle cancel cannot be combined with motion or axis words"
                        .to_string(),
                });
            }
            modal_motion = None;
            cycle_initial_z = None;
            cycle_z = None;
            cycle_r = None;
            cycle_q = None;
            moves.push(ToolMove::CycleCancel);
            if moves.len() > MAX_GCODE_MOVES {
                return Err(CamError::resource_limit(format!(
                    "parsed G-code exceeds {MAX_GCODE_MOVES} moves"
                )));
            }
            continue;
        }

        if let Some(m) = line_motion {
            let was_drill = matches!(
                modal_motion,
                Some(MotionMode::DrillStandard | MotionMode::DrillPeck)
            );
            let is_drill = matches!(m, MotionMode::DrillStandard | MotionMode::DrillPeck);
            if is_drill && !was_drill {
                cycle_initial_z = Some(cur_z);
                cycle_z = None;
                cycle_r = None;
                cycle_q = None;
            } else if !is_drill {
                cycle_initial_z = None;
                cycle_z = None;
                cycle_r = None;
                cycle_q = None;
            } else if modal_motion != Some(m) {
                cycle_q = None;
            }
            modal_motion = Some(m);
        }

        if line_motion.is_some() || has_axis {
            if !metric_mm || !absolute_mode {
                return Err(CamError::GcodeFormat {
                    line: line_num,
                    detail: "motion command requires G21 and G90 active".to_string(),
                });
            }
            let mode = modal_motion.ok_or_else(|| CamError::GcodeFormat {
                line: line_num,
                detail: "axis coordinates given without active motion mode".to_string(),
            })?;
            let tx = x_word.unwrap_or(cur_x);
            let ty = y_word.unwrap_or(cur_y);
            let tz = z_word.unwrap_or(cur_z);

            match mode {
                MotionMode::Rapid => {
                    if i_word.is_some() || j_word.is_some() || r_word.is_some() || q_word.is_some()
                    {
                        return Err(CamError::GcodeFormat {
                            line: line_num,
                            detail: "I/J/R/Q words invalid on G00 rapid move".to_string(),
                        });
                    }
                    moves.push(ToolMove::Rapid {
                        x: tx,
                        y: ty,
                        z: tz,
                    });
                    cur_x = tx;
                    cur_y = ty;
                    cur_z = tz;
                }
                MotionMode::Linear => {
                    if i_word.is_some() || j_word.is_some() || r_word.is_some() || q_word.is_some()
                    {
                        return Err(CamError::GcodeFormat {
                            line: line_num,
                            detail: "I/J/R/Q words invalid on G01 linear move".to_string(),
                        });
                    }
                    require_cutting_state(spindle_on, spindle_rpm, modal_feed, line_num)?;
                    moves.push(ToolMove::Linear {
                        x: tx,
                        y: ty,
                        z: tz,
                        feed: modal_feed.unwrap(),
                    });
                    cur_x = tx;
                    cur_y = ty;
                    cur_z = tz;
                }
                MotionMode::ArcCw | MotionMode::ArcCcw => {
                    if r_word.is_some() || q_word.is_some() {
                        return Err(CamError::GcodeFormat {
                            line: line_num,
                            detail: "R/Q words unsupported on G02/G03 arc move; use I/J"
                                .to_string(),
                        });
                    }
                    require_cutting_state(spindle_on, spindle_rpm, modal_feed, line_num)?;
                    if i_word.is_none() && j_word.is_none() {
                        return Err(CamError::GcodeFormat {
                            line: line_num,
                            detail: "G02/G03 arc requires I and/or J center offset".to_string(),
                        });
                    }
                    let i = i_word.unwrap_or(0.0);
                    let j = j_word.unwrap_or(0.0);
                    let cx = cur_x + i;
                    let cy = cur_y + j;
                    let r_start = i.hypot(j);
                    let r_end = (tx - cx).hypot(ty - cy);
                    if r_start <= 1e-6 || (r_start - r_end).abs() > ARC_RADIUS_TOL_MM {
                        return Err(CamError::GcodeFormat {
                            line: line_num,
                            detail: format!(
                                "arc center mismatch: r_start={r_start:.6} vs r_end={r_end:.6}"
                            ),
                        });
                    }
                    let feed = modal_feed.unwrap();
                    if mode == MotionMode::ArcCw {
                        moves.push(ToolMove::ArcCw {
                            x: tx,
                            y: ty,
                            z: tz,
                            i,
                            j,
                            feed,
                        });
                    } else {
                        moves.push(ToolMove::ArcCcw {
                            x: tx,
                            y: ty,
                            z: tz,
                            i,
                            j,
                            feed,
                        });
                    }
                    cur_x = tx;
                    cur_y = ty;
                    cur_z = tz;
                }
                MotionMode::DrillStandard | MotionMode::DrillPeck => {
                    if i_word.is_some() || j_word.is_some() {
                        return Err(CamError::GcodeFormat {
                            line: line_num,
                            detail: "I/J offsets invalid on G81/G83 canned drill cycle".to_string(),
                        });
                    }
                    require_cutting_state(spindle_on, spindle_rpm, modal_feed, line_num)?;
                    if let Some(zv) = z_word {
                        cycle_z = Some(zv);
                    }
                    if let Some(rv) = r_word {
                        cycle_r = Some(rv);
                    }
                    if let Some(qv) = q_word {
                        cycle_q = Some(qv);
                    }
                    let z_val = cycle_z.ok_or_else(|| CamError::GcodeFormat {
                        line: line_num,
                        detail: "G81/G83 drill cycle requires Z bottom depth".to_string(),
                    })?;
                    let r_val = cycle_r.ok_or_else(|| CamError::GcodeFormat {
                        line: line_num,
                        detail: "G81/G83 drill cycle requires R retract plane".to_string(),
                    })?;
                    if r_val <= z_val {
                        return Err(CamError::GcodeFormat {
                            line: line_num,
                            detail: format!("G81/G83 retract plane R={r_val} must be > Z={z_val}"),
                        });
                    }
                    let init_z = cycle_initial_z.unwrap_or(cur_z);
                    let feed = modal_feed.unwrap();
                    if mode == MotionMode::DrillStandard {
                        if q_word.is_some() {
                            return Err(CamError::GcodeFormat {
                                line: line_num,
                                detail: "Q peck word invalid on G81 standard drill cycle"
                                    .to_string(),
                            });
                        }
                        moves.push(ToolMove::DrillStandard {
                            x: tx,
                            y: ty,
                            z: z_val,
                            retract_z: r_val,
                            retract_mode: modal_retract_mode,
                            feed,
                        });
                    } else {
                        let q_val = cycle_q.ok_or_else(|| CamError::GcodeFormat {
                            line: line_num,
                            detail: "G83 peck drill cycle requires positive Q peck depth"
                                .to_string(),
                        })?;
                        if q_val <= 0.0 {
                            return Err(CamError::GcodeFormat {
                                line: line_num,
                                detail: format!("G83 peck depth Q={q_val} must be > 0"),
                            });
                        }
                        moves.push(ToolMove::DrillPeck {
                            x: tx,
                            y: ty,
                            z: z_val,
                            retract_z: r_val,
                            peck_q: q_val,
                            retract_mode: modal_retract_mode,
                            feed,
                        });
                    }
                    cur_x = tx;
                    cur_y = ty;
                    cur_z = match modal_retract_mode {
                        DrillRetractMode::InitialLevel => init_z,
                        DrillRetractMode::RPlane => r_val,
                    };
                }
            }

            if moves.len() > MAX_GCODE_MOVES {
                return Err(CamError::resource_limit(format!(
                    "parsed G-code exceeds {MAX_GCODE_MOVES} moves"
                )));
            }
        }
    }

    if !metric_mm {
        return Err(CamError::GcodeFormat {
            line: line_count.max(1),
            detail: "missing required G21 metric mode".to_string(),
        });
    }
    if !absolute_mode {
        return Err(CamError::GcodeFormat {
            line: line_count.max(1),
            detail: "missing required G90 absolute mode".to_string(),
        });
    }
    if !has_program_end {
        return Err(CamError::GcodeFormat {
            line: line_count.max(1),
            detail: "missing required M30 program end".to_string(),
        });
    }

    Ok(ParsedGcodeProgram {
        metric_mm,
        absolute_mode,
        has_program_end,
        spindle_rpm,
        moves,
        line_count,
    })
}

fn require_cutting_state(
    spindle_on: bool,
    spindle_rpm: Option<u32>,
    modal_feed: Option<f64>,
    line_num: usize,
) -> Result<(), CamError> {
    if !spindle_on || spindle_rpm.is_none_or(|r| r == 0) {
        return Err(CamError::GcodeFormat {
            line: line_num,
            detail: "cutting move requires active spindle (M03 S>0)".to_string(),
        });
    }
    if modal_feed.is_none_or(|f| f <= 0.0 || !f.is_finite()) {
        return Err(CamError::GcodeFormat {
            line: line_num,
            detail: "cutting move requires positive feedrate F".to_string(),
        });
    }
    Ok(())
}

fn set_line_motion(
    slot: &mut Option<MotionMode>,
    mode: MotionMode,
    line_num: usize,
) -> Result<(), CamError> {
    if slot.is_some() {
        return Err(CamError::GcodeFormat {
            line: line_num,
            detail: "multiple motion G-codes on one line".to_string(),
        });
    }
    *slot = Some(mode);
    Ok(())
}

fn set_unique_coord(
    slot: &mut Option<f64>,
    num_str: &str,
    letter: char,
    line_num: usize,
) -> Result<(), CamError> {
    if slot.is_some() {
        return Err(CamError::GcodeFormat {
            line: line_num,
            detail: format!("duplicate `{letter}` word on line"),
        });
    }
    *slot = Some(parse_f64_word(num_str, letter, line_num)?);
    Ok(())
}

fn strip_gcode_comments(line: &str, line_num: usize) -> Result<String, CamError> {
    let mut out = String::with_capacity(line.len());
    let mut in_paren = false;
    for ch in line.chars() {
        if in_paren {
            if ch == ')' {
                in_paren = false;
                out.push(' ');
            } else if ch == '(' {
                return Err(CamError::GcodeFormat {
                    line: line_num,
                    detail: "nested `(` inside comment".to_string(),
                });
            }
        } else if ch == '(' {
            in_paren = true;
        } else if ch == ')' {
            return Err(CamError::GcodeFormat {
                line: line_num,
                detail: "unmatched `)` outside comment".to_string(),
            });
        } else if ch == ';' {
            break;
        } else {
            out.push(ch);
        }
    }
    if in_paren {
        return Err(CamError::GcodeFormat {
            line: line_num,
            detail: "unclosed `(` comment".to_string(),
        });
    }
    Ok(out)
}

fn tokenize_rs274_words(line: &str, line_num: usize) -> Result<Vec<(char, &str)>, CamError> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut words = Vec::new();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let b = bytes[i];
        if !b.is_ascii_alphabetic() {
            return Err(CamError::GcodeFormat {
                line: line_num,
                detail: format!("expected RS-274 word letter at `{}`", &line[i..]),
            });
        }
        let letter = (b as char).to_ascii_uppercase();
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let num_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_alphabetic() && !bytes[i].is_ascii_whitespace()
        {
            i += 1;
        }
        let num_str = &line[num_start..i];
        if num_str.is_empty() {
            return Err(CamError::GcodeFormat {
                line: line_num,
                detail: format!("missing numeric value after `{letter}`"),
            });
        }
        words.push((letter, num_str));
    }
    Ok(words)
}

fn parse_u32_word(raw: &str, letter: char, line_num: usize) -> Result<u32, CamError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CamError::GcodeFormat {
            line: line_num,
            detail: format!("invalid integer `{raw}` for word `{letter}`"),
        });
    }
    raw.parse::<u32>().map_err(|_| CamError::GcodeFormat {
        line: line_num,
        detail: format!("integer `{raw}` out of range for word `{letter}`"),
    })
}

fn parse_f64_word(raw: &str, letter: char, line_num: usize) -> Result<f64, CamError> {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("nan") || lower.contains("inf") {
        return Err(CamError::NonFinite {
            context: format!("G-code line {line_num} word {letter}"),
        });
    }
    let val = raw.parse::<f64>().map_err(|_| CamError::GcodeFormat {
        line: line_num,
        detail: format!("invalid float `{raw}` for word `{letter}`"),
    })?;
    if !val.is_finite() {
        return Err(CamError::NonFinite {
            context: format!("G-code line {line_num} word {letter}"),
        });
    }
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_rejects_bad_arcs_missing_m30_and_g20() {
        let bad_arc =
            "G21\nG90\nM03 S1000\nG00 X0 Y0 Z5\nG01 Z-1 F200\nG02 X10 Y0 Z-1 I2 J0 F300\nM30\n";
        assert!(matches!(
            parse_gcode_rs274(bad_arc),
            Err(CamError::GcodeFormat { .. })
        ));

        let no_m30 = "G21\nG90\nM03 S1000\nG00 Z5\n";
        assert!(matches!(
            parse_gcode_rs274(no_m30),
            Err(CamError::GcodeFormat { .. })
        ));

        let g20 = "G20\nG90\nM03 S1000\nG00 Z5\nM30\n";
        assert!(matches!(
            parse_gcode_rs274(g20),
            Err(CamError::GcodeFormat { .. })
        ));

        let no_spindle = "G21\nG90\nG00 Z5\nG01 X10 Y10 Z-1 F200\nM30\n";
        assert!(matches!(
            parse_gcode_rs274(no_spindle),
            Err(CamError::GcodeFormat { .. })
        ));
    }
}
