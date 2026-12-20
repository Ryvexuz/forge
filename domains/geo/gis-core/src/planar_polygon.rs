//! Planar 2D polygon area, orientation, centroid, perimeter, and point-in-polygon queries.
//!
//! Pure `std`, deterministic implementation operating on vertex slices `&[[f64; 2]]`
//! with an implicit closing edge from the last vertex back to the first. A repeated
//! trailing closing vertex equal to the first vertex is accepted and ignored.
//!
//! Area and centroid computations are shifted relative to the first vertex and use
//! Neumaier compensated summation for numeric stability under large translations.
//! Point-in-polygon classification uses Dan Sunday's winding number algorithm.

use std::fmt;

/// Winding orientation of a non-degenerate planar polygon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Orientation {
    /// Counter-clockwise winding (positive signed area).
    CounterClockwise,
    /// Clockwise winding (negative signed area).
    Clockwise,
}

impl fmt::Display for Orientation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CounterClockwise => write!(f, "counter-clockwise"),
            Self::Clockwise => write!(f, "clockwise"),
        }
    }
}

/// Classification of a query point relative to a planar polygon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PointLocation {
    /// The point lies strictly inside the polygon (nonzero winding number and outside boundary tolerance).
    Inside,
    /// The point lies strictly outside the polygon (zero winding number and outside boundary tolerance).
    Outside,
    /// The point lies within the tolerance distance of at least one polygon edge.
    OnBoundary,
}

impl fmt::Display for PointLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Inside => write!(f, "inside"),
            Self::Outside => write!(f, "outside"),
            Self::OnBoundary => write!(f, "on boundary"),
        }
    }
}

/// Errors returned by planar polygon validation and query functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PolygonError {
    /// The polygon contains fewer than 3 distinct vertices after ignoring any repeated closing vertex.
    TooFewVertices,
    /// A coordinate was `NaN` or infinite.
    ///
    /// For polygon vertices, `index` is the 0-based vertex index in the input slice.
    /// For query point `p`, `index` is `usize::MAX`.
    NonFinite {
        /// Index of the offending polygon vertex, or `usize::MAX` for the query point `p`.
        index: usize,
    },
    /// The polygon has zero signed area (degenerate / collinear or self-canceling).
    ZeroArea,
    /// The boundary tolerance was negative or `NaN`.
    NegativeTolerance,
}

impl fmt::Display for PolygonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooFewVertices => write!(f, "polygon must have at least 3 distinct vertices"),
            Self::NonFinite { index: usize::MAX } => {
                write!(f, "query point contains a non-finite coordinate")
            }
            Self::NonFinite { index } => {
                write!(f, "polygon vertex {index} contains a non-finite coordinate")
            }
            Self::ZeroArea => write!(f, "polygon has zero signed area"),
            Self::NegativeTolerance => {
                write!(f, "boundary tolerance must be non-negative and not NaN")
            }
        }
    }
}

impl std::error::Error for PolygonError {}

/// Neumaier compensated accumulator for deterministic, low-cancellation sums.
#[derive(Clone, Copy)]
struct NeumaierSum {
    sum: f64,
    comp: f64,
}

impl NeumaierSum {
    const fn new() -> Self {
        Self {
            sum: 0.0,
            comp: 0.0,
        }
    }

    #[inline]
    fn add(&mut self, value: f64) {
        let t = self.sum + value;
        if self.sum.abs() >= value.abs() {
            self.comp += (self.sum - t) + value;
        } else {
            self.comp += (value - t) + self.sum;
        }
        self.sum = t;
    }

    #[inline]
    fn finish(self) -> f64 {
        self.sum + self.comp
    }
}

#[inline]
fn validate_point(p: [f64; 2]) -> Result<(), PolygonError> {
    if !p[0].is_finite() || !p[1].is_finite() {
        return Err(PolygonError::NonFinite { index: usize::MAX });
    }
    Ok(())
}

/// Validates finiteness of all vertices in `poly`, strips any trailing closing
/// vertex equal to `poly[0]`, and ensures at least 3 distinct vertices remain.
fn validate_polygon(poly: &[[f64; 2]]) -> Result<&[[f64; 2]], PolygonError> {
    for (index, v) in poly.iter().enumerate() {
        if !v[0].is_finite() || !v[1].is_finite() {
            return Err(PolygonError::NonFinite { index });
        }
    }

    let mut ring = poly;
    if ring.len() < 3 {
        return Err(PolygonError::TooFewVertices);
    }

    let first = ring[0];
    while ring.len() > 1 && ring[ring.len() - 1] == first {
        ring = &ring[..ring.len() - 1];
    }

    if ring.len() < 3 {
        return Err(PolygonError::TooFewVertices);
    }

    // Confirm at least 3 distinct vertices in O(n) with zero allocations.
    let v0 = ring[0];
    let mut v1: Option<[f64; 2]> = None;
    let mut distinct_three = false;
    for &v in &ring[1..] {
        if v == v0 {
            continue;
        }
        match v1 {
            None => v1 = Some(v),
            Some(second) if v != second => {
                distinct_three = true;
                break;
            }
            Some(_) => {}
        }
    }
    if !distinct_three {
        return Err(PolygonError::TooFewVertices);
    }

    Ok(ring)
}

/// Computes `2 * signed_area` relative to the first vertex `ring[0]`.
fn twice_signed_area_unchecked(ring: &[[f64; 2]]) -> f64 {
    let origin = ring[0];
    let mut acc = NeumaierSum::new();
    for pair in ring[1..].windows(2) {
        let ax = pair[0][0] - origin[0];
        let ay = pair[0][1] - origin[1];
        let bx = pair[1][0] - origin[0];
        let by = pair[1][1] - origin[1];
        acc.add(ax * by - bx * ay);
    }
    acc.finish()
}

/// Signed area of a planar polygon via the shoelace formula relative to the first vertex.
///
/// Counter-clockwise polygons have positive area; clockwise polygons have negative area.
pub fn signed_area(poly: &[[f64; 2]]) -> Result<f64, PolygonError> {
    let ring = validate_polygon(poly)?;
    Ok(0.5 * twice_signed_area_unchecked(ring))
}

/// Winding orientation of a non-degenerate planar polygon.
///
/// Returns [`PolygonError::ZeroArea`] when the signed area is zero.
pub fn orientation(poly: &[[f64; 2]]) -> Result<Orientation, PolygonError> {
    let area = signed_area(poly)?;
    if area > 0.0 {
        Ok(Orientation::CounterClockwise)
    } else if area < 0.0 {
        Ok(Orientation::Clockwise)
    } else {
        Err(PolygonError::ZeroArea)
    }
}

/// Area-weighted centroid `[cx, cy]` of a non-degenerate planar polygon.
///
/// Computed relative to the first vertex with compensated summation for numeric stability.
/// Returns [`PolygonError::ZeroArea`] when the signed area is zero.
pub fn centroid(poly: &[[f64; 2]]) -> Result<[f64; 2], PolygonError> {
    let ring = validate_polygon(poly)?;
    let origin = ring[0];

    let mut twice_area = NeumaierSum::new();
    let mut cx_acc = NeumaierSum::new();
    let mut cy_acc = NeumaierSum::new();

    for pair in ring[1..].windows(2) {
        let ax = pair[0][0] - origin[0];
        let ay = pair[0][1] - origin[1];
        let bx = pair[1][0] - origin[0];
        let by = pair[1][1] - origin[1];
        let cross = ax * by - bx * ay;
        twice_area.add(cross);
        cx_acc.add((ax + bx) * cross);
        cy_acc.add((ay + by) * cross);
    }

    let area2 = twice_area.finish();
    if area2 == 0.0 {
        return Err(PolygonError::ZeroArea);
    }

    let denom = 3.0 * area2;
    Ok([
        origin[0] + cx_acc.finish() / denom,
        origin[1] + cy_acc.finish() / denom,
    ])
}

/// Total perimeter length of a planar polygon including the implicit closing edge.
pub fn perimeter(poly: &[[f64; 2]]) -> Result<f64, PolygonError> {
    let ring = validate_polygon(poly)?;
    let mut acc = NeumaierSum::new();
    for pair in ring.windows(2) {
        let dx = pair[1][0] - pair[0][0];
        let dy = pair[1][1] - pair[0][1];
        acc.add(dx.hypot(dy));
    }
    let last = ring[ring.len() - 1];
    let first = ring[0];
    acc.add((first[0] - last[0]).hypot(first[1] - last[1]));
    Ok(acc.finish())
}

/// Returns > 0 if `p` is left of directed line `a -> b`, 0 if collinear, < 0 if right.
#[inline]
fn is_left(a: [f64; 2], b: [f64; 2], p: [f64; 2]) -> f64 {
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let apx = p[0] - a[0];
    let apy = p[1] - a[1];

    let t1 = abx * apy;
    let t2 = apx * aby;
    let cross = t1 - t2;
    if cross.is_normal() || (t1.is_normal() && t2.is_normal()) {
        return cross;
    }

    // Rescale by the largest component magnitude when products overflow or underflow
    // so extreme-scale polygons retain exact orientation sign.
    let scale = abx.abs().max(aby.abs()).max(apx.abs()).max(apy.abs());
    if scale == 0.0 || !scale.is_finite() {
        return 0.0;
    }
    (abx / scale) * (apy / scale) - (apx / scale) * (aby / scale)
}

#[inline]
fn winding_step(a: [f64; 2], b: [f64; 2], p: [f64; 2]) -> i32 {
    if a[1] <= p[1] {
        if b[1] > p[1] && is_left(a, b, p) > 0.0 {
            1
        } else {
            0
        }
    } else if b[1] <= p[1] && is_left(a, b, p) < 0.0 {
        -1
    } else {
        0
    }
}

fn winding_number_unchecked(ring: &[[f64; 2]], p: [f64; 2]) -> i32 {
    let mut wn = 0i32;
    for pair in ring.windows(2) {
        wn += winding_step(pair[0], pair[1], p);
    }
    wn += winding_step(ring[ring.len() - 1], ring[0], p);
    wn
}

/// Winding number of point `p` with respect to `poly` using Dan Sunday's algorithm.
///
/// Positive values indicate counter-clockwise enclosure; negative values indicate
/// clockwise enclosure; zero indicates the point is outside (when not on the boundary).
pub fn winding_number(poly: &[[f64; 2]], p: [f64; 2]) -> Result<i32, PolygonError> {
    let ring = validate_polygon(poly)?;
    validate_point(p)?;
    Ok(winding_number_unchecked(ring, p))
}

/// Shortest Euclidean distance from point `p` to closed segment `a..=b`.
fn point_to_segment_distance(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    if p == a || p == b {
        return 0.0;
    }

    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let apx = p[0] - a[0];
    let apy = p[1] - a[1];

    let len_sq = abx * abx + aby * aby;
    if len_sq.is_normal() {
        let t = ((apx * abx + apy * aby) / len_sq).clamp(0.0, 1.0);
        let cx = apx - t * abx;
        let cy = apy - t * aby;
        return cx.hypot(cy);
    }

    let len = abx.hypot(aby);
    if len == 0.0 {
        return apx.hypot(apy);
    }

    let ux = abx / len;
    let uy = aby / len;
    let proj = (apx * ux + apy * uy).clamp(0.0, len);
    let cx = apx - proj * ux;
    let cy = apy - proj * uy;
    cx.hypot(cy)
}

/// Classifies point `p` relative to `poly` with boundary distance tolerance `tol`.
///
/// The boundary check (Euclidean distance to any edge `<= tol`) runs first;
/// otherwise the nonzero winding rule determines [`PointLocation::Inside`] vs
/// [`PointLocation::Outside`].
pub fn locate(poly: &[[f64; 2]], p: [f64; 2], tol: f64) -> Result<PointLocation, PolygonError> {
    let ring = validate_polygon(poly)?;
    validate_point(p)?;
    if tol.is_nan() || tol < 0.0 {
        return Err(PolygonError::NegativeTolerance);
    }

    for pair in ring.windows(2) {
        if point_to_segment_distance(p, pair[0], pair[1]) <= tol {
            return Ok(PointLocation::OnBoundary);
        }
    }
    if point_to_segment_distance(p, ring[ring.len() - 1], ring[0]) <= tol {
        return Ok(PointLocation::OnBoundary);
    }

    if winding_number_unchecked(ring, p) != 0 {
        Ok(PointLocation::Inside)
    } else {
        Ok(PointLocation::Outside)
    }
}
