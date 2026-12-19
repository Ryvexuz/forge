use std::f64::consts::TAU;
use std::fmt::Write as _;

use crate::error::CamError;
use crate::gcode::parse_gcode_rs274;
use crate::toolpath::{DrillRetractMode, ToolMove, Toolpath};

/// Maximum number of output / expanded moves accepted by the post-processor
/// and cycle-time estimator (matches `gcode.rs`).
pub const MAX_POST_MOVES: usize = 262_144;

/// Maximum number of linear segments emitted per arc during chordal linearization.
const MAX_ARC_LINEARIZATION_SEGMENTS: usize = 4096;

/// Default rapid re-entry clearance above the previous peck depth in `G83`
/// (matches `simulate_drill_cycle_move` in `backplot.rs`).
const DEFAULT_PECK_RETRACT_CLEARANCE_MM: f64 = 0.5;

/// Allowed mismatch between start and end radii for G02/G03 arcs (matches `gcode.rs`).
const ARC_RADIUS_TOL_MM: f64 = 1e-3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PostDialect {
    GenericRs274,
    Grbl,
    LinuxCnc,
    Fanuc,
    Haas,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkOffset {
    None,
    G54,
    G55,
    G56,
    G57,
    G58,
    G59,
}

impl WorkOffset {
    fn as_gcode(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::G54 => Some("G54"),
            Self::G55 => Some("G55"),
            Self::G56 => Some("G56"),
            Self::G57 => Some("G57"),
            Self::G58 => Some("G58"),
            Self::G59 => Some("G59"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PostOptions {
    pub dialect: PostDialect,
    pub program_number: Option<u16>,
    pub comment: Option<String>,
    pub work_offset: WorkOffset,
    pub line_numbers: bool,
    pub line_number_step: u32,
    pub emit_tool_change: bool,
    pub emit_tool_length_offset: bool,
    pub emit_coolant: bool,
    pub expand_canned_cycles: bool,
    pub peck_retract_clearance_mm: f64,
    pub linearize_arcs_tol_mm: Option<f64>,
    pub path_blend_tol_mm: Option<f64>,
    pub safe_retract_end_mm: Option<f64>,
}

impl PostOptions {
    /// Returns idiomatic default post-processor options for `dialect`.
    ///
    /// [`PostDialect::Grbl`] defaults to expanded canned cycles with no `M06`,
    /// `G43`, `M08`/`M09`, `G54`-`G59`, or `G64` words so its output passes both
    /// [`crate::parse_gcode_rs274`] and [`crate::simulate_and_verify_gcode`].
    pub fn for_dialect(dialect: PostDialect) -> Self {
        match dialect {
            PostDialect::GenericRs274 => Self {
                dialect,
                program_number: None,
                comment: Some("BROADSWORD CAM RS-274".to_string()),
                work_offset: WorkOffset::None,
                line_numbers: false,
                line_number_step: 10,
                emit_tool_change: true,
                emit_tool_length_offset: false,
                emit_coolant: false,
                expand_canned_cycles: false,
                peck_retract_clearance_mm: DEFAULT_PECK_RETRACT_CLEARANCE_MM,
                linearize_arcs_tol_mm: None,
                path_blend_tol_mm: None,
                safe_retract_end_mm: None,
            },
            PostDialect::Grbl => Self {
                dialect,
                program_number: None,
                comment: Some("BROADSWORD CAM GRBL".to_string()),
                work_offset: WorkOffset::None,
                line_numbers: false,
                line_number_step: 10,
                emit_tool_change: false,
                emit_tool_length_offset: false,
                emit_coolant: false,
                expand_canned_cycles: true,
                peck_retract_clearance_mm: DEFAULT_PECK_RETRACT_CLEARANCE_MM,
                linearize_arcs_tol_mm: None,
                path_blend_tol_mm: None,
                safe_retract_end_mm: None,
            },
            PostDialect::LinuxCnc => Self {
                dialect,
                program_number: None,
                comment: Some("BROADSWORD CAM LINUXCNC".to_string()),
                work_offset: WorkOffset::G54,
                line_numbers: false,
                line_number_step: 10,
                emit_tool_change: true,
                emit_tool_length_offset: true,
                emit_coolant: true,
                expand_canned_cycles: false,
                peck_retract_clearance_mm: DEFAULT_PECK_RETRACT_CLEARANCE_MM,
                linearize_arcs_tol_mm: None,
                path_blend_tol_mm: Some(0.05),
                safe_retract_end_mm: None,
            },
            PostDialect::Fanuc => Self {
                dialect,
                program_number: Some(1),
                comment: Some("BROADSWORD CAM FANUC".to_string()),
                work_offset: WorkOffset::G54,
                line_numbers: false,
                line_number_step: 10,
                emit_tool_change: true,
                emit_tool_length_offset: true,
                emit_coolant: true,
                expand_canned_cycles: false,
                peck_retract_clearance_mm: DEFAULT_PECK_RETRACT_CLEARANCE_MM,
                linearize_arcs_tol_mm: None,
                path_blend_tol_mm: None,
                safe_retract_end_mm: None,
            },
            PostDialect::Haas => Self {
                dialect,
                program_number: Some(1),
                comment: Some("BROADSWORD CAM HAAS".to_string()),
                work_offset: WorkOffset::G54,
                line_numbers: false,
                line_number_step: 10,
                emit_tool_change: true,
                emit_tool_length_offset: true,
                emit_coolant: true,
                expand_canned_cycles: false,
                peck_retract_clearance_mm: DEFAULT_PECK_RETRACT_CLEARANCE_MM,
                linearize_arcs_tol_mm: None,
                path_blend_tol_mm: None,
                safe_retract_end_mm: None,
            },
        }
    }
}

impl Default for PostOptions {
    fn default() -> Self {
        Self::for_dialect(PostDialect::GenericRs274)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CycleTimeOptions {
    pub rapid_rate_xy_mm_min: f64,
    pub rapid_rate_z_mm_min: f64,
    pub per_axis_rapid: bool,
    pub tool_change_seconds: f64,
    pub spindle_spinup_seconds: f64,
    pub peck_retract_clearance_mm: f64,
}

impl Default for CycleTimeOptions {
    fn default() -> Self {
        Self {
            rapid_rate_xy_mm_min: 3000.0,
            rapid_rate_z_mm_min: 1500.0,
            per_axis_rapid: true,
            tool_change_seconds: 0.0,
            spindle_spinup_seconds: 0.0,
            peck_retract_clearance_mm: DEFAULT_PECK_RETRACT_CLEARANCE_MM,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CycleTimeReport {
    pub rapid_distance_mm: f64,
    pub linear_cut_distance_mm: f64,
    pub arc_cut_distance_mm: f64,
    pub plunge_distance_mm: f64,
    pub drill_cut_distance_mm: f64,
    pub total_distance_mm: f64,
    pub rapid_time_s: f64,
    pub cut_time_s: f64,
    pub overhead_time_s: f64,
    pub total_time_s: f64,
    pub rapid_move_count: usize,
    pub cut_move_count: usize,
    pub drill_hole_count: usize,
    pub peck_count: usize,
    pub min_feed_mm_min: f64,
    pub max_feed_mm_min: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PostCycleState {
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

struct LineWriter {
    out: String,
    line_numbers: bool,
    step: u32,
    next_n: u32,
    move_count: usize,
}

impl LineWriter {
    fn new(capacity: usize, line_numbers: bool, step: u32) -> Self {
        Self {
            out: String::with_capacity(capacity),
            line_numbers,
            step,
            next_n: step,
            move_count: 0,
        }
    }

    fn push_raw(&mut self, line: &str) {
        self.out.push_str(line);
        self.out.push('\n');
    }

    fn push_block(&mut self, block: &str) -> Result<(), CamError> {
        if self.line_numbers {
            let _ = write!(self.out, "N{} ", self.next_n);
            self.next_n = self.next_n.saturating_add(self.step);
        }
        self.out.push_str(block);
        self.out.push('\n');
        Ok(())
    }

    fn count_move(&mut self) -> Result<(), CamError> {
        self.move_count = self
            .move_count
            .checked_add(1)
            .ok_or_else(|| CamError::resource_limit("post move count overflow"))?;
        if self.move_count > MAX_POST_MOVES {
            return Err(CamError::resource_limit(format!(
                "post-processed move count exceeds {MAX_POST_MOVES}"
            )));
        }
        Ok(())
    }
}

fn cz(v: f64) -> f64 {
    if v.abs() < 5e-6 { 0.0 } else { v }
}

fn validate_post_options(options: &PostOptions) -> Result<(), CamError> {
    if let Some(num) = options.program_number
        && !(1..=9999).contains(&num)
    {
        return Err(CamError::invalid_input(
            "PostOptions::program_number",
            format!("program_number={num} must be in 1..=9999"),
        ));
    }
    if let Some(comment) = &options.comment {
        for ch in comment.chars() {
            if ch == '(' || ch == ')' || ch.is_control() {
                return Err(CamError::invalid_input(
                    "PostOptions::comment",
                    "comment must not contain '(', ')', or control characters",
                ));
            }
        }
    }
    if options.line_number_step == 0 {
        return Err(CamError::invalid_input(
            "PostOptions::line_number_step",
            "line_number_step must be >= 1",
        ));
    }
    if !options.peck_retract_clearance_mm.is_finite() {
        return Err(CamError::non_finite(
            "PostOptions::peck_retract_clearance_mm",
        ));
    }
    if options.peck_retract_clearance_mm <= 0.0 {
        return Err(CamError::invalid_input(
            "PostOptions::peck_retract_clearance_mm",
            format!(
                "peck_retract_clearance_mm={} must be > 0",
                options.peck_retract_clearance_mm
            ),
        ));
    }
    if let Some(tol) = options.linearize_arcs_tol_mm {
        if !tol.is_finite() {
            return Err(CamError::non_finite("PostOptions::linearize_arcs_tol_mm"));
        }
        if tol <= 0.0 {
            return Err(CamError::invalid_input(
                "PostOptions::linearize_arcs_tol_mm",
                format!("linearize_arcs_tol_mm={tol} must be > 0"),
            ));
        }
    }
    if let Some(tol) = options.path_blend_tol_mm {
        if !tol.is_finite() {
            return Err(CamError::non_finite("PostOptions::path_blend_tol_mm"));
        }
        if tol <= 0.0 {
            return Err(CamError::invalid_input(
                "PostOptions::path_blend_tol_mm",
                format!("path_blend_tol_mm={tol} must be > 0"),
            ));
        }
    }
    if let Some(z_end) = options.safe_retract_end_mm
        && !z_end.is_finite()
    {
        return Err(CamError::non_finite("PostOptions::safe_retract_end_mm"));
    }
    Ok(())
}

fn validate_cycle_time_options(options: &CycleTimeOptions) -> Result<(), CamError> {
    if !options.rapid_rate_xy_mm_min.is_finite()
        || !options.rapid_rate_z_mm_min.is_finite()
        || !options.tool_change_seconds.is_finite()
        || !options.spindle_spinup_seconds.is_finite()
        || !options.peck_retract_clearance_mm.is_finite()
    {
        return Err(CamError::non_finite("CycleTimeOptions"));
    }
    if options.rapid_rate_xy_mm_min <= 0.0 || options.rapid_rate_z_mm_min <= 0.0 {
        return Err(CamError::invalid_input(
            "CycleTimeOptions",
            "rapid_rate_xy_mm_min and rapid_rate_z_mm_min must be > 0",
        ));
    }
    if options.tool_change_seconds < 0.0 || options.spindle_spinup_seconds < 0.0 {
        return Err(CamError::invalid_input(
            "CycleTimeOptions",
            "tool_change_seconds and spindle_spinup_seconds must be >= 0",
        ));
    }
    if options.peck_retract_clearance_mm <= 0.0 {
        return Err(CamError::invalid_input(
            "CycleTimeOptions::peck_retract_clearance_mm",
            format!(
                "peck_retract_clearance_mm={} must be > 0",
                options.peck_retract_clearance_mm
            ),
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_arc_move(
    context: &str,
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
            context,
            format!("move {idx} Arc feed must be > 0"),
        ));
    }
    let cx = cur_x + i;
    let cy = cur_y + j;
    let r_start = i.hypot(j);
    let r_end = (x - cx).hypot(y - cy);
    if r_start <= 1e-6 || (r_start - r_end).abs() > ARC_RADIUS_TOL_MM {
        return Err(CamError::invalid_input(
            context,
            format!("move {idx} arc radius mismatch r_start={r_start:.6} r_end={r_end:.6}"),
        ));
    }
    Ok(())
}

fn compute_arc_sweep(
    start_x: f64,
    start_y: f64,
    end_x: f64,
    end_y: f64,
    i: f64,
    j: f64,
    ccw: bool,
) -> (f64, f64, f64, f64, f64) {
    let cx = start_x + i;
    let cy = start_y + j;
    let radius = i.hypot(j);
    let a0 = (start_y - cy).atan2(start_x - cx);
    let a1 = (end_y - cy).atan2(end_x - cx);
    let mut da = a1 - a0;
    if ccw {
        while da <= 1e-9 {
            da += TAU;
        }
        while da > TAU + 1e-9 {
            da -= TAU;
        }
    } else {
        while da >= -1e-9 {
            da -= TAU;
        }
        while da < -TAU - 1e-9 {
            da += TAU;
        }
    }
    (cx, cy, radius, a0, da)
}

fn arc_segment_count(radius: f64, abs_sweep: f64, tol_mm: f64) -> usize {
    if radius <= 1e-12 || abs_sweep <= 1e-12 {
        return 1;
    }
    let cos_arg = (1.0 - tol_mm / radius).clamp(-1.0, 1.0);
    let dphi = 2.0 * cos_arg.acos();
    if !dphi.is_finite() || dphi <= 1e-12 {
        return MAX_ARC_LINEARIZATION_SEGMENTS;
    }
    let n = (abs_sweep / dphi).ceil();
    if !n.is_finite() || n >= MAX_ARC_LINEARIZATION_SEGMENTS as f64 {
        MAX_ARC_LINEARIZATION_SEGMENTS
    } else {
        (n as usize).clamp(1, MAX_ARC_LINEARIZATION_SEGMENTS)
    }
}

fn emit_linear_move(
    w: &mut LineWriter,
    x: f64,
    y: f64,
    z: f64,
    feed: f64,
) -> Result<(), CamError> {
    w.count_move()?;
    let line = format!(
        "G01 X{:.5} Y{:.5} Z{:.5} F{:.3}",
        cz(x),
        cz(y),
        cz(z),
        feed
    );
    w.push_block(&line)
}

fn emit_rapid_move(w: &mut LineWriter, x: f64, y: f64, z: f64) -> Result<(), CamError> {
    w.count_move()?;
    let line = format!("G00 X{:.5} Y{:.5} Z{:.5}", cz(x), cz(y), cz(z));
    w.push_block(&line)
}

#[allow(clippy::too_many_arguments)]
fn emit_linearized_arc(
    w: &mut LineWriter,
    start: [f64; 3],
    end: [f64; 3],
    i: f64,
    j: f64,
    ccw: bool,
    feed: f64,
    tol_mm: f64,
) -> Result<(), CamError> {
    let (cx, cy, radius, a0, da) =
        compute_arc_sweep(start[0], start[1], end[0], end[1], i, j, ccw);
    let segs = arc_segment_count(radius, da.abs(), tol_mm);
    for s in 1..=segs {
        let (px, py, pz) = if s == segs {
            (end[0], end[1], end[2])
        } else {
            let t = s as f64 / segs as f64;
            let ang = a0 + t * da;
            (
                cx + radius * ang.cos(),
                cy + radius * ang.sin(),
                start[2] + t * (end[2] - start[2]),
            )
        };
        emit_linear_move(w, px, py, pz, feed)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn emit_expanded_drill(
    w: &mut LineWriter,
    cur: [f64; 3],
    init_z: f64,
    x: f64,
    y: f64,
    z_bottom: f64,
    retract_z: f64,
    peck_q: Option<f64>,
    retract_mode: DrillRetractMode,
    feed: f64,
    peck_clearance_mm: f64,
) -> Result<[f64; 3], CamError> {
    // 1. Lateral rapid positioning at current Z if needed.
    if (x - cur[0]).hypot(y - cur[1]) > 1e-9 {
        emit_rapid_move(w, x, y, cur[2])?;
    }

    // 2. Vertical rapid descent from cur[2] to R plane if needed.
    if (retract_z - cur[2]).abs() > 1e-9 {
        emit_rapid_move(w, x, y, retract_z)?;
    }

    let final_z = match retract_mode {
        DrillRetractMode::InitialLevel => init_z,
        DrillRetractMode::RPlane => retract_z,
    };

    // 3. Feed plunge (G81 single stroke or G83 peck increments matching backplot.rs).
    match peck_q {
        None => {
            emit_linear_move(w, x, y, z_bottom, feed)?;
            emit_rapid_move(w, x, y, final_z)?;
        }
        Some(q) => {
            let mut cur_depth = retract_z;
            while cur_depth > z_bottom + 1e-9 {
                let next_depth = (cur_depth - q).max(z_bottom);
                emit_linear_move(w, x, y, next_depth, feed)?;
                if next_depth > z_bottom + 1e-9 {
                    emit_rapid_move(w, x, y, retract_z)?;
                    let reenter_z = (next_depth + peck_clearance_mm).min(retract_z);
                    emit_rapid_move(w, x, y, reenter_z)?;
                } else {
                    emit_rapid_move(w, x, y, final_z)?;
                }
                cur_depth = next_depth;
            }
        }
    }

    Ok([x, y, final_z])
}

/// Post-processes a [`Toolpath`] into RS-274 G-code formatted for `options.dialect`.
pub fn post_process_toolpath(
    toolpath: &Toolpath,
    options: &PostOptions,
) -> Result<String, CamError> {
    validate_post_options(options)?;

    if toolpath.tool.tool_number == 0
        || !toolpath.tool.diameter_mm.is_finite()
        || toolpath.tool.diameter_mm <= 0.0
    {
        return Err(CamError::invalid_input(
            "post_process_toolpath",
            "invalid tool specification",
        ));
    }
    if !toolpath.safe_z_mm.is_finite() || toolpath.safe_z_mm <= toolpath.stock.top_z {
        return Err(CamError::invalid_input(
            "post_process_toolpath",
            "safe_z_mm must be finite and > stock.top_z",
        ));
    }
    if toolpath.moves.is_empty() {
        return Err(CamError::invalid_input(
            "post_process_toolpath",
            "toolpath contains no moves",
        ));
    }
    if toolpath.moves.len() > MAX_POST_MOVES {
        return Err(CamError::resource_limit(format!(
            "toolpath move count {} exceeds {MAX_POST_MOVES}",
            toolpath.moves.len()
        )));
    }

    let uses_percent = !matches!(options.dialect, PostDialect::Grbl);
    let mut w = LineWriter::new(
        toolpath.moves.len() * 40 + 192,
        options.line_numbers,
        options.line_number_step,
    );

    if uses_percent {
        w.push_raw("%");
    }
    if let Some(num) = options.program_number {
        if matches!(options.dialect, PostDialect::Grbl) {
            w.push_raw(&format!("(O{num:04})"));
        } else {
            w.push_raw(&format!("O{num:04}"));
        }
    }
    if let Some(comment) = &options.comment
        && !comment.is_empty()
    {
        w.push_raw(&format!("({comment})"));
    }

    w.push_block("G21")?;
    w.push_block("G90")?;
    w.push_block("G17")?;
    if let Some(g_wcs) = options.work_offset.as_gcode() {
        w.push_block(g_wcs)?;
    }
    if let Some(blend_tol) = options.path_blend_tol_mm {
        w.push_block(&format!("G64 P{blend_tol:.4}"))?;
    }
    if options.emit_tool_change {
        w.push_block(&format!("T{} M06", toolpath.tool.tool_number))?;
    }
    if options.emit_tool_length_offset {
        w.push_block(&format!("G43 H{}", toolpath.tool.tool_number))?;
    }

    let mut has_spindle_on = false;
    let mut has_spindle_off = false;
    let mut has_program_end = false;
    let mut coolant_on = false;
    let mut end_retract_emitted = false;
    let mut tlo_canceled = false;
    let mut active_cycle: Option<PostCycleState> = None;
    let mut canned_initial_z: Option<f64> = None;
    let mut cur = [0.0_f64, 0.0_f64, 0.0_f64];

    for (idx, mv) in toolpath.moves.iter().enumerate() {
        match *mv {
            ToolMove::SpindleOn { rpm } => {
                cancel_cycle_if_active(
                    &mut w,
                    &mut active_cycle,
                    &mut canned_initial_z,
                    options.expand_canned_cycles,
                )?;
                if rpm == 0 {
                    return Err(CamError::invalid_input(
                        "post_process_toolpath",
                        "spindle_rpm must be > 0",
                    ));
                }
                has_spindle_on = true;
                w.count_move()?;
                w.push_block(&format!("M03 S{rpm}"))?;
                if options.emit_coolant && !coolant_on {
                    coolant_on = true;
                    w.push_block("M08")?;
                }
            }
            ToolMove::Rapid { x, y, z } => {
                cancel_cycle_if_active(
                    &mut w,
                    &mut active_cycle,
                    &mut canned_initial_z,
                    options.expand_canned_cycles,
                )?;
                if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                    return Err(CamError::non_finite(format!("move {idx} Rapid")));
                }
                emit_rapid_move(&mut w, x, y, z)?;
                cur = [x, y, z];
            }
            ToolMove::Linear { x, y, z, feed } => {
                cancel_cycle_if_active(
                    &mut w,
                    &mut active_cycle,
                    &mut canned_initial_z,
                    options.expand_canned_cycles,
                )?;
                if !x.is_finite() || !y.is_finite() || !z.is_finite() || !feed.is_finite() {
                    return Err(CamError::non_finite(format!("move {idx} Linear")));
                }
                if feed <= 0.0 {
                    return Err(CamError::invalid_input(
                        "post_process_toolpath",
                        format!("move {idx} Linear feed must be > 0"),
                    ));
                }
                emit_linear_move(&mut w, x, y, z, feed)?;
                cur = [x, y, z];
            }
            ToolMove::ArcCw {
                x,
                y,
                z,
                i,
                j,
                feed,
            } => {
                cancel_cycle_if_active(
                    &mut w,
                    &mut active_cycle,
                    &mut canned_initial_z,
                    options.expand_canned_cycles,
                )?;
                validate_arc_move(
                    "post_process_toolpath",
                    idx,
                    cur[0],
                    cur[1],
                    x,
                    y,
                    z,
                    i,
                    j,
                    feed,
                )?;
                if let Some(tol) = options.linearize_arcs_tol_mm {
                    emit_linearized_arc(&mut w, cur, [x, y, z], i, j, false, feed, tol)?;
                } else {
                    w.count_move()?;
                    w.push_block(&format!(
                        "G02 X{:.5} Y{:.5} Z{:.5} I{:.5} J{:.5} F{:.3}",
                        cz(x),
                        cz(y),
                        cz(z),
                        cz(i),
                        cz(j),
                        feed
                    ))?;
                }
                cur = [x, y, z];
            }
            ToolMove::ArcCcw {
                x,
                y,
                z,
                i,
                j,
                feed,
            } => {
                cancel_cycle_if_active(
                    &mut w,
                    &mut active_cycle,
                    &mut canned_initial_z,
                    options.expand_canned_cycles,
                )?;
                validate_arc_move(
                    "post_process_toolpath",
                    idx,
                    cur[0],
                    cur[1],
                    x,
                    y,
                    z,
                    i,
                    j,
                    feed,
                )?;
                if let Some(tol) = options.linearize_arcs_tol_mm {
                    emit_linearized_arc(&mut w, cur, [x, y, z], i, j, true, feed, tol)?;
                } else {
                    w.count_move()?;
                    w.push_block(&format!(
                        "G03 X{:.5} Y{:.5} Z{:.5} I{:.5} J{:.5} F{:.3}",
                        cz(x),
                        cz(y),
                        cz(z),
                        cz(i),
                        cz(j),
                        feed
                    ))?;
                }
                cur = [x, y, z];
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
                        "post_process_toolpath",
                        format!("move {idx} DrillStandard feed must be > 0"),
                    ));
                }
                if retract_z <= z {
                    return Err(CamError::invalid_input(
                        "post_process_toolpath",
                        format!("move {idx} DrillStandard retract_z={retract_z} must be > z={z}"),
                    ));
                }
                let init_z = *canned_initial_z.get_or_insert(cur[2]);
                if options.expand_canned_cycles {
                    cur = emit_expanded_drill(
                        &mut w,
                        cur,
                        init_z,
                        x,
                        y,
                        z,
                        retract_z,
                        None,
                        retract_mode,
                        feed,
                        options.peck_retract_clearance_mm,
                    )?;
                } else {
                    let want = PostCycleState::Standard {
                        z,
                        retract_z,
                        feed,
                        retract_mode,
                    };
                    w.count_move()?;
                    if active_cycle == Some(want) {
                        w.push_block(&format!("X{:.5} Y{:.5}", cz(x), cz(y)))?;
                    } else {
                        let g_ret = match retract_mode {
                            DrillRetractMode::InitialLevel => "G98",
                            DrillRetractMode::RPlane => "G99",
                        };
                        w.push_block(&format!(
                            "{g_ret} G81 X{:.5} Y{:.5} Z{:.5} R{:.5} F{:.3}",
                            cz(x),
                            cz(y),
                            cz(z),
                            cz(retract_z),
                            feed
                        ))?;
                        active_cycle = Some(want);
                    }
                    cur = [
                        x,
                        y,
                        match retract_mode {
                            DrillRetractMode::InitialLevel => init_z,
                            DrillRetractMode::RPlane => retract_z,
                        },
                    ];
                }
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
                        "post_process_toolpath",
                        format!("move {idx} DrillPeck feed must be > 0"),
                    ));
                }
                if peck_q <= 0.0 {
                    return Err(CamError::invalid_input(
                        "post_process_toolpath",
                        format!("move {idx} DrillPeck peck_q must be > 0"),
                    ));
                }
                if retract_z <= z {
                    return Err(CamError::invalid_input(
                        "post_process_toolpath",
                        format!("move {idx} DrillPeck retract_z={retract_z} must be > z={z}"),
                    ));
                }
                let init_z = *canned_initial_z.get_or_insert(cur[2]);
                if options.expand_canned_cycles {
                    cur = emit_expanded_drill(
                        &mut w,
                        cur,
                        init_z,
                        x,
                        y,
                        z,
                        retract_z,
                        Some(peck_q),
                        retract_mode,
                        feed,
                        options.peck_retract_clearance_mm,
                    )?;
                } else {
                    let want = PostCycleState::Peck {
                        z,
                        retract_z,
                        peck_q,
                        feed,
                        retract_mode,
                    };
                    w.count_move()?;
                    if active_cycle == Some(want) {
                        w.push_block(&format!("X{:.5} Y{:.5}", cz(x), cz(y)))?;
                    } else {
                        let g_ret = match retract_mode {
                            DrillRetractMode::InitialLevel => "G98",
                            DrillRetractMode::RPlane => "G99",
                        };
                        w.push_block(&format!(
                            "{g_ret} G83 X{:.5} Y{:.5} Z{:.5} R{:.5} Q{:.5} F{:.3}",
                            cz(x),
                            cz(y),
                            cz(z),
                            cz(retract_z),
                            cz(peck_q),
                            feed
                        ))?;
                        active_cycle = Some(want);
                    }
                    cur = [
                        x,
                        y,
                        match retract_mode {
                            DrillRetractMode::InitialLevel => init_z,
                            DrillRetractMode::RPlane => retract_z,
                        },
                    ];
                }
            }
            ToolMove::CycleCancel => {
                active_cycle = None;
                canned_initial_z = None;
                if !options.expand_canned_cycles {
                    w.count_move()?;
                    w.push_block("G80")?;
                }
            }
            ToolMove::SpindleOff => {
                cancel_cycle_if_active(
                    &mut w,
                    &mut active_cycle,
                    &mut canned_initial_z,
                    options.expand_canned_cycles,
                )?;
                if !end_retract_emitted && let Some(z_end) = options.safe_retract_end_mm {
                    end_retract_emitted = true;
                    w.count_move()?;
                    w.push_block(&format!("G00 Z{:.5}", cz(z_end)))?;
                    cur[2] = z_end;
                }
                if coolant_on {
                    coolant_on = false;
                    w.push_block("M09")?;
                }
                has_spindle_off = true;
                w.count_move()?;
                w.push_block("M05")?;
            }
            ToolMove::ProgramEnd => {
                cancel_cycle_if_active(
                    &mut w,
                    &mut active_cycle,
                    &mut canned_initial_z,
                    options.expand_canned_cycles,
                )?;
                if !end_retract_emitted && let Some(z_end) = options.safe_retract_end_mm {
                    end_retract_emitted = true;
                    w.count_move()?;
                    w.push_block(&format!("G00 Z{:.5}", cz(z_end)))?;
                    cur[2] = z_end;
                }
                if coolant_on {
                    coolant_on = false;
                    w.push_block("M09")?;
                }
                if options.emit_tool_length_offset && !tlo_canceled {
                    tlo_canceled = true;
                    w.push_block("G49")?;
                }
                has_program_end = true;
                w.count_move()?;
                w.push_block("M30")?;
            }
        }
    }

    if !has_spindle_on {
        return Err(CamError::invalid_input(
            "post_process_toolpath",
            "toolpath missing SpindleOn move",
        ));
    }
    if !end_retract_emitted && let Some(z_end) = options.safe_retract_end_mm {
        w.count_move()?;
        w.push_block(&format!("G00 Z{:.5}", cz(z_end)))?;
    }
    if coolant_on {
        w.push_block("M09")?;
    }
    if !has_spindle_off {
        w.count_move()?;
        w.push_block("M05")?;
    }
    if options.emit_tool_length_offset && !tlo_canceled {
        w.push_block("G49")?;
    }
    if !has_program_end {
        w.count_move()?;
        w.push_block("M30")?;
    }
    if uses_percent {
        w.push_raw("%");
    }

    Ok(w.out)
}

fn cancel_cycle_if_active(
    w: &mut LineWriter,
    active_cycle: &mut Option<PostCycleState>,
    canned_initial_z: &mut Option<f64>,
    expand_canned_cycles: bool,
) -> Result<(), CamError> {
    let was_active = active_cycle.take().is_some();
    *canned_initial_z = None;
    if was_active && !expand_canned_cycles {
        w.count_move()?;
        w.push_block("G80")?;
    }
    Ok(())
}

fn rapid_time_seconds(start: [f64; 3], end: [f64; 3], options: &CycleTimeOptions) -> f64 {
    let dx = (end[0] - start[0]).abs();
    let dy = (end[1] - start[1]).abs();
    let dz = (end[2] - start[2]).abs();
    let t_min = if options.per_axis_rapid {
        (dx / options.rapid_rate_xy_mm_min)
            .max(dy / options.rapid_rate_xy_mm_min)
            .max(dz / options.rapid_rate_z_mm_min)
    } else {
        let dxy = dx.hypot(dy);
        (dxy / options.rapid_rate_xy_mm_min).max(dz / options.rapid_rate_z_mm_min)
    };
    t_min * 60.0
}

fn estimate_moves_cycle_time(
    moves: &[ToolMove],
    options: &CycleTimeOptions,
    tool_change_overhead_s: f64,
    context: &str,
) -> Result<CycleTimeReport, CamError> {
    validate_cycle_time_options(options)?;
    if moves.len() > MAX_POST_MOVES {
        return Err(CamError::resource_limit(format!(
            "move count {} exceeds {MAX_POST_MOVES}",
            moves.len()
        )));
    }

    let mut cur = [0.0_f64, 0.0_f64, 0.0_f64];
    let mut canned_initial_z: Option<f64> = None;
    let mut expanded_move_count = 0usize;

    let mut rapid_distance_mm = 0.0_f64;
    let mut linear_cut_distance_mm = 0.0_f64;
    let mut arc_cut_distance_mm = 0.0_f64;
    let mut plunge_distance_mm = 0.0_f64;
    let mut drill_cut_distance_mm = 0.0_f64;
    let mut rapid_time_s = 0.0_f64;
    let mut cut_time_s = 0.0_f64;
    let mut overhead_time_s = tool_change_overhead_s;
    let mut rapid_move_count = 0usize;
    let mut cut_move_count = 0usize;
    let mut drill_hole_count = 0usize;
    let mut peck_count = 0usize;
    let mut min_feed = f64::INFINITY;
    let mut max_feed = f64::NEG_INFINITY;

    let bump_move_count = |count: &mut usize| -> Result<(), CamError> {
        *count = count
            .checked_add(1)
            .ok_or_else(|| CamError::resource_limit("cycle-time move count overflow"))?;
        if *count > MAX_POST_MOVES {
            return Err(CamError::resource_limit(format!(
                "expanded move count exceeds {MAX_POST_MOVES}"
            )));
        }
        Ok(())
    };

    let record_feed = |feed: f64, min_f: &mut f64, max_f: &mut f64| {
        if feed < *min_f {
            *min_f = feed;
        }
        if feed > *max_f {
            *max_f = feed;
        }
    };

    for (idx, mv) in moves.iter().enumerate() {
        match *mv {
            ToolMove::SpindleOn { rpm } => {
                canned_initial_z = None;
                if rpm == 0 {
                    return Err(CamError::invalid_input(context, "spindle_rpm must be > 0"));
                }
                bump_move_count(&mut expanded_move_count)?;
                overhead_time_s += options.spindle_spinup_seconds;
            }
            ToolMove::CycleCancel | ToolMove::SpindleOff | ToolMove::ProgramEnd => {
                canned_initial_z = None;
                bump_move_count(&mut expanded_move_count)?;
            }
            ToolMove::Rapid { x, y, z } => {
                canned_initial_z = None;
                if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                    return Err(CamError::non_finite(format!("move {idx} Rapid")));
                }
                bump_move_count(&mut expanded_move_count)?;
                let target = [x, y, z];
                let dxy = (x - cur[0]).hypot(y - cur[1]);
                let dz = z - cur[2];
                rapid_distance_mm += dxy.hypot(dz);
                rapid_time_s += rapid_time_seconds(cur, target, options);
                rapid_move_count += 1;
                cur = target;
            }
            ToolMove::Linear { x, y, z, feed } => {
                canned_initial_z = None;
                if !x.is_finite() || !y.is_finite() || !z.is_finite() || !feed.is_finite() {
                    return Err(CamError::non_finite(format!("move {idx} Linear")));
                }
                if feed <= 0.0 {
                    return Err(CamError::invalid_input(
                        context,
                        format!("move {idx} Linear feed must be > 0"),
                    ));
                }
                bump_move_count(&mut expanded_move_count)?;
                let dx = x - cur[0];
                let dy = y - cur[1];
                let dz = z - cur[2];
                let dist = dx.hypot(dy).hypot(dz);
                if dx.abs() <= 1e-9 && dy.abs() <= 1e-9 && dz < -1e-9 {
                    plunge_distance_mm += dist;
                } else {
                    linear_cut_distance_mm += dist;
                }
                cut_time_s += (dist / feed) * 60.0;
                cut_move_count += 1;
                record_feed(feed, &mut min_feed, &mut max_feed);
                cur = [x, y, z];
            }
            ToolMove::ArcCw {
                x,
                y,
                z,
                i,
                j,
                feed,
            } => {
                canned_initial_z = None;
                validate_arc_move(context, idx, cur[0], cur[1], x, y, z, i, j, feed)?;
                bump_move_count(&mut expanded_move_count)?;
                let (_cx, _cy, radius, _a0, da) =
                    compute_arc_sweep(cur[0], cur[1], x, y, i, j, false);
                let dist = (radius * da.abs()).hypot(z - cur[2]);
                arc_cut_distance_mm += dist;
                cut_time_s += (dist / feed) * 60.0;
                cut_move_count += 1;
                record_feed(feed, &mut min_feed, &mut max_feed);
                cur = [x, y, z];
            }
            ToolMove::ArcCcw {
                x,
                y,
                z,
                i,
                j,
                feed,
            } => {
                canned_initial_z = None;
                validate_arc_move(context, idx, cur[0], cur[1], x, y, z, i, j, feed)?;
                bump_move_count(&mut expanded_move_count)?;
                let (_cx, _cy, radius, _a0, da) =
                    compute_arc_sweep(cur[0], cur[1], x, y, i, j, true);
                let dist = (radius * da.abs()).hypot(z - cur[2]);
                arc_cut_distance_mm += dist;
                cut_time_s += (dist / feed) * 60.0;
                cut_move_count += 1;
                record_feed(feed, &mut min_feed, &mut max_feed);
                cur = [x, y, z];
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
                        context,
                        format!("move {idx} DrillStandard feed must be > 0"),
                    ));
                }
                if retract_z <= z {
                    return Err(CamError::invalid_input(
                        context,
                        format!("move {idx} DrillStandard retract_z={retract_z} must be > z={z}"),
                    ));
                }
                let init_z = *canned_initial_z.get_or_insert(cur[2]);
                drill_hole_count += 1;

                // 1. Lateral rapid positioning at cur[2].
                if (x - cur[0]).hypot(y - cur[1]) > 1e-9 {
                    bump_move_count(&mut expanded_move_count)?;
                    let next = [x, y, cur[2]];
                    rapid_distance_mm += (x - cur[0]).hypot(y - cur[1]);
                    rapid_time_s += rapid_time_seconds(cur, next, options);
                    rapid_move_count += 1;
                    cur = next;
                }
                // 2. Vertical rapid descent to R plane.
                if (retract_z - cur[2]).abs() > 1e-9 {
                    bump_move_count(&mut expanded_move_count)?;
                    let next = [x, y, retract_z];
                    rapid_distance_mm += (retract_z - cur[2]).abs();
                    rapid_time_s += rapid_time_seconds(cur, next, options);
                    rapid_move_count += 1;
                }
                // 3. Feed plunge to z_bottom.
                bump_move_count(&mut expanded_move_count)?;
                let cut_d = (retract_z - z).abs();
                drill_cut_distance_mm += cut_d;
                cut_time_s += (cut_d / feed) * 60.0;
                cut_move_count += 1;
                record_feed(feed, &mut min_feed, &mut max_feed);
                cur = [x, y, z];

                // 4. Final rapid retract.
                let final_z = match retract_mode {
                    DrillRetractMode::InitialLevel => init_z,
                    DrillRetractMode::RPlane => retract_z,
                };
                bump_move_count(&mut expanded_move_count)?;
                let next = [x, y, final_z];
                rapid_distance_mm += (final_z - cur[2]).abs();
                rapid_time_s += rapid_time_seconds(cur, next, options);
                rapid_move_count += 1;
                cur = next;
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
                        context,
                        format!("move {idx} DrillPeck feed must be > 0"),
                    ));
                }
                if peck_q <= 0.0 {
                    return Err(CamError::invalid_input(
                        context,
                        format!("move {idx} DrillPeck peck_q must be > 0"),
                    ));
                }
                if retract_z <= z {
                    return Err(CamError::invalid_input(
                        context,
                        format!("move {idx} DrillPeck retract_z={retract_z} must be > z={z}"),
                    ));
                }
                let init_z = *canned_initial_z.get_or_insert(cur[2]);
                drill_hole_count += 1;

                // 1. Lateral rapid positioning at cur[2].
                if (x - cur[0]).hypot(y - cur[1]) > 1e-9 {
                    bump_move_count(&mut expanded_move_count)?;
                    let next = [x, y, cur[2]];
                    rapid_distance_mm += (x - cur[0]).hypot(y - cur[1]);
                    rapid_time_s += rapid_time_seconds(cur, next, options);
                    rapid_move_count += 1;
                    cur = next;
                }
                // 2. Vertical rapid descent to R plane.
                if (retract_z - cur[2]).abs() > 1e-9 {
                    bump_move_count(&mut expanded_move_count)?;
                    let next = [x, y, retract_z];
                    rapid_distance_mm += (retract_z - cur[2]).abs();
                    rapid_time_s += rapid_time_seconds(cur, next, options);
                    rapid_move_count += 1;
                    cur = next;
                }

                // 3. Peck cycle matching emit_expanded_drill & backplot.rs.
                let final_z = match retract_mode {
                    DrillRetractMode::InitialLevel => init_z,
                    DrillRetractMode::RPlane => retract_z,
                };
                let mut cur_depth = retract_z;
                let mut feed_from_z = retract_z;
                while cur_depth > z + 1e-9 {
                    let next_depth = (cur_depth - peck_q).max(z);
                    bump_move_count(&mut expanded_move_count)?;
                    let cut_d = (feed_from_z - next_depth).abs();
                    drill_cut_distance_mm += cut_d;
                    cut_time_s += (cut_d / feed) * 60.0;
                    cut_move_count += 1;
                    peck_count += 1;
                    record_feed(feed, &mut min_feed, &mut max_feed);
                    cur = [x, y, next_depth];

                    if next_depth > z + 1e-9 {
                        bump_move_count(&mut expanded_move_count)?;
                        let up = [x, y, retract_z];
                        rapid_distance_mm += (retract_z - cur[2]).abs();
                        rapid_time_s += rapid_time_seconds(cur, up, options);
                        rapid_move_count += 1;
                        cur = up;

                        let reenter_z =
                            (next_depth + options.peck_retract_clearance_mm).min(retract_z);
                        bump_move_count(&mut expanded_move_count)?;
                        let down = [x, y, reenter_z];
                        rapid_distance_mm += (reenter_z - cur[2]).abs();
                        rapid_time_s += rapid_time_seconds(cur, down, options);
                        rapid_move_count += 1;
                        cur = down;
                        feed_from_z = reenter_z;
                    } else {
                        bump_move_count(&mut expanded_move_count)?;
                        let end_pos = [x, y, final_z];
                        rapid_distance_mm += (final_z - cur[2]).abs();
                        rapid_time_s += rapid_time_seconds(cur, end_pos, options);
                        rapid_move_count += 1;
                        cur = end_pos;
                    }
                    cur_depth = next_depth;
                }
            }
        }
    }

    let total_distance_mm = rapid_distance_mm
        + linear_cut_distance_mm
        + arc_cut_distance_mm
        + plunge_distance_mm
        + drill_cut_distance_mm;
    let total_time_s = rapid_time_s + cut_time_s + overhead_time_s;
    let (min_feed_mm_min, max_feed_mm_min) = if cut_move_count == 0 {
        (0.0, 0.0)
    } else {
        (min_feed, max_feed)
    };

    Ok(CycleTimeReport {
        rapid_distance_mm,
        linear_cut_distance_mm,
        arc_cut_distance_mm,
        plunge_distance_mm,
        drill_cut_distance_mm,
        total_distance_mm,
        rapid_time_s,
        cut_time_s,
        overhead_time_s,
        total_time_s,
        rapid_move_count,
        cut_move_count,
        drill_hole_count,
        peck_count,
        min_feed_mm_min,
        max_feed_mm_min,
    })
}

/// Estimates cycle time and travel distances directly from a [`Toolpath`].
///
/// Charges `options.tool_change_seconds` once for the toolpath's tool and
/// `options.spindle_spinup_seconds` once per [`ToolMove::SpindleOn`] move.
pub fn estimate_toolpath_cycle_time(
    toolpath: &Toolpath,
    options: &CycleTimeOptions,
) -> Result<CycleTimeReport, CamError> {
    if toolpath.tool.tool_number == 0 {
        return Err(CamError::invalid_input(
            "estimate_toolpath_cycle_time",
            "tool_number must be >= 1",
        ));
    }
    if toolpath.moves.is_empty() {
        return Err(CamError::invalid_input(
            "estimate_toolpath_cycle_time",
            "toolpath contains no moves",
        ));
    }
    estimate_moves_cycle_time(
        &toolpath.moves,
        options,
        options.tool_change_seconds,
        "estimate_toolpath_cycle_time",
    )
}

/// Estimates cycle time and travel distances from RS-274 G-code text.
///
/// Note: [`crate::ParsedGcodeProgram`] does not record `M06` tool changes or
/// tool numbers. Therefore `estimate_gcode_cycle_time` charges `0.0` for
/// `tool_change_seconds` (rather than counting `M06` occurrences);
/// `spindle_spinup_seconds` is charged once per [`ToolMove::SpindleOn`] move.
pub fn estimate_gcode_cycle_time(
    gcode_text: &str,
    options: &CycleTimeOptions,
) -> Result<CycleTimeReport, CamError> {
    validate_cycle_time_options(options)?;
    let program = parse_gcode_rs274(gcode_text)?;
    estimate_moves_cycle_time(&program.moves, options, 0.0, "estimate_gcode_cycle_time")
}
