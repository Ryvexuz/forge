//! Polygon buffer / offset.
//!
//! Positive distance expands a polygon; negative distance shrinks it.
//! Round buffers add the buffered boundary to the polygon, or subtract it.
//! Mitre and bevel joins are limited to shapes they are correct for; anything
//! else returns [`OverlayError::Unsupported`].

use super::boolean::{collect_edges, select_faces, union};
use super::geom::{Coord, LinearRing, MultiPolygon, OverlayError, Polygon, normalize_multi};
use super::noding::{Edge, node_edges, snap_tolerance};
use super::predicates::{dist, orient2d_sign, points_equal};
use super::validity::is_valid;

/// End-cap style for line buffers. Polygon buffers ignore caps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapStyle {
    Round,
    Flat,
    Square,
}

/// Corner join style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinStyle {
    Round,
    Mitre,
    Bevel,
}

/// Buffer construction options.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BufferOptions {
    pub quadrant_segments: usize,
    pub join: JoinStyle,
    pub cap: CapStyle,
    pub mitre_limit: f64,
}

impl Default for BufferOptions {
    fn default() -> Self {
        Self {
            quadrant_segments: 8,
            join: JoinStyle::Round,
            cap: CapStyle::Round,
            mitre_limit: 5.0,
        }
    }
}

pub fn buffer(
    geom: &MultiPolygon,
    distance: f64,
    options: BufferOptions,
) -> Result<MultiPolygon, OverlayError> {
    if !distance.is_finite() {
        return Err(OverlayError::InvalidGeometry {
            reason: "buffer distance must be finite".into(),
        });
    }
    let geom = normalize_multi(geom)?;
    if geom.is_empty() {
        return Ok(MultiPolygon::empty());
    }
    if distance == 0.0 {
        return Ok(geom);
    }

    let check = is_valid(&geom);
    if !check.valid {
        return Err(OverlayError::Unsupported {
            reason: format!(
                "buffer of invalid input: {}",
                check.reason.unwrap_or_default()
            ),
        });
    }

    if options.join != JoinStyle::Round {
        // Without reflex corners or holes every join style erodes identically.
        if !geom.polygons.iter().all(is_convex) {
            return Err(OverlayError::Unsupported {
                reason: "mitre and bevel joins need convex polygons without holes".into(),
            });
        }
        if distance > 0.0 {
            let mut acc = MultiPolygon::empty();
            for poly in &geom.polygons {
                acc = union(&acc, &offset_convex(&poly.exterior, distance, options)?)?;
            }
            return Ok(acc);
        }
    }

    let segs = options.quadrant_segments.max(1);
    let mut bands = Vec::new();
    for poly in &geom.polygons {
        for ring in poly.rings() {
            for pair in ring.closed_coords().windows(2) {
                if !points_equal(pair[0], pair[1]) {
                    bands.push(round_capsule(pair[0], pair[1], distance.abs(), segs)?);
                }
            }
        }
    }
    combine(&geom, &bands, distance)
}

/// Add (`distance > 0`) or subtract the bands in one arrangement.
fn combine(
    geom: &MultiPolygon,
    bands: &[MultiPolygon],
    distance: f64,
) -> Result<MultiPolygon, OverlayError> {
    let mut edges: Vec<Edge> = Vec::new();
    collect_edges(geom, 0, &mut edges);
    for band in bands {
        collect_edges(band, 1, &mut edges);
    }
    // Vertex snapping would swallow an offset close to its tolerance.
    if distance.abs() < 100.0 * snap_tolerance(&edges) {
        return Err(OverlayError::Unsupported {
            reason: "buffer distance is too small for these coordinates".into(),
        });
    }
    select_faces(&node_edges(&edges), |p| {
        let near = bands.iter().any(|band| band.contains_point(p));
        if distance > 0.0 {
            near || geom.contains_point(p)
        } else {
            !near && geom.contains_point(p)
        }
    })
}

fn is_convex(poly: &Polygon) -> bool {
    let pts = poly.exterior.open_coords();
    let n = pts.len();
    poly.holes.is_empty()
        && (0..n).all(|i| orient2d_sign(pts[(i + n - 1) % n], pts[i], pts[(i + 1) % n]) >= 0)
}

/// All points within `radius` of segment `a-b`. The flat sides are exact; arc
/// vertices sit on a shared angle grid so neighbouring capsules coincide.
fn round_capsule(
    a: Coord,
    b: Coord,
    radius: f64,
    segs: usize,
) -> Result<MultiPolygon, OverlayError> {
    let step = std::f64::consts::FRAC_PI_2 / segs as f64;
    // Direction of the right-hand normal, where the counter-clockwise walk starts.
    let right = (b.y - a.y).atan2(b.x - a.x) - std::f64::consts::FRAC_PI_2;
    let mut pts = Vec::new();
    for (center, from) in [(b, right), (a, right + std::f64::consts::PI)] {
        let to = from + std::f64::consts::PI;
        let at = |ang: f64| [center.x + radius * ang.cos(), center.y + radius * ang.sin()];
        pts.push(at(from));
        let mut k = (from / step).floor() + 1.0;
        while k * step < to - 1e-9 {
            if k * step > from + 1e-9 {
                let slot = k.rem_euclid((segs * 4) as f64);
                pts.push(at(slot * step));
            }
            k += 1.0;
        }
        pts.push(at(to));
    }
    Ok(MultiPolygon::from_polygon(Polygon::from_exterior(&pts)?))
}

/// Mitre or bevel offset of a convex ring, outward.
fn offset_convex(
    ring: &LinearRing,
    distance: f64,
    options: BufferOptions,
) -> Result<MultiPolygon, OverlayError> {
    let mut pts = ring.ensure_ccw().open_coords();
    pts.dedup_by(|a, b| points_equal(*a, *b));
    let n = pts.len();
    let mut out: Vec<Coord> = Vec::new();

    for i in 0..n {
        let prev = pts[(i + n - 1) % n];
        let cur = pts[i];
        let next = pts[(i + 1) % n];
        let (Some(n0), Some(n1)) = (left_normal(prev, cur), left_normal(cur, next)) else {
            continue;
        };
        // CCW ring: left normal points inward. Outward offset uses the opposite.
        if options.join == JoinStyle::Mitre {
            let Some(m) = mitre_point(prev, cur, next, distance, options.mitre_limit) else {
                return Err(OverlayError::Unsupported {
                    reason: "corner exceeds the mitre limit".into(),
                });
            };
            out.push(m);
        } else {
            out.push(Coord::new(cur.x - n0.x * distance, cur.y - n0.y * distance));
            out.push(Coord::new(cur.x - n1.x * distance, cur.y - n1.y * distance));
        }
    }

    out.dedup_by(|a, b| points_equal(*a, *b));
    Ok(MultiPolygon::from_polygon(Polygon {
        exterior: LinearRing::new(out)?,
        holes: Vec::new(),
    }))
}

fn left_normal(a: Coord, b: Coord) -> Option<Coord> {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = dx.hypot(dy);
    if len == 0.0 || !len.is_finite() {
        None
    } else {
        Some(Coord::new(-dy / len, dx / len))
    }
}

fn mitre_point(prev: Coord, cur: Coord, next: Coord, distance: f64, limit: f64) -> Option<Coord> {
    let n0 = left_normal(prev, cur)?;
    let n1 = left_normal(cur, next)?;
    let outward = -distance;
    let p0 = Coord::new(cur.x + n0.x * outward, cur.y + n0.y * outward);
    let dir0 = Coord::new(cur.x - prev.x, cur.y - prev.y);
    let dir1 = Coord::new(next.x - cur.x, next.y - cur.y);
    let denom = dir0.x * dir1.y - dir0.y * dir1.x;
    if denom.abs() < 1e-18 {
        return Some(p0);
    }
    // Intersect offset lines.
    let a0 = Coord::new(prev.x + n0.x * outward, prev.y + n0.y * outward);
    let a1 = p0;
    let b0 = Coord::new(cur.x + n1.x * outward, cur.y + n1.y * outward);
    let b1 = Coord::new(next.x + n1.x * outward, next.y + n1.y * outward);
    let dax = a1.x - a0.x;
    let day = a1.y - a0.y;
    let dbx = b1.x - b0.x;
    let dby = b1.y - b0.y;
    let den = dax * dby - day * dbx;
    if den.abs() < 1e-18 {
        return Some(p0);
    }
    let t = ((b0.x - a0.x) * dby - (b0.y - a0.y) * dbx) / den;
    let m = Coord::new(a0.x + t * dax, a0.y + t * day);
    if dist(m, cur) > limit * distance.abs() {
        None
    } else {
        Some(m)
    }
}

/// Buffer a linestring as a stadium / capsule chain, then union.
pub fn buffer_linestring(
    points: &[Coord],
    distance: f64,
    options: BufferOptions,
) -> Result<MultiPolygon, OverlayError> {
    if distance <= 0.0 || !distance.is_finite() {
        return Err(OverlayError::InvalidGeometry {
            reason: "linestring buffer distance must be positive and finite".into(),
        });
    }
    if points.len() < 2 {
        return Err(OverlayError::TooFewVertices);
    }
    let segs = options.quadrant_segments.max(1);
    let round = options.cap == CapStyle::Round && options.join == JoinStyle::Round;
    if !round && points.len() > 2 {
        return Err(OverlayError::Unsupported {
            reason: "multi-segment line buffers need round caps and joins".into(),
        });
    }
    let mut pieces = Vec::new();
    for pair in points.windows(2) {
        pieces.push(if points_equal(pair[0], pair[1]) {
            disk(pair[0], distance, segs)?
        } else if options.cap == CapStyle::Round {
            round_capsule(pair[0], pair[1], distance, segs)?
        } else {
            capsule(pair[0], pair[1], distance, options.cap)?
        });
    }
    combine(&MultiPolygon::empty(), &pieces, distance)
}

/// Single segment with flat or square ends.
fn capsule(a: Coord, b: Coord, radius: f64, cap: CapStyle) -> Result<MultiPolygon, OverlayError> {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = dx.hypot(dy);
    let nx = -dy / len * radius;
    let ny = dx / len * radius;
    let (ex, ey) = if cap == CapStyle::Square {
        (dx / len * radius, dy / len * radius)
    } else {
        (0.0, 0.0)
    };
    Ok(MultiPolygon::from_polygon(Polygon::from_exterior(&[
        [a.x - nx - ex, a.y - ny - ey],
        [b.x - nx + ex, b.y - ny + ey],
        [b.x + nx + ex, b.y + ny + ey],
        [a.x + nx - ex, a.y + ny - ey],
    ])?))
}

fn disk(center: Coord, radius: f64, segs: usize) -> Result<MultiPolygon, OverlayError> {
    let n = (segs * 4).max(8);
    let mut pts = Vec::with_capacity(n);
    for i in 0..n {
        let ang = std::f64::consts::TAU * (i as f64) / (n as f64);
        pts.push([center.x + radius * ang.cos(), center.y + radius * ang.sin()]);
    }
    Ok(MultiPolygon::from_polygon(Polygon::from_exterior(&pts)?))
}
