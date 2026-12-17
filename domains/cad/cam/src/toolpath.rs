use crate::error::CamError;
use crate::geometry::{
    Polygon2D, Vec2, clip_polyline_to_domain, dist2, normalize2, point_in_domain,
    polygon_min_edge_distance, polygons_intersect_or_overlap, scanline_x_intervals,
    segment_inside_domain, subtract_intervals,
};
use crate::surfacing::{SurfaceMesh, SurfaceStrategy, emit_surface_operation};

const MAX_OFFSET_RINGS: usize = 4096;

/// Cutter end geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolProfile {
    /// Flat-bottomed end mill. Default for every existing constructor.
    #[default]
    FlatEndMill,
    /// Ball-nose end mill: hemispherical tip of radius `diameter_mm / 2`.
    /// The programmed point is the lowest point of the ball (tool tip).
    BallNose,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    pub tool_number: u16,
    pub diameter_mm: f64,
    pub flute_length_mm: f64,
    pub profile: ToolProfile,
}

impl ToolSpec {
    pub fn new(tool_number: u16, diameter_mm: f64, flute_length_mm: f64) -> Result<Self, CamError> {
        if tool_number == 0 {
            return Err(CamError::invalid_input(
                "ToolSpec::new",
                "tool_number must be >= 1",
            ));
        }
        if !diameter_mm.is_finite() || !flute_length_mm.is_finite() {
            return Err(CamError::non_finite("ToolSpec::new"));
        }
        if diameter_mm <= 0.0 || flute_length_mm <= 0.0 {
            return Err(CamError::invalid_input(
                "ToolSpec::new",
                "diameter_mm and flute_length_mm must be > 0",
            ));
        }
        Ok(Self {
            tool_number,
            diameter_mm,
            flute_length_mm,
            profile: ToolProfile::FlatEndMill,
        })
    }

    /// Ball-nose cutter with the same validation as [`ToolSpec::new`].
    pub fn ball_nose(
        tool_number: u16,
        diameter_mm: f64,
        flute_length_mm: f64,
    ) -> Result<Self, CamError> {
        Ok(Self::new(tool_number, diameter_mm, flute_length_mm)?
            .with_profile(ToolProfile::BallNose))
    }

    /// Returns this tool with its end geometry replaced by `profile`.
    pub fn with_profile(mut self, profile: ToolProfile) -> Self {
        self.profile = profile;
        self
    }

    pub fn radius_mm(&self) -> f64 {
        0.5 * self.diameter_mm
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StockSpec {
    pub min_x: f64,
    pub max_x: f64,
    pub min_y: f64,
    pub max_y: f64,
    pub top_z: f64,
    pub bottom_z: f64,
}

impl StockSpec {
    pub fn new(
        min_x: f64,
        max_x: f64,
        min_y: f64,
        max_y: f64,
        top_z: f64,
        bottom_z: f64,
    ) -> Result<Self, CamError> {
        if !min_x.is_finite()
            || !max_x.is_finite()
            || !min_y.is_finite()
            || !max_y.is_finite()
            || !top_z.is_finite()
            || !bottom_z.is_finite()
        {
            return Err(CamError::non_finite("StockSpec::new"));
        }
        if max_x <= min_x || max_y <= min_y || top_z <= bottom_z {
            return Err(CamError::invalid_input(
                "StockSpec::new",
                "requires max_x > min_x, max_y > min_y, and top_z > bottom_z",
            ));
        }
        Ok(Self {
            min_x,
            max_x,
            min_y,
            max_y,
            top_z,
            bottom_z,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CuttingParams {
    pub stepover_mm: f64,
    pub stepdown_mm: f64,
    pub safe_z_mm: f64,
    pub feed_xy_mm_min: f64,
    pub feed_z_mm_min: f64,
    pub spindle_rpm: u32,
    pub lead_in_radius_mm: f64,
}

impl CuttingParams {
    pub fn validate(&self, tool: &ToolSpec, stock: &StockSpec) -> Result<(), CamError> {
        if !self.stepover_mm.is_finite()
            || !self.stepdown_mm.is_finite()
            || !self.safe_z_mm.is_finite()
            || !self.feed_xy_mm_min.is_finite()
            || !self.feed_z_mm_min.is_finite()
            || !self.lead_in_radius_mm.is_finite()
        {
            return Err(CamError::non_finite("CuttingParams::validate"));
        }
        if !tool.diameter_mm.is_finite() || !tool.flute_length_mm.is_finite() {
            return Err(CamError::non_finite("ToolSpec"));
        }
        if tool.tool_number == 0 || tool.diameter_mm <= 0.0 || tool.flute_length_mm <= 0.0 {
            return Err(CamError::invalid_input(
                "ToolSpec",
                "invalid tool number or non-positive tool dimensions",
            ));
        }
        if !stock.min_x.is_finite()
            || !stock.max_x.is_finite()
            || !stock.min_y.is_finite()
            || !stock.max_y.is_finite()
            || !stock.top_z.is_finite()
            || !stock.bottom_z.is_finite()
        {
            return Err(CamError::non_finite("StockSpec"));
        }
        if stock.max_x <= stock.min_x || stock.max_y <= stock.min_y || stock.top_z <= stock.bottom_z
        {
            return Err(CamError::invalid_input("StockSpec", "invalid stock bounds"));
        }
        if self.stepover_mm <= 0.0 || self.stepover_mm > tool.diameter_mm {
            return Err(CamError::invalid_input(
                "CuttingParams::stepover_mm",
                format!(
                    "stepover_mm={} must be in (0, tool.diameter_mm={}]",
                    self.stepover_mm, tool.diameter_mm
                ),
            ));
        }
        if self.stepdown_mm <= 0.0 {
            return Err(CamError::invalid_input(
                "CuttingParams::stepdown_mm",
                format!("stepdown_mm={} must be > 0", self.stepdown_mm),
            ));
        }
        if self.safe_z_mm <= stock.top_z {
            return Err(CamError::invalid_input(
                "CuttingParams::safe_z_mm",
                format!(
                    "safe_z_mm={} must be > stock.top_z={}",
                    self.safe_z_mm, stock.top_z
                ),
            ));
        }
        if self.feed_xy_mm_min <= 0.0 || self.feed_z_mm_min <= 0.0 {
            return Err(CamError::invalid_input(
                "CuttingParams::feed",
                "feed_xy_mm_min and feed_z_mm_min must be > 0",
            ));
        }
        if self.spindle_rpm == 0 {
            return Err(CamError::invalid_input(
                "CuttingParams::spindle_rpm",
                "spindle_rpm must be > 0",
            ));
        }
        if self.lead_in_radius_mm < 0.0 {
            return Err(CamError::invalid_input(
                "CuttingParams::lead_in_radius_mm",
                "lead_in_radius_mm must be >= 0",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContourSide {
    Outer,
    Inner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PocketStrategy {
    OffsetContour,
    ZigZag,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DrillCycle {
    /// Standard drilling cycle (`G81`).
    Standard,
    /// Peck drilling cycle (`G83`) with positive peck depth increment `Q` (mm).
    Peck { peck_depth_mm: f64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrillRetractMode {
    /// `G98`: retract to initial clearance Z plane between holes.
    InitialLevel,
    /// `G99`: retract to `R` plane between holes.
    RPlane,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DrillHole {
    pub x: f64,
    pub y: f64,
    /// Optional nominal hole diameter in mm. When set, tool diameter must not exceed it.
    pub diameter_mm: Option<f64>,
}

impl DrillHole {
    pub fn new(x: f64, y: f64) -> Self {
        Self {
            x,
            y,
            diameter_mm: None,
        }
    }

    pub fn with_diameter(x: f64, y: f64, diameter_mm: f64) -> Self {
        Self {
            x,
            y,
            diameter_mm: Some(diameter_mm),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Operation {
    Contour2D {
        profile: Polygon2D,
        side: ContourSide,
        z_top: f64,
        z_bottom: f64,
    },
    Pocket2D {
        boundary: Polygon2D,
        islands: Vec<Polygon2D>,
        strategy: PocketStrategy,
        z_top: f64,
        z_bottom: f64,
    },
    FaceMill {
        boundary: Polygon2D,
        z_top: f64,
        z_bottom: f64,
    },
    Drill {
        holes: Vec<DrillHole>,
        cycle: DrillCycle,
        z_top: f64,
        z_bottom: f64,
        retract_z: f64,
    },
    /// 3-axis ball-nose surface finishing over a triangle mesh (for example a
    /// tessellated B-rep). See [`crate::surfacing`] for the algorithms. The
    /// tool must be [`ToolProfile::BallNose`]. Tool tip Z follows the
    /// drop-cutter contact height, so the cut depth comes from the mesh, not
    /// from `CuttingParams::stepdown_mm` (which only caps the waterline Z step).
    Surface3Axis {
        mesh: SurfaceMesh,
        strategy: SurfaceStrategy,
        /// Maximum scallop (cusp) height left between adjacent passes, mm.
        scallop_height_mm: f64,
        /// Chordal tolerance of the linearised path against the ideal
        /// drop-cutter surface, mm. Must be smaller than `scallop_height_mm`.
        tolerance_mm: f64,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolMove {
    SpindleOn {
        rpm: u32,
    },
    Rapid {
        x: f64,
        y: f64,
        z: f64,
    },
    Linear {
        x: f64,
        y: f64,
        z: f64,
        feed: f64,
    },
    ArcCw {
        x: f64,
        y: f64,
        z: f64,
        i: f64,
        j: f64,
        feed: f64,
    },
    ArcCcw {
        x: f64,
        y: f64,
        z: f64,
        i: f64,
        j: f64,
        feed: f64,
    },
    DrillStandard {
        x: f64,
        y: f64,
        z: f64,
        retract_z: f64,
        retract_mode: DrillRetractMode,
        feed: f64,
    },
    DrillPeck {
        x: f64,
        y: f64,
        z: f64,
        retract_z: f64,
        peck_q: f64,
        retract_mode: DrillRetractMode,
        feed: f64,
    },
    CycleCancel,
    SpindleOff,
    ProgramEnd,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Toolpath {
    pub tool: ToolSpec,
    pub stock: StockSpec,
    pub safe_z_mm: f64,
    pub operations: Vec<Operation>,
    pub moves: Vec<ToolMove>,
}

pub fn generate_toolpath(
    stock: &StockSpec,
    tool: &ToolSpec,
    params: &CuttingParams,
    operations: &[Operation],
) -> Result<Toolpath, CamError> {
    params.validate(tool, stock)?;
    if operations.is_empty() {
        return Err(CamError::invalid_input(
            "operations",
            "at least one operation is required",
        ));
    }

    let r = tool.radius_mm();
    let mut moves = Vec::new();
    moves.push(ToolMove::SpindleOn {
        rpm: params.spindle_rpm,
    });
    moves.push(ToolMove::Rapid {
        x: 0.0,
        y: 0.0,
        z: params.safe_z_mm,
    });

    for op in operations {
        match op {
            Operation::Contour2D {
                profile,
                side,
                z_top,
                z_bottom,
            } => {
                validate_op_z(stock, tool, *z_top, *z_bottom)?;
                let z_levels = compute_z_levels(*z_top, *z_bottom, params.stepdown_mm);
                let loops = match side {
                    ContourSide::Outer => {
                        let res = profile.offset(r)?;
                        if res.is_empty() {
                            return Err(CamError::impossible_tool(
                                "outer contour offset produced empty toolpath",
                            ));
                        }
                        res
                    }
                    ContourSide::Inner => {
                        let res = profile.offset(-r)?;
                        if res.is_empty() {
                            return Err(CamError::impossible_tool(format!(
                                "tool diameter {:.3} mm exceeds inner contour width",
                                tool.diameter_mm
                            )));
                        }
                        res
                    }
                };

                for (level_idx, &zk) in z_levels.iter().enumerate() {
                    let z_prev = if level_idx == 0 {
                        *z_top
                    } else {
                        z_levels[level_idx - 1]
                    };
                    for poly in &loops {
                        emit_contour_loop(&mut moves, poly, profile, *side, r, z_prev, zk, params);
                    }
                }
            }
            Operation::Pocket2D {
                boundary,
                islands,
                strategy,
                z_top,
                z_bottom,
            } => {
                validate_op_z(stock, tool, *z_top, *z_bottom)?;
                let (eff_bounds, eff_islands) = validate_pocket_geometry(boundary, islands, tool)?;
                let z_levels = compute_z_levels(*z_top, *z_bottom, params.stepdown_mm);

                for &zk in &z_levels {
                    match strategy {
                        PocketStrategy::OffsetContour => {
                            emit_pocket_offset_contour(
                                &mut moves,
                                boundary,
                                islands,
                                &eff_bounds,
                                &eff_islands,
                                r,
                                zk,
                                params,
                            )?;
                        }
                        PocketStrategy::ZigZag => {
                            emit_pocket_zigzag(&mut moves, &eff_bounds, &eff_islands, zk, params);
                        }
                    }
                }
            }
            Operation::FaceMill {
                boundary,
                z_top,
                z_bottom,
            } => {
                validate_op_z(stock, tool, *z_top, *z_bottom)?;
                let z_levels = compute_z_levels(*z_top, *z_bottom, params.stepdown_mm);
                for &zk in &z_levels {
                    emit_face_mill_raster(&mut moves, boundary, zk, params);
                }
            }
            Operation::Drill {
                holes,
                cycle,
                z_top,
                z_bottom,
                retract_z,
            } => {
                validate_op_z(stock, tool, *z_top, *z_bottom)?;
                validate_drill_op(holes, *cycle, *z_top, *retract_z, tool, params)?;
                emit_drill_cycle(&mut moves, holes, *cycle, *z_bottom, *retract_z, params);
            }
            Operation::Surface3Axis {
                mesh,
                strategy,
                scallop_height_mm,
                tolerance_mm,
            } => {
                emit_surface_operation(
                    &mut moves,
                    stock,
                    tool,
                    params,
                    mesh,
                    *strategy,
                    *scallop_height_mm,
                    *tolerance_mm,
                )?;
            }
        }
    }

    moves.push(ToolMove::SpindleOff);
    moves.push(ToolMove::ProgramEnd);

    Ok(Toolpath {
        tool: tool.clone(),
        stock: stock.clone(),
        safe_z_mm: params.safe_z_mm,
        operations: operations.to_vec(),
        moves,
    })
}

fn validate_op_z(
    stock: &StockSpec,
    tool: &ToolSpec,
    z_top: f64,
    z_bottom: f64,
) -> Result<(), CamError> {
    if !z_top.is_finite() || !z_bottom.is_finite() {
        return Err(CamError::non_finite("operation z_top/z_bottom"));
    }
    if z_bottom >= z_top {
        return Err(CamError::invalid_input(
            "operation Z",
            format!("z_bottom={z_bottom} must be < z_top={z_top}"),
        ));
    }
    if z_bottom < stock.bottom_z || z_top > stock.top_z {
        return Err(CamError::invalid_input(
            "operation Z",
            format!(
                "[{z_bottom}, {z_top}] outside stock Z [{}, {}]",
                stock.bottom_z, stock.top_z
            ),
        ));
    }
    if (z_top - z_bottom) > tool.flute_length_mm {
        return Err(CamError::invalid_input(
            "operation Z",
            format!(
                "cut depth {} exceeds tool flute_length_mm {}",
                z_top - z_bottom,
                tool.flute_length_mm
            ),
        ));
    }
    Ok(())
}

fn compute_z_levels(z_top: f64, z_bottom: f64, stepdown_mm: f64) -> Vec<f64> {
    let depth = z_top - z_bottom;
    let n = (depth / stepdown_mm).ceil().max(1.0) as usize;
    let mut levels = Vec::with_capacity(n);
    for k in 1..=n {
        let z = if k == n {
            z_bottom
        } else {
            (z_top - (k as f64) * stepdown_mm).max(z_bottom)
        };
        if levels
            .last()
            .is_none_or(|&prev: &f64| (prev - z).abs() > 1e-9)
        {
            levels.push(z);
        }
    }
    if levels.is_empty() || (*levels.last().unwrap() - z_bottom).abs() > 1e-9 {
        levels.push(z_bottom);
    }
    levels
}

fn validate_pocket_geometry(
    boundary: &Polygon2D,
    islands: &[Polygon2D],
    tool: &ToolSpec,
) -> Result<(Vec<Polygon2D>, Vec<Polygon2D>), CamError> {
    let r = tool.radius_mm();
    let eff_bounds = boundary.offset(-r)?;
    if eff_bounds.is_empty() {
        return Err(CamError::impossible_tool(format!(
            "tool diameter {:.3} mm exceeds pocket boundary",
            tool.diameter_mm
        )));
    }

    let mut eff_islands = Vec::new();
    for (idx, isl) in islands.iter().enumerate() {
        let inside_or_touching = boundary.contains_point(isl.vertices[0])
            || polygons_intersect_or_overlap(isl, boundary);
        if inside_or_touching {
            let min_gap = polygon_min_edge_distance(isl, boundary);
            if min_gap + 1e-6 < tool.diameter_mm {
                return Err(CamError::impossible_tool(format!(
                    "island {idx} channel width {min_gap:.4} mm < tool diameter {:.4} mm",
                    tool.diameter_mm
                )));
            }
        }
        for (j, other) in islands.iter().enumerate().skip(idx + 1) {
            let gap = polygon_min_edge_distance(isl, other);
            if gap + 1e-6 < tool.diameter_mm {
                return Err(CamError::impossible_tool(format!(
                    "island {idx}-to-{j} gap {gap:.4} mm < tool diameter {:.4} mm",
                    tool.diameter_mm
                )));
            }
        }
        eff_islands.extend(isl.offset(r)?);
    }

    // Verify navigable region (eff_bounds \ eff_islands) has positive area.
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for poly in &eff_bounds {
        let (bmin, bmax) = poly.bounds();
        min_y = min_y.min(bmin[1]);
        max_y = max_y.max(bmax[1]);
    }
    let h = max_y - min_y;
    let sample_count = 32usize;
    let mut navigable_area_est = 0.0;
    let dy = h / sample_count as f64;
    for s in 0..sample_count {
        let y = min_y + (s as f64 + 0.5) * dy;
        let spans = subtract_intervals(
            &scanline_x_intervals(y, &eff_bounds),
            &scanline_x_intervals(y, &eff_islands),
        );
        for (a, b) in spans {
            navigable_area_est += (b - a) * dy;
        }
    }
    if navigable_area_est <= 1e-4 {
        return Err(CamError::impossible_tool(
            "pocket minus islands leaves no navigable region for tool",
        ));
    }

    Ok((eff_bounds, eff_islands))
}

fn longest_edge(verts: &[Vec2]) -> (usize, Vec2, Vec2, f64) {
    let n = verts.len();
    let mut best_idx = 0;
    let mut best_len = -1.0;
    for i in 0..n {
        let len = dist2(verts[i], verts[(i + 1) % n]);
        if len > best_len {
            best_len = len;
            best_idx = i;
        }
    }
    let a = verts[best_idx];
    let b = verts[(best_idx + 1) % n];
    let dir = normalize2([b[0] - a[0], b[1] - a[1]]).unwrap();
    let mid = [0.5 * (a[0] + b[0]), 0.5 * (a[1] + b[1])];
    (best_idx, mid, dir, best_len)
}

fn arc_points_clear_contour(
    center: Vec2,
    radius: f64,
    start_ang: f64,
    sweep_ang: f64,
    profile: &Polygon2D,
    side: ContourSide,
    tool_r: f64,
) -> bool {
    let steps = 16usize;
    for k in 0..=steps {
        let t = k as f64 / steps as f64;
        let ang = start_ang + t * sweep_ang;
        let pt = [
            center[0] + radius * ang.cos(),
            center[1] + radius * ang.sin(),
        ];
        let ok = match side {
            ContourSide::Outer => {
                !profile.contains_point(pt) && profile.min_edge_distance(pt) >= tool_r - 1e-6
            }
            ContourSide::Inner => {
                profile.contains_point(pt) && profile.min_edge_distance(pt) >= tool_r - 1e-6
            }
        };
        if !ok {
            return false;
        }
    }
    true
}

fn arc_within_bounds(
    center: Vec2,
    radius: f64,
    start_ang: f64,
    sweep_ang: f64,
    bmin: Vec2,
    bmax: Vec2,
) -> bool {
    let steps = 16usize;
    for k in 0..=steps {
        let t = k as f64 / steps as f64;
        let ang = start_ang + t * sweep_ang;
        let pt = [
            center[0] + radius * ang.cos(),
            center[1] + radius * ang.sin(),
        ];
        if pt[0] < bmin[0] - 1e-6
            || pt[0] > bmax[0] + 1e-6
            || pt[1] < bmin[1] - 1e-6
            || pt[1] > bmax[1] + 1e-6
        {
            return false;
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn emit_contour_loop(
    moves: &mut Vec<ToolMove>,
    loop_poly: &Polygon2D,
    profile: &Polygon2D,
    side: ContourSide,
    tool_r: f64,
    z_prev: f64,
    zk: f64,
    params: &CuttingParams,
) {
    let verts = &loop_poly.vertices;
    let n = verts.len();
    let (loop_min, loop_max) = loop_poly.bounds();
    let (edge_idx, p_entry, t_dir, edge_len) = longest_edge(verts);

    // Outward normal is [t_dir[1], -t_dir[0]]; inward normal is [-t_dir[1], t_dir[0]].
    let lead_nrm = match side {
        ContourSide::Outer => [t_dir[1], -t_dir[0]],
        ContourSide::Inner => [-t_dir[1], t_dir[0]],
    };

    let base_r_lead = params
        .lead_in_radius_mm
        .min(params.stepover_mm * 0.5)
        .min(edge_len * 0.4);
    let mut chosen_arc: Option<(Vec2, Vec2, Vec2, f64)> = None;
    for scale in [1.0_f64, 0.5, 0.25] {
        let rl = base_r_lead * scale;
        if rl <= 1e-3 {
            break;
        }
        let c_arc = [p_entry[0] + rl * lead_nrm[0], p_entry[1] + rl * lead_nrm[1]];
        let p_start = [c_arc[0] - rl * t_dir[0], c_arc[1] - rl * t_dir[1]];
        let p_exit = [c_arc[0] + rl * t_dir[0], c_arc[1] + rl * t_dir[1]];
        let a_entry = (p_entry[1] - c_arc[1]).atan2(p_entry[0] - c_arc[0]);
        let a_start = (p_start[1] - c_arc[1]).atan2(p_start[0] - c_arc[0]);
        let (sweep_in, sweep_out) = match side {
            ContourSide::Outer => (-std::f64::consts::FRAC_PI_2, -std::f64::consts::FRAC_PI_2),
            ContourSide::Inner => (std::f64::consts::FRAC_PI_2, std::f64::consts::FRAC_PI_2),
        };
        if arc_within_bounds(c_arc, rl, a_start, sweep_in, loop_min, loop_max)
            && arc_within_bounds(c_arc, rl, a_entry, sweep_out, loop_min, loop_max)
            && arc_points_clear_contour(c_arc, rl, a_start, sweep_in, profile, side, tool_r)
            && arc_points_clear_contour(c_arc, rl, a_entry, sweep_out, profile, side, tool_r)
        {
            chosen_arc = Some((p_start, p_exit, c_arc, rl));
            break;
        }
    }

    if let Some((p_start, p_exit, c_arc, _rl)) = chosen_arc {
        moves.push(ToolMove::Rapid {
            x: p_start[0],
            y: p_start[1],
            z: params.safe_z_mm,
        });
        moves.push(ToolMove::Linear {
            x: p_start[0],
            y: p_start[1],
            z: zk,
            feed: params.feed_z_mm_min,
        });
        let i_in = c_arc[0] - p_start[0];
        let j_in = c_arc[1] - p_start[1];
        let i_out = c_arc[0] - p_entry[0];
        let j_out = c_arc[1] - p_entry[1];
        match side {
            ContourSide::Outer => moves.push(ToolMove::ArcCw {
                x: p_entry[0],
                y: p_entry[1],
                z: zk,
                i: i_in,
                j: j_in,
                feed: params.feed_xy_mm_min,
            }),
            ContourSide::Inner => moves.push(ToolMove::ArcCcw {
                x: p_entry[0],
                y: p_entry[1],
                z: zk,
                i: i_in,
                j: j_in,
                feed: params.feed_xy_mm_min,
            }),
        }
        for step in 1..=n {
            let v = verts[(edge_idx + step) % n];
            moves.push(ToolMove::Linear {
                x: v[0],
                y: v[1],
                z: zk,
                feed: params.feed_xy_mm_min,
            });
        }
        moves.push(ToolMove::Linear {
            x: p_entry[0],
            y: p_entry[1],
            z: zk,
            feed: params.feed_xy_mm_min,
        });
        match side {
            ContourSide::Outer => moves.push(ToolMove::ArcCw {
                x: p_exit[0],
                y: p_exit[1],
                z: zk,
                i: i_out,
                j: j_out,
                feed: params.feed_xy_mm_min,
            }),
            ContourSide::Inner => moves.push(ToolMove::ArcCcw {
                x: p_exit[0],
                y: p_exit[1],
                z: zk,
                i: i_out,
                j: j_out,
                feed: params.feed_xy_mm_min,
            }),
        }
        moves.push(ToolMove::Rapid {
            x: p_exit[0],
            y: p_exit[1],
            z: params.safe_z_mm,
        });
    } else {
        // Linear ramp entry strictly along the contour loop so outer bounds stay exact.
        let ramp_half = (edge_len * 0.25).min(params.stepover_mm.max(1.0));
        let p_ramp_start = [
            p_entry[0] - ramp_half * t_dir[0],
            p_entry[1] - ramp_half * t_dir[1],
        ];
        moves.push(ToolMove::Rapid {
            x: p_ramp_start[0],
            y: p_ramp_start[1],
            z: params.safe_z_mm,
        });
        moves.push(ToolMove::Linear {
            x: p_ramp_start[0],
            y: p_ramp_start[1],
            z: z_prev,
            feed: params.feed_z_mm_min,
        });
        moves.push(ToolMove::Linear {
            x: p_entry[0],
            y: p_entry[1],
            z: zk,
            feed: params.feed_xy_mm_min.min(params.feed_z_mm_min * 1.5),
        });
        for step in 1..=n {
            let v = verts[(edge_idx + step) % n];
            moves.push(ToolMove::Linear {
                x: v[0],
                y: v[1],
                z: zk,
                feed: params.feed_xy_mm_min,
            });
        }
        moves.push(ToolMove::Linear {
            x: p_entry[0],
            y: p_entry[1],
            z: zk,
            feed: params.feed_xy_mm_min,
        });
        moves.push(ToolMove::Rapid {
            x: p_entry[0],
            y: p_entry[1],
            z: params.safe_z_mm,
        });
    }
}

fn arc_points_in_domain(
    center: Vec2,
    radius: f64,
    start_ang: f64,
    sweep_ang: f64,
    eff_bounds: &[Polygon2D],
    eff_islands: &[Polygon2D],
) -> bool {
    let steps = 16usize;
    for k in 0..=steps {
        let t = k as f64 / steps as f64;
        let ang = start_ang + t * sweep_ang;
        let pt = [
            center[0] + radius * ang.cos(),
            center[1] + radius * ang.sin(),
        ];
        if !point_in_domain(pt, eff_bounds, eff_islands) {
            return false;
        }
    }
    true
}

fn emit_domain_closed_loop(
    moves: &mut Vec<ToolMove>,
    verts: &[Vec2],
    eff_bounds: &[Polygon2D],
    eff_islands: &[Polygon2D],
    zk: f64,
    params: &CuttingParams,
    inward_lead: bool,
) {
    let n = verts.len();
    if n < 3 {
        return;
    }
    let (edge_idx, p_entry, t_dir, edge_len) = longest_edge(verts);
    let lead_nrm = if inward_lead {
        [-t_dir[1], t_dir[0]]
    } else {
        [t_dir[1], -t_dir[0]]
    };

    let base_r_lead = params
        .lead_in_radius_mm
        .min(params.stepover_mm * 0.5)
        .min(edge_len * 0.4);
    let mut chosen_arc: Option<(Vec2, Vec2, Vec2)> = None;
    for scale in [1.0_f64, 0.5, 0.25] {
        let rl = base_r_lead * scale;
        if rl <= 1e-3 {
            break;
        }
        let c_arc = [p_entry[0] + rl * lead_nrm[0], p_entry[1] + rl * lead_nrm[1]];
        let p_start = [c_arc[0] - rl * t_dir[0], c_arc[1] - rl * t_dir[1]];
        let p_exit = [c_arc[0] + rl * t_dir[0], c_arc[1] + rl * t_dir[1]];
        let a_entry = (p_entry[1] - c_arc[1]).atan2(p_entry[0] - c_arc[0]);
        let a_start = (p_start[1] - c_arc[1]).atan2(p_start[0] - c_arc[0]);
        let sweep = if inward_lead {
            std::f64::consts::FRAC_PI_2
        } else {
            -std::f64::consts::FRAC_PI_2
        };
        if arc_points_in_domain(c_arc, rl, a_start, sweep, eff_bounds, eff_islands)
            && arc_points_in_domain(c_arc, rl, a_entry, sweep, eff_bounds, eff_islands)
        {
            chosen_arc = Some((p_start, p_exit, c_arc));
            break;
        }
    }

    if let Some((p_start, p_exit, c_arc)) = chosen_arc {
        moves.push(ToolMove::Rapid {
            x: p_start[0],
            y: p_start[1],
            z: params.safe_z_mm,
        });
        moves.push(ToolMove::Linear {
            x: p_start[0],
            y: p_start[1],
            z: zk,
            feed: params.feed_z_mm_min,
        });
        let i_in = c_arc[0] - p_start[0];
        let j_in = c_arc[1] - p_start[1];
        let i_out = c_arc[0] - p_entry[0];
        let j_out = c_arc[1] - p_entry[1];
        if inward_lead {
            moves.push(ToolMove::ArcCcw {
                x: p_entry[0],
                y: p_entry[1],
                z: zk,
                i: i_in,
                j: j_in,
                feed: params.feed_xy_mm_min,
            });
        } else {
            moves.push(ToolMove::ArcCw {
                x: p_entry[0],
                y: p_entry[1],
                z: zk,
                i: i_in,
                j: j_in,
                feed: params.feed_xy_mm_min,
            });
        }
        for step in 1..=n {
            let v = verts[(edge_idx + step) % n];
            moves.push(ToolMove::Linear {
                x: v[0],
                y: v[1],
                z: zk,
                feed: params.feed_xy_mm_min,
            });
        }
        moves.push(ToolMove::Linear {
            x: p_entry[0],
            y: p_entry[1],
            z: zk,
            feed: params.feed_xy_mm_min,
        });
        if inward_lead {
            moves.push(ToolMove::ArcCcw {
                x: p_exit[0],
                y: p_exit[1],
                z: zk,
                i: i_out,
                j: j_out,
                feed: params.feed_xy_mm_min,
            });
        } else {
            moves.push(ToolMove::ArcCw {
                x: p_exit[0],
                y: p_exit[1],
                z: zk,
                i: i_out,
                j: j_out,
                feed: params.feed_xy_mm_min,
            });
        }
        moves.push(ToolMove::Rapid {
            x: p_exit[0],
            y: p_exit[1],
            z: params.safe_z_mm,
        });
    } else {
        moves.push(ToolMove::Rapid {
            x: p_entry[0],
            y: p_entry[1],
            z: params.safe_z_mm,
        });
        moves.push(ToolMove::Linear {
            x: p_entry[0],
            y: p_entry[1],
            z: zk,
            feed: params.feed_z_mm_min,
        });
        for step in 1..=n {
            let v = verts[(edge_idx + step) % n];
            moves.push(ToolMove::Linear {
                x: v[0],
                y: v[1],
                z: zk,
                feed: params.feed_xy_mm_min,
            });
        }
        moves.push(ToolMove::Linear {
            x: p_entry[0],
            y: p_entry[1],
            z: zk,
            feed: params.feed_xy_mm_min,
        });
        moves.push(ToolMove::Rapid {
            x: p_entry[0],
            y: p_entry[1],
            z: params.safe_z_mm,
        });
    }
}

fn emit_open_span(moves: &mut Vec<ToolMove>, pts: &[Vec2], zk: f64, params: &CuttingParams) {
    if pts.len() < 2 {
        return;
    }
    let start = pts[0];
    let end = *pts.last().unwrap();
    moves.push(ToolMove::Rapid {
        x: start[0],
        y: start[1],
        z: params.safe_z_mm,
    });
    moves.push(ToolMove::Linear {
        x: start[0],
        y: start[1],
        z: zk,
        feed: params.feed_z_mm_min,
    });
    for &p in &pts[1..] {
        moves.push(ToolMove::Linear {
            x: p[0],
            y: p[1],
            z: zk,
            feed: params.feed_xy_mm_min,
        });
    }
    moves.push(ToolMove::Rapid {
        x: end[0],
        y: end[1],
        z: params.safe_z_mm,
    });
}

#[allow(clippy::too_many_arguments)]
fn emit_pocket_offset_contour(
    moves: &mut Vec<ToolMove>,
    boundary: &Polygon2D,
    islands: &[Polygon2D],
    eff_bounds: &[Polygon2D],
    eff_islands: &[Polygon2D],
    tool_r: f64,
    zk: f64,
    params: &CuttingParams,
) -> Result<(), CamError> {
    let (bmin, bmax) = boundary.bounds();
    let max_span = (bmax[0] - bmin[0]).max(bmax[1] - bmin[1]);

    // 1. Inward contour rings from pocket boundary.
    for ring in 0..MAX_OFFSET_RINGS {
        let delta = -(tool_r + (ring as f64) * params.stepover_mm);
        let loops = if ring == 0 {
            eff_bounds.to_vec()
        } else {
            boundary.offset(delta)?
        };
        if loops.is_empty() {
            break;
        }
        for poly in &loops {
            let pieces = clip_polyline_to_domain(&poly.vertices, true, eff_bounds, eff_islands);
            for (pts, is_closed) in pieces {
                if is_closed {
                    emit_domain_closed_loop(moves, &pts, eff_bounds, eff_islands, zk, params, true);
                } else {
                    emit_open_span(moves, &pts, zk, params);
                }
            }
        }
    }

    // 2. Outward contour rings around each island (starting with finish pass at +r).
    let max_island_rings = ((max_span / params.stepover_mm).ceil() as usize).min(MAX_OFFSET_RINGS);
    for isl in islands {
        for ring in 0..=max_island_rings {
            let delta = tool_r + (ring as f64) * params.stepover_mm;
            let loops = isl.offset(delta)?;
            if loops.is_empty() {
                break;
            }
            let mut any_in_bounds = false;
            for poly in &loops {
                let (lmin, lmax) = poly.bounds();
                if lmax[0] < bmin[0] || lmin[0] > bmax[0] || lmax[1] < bmin[1] || lmin[1] > bmax[1]
                {
                    continue;
                }
                let pieces = clip_polyline_to_domain(&poly.vertices, true, eff_bounds, eff_islands);
                if !pieces.is_empty() {
                    any_in_bounds = true;
                }
                for (pts, is_closed) in pieces {
                    if is_closed {
                        emit_domain_closed_loop(
                            moves,
                            &pts,
                            eff_bounds,
                            eff_islands,
                            zk,
                            params,
                            false,
                        );
                    } else {
                        emit_open_span(moves, &pts, zk, params);
                    }
                }
            }
            if !any_in_bounds && ring > 0 {
                break;
            }
        }
    }

    Ok(())
}

fn emit_pocket_zigzag(
    moves: &mut Vec<ToolMove>,
    eff_bounds: &[Polygon2D],
    eff_islands: &[Polygon2D],
    zk: f64,
    params: &CuttingParams,
) {
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for poly in eff_bounds {
        let (bmin, bmax) = poly.bounds();
        min_y = min_y.min(bmin[1]);
        max_y = max_y.max(bmax[1]);
    }
    let h = max_y - min_y;
    let n_steps = (h / params.stepover_mm).ceil().max(1.0) as usize;

    let mut cur_at_z: Option<Vec2> = None;

    for row in 0..=n_steps {
        let y = if h <= 1e-4 {
            0.5 * (min_y + max_y)
        } else if row == 0 {
            min_y + 1e-5
        } else if row == n_steps {
            max_y - 1e-5
        } else {
            min_y + (row as f64 / n_steps as f64) * h
        };

        let mut spans = subtract_intervals(
            &scanline_x_intervals(y, eff_bounds),
            &scanline_x_intervals(y, eff_islands),
        );
        if spans.is_empty() {
            continue;
        }
        let reverse = row % 2 == 1;
        if reverse {
            spans.reverse();
        }
        for (x0, x1) in spans {
            let (sx, ex) = if reverse { (x1, x0) } else { (x0, x1) };
            let start_pt = [sx, y];
            if let Some(prev) = cur_at_z {
                if dist2(prev, start_pt) <= 2.5 * params.stepover_mm
                    && segment_inside_domain(prev, start_pt, eff_bounds, eff_islands)
                {
                    moves.push(ToolMove::Linear {
                        x: sx,
                        y,
                        z: zk,
                        feed: params.feed_xy_mm_min,
                    });
                } else {
                    // Safe Z retract before lateral rapid across island or gap.
                    moves.push(ToolMove::Rapid {
                        x: prev[0],
                        y: prev[1],
                        z: params.safe_z_mm,
                    });
                    moves.push(ToolMove::Rapid {
                        x: sx,
                        y,
                        z: params.safe_z_mm,
                    });
                    moves.push(ToolMove::Linear {
                        x: sx,
                        y,
                        z: zk,
                        feed: params.feed_z_mm_min,
                    });
                }
            } else {
                moves.push(ToolMove::Rapid {
                    x: sx,
                    y,
                    z: params.safe_z_mm,
                });
                moves.push(ToolMove::Linear {
                    x: sx,
                    y,
                    z: zk,
                    feed: params.feed_z_mm_min,
                });
            }
            moves.push(ToolMove::Linear {
                x: ex,
                y,
                z: zk,
                feed: params.feed_xy_mm_min,
            });
            cur_at_z = Some([ex, y]);
        }
    }

    if let Some(prev) = cur_at_z {
        moves.push(ToolMove::Rapid {
            x: prev[0],
            y: prev[1],
            z: params.safe_z_mm,
        });
    }

    // Perimeter finish passes for clean walls and exact machined bounds.
    for poly in eff_bounds {
        let pieces = clip_polyline_to_domain(&poly.vertices, true, eff_bounds, eff_islands);
        for (pts, is_closed) in pieces {
            if is_closed {
                emit_domain_closed_loop(moves, &pts, eff_bounds, eff_islands, zk, params, true);
            } else {
                emit_open_span(moves, &pts, zk, params);
            }
        }
    }
    for isl_poly in eff_islands {
        let pieces = clip_polyline_to_domain(&isl_poly.vertices, true, eff_bounds, eff_islands);
        for (pts, is_closed) in pieces {
            if is_closed {
                emit_domain_closed_loop(moves, &pts, eff_bounds, eff_islands, zk, params, false);
            } else {
                emit_open_span(moves, &pts, zk, params);
            }
        }
    }
}

fn validate_drill_op(
    holes: &[DrillHole],
    cycle: DrillCycle,
    z_top: f64,
    retract_z: f64,
    tool: &ToolSpec,
    params: &CuttingParams,
) -> Result<(), CamError> {
    if holes.is_empty() {
        return Err(CamError::invalid_input(
            "Operation::Drill",
            "at least one drill hole is required",
        ));
    }
    if !retract_z.is_finite() {
        return Err(CamError::non_finite("Operation::Drill retract_z"));
    }
    if retract_z <= z_top {
        return Err(CamError::invalid_input(
            "Operation::Drill",
            format!("retract_z={retract_z} must be > z_top={z_top}"),
        ));
    }
    if retract_z > params.safe_z_mm + 1e-9 {
        return Err(CamError::invalid_input(
            "Operation::Drill",
            format!(
                "retract_z={retract_z} must be <= safe_z_mm={}",
                params.safe_z_mm
            ),
        ));
    }
    if let DrillCycle::Peck { peck_depth_mm } = cycle {
        if !peck_depth_mm.is_finite() {
            return Err(CamError::non_finite("DrillCycle::Peck peck_depth_mm"));
        }
        if peck_depth_mm <= 0.0 {
            return Err(CamError::invalid_input(
                "DrillCycle::Peck",
                format!("peck_depth_mm={peck_depth_mm} must be > 0"),
            ));
        }
    }
    for (idx, h) in holes.iter().enumerate() {
        if !h.x.is_finite() || !h.y.is_finite() {
            return Err(CamError::non_finite(format!("DrillHole[{idx}] coords")));
        }
        if let Some(d) = h.diameter_mm {
            if !d.is_finite() {
                return Err(CamError::non_finite(format!(
                    "DrillHole[{idx}] diameter_mm"
                )));
            }
            if d <= 0.0 {
                return Err(CamError::invalid_input(
                    "DrillHole::diameter_mm",
                    format!("hole {idx} diameter_mm={d} must be > 0"),
                ));
            }
            if tool.diameter_mm > d + 1e-6 {
                return Err(CamError::impossible_tool(format!(
                    "tool diameter {:.3} mm exceeds hole {idx} diameter {d:.3} mm",
                    tool.diameter_mm
                )));
            }
        }
    }
    Ok(())
}

fn emit_face_mill_raster(
    moves: &mut Vec<ToolMove>,
    boundary: &Polygon2D,
    zk: f64,
    params: &CuttingParams,
) {
    let (bmin, bmax) = boundary.bounds();
    let min_y = bmin[1];
    let max_y = bmax[1];
    let h = max_y - min_y;
    let n_steps = (h / params.stepover_mm).ceil().max(1.0) as usize;
    let bounds_slice = [boundary.clone()];
    let mut cur_at_z: Option<Vec2> = None;

    for row in 0..=n_steps {
        let y = if h <= 1e-4 {
            0.5 * (min_y + max_y)
        } else if row == 0 {
            min_y + 1e-5
        } else if row == n_steps {
            max_y - 1e-5
        } else {
            min_y + (row as f64 / n_steps as f64) * h
        };

        let mut spans = scanline_x_intervals(y, &bounds_slice);
        if spans.is_empty() {
            continue;
        }
        let reverse = row % 2 == 1;
        if reverse {
            spans.reverse();
        }
        for (x0, x1) in spans {
            let (sx, ex) = if reverse { (x1, x0) } else { (x0, x1) };
            let start_pt = [sx, y];
            if let Some(prev) = cur_at_z {
                if dist2(prev, start_pt) <= 2.5 * params.stepover_mm
                    && segment_inside_domain(prev, start_pt, &bounds_slice, &[])
                {
                    moves.push(ToolMove::Linear {
                        x: sx,
                        y,
                        z: zk,
                        feed: params.feed_xy_mm_min,
                    });
                } else {
                    moves.push(ToolMove::Rapid {
                        x: prev[0],
                        y: prev[1],
                        z: params.safe_z_mm,
                    });
                    moves.push(ToolMove::Rapid {
                        x: sx,
                        y,
                        z: params.safe_z_mm,
                    });
                    moves.push(ToolMove::Linear {
                        x: sx,
                        y,
                        z: zk,
                        feed: params.feed_z_mm_min,
                    });
                }
            } else {
                moves.push(ToolMove::Rapid {
                    x: sx,
                    y,
                    z: params.safe_z_mm,
                });
                moves.push(ToolMove::Linear {
                    x: sx,
                    y,
                    z: zk,
                    feed: params.feed_z_mm_min,
                });
            }
            moves.push(ToolMove::Linear {
                x: ex,
                y,
                z: zk,
                feed: params.feed_xy_mm_min,
            });
            cur_at_z = Some([ex, y]);
        }
    }

    if let Some(prev) = cur_at_z {
        moves.push(ToolMove::Rapid {
            x: prev[0],
            y: prev[1],
            z: params.safe_z_mm,
        });
    }
}

fn emit_drill_cycle(
    moves: &mut Vec<ToolMove>,
    holes: &[DrillHole],
    cycle: DrillCycle,
    z_bottom: f64,
    retract_z: f64,
    params: &CuttingParams,
) {
    let first = holes[0];
    moves.push(ToolMove::Rapid {
        x: first.x,
        y: first.y,
        z: params.safe_z_mm,
    });
    for hole in holes {
        match cycle {
            DrillCycle::Standard => {
                moves.push(ToolMove::DrillStandard {
                    x: hole.x,
                    y: hole.y,
                    z: z_bottom,
                    retract_z,
                    retract_mode: DrillRetractMode::InitialLevel,
                    feed: params.feed_z_mm_min,
                });
            }
            DrillCycle::Peck { peck_depth_mm } => {
                moves.push(ToolMove::DrillPeck {
                    x: hole.x,
                    y: hole.y,
                    z: z_bottom,
                    retract_z,
                    peck_q: peck_depth_mm,
                    retract_mode: DrillRetractMode::InitialLevel,
                    feed: params.feed_z_mm_min,
                });
            }
        }
    }
    moves.push(ToolMove::CycleCancel);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn std_stock() -> StockSpec {
        StockSpec::new(0.0, 100.0, 0.0, 80.0, 0.0, -20.0).unwrap()
    }

    fn std_tool() -> ToolSpec {
        ToolSpec::new(1, 6.0, 25.0).unwrap()
    }

    fn std_params() -> CuttingParams {
        CuttingParams {
            stepover_mm: 2.5,
            stepdown_mm: 2.0,
            safe_z_mm: 5.0,
            feed_xy_mm_min: 600.0,
            feed_z_mm_min: 200.0,
            spindle_rpm: 12000,
            lead_in_radius_mm: 1.0,
        }
    }

    #[test]
    fn rejects_invalid_cutting_params_and_impossible_tool() {
        let stock = std_stock();
        let tool = std_tool();
        let mut p = std_params();
        p.stepover_mm = 0.0;
        assert!(matches!(
            p.validate(&tool, &stock),
            Err(CamError::InvalidInput { .. })
        ));

        p = std_params();
        p.stepover_mm = -1.0;
        assert!(matches!(
            p.validate(&tool, &stock),
            Err(CamError::InvalidInput { .. })
        ));

        p = std_params();
        p.stepover_mm = 7.0; // > tool diameter 6.0
        assert!(matches!(
            p.validate(&tool, &stock),
            Err(CamError::InvalidInput { .. })
        ));

        p = std_params();
        p.stepdown_mm = 0.0;
        assert!(matches!(
            p.validate(&tool, &stock),
            Err(CamError::InvalidInput { .. })
        ));

        p = std_params();
        p.safe_z_mm = 0.0; // <= top_z
        assert!(matches!(
            p.validate(&tool, &stock),
            Err(CamError::InvalidInput { .. })
        ));

        // Impossible inner contour (5mm wide with 6mm tool)
        let narrow = Polygon2D::rect(10.0, 10.0, 40.0, 15.0).unwrap();
        let res = generate_toolpath(
            &stock,
            &tool,
            &std_params(),
            &[Operation::Contour2D {
                profile: narrow,
                side: ContourSide::Inner,
                z_top: 0.0,
                z_bottom: -2.0,
            }],
        );
        assert!(matches!(res, Err(CamError::ImpossibleToolGeometry { .. })));

        // Impossible pocket channel (island leaves 4mm channel for 6mm tool)
        let boundary = Polygon2D::rect(20.0, 20.0, 60.0, 60.0).unwrap();
        let island = Polygon2D::rect(24.0, 35.0, 34.0, 45.0).unwrap();
        let res_p = generate_toolpath(
            &stock,
            &tool,
            &std_params(),
            &[Operation::Pocket2D {
                boundary,
                islands: vec![island],
                strategy: PocketStrategy::ZigZag,
                z_top: 0.0,
                z_bottom: -2.0,
            }],
        );
        assert!(matches!(
            res_p,
            Err(CamError::ImpossibleToolGeometry { .. })
        ));
    }
}
