use std::f64::consts::TAU;

use crate::error::CamError;
use crate::gcode::ParsedGcodeProgram;
use crate::toolpath::{DrillRetractMode, StockSpec, ToolMove, ToolSpec, Toolpath};

/// Maximum total number of fixture boxes (`clamps.len() + vise_jaws.len()`) accepted by
/// [`FixtureSet`].
pub const MAX_FIXTURE_BOXES: usize = 256;

const ARC_RADIUS_TOL_MM: f64 = 1e-3;
const CLEARANCE_EPS_MM: f64 = 1e-9;
const DEFAULT_PECK_RETRACT_CLEARANCE_MM: f64 = 0.5;
const GOLDEN_RATIO_CONJ: f64 = 0.618_033_988_749_894_9;
const GOLDEN_SECTION_ITERS: usize = 64;

/// Axis-aligned keepout box representing a clamp, strap, toe clamp, or vise jaw.
///
/// Coordinates are in millimetres in the same workpiece coordinate frame as
/// [`Toolpath`] and [`StockSpec`]. All coordinates must be finite and strictly
/// ordered (`min[i] < max[i]` on all three axes); inverted or zero-thickness
/// boxes are rejected as degenerate.
#[derive(Debug, Clone, PartialEq)]
pub struct ClampBox {
    pub name: String,
    pub min: [f64; 3],
    pub max: [f64; 3],
}

impl ClampBox {
    /// Constructs and validates a [`ClampBox`].
    pub fn new(name: impl Into<String>, min: [f64; 3], max: [f64; 3]) -> Result<Self, CamError> {
        let b = Self {
            name: name.into(),
            min,
            max,
        };
        b.validate()?;
        Ok(b)
    }

    /// Validates that all bounds are finite and strictly positive in extent
    /// (`min[i] < max[i]` for `i in 0..3`).
    pub fn validate(&self) -> Result<(), CamError> {
        for axis in 0..3 {
            if !self.min[axis].is_finite() || !self.max[axis].is_finite() {
                return Err(CamError::non_finite(format!(
                    "ClampBox `{}` axis {axis}",
                    self.name
                )));
            }
            if self.min[axis] >= self.max[axis] {
                return Err(CamError::invalid_input(
                    "ClampBox",
                    format!(
                        "box `{}` has degenerate or inverted bounds on axis {axis}: min={} >= max={}",
                        self.name, self.min[axis], self.max[axis]
                    ),
                ));
            }
        }
        Ok(())
    }
}

/// Collection of workpiece fixturing keepout boxes checked against the tool
/// assembly (cutter, shank, and holder).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FixtureSet {
    pub clamps: Vec<ClampBox>,
    pub vise_jaws: Vec<ClampBox>,
}

impl FixtureSet {
    /// Creates an empty fixture set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Total number of fixture boxes across `clamps` and `vise_jaws`.
    pub fn total_box_count(&self) -> usize {
        self.clamps.len().saturating_add(self.vise_jaws.len())
    }

    /// Validates box count (at most [`MAX_FIXTURE_BOXES`]) and every box's bounds.
    pub fn validate(&self) -> Result<(), CamError> {
        let total = self.total_box_count();
        if total > MAX_FIXTURE_BOXES {
            return Err(CamError::resource_limit(format!(
                "fixture set contains {total} boxes, exceeding limit {MAX_FIXTURE_BOXES}"
            )));
        }
        for b in self.clamps.iter().chain(self.vise_jaws.iter()) {
            b.validate()?;
        }
        Ok(())
    }

    fn all_boxes(&self) -> impl Iterator<Item = &ClampBox> {
        self.clamps.iter().chain(self.vise_jaws.iter())
    }
}

/// Cylindrical geometry of the tool shank and tool holder stacked above the
/// cutter flutes.
///
/// Relative to the current tool tip height `tip_z`:
/// - Cutter: radius `tool.diameter_mm / 2`, `z in [tip_z, tip_z + tool.flute_length_mm]`
/// - Shank: radius `shank_diameter_mm / 2`, `z in [tip_z + tool.flute_length_mm, tip_z + gauge_length_mm]`
/// - Holder: radius `holder_diameter_mm / 2`, `z in [tip_z + gauge_length_mm, tip_z + gauge_length_mm + holder_length_mm]`
#[derive(Debug, Clone, PartialEq)]
pub struct HolderSpec {
    pub shank_diameter_mm: f64,
    /// Distance from the tool tip to the bottom face of the holder (mm).
    pub gauge_length_mm: f64,
    pub holder_diameter_mm: f64,
    pub holder_length_mm: f64,
}

impl HolderSpec {
    /// Constructs a [`HolderSpec`] after validating self-consistency (finite,
    /// strictly positive dimensions, and `holder_diameter_mm >= shank_diameter_mm`).
    pub fn new(
        shank_diameter_mm: f64,
        gauge_length_mm: f64,
        holder_diameter_mm: f64,
        holder_length_mm: f64,
    ) -> Result<Self, CamError> {
        let spec = Self {
            shank_diameter_mm,
            gauge_length_mm,
            holder_diameter_mm,
            holder_length_mm,
        };
        spec.validate_self()?;
        Ok(spec)
    }

    fn validate_self(&self) -> Result<(), CamError> {
        if !self.shank_diameter_mm.is_finite()
            || !self.gauge_length_mm.is_finite()
            || !self.holder_diameter_mm.is_finite()
            || !self.holder_length_mm.is_finite()
        {
            return Err(CamError::non_finite("HolderSpec"));
        }
        if self.shank_diameter_mm <= 0.0
            || self.gauge_length_mm <= 0.0
            || self.holder_diameter_mm <= 0.0
            || self.holder_length_mm <= 0.0
        {
            return Err(CamError::invalid_input(
                "HolderSpec",
                "all holder and shank dimensions must be > 0",
            ));
        }
        if self.holder_diameter_mm < self.shank_diameter_mm {
            return Err(CamError::invalid_input(
                "HolderSpec",
                format!(
                    "holder_diameter_mm={} must be >= shank_diameter_mm={}",
                    self.holder_diameter_mm, self.shank_diameter_mm
                ),
            ));
        }
        Ok(())
    }

    /// Validates this holder specification together with `tool`.
    pub fn validate(&self, tool: &ToolSpec) -> Result<(), CamError> {
        validate_tool(tool)?;
        self.validate_self()?;
        if self.gauge_length_mm < tool.flute_length_mm {
            return Err(CamError::invalid_input(
                "HolderSpec",
                format!(
                    "gauge_length_mm={} must be >= tool.flute_length_mm={}",
                    self.gauge_length_mm, tool.flute_length_mm
                ),
            ));
        }
        Ok(())
    }
}

/// Controls required clearance margin, arc chordal linearization tolerance, and
/// sample budget for fixture clearance checking.
#[derive(Debug, Clone, PartialEq)]
pub struct ClearanceOptions {
    /// Minimum required clearance (mm). Any body passing closer than
    /// `min_clearance_mm` to an obstacle is reported as a [`FixtureViolation`].
    pub min_clearance_mm: f64,
    /// Maximum chordal deviation (sagitta, mm) when linearizing `G02`/`G03` arcs.
    ///
    /// Arc chord checks inflate the effective cylinder XY radius by the actual
    /// chord sagitta `R * (1 - cos(dphi / 2)) <= arc_tolerance_mm`, so a grazing
    /// arc is conservatively detected even when linearized coarsely.
    pub arc_tolerance_mm: f64,
    /// Maximum total swept motion segments (linear, rapid, drill sub-moves, and
    /// linearized arc chords) evaluated before failing with
    /// [`CamError::ResourceLimit`].
    pub max_samples: usize,
}

impl Default for ClearanceOptions {
    fn default() -> Self {
        Self {
            min_clearance_mm: 0.0,
            arc_tolerance_mm: 0.05,
            max_samples: 65_536,
        }
    }
}

impl ClearanceOptions {
    /// Validates finite values, `min_clearance_mm >= 0`, `arc_tolerance_mm > 0`,
    /// and `max_samples > 0`.
    pub fn validate(&self) -> Result<(), CamError> {
        if !self.min_clearance_mm.is_finite() || !self.arc_tolerance_mm.is_finite() {
            return Err(CamError::non_finite("ClearanceOptions"));
        }
        if self.min_clearance_mm < 0.0 {
            return Err(CamError::invalid_input(
                "ClearanceOptions::min_clearance_mm",
                format!("min_clearance_mm={} must be >= 0", self.min_clearance_mm),
            ));
        }
        if self.arc_tolerance_mm <= 0.0 {
            return Err(CamError::invalid_input(
                "ClearanceOptions::arc_tolerance_mm",
                format!("arc_tolerance_mm={} must be > 0", self.arc_tolerance_mm),
            ));
        }
        if self.max_samples == 0 {
            return Err(CamError::invalid_input(
                "ClearanceOptions::max_samples",
                "max_samples must be > 0",
            ));
        }
        Ok(())
    }
}

/// Which cylindrical portion of the tool assembly collided or breached clearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolBody {
    Cutter,
    Shank,
    Holder,
}

/// Whether the offending motion segment was a rapid traverse or a feed move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixtureMoveKind {
    Rapid,
    Feed,
}

/// A single fixture or holder-into-stock clearance violation recorded for a move.
#[derive(Debug, Clone, PartialEq)]
pub struct FixtureViolation {
    /// Index into `Toolpath::moves` or `ParsedGcodeProgram::moves`.
    pub move_index: usize,
    /// Tool assembly body that violated clearance.
    pub body: ToolBody,
    /// Name of the offending [`ClampBox`], or `"stock"` for holder-into-stock violations.
    pub fixture: String,
    /// Intrusion into the required clearance zone: `opts.min_clearance_mm - clearance_mm`
    /// (equals physical penetration depth when `opts.min_clearance_mm == 0.0`).
    pub penetration_mm: f64,
    /// Motion kind (`Rapid` or `Feed`) of the violating segment.
    pub kind: FixtureMoveKind,
}

/// Summary report returned by [`check_toolpath_fixture_clearance`] and
/// [`check_gcode_fixture_clearance`].
#[derive(Debug, Clone, PartialEq)]
pub struct FixtureClearanceReport {
    /// Minimum signed Euclidean clearance (mm) observed across all checked moves,
    /// fixture boxes, and holder-vs-stock checks. Negative values indicate
    /// physical penetration.
    pub min_clearance_mm: f64,
    /// All violations where signed clearance fell below `opts.min_clearance_mm`.
    pub violations: Vec<FixtureViolation>,
}

/// Checks every motion move in `tp` against `fixtures` (for cutter, shank, and
/// holder) and against `tp.stock` (for holder-into-stock collisions).
pub fn check_toolpath_fixture_clearance(
    tp: &Toolpath,
    holder: &HolderSpec,
    fixtures: &FixtureSet,
    opts: &ClearanceOptions,
) -> Result<FixtureClearanceReport, CamError> {
    if tp.moves.is_empty() {
        return Err(CamError::invalid_input(
            "check_toolpath_fixture_clearance",
            "toolpath contains no moves",
        ));
    }
    check_moves_fixture_clearance(
        &tp.moves,
        &tp.tool,
        holder,
        fixtures,
        &tp.stock,
        opts,
        "check_toolpath_fixture_clearance",
    )
}

/// Checks every motion move in a parsed RS-274 G-code program against `fixtures`
/// (for cutter, shank, and holder) and against `stock` (for holder-into-stock
/// collisions).
pub fn check_gcode_fixture_clearance(
    prog: &ParsedGcodeProgram,
    tool: &ToolSpec,
    holder: &HolderSpec,
    fixtures: &FixtureSet,
    stock: &StockSpec,
    opts: &ClearanceOptions,
) -> Result<FixtureClearanceReport, CamError> {
    if !prog.metric_mm || !prog.absolute_mode {
        return Err(CamError::invalid_input(
            "check_gcode_fixture_clearance",
            "parsed G-code program must be in metric (G21) absolute (G90) mode",
        ));
    }
    if prog.moves.is_empty() {
        return Err(CamError::invalid_input(
            "check_gcode_fixture_clearance",
            "parsed G-code program contains no moves",
        ));
    }
    check_moves_fixture_clearance(
        &prog.moves,
        tool,
        holder,
        fixtures,
        stock,
        opts,
        "check_gcode_fixture_clearance",
    )
}

/// Enforces that a [`FixtureClearanceReport`] has zero violations, returning
/// [`CamError::VerificationFailed`] with a diagnostic summary if any exist.
pub fn enforce_fixture_clearance(report: &FixtureClearanceReport) -> Result<(), CamError> {
    if report.violations.is_empty() {
        return Ok(());
    }
    let worst = report
        .violations
        .iter()
        .max_by(|a, b| a.penetration_mm.total_cmp(&b.penetration_mm))
        .expect("non-empty violations");
    Err(CamError::VerificationFailed {
        detail: format!(
            "{} fixture clearance violation(s) detected (min_clearance={:.4} mm; worst: move {} {:?} {:?} vs `{}` penetration {:.4} mm)",
            report.violations.len(),
            report.min_clearance_mm,
            worst.move_index,
            worst.kind,
            worst.body,
            worst.fixture,
            worst.penetration_mm
        ),
    })
}

fn validate_tool(tool: &ToolSpec) -> Result<(), CamError> {
    if tool.tool_number == 0 {
        return Err(CamError::invalid_input(
            "ToolSpec",
            "tool_number must be >= 1",
        ));
    }
    if !tool.diameter_mm.is_finite() || !tool.flute_length_mm.is_finite() {
        return Err(CamError::non_finite("ToolSpec"));
    }
    if tool.diameter_mm <= 0.0 || tool.flute_length_mm <= 0.0 {
        return Err(CamError::invalid_input(
            "ToolSpec",
            "diameter_mm and flute_length_mm must be > 0",
        ));
    }
    Ok(())
}

fn validate_stock(stock: &StockSpec) -> Result<(), CamError> {
    if !stock.min_x.is_finite()
        || !stock.max_x.is_finite()
        || !stock.min_y.is_finite()
        || !stock.max_y.is_finite()
        || !stock.top_z.is_finite()
        || !stock.bottom_z.is_finite()
    {
        return Err(CamError::non_finite("StockSpec"));
    }
    if stock.max_x <= stock.min_x || stock.max_y <= stock.min_y || stock.top_z <= stock.bottom_z {
        return Err(CamError::invalid_input(
            "StockSpec",
            "requires max_x > min_x, max_y > min_y, and top_z > bottom_z",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct CylinderBody {
    body: ToolBody,
    radius: f64,
    z_lo: f64,
    z_hi: f64,
}

struct CheckState<'a> {
    bodies: Vec<CylinderBody>,
    holder_body: CylinderBody,
    fixtures: &'a FixtureSet,
    stock: &'a StockSpec,
    opts: &'a ClearanceOptions,
    samples_used: usize,
    min_clearance_mm: f64,
    violations: Vec<FixtureViolation>,
}

impl<'a> CheckState<'a> {
    fn new(
        tool: &ToolSpec,
        holder: &HolderSpec,
        fixtures: &'a FixtureSet,
        stock: &'a StockSpec,
        opts: &'a ClearanceOptions,
    ) -> Self {
        let cutter = CylinderBody {
            body: ToolBody::Cutter,
            radius: 0.5 * tool.diameter_mm,
            z_lo: 0.0,
            z_hi: tool.flute_length_mm,
        };
        let holder_body = CylinderBody {
            body: ToolBody::Holder,
            radius: 0.5 * holder.holder_diameter_mm,
            z_lo: holder.gauge_length_mm,
            z_hi: holder.gauge_length_mm + holder.holder_length_mm,
        };
        let mut bodies = Vec::with_capacity(3);
        bodies.push(cutter);
        if holder.gauge_length_mm > tool.flute_length_mm {
            bodies.push(CylinderBody {
                body: ToolBody::Shank,
                radius: 0.5 * holder.shank_diameter_mm,
                z_lo: tool.flute_length_mm,
                z_hi: holder.gauge_length_mm,
            });
        }
        bodies.push(holder_body);
        Self {
            bodies,
            holder_body,
            fixtures,
            stock,
            opts,
            samples_used: 0,
            min_clearance_mm: f64::INFINITY,
            violations: Vec::new(),
        }
    }

    fn consume_sample(&mut self, context: &str) -> Result<(), CamError> {
        let next = self.samples_used.checked_add(1).ok_or_else(|| {
            CamError::resource_limit(format!("{context}: sample counter overflow"))
        })?;
        if next > self.opts.max_samples {
            return Err(CamError::resource_limit(format!(
                "{context}: sample count exceeded max_samples={}",
                self.opts.max_samples
            )));
        }
        self.samples_used = next;
        Ok(())
    }

    fn record_clearance(
        &mut self,
        clearance: f64,
        move_index: usize,
        body: ToolBody,
        fixture: &str,
        kind: FixtureMoveKind,
    ) {
        if clearance < self.min_clearance_mm {
            self.min_clearance_mm = clearance;
        }
        if clearance < self.opts.min_clearance_mm - CLEARANCE_EPS_MM {
            let penetration_mm = (self.opts.min_clearance_mm - clearance).max(0.0);
            if let Some(existing) = self.violations.iter_mut().find(|v| {
                v.move_index == move_index
                    && v.body == body
                    && v.kind == kind
                    && v.fixture == fixture
            }) {
                if penetration_mm > existing.penetration_mm {
                    existing.penetration_mm = penetration_mm;
                }
            } else {
                self.violations.push(FixtureViolation {
                    move_index,
                    body,
                    fixture: fixture.to_string(),
                    penetration_mm,
                    kind,
                });
            }
        }
    }

    fn check_segment(
        &mut self,
        p0: [f64; 3],
        p1: [f64; 3],
        sagitta_mm: f64,
        move_index: usize,
        kind: FixtureMoveKind,
        context: &str,
    ) -> Result<(), CamError> {
        self.consume_sample(context)?;

        // Check all three stacked bodies against every fixture box.
        for bx in self.fixtures.all_boxes() {
            for idx in 0..self.bodies.len() {
                let cyl = self.bodies[idx];
                let eff_r = cyl.radius + sagitta_mm;
                let clearance = segment_cylinder_box_clearance(
                    p0,
                    p1,
                    eff_r,
                    cyl.z_lo,
                    cyl.z_hi,
                    [bx.min[0], bx.min[1]],
                    [bx.max[0], bx.max[1]],
                    Some(bx.min[2]),
                    bx.max[2],
                );
                self.record_clearance(clearance, move_index, cyl.body, &bx.name, kind);
            }
        }

        // Check Holder cylinder against stock (holder face must not drop below stock.top_z
        // while overlapping stock XY footprint).
        let holder = self.holder_body;
        let holder_stock_clearance = segment_cylinder_box_clearance(
            p0,
            p1,
            holder.radius + sagitta_mm,
            holder.z_lo,
            holder.z_hi,
            [self.stock.min_x, self.stock.min_y],
            [self.stock.max_x, self.stock.max_y],
            None,
            self.stock.top_z,
        );
        self.record_clearance(
            holder_stock_clearance,
            move_index,
            ToolBody::Holder,
            "stock",
            kind,
        );

        Ok(())
    }
}

fn check_moves_fixture_clearance(
    moves: &[ToolMove],
    tool: &ToolSpec,
    holder: &HolderSpec,
    fixtures: &FixtureSet,
    stock: &StockSpec,
    opts: &ClearanceOptions,
    context: &str,
) -> Result<FixtureClearanceReport, CamError> {
    holder.validate(tool)?;
    validate_stock(stock)?;
    fixtures.validate()?;
    opts.validate()?;

    let mut state = CheckState::new(tool, holder, fixtures, stock, opts);
    let mut cur: Option<[f64; 3]> = None;
    let mut canned_initial_z: Option<f64> = None;

    for (idx, mv) in moves.iter().enumerate() {
        match *mv {
            ToolMove::SpindleOn { rpm } => {
                canned_initial_z = None;
                if rpm == 0 {
                    return Err(CamError::invalid_input(context, "spindle_rpm must be > 0"));
                }
            }
            ToolMove::CycleCancel | ToolMove::SpindleOff | ToolMove::ProgramEnd => {
                canned_initial_z = None;
            }
            ToolMove::Rapid { x, y, z } => {
                canned_initial_z = None;
                if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                    return Err(CamError::non_finite(format!("move {idx} Rapid")));
                }
                let target = [x, y, z];
                let start = cur.unwrap_or(target);
                state.check_segment(start, target, 0.0, idx, FixtureMoveKind::Rapid, context)?;
                cur = Some(target);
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
                let target = [x, y, z];
                let start = cur.unwrap_or([0.0, 0.0, 0.0]);
                state.check_segment(start, target, 0.0, idx, FixtureMoveKind::Feed, context)?;
                cur = Some(target);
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
                let start = cur.unwrap_or([0.0, 0.0, 0.0]);
                check_arc_move(
                    &mut state,
                    start,
                    [x, y, z],
                    i,
                    j,
                    feed,
                    false,
                    idx,
                    context,
                )?;
                cur = Some([x, y, z]);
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
                let start = cur.unwrap_or([0.0, 0.0, 0.0]);
                check_arc_move(&mut state, start, [x, y, z], i, j, feed, true, idx, context)?;
                cur = Some([x, y, z]);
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
                let init_z =
                    *canned_initial_z.get_or_insert_with(|| cur.map_or(retract_z, |p| p[2]));
                let mut pos = cur.unwrap_or([x, y, init_z]);
                let end = check_drill_move(
                    &mut state,
                    &mut pos,
                    init_z,
                    x,
                    y,
                    z,
                    retract_z,
                    None,
                    retract_mode,
                    idx,
                    context,
                )?;
                cur = Some(end);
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
                let init_z =
                    *canned_initial_z.get_or_insert_with(|| cur.map_or(retract_z, |p| p[2]));
                let mut pos = cur.unwrap_or([x, y, init_z]);
                let end = check_drill_move(
                    &mut state,
                    &mut pos,
                    init_z,
                    x,
                    y,
                    z,
                    retract_z,
                    Some(peck_q),
                    retract_mode,
                    idx,
                    context,
                )?;
                cur = Some(end);
            }
        }
    }

    Ok(FixtureClearanceReport {
        min_clearance_mm: state.min_clearance_mm,
        violations: state.violations,
    })
}

#[allow(clippy::too_many_arguments)]
fn check_arc_move(
    state: &mut CheckState<'_>,
    start: [f64; 3],
    end: [f64; 3],
    i: f64,
    j: f64,
    feed: f64,
    ccw: bool,
    move_index: usize,
    context: &str,
) -> Result<(), CamError> {
    if !end[0].is_finite()
        || !end[1].is_finite()
        || !end[2].is_finite()
        || !i.is_finite()
        || !j.is_finite()
        || !feed.is_finite()
    {
        return Err(CamError::non_finite(format!("move {move_index} Arc")));
    }
    if feed <= 0.0 {
        return Err(CamError::invalid_input(
            context,
            format!("move {move_index} Arc feed must be > 0"),
        ));
    }
    let cx = start[0] + i;
    let cy = start[1] + j;
    let r_start = i.hypot(j);
    let r_end = (end[0] - cx).hypot(end[1] - cy);
    if r_start <= 1e-6 || (r_start - r_end).abs() > ARC_RADIUS_TOL_MM {
        return Err(CamError::invalid_input(
            context,
            format!("move {move_index} arc radius mismatch r_start={r_start:.6} r_end={r_end:.6}"),
        ));
    }

    let (cx, cy, radius, a0, da) = compute_arc_sweep(start[0], start[1], end[0], end[1], i, j, ccw);
    let remaining = state.opts.max_samples.saturating_sub(state.samples_used);
    let segs = arc_segment_count_checked(
        radius,
        da.abs(),
        state.opts.arc_tolerance_mm,
        remaining,
        context,
    )?;

    // Exact chord sagitta for each chord: R * (1 - cos(dphi / 2)) = 2 * R * sin^2(dphi / 4).
    let half_chord_angle = 0.5 * (da.abs() / segs as f64);
    let sin_quarter = (0.5 * half_chord_angle).sin();
    let sagitta = 2.0 * radius * sin_quarter * sin_quarter;

    let mut prev = start;
    for s in 1..=segs {
        let next = if s == segs {
            end
        } else {
            let t = s as f64 / segs as f64;
            let ang = a0 + t * da;
            [
                cx + radius * ang.cos(),
                cy + radius * ang.sin(),
                start[2] + t * (end[2] - start[2]),
            ]
        };
        state.check_segment(
            prev,
            next,
            sagitta,
            move_index,
            FixtureMoveKind::Feed,
            context,
        )?;
        prev = next;
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn check_drill_move(
    state: &mut CheckState<'_>,
    pos: &mut [f64; 3],
    init_z: f64,
    x: f64,
    y: f64,
    z_bottom: f64,
    retract_z: f64,
    peck_q: Option<f64>,
    retract_mode: DrillRetractMode,
    move_index: usize,
    context: &str,
) -> Result<[f64; 3], CamError> {
    // 1. Lateral rapid positioning at current Z if needed.
    if (x - pos[0]).hypot(y - pos[1]) > 1e-9 {
        let next = [x, y, pos[2]];
        state.check_segment(*pos, next, 0.0, move_index, FixtureMoveKind::Rapid, context)?;
        *pos = next;
    }

    // 2. Vertical rapid positioning to R plane if needed.
    if (retract_z - pos[2]).abs() > 1e-9 {
        let next = [x, y, retract_z];
        state.check_segment(*pos, next, 0.0, move_index, FixtureMoveKind::Rapid, context)?;
        *pos = next;
    }

    let final_z = match retract_mode {
        DrillRetractMode::InitialLevel => init_z,
        DrillRetractMode::RPlane => retract_z,
    };

    // 3. Feed plunge and rapid retract(s).
    match peck_q {
        None => {
            let bottom = [x, y, z_bottom];
            state.check_segment(
                *pos,
                bottom,
                0.0,
                move_index,
                FixtureMoveKind::Feed,
                context,
            )?;
            *pos = bottom;

            let end = [x, y, final_z];
            state.check_segment(*pos, end, 0.0, move_index, FixtureMoveKind::Rapid, context)?;
            *pos = end;
        }
        Some(q) => {
            let mut cur_depth = retract_z;
            while cur_depth > z_bottom + 1e-9 {
                let next_depth = (cur_depth - q).max(z_bottom);
                let plunge_end = [x, y, next_depth];
                state.check_segment(
                    *pos,
                    plunge_end,
                    0.0,
                    move_index,
                    FixtureMoveKind::Feed,
                    context,
                )?;
                *pos = plunge_end;

                if next_depth > z_bottom + 1e-9 {
                    let up = [x, y, retract_z];
                    state.check_segment(
                        *pos,
                        up,
                        0.0,
                        move_index,
                        FixtureMoveKind::Rapid,
                        context,
                    )?;
                    *pos = up;

                    let reenter_z = (next_depth + DEFAULT_PECK_RETRACT_CLEARANCE_MM).min(retract_z);
                    let down = [x, y, reenter_z];
                    state.check_segment(
                        *pos,
                        down,
                        0.0,
                        move_index,
                        FixtureMoveKind::Rapid,
                        context,
                    )?;
                    *pos = down;
                } else {
                    let end = [x, y, final_z];
                    state.check_segment(
                        *pos,
                        end,
                        0.0,
                        move_index,
                        FixtureMoveKind::Rapid,
                        context,
                    )?;
                    *pos = end;
                }
                cur_depth = next_depth;
            }
        }
    }

    Ok(*pos)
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

/// Same chordal formula as `post.rs:arc_segment_count`, enforcing the caller's
/// remaining `max_samples` budget instead of silently clamping.
fn arc_segment_count_checked(
    radius: f64,
    abs_sweep: f64,
    tol_mm: f64,
    remaining_samples: usize,
    context: &str,
) -> Result<usize, CamError> {
    if radius <= 1e-12 || abs_sweep <= 1e-12 {
        if remaining_samples == 0 {
            return Err(CamError::resource_limit(format!(
                "{context}: max_samples exceeded"
            )));
        }
        return Ok(1);
    }
    let cos_arg = (1.0 - tol_mm / radius).clamp(-1.0, 1.0);
    let dphi = 2.0 * cos_arg.acos();
    if !dphi.is_finite() || dphi <= 1e-12 {
        return Err(CamError::resource_limit(format!(
            "{context}: arc linearization exceeded max_samples (arc_tolerance_mm too small for radius {radius:.4})"
        )));
    }
    let n_f = (abs_sweep / dphi).ceil();
    if !n_f.is_finite() || n_f > remaining_samples as f64 {
        return Err(CamError::resource_limit(format!(
            "{context}: arc linearization requires {n_f:.0} samples, exceeding remaining budget {remaining_samples}"
        )));
    }
    let n = (n_f as usize).max(1);
    if n > remaining_samples {
        return Err(CamError::resource_limit(format!(
            "{context}: arc linearization requires {n} samples, exceeding remaining budget {remaining_samples}"
        )));
    }
    Ok(n)
}

/// Combines signed XY clearance and signed Z clearance of a vertical cylinder
/// against an axis-aligned box into exact 3D Euclidean signed clearance.
#[inline]
fn combine_xy_z(s_xy: f64, s_z: f64) -> f64 {
    if s_xy > 0.0 && s_z > 0.0 {
        s_xy.hypot(s_z)
    } else if s_xy > 0.0 {
        s_xy
    } else if s_z > 0.0 {
        s_z
    } else {
        s_xy.max(s_z)
    }
}

#[inline]
fn eval_s_z(tip_z: f64, cyl_z_lo: f64, cyl_z_hi: f64, bz0: Option<f64>, bz1: f64) -> f64 {
    let from_top = (tip_z + cyl_z_lo) - bz1;
    match bz0 {
        Some(z0) => from_top.max(z0 - (tip_z + cyl_z_hi)),
        None => from_top,
    }
}

/// Exact signed XY distance between a disk of radius `r` centered at `p` and
/// axis-aligned rectangle `[bmin, bmax]`. Negative values equal `-MTD` in XY.
#[inline]
fn point_2d_aabb_signed_clearance(p: [f64; 2], r: f64, bmin: [f64; 2], bmax: [f64; 2]) -> f64 {
    let dx = (bmin[0] - p[0]).max(0.0).max(p[0] - bmax[0]);
    let dy = (bmin[1] - p[1]).max(0.0).max(p[1] - bmax[1]);
    if dx > 0.0 || dy > 0.0 {
        dx.hypot(dy) - r
    } else {
        let inner = (p[0] - bmin[0])
            .min(bmax[0] - p[0])
            .min(p[1] - bmin[1])
            .min(bmax[1] - p[1]);
        -(r + inner)
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn point_cylinder_box_clearance(
    p: [f64; 3],
    cyl_r: f64,
    cyl_z_lo: f64,
    cyl_z_hi: f64,
    bmin_xy: [f64; 2],
    bmax_xy: [f64; 2],
    bz0: Option<f64>,
    bz1: f64,
) -> f64 {
    let s_xy = point_2d_aabb_signed_clearance([p[0], p[1]], cyl_r, bmin_xy, bmax_xy);
    let s_z = eval_s_z(p[2], cyl_z_lo, cyl_z_hi, bz0, bz1);
    combine_xy_z(s_xy, s_z)
}

/// Liang-Barsky clip of 2D segment `a -> b` against axis-aligned rectangle
/// `[bmin, bmax]`. Returns `Some((t_in, t_out))` with `0 <= t_in <= t_out <= 1`
/// if the segment intersects the rectangle.
fn clip_segment_2d_aabb(
    a: [f64; 2],
    b: [f64; 2],
    bmin: [f64; 2],
    bmax: [f64; 2],
) -> Option<(f64, f64)> {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let mut t0 = 0.0_f64;
    let mut t1 = 1.0_f64;

    let clip = |p: f64, q: f64, t0: &mut f64, t1: &mut f64| -> bool {
        if p.abs() <= 1e-15 {
            q >= 0.0
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > *t1 {
                    return false;
                }
                if r > *t0 {
                    *t0 = r;
                }
            } else {
                if r < *t0 {
                    return false;
                }
                if r < *t1 {
                    *t1 = r;
                }
            }
            true
        }
    };

    if !clip(-dx, a[0] - bmin[0], &mut t0, &mut t1) {
        return None;
    }
    if !clip(dx, bmax[0] - a[0], &mut t0, &mut t1) {
        return None;
    }
    if !clip(-dy, a[1] - bmin[1], &mut t0, &mut t1) {
        return None;
    }
    if !clip(dy, bmax[1] - a[1], &mut t0, &mut t1) {
        return None;
    }
    if t0 <= t1 { Some((t0, t1)) } else { None }
}

/// Exact analytical minimum of `point_2d_aabb_signed_clearance(a + t*(b - a), r, bmin, bmax)`
/// over `t in [0, 1]`, returning `(min_s_xy, t_star, clip_interval)`.
fn segment_2d_aabb_signed_clearance(
    a: [f64; 2],
    b: [f64; 2],
    r: f64,
    bmin: [f64; 2],
    bmax: [f64; 2],
) -> (f64, f64, Option<(f64, f64)>) {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-24 {
        let s = point_2d_aabb_signed_clearance(a, r, bmin, bmax);
        return (s, 0.0, clip_segment_2d_aabb(a, b, bmin, bmax));
    }

    if let Some((t_in, t_out)) = clip_segment_2d_aabb(a, b, bmin, bmax) {
        // Inside [t_in, t_out], maximize inner_dist(t) = min_k (c_k + m_k * t).
        let lines = [
            (a[0] - bmin[0], dx),
            (bmax[0] - a[0], -dx),
            (a[1] - bmin[1], dy),
            (bmax[1] - a[1], -dy),
        ];
        let mut best_t = t_in;
        let mut best_s =
            point_2d_aabb_signed_clearance([a[0] + t_in * dx, a[1] + t_in * dy], r, bmin, bmax);
        let mut consider = |t: f64| {
            let tc = t.clamp(t_in, t_out);
            let s = point_2d_aabb_signed_clearance([a[0] + tc * dx, a[1] + tc * dy], r, bmin, bmax);
            if s < best_s {
                best_s = s;
                best_t = tc;
            }
        };
        consider(t_out);
        for i in 0..4 {
            for j in (i + 1)..4 {
                let dm = lines[i].1 - lines[j].1;
                if dm.abs() > 1e-15 {
                    let t = (lines[j].0 - lines[i].0) / dm;
                    if t >= t_in && t <= t_out {
                        consider(t);
                    }
                }
            }
        }
        return (best_s, best_t, Some((t_in, t_out)));
    }

    // Disjoint segment and rectangle: minimum distance occurs at segment endpoints
    // or at the orthogonal projection of one of the 4 rectangle corners onto the segment.
    let mut best_t = 0.0_f64;
    let mut best_s = point_2d_aabb_signed_clearance(a, r, bmin, bmax);
    let mut consider = |t: f64| {
        let tc = t.clamp(0.0, 1.0);
        let s = point_2d_aabb_signed_clearance([a[0] + tc * dx, a[1] + tc * dy], r, bmin, bmax);
        if s < best_s {
            best_s = s;
            best_t = tc;
        }
    };
    consider(1.0);
    let corners = [
        [bmin[0], bmin[1]],
        [bmax[0], bmin[1]],
        [bmin[0], bmax[1]],
        [bmax[0], bmax[1]],
    ];
    for c in corners {
        let t = ((c[0] - a[0]) * dx + (c[1] - a[1]) * dy) / len2;
        consider(t);
    }

    (best_s, best_t, None)
}

/// Minimum signed 3D clearance between a vertical cylinder swept linearly from
/// `p0` to `p1` and an axis-aligned box (or semi-infinite column below `bz1` when
/// `bz0` is `None`).
#[allow(clippy::too_many_arguments)]
fn segment_cylinder_box_clearance(
    p0: [f64; 3],
    p1: [f64; 3],
    cyl_r: f64,
    cyl_z_lo: f64,
    cyl_z_hi: f64,
    bmin_xy: [f64; 2],
    bmax_xy: [f64; 2],
    bz0: Option<f64>,
    bz1: f64,
) -> f64 {
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let dz = p1[2] - p0[2];

    let flat_xy = dx.abs() <= 1e-12 && dy.abs() <= 1e-12;
    let flat_z = dz.abs() <= 1e-12;

    if flat_xy && flat_z {
        return point_cylinder_box_clearance(
            p0, cyl_r, cyl_z_lo, cyl_z_hi, bmin_xy, bmax_xy, bz0, bz1,
        );
    }

    // Horizontal move: exact O(1) analytical solution.
    if flat_z {
        let (min_s_xy, _, _) = segment_2d_aabb_signed_clearance(
            [p0[0], p0[1]],
            [p1[0], p1[1]],
            cyl_r,
            bmin_xy,
            bmax_xy,
        );
        let s_z = eval_s_z(p0[2], cyl_z_lo, cyl_z_hi, bz0, bz1);
        return combine_xy_z(min_s_xy, s_z);
    }

    // Vertical move: exact O(1) analytical solution.
    if flat_xy {
        let s_xy = point_2d_aabb_signed_clearance([p0[0], p0[1]], cyl_r, bmin_xy, bmax_xy);
        let z_lo_move = p0[2].min(p1[2]);
        let z_hi_move = p0[2].max(p1[2]);
        let z_star = match bz0 {
            Some(z0) => {
                let z_mid = 0.5 * ((z0 - cyl_z_hi) + (bz1 - cyl_z_lo));
                z_mid.clamp(z_lo_move, z_hi_move)
            }
            None => z_lo_move,
        };
        let min_s_z = eval_s_z(z_star, cyl_z_lo, cyl_z_hi, bz0, bz1);
        return combine_xy_z(s_xy, min_s_z);
    }

    // General 3D sloped move: partition [0, 1] at every Z/XY regime boundary so
    // the objective is unimodal on each sub-interval, then minimize each via
    // golden-section search.
    let eval = |t: f64| {
        point_cylinder_box_clearance(
            [p0[0] + t * dx, p0[1] + t * dy, p0[2] + t * dz],
            cyl_r,
            cyl_z_lo,
            cyl_z_hi,
            bmin_xy,
            bmax_xy,
            bz0,
            bz1,
        )
    };

    let (_, t_xy_min, clip_xy) =
        segment_2d_aabb_signed_clearance([p0[0], p0[1]], [p1[0], p1[1]], cyl_r, bmin_xy, bmax_xy);

    let mut splits = [0.0_f64; 10];
    let mut n = 0usize;
    let mut push_split = |t: f64| {
        if t.is_finite() {
            let tc = t.clamp(0.0, 1.0);
            if n < splits.len() {
                splits[n] = tc;
                n += 1;
            }
        }
    };

    push_split(0.0);
    push_split(1.0);
    push_split(t_xy_min);
    if let Some((t_in, t_out)) = clip_xy {
        push_split(t_in);
        push_split(t_out);
    }

    let t_top = ((bz1 - cyl_z_lo) - p0[2]) / dz;
    push_split(t_top);
    if let Some(z0) = bz0 {
        let t_bot = ((z0 - cyl_z_hi) - p0[2]) / dz;
        push_split(t_bot);
        push_split(0.5 * (t_top + t_bot));
    }

    let slice = &mut splits[..n];
    slice.sort_by(f64::total_cmp);

    let mut best = eval(slice[0]);
    for &t in &slice[1..] {
        best = best.min(eval(t));
    }

    for pair in slice.windows(2) {
        let a = pair[0];
        let b = pair[1];
        if b - a <= 1e-13 {
            continue;
        }
        best = best.min(golden_section_min(a, b, eval));
    }

    best
}

fn golden_section_min(mut a: f64, mut b: f64, f: impl Fn(f64) -> f64) -> f64 {
    let mut c = b - GOLDEN_RATIO_CONJ * (b - a);
    let mut d = a + GOLDEN_RATIO_CONJ * (b - a);
    let mut fc = f(c);
    let mut fd = f(d);
    let mut best = fc.min(fd);

    for _ in 0..GOLDEN_SECTION_ITERS {
        if b - a <= 1e-13 {
            break;
        }
        if fc < fd {
            b = d;
            d = c;
            fd = fc;
            c = b - GOLDEN_RATIO_CONJ * (b - a);
            fc = f(c);
            best = best.min(fc);
        } else {
            a = c;
            c = d;
            fc = fd;
            d = a + GOLDEN_RATIO_CONJ * (b - a);
            fd = f(d);
            best = best.min(fd);
        }
    }

    best.min(f(0.5 * (a + b)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_2d_segment_to_aabb_clearance_outside_and_inside() {
        let bmin = [10.0, 10.0];
        let bmax = [20.0, 20.0];
        let r = 3.0;

        // Horizontal pass 2 mm clear of left edge (x = 5, radius 3 -> gap = 2).
        let (s, _, clip) = segment_2d_aabb_signed_clearance([5.0, 0.0], [5.0, 30.0], r, bmin, bmax);
        assert!(clip.is_none());
        assert!((s - 2.0).abs() < 1e-12, "got {s}");

        // 45-degree diagonal grazing corner (10, 10) from (5, 11) to (11, 5):
        // Closest point on line x + y = 16 to (10, 10) is (8, 8), dist = sqrt(8).
        let (s, _, clip) =
            segment_2d_aabb_signed_clearance([5.0, 11.0], [11.0, 5.0], r, bmin, bmax);
        assert!(clip.is_none());
        let expected = 8.0_f64.sqrt() - r;
        assert!((s - expected).abs() < 1e-12, "got {s}, expected {expected}");

        // Segment passing right through center (15, 15): inner dist = 5, s = -(3 + 5) = -8.
        let (s, _, clip) =
            segment_2d_aabb_signed_clearance([0.0, 15.0], [30.0, 15.0], r, bmin, bmax);
        assert!(clip.is_some());
        assert!((s - (-8.0)).abs() < 1e-12, "got {s}");
    }

    #[test]
    fn sloped_3d_segment_matches_dense_sampling() {
        let p0 = [0.0, 0.0, 20.0];
        let p1 = [40.0, 20.0, -5.0];
        let r = 4.0;
        let z_lo = 0.0;
        let z_hi = 10.0;
        let bmin_xy = [18.0, 6.0];
        let bmax_xy = [25.0, 14.0];
        let bz0 = Some(4.0);
        let bz1 = 8.0;

        let analytical =
            segment_cylinder_box_clearance(p0, p1, r, z_lo, z_hi, bmin_xy, bmax_xy, bz0, bz1);

        let mut sampled = f64::INFINITY;
        let steps = 20_000;
        for k in 0..=steps {
            let t = k as f64 / steps as f64;
            let p = [
                p0[0] + t * (p1[0] - p0[0]),
                p0[1] + t * (p1[1] - p0[1]),
                p0[2] + t * (p1[2] - p0[2]),
            ];
            sampled = sampled.min(point_cylinder_box_clearance(
                p, r, z_lo, z_hi, bmin_xy, bmax_xy, bz0, bz1,
            ));
        }

        assert!(
            (analytical - sampled).abs() < 1e-3,
            "analytical={analytical:.6} vs sampled={sampled:.6}"
        );
        assert!(analytical <= sampled + 1e-9);
    }
}
