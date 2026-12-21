//! Constraint sketch -> parametric CAD part -> STEP AP214 + RS-274 CAM bridge.
//!
//! A rectangular plate with one rectangular blind pocket (and optional
//! through holes drilled with the same cutter) is described by a
//! [`SketchPlateSpec`]. The pipeline:
//!
//! 1. builds a real `constraint_sketch` model (outer profile and pocket
//!    profile tied to it by distance, angle and parallel constraints), solves
//!    it with Gauss-Newton and requires convergence, a fully constrained
//!    DOF analysis and no conflicting constraints;
//! 2. extrudes the solved outer profile to a STEP AP214 solid through
//!    `live_link::studio_bridges::export_parametric_step_ap214`;
//! 3. generates a pocket + drill + outer contour toolpath with `cam`, exports
//!    RS-274 G-code, re-parses it and verifies it with the `cam` backplot;
//! 4. publishes the STEP, G-code and a manifest into an [`AssetDb`] under
//!    `cad://sketch_cam/<part>/...` with SHA-256 digests.
//!
//! Every stage fails closed with a descriptive `String` error. All outputs
//! are deterministic for a given spec.
//!
//! This module only uses public workspace APIs so it can be compiled
//! standalone through `#[path]` from the integration test until it is
//! registered in the crate.

use std::collections::BTreeMap;
use std::f64::consts::FRAC_PI_2;
use std::fmt::Write as _;

use asset_db::{AssetDb, AssetId, AssetKind, sha256_hex};
use cam::{
    BackplotConfig, BackplotReport, ContourSide, CuttingParams, DrillCycle, DrillHole, Operation,
    PocketStrategy, Polygon2D, StockSpec, ToolMove, ToolSpec, export_gcode_rs274,
    generate_toolpath, parse_gcode_rs274, simulate_and_verify_gcode,
};
use constraint_sketch::constraint::{Axis, Constraint};
use constraint_sketch::diagnose::{conflicting_constraints, residual_report};
use constraint_sketch::dof::{RANK_TOLERANCE, Status, analyse_at};
use constraint_sketch::geom::Point;
use constraint_sketch::region_props::{P2, polygon_props, region_with_holes};
use constraint_sketch::solve::{SolveOptions, solve};
use live_link::studio_bridges::{export_parametric_step_ap214, step_brep_summary};

/// Largest accepted plate edge, in millimetres.
pub const MAX_PLATE_DIM_MM: f64 = 2000.0;
/// Largest accepted plate thickness, in millimetres.
pub const MAX_PLATE_THICKNESS_MM: f64 = 200.0;
/// Largest accepted feed rate, in millimetres per minute.
pub const MAX_FEED_MM_MIN: f64 = 20_000.0;
/// Largest accepted number of drilled holes.
pub const MAX_HOLES: usize = 64;
/// Sketch residual tolerance (infinity norm), in millimetres / radians.
pub const SKETCH_RESIDUAL_TOL: f64 = 1e-9;
/// URI prefix of every published artifact.
pub const URI_PREFIX: &str = "cad://sketch_cam";

const SAFE_Z_MM: f64 = 5.0;
const DRILL_RETRACT_Z_MM: f64 = 2.0;
const SPINDLE_RPM: u32 = 12_000;
const GEOM_TOL_MM: f64 = 1e-6;
const MAX_BACKPLOT_CELLS: f64 = 1_000_000.0;

/// Rectangular blind pocket, positioned by its centre in plate coordinates
/// (plate lower-left corner at the origin, +X along the width).
#[derive(Clone, Debug, PartialEq)]
pub struct PocketSpec {
    pub center_x_mm: f64,
    pub center_y_mm: f64,
    pub width_mm: f64,
    pub height_mm: f64,
    pub depth_mm: f64,
}

/// Through hole drilled with the plate's cutter (hole diameter equals the
/// tool diameter), positioned in plate coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HoleSpec {
    pub x_mm: f64,
    pub y_mm: f64,
}

/// Parametric plate description driving the whole pipeline.
#[derive(Clone, Debug, PartialEq)]
pub struct SketchPlateSpec {
    /// `[A-Za-z0-9_-]{1,64}`; used verbatim in artifact URIs.
    pub part_name: String,
    pub width_mm: f64,
    pub height_mm: f64,
    pub thickness_mm: f64,
    pub pocket: PocketSpec,
    pub holes: Vec<HoleSpec>,
    /// Minimum material left between any feature and the plate edge or
    /// another feature.
    pub min_wall_mm: f64,
    pub tool_diameter_mm: f64,
    pub stepdown_mm: f64,
    pub feed_rate_mm_min: f64,
}

impl SketchPlateSpec {
    /// Strict, fail-closed validation of every field and of feature layout.
    pub fn validate(&self) -> Result<(), String> {
        validate_part_name(&self.part_name)?;
        let scalars = [
            ("width_mm", self.width_mm),
            ("height_mm", self.height_mm),
            ("thickness_mm", self.thickness_mm),
            ("pocket.center_x_mm", self.pocket.center_x_mm),
            ("pocket.center_y_mm", self.pocket.center_y_mm),
            ("pocket.width_mm", self.pocket.width_mm),
            ("pocket.height_mm", self.pocket.height_mm),
            ("pocket.depth_mm", self.pocket.depth_mm),
            ("min_wall_mm", self.min_wall_mm),
            ("tool_diameter_mm", self.tool_diameter_mm),
            ("stepdown_mm", self.stepdown_mm),
            ("feed_rate_mm_min", self.feed_rate_mm_min),
        ];
        for (name, value) in scalars {
            if !value.is_finite() {
                return Err(format!("{name} must be finite (got {value})"));
            }
            if value <= 0.0 {
                return Err(format!("{name} must be > 0 (got {value})"));
            }
        }
        if self.width_mm > MAX_PLATE_DIM_MM || self.height_mm > MAX_PLATE_DIM_MM {
            return Err(format!(
                "plate {}x{} mm exceeds the {MAX_PLATE_DIM_MM} mm limit",
                self.width_mm, self.height_mm
            ));
        }
        if self.thickness_mm > MAX_PLATE_THICKNESS_MM {
            return Err(format!(
                "thickness_mm {} exceeds the {MAX_PLATE_THICKNESS_MM} mm limit",
                self.thickness_mm
            ));
        }
        if self.feed_rate_mm_min > MAX_FEED_MM_MIN {
            return Err(format!(
                "feed_rate_mm_min {} exceeds {MAX_FEED_MM_MIN}",
                self.feed_rate_mm_min
            ));
        }
        if self.stepdown_mm > self.thickness_mm {
            return Err(format!(
                "stepdown_mm {} exceeds thickness_mm {}",
                self.stepdown_mm, self.thickness_mm
            ));
        }
        let p = &self.pocket;
        if p.depth_mm >= self.thickness_mm {
            return Err(format!(
                "pocket depth {} must be < plate thickness {} (blind pocket)",
                p.depth_mm, self.thickness_mm
            ));
        }
        let wall = self.min_wall_mm;
        let (px0, py0, px1, py1) = self.pocket_bounds();
        if px0 < wall || py0 < wall || px1 > self.width_mm - wall || py1 > self.height_mm - wall {
            return Err(format!(
                "pocket [{px0}..{px1}] x [{py0}..{py1}] does not fit inside the \
                 {}x{} mm plate with a {wall} mm wall margin",
                self.width_mm, self.height_mm
            ));
        }
        let pocket_min = p.width_mm.min(p.height_mm);
        if self.tool_diameter_mm >= pocket_min {
            return Err(format!(
                "tool diameter {} must be < pocket width {}",
                self.tool_diameter_mm, pocket_min
            ));
        }
        if self.holes.len() > MAX_HOLES {
            return Err(format!("at most {MAX_HOLES} holes are supported"));
        }
        let r = 0.5 * self.tool_diameter_mm;
        for (i, h) in self.holes.iter().enumerate() {
            if !h.x_mm.is_finite() || !h.y_mm.is_finite() {
                return Err(format!("hole {i} position must be finite"));
            }
            let edge = wall + r;
            if h.x_mm < edge
                || h.y_mm < edge
                || h.x_mm > self.width_mm - edge
                || h.y_mm > self.height_mm - edge
            {
                return Err(format!(
                    "hole {i} at ({}, {}) violates the {wall} mm edge wall",
                    h.x_mm, h.y_mm
                ));
            }
            let dx = (px0 - h.x_mm).max(h.x_mm - px1).max(0.0);
            let dy = (py0 - h.y_mm).max(h.y_mm - py1).max(0.0);
            if dx.hypot(dy) < edge {
                return Err(format!(
                    "hole {i} at ({}, {}) is within {wall} mm of the pocket",
                    h.x_mm, h.y_mm
                ));
            }
            for (j, o) in self.holes[..i].iter().enumerate() {
                if (h.x_mm - o.x_mm).hypot(h.y_mm - o.y_mm) < self.tool_diameter_mm + wall {
                    return Err(format!("holes {j} and {i} are closer than the wall margin"));
                }
            }
        }
        Ok(())
    }

    fn pocket_bounds(&self) -> (f64, f64, f64, f64) {
        let p = &self.pocket;
        (
            p.center_x_mm - 0.5 * p.width_mm,
            p.center_y_mm - 0.5 * p.height_mm,
            p.center_x_mm + 0.5 * p.width_mm,
            p.center_y_mm + 0.5 * p.height_mm,
        )
    }
}

fn validate_part_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 {
        return Err("part_name must be 1..=64 characters".into());
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(format!("part_name {name:?} must match [A-Za-z0-9_-]+"));
    }
    Ok(())
}

/// Solved constraint sketch with diagnostics and region properties.
#[derive(Clone, Debug, PartialEq)]
pub struct SolvedSketchReport {
    /// Solved points: outer corners 0..4 (CCW from the origin), pocket corners 4..8.
    pub points: Vec<[f64; 2]>,
    pub constraint_count: usize,
    pub unknowns: usize,
    pub equations: usize,
    pub rank: usize,
    pub dof: usize,
    /// `constraint_sketch::dof::Status::as_str()`; always `fully_constrained`.
    pub status: &'static str,
    /// Largest absolute constraint residual at the solution.
    pub max_residual: f64,
    pub width_mm: f64,
    pub height_mm: f64,
    pub pocket_min_mm: [f64; 2],
    pub pocket_width_mm: f64,
    pub pocket_height_mm: f64,
    pub outer_area_mm2: f64,
    pub outer_perimeter_mm: f64,
    pub pocket_area_mm2: f64,
    pub pocket_perimeter_mm: f64,
    /// Top-face area after the pocket opening is removed.
    pub top_face_area_mm2: f64,
}

impl SolvedSketchReport {
    fn outer(&self) -> [[f64; 2]; 4] {
        [
            self.points[0],
            self.points[1],
            self.points[2],
            self.points[3],
        ]
    }

    fn pocket(&self) -> [[f64; 2]; 4] {
        [
            self.points[4],
            self.points[5],
            self.points[6],
            self.points[7],
        ]
    }
}

/// One published AssetDb artifact.
#[derive(Clone, Debug, PartialEq)]
pub struct SketchCamArtifact {
    pub uri: String,
    pub asset_id: AssetId,
    pub kind: AssetKind,
    pub sha256: String,
    pub byte_len: usize,
}

/// End-to-end pipeline output.
#[derive(Clone, Debug, PartialEq)]
pub struct SketchCamOutput {
    pub sketch: SolvedSketchReport,
    /// Solved width, height and extruded thickness in millimetres.
    pub solved_dims_mm: [f64; 3],
    pub residual: f64,
    pub step_bytes: Vec<u8>,
    pub step_face_count: usize,
    pub gcode: String,
    /// Parsed motion blocks (rapid, feed, arc and drill-cycle moves).
    pub motion_count: usize,
    pub rapid_count: usize,
    pub feed_count: usize,
    /// XY extents `[min_x, min_y, max_x, max_y]` of all feed moves.
    pub gcode_extents_mm: [f64; 4],
    pub backplot: BackplotReport,
    pub step: SketchCamArtifact,
    pub gcode_artifact: SketchCamArtifact,
    pub manifest: SketchCamArtifact,
    pub manifest_json: String,
}

fn pt(p: [f64; 2]) -> Point {
    Point { x: p[0], y: p[1] }
}

/// Build, solve and diagnose the plate's constraint sketch.
pub fn build_and_solve_sketch(spec: &SketchPlateSpec) -> Result<SolvedSketchReport, String> {
    spec.validate()?;
    let (w, h) = (spec.width_mm, spec.height_mm);
    let (pw, ph) = (spec.pocket.width_mm, spec.pocket.height_mm);
    let (px0, py0, _, _) = spec.pocket_bounds();

    let targets: [[f64; 2]; 8] = [
        [0.0, 0.0],
        [w, 0.0],
        [w, h],
        [0.0, h],
        [px0, py0],
        [px0 + pw, py0],
        [px0 + pw, py0 + ph],
        [px0, py0 + ph],
    ];
    // Deterministic perturbed start so the solver performs real iterations.
    let jitter = (0.02 * w.min(h)).min(0.5);
    let mut points: Vec<Point> = targets
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let s = [1.0, -0.6, 0.8, -0.4][i % 4] * jitter;
            pt([t[0] + s, t[1] - 0.5 * s])
        })
        .collect();

    let constraints = vec![
        // Outer profile: anchored at the origin, horizontal base, rectangle.
        Constraint::Fix {
            point: 0,
            axis: Axis::X,
            value: 0.0,
        },
        Constraint::Fix {
            point: 0,
            axis: Axis::Y,
            value: 0.0,
        },
        Constraint::Fix {
            point: 1,
            axis: Axis::Y,
            value: 0.0,
        },
        Constraint::Distance {
            a: 0,
            b: 1,
            distance: w,
        },
        Constraint::Angle {
            a: 0,
            b: 1,
            c: 1,
            d: 2,
            angle: FRAC_PI_2,
        },
        Constraint::Distance {
            a: 1,
            b: 2,
            distance: h,
        },
        Constraint::Angle {
            a: 1,
            b: 2,
            c: 2,
            d: 3,
            angle: FRAC_PI_2,
        },
        Constraint::Distance {
            a: 2,
            b: 3,
            distance: w,
        },
        // Pocket: located from the outer origin by polar dimension.
        Constraint::Distance {
            a: 0,
            b: 4,
            distance: px0.hypot(py0),
        },
        Constraint::Angle {
            a: 0,
            b: 1,
            c: 0,
            d: 4,
            angle: py0.atan2(px0),
        },
        Constraint::Distance {
            a: 4,
            b: 5,
            distance: pw,
        },
        Constraint::Parallel {
            a: 0,
            b: 1,
            c: 4,
            d: 5,
        },
        Constraint::Distance {
            a: 5,
            b: 6,
            distance: ph,
        },
        Constraint::Angle {
            a: 4,
            b: 5,
            c: 5,
            d: 6,
            angle: FRAC_PI_2,
        },
        Constraint::Distance {
            a: 6,
            b: 7,
            distance: pw,
        },
        Constraint::Angle {
            a: 5,
            b: 6,
            c: 6,
            d: 7,
            angle: FRAC_PI_2,
        },
    ];

    solve(
        &mut points,
        &constraints,
        SolveOptions {
            max_iterations: 64,
            residual_tolerance: SKETCH_RESIDUAL_TOL,
            rank_tolerance: RANK_TOLERANCE,
        },
    )
    .map_err(|e| format!("sketch solve failed: {e:?}"))?;

    let analysis = analyse_at(&points, &constraints)
        .map_err(|e| format!("sketch DOF analysis failed: {e:?}"))?;
    if analysis.status != Status::FullyConstrained || analysis.dof != 0 {
        return Err(format!(
            "sketch must be fully constrained: status {} dof {} redundant {:?}",
            analysis.status.as_str(),
            analysis.dof,
            analysis.redundant
        ));
    }
    let conflicts = conflicting_constraints(&points, &constraints, SKETCH_RESIDUAL_TOL)
        .map_err(|e| format!("sketch diagnostics failed: {e}"))?;
    if !conflicts.is_empty() {
        return Err(format!("sketch has conflicting constraints {conflicts:?}"));
    }
    let report = residual_report(&points, &constraints)
        .map_err(|e| format!("sketch residual report failed: {e}"))?;
    let max_residual = report.iter().fold(0.0_f64, |m, r| m.max(r.max_abs));
    if !max_residual.is_finite() || max_residual > SKETCH_RESIDUAL_TOL {
        return Err(format!("sketch residual {max_residual:e} above tolerance"));
    }

    let solved: Vec<[f64; 2]> = points.iter().map(|p| [p.x, p.y]).collect();
    let dist =
        |a: usize, b: usize| (solved[b][0] - solved[a][0]).hypot(solved[b][1] - solved[a][1]);
    let width_mm = dist(0, 1);
    let height_mm = dist(1, 2);
    let pocket_width_mm = dist(4, 5);
    let pocket_height_mm = dist(5, 6);
    for (i, (s, t)) in solved.iter().zip(&targets).enumerate() {
        if (s[0] - t[0]).abs() > GEOM_TOL_MM || (s[1] - t[1]).abs() > GEOM_TOL_MM {
            return Err(format!(
                "solved point {i} ({}, {}) left the design intent ({}, {})",
                s[0], s[1], t[0], t[1]
            ));
        }
    }

    let to_p2 = |range: std::ops::Range<usize>| -> Vec<P2> {
        solved[range].iter().map(|p| P2::new(p[0], p[1])).collect()
    };
    let outer = to_p2(0..4);
    let pocket = to_p2(4..8);
    let outer_props = polygon_props(&outer).map_err(|e| format!("outer region: {e}"))?;
    let pocket_props = polygon_props(&pocket).map_err(|e| format!("pocket region: {e}"))?;
    let top_face = region_with_holes(&outer, std::slice::from_ref(&pocket))
        .map_err(|e| format!("top face region: {e}"))?;

    Ok(SolvedSketchReport {
        pocket_min_mm: solved[4],
        points: solved,
        constraint_count: constraints.len(),
        unknowns: analysis.unknowns,
        equations: analysis.equations,
        rank: analysis.rank,
        dof: analysis.dof,
        status: analysis.status.as_str(),
        max_residual,
        width_mm,
        height_mm,
        pocket_width_mm,
        pocket_height_mm,
        outer_area_mm2: outer_props.area,
        outer_perimeter_mm: outer_props.perimeter,
        pocket_area_mm2: pocket_props.area,
        pocket_perimeter_mm: pocket_props.perimeter,
        top_face_area_mm2: top_face.area,
    })
}

struct CamResult {
    gcode: String,
    motion_count: usize,
    rapid_count: usize,
    feed_count: usize,
    extents: [f64; 4],
    backplot: BackplotReport,
}

fn cam_err(stage: &'static str) -> impl Fn(cam::CamError) -> String {
    move |e| format!("CAM {stage}: {e}")
}

fn generate_cam(spec: &SketchPlateSpec, sketch: &SolvedSketchReport) -> Result<CamResult, String> {
    let d = spec.tool_diameter_mm;
    let r = 0.5 * d;
    let t = spec.thickness_mm;
    let (w, h) = (sketch.width_mm, sketch.height_mm);
    let margin = 2.0 * d + 2.0;
    let stock = StockSpec::new(-margin, w + margin, -margin, h + margin, 0.0, -t)
        .map_err(cam_err("stock"))?;
    let tool = ToolSpec::new(1, d, t + 5.0).map_err(cam_err("tool"))?;
    let params = CuttingParams {
        stepover_mm: 0.4 * d,
        stepdown_mm: spec.stepdown_mm,
        safe_z_mm: SAFE_Z_MM,
        feed_xy_mm_min: spec.feed_rate_mm_min,
        feed_z_mm_min: spec.feed_rate_mm_min / 3.0,
        spindle_rpm: SPINDLE_RPM,
        lead_in_radius_mm: 0.0,
    };
    let outer = Polygon2D::new(sketch.outer().to_vec()).map_err(cam_err("outer profile"))?;
    let pocket = Polygon2D::new(sketch.pocket().to_vec()).map_err(cam_err("pocket profile"))?;
    let mut ops = vec![Operation::Pocket2D {
        boundary: pocket,
        islands: Vec::new(),
        strategy: PocketStrategy::OffsetContour,
        z_top: 0.0,
        z_bottom: -spec.pocket.depth_mm,
    }];
    if !spec.holes.is_empty() {
        ops.push(Operation::Drill {
            holes: spec
                .holes
                .iter()
                .map(|h| DrillHole::with_diameter(h.x_mm, h.y_mm, d))
                .collect(),
            cycle: DrillCycle::Peck {
                peck_depth_mm: spec.stepdown_mm,
            },
            z_top: 0.0,
            z_bottom: -t,
            retract_z: DRILL_RETRACT_Z_MM,
        });
    }
    ops.push(Operation::Contour2D {
        profile: outer,
        side: ContourSide::Outer,
        z_top: 0.0,
        z_bottom: -t,
    });

    let toolpath = generate_toolpath(&stock, &tool, &params, &ops).map_err(cam_err("toolpath"))?;
    let gcode = export_gcode_rs274(&toolpath).map_err(cam_err("G-code export"))?;
    let parsed = parse_gcode_rs274(&gcode).map_err(cam_err("G-code parse"))?;
    if !parsed.metric_mm || !parsed.absolute_mode || !parsed.has_program_end {
        return Err("G-code must be metric, absolute and terminated".into());
    }
    if parsed.spindle_rpm != Some(SPINDLE_RPM) {
        return Err(format!("unexpected spindle speed {:?}", parsed.spindle_rpm));
    }

    let (mut rapid_count, mut feed_count, mut drill_count) = (0usize, 0usize, 0usize);
    let mut ext = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    let mut grow = |x: f64, y: f64| {
        ext[0] = ext[0].min(x);
        ext[1] = ext[1].min(y);
        ext[2] = ext[2].max(x);
        ext[3] = ext[3].max(y);
    };
    for m in &parsed.moves {
        match *m {
            ToolMove::Rapid { z, .. } => {
                if z < 0.0 {
                    return Err(format!("rapid move below stock top at Z {z}"));
                }
                rapid_count += 1;
            }
            ToolMove::Linear { x, y, z, .. }
            | ToolMove::ArcCw { x, y, z, .. }
            | ToolMove::ArcCcw { x, y, z, .. } => {
                if z < -t - GEOM_TOL_MM {
                    return Err(format!("feed move below part bottom at Z {z}"));
                }
                feed_count += 1;
                grow(x, y);
            }
            ToolMove::DrillStandard { x, y, .. } | ToolMove::DrillPeck { x, y, .. } => {
                drill_count += 1;
                grow(x, y);
            }
            _ => {}
        }
    }
    if rapid_count == 0 || feed_count == 0 {
        return Err("G-code has no rapid or feed motion blocks".into());
    }
    if drill_count != spec.holes.len() {
        return Err(format!(
            "expected {} drill cycles, found {drill_count}",
            spec.holes.len()
        ));
    }
    let expected = [-r, -r, w + r, h + r];
    if ext
        .iter()
        .zip(expected)
        .any(|(a, b)| (a - b).abs() > GEOM_TOL_MM)
    {
        return Err(format!(
            "G-code extents {ext:?} do not match the offset outer profile {expected:?}"
        ));
    }

    let area = (stock.max_x - stock.min_x) * (stock.max_y - stock.min_y);
    let cell_mm = (area / MAX_BACKPLOT_CELLS).sqrt().max(0.25);
    let backplot = simulate_and_verify_gcode(
        &gcode,
        &stock,
        &tool,
        &ops,
        &BackplotConfig {
            cell_mm,
            gouge_tol_mm: 0.05,
        },
    )
    .map_err(cam_err("backplot"))?;
    if backplot.gouge_count != 0 || backplot.rapid_crash_count != 0 {
        return Err(format!(
            "backplot reported {} gouges and {} rapid crashes",
            backplot.gouge_count, backplot.rapid_crash_count
        ));
    }
    if (backplot.max_cut_depth_mm - t).abs() > 0.05 || backplot.removed_volume_mm3 <= 0.0 {
        return Err(format!(
            "backplot depth {} / volume {} inconsistent with a {t} mm plate",
            backplot.max_cut_depth_mm, backplot.removed_volume_mm3
        ));
    }

    Ok(CamResult {
        motion_count: rapid_count + feed_count + drill_count,
        gcode,
        rapid_count,
        feed_count,
        extents: ext,
        backplot,
    })
}

fn verify_step(step: &str, part: &str, dims_m: [f32; 3]) -> Result<usize, String> {
    if !step.starts_with("ISO-10303-21;") || !step.trim_end().ends_with("END-ISO-10303-21;") {
        return Err("STEP output is not an ISO-10303-21 exchange file".into());
    }
    if !step.contains("AUTOMOTIVE_DESIGN") {
        return Err("STEP output is not AP214 (AUTOMOTIVE_DESIGN schema missing)".into());
    }
    if !step.contains(&format!("FILE_NAME('{part}.stp'")) {
        return Err("STEP FILE_NAME does not carry the part name".into());
    }
    let dims = format!(
        "PARAMETRIC_DIMS_M=({:.6},{:.6},{:.6})",
        dims_m[0], dims_m[1], dims_m[2]
    );
    if !step.contains(&dims) {
        return Err(format!("STEP is missing the solved dimensions {dims}"));
    }
    let summary = step_brep_summary(step);
    if summary.face_count != 6 || summary.vertex_count != 8 {
        return Err(format!(
            "STEP solid has {} faces / {} vertices, expected 6 / 8",
            summary.face_count, summary.vertex_count
        ));
    }
    Ok(summary.face_count)
}

fn f6(v: f64) -> String {
    format!("{v:.6}")
}

#[allow(clippy::too_many_arguments)]
fn manifest_json(
    spec: &SketchPlateSpec,
    sketch: &SolvedSketchReport,
    step_uri: &str,
    step_sha: &str,
    gcode_uri: &str,
    gcode_sha: &str,
    cam: &CamResult,
) -> String {
    let mut s = String::with_capacity(2048);
    s.push_str("{\n");
    s.push_str("  \"schema\": \"forge.cad.sketch_cam.v1\",\n");
    let _ = writeln!(s, "  \"part\": \"{}\",", spec.part_name);
    let _ = writeln!(
        s,
        "  \"solved_dims_mm\": [{}, {}, {}],",
        f6(sketch.width_mm),
        f6(sketch.height_mm),
        f6(spec.thickness_mm)
    );
    let _ = writeln!(
        s,
        "  \"pocket\": {{\"min_mm\": [{}, {}], \"size_mm\": [{}, {}], \"depth_mm\": {}}},",
        f6(sketch.pocket_min_mm[0]),
        f6(sketch.pocket_min_mm[1]),
        f6(sketch.pocket_width_mm),
        f6(sketch.pocket_height_mm),
        f6(spec.pocket.depth_mm)
    );
    let holes: Vec<String> = spec
        .holes
        .iter()
        .map(|h| format!("[{}, {}]", f6(h.x_mm), f6(h.y_mm)))
        .collect();
    let _ = writeln!(s, "  \"holes_mm\": [{}],", holes.join(", "));
    let _ = writeln!(
        s,
        "  \"sketch\": {{\"status\": \"{}\", \"constraints\": {}, \"dof\": {}, \"rank\": {}, \"max_residual\": {:e}, \"outer_area_mm2\": {}, \"outer_perimeter_mm\": {}, \"top_face_area_mm2\": {}}},",
        sketch.status,
        sketch.constraint_count,
        sketch.dof,
        sketch.rank,
        sketch.max_residual,
        f6(sketch.outer_area_mm2),
        f6(sketch.outer_perimeter_mm),
        f6(sketch.top_face_area_mm2)
    );
    let _ = writeln!(
        s,
        "  \"tool\": {{\"diameter_mm\": {}, \"stepdown_mm\": {}, \"feed_mm_min\": {}}},",
        f6(spec.tool_diameter_mm),
        f6(spec.stepdown_mm),
        f6(spec.feed_rate_mm_min)
    );
    let _ = writeln!(
        s,
        "  \"cam\": {{\"motion_blocks\": {}, \"rapid\": {}, \"feed\": {}, \"extents_mm\": [{}, {}, {}, {}], \"removed_volume_mm3\": {}}},",
        cam.motion_count,
        cam.rapid_count,
        cam.feed_count,
        f6(cam.extents[0]),
        f6(cam.extents[1]),
        f6(cam.extents[2]),
        f6(cam.extents[3]),
        format_args!("{:.3}", cam.backplot.removed_volume_mm3)
    );
    let _ = writeln!(
        s,
        "  \"artifacts\": [{{\"uri\": \"{step_uri}\", \"sha256\": \"{step_sha}\"}}, {{\"uri\": \"{gcode_uri}\", \"sha256\": \"{gcode_sha}\"}}]"
    );
    s.push_str("}\n");
    s
}

fn publish(
    db: &mut AssetDb,
    uri: String,
    kind: AssetKind,
    format: &str,
    part: &str,
    bytes: Vec<u8>,
) -> SketchCamArtifact {
    let sha256 = sha256_hex(&bytes);
    let byte_len = bytes.len();
    let metadata = BTreeMap::from([
        ("format".to_string(), format.to_string()),
        ("part".to_string(), part.to_string()),
        ("sha256".to_string(), sha256.clone()),
        ("source".to_string(), "constraint_sketch".to_string()),
    ]);
    let asset_id = db.upsert(uri.clone(), kind, bytes, metadata);
    SketchCamArtifact {
        uri,
        asset_id,
        kind,
        sha256,
        byte_len,
    }
}

fn verify_published(db: &AssetDb, art: &SketchCamArtifact) -> Result<(), String> {
    let rec = db
        .get_by_uri(&art.uri)
        .ok_or_else(|| format!("{} missing after publish", art.uri))?;
    if rec.id != art.asset_id || sha256_hex(&rec.payload) != art.sha256 {
        return Err(format!("{} payload does not match its digest", art.uri));
    }
    Ok(())
}

/// Run the full sketch -> STEP -> CAM -> AssetDb pipeline.
pub fn run_sketch_to_cam_pipeline(
    spec: &SketchPlateSpec,
    db: &mut AssetDb,
) -> Result<SketchCamOutput, String> {
    let sketch = build_and_solve_sketch(spec)?;
    let solved_dims_mm = [sketch.width_mm, sketch.height_mm, spec.thickness_mm];

    let dims_m = solved_dims_mm.map(|v| (v / 1000.0) as f32);
    let step = export_parametric_step_ap214(&spec.part_name, dims_m, 0.0)
        .map_err(|e| format!("STEP export failed: {e}"))?;
    let step_face_count = verify_step(&step, &spec.part_name, dims_m)?;

    let cam = generate_cam(spec, &sketch)?;

    let base = format!("{URI_PREFIX}/{}", spec.part_name);
    let step_bytes = step.into_bytes();
    let step_art = publish(
        db,
        format!("{base}/step"),
        AssetKind::BrepPart,
        "step-ap214",
        &spec.part_name,
        step_bytes.clone(),
    );
    let gcode_art = publish(
        db,
        format!("{base}/gcode"),
        AssetKind::Generic,
        "gcode-rs274",
        &spec.part_name,
        cam.gcode.clone().into_bytes(),
    );
    let manifest_json = manifest_json(
        spec,
        &sketch,
        &step_art.uri,
        &step_art.sha256,
        &gcode_art.uri,
        &gcode_art.sha256,
        &cam,
    );
    let manifest = publish(
        db,
        format!("{base}/manifest.json"),
        AssetKind::Generic,
        "json",
        &spec.part_name,
        manifest_json.clone().into_bytes(),
    );
    for (dependent, depends_on) in [
        (gcode_art.asset_id, step_art.asset_id),
        (manifest.asset_id, step_art.asset_id),
        (manifest.asset_id, gcode_art.asset_id),
    ] {
        db.add_dependency(dependent, depends_on)
            .map_err(|e| format!("AssetDb dependency failed: {e}"))?;
    }
    for art in [&step_art, &gcode_art, &manifest] {
        verify_published(db, art)?;
    }

    Ok(SketchCamOutput {
        residual: sketch.max_residual,
        sketch,
        solved_dims_mm,
        step_bytes,
        step_face_count,
        gcode: cam.gcode,
        motion_count: cam.motion_count,
        rapid_count: cam.rapid_count,
        feed_count: cam.feed_count,
        gcode_extents_mm: cam.extents,
        backplot: cam.backplot,
        step: step_art,
        gcode_artifact: gcode_art,
        manifest,
        manifest_json,
    })
}
