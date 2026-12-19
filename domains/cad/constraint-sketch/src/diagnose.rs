//! Constraint residual reporting, redundancy detection, and conflict diagnostics.
//!
//! All diagnostic functions validate point coordinates, tolerances, and
//! constraint domains before evaluating residuals or Jacobians, failing closed
//! with [`DiagnoseError`] instead of panicking.

use crate::constraint::Constraint;
use crate::dof::RANK_TOLERANCE;
use crate::geom::Point;
use std::fmt;

const MAX_COORD: f64 = 1e100;
const MIN_DIRECTION: f64 = 1e-100;

/// Per-constraint residual summary returned by [`residual_report`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConstraintResidual {
    /// Zero-based index of the constraint in the input slice.
    pub index: usize,
    /// Euclidean norm (`L2`) of the constraint's residual vector.
    pub norm: f64,
    /// Maximum absolute residual entry (`L_inf`) for this constraint.
    pub max_abs: f64,
}

/// Failure modes for sketch diagnostic queries.
#[derive(Clone, Debug, PartialEq)]
pub enum DiagnoseError {
    /// The point at the given index has a non-finite (`NaN` or infinite) coordinate.
    NonFinitePoint(usize),
    /// A caller-supplied tolerance is outside its valid domain.
    BadTolerance(f64),
    /// Constraint domain, index bounds, or degree-of-freedom evaluation failed.
    Dof(String),
}

impl fmt::Display for DiagnoseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFinitePoint(index) => {
                write!(f, "point {index} has a non-finite coordinate")
            }
            Self::BadTolerance(tol) => write!(f, "invalid diagnostic tolerance: {tol}"),
            Self::Dof(msg) => write!(f, "diagnostic evaluation error: {msg}"),
        }
    }
}

impl std::error::Error for DiagnoseError {}

/// Compute per-constraint residual magnitudes sorted by descending Euclidean
/// norm, breaking ties by ascending constraint index.
pub fn residual_report(
    points: &[Point],
    constraints: &[Constraint],
) -> Result<Vec<ConstraintResidual>, DiagnoseError> {
    validate_points(points)?;
    validate_constraints(points, constraints)?;

    let mut report = Vec::with_capacity(constraints.len());
    for (index, constraint) in constraints.iter().enumerate() {
        let values = eval_residual(points, constraint, index)?;
        let (norm, max_abs) = summarize_residual(&values, index)?;
        report.push(ConstraintResidual {
            index,
            norm,
            max_abs,
        });
    }

    report.sort_by(|a, b| {
        b.norm
            .total_cmp(&a.norm)
            .then_with(|| a.index.cmp(&b.index))
    });
    Ok(report)
}

/// Identify redundant constraints by processing constraints greedily in index
/// order and flagging any constraint whose Jacobian rows do not raise the
/// numerical rank of the stacked Jacobian matrix.
///
/// Rank is computed via scaled Householder QR on the stacked Jacobian rows
/// (`J^T` columns) with relative cutoff `tol * largest_row_norm`. `tol` must
/// be finite and strictly between `0.0` and `1.0`.
///
/// Returned indices are strictly ascending.
pub fn redundant_constraints(
    points: &[Point],
    constraints: &[Constraint],
    tol: f64,
) -> Result<Vec<usize>, DiagnoseError> {
    if !tol.is_finite() || tol <= 0.0 || tol >= 1.0 {
        return Err(DiagnoseError::BadTolerance(tol));
    }
    let unknowns = validate_points(points)?;
    validate_constraints(points, constraints)?;

    if constraints.is_empty() {
        return Ok(Vec::new());
    }

    let mut rows = Vec::new();
    let mut owners = Vec::new();
    for (index, constraint) in constraints.iter().enumerate() {
        let jacobian = eval_jacobian_rows(points, constraint, index)?;
        owners.extend(std::iter::repeat_n(index, jacobian.len()));
        rows.extend(jacobian);
    }

    Ok(rank_redundant_rows(rows, &owners, unknowns, tol))
}

/// Identify conflicting constraints: constraints that are redundant (under
/// [`crate::dof::RANK_TOLERANCE`]) and have a residual Euclidean norm strictly
/// above `residual_tol`.
///
/// `residual_tol` must be finite and strictly positive (`> 0.0`). Returned
/// indices are strictly ascending.
pub fn conflicting_constraints(
    points: &[Point],
    constraints: &[Constraint],
    residual_tol: f64,
) -> Result<Vec<usize>, DiagnoseError> {
    if !residual_tol.is_finite() || residual_tol <= 0.0 {
        return Err(DiagnoseError::BadTolerance(residual_tol));
    }
    let redundant = redundant_constraints(points, constraints, RANK_TOLERANCE)?;
    let mut conflicting = Vec::new();
    for index in redundant {
        let values = eval_residual(points, &constraints[index], index)?;
        let (norm, _) = summarize_residual(&values, index)?;
        if norm > residual_tol {
            conflicting.push(index);
        }
    }
    Ok(conflicting)
}

fn validate_points(points: &[Point]) -> Result<usize, DiagnoseError> {
    for (index, point) in points.iter().enumerate() {
        if !point.x.is_finite() || !point.y.is_finite() {
            return Err(DiagnoseError::NonFinitePoint(index));
        }
        if point.x.abs() > MAX_COORD || point.y.abs() > MAX_COORD {
            return Err(DiagnoseError::Dof(format!(
                "point {index} coordinate exceeds domain limit {MAX_COORD:e}"
            )));
        }
    }
    points
        .len()
        .checked_mul(2)
        .ok_or_else(|| DiagnoseError::Dof("point count overflows unknown count".to_owned()))
}

fn validate_constraints(points: &[Point], constraints: &[Constraint]) -> Result<(), DiagnoseError> {
    let check_index = |constraint_idx: usize, point_idx: usize| -> Result<Point, DiagnoseError> {
        points.get(point_idx).copied().ok_or_else(|| {
            DiagnoseError::Dof(format!(
                "constraint {constraint_idx}: point index {point_idx} out of bounds for {} points",
                points.len()
            ))
        })
    };
    let check_direction =
        |constraint_idx: usize, a: usize, b: usize| -> Result<(), DiagnoseError> {
            let pa = check_index(constraint_idx, a)?;
            let pb = check_index(constraint_idx, b)?;
            let len = (pb.x - pa.x).hypot(pb.y - pa.y);
            if !len.is_finite() || len < MIN_DIRECTION {
                return Err(DiagnoseError::Dof(format!(
                    "constraint {constraint_idx}: degenerate direction between points {a} and {b}"
                )));
            }
            Ok(())
        };
    let check_target = |constraint_idx: usize, value: f64| -> Result<(), DiagnoseError> {
        if !value.is_finite() || value.abs() > MAX_COORD {
            return Err(DiagnoseError::Dof(format!(
                "constraint {constraint_idx}: target value {value} is outside valid domain"
            )));
        }
        Ok(())
    };

    for (index, constraint) in constraints.iter().enumerate() {
        match *constraint {
            Constraint::Coincident { a, b } => {
                check_index(index, a)?;
                check_index(index, b)?;
            }
            Constraint::Distance { a, b, distance } => {
                check_target(index, distance)?;
                if distance < 0.0 {
                    return Err(DiagnoseError::Dof(format!(
                        "constraint {index}: negative distance {distance}"
                    )));
                }
                check_direction(index, a, b)?;
            }
            Constraint::Angle { a, b, c, d, angle } => {
                if !angle.is_finite() || angle.abs() > std::f64::consts::PI {
                    return Err(DiagnoseError::Dof(format!(
                        "constraint {index}: angle {angle} is outside [-pi, pi]"
                    )));
                }
                check_direction(index, a, b)?;
                check_direction(index, c, d)?;
            }
            Constraint::Parallel { a, b, c, d } => {
                check_direction(index, a, b)?;
                check_direction(index, c, d)?;
            }
            Constraint::Tangent {
                start,
                contact,
                center,
            } => {
                check_direction(index, start, contact)?;
                check_direction(index, center, contact)?;
            }
            Constraint::Fix {
                point,
                axis: _,
                value,
            } => {
                check_target(index, value)?;
                check_index(index, point)?;
            }
        }
    }
    Ok(())
}

fn eval_residual(
    points: &[Point],
    constraint: &Constraint,
    index: usize,
) -> Result<Vec<f64>, DiagnoseError> {
    std::panic::catch_unwind(|| constraint.residual(points)).map_err(|_| {
        DiagnoseError::Dof(format!(
            "constraint {index}: residual evaluation failed domain check"
        ))
    })
}

fn eval_jacobian_rows(
    points: &[Point],
    constraint: &Constraint,
    index: usize,
) -> Result<Vec<Vec<f64>>, DiagnoseError> {
    std::panic::catch_unwind(|| constraint.jacobian_rows(points)).map_err(|_| {
        DiagnoseError::Dof(format!(
            "constraint {index}: jacobian evaluation failed domain check"
        ))
    })
}

fn summarize_residual(values: &[f64], index: usize) -> Result<(f64, f64), DiagnoseError> {
    let mut norm = 0.0_f64;
    let mut max_abs = 0.0_f64;
    for &v in values {
        if !v.is_finite() {
            return Err(DiagnoseError::Dof(format!(
                "constraint {index}: non-finite residual value"
            )));
        }
        norm = norm.hypot(v);
        max_abs = max_abs.max(v.abs());
    }
    if !norm.is_finite() || !max_abs.is_finite() {
        return Err(DiagnoseError::Dof(format!(
            "constraint {index}: non-finite residual summary"
        )));
    }
    Ok((norm, max_abs))
}

// Each stored row is a column of J^T. Skipping a dependent column does not
// consume a reflector, so later independent equations still contribute rank.
fn rank_redundant_rows(
    mut columns: Vec<Vec<f64>>,
    owners: &[usize],
    unknowns: usize,
    tol: f64,
) -> Vec<usize> {
    let scale = columns
        .iter()
        .flatten()
        .fold(0.0_f64, |s, v| s.max(v.abs()));
    if scale != 0.0 {
        for column in &mut columns {
            for value in column {
                *value /= scale;
            }
        }
    }
    let largest = columns
        .iter()
        .map(|column| column.iter().fold(0.0_f64, |s, v| s.hypot(*v)))
        .fold(0.0_f64, f64::max);
    let cutoff = tol * largest;

    let mut rank = 0;
    let mut redundant = Vec::new();
    for j in 0..columns.len() {
        let norm = columns[j][rank..].iter().fold(0.0_f64, |s, v| s.hypot(*v));
        if rank == unknowns || norm <= cutoff {
            if redundant.last() != Some(&owners[j]) {
                redundant.push(owners[j]);
            }
            continue;
        }
        let alpha = -norm.copysign(columns[j][rank]);
        let mut reflector: Vec<f64> = columns[j][rank..].iter().map(|v| v / norm).collect();
        reflector[0] -= alpha / norm;
        let length = reflector.iter().fold(0.0_f64, |s, v| s.hypot(*v));
        for value in &mut reflector {
            *value /= length;
        }
        for column in &mut columns[j + 1..] {
            let dot: f64 = reflector
                .iter()
                .zip(&column[rank..])
                .map(|(v, x)| v * x)
                .sum();
            for (x, v) in column[rank..].iter_mut().zip(&reflector) {
                *x -= 2.0 * v * dot;
            }
        }
        rank += 1;
    }
    redundant
}
