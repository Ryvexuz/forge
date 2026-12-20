//! 2D polyline and polygon ring simplification algorithms.
//!
//! Provides iterative Ramer-Douglas-Peucker (`douglas_peucker`), area-threshold
//! Visvalingam-Whyatt (`visvalingam_whyatt`), target-vertex-count Visvalingam-Whyatt
//! (`visvalingam_to_count`), and closed polygon ring simplification (`simplify_ring`).

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::fmt;

/// Errors returned by polyline and ring simplification functions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SimplifyError {
    /// Input had fewer points than required (2 for polylines, 4 for closed rings).
    TooFewPoints(usize),
    /// Input contained a non-finite (`NaN` or `±inf`) coordinate at the given index.
    NonFinite(usize),
    /// Tolerance or minimum area threshold was negative or non-finite.
    BadTolerance(f64),
    /// Requested target vertex count was below the minimum of 2.
    BadTarget(usize),
}

impl fmt::Display for SimplifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFewPoints(n) => write!(f, "too few points to simplify: {n}"),
            Self::NonFinite(idx) => write!(f, "non-finite coordinate at point index {idx}"),
            Self::BadTolerance(tol) => {
                write!(
                    f,
                    "invalid tolerance or min_area: {tol} (must be finite and >= 0)"
                )
            }
            Self::BadTarget(target) => {
                write!(f, "invalid target vertex count: {target} (must be >= 2)")
            }
        }
    }
}

impl std::error::Error for SimplifyError {}

/// Validates that `tol` is finite and non-negative.
fn validate_tolerance(tol: f64) -> Result<(), SimplifyError> {
    if !tol.is_finite() || tol < 0.0 {
        return Err(SimplifyError::BadTolerance(tol));
    }
    Ok(())
}

/// Validates that every coordinate in `points` is finite.
fn validate_finite(points: &[[f64; 2]]) -> Result<(), SimplifyError> {
    for (i, pt) in points.iter().enumerate() {
        if !pt[0].is_finite() || !pt[1].is_finite() {
            return Err(SimplifyError::NonFinite(i));
        }
    }
    Ok(())
}

/// Overflow-safe point-to-segment Euclidean distance for extreme finite coordinates.
fn point_to_segment_dist_scaled(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let scale = (b[0] - a[0])
        .abs()
        .max((b[1] - a[1]).abs())
        .max((p[0] - a[0]).abs())
        .max((p[1] - a[1]).abs());
    if scale == 0.0 {
        return 0.0;
    }
    if !scale.is_finite() {
        // Coordinates span across ±f64::MAX; halve before subtracting.
        let pa = [0.5 * p[0] - 0.5 * a[0], 0.5 * p[1] - 0.5 * a[1]];
        let ba = [0.5 * b[0] - 0.5 * a[0], 0.5 * b[1] - 0.5 * a[1]];
        let s = pa[0]
            .abs()
            .max(pa[1].abs())
            .max(ba[0].abs())
            .max(ba[1].abs());
        if s == 0.0 {
            return 0.0;
        }
        let abx = ba[0] / s;
        let aby = ba[1] / s;
        let len_sq = abx * abx + aby * aby;
        let apx = pa[0] / s;
        let apy = pa[1] / s;
        let t = if len_sq == 0.0 {
            0.0
        } else {
            ((apx * abx + apy * aby) / len_sq).clamp(0.0, 1.0)
        };
        let dx = apx - t * abx;
        let dy = apy - t * aby;
        return (dx * dx + dy * dy).sqrt() * s * 2.0;
    }
    let abx = (b[0] - a[0]) / scale;
    let aby = (b[1] - a[1]) / scale;
    let len_sq = abx * abx + aby * aby;
    let apx = (p[0] - a[0]) / scale;
    let apy = (p[1] - a[1]) / scale;
    let t = if len_sq == 0.0 {
        0.0
    } else {
        ((apx * abx + apy * aby) / len_sq).clamp(0.0, 1.0)
    };
    let dx = apx - t * abx;
    let dy = apy - t * aby;
    (dx * dx + dy * dy).sqrt() * scale
}

/// Squared Euclidean distance from point `p` to closed line segment `a`–`b`.
#[inline]
fn point_to_segment_dist_sq(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let len_sq = abx * abx + aby * aby;
    if len_sq == 0.0 {
        let dx = p[0] - a[0];
        let dy = p[1] - a[1];
        return dx * dx + dy * dy;
    }
    if !len_sq.is_finite() {
        let d = point_to_segment_dist_scaled(p, a, b);
        return d * d;
    }
    let apx = p[0] - a[0];
    let apy = p[1] - a[1];
    let dot = apx * abx + apy * aby;
    if !dot.is_finite() {
        let d = point_to_segment_dist_scaled(p, a, b);
        return d * d;
    }
    let t = (dot / len_sq).clamp(0.0, 1.0);
    let dx = p[0] - (a[0] + t * abx);
    let dy = p[1] - (a[1] + t * aby);
    dx * dx + dy * dy
}

/// Euclidean distance from point `p` to closed line segment `a`–`b`.
#[inline]
fn point_to_segment_dist(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let d_sq = point_to_segment_dist_sq(p, a, b);
    if d_sq.is_finite() {
        d_sq.sqrt()
    } else {
        point_to_segment_dist_scaled(p, a, b)
    }
}

/// Runs iterative Ramer-Douglas-Peucker and returns the boolean keep mask.
fn douglas_peucker_mask(points: &[[f64; 2]], tolerance: f64) -> Vec<bool> {
    let n = points.len();
    if tolerance == 0.0 || n <= 2 {
        return vec![true; n];
    }

    let mut keep = vec![false; n];
    keep[0] = true;
    keep[n - 1] = true;

    let mut stack: Vec<(usize, usize)> = Vec::new();
    stack.push((0, n - 1));

    while let Some((start, end)) = stack.pop() {
        if end <= start + 1 {
            continue;
        }
        let a = points[start];
        let b = points[end];
        let mut max_dist_sq = -1.0_f64;
        let mut max_idx = start;

        for (i, &p) in points.iter().enumerate().take(end).skip(start + 1) {
            let d_sq = point_to_segment_dist_sq(p, a, b);
            if d_sq > max_dist_sq {
                max_dist_sq = d_sq;
                max_idx = i;
            }
        }

        let max_dist = if max_dist_sq.is_finite() {
            max_dist_sq.sqrt()
        } else {
            point_to_segment_dist_scaled(points[max_idx], a, b)
        };

        if max_dist > tolerance {
            keep[max_idx] = true;
            if end > max_idx + 1 {
                stack.push((max_idx, end));
            }
            if max_idx > start + 1 {
                stack.push((start, max_idx));
            }
        }
    }

    keep
}

/// Simplifies a 2D polyline with the iterative Ramer-Douglas-Peucker algorithm.
///
/// Uses an explicit heap-allocated stack rather than recursion so arbitrarily
/// large inputs cannot overflow the thread stack.
///
/// Returns the kept vertex indices in strictly increasing order, always
/// retaining the first (`0`) and last (`points.len() - 1`) indices.
/// A `tolerance` of `0.0` retains every point.
///
/// # Errors
/// - [`SimplifyError::BadTolerance`] if `tolerance` is negative or non-finite.
/// - [`SimplifyError::TooFewPoints`] if `points.len() < 2`.
/// - [`SimplifyError::NonFinite`] if any coordinate is `NaN` or infinite.
pub fn douglas_peucker(points: &[[f64; 2]], tolerance: f64) -> Result<Vec<usize>, SimplifyError> {
    validate_tolerance(tolerance)?;
    if points.len() < 2 {
        return Err(SimplifyError::TooFewPoints(points.len()));
    }
    validate_finite(points)?;

    if tolerance == 0.0 {
        return Ok((0..points.len()).collect());
    }

    let keep = douglas_peucker_mask(points, tolerance);
    Ok(keep
        .into_iter()
        .enumerate()
        .filter_map(|(i, kept)| kept.then_some(i))
        .collect())
}

/// Area of the triangle formed by three 2D points.
///
/// Uses the direct cross product when finite and falls back to half-difference
/// scaling for extreme finite coordinates so the result never becomes `NaN`.
#[inline]
fn triangle_area(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    let cross = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
    if cross.is_finite() {
        let area = 0.5 * cross.abs();
        return if area == 0.0 { 0.0 } else { area };
    }
    let u = [0.5 * b[0] - 0.5 * a[0], 0.5 * b[1] - 0.5 * a[1]];
    let v = [0.5 * c[0] - 0.5 * a[0], 0.5 * c[1] - 0.5 * a[1]];
    let s = u[0].abs().max(u[1].abs()).max(v[0].abs()).max(v[1].abs());
    if s == 0.0 {
        return 0.0;
    }
    let cross_s = (u[0] / s) * (v[1] / s) - (u[1] / s) * (v[0] / s);
    if cross_s == 0.0 {
        return 0.0;
    }
    2.0 * cross_s.abs() * s * s
}

/// Min-heap entry for Visvalingam-Whyatt ordered by `(area, index)` ascending.
#[derive(Debug, Clone, Copy)]
struct HeapEntry {
    area: f64,
    index: usize,
    generation: u64,
}

impl PartialEq for HeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.area.to_bits() == other.area.to_bits()
            && self.index == other.index
            && self.generation == other.generation
    }
}

impl Eq for HeapEntry {}

impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        // Reverse ordering so `BinaryHeap` pops the smallest `(area, index)` first.
        other
            .area
            .total_cmp(&self.area)
            .then_with(|| other.index.cmp(&self.index))
            .then_with(|| other.generation.cmp(&self.generation))
    }
}

/// Shared Visvalingam-Whyatt elimination engine using a `BinaryHeap` with `(area, index)` tie-break.
fn visvalingam_core(
    points: &[[f64; 2]],
    stop_area: Option<f64>,
    target_count: Option<usize>,
) -> Vec<usize> {
    let n = points.len();
    if n <= 2 || stop_area == Some(0.0) {
        return (0..n).collect();
    }
    if let Some(target) = target_count
        && n <= target
    {
        return (0..n).collect();
    }

    let mut prev: Vec<Option<usize>> = (0..n).map(|i| i.checked_sub(1)).collect();
    let mut next: Vec<Option<usize>> = (0..n).map(|i| (i + 1 < n).then_some(i + 1)).collect();
    let mut removed = vec![false; n];
    let mut generation = vec![0_u64; n];
    let mut heap = BinaryHeap::with_capacity(n - 2);

    for i in 1..(n - 1) {
        let area = triangle_area(points[i - 1], points[i], points[i + 1]);
        heap.push(HeapEntry {
            area,
            index: i,
            generation: 0,
        });
    }

    let mut remaining = n;
    let mut max_removed_area = 0.0_f64;

    while let Some(entry) = heap.pop() {
        if removed[entry.index] || generation[entry.index] != entry.generation {
            continue;
        }
        if let Some(min_area) = stop_area
            && entry.area >= min_area
        {
            break;
        }
        if let Some(target) = target_count
            && remaining <= target
        {
            break;
        }

        if entry.area > max_removed_area {
            max_removed_area = entry.area;
        }

        let idx = entry.index;
        removed[idx] = true;
        remaining -= 1;

        let p = prev[idx];
        let q = next[idx];
        if let Some(p_idx) = p {
            next[p_idx] = q;
        }
        if let Some(q_idx) = q {
            prev[q_idx] = p;
        }

        if let Some(p_idx) = p
            && let (Some(pp), Some(pn)) = (prev[p_idx], next[p_idx])
        {
            let eff = triangle_area(points[pp], points[p_idx], points[pn]).max(max_removed_area);
            generation[p_idx] += 1;
            heap.push(HeapEntry {
                area: eff,
                index: p_idx,
                generation: generation[p_idx],
            });
        }

        if let Some(q_idx) = q
            && let (Some(qp), Some(qn)) = (prev[q_idx], next[q_idx])
        {
            let eff = triangle_area(points[qp], points[q_idx], points[qn]).max(max_removed_area);
            generation[q_idx] += 1;
            heap.push(HeapEntry {
                area: eff,
                index: q_idx,
                generation: generation[q_idx],
            });
        }
    }

    let mut kept = Vec::with_capacity(remaining);
    for (i, &is_removed) in removed.iter().enumerate() {
        if !is_removed {
            kept.push(i);
        }
    }
    kept
}

/// Simplifies a 2D polyline with the Visvalingam-Whyatt effective-area algorithm.
///
/// Iteratively removes interior vertices whose effective triangle area is strictly
/// less than `min_area`, breaking ties deterministically by smallest vertex index.
/// Endpoints `0` and `points.len() - 1` are always kept, and `min_area == 0.0`
/// retains every point.
///
/// # Errors
/// - [`SimplifyError::BadTolerance`] if `min_area` is negative or non-finite.
/// - [`SimplifyError::TooFewPoints`] if `points.len() < 2`.
/// - [`SimplifyError::NonFinite`] if any coordinate is `NaN` or infinite.
pub fn visvalingam_whyatt(points: &[[f64; 2]], min_area: f64) -> Result<Vec<usize>, SimplifyError> {
    validate_tolerance(min_area)?;
    if points.len() < 2 {
        return Err(SimplifyError::TooFewPoints(points.len()));
    }
    validate_finite(points)?;

    Ok(visvalingam_core(points, Some(min_area), None))
}

/// Simplifies a 2D polyline with Visvalingam-Whyatt until at most `target` vertices remain.
///
/// When `points.len() >= target`, eliminates the least-significant interior vertices
/// (breaking equal-area ties by smallest index) until exactly `target` vertices remain.
/// When `points.len() < target`, returns all indices `0..points.len()`.
///
/// # Errors
/// - [`SimplifyError::BadTarget`] if `target < 2`.
/// - [`SimplifyError::TooFewPoints`] if `points.len() < 2`.
/// - [`SimplifyError::NonFinite`] if any coordinate is `NaN` or infinite.
pub fn visvalingam_to_count(
    points: &[[f64; 2]],
    target: usize,
) -> Result<Vec<usize>, SimplifyError> {
    if target < 2 {
        return Err(SimplifyError::BadTarget(target));
    }
    if points.len() < 2 {
        return Err(SimplifyError::TooFewPoints(points.len()));
    }
    validate_finite(points)?;

    Ok(visvalingam_core(points, None, Some(target)))
}

/// Simplifies a closed 2D polygon ring while keeping at least 4 vertices and preserving closure.
///
/// Expects a closed ring of at least 4 coordinates (3 vertices plus the closing vertex
/// matching the first). Runs iterative Ramer-Douglas-Peucker and, if fewer than 4
/// indices remain, greedily restores the most-deviant omitted vertices until 4
/// strictly increasing indices are kept (always including `0` and `ring.len() - 1`).
///
/// # Errors
/// - [`SimplifyError::BadTolerance`] if `tolerance` is negative or non-finite.
/// - [`SimplifyError::TooFewPoints`] if `ring.len() < 4`.
/// - [`SimplifyError::NonFinite`] if any coordinate is `NaN` or infinite.
pub fn simplify_ring(ring: &[[f64; 2]], tolerance: f64) -> Result<Vec<usize>, SimplifyError> {
    validate_tolerance(tolerance)?;
    if ring.len() < 4 {
        return Err(SimplifyError::TooFewPoints(ring.len()));
    }
    validate_finite(ring)?;

    if tolerance == 0.0 || ring.len() == 4 {
        return Ok((0..ring.len()).collect());
    }

    let keep = douglas_peucker_mask(ring, tolerance);
    let mut kept_indices: Vec<usize> = keep
        .iter()
        .enumerate()
        .filter_map(|(i, &k)| k.then_some(i))
        .collect();

    // Ensure at least 4 vertices remain so a closed ring stays a valid polygon ring.
    while kept_indices.len() < 4 {
        let mut best_dist = -1.0_f64;
        let mut best_idx: Option<usize> = None;

        for pair in kept_indices.windows(2) {
            let start = pair[0];
            let end = pair[1];
            let a = ring[start];
            let b = ring[end];
            for (i, &p) in ring.iter().enumerate().take(end).skip(start + 1) {
                let d = point_to_segment_dist(p, a, b);
                if d > best_dist {
                    best_dist = d;
                    best_idx = Some(i);
                }
            }
        }

        let idx = best_idx.expect("ring has >= 4 points so an unkept interior vertex exists");
        let pos = kept_indices.partition_point(|&k| k < idx);
        kept_indices.insert(pos, idx);
    }

    Ok(kept_indices)
}
