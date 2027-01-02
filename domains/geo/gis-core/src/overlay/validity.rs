//! Polygon validity and a conservative make-valid repair.

use std::collections::{HashMap, HashSet};

use super::boolean::{collect_edges, extract_faces, intersection, select_faces};
use super::geom::{
    Coord, LinearRing, MultiPolygon, OverlayError, Polygon, normalize_multi, ring_self_intersects,
    signed_area_coords,
};
use super::noding::{Edge, node_edges};
use super::predicates::{SegmentHit, points_equal, segment_intersection};

/// Validity report for a multipolygon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Validity {
    pub valid: bool,
    pub reason: Option<String>,
}

impl Validity {
    fn ok() -> Self {
        Self {
            valid: true,
            reason: None,
        }
    }

    fn fail(reason: impl Into<String>) -> Self {
        Self {
            valid: false,
            reason: Some(reason.into()),
        }
    }
}

pub fn is_valid(geom: &MultiPolygon) -> Validity {
    for (pi, poly) in geom.polygons.iter().enumerate() {
        if poly
            .rings()
            .any(|r| r.coords.iter().any(|c| !c.is_finite()))
        {
            return Validity::fail(format!("polygon {pi} has a non-finite coordinate"));
        }
        for (ri, ring) in poly.rings().enumerate() {
            let name = if ri == 0 {
                format!("polygon {pi} exterior")
            } else {
                format!("polygon {pi} hole {}", ri - 1)
            };
            if ring.open_coords().len() < 3 {
                return Validity::fail(format!("{name} has fewer than 3 vertices"));
            }
            if ring_self_intersects(ring) {
                return Validity::fail(format!("{name} self-intersects"));
            }
            if ring.signed_area() == 0.0 {
                return Validity::fail(format!("{name} has zero area"));
            }
        }
    }

    // No two rings anywhere may run along each other.
    let rings: Vec<&LinearRing> = geom.polygons.iter().flat_map(Polygon::rings).collect();
    for (i, a) in rings.iter().enumerate() {
        for b in &rings[i + 1..] {
            if rings_share_segment(a, b) {
                return Validity::fail("rings share an edge");
            }
        }
    }

    for (pi, poly) in geom.polygons.iter().enumerate() {
        let shell = simple(&poly.exterior);
        let holes: Vec<MultiPolygon> = poly.holes.iter().map(simple).collect();
        for (hi, hole) in holes.iter().enumerate() {
            if !super::topology::contains(&shell, hole) {
                return Validity::fail(format!("polygon {pi} hole {hi} is outside the exterior"));
            }
            if holes[..hi].iter().any(|other| interiors_meet(hole, other)) {
                return Validity::fail(format!("polygon {pi} holes overlap"));
            }
        }
        if touches_split_interior(poly) {
            return Validity::fail(format!("polygon {pi} interior is disconnected"));
        }
        let this = MultiPolygon::from_polygon(poly.clone());
        for other in &geom.polygons[..pi] {
            if interiors_meet(&this, &MultiPolygon::from_polygon(other.clone())) {
                return Validity::fail(format!("polygon {pi} overlaps another polygon"));
            }
        }
    }
    Validity::ok()
}

fn simple(ring: &LinearRing) -> MultiPolygon {
    MultiPolygon::from_polygon(Polygon {
        exterior: ring.ensure_ccw(),
        holes: Vec::new(),
    })
}

/// True when the shared area is more than rounding noise, or cannot be computed.
fn interiors_meet(a: &MultiPolygon, b: &MultiPolygon) -> bool {
    let noise = 1e-10 * a.area().min(b.area());
    intersection(a, b).map_or(true, |g| g.area() > noise)
}

fn rings_share_segment(a: &LinearRing, b: &LinearRing) -> bool {
    let b = b.closed_coords();
    a.closed_coords().windows(2).any(|p| {
        b.windows(2).any(|q| {
            matches!(
                segment_intersection(p[0], p[1], q[0], q[1]),
                SegmentHit::Overlap { .. }
            )
        })
    })
}

/// Rings of one polygon may touch at points, but a closed chain of touches
/// cuts the interior in two.
fn touches_split_interior(poly: &Polygon) -> bool {
    let rings: Vec<Vec<Coord>> = poly.rings().map(LinearRing::closed_coords).collect();
    let mut points: Vec<(Coord, Vec<usize>)> = Vec::new();
    for i in 0..rings.len() {
        for j in (i + 1)..rings.len() {
            for a in rings[i].windows(2) {
                for b in rings[j].windows(2) {
                    let SegmentHit::Point(p) = segment_intersection(a[0], a[1], b[0], b[1]) else {
                        continue;
                    };
                    let k = match points.iter().position(|(q, _)| points_equal(*q, p)) {
                        Some(k) => k,
                        None => {
                            points.push((p, Vec::new()));
                            points.len() - 1
                        }
                    };
                    for ring in [i, j] {
                        if !points[k].1.contains(&ring) {
                            points[k].1.push(ring);
                        }
                    }
                }
            }
        }
    }
    // Merge ring groups point by point; meeting the same group twice is a cycle.
    let mut group: Vec<usize> = (0..rings.len()).collect();
    for (_, members) in points {
        let mut joined: Vec<usize> = Vec::new();
        for ring in members {
            if joined.contains(&group[ring]) {
                return true;
            }
            joined.push(group[ring]);
        }
        for g in &mut group {
            if joined.contains(g) {
                *g = joined[0];
            }
        }
    }
    false
}

/// Repair invalid polygonal input from its noded linework, as GEOS does:
/// repeatedly peel off the outline of the remaining edges, then fill by
/// even-odd crossing of the peeled edges.
pub fn make_valid(geom: &MultiPolygon) -> Result<MultiPolygon, OverlayError> {
    if is_valid(geom).valid {
        return normalize_multi(geom);
    }
    let mut edges = Vec::new();
    for poly in &geom.polygons {
        for ring in poly.rings() {
            if ring.coords.iter().any(|c| !c.is_finite()) {
                return Err(OverlayError::InvalidGeometry {
                    reason: "non-finite coordinate".into(),
                });
            }
        }
    }
    collect_edges(geom, 0, &mut edges);
    if edges.is_empty() {
        return Ok(MultiPolygon::empty());
    }
    let mut noded = node_edges(&edges);
    let mut seen = HashSet::new();
    noded.retain(|e| seen.insert(edge_key(e.a, e.b)));

    let mut remaining = noded.clone();
    let mut peeled: Vec<Edge> = Vec::new();
    loop {
        // An outline edge has a bounded face on exactly one side.
        let mut sides = HashMap::new();
        for face in extract_faces(&remaining) {
            if signed_area_coords(&face) <= 0.0 {
                continue;
            }
            for i in 0..face.len() {
                *sides
                    .entry(edge_key(face[i], face[(i + 1) % face.len()]))
                    .or_insert(0) += 1;
            }
        }
        let (outline, rest): (Vec<Edge>, Vec<Edge>) = remaining
            .into_iter()
            .partition(|e| sides.get(&edge_key(e.a, e.b)) == Some(&1));
        if outline.is_empty() {
            break;
        }
        peeled.extend(outline);
        remaining = rest;
    }

    select_faces(&noded, |p| {
        let crossings = peeled
            .iter()
            .filter(|e| {
                (e.a.y > p.y) != (e.b.y > p.y)
                    && p.x < e.a.x + (p.y - e.a.y) / (e.b.y - e.a.y) * (e.b.x - e.a.x)
            })
            .count();
        crossings % 2 == 1
    })
}

fn edge_key(a: Coord, b: Coord) -> [u64; 4] {
    let (a, b) = if (a.x, a.y) <= (b.x, b.y) {
        (a, b)
    } else {
        (b, a)
    };
    [a.x, a.y, b.x, b.y].map(f64::to_bits)
}
