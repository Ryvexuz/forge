//! B-rep feature-to-CAM extraction and sampled OCCT B-rep backplot verification.
//!
//! Extracts planar facing stock, raised boss steps / recessed pockets, circular bores,
//! drilled holes (`G81`/`G83`), and outer part silhouette directly from an
//! [`brep_kernel::occt_native::OcctShape`] (mm, Z-up). The backplot checks for
//! gouges and rapid crashes using a heightmap and sampled solid classifications.
//! Stock containment, residual material and feature coverage need separate checks.

use std::f64::consts::TAU;

use brep_kernel::occt_native::{
    OcctFaceInfo, OcctPointState, OcctShape, OcctSurfaceKind, OcctTessellation,
};

use crate::backplot::{BackplotConfig, BackplotReport, simulate_moves_on_grid};
use crate::error::CamError;
use crate::gcode::{export_gcode_rs274, parse_gcode_rs274};
use crate::geometry::{Polygon2D, Vec2, conservative_outer_polygon_from_points};
use crate::toolpath::{
    ContourSide, CuttingParams, DrillCycle, DrillHole, Operation, PocketStrategy, StockSpec,
    ToolMove, ToolProfile, ToolSpec, Toolpath, generate_toolpath,
};

const MAX_OCCT_BACKPLOT_GRID_CELLS: usize = 1_048_576;
const MAX_OCCT_CLASSIFY_SAMPLES: usize = 16_384;

/// Configuration for B-rep feature-to-CAM extraction and toolpath generation.
#[derive(Debug, Clone, PartialEq)]
pub struct BrepCamOptions {
    /// Extra top stock allowance above the part's highest Z plane (mm) cleared by `FaceMill`.
    /// Set to `0.0` when stock top already coincides with part top.
    pub top_stock_allowance_mm: f64,
    /// Minimum lateral XY stock margin around the part bounding box (mm).
    pub xy_stock_margin_mm: f64,
    /// Optional explicit tool diameter (mm). When `None`, auto-selected from part features.
    pub tool_diameter_mm: Option<f64>,
    /// Upper bound on auto-selected tool diameter (mm).
    pub max_tool_diameter_mm: f64,
    /// Stepover as a fraction of tool diameter in `(0, 1]`.
    pub stepover_ratio: f64,
    /// Maximum Z depth of cut per pass (mm).
    pub stepdown_mm: f64,
    /// Clearance plane height above `stock.top_z` (mm).
    pub safe_z_clearance_mm: f64,
    /// Drill retract plane `R` height above `stock.top_z` (mm).
    pub drill_retract_clearance_mm: f64,
    /// Hole depth-to-diameter ratio above which `G83` peck drilling is selected instead of `G81`.
    pub peck_depth_ratio: f64,
    /// Peck increment `Q` as a fraction of tool diameter for `G83`.
    pub peck_q_ratio: f64,
    /// XY cutting feedrate (mm/min).
    pub feed_xy_mm_min: f64,
    /// Z plunge and drilling feedrate (mm/min).
    pub feed_z_mm_min: f64,
    /// Spindle speed (RPM).
    pub spindle_rpm: u32,
    /// Linear deflection (mm) for OCCT tessellation during feature extraction.
    pub tess_lin_deflection_mm: f64,
    /// Angular deflection (rad) for OCCT tessellation during feature extraction.
    pub tess_ang_deflection_rad: f64,
    /// Polygon side count for circular bore pockets.
    pub circle_segments: usize,
}

impl Default for BrepCamOptions {
    fn default() -> Self {
        Self {
            top_stock_allowance_mm: 2.0,
            xy_stock_margin_mm: 12.0,
            tool_diameter_mm: None,
            max_tool_diameter_mm: 6.0,
            stepover_ratio: 0.45,
            stepdown_mm: 2.5,
            safe_z_clearance_mm: 5.0,
            drill_retract_clearance_mm: 2.0,
            peck_depth_ratio: 1.5,
            peck_q_ratio: 0.5,
            feed_xy_mm_min: 600.0,
            feed_z_mm_min: 200.0,
            spindle_rpm: 12_000,
            tess_lin_deflection_mm: 0.02,
            tess_ang_deflection_rad: 0.1,
            circle_segments: 48,
        }
    }
}

/// A vertical circular hole/bore extracted analytically from OCCT cylindrical B-rep faces.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractedHole {
    pub center_xy: [f64; 2],
    pub diameter_mm: f64,
    pub z_top: f64,
    pub z_bottom: f64,
    pub is_through: bool,
}

/// A horizontal upward-facing planar Z level extracted from OCCT planar B-rep faces.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractedPlanarStep {
    pub z_mm: f64,
    pub area_mm2: f64,
    pub bbox_min_xy: [f64; 2],
    pub bbox_max_xy: [f64; 2],
}

/// Supported 2.5D features identified on an `OcctShape` for the selected tool.
#[derive(Debug, Clone, PartialEq)]
pub struct BrepCamFeatures {
    pub part_bbox_min: [f64; 3],
    pub part_bbox_max: [f64; 3],
    pub top_plane_z: f64,
    pub bottom_plane_z: f64,
    pub planar_steps: Vec<ExtractedPlanarStep>,
    pub drill_holes: Vec<ExtractedHole>,
    pub milled_bores: Vec<ExtractedHole>,
    pub outer_silhouette: Polygon2D,
    /// `(step_z_mm, boss_island_polygon)` for each raised boss step cleared by pocketing.
    pub boss_islands: Vec<(f64, Polygon2D)>,
    /// `(z_top_mm, z_bottom_mm, pocket_boundary)` for internal recessed blind pockets.
    pub recessed_pockets: Vec<(f64, f64, Polygon2D)>,
}

/// End-to-end B-rep-driven CAM plan with stock, tool, operations, toolpath, and RS-274 G-code.
#[derive(Debug, Clone, PartialEq)]
pub struct BrepCamPlan {
    pub features: BrepCamFeatures,
    pub stock: StockSpec,
    pub tool: ToolSpec,
    pub params: CuttingParams,
    pub ops: Vec<Operation>,
    pub toolpath: Toolpath,
    pub gcode: String,
}

/// Extracts 2.5D machining features (top plane, step planes, drilled holes, milled bores,
/// boss islands, and outer silhouette) directly from an [`OcctShape`].
///
/// The silhouette conservatively encloses the projected points. Holes narrower
/// than the selected tool can be omitted. A drill entry records the nominal
/// hole diameter, which can exceed the tool diameter.
pub fn extract_cam_features_from_occt(
    shape: &OcctShape,
    opts: &BrepCamOptions,
) -> Result<BrepCamFeatures, CamError> {
    validate_options(opts)?;
    let (features, _tool_d) = extract_features_internal(shape, opts)?;
    Ok(features)
}

/// Extracts B-rep features, generates a multi-operation 2.5D CAM toolpath
/// (`FaceMill` + boss/bore `Pocket2D` + `Drill` `G81`/`G83` + outer `Contour2D`), and exports
/// RS-274 G-code for simulation.
///
/// The feature selection limits of [`extract_cam_features_from_occt`] apply.
/// Pockets without a usable offset can be omitted. A drill cycle sweeps only
/// the selected tool diameter, so a larger target hole can retain material.
pub fn extract_cam_plan_from_occt(
    shape: &OcctShape,
    opts: &BrepCamOptions,
) -> Result<BrepCamPlan, CamError> {
    validate_options(opts)?;
    let (features, tool_d) = extract_features_internal(shape, opts)?;

    let xy_margin = opts.xy_stock_margin_mm.max(tool_d * 2.0 + 2.0);
    let stock_top_z = features.top_plane_z + opts.top_stock_allowance_mm;
    let stock_bottom_z = features.bottom_plane_z;
    let stock = StockSpec::new(
        features.part_bbox_min[0] - xy_margin,
        features.part_bbox_max[0] + xy_margin,
        features.part_bbox_min[1] - xy_margin,
        features.part_bbox_max[1] + xy_margin,
        stock_top_z,
        stock_bottom_z,
    )?;

    let part_height = stock.top_z - stock.bottom_z;
    let tool = ToolSpec::new(1, tool_d, (part_height + 10.0).max(25.0))?;
    // The validated ratio is at most one. Retain the planner's stepover
    // floor and let CuttingParams::validate reject tools below it before
    // generation, even when the caller explicitly selects a tiny diameter.
    let stepover_mm = (tool_d * opts.stepover_ratio).max(0.25);
    let params = CuttingParams {
        stepover_mm,
        stepdown_mm: opts.stepdown_mm.max(0.25),
        safe_z_mm: stock.top_z + opts.safe_z_clearance_mm,
        feed_xy_mm_min: opts.feed_xy_mm_min,
        feed_z_mm_min: opts.feed_z_mm_min,
        spindle_rpm: opts.spindle_rpm,
        lead_in_radius_mm: (tool_d * 0.15).min(stepover_mm * 0.4),
    };

    let mut ops = Vec::new();

    // 1. Top facing pass to remove stock allowance down to the part's top planar face.
    if opts.top_stock_allowance_mm > 1e-4 {
        let face_boundary = Polygon2D::rect(stock.min_x, stock.min_y, stock.max_x, stock.max_y)?;
        ops.push(Operation::FaceMill {
            boundary: face_boundary,
            z_top: stock.top_z,
            z_bottom: features.top_plane_z,
        });
    }

    // 2. Boss step clearing pockets (from highest Z downward to each flange/step plane).
    let mut outer_z_top = features.top_plane_z;
    if !features.boss_islands.is_empty() {
        let step_margin = tool_d + 2.0;
        let step_bound = Polygon2D::rect(
            (features.part_bbox_min[0] - step_margin).max(stock.min_x + 0.25),
            (features.part_bbox_min[1] - step_margin).max(stock.min_y + 0.25),
            (features.part_bbox_max[0] + step_margin).min(stock.max_x - 0.25),
            (features.part_bbox_max[1] + step_margin).min(stock.max_y - 0.25),
        )?;
        for (step_z, island) in &features.boss_islands {
            if *step_z < outer_z_top - 1e-3 {
                ops.push(Operation::Pocket2D {
                    boundary: step_bound.clone(),
                    islands: vec![island.clone()],
                    strategy: PocketStrategy::ZigZag,
                    z_top: outer_z_top,
                    z_bottom: *step_z,
                });
                outer_z_top = *step_z;
            }
        }
    }

    // 3. Drill holes (G81 standard or G83 peck depending on depth/diameter ratio).
    let retract_z = (stock.top_z + opts.drill_retract_clearance_mm)
        .min(params.safe_z_mm)
        .max(stock.top_z + 0.5);
    let drill_groups = group_holes_by_z(&features.drill_holes);
    for (z_top, z_bottom, group_holes) in drill_groups {
        let depth = z_top - z_bottom;
        if depth <= 1e-4 {
            continue;
        }
        let cycle = if depth > opts.peck_depth_ratio * tool_d {
            DrillCycle::Peck {
                peck_depth_mm: (tool_d * opts.peck_q_ratio).max(0.5),
            }
        } else {
            DrillCycle::Standard
        };
        let holes: Vec<DrillHole> = group_holes
            .iter()
            .map(|h| DrillHole::with_diameter(h.center_xy[0], h.center_xy[1], h.diameter_mm))
            .collect();
        ops.push(Operation::Drill {
            holes,
            cycle,
            z_top: z_top.min(stock.top_z),
            z_bottom: z_bottom.max(stock.bottom_z),
            retract_z,
        });
    }

    // If the part has large circular bores but no smaller drill holes, emit a center pilot drill
    // before pocket-milling the bores so entry is pre-drilled with a canned drill cycle.
    if features.drill_holes.is_empty() && !features.milled_bores.is_empty() {
        let pilot_groups = group_holes_by_z(&features.milled_bores);
        for (z_top, z_bottom, group_holes) in pilot_groups {
            let depth = z_top - z_bottom;
            if depth <= 1e-4 {
                continue;
            }
            let cycle = if depth > opts.peck_depth_ratio * tool_d {
                DrillCycle::Peck {
                    peck_depth_mm: (tool_d * opts.peck_q_ratio).max(0.5),
                }
            } else {
                DrillCycle::Standard
            };
            let holes: Vec<DrillHole> = group_holes
                .iter()
                .map(|h| DrillHole::with_diameter(h.center_xy[0], h.center_xy[1], h.diameter_mm))
                .collect();
            ops.push(Operation::Drill {
                holes,
                cycle,
                z_top: z_top.min(stock.top_z),
                z_bottom: z_bottom.max(stock.bottom_z),
                retract_z,
            });
        }
    }

    // 4. Milled circular bores (inscribed polygon pocket so tool never crosses cylinder wall).
    for bore in &features.milled_bores {
        let r_safe = 0.5 * bore.diameter_mm - 0.01;
        if r_safe <= tool.radius_mm() + 0.05 {
            continue;
        }
        let bore_poly = Polygon2D::circle_inscribed(bore.center_xy, r_safe, opts.circle_segments)?;
        if bore_poly.offset(-tool.radius_mm())?.is_empty() {
            continue;
        }
        let z_top = bore.z_top.min(stock.top_z);
        let z_bottom = bore.z_bottom.max(stock.bottom_z);
        if z_top > z_bottom + 1e-4 {
            ops.push(Operation::Pocket2D {
                boundary: bore_poly,
                islands: Vec::new(),
                strategy: PocketStrategy::OffsetContour,
                z_top,
                z_bottom,
            });
        }
    }

    // 4b. Internal recessed blind pockets.
    for (z_top, z_bottom, pocket_poly) in &features.recessed_pockets {
        if pocket_poly.offset(-tool.radius_mm())?.is_empty() {
            continue;
        }
        let zt = z_top.min(stock.top_z);
        let zb = z_bottom.max(stock.bottom_z);
        if zt > zb + 1e-4 {
            ops.push(Operation::Pocket2D {
                boundary: pocket_poly.clone(),
                islands: Vec::new(),
                strategy: PocketStrategy::OffsetContour,
                z_top: zt,
                z_bottom: zb,
            });
        }
    }

    // 5. Outer silhouette contour down to part bottom.
    if outer_z_top > features.bottom_plane_z + 1e-4 {
        ops.push(Operation::Contour2D {
            profile: features.outer_silhouette.clone(),
            side: ContourSide::Outer,
            z_top: outer_z_top,
            z_bottom: features.bottom_plane_z,
        });
    }

    if ops.is_empty() {
        return Err(CamError::invalid_input(
            "extract_cam_plan_from_occt",
            "B-rep shape yielded no machinable operations",
        ));
    }

    let toolpath = generate_toolpath(&stock, &tool, &params, &ops)?;
    let gcode = export_gcode_rs274(&toolpath)?;

    Ok(BrepCamPlan {
        features,
        stock,
        tool,
        params,
        ops,
        toolpath,
        gcode,
    })
}

/// Simulates RS-274 moves on a 2.5D heightmap over the supplied stock. Reports
/// rapid crashes and keepout violations detected at the chosen resolution.
/// Also checks a bounded set of tool interior samples against the analytic
/// [`OcctShape`] using [`OcctShape::classify_points`].
///
/// A successful report requires some material removal. It can still describe
/// stock that excludes part of the solid, missing operations or excess material
/// left in a feature. Fixture clearance also requires a separate check.
pub fn simulate_and_verify_gcode_against_occt(
    gcode_text: &str,
    shape: &OcctShape,
    stock: &StockSpec,
    tool: &ToolSpec,
    cfg: &BackplotConfig,
) -> Result<BackplotReport, CamError> {
    if !cfg.cell_mm.is_finite() || !cfg.gouge_tol_mm.is_finite() {
        return Err(CamError::non_finite("BackplotConfig"));
    }
    if cfg.cell_mm <= 0.0 || cfg.gouge_tol_mm <= 0.0 {
        return Err(CamError::invalid_input(
            "BackplotConfig",
            "cell_mm and gouge_tol_mm must be > 0",
        ));
    }
    if !stock.min_x.is_finite()
        || !stock.max_x.is_finite()
        || !stock.min_y.is_finite()
        || !stock.max_y.is_finite()
        || !stock.top_z.is_finite()
        || !stock.bottom_z.is_finite()
        || stock.max_x <= stock.min_x
        || stock.max_y <= stock.min_y
        || stock.top_z <= stock.bottom_z
    {
        return Err(CamError::invalid_input("StockSpec", "invalid stock bounds"));
    }
    if !tool.diameter_mm.is_finite() || tool.diameter_mm <= 0.0 || tool.tool_number == 0 {
        return Err(CamError::invalid_input(
            "ToolSpec",
            "invalid tool specification",
        ));
    }
    if tool.profile != ToolProfile::FlatEndMill {
        return Err(CamError::invalid_input(
            "ToolSpec::profile",
            "the OCCT heightmap backplot models a flat end mill only; verify ball-nose \
             toolpaths with simulate_and_verify_surface_gcode",
        ));
    }

    let width = stock.max_x - stock.min_x;
    let height = stock.max_y - stock.min_y;
    let nx = (width / cfg.cell_mm).ceil().max(1.0) as usize;
    let ny = (height / cfg.cell_mm).ceil().max(1.0) as usize;
    let total_cells = nx
        .checked_mul(ny)
        .ok_or_else(|| CamError::resource_limit("OCCT backplot grid size overflow"))?;
    if total_cells > MAX_OCCT_BACKPLOT_GRID_CELLS {
        return Err(CamError::resource_limit(format!(
            "OCCT backplot grid {nx}x{ny} = {total_cells} cells exceeds {MAX_OCCT_BACKPLOT_GRID_CELLS}"
        )));
    }

    let dx_cell = width / nx as f64;
    let dy_cell = height / ny as f64;
    let cell_area = dx_cell * dy_cell;

    let tess = shape
        .tessellate(0.02, 0.1, false, 1e-6)
        .map_err(|e| CamError::invalid_input("OcctShape::tessellate", e.to_string()))?;
    let faces = shape
        .inspect_faces()
        .map_err(|e| CamError::invalid_input("OcctShape::inspect_faces", e.to_string()))?;
    let mp = shape
        .mass_properties()
        .map_err(|e| CamError::invalid_input("OcctShape::mass_properties", e.to_string()))?;

    let planar_steps = extract_planar_steps(&faces);
    let holes = extract_vertical_holes(&faces, &planar_steps, mp.bbox_min[2], mp.bbox_max[2]);
    let keepout_z = build_brep_keepout_heightmap(&tess, &holes, stock, nx, ny, dx_cell, dy_cell);
    let mut heightmap = vec![stock.top_z; total_cells];

    let (rapid_move_count, cut_move_count) = simulate_moves_on_grid(
        gcode_text,
        stock,
        tool,
        cfg,
        nx,
        ny,
        dx_cell,
        dy_cell,
        &keepout_z,
        &mut heightmap,
        true,
    )?;

    // Second independent check: classify swept tool interior samples directly against the exact
    // analytic OCCT B-rep solid using BRepClass3d_SolidClassifier.
    verify_tool_samples_against_occt_solid(
        gcode_text,
        shape,
        stock,
        tool,
        mp.bbox_max[2],
        cfg.gouge_tol_mm,
    )?;

    let mut cut_min = [f64::INFINITY; 3];
    let mut cut_max = [f64::NEG_INFINITY; 3];
    let mut removed_volume_mm3 = 0.0_f64;
    let mut any_cut = false;

    for iy in 0..ny {
        let cy = stock.min_y + (iy as f64 + 0.5) * dy_cell;
        for ix in 0..nx {
            let cx = stock.min_x + (ix as f64 + 0.5) * dx_cell;
            let z = heightmap[iy * nx + ix];
            if z < stock.top_z - 1e-9 {
                any_cut = true;
                removed_volume_mm3 += (stock.top_z - z) * cell_area;
                cut_min[0] = cut_min[0].min(cx);
                cut_max[0] = cut_max[0].max(cx);
                cut_min[1] = cut_min[1].min(cy);
                cut_max[1] = cut_max[1].max(cy);
                cut_min[2] = cut_min[2].min(z);
                cut_max[2] = cut_max[2].max(z);
            }
        }
    }

    if !any_cut || cut_move_count == 0 {
        return Err(CamError::VerificationFailed {
            detail: "no material was cut during OCCT B-rep backplot simulation".to_string(),
        });
    }

    let max_cut_depth_mm = stock.top_z - cut_min[2];

    Ok(BackplotReport {
        cut_min,
        cut_max,
        removed_volume_mm3,
        max_cut_depth_mm,
        rapid_move_count,
        cut_move_count,
        gouge_count: 0,
        rapid_crash_count: 0,
    })
}

fn validate_options(opts: &BrepCamOptions) -> Result<(), CamError> {
    if !opts.top_stock_allowance_mm.is_finite()
        || !opts.xy_stock_margin_mm.is_finite()
        || !opts.max_tool_diameter_mm.is_finite()
        || !opts.stepover_ratio.is_finite()
        || !opts.stepdown_mm.is_finite()
        || !opts.safe_z_clearance_mm.is_finite()
        || !opts.drill_retract_clearance_mm.is_finite()
        || !opts.peck_depth_ratio.is_finite()
        || !opts.peck_q_ratio.is_finite()
        || !opts.feed_xy_mm_min.is_finite()
        || !opts.feed_z_mm_min.is_finite()
        || !opts.tess_lin_deflection_mm.is_finite()
        || !opts.tess_ang_deflection_rad.is_finite()
    {
        return Err(CamError::non_finite("BrepCamOptions"));
    }
    if let Some(d) = opts.tool_diameter_mm {
        if !d.is_finite() {
            return Err(CamError::non_finite("BrepCamOptions::tool_diameter_mm"));
        }
        if d <= 0.0 {
            return Err(CamError::invalid_input(
                "BrepCamOptions::tool_diameter_mm",
                "tool_diameter_mm must be > 0",
            ));
        }
    }
    if opts.top_stock_allowance_mm < 0.0 || opts.xy_stock_margin_mm <= 0.0 {
        return Err(CamError::invalid_input(
            "BrepCamOptions",
            "top_stock_allowance_mm must be >= 0 and xy_stock_margin_mm > 0",
        ));
    }
    if opts.max_tool_diameter_mm <= 0.0
        || opts.stepover_ratio <= 0.0
        || opts.stepover_ratio > 1.0
        || opts.stepdown_mm <= 0.0
        || opts.safe_z_clearance_mm <= 0.0
        || opts.drill_retract_clearance_mm <= 0.0
        || opts.peck_depth_ratio <= 0.0
        || opts.peck_q_ratio <= 0.0
        || opts.feed_xy_mm_min <= 0.0
        || opts.feed_z_mm_min <= 0.0
        || opts.spindle_rpm == 0
        || opts.tess_lin_deflection_mm <= 0.0
        || opts.tess_ang_deflection_rad <= 0.0
        || opts.circle_segments < 8
    {
        return Err(CamError::invalid_input(
            "BrepCamOptions",
            "invalid cutting or tessellation parameter",
        ));
    }
    Ok(())
}

fn extract_features_internal(
    shape: &OcctShape,
    opts: &BrepCamOptions,
) -> Result<(BrepCamFeatures, f64), CamError> {
    let mp = shape
        .mass_properties()
        .map_err(|e| CamError::invalid_input("OcctShape::mass_properties", e.to_string()))?;
    let faces = shape
        .inspect_faces()
        .map_err(|e| CamError::invalid_input("OcctShape::inspect_faces", e.to_string()))?;
    let tess = shape
        .tessellate(
            opts.tess_lin_deflection_mm,
            opts.tess_ang_deflection_rad,
            false,
            1e-6,
        )
        .map_err(|e| CamError::invalid_input("OcctShape::tessellate", e.to_string()))?;

    let part_bbox_min = mp.bbox_min;
    let part_bbox_max = mp.bbox_max;
    let top_plane_z = part_bbox_max[2];
    let bottom_plane_z = part_bbox_min[2];
    if top_plane_z <= bottom_plane_z + 1e-4 {
        return Err(CamError::invalid_input(
            "OcctShape",
            "shape has degenerate Z thickness",
        ));
    }

    // 1. Extract upward-facing planar Z steps.
    let planar_steps = extract_planar_steps(&faces);

    // 2. Extract vertical internal circular holes/bores (merging split half-cylinders).
    let all_holes = extract_vertical_holes(&faces, &planar_steps, bottom_plane_z, top_plane_z);

    // 3. Auto-select tool diameter (or use explicit override).
    let part_min_xy = (part_bbox_max[0] - part_bbox_min[0])
        .min(part_bbox_max[1] - part_bbox_min[1])
        .max(2.0);
    let tool_d = match opts.tool_diameter_mm {
        Some(d) => d,
        None => {
            if let Some(min_hole_d) = all_holes.iter().map(|h| h.diameter_mm).reduce(f64::min) {
                min_hole_d
                    .min(opts.max_tool_diameter_mm)
                    .min(part_min_xy * 0.25)
                    .max(1.0)
            } else {
                opts.max_tool_diameter_mm.min(part_min_xy * 0.25).max(1.0)
            }
        }
    };

    // Partition holes into drilled holes vs milled bores.
    let mut drill_holes = Vec::new();
    let mut milled_bores = Vec::new();
    for h in all_holes {
        if h.diameter_mm + 1e-4 < tool_d {
            continue;
        }
        if h.diameter_mm <= tool_d * 1.5 + 1e-4 {
            drill_holes.push(h);
        } else {
            milled_bores.push(h);
        }
    }

    // 4. Outer XY silhouette of the entire B-rep solid (conservatively enclosing all fillets).
    let safety_pad = opts.tess_lin_deflection_mm.max(0.03);
    let all_xy: Vec<Vec2> = tess.vertices.iter().map(|v| [v.x, v.y]).collect();
    let outer_silhouette = conservative_outer_polygon_from_points(&all_xy, safety_pad, 1.0, 0.25)?;
    let outer_area = outer_silhouette.signed_area();

    // 5. Identify intermediate planar steps: raised boss islands vs internal recessed pockets.
    let mut boss_islands = Vec::new();
    let mut recessed_pockets = Vec::new();
    for step in &planar_steps {
        if step.z_mm >= top_plane_z - 0.1 || step.z_mm <= bottom_plane_z + 0.1 {
            continue;
        }
        let mut above_pts: Vec<Vec2> = Vec::new();
        for &[i0, i1, i2] in &tess.triangles {
            let v0 = tess.vertices[i0];
            let v1 = tess.vertices[i1];
            let v2 = tess.vertices[i2];
            let max_z = v0.z.max(v1.z).max(v2.z);
            if max_z > step.z_mm + 0.05 {
                above_pts.push([v0.x, v0.y]);
                above_pts.push([v1.x, v1.y]);
                above_pts.push([v2.x, v2.y]);
            }
        }
        if above_pts.len() < 3 {
            continue;
        }
        if let Ok(island_poly) =
            conservative_outer_polygon_from_points(&above_pts, safety_pad, 1.0, 0.25)
        {
            if island_poly.signed_area() < 0.92 * outer_area {
                boss_islands.push((step.z_mm, island_poly));
            } else {
                // Check for internal planar faces recessed inside the outer boundary.
                for f in &faces {
                    if let OcctSurfaceKind::Plane { origin, normal } = f.surface
                        && normal[2] > 0.999
                        && (origin[2] - step.z_mm).abs() <= 0.05
                        && f.bbox_min[0] > part_bbox_min[0] + 0.5
                        && f.bbox_max[0] < part_bbox_max[0] - 0.5
                        && f.bbox_min[1] > part_bbox_min[1] + 0.5
                        && f.bbox_max[1] < part_bbox_max[1] - 0.5
                    {
                        let mut face_pts = Vec::new();
                        for (ti, &fid) in tess.face_ids.iter().enumerate() {
                            if fid == f.face_id {
                                let [i0, i1, i2] = tess.triangles[ti];
                                for idx in [i0, i1, i2] {
                                    let v = tess.vertices[idx];
                                    face_pts.push([v.x, v.y]);
                                }
                            }
                        }
                        if let Ok(raw_poly) =
                            conservative_outer_polygon_from_points(&face_pts, 0.0, 1.0, 0.25)
                            && let Ok(mut inset) = raw_poly.offset(-safety_pad)
                            && let Some(p) = inset.pop()
                        {
                            recessed_pockets.push((top_plane_z, step.z_mm, p));
                        }
                    }
                }
            }
        }
    }
    // Sort boss steps descending from highest step down to lowest step.
    boss_islands.sort_by(|a, b| b.0.total_cmp(&a.0));

    let features = BrepCamFeatures {
        part_bbox_min,
        part_bbox_max,
        top_plane_z,
        bottom_plane_z,
        planar_steps,
        drill_holes,
        milled_bores,
        outer_silhouette,
        boss_islands,
        recessed_pockets,
    };
    Ok((features, tool_d))
}

fn extract_planar_steps(faces: &[OcctFaceInfo]) -> Vec<ExtractedPlanarStep> {
    let mut steps: Vec<ExtractedPlanarStep> = Vec::new();
    for f in faces {
        if let OcctSurfaceKind::Plane { origin, normal } = f.surface
            && normal[2] > 0.999
            && f.area_mm2 > 0.5
        {
            let z = origin[2];
            if let Some(existing) = steps.iter_mut().find(|s| (s.z_mm - z).abs() <= 0.05) {
                existing.z_mm = existing.z_mm.max(z);
                existing.area_mm2 += f.area_mm2;
                existing.bbox_min_xy[0] = existing.bbox_min_xy[0].min(f.bbox_min[0]);
                existing.bbox_min_xy[1] = existing.bbox_min_xy[1].min(f.bbox_min[1]);
                existing.bbox_max_xy[0] = existing.bbox_max_xy[0].max(f.bbox_max[0]);
                existing.bbox_max_xy[1] = existing.bbox_max_xy[1].max(f.bbox_max[1]);
            } else {
                steps.push(ExtractedPlanarStep {
                    z_mm: z,
                    area_mm2: f.area_mm2,
                    bbox_min_xy: [f.bbox_min[0], f.bbox_min[1]],
                    bbox_max_xy: [f.bbox_max[0], f.bbox_max[1]],
                });
            }
        }
    }
    steps.sort_by(|a, b| b.z_mm.total_cmp(&a.z_mm));
    steps
}

fn extract_vertical_holes(
    faces: &[OcctFaceInfo],
    planar_steps: &[ExtractedPlanarStep],
    bottom_plane_z: f64,
    top_plane_z: f64,
) -> Vec<ExtractedHole> {
    struct CylGroup {
        cx: f64,
        cy: f64,
        radius: f64,
        z_min: f64,
        z_max: f64,
        u_span_total: f64,
    }

    let mut groups: Vec<CylGroup> = Vec::new();
    for f in faces {
        if let OcctSurfaceKind::Cylinder {
            origin,
            axis,
            radius,
            is_internal,
        } = f.surface
        {
            if !is_internal || axis[2].abs() < 0.999 || radius <= 1e-3 {
                continue;
            }
            let cx = origin[0];
            let cy = origin[1];
            let u_span = f.u_span();
            if let Some(g) = groups
                .iter_mut()
                .find(|g| (g.cx - cx).hypot(g.cy - cy) <= 1e-2 && (g.radius - radius).abs() <= 1e-2)
            {
                g.z_min = g.z_min.min(f.bbox_min[2]);
                g.z_max = g.z_max.max(f.bbox_max[2]);
                g.u_span_total += u_span;
            } else {
                groups.push(CylGroup {
                    cx,
                    cy,
                    radius,
                    z_min: f.bbox_min[2],
                    z_max: f.bbox_max[2],
                    u_span_total: u_span,
                });
            }
        }
    }

    let mut holes = Vec::new();
    for g in groups {
        // Require a full (or nearly full) 360-degree internal cylindrical wall to exclude corner fillets.
        if g.u_span_total < 0.85 * TAU {
            continue;
        }
        let is_through = (g.z_min - bottom_plane_z).abs() <= 0.25;
        let z_bottom = if is_through { bottom_plane_z } else { g.z_min };
        // Snap z_top to a nearby upward planar step if within 0.25 mm (handles top chamfers/fillets).
        let mut z_top = g.z_max.min(top_plane_z);
        for s in planar_steps {
            if (s.z_mm - z_top).abs() <= 0.25 {
                z_top = s.z_mm;
                break;
            }
        }
        if z_top > z_bottom + 1e-3 {
            holes.push(ExtractedHole {
                center_xy: [g.cx, g.cy],
                diameter_mm: 2.0 * g.radius,
                z_top,
                z_bottom,
                is_through,
            });
        }
    }

    holes.sort_by(|a, b| {
        a.diameter_mm
            .total_cmp(&b.diameter_mm)
            .then_with(|| a.center_xy[0].total_cmp(&b.center_xy[0]))
            .then_with(|| a.center_xy[1].total_cmp(&b.center_xy[1]))
    });
    holes
}

fn group_holes_by_z(holes: &[ExtractedHole]) -> Vec<(f64, f64, Vec<ExtractedHole>)> {
    let mut groups: Vec<(f64, f64, Vec<ExtractedHole>)> = Vec::new();
    for h in holes {
        if let Some(g) = groups
            .iter_mut()
            .find(|(zt, zb, _)| (*zt - h.z_top).abs() <= 0.05 && (*zb - h.z_bottom).abs() <= 0.05)
        {
            g.0 = g.0.max(h.z_top);
            g.1 = g.1.max(h.z_bottom);
            g.2.push(h.clone());
        } else {
            groups.push((h.z_top, h.z_bottom, vec![h.clone()]));
        }
    }
    groups
}

fn build_brep_keepout_heightmap(
    tess: &OcctTessellation,
    holes: &[ExtractedHole],
    stock: &StockSpec,
    nx: usize,
    ny: usize,
    dx_cell: f64,
    dy_cell: f64,
) -> Vec<f64> {
    let mut keepout = vec![stock.bottom_z; nx * ny];

    for &[i0, i1, i2] in &tess.triangles {
        let v0 = tess.vertices[i0];
        let v1 = tess.vertices[i1];
        let v2 = tess.vertices[i2];

        let ax = v0.x;
        let ay = v0.y;
        let bx = v1.x;
        let by = v1.y;
        let cx = v2.x;
        let cy = v2.y;

        let area2 = (bx - ax) * (cy - ay) - (by - ay) * (cx - ax);
        if area2.abs() <= 1e-12 {
            continue;
        }
        let inv_area2 = 1.0 / area2;

        let tri_min_x = ax.min(bx).min(cx);
        let tri_max_x = ax.max(bx).max(cx);
        let tri_min_y = ay.min(by).min(cy);
        let tri_max_y = ay.max(by).max(cy);

        if tri_max_x < stock.min_x
            || tri_min_x > stock.max_x
            || tri_max_y < stock.min_y
            || tri_min_y > stock.max_y
        {
            continue;
        }

        let ix0 = (((tri_min_x - stock.min_x) / dx_cell).floor() as isize).max(0) as usize;
        let ix1 = (((tri_max_x - stock.min_x) / dx_cell).ceil() as usize).min(nx);
        let iy0 = (((tri_min_y - stock.min_y) / dy_cell).floor() as isize).max(0) as usize;
        let iy1 = (((tri_max_y - stock.min_y) / dy_cell).ceil() as usize).min(ny);

        for iy in iy0..iy1 {
            let py = stock.min_y + (iy as f64 + 0.5) * dy_cell;
            for ix in ix0..ix1 {
                let px = stock.min_x + (ix as f64 + 0.5) * dx_cell;
                let w0 = ((bx - px) * (cy - py) - (by - py) * (cx - px)) * inv_area2;
                let w1 = ((cx - px) * (ay - py) - (cy - py) * (ax - px)) * inv_area2;
                let w2 = 1.0 - w0 - w1;
                if w0 >= -1e-7 && w1 >= -1e-7 && w2 >= -1e-7 {
                    let tz = (w0 * v0.z + w1 * v1.z + w2 * v2.z).min(stock.top_z);
                    let idx = iy * nx + ix;
                    if tz > keepout[idx] {
                        keepout[idx] = tz;
                    }
                }
            }
        }
    }

    // Refine cells strictly inside full vertical analytic holes so tessellation chord sagitta
    // never bleeds a false keepout floor into a cylindrical hole.
    for h in holes {
        let radius = 0.5 * h.diameter_mm;
        if radius <= 0.1 {
            continue;
        }
        let r_clear = (radius - 0.02).max(0.0);
        let r_sq = r_clear * r_clear;
        let hole_floor = if h.is_through {
            stock.bottom_z
        } else {
            h.z_bottom
        };
        let ix0 =
            (((h.center_xy[0] - r_clear - stock.min_x) / dx_cell).floor() as isize).max(0) as usize;
        let ix1 = (((h.center_xy[0] + r_clear - stock.min_x) / dx_cell).ceil() as usize).min(nx);
        let iy0 =
            (((h.center_xy[1] - r_clear - stock.min_y) / dy_cell).floor() as isize).max(0) as usize;
        let iy1 = (((h.center_xy[1] + r_clear - stock.min_y) / dy_cell).ceil() as usize).min(ny);
        for iy in iy0..iy1 {
            let py = stock.min_y + (iy as f64 + 0.5) * dy_cell;
            let dy = py - h.center_xy[1];
            for ix in ix0..ix1 {
                let px = stock.min_x + (ix as f64 + 0.5) * dx_cell;
                let dx = px - h.center_xy[0];
                if dx * dx + dy * dy <= r_sq {
                    let idx = iy * nx + ix;
                    keepout[idx] = keepout[idx].min(hole_floor);
                }
            }
        }
    }

    keepout
}

fn verify_tool_samples_against_occt_solid(
    gcode_text: &str,
    shape: &OcctShape,
    stock: &StockSpec,
    tool: &ToolSpec,
    part_max_z: f64,
    gouge_tol_mm: f64,
) -> Result<(), CamError> {
    let program = parse_gcode_rs274(gcode_text)?;
    let r_check = (tool.radius_mm() - gouge_tol_mm).max(0.0);
    let mut cur = [0.0_f64, 0.0_f64, stock.top_z];
    let mut canned_init_z: Option<f64> = None;
    let mut sample_pts: Vec<[f64; 3]> = Vec::new();

    let mut push_tool_disk = |x: f64, y: f64, z: f64| {
        if sample_pts.len() >= MAX_OCCT_CLASSIFY_SAMPLES {
            return;
        }
        let z_check = z + gouge_tol_mm;
        if z_check > part_max_z {
            return;
        }
        sample_pts.push([x, y, z_check]);
        if r_check > 1e-4 {
            for k in 0..4 {
                let ang = (k as f64) * std::f64::consts::FRAC_PI_2;
                sample_pts.push([x + r_check * ang.cos(), y + r_check * ang.sin(), z_check]);
            }
        }
    };

    for mv in &program.moves {
        match *mv {
            ToolMove::SpindleOn { .. }
            | ToolMove::SpindleOff
            | ToolMove::ProgramEnd
            | ToolMove::CycleCancel => {
                canned_init_z = None;
            }
            ToolMove::Rapid { x, y, z } => {
                canned_init_z = None;
                cur = [x, y, z];
            }
            ToolMove::Linear { x, y, z, .. } => {
                canned_init_z = None;
                let mx = 0.5 * (cur[0] + x);
                let my = 0.5 * (cur[1] + y);
                let mz = 0.5 * (cur[2] + z);
                push_tool_disk(mx, my, mz);
                push_tool_disk(x, y, z);
                cur = [x, y, z];
            }
            ToolMove::ArcCw { x, y, z, .. } | ToolMove::ArcCcw { x, y, z, .. } => {
                canned_init_z = None;
                push_tool_disk(x, y, z);
                cur = [x, y, z];
            }
            ToolMove::DrillStandard {
                x,
                y,
                z,
                retract_z,
                retract_mode,
                ..
            }
            | ToolMove::DrillPeck {
                x,
                y,
                z,
                retract_z,
                retract_mode,
                ..
            } => {
                let init_z = *canned_init_z.get_or_insert(cur[2]);
                push_tool_disk(x, y, z);
                push_tool_disk(x, y, 0.5 * (z + retract_z.min(part_max_z)));
                cur = [
                    x,
                    y,
                    match retract_mode {
                        crate::toolpath::DrillRetractMode::InitialLevel => init_z,
                        crate::toolpath::DrillRetractMode::RPlane => retract_z,
                    },
                ];
            }
        }
    }

    if sample_pts.is_empty() {
        return Ok(());
    }

    let states = shape
        .classify_points(&sample_pts, 1e-4)
        .map_err(|e| CamError::invalid_input("OcctShape::classify_points", e.to_string()))?;

    for (pt, st) in sample_pts.iter().zip(states.iter()) {
        if *st == OcctPointState::Inside {
            return Err(CamError::GougeDetected {
                x: pt[0],
                y: pt[1],
                z: pt[2],
                excess_mm: gouge_tol_mm,
                detail: format!(
                    "tool interior sample ({:.3}, {:.3}, {:.3}) classified Inside exact OCCT B-rep solid",
                    pt[0], pt[1], pt[2]
                ),
            });
        }
    }
    Ok(())
}
