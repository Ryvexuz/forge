//! Polygon buffer / offset.
//!
//! Positive distance expands a polygon; negative distance shrinks it.
//! Construction offsets every edge, joins corners, then dissolves the
//! resulting coverage with the overlay union so self-intersections collapse.

use super::boolean::union;
use super::geom::{Coord, LinearRing, MultiPolygon, OverlayError, Polygon, normalize_multi};
use super::predicates::{dist, points_equal};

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

    let segs = options.quadrant_segments.max(1);
    let mut pieces = Vec::new();
    for poly in &geom.polygons {
        pieces.push(buffer_polygon(poly, distance, segs, options)?);
    }
    let mut acc = MultiPolygon::empty();
    for piece in pieces {
        acc = union(&acc, &piece)?;
    }
    if distance < 0.0 {
        // Negative buffer of a polygon is the original minus the exterior offset
        // already handled per polygon. Union of empty pieces stays empty.
    }
    Ok(acc)
}

fn buffer_polygon(
    poly: &Polygon,
    distance: f64,
    segs: usize,
    options: BufferOptions,
) -> Result<MultiPolygon, OverlayError> {
    if distance > 0.0 {
        let grown = offset_ring(&poly.exterior, distance, segs, options)?;
        let mut holes = Vec::new();
        for hole in &poly.holes {
            match offset_ring(hole, -distance, segs, options) {
                Ok(shrunk) if shrunk.area() > 0.0 => {
                    if let Some(p) = shrunk.polygons.first() {
                        holes.push(p.exterior.ensure_cw());
                    }
                }
                _ => {}
            }
        }
        let mut out = grown;
        if let Some(p) = out.polygons.first_mut() {
            p.holes = holes;
        }
        Ok(out)
    } else {
        let shrunk = offset_ring(&poly.exterior, distance, segs, options)?;
        if shrunk.is_empty() {
            return Ok(MultiPolygon::empty());
        }
        let mut result = shrunk;
        for hole in &poly.holes {
            let grown_hole = offset_ring(hole, -distance, segs, options)?;
            result = super::boolean::difference(&result, &grown_hole)?;
        }
        Ok(result)
    }
}

fn offset_ring(
    ring: &LinearRing,
    distance: f64,
    segs: usize,
    options: BufferOptions,
) -> Result<MultiPolygon, OverlayError> {
    let pts = ring.open_coords();
    if pts.len() < 3 {
        return Ok(MultiPolygon::empty());
    }
    let ccw = ring.ensure_ccw();
    let pts = ccw.open_coords();
    let n = pts.len();
    let mut out = Vec::new();

    for i in 0..n {
        let prev = pts[(i + n - 1) % n];
        let cur = pts[i];
        let next = pts[(i + 1) % n];
        let Some(n0) = left_normal(prev, cur) else {
            continue;
        };
        let Some(n1) = left_normal(cur, next) else {
            continue;
        };
        // CCW ring: left normal points inward. Outward offset uses the opposite.
        let outward = -distance;
        let p0 = Coord::new(cur.x + n0.x * outward, cur.y + n0.y * outward);
        let p1 = Coord::new(cur.x + n1.x * outward, cur.y + n1.y * outward);
        if distance < 0.0 {
            // Inward offsets meet at the intersection of adjacent offset lines.
            // Round joins do not arc around the original convex corner.
            if let Some(m) = mitre_point(prev, cur, next, distance, 1.0e9) {
                if out.last().copied() != Some(m) {
                    out.push(m);
                }
            } else if out.last().copied() != Some(p0) {
                out.push(p0);
                out.push(p1);
            }
            continue;
        }
        match options.join {
            JoinStyle::Round => {
                append_round_join(&mut out, cur, p0, p1, distance.abs(), segs, true);
            }
            JoinStyle::Bevel => {
                if out.last().copied() != Some(p0) {
                    out.push(p0);
                }
                out.push(p1);
            }
            JoinStyle::Mitre => {
                if let Some(m) = mitre_point(prev, cur, next, distance, options.mitre_limit) {
                    if out.last().copied() != Some(m) {
                        out.push(m);
                    }
                } else {
                    if out.last().copied() != Some(p0) {
                        out.push(p0);
                    }
                    out.push(p1);
                }
            }
        }
    }

    if out.len() < 3 {
        return Ok(MultiPolygon::empty());
    }
    let ring = LinearRing::new(out)?;
    let poly = Polygon {
        exterior: ring.ensure_ccw(),
        holes: Vec::new(),
    };
    if poly.area() <= 0.0 {
        return Ok(MultiPolygon::empty());
    }
    // Offset rings can self-intersect; repair with make_valid / unary union of the ring.
    let repaired = super::validity::make_valid(&MultiPolygon::from_polygon(poly))?;
    if distance < 0.0 {
        let original = MultiPolygon::from_polygon(Polygon {
            exterior: ring_ccw_copy(&ccw),
            holes: Vec::new(),
        });
        super::boolean::intersection(&original, &repaired)
    } else {
        Ok(repaired)
    }
}

fn ring_ccw_copy(ring: &LinearRing) -> LinearRing {
    ring.ensure_ccw()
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

fn append_round_join(
    out: &mut Vec<Coord>,
    center: Coord,
    from: Coord,
    to: Coord,
    radius: f64,
    segs: usize,
    expanding: bool,
) {
    if out.last().copied() != Some(from) {
        out.push(from);
    }
    if points_equal(from, to) {
        return;
    }
    let a0 = (from.y - center.y).atan2(from.x - center.x);
    let mut a1 = (to.y - center.y).atan2(to.x - center.x);
    let mut delta = a1 - a0;
    if expanding {
        while delta <= 0.0 {
            delta += std::f64::consts::TAU;
        }
    } else {
        while delta >= 0.0 {
            delta -= std::f64::consts::TAU;
        }
    }
    let steps = ((delta.abs() / std::f64::consts::FRAC_PI_2) * segs as f64)
        .ceil()
        .max(1.0) as usize;
    for i in 1..steps {
        let t = i as f64 / steps as f64;
        let ang = a0 + delta * t;
        out.push(Coord::new(
            center.x + radius * ang.cos(),
            center.y + radius * ang.sin(),
        ));
    }
    out.push(to);
    let _ = a1;
    a1 = a0;
    let _ = a1;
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
    let mut acc = MultiPolygon::empty();
    for pair in points.windows(2) {
        let piece = capsule(pair[0], pair[1], distance, segs, options.cap)?;
        acc = union(&acc, &piece)?;
    }
    Ok(acc)
}

fn capsule(
    a: Coord,
    b: Coord,
    radius: f64,
    segs: usize,
    cap: CapStyle,
) -> Result<MultiPolygon, OverlayError> {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = dx.hypot(dy);
    if len == 0.0 {
        return disk(a, radius, segs);
    }
    let nx = -dy / len * radius;
    let ny = dx / len * radius;
    let mut pts = Vec::new();
    pts.push(Coord::new(a.x + nx, a.y + ny));
    pts.push(Coord::new(b.x + nx, b.y + ny));
    match cap {
        CapStyle::Round => append_round_join(
            &mut pts,
            b,
            Coord::new(b.x + nx, b.y + ny),
            Coord::new(b.x - nx, b.y - ny),
            radius,
            segs,
            true,
        ),
        CapStyle::Square => {
            let ex = dx / len * radius;
            let ey = dy / len * radius;
            pts.push(Coord::new(b.x + nx + ex, b.y + ny + ey));
            pts.push(Coord::new(b.x - nx + ex, b.y - ny + ey));
        }
        CapStyle::Flat => {
            pts.push(Coord::new(b.x - nx, b.y - ny));
        }
    }
    pts.push(Coord::new(a.x - nx, a.y - ny));
    match cap {
        CapStyle::Round => append_round_join(
            &mut pts,
            a,
            Coord::new(a.x - nx, a.y - ny),
            Coord::new(a.x + nx, a.y + ny),
            radius,
            segs,
            true,
        ),
        CapStyle::Square => {
            let ex = dx / len * radius;
            let ey = dy / len * radius;
            pts.push(Coord::new(a.x - nx - ex, a.y - ny - ey));
            pts.push(Coord::new(a.x + nx - ex, a.y + ny - ey));
        }
        CapStyle::Flat => {}
    }
    let poly = Polygon::from_exterior(&pts.iter().map(|c| c.as_array()).collect::<Vec<_>>())?;
    Ok(MultiPolygon::from_polygon(poly))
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
