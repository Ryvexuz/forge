//! Polygon validity and a conservative make-valid repair.

use super::boolean::{BooleanOp, overlay, union};
use super::geom::{MultiPolygon, OverlayError, Polygon, normalize_multi, ring_self_intersects};
use super::noding::{Edge, node_edges};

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
    if geom.polygons.is_empty() {
        return Validity::ok();
    }
    for (pi, poly) in geom.polygons.iter().enumerate() {
        if poly.exterior.open_coords().len() < 3 {
            return Validity::fail(format!("polygon {pi} exterior has fewer than 3 vertices"));
        }
        if poly.exterior.signed_area().abs() == 0.0 {
            return Validity::fail(format!("polygon {pi} exterior has zero area"));
        }
        if ring_self_intersects(&poly.exterior) {
            return Validity::fail(format!("polygon {pi} exterior self-intersects"));
        }
        for (hi, hole) in poly.holes.iter().enumerate() {
            if hole.open_coords().len() < 3 {
                return Validity::fail(format!("polygon {pi} hole {hi} has fewer than 3 vertices"));
            }
            if ring_self_intersects(hole) {
                return Validity::fail(format!("polygon {pi} hole {hi} self-intersects"));
            }
            let hole_mp = MultiPolygon::from_polygon(Polygon {
                exterior: hole.ensure_ccw(),
                holes: Vec::new(),
            });
            let shell = MultiPolygon::from_polygon(Polygon {
                exterior: poly.exterior.clone(),
                holes: Vec::new(),
            });
            if !super::topology::contains(&shell, &hole_mp) {
                return Validity::fail(format!("polygon {pi} hole {hi} is outside the exterior"));
            }
        }
        for c in &poly.exterior.coords {
            if !c.is_finite() {
                return Validity::fail(format!("polygon {pi} has a non-finite coordinate"));
            }
        }
    }
    Validity::ok()
}

/// Repair invalid polygonal input by noding every ring and extracting positive-area faces.
pub fn make_valid(geom: &MultiPolygon) -> Result<MultiPolygon, OverlayError> {
    if is_valid(geom).valid {
        return normalize_multi(geom);
    }
    let mut edges = Vec::new();
    for poly in &geom.polygons {
        for ring in poly.rings() {
            for pair in ring.closed_coords().windows(2) {
                if pair[0] != pair[1] {
                    edges.push(Edge {
                        a: pair[0],
                        b: pair[1],
                        source: 0,
                    });
                }
            }
        }
    }
    if edges.is_empty() {
        return Ok(MultiPolygon::empty());
    }
    let noded = node_edges(&edges);
    // Rebuild by overlaying the original (possibly invalid) coverage with itself
    // after noding: union of reconstructed simple rings from noded edges.
    let rebuilt = faces_from_noded(&noded);
    let mut acc = MultiPolygon::empty();
    for face in rebuilt {
        acc = union(&acc, &MultiPolygon::from_polygon(face))?;
    }
    // Drop holes that were originally holes: difference with hole interiors.
    let mut result = acc;
    for poly in &geom.polygons {
        for hole in &poly.holes {
            if hole.open_coords().len() >= 3 && hole.signed_area().abs() > 0.0 {
                let hole_poly = MultiPolygon::from_polygon(Polygon {
                    exterior: hole.ensure_ccw(),
                    holes: Vec::new(),
                });
                result = overlay(&result, &hole_poly, BooleanOp::Difference)?;
            }
        }
    }
    Ok(result)
}

fn faces_from_noded(noded: &[Edge]) -> Vec<Polygon> {
    // Use a self-union of tiny? Simpler: walk unique edges as a multipolygon of
    // independent rings is wrong. Reuse overlay by converting noded edges back
    // into a single even-odd coverage via successive unions of segment buffers
    // is too heavy. Instead, reconstruct rings greedily.
    let mut unused: Vec<(super::geom::Coord, super::geom::Coord)> =
        noded.iter().map(|e| (e.a, e.b)).collect();
    let mut faces = Vec::new();
    while let Some((start_a, start_b)) = unused.pop() {
        let mut ring = vec![start_a, start_b];
        let mut guard = 0;
        loop {
            guard += 1;
            if guard > noded.len() + 2 {
                break;
            }
            let cur = *ring.last().unwrap();
            if cur == ring[0] && ring.len() > 3 {
                ring.pop();
                break;
            }
            let mut found = None;
            for (i, (a, b)) in unused.iter().enumerate() {
                if *a == cur {
                    found = Some((i, *b));
                    break;
                }
                if *b == cur {
                    found = Some((i, *a));
                    break;
                }
            }
            let Some((idx, next)) = found else {
                break;
            };
            unused.swap_remove(idx);
            ring.push(next);
        }
        if ring.len() >= 3
            && let Ok(poly) =
                Polygon::from_exterior(&ring.iter().map(|c| c.as_array()).collect::<Vec<_>>())
            && poly.area() > 0.0
        {
            faces.push(poly);
        }
    }
    faces
}
