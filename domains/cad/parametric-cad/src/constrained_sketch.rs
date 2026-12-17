//! Geometric-constraint sketches solved by the `constraint-sketch` crate (Node 2.9).
//!
//! A [`ConstrainedSketchSpec`] is a closed polygon loop plus construction points, driven by
//! geometric constraints (`Fix`, `Coincident`, `Horizontal`, `Vertical`, `Parallel`,
//! `Perpendicular`) and dimensional `Distance` constraints, some of which may be named
//! driving dimensions. The sketch is lowered onto `constraint_sketch` equations, checked for
//! degrees of freedom with `constraint_sketch::dof`, solved with its Gauss-Newton solver, and
//! emitted as the same [`SolvedSketch`] the existing `Extrude`, `Revolve` and `ExtrudeCut`
//! features consume. Under-constrained and over-constrained sketches are rejected with
//! explicit DOF diagnostics; nothing is silently accepted.
//!
//! Lowering: `Horizontal`/`Vertical` become `Parallel` against fixed datum axes, and
//! `Perpendicular` becomes a signed `Angle` of +/-90 degrees whose sign is taken from the
//! stored starting geometry. The three datum points are fixed first, so any redundancy is
//! reported against the user's constraints, never the datums.

use std::collections::{BTreeMap, BTreeSet};

use brep_kernel::brep::SketchPlaneFrame;
use brep_kernel::config::BrepConfig;
use constraint_sketch::constraint::{Axis, Constraint};
use constraint_sketch::dof::analyse_at;
use constraint_sketch::geom::Point;
use constraint_sketch::solve::{SolveError, SolveOptions, solve};

pub use constraint_sketch::dof::Status as ConstraintStatus;

use crate::features::{SolvedSketch, validate_solved_ccw_polygon};
use crate::model::{SketchPlane, SketchPoint, SketchSegment, validate_identifier};
use crate::settings::{ParametricConfig, ParametricError};

/// Number of hidden datum points (origin, +X, +Y) appended after the user's points.
const DATUM_POINTS: usize = 3;
/// Scalar equations used to pin the datum points.
const DATUM_EQUATIONS: usize = 2 * DATUM_POINTS;

/// A geometric or dimensional constraint between sketch points or loop segments.
///
/// Point fields name [`SketchPoint::id`]s and segment fields name [`SketchSegment::id`]s.
#[derive(Debug, Clone, PartialEq)]
pub enum GeometricConstraint {
    /// Pins a point to absolute sketch coordinates (two equations).
    Fix { point: u32, x: f64, y: f64 },
    /// Makes two points coincide (two equations).
    Coincident { p1: u32, p2: u32 },
    /// Makes a segment parallel to the sketch U axis (one equation).
    Horizontal { segment: u32 },
    /// Makes a segment parallel to the sketch V axis (one equation).
    Vertical { segment: u32 },
    /// Makes two segments parallel (one equation).
    Parallel { segment_a: u32, segment_b: u32 },
    /// Makes two segments perpendicular (one equation).
    Perpendicular { segment_a: u32, segment_b: u32 },
    /// Euclidean distance between two points (one equation). A named distance is a driving
    /// dimension editable through `Command::EditDimension`.
    Distance {
        p1: u32,
        p2: u32,
        value_mm: f64,
        dim_name: Option<String>,
    },
}

impl GeometricConstraint {
    /// Number of scalar equations this constraint contributes.
    pub fn equation_count(&self) -> usize {
        match self {
            Self::Fix { .. } | Self::Coincident { .. } => 2,
            Self::Horizontal { .. }
            | Self::Vertical { .. }
            | Self::Parallel { .. }
            | Self::Perpendicular { .. }
            | Self::Distance { .. } => 1,
        }
    }

    /// Validates numeric fields and identifiers that do not depend on the owning sketch.
    pub fn validate_values(&self, config: &ParametricConfig) -> Result<(), ParametricError> {
        match self {
            Self::Fix { x, y, .. } => {
                let _ = config.validate_coord(*x, "constrained_sketch.fix.x")?;
                let _ = config.validate_coord(*y, "constrained_sketch.fix.y")?;
            }
            Self::Coincident { p1, p2 } => {
                if p1 == p2 {
                    return Err(ParametricError::invalid_input(
                        "constrained_sketch.constraint",
                        format!("Coincident requires p1 != p2 (got {p1})"),
                    ));
                }
            }
            Self::Distance {
                p1,
                p2,
                value_mm,
                dim_name,
            } => {
                if p1 == p2 {
                    return Err(ParametricError::invalid_input(
                        "constrained_sketch.constraint",
                        format!("Distance requires p1 != p2 (got {p1})"),
                    ));
                }
                let _ = config.validate_dim(*value_mm, "constrained_sketch.distance")?;
                if let Some(name) = dim_name {
                    validate_identifier(name, "constrained_sketch.dimension.name")?;
                }
            }
            Self::Parallel {
                segment_a,
                segment_b,
            }
            | Self::Perpendicular {
                segment_a,
                segment_b,
            } => {
                if segment_a == segment_b {
                    return Err(ParametricError::invalid_input(
                        "constrained_sketch.constraint",
                        format!("segment pair constraint requires two segments (got {segment_a})"),
                    ));
                }
            }
            Self::Horizontal { .. } | Self::Vertical { .. } => {}
        }
        Ok(())
    }
}

/// A closed polygon loop (`segments` in loop order) plus optional construction points
/// (points not referenced by any segment), driven by [`GeometricConstraint`]s. Point
/// coordinates are the starting guess for the solver.
#[derive(Debug, Clone, PartialEq)]
pub struct ConstrainedSketchSpec {
    pub plane: SketchPlane,
    pub points: Vec<SketchPoint>,
    pub segments: Vec<SketchSegment>,
    pub constraints: Vec<GeometricConstraint>,
}

impl ConstrainedSketchSpec {
    /// Value of the named driving dimension, if present.
    pub fn dimension(&self, dim_name: &str) -> Option<f64> {
        self.constraints.iter().find_map(|c| match c {
            GeometricConstraint::Distance {
                value_mm,
                dim_name: Some(name),
                ..
            } if name == dim_name => Some(*value_mm),
            _ => None,
        })
    }

    /// Mutable slot of the named driving dimension, if present.
    pub fn dimension_mut(&mut self, dim_name: &str) -> Option<&mut f64> {
        self.constraints.iter_mut().find_map(|c| match c {
            GeometricConstraint::Distance {
                value_mm,
                dim_name: Some(name),
                ..
            } if name == dim_name => Some(value_mm),
            _ => None,
        })
    }
}

/// Degrees-of-freedom diagnostics for a constrained sketch, in user terms (datums excluded).
#[derive(Debug, Clone, PartialEq)]
pub struct ConstraintDiagnostics {
    pub status: ConstraintStatus,
    /// Twice the number of user points.
    pub unknowns: usize,
    /// Scalar equations contributed by the user's constraints.
    pub equations: usize,
    /// Numerical rank of the user's equations (given the fixed datums).
    pub rank: usize,
    /// Remaining degrees of freedom (`unknowns - rank`).
    pub dof: usize,
    /// Ascending indices into `ConstrainedSketchSpec::constraints` that are redundant or
    /// conflicting with earlier constraints.
    pub redundant_constraints: Vec<usize>,
    /// Largest absolute residual at the analysed coordinates.
    pub residual_inf: f64,
}

/// Structural validation: ids, closed simple loop order, references and value bands.
pub fn validate_constrained_sketch_spec(
    spec: &ConstrainedSketchSpec,
    config: &ParametricConfig,
) -> Result<(), ParametricError> {
    let total_entities = spec
        .points
        .len()
        .saturating_add(spec.segments.len())
        .saturating_add(spec.constraints.len());
    if total_entities > config.max_sketch_entities {
        return Err(ParametricError::resource_limit(format!(
            "constrained sketch entity count {total_entities} exceeds max_sketch_entities={}",
            config.max_sketch_entities
        )));
    }
    if spec.points.len() < 3 {
        return Err(ParametricError::invalid_input(
            "constrained_sketch.points",
            format!("sketch requires >= 3 points, got {}", spec.points.len()),
        ));
    }
    if spec.segments.len() < 3 {
        return Err(ParametricError::invalid_input(
            "constrained_sketch.segments",
            format!("sketch requires >= 3 segments, got {}", spec.segments.len()),
        ));
    }

    let mut points = BTreeMap::new();
    for pt in &spec.points {
        let x = config.validate_coord(pt.x, "constrained_sketch.point.x")?;
        let y = config.validate_coord(pt.y, "constrained_sketch.point.y")?;
        if points.insert(pt.id, [x, y]).is_some() {
            return Err(ParametricError::duplicate_id(
                "constrained sketch point",
                pt.id.to_string(),
            ));
        }
    }

    let mut segment_ids = BTreeSet::new();
    for seg in &spec.segments {
        if !segment_ids.insert(seg.id) {
            return Err(ParametricError::duplicate_id(
                "constrained sketch segment",
                seg.id.to_string(),
            ));
        }
        let (Some(a), Some(b)) = (points.get(&seg.start), points.get(&seg.end)) else {
            return Err(ParametricError::invalid_input(
                "constrained_sketch.segment",
                format!("segment {} references unknown point", seg.id),
            ));
        };
        if seg.start == seg.end || (a[0] - b[0]).hypot(a[1] - b[1]) <= 1e-9 {
            return Err(ParametricError::invalid_input(
                "constrained_sketch.segment",
                format!("segment {} has a degenerate starting geometry", seg.id),
            ));
        }
    }

    let mut loop_points = BTreeSet::new();
    let n_seg = spec.segments.len();
    for i in 0..n_seg {
        let cur = spec.segments[i];
        let next = spec.segments[(i + 1) % n_seg];
        if cur.end != next.start {
            return Err(ParametricError::invalid_input(
                "constrained_sketch.segments",
                format!(
                    "open or disordered sketch loop between segment {} (end={}) and {} (start={})",
                    cur.id, cur.end, next.id, next.start
                ),
            ));
        }
        if !loop_points.insert(cur.start) {
            return Err(ParametricError::invalid_input(
                "constrained_sketch.segments",
                format!("figure-8 or repeated vertex {} in sketch loop", cur.start),
            ));
        }
    }

    let mut dim_names = BTreeSet::new();
    for c in &spec.constraints {
        c.validate_values(config)?;
        let check_point = |id: &u32| {
            if points.contains_key(id) {
                Ok(())
            } else {
                Err(ParametricError::invalid_input(
                    "constrained_sketch.constraint",
                    format!("constraint references unknown point {id}"),
                ))
            }
        };
        let check_segment = |id: &u32| {
            if segment_ids.contains(id) {
                Ok(())
            } else {
                Err(ParametricError::invalid_input(
                    "constrained_sketch.constraint",
                    format!("constraint references unknown segment {id}"),
                ))
            }
        };
        match c {
            GeometricConstraint::Fix { point, .. } => check_point(point)?,
            GeometricConstraint::Coincident { p1, p2 } => {
                check_point(p1)?;
                check_point(p2)?;
            }
            GeometricConstraint::Distance {
                p1, p2, dim_name, ..
            } => {
                check_point(p1)?;
                check_point(p2)?;
                if let Some(name) = dim_name
                    && !dim_names.insert(name.clone())
                {
                    return Err(ParametricError::duplicate_id("dimension", name.clone()));
                }
            }
            GeometricConstraint::Horizontal { segment }
            | GeometricConstraint::Vertical { segment } => check_segment(segment)?,
            GeometricConstraint::Parallel {
                segment_a,
                segment_b,
            }
            | GeometricConstraint::Perpendicular {
                segment_a,
                segment_b,
            } => {
                check_segment(segment_a)?;
                check_segment(segment_b)?;
            }
        }
    }
    Ok(())
}

struct Lowered {
    points: Vec<Point>,
    constraints: Vec<Constraint>,
    /// User constraint index per lowered constraint (`None` for datum pins).
    owners: Vec<Option<usize>>,
    /// User point id -> solver point index.
    index: BTreeMap<u32, usize>,
}

fn lower(spec: &ConstrainedSketchSpec) -> Result<Lowered, ParametricError> {
    let n = spec.points.len();
    let mut index = BTreeMap::new();
    let mut points = Vec::with_capacity(n + DATUM_POINTS);
    for (i, pt) in spec.points.iter().enumerate() {
        index.insert(pt.id, i);
        points.push(Point { x: pt.x, y: pt.y });
    }
    let (origin, x_datum, y_datum) = (n, n + 1, n + 2);
    let datums = [(origin, 0.0, 0.0), (x_datum, 1.0, 0.0), (y_datum, 0.0, 1.0)];
    let mut constraints = Vec::with_capacity(spec.constraints.len() + DATUM_EQUATIONS);
    let mut owners = Vec::with_capacity(constraints.capacity());
    for (point, x, y) in datums {
        points.push(Point { x, y });
        for (axis, value) in [(Axis::X, x), (Axis::Y, y)] {
            constraints.push(Constraint::Fix { point, axis, value });
            owners.push(None);
        }
    }

    let segments: BTreeMap<u32, (usize, usize)> = spec
        .segments
        .iter()
        .map(|s| (s.id, (index[&s.start], index[&s.end])))
        .collect();
    let point = |id: &u32| {
        index.get(id).copied().ok_or_else(|| {
            ParametricError::invalid_input(
                "constrained_sketch.constraint",
                format!("constraint references unknown point {id}"),
            )
        })
    };
    let segment = |id: &u32| {
        segments.get(id).copied().ok_or_else(|| {
            ParametricError::invalid_input(
                "constrained_sketch.constraint",
                format!("constraint references unknown segment {id}"),
            )
        })
    };

    for (owner, c) in spec.constraints.iter().enumerate() {
        let mut push = |lowered: Constraint| {
            constraints.push(lowered);
            owners.push(Some(owner));
        };
        match c {
            GeometricConstraint::Fix { point: p, x, y } => {
                let p = point(p)?;
                push(Constraint::Fix {
                    point: p,
                    axis: Axis::X,
                    value: *x,
                });
                push(Constraint::Fix {
                    point: p,
                    axis: Axis::Y,
                    value: *y,
                });
            }
            GeometricConstraint::Coincident { p1, p2 } => push(Constraint::Coincident {
                a: point(p1)?,
                b: point(p2)?,
            }),
            GeometricConstraint::Horizontal { segment: s } => {
                let (a, b) = segment(s)?;
                push(Constraint::Parallel {
                    a,
                    b,
                    c: origin,
                    d: x_datum,
                });
            }
            GeometricConstraint::Vertical { segment: s } => {
                let (a, b) = segment(s)?;
                push(Constraint::Parallel {
                    a,
                    b,
                    c: origin,
                    d: y_datum,
                });
            }
            GeometricConstraint::Parallel {
                segment_a,
                segment_b,
            } => {
                let (a, b) = segment(segment_a)?;
                let (c, d) = segment(segment_b)?;
                push(Constraint::Parallel { a, b, c, d });
            }
            GeometricConstraint::Perpendicular {
                segment_a,
                segment_b,
            } => {
                let (a, b) = segment(segment_a)?;
                let (c, d) = segment(segment_b)?;
                let u = [points[b].x - points[a].x, points[b].y - points[a].y];
                let v = [points[d].x - points[c].x, points[d].y - points[c].y];
                let cross = u[0] * v[1] - u[1] * v[0];
                let scale = u[0].hypot(u[1]) * v[0].hypot(v[1]);
                if !cross.is_finite() || cross.abs() <= 1e-9 * scale {
                    return Err(ParametricError::sketch_solve_failed(format!(
                        "constraint {owner}: Perpendicular segments {segment_a} and {segment_b} \
                         are parallel in the starting geometry, so the turn direction is ambiguous"
                    )));
                }
                push(Constraint::Angle {
                    a,
                    b,
                    c,
                    d,
                    angle: std::f64::consts::FRAC_PI_2.copysign(cross),
                });
            }
            GeometricConstraint::Distance {
                p1, p2, value_mm, ..
            } => push(Constraint::Distance {
                a: point(p1)?,
                b: point(p2)?,
                distance: *value_mm,
            }),
        }
    }
    Ok(Lowered {
        points,
        constraints,
        owners,
        index,
    })
}

fn diagnostics_at(
    lowered: &Lowered,
    points: &[Point],
) -> Result<ConstraintDiagnostics, ParametricError> {
    let analysis = analyse_at(points, &lowered.constraints).map_err(|_| {
        ParametricError::sketch_solve_failed(
            "constraint analysis rejected the sketch geometry (degenerate or non-finite)",
        )
    })?;
    let mut redundant_constraints: Vec<usize> = analysis
        .redundant
        .iter()
        .filter_map(|&i| lowered.owners[i])
        .collect();
    redundant_constraints.dedup();
    let unknowns = analysis.unknowns - 2 * DATUM_POINTS;
    Ok(ConstraintDiagnostics {
        status: analysis.status,
        unknowns,
        equations: analysis.equations - DATUM_EQUATIONS,
        rank: analysis.rank.saturating_sub(DATUM_EQUATIONS),
        dof: analysis.dof,
        redundant_constraints,
        residual_inf: analysis.residual_inf,
    })
}

/// DOF diagnostics at the stored starting geometry (generic configuration).
pub fn analyse_constrained_sketch(
    spec: &ConstrainedSketchSpec,
    config: &ParametricConfig,
) -> Result<ConstraintDiagnostics, ParametricError> {
    validate_constrained_sketch_spec(spec, config)?;
    let lowered = lower(spec)?;
    diagnostics_at(&lowered, &lowered.points)
}

fn reject_unless_fully_constrained(
    diag: &ConstraintDiagnostics,
    stage: &str,
) -> Result<(), ParametricError> {
    match diag.status {
        ConstraintStatus::FullyConstrained => Ok(()),
        ConstraintStatus::Overconstrained => Err(ParametricError::sketch_solve_failed(format!(
            "over-constrained sketch ({stage}): redundant or conflicting constraints {:?}; \
             unknowns={} equations={} rank={} dof={}",
            diag.redundant_constraints, diag.unknowns, diag.equations, diag.rank, diag.dof
        ))),
        ConstraintStatus::Underconstrained => Err(ParametricError::sketch_solve_failed(format!(
            "under-constrained sketch ({stage}): dof={} remaining; unknowns={} equations={} rank={}",
            diag.dof, diag.unknowns, diag.equations, diag.rank
        ))),
    }
}

/// Validates, checks DOF, and solves the sketch. Returns solved coordinates per point id.
///
/// Fails closed: over-/under-constrained sketches, non-convergence and singular solutions
/// all return [`ParametricError::SketchSolveFailed`] with the diagnostic in the detail.
pub fn solve_constrained_sketch_points(
    spec: &ConstrainedSketchSpec,
    config: &ParametricConfig,
) -> Result<BTreeMap<u32, [f64; 2]>, ParametricError> {
    validate_constrained_sketch_spec(spec, config)?;
    let lowered = lower(spec)?;
    reject_unless_fully_constrained(&diagnostics_at(&lowered, &lowered.points)?, "start")?;

    let mut solved = lowered.points.clone();
    let options = SolveOptions {
        max_iterations: config.max_sketch_iterations,
        residual_tolerance: config.sketch_residual_tol,
        rank_tolerance: config.sketch_rank_tol,
    };
    solve(&mut solved, &lowered.constraints, options).map_err(|err| {
        let reason = match err {
            SolveError::InvalidInput => "invalid or degenerate geometry during iteration",
            SolveError::RankDeficient => "rank-deficient Jacobian during iteration",
            SolveError::NonFinite => "non-finite Gauss-Newton step",
            SolveError::DidNotConverge => {
                "Gauss-Newton did not converge (inconsistent dimensions?)"
            }
        };
        ParametricError::sketch_solve_failed(format!(
            "constrained sketch solve failed: {reason} (max_iterations={})",
            config.max_sketch_iterations
        ))
    })?;
    reject_unless_fully_constrained(&diagnostics_at(&lowered, &solved)?, "solution")?;

    let mut out = BTreeMap::new();
    for pt in &spec.points {
        let p = solved[lowered.index[&pt.id]];
        let x = config.validate_coord(p.x, "constrained_sketch.solved.x")?;
        let y = config.validate_coord(p.y, "constrained_sketch.solved.y")?;
        out.insert(pt.id, [x, y]);
    }
    Ok(out)
}

/// Solves the sketch and builds the profile on an already-resolved plane frame.
pub(crate) fn solve_constrained_sketch_on_frame(
    spec: &ConstrainedSketchSpec,
    plane_frame: SketchPlaneFrame,
    config: &ParametricConfig,
    brep_config: &BrepConfig,
) -> Result<SolvedSketch, ParametricError> {
    let solved_points = solve_constrained_sketch_points(spec, config)?;
    let mut profile_ccw = Vec::with_capacity(spec.segments.len());
    let mut segment_tags = Vec::with_capacity(spec.segments.len());
    for seg in &spec.segments {
        profile_ccw.push(solved_points[&seg.start]);
        segment_tags.push(seg.id);
    }
    validate_solved_ccw_polygon(&profile_ccw, config, brep_config)?;
    Ok(SolvedSketch {
        plane_frame,
        profile_ccw,
        segment_tags,
        solved_points,
    })
}
