//! Boolean overlay via a noded planar arrangement and face classification.

use std::collections::HashMap;

use super::geom::{
    Coord, LinearRing, MultiPolygon, OverlayError, Polygon, interior_point, normalize_multi,
    signed_area_coords,
};
use super::noding::{Edge, node_edges};
use super::predicates::points_equal;

/// Overlay operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BooleanOp {
    Union,
    Intersection,
    Difference,
    SymmetricDifference,
}

pub fn union(a: &MultiPolygon, b: &MultiPolygon) -> Result<MultiPolygon, OverlayError> {
    overlay(a, b, BooleanOp::Union)
}

pub fn intersection(a: &MultiPolygon, b: &MultiPolygon) -> Result<MultiPolygon, OverlayError> {
    overlay(a, b, BooleanOp::Intersection)
}

pub fn difference(a: &MultiPolygon, b: &MultiPolygon) -> Result<MultiPolygon, OverlayError> {
    overlay(a, b, BooleanOp::Difference)
}

pub fn symmetric_difference(
    a: &MultiPolygon,
    b: &MultiPolygon,
) -> Result<MultiPolygon, OverlayError> {
    overlay(a, b, BooleanOp::SymmetricDifference)
}

pub fn overlay(
    a: &MultiPolygon,
    b: &MultiPolygon,
    op: BooleanOp,
) -> Result<MultiPolygon, OverlayError> {
    let a = normalize_multi(a)?;
    let b = normalize_multi(b)?;

    if a.is_empty() && b.is_empty() {
        return Ok(MultiPolygon::empty());
    }
    match op {
        BooleanOp::Union if a.is_empty() => return Ok(b),
        BooleanOp::Union if b.is_empty() => return Ok(a),
        BooleanOp::Intersection if a.is_empty() || b.is_empty() => {
            return Ok(MultiPolygon::empty());
        }
        BooleanOp::Difference if a.is_empty() => return Ok(MultiPolygon::empty()),
        BooleanOp::Difference if b.is_empty() => return Ok(a),
        BooleanOp::SymmetricDifference if a.is_empty() => return Ok(b),
        BooleanOp::SymmetricDifference if b.is_empty() => return Ok(a),
        _ => {}
    }

    let mut edges = Vec::new();
    collect_edges(&a, 0, &mut edges);
    collect_edges(&b, 1, &mut edges);
    if edges.is_empty() {
        return Ok(MultiPolygon::empty());
    }

    let noded = node_edges(&edges);
    let faces = nest_cycles(extract_faces(&noded));
    let mut kept = Vec::new();
    for poly in faces {
        let Some(sample) = sample_in_polygon(&poly) else {
            continue;
        };
        let in_a = a.contains_point(sample);
        let in_b = b.contains_point(sample);
        let keep = match op {
            BooleanOp::Union => in_a || in_b,
            BooleanOp::Intersection => in_a && in_b,
            BooleanOp::Difference => in_a && !in_b,
            BooleanOp::SymmetricDifference => in_a != in_b,
        };
        if keep {
            kept.push(poly);
        }
    }

    Ok(MultiPolygon { polygons: kept })
}

fn nest_cycles(faces: Vec<Vec<Coord>>) -> Vec<Polygon> {
    let mut cycles: Vec<(f64, Polygon)> = Vec::new();
    for face in faces {
        if face.len() < 3 {
            continue;
        }
        let area = signed_area_coords(&face);
        if area <= 1e-18 {
            continue;
        }
        cycles.push((
            area,
            Polygon {
                exterior: LinearRing {
                    coords: close_ring(face),
                },
                holes: Vec::new(),
            },
        ));
    }
    cycles.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut nested: Vec<Polygon> = Vec::new();
    for (_, cycle) in cycles {
        let Some(sample) = interior_point(&cycle) else {
            continue;
        };
        for parent in nested.iter_mut().rev() {
            let parent_mp = MultiPolygon::from_polygon(Polygon {
                exterior: parent.exterior.clone(),
                holes: Vec::new(),
            });
            if parent_mp.contains_point(sample) {
                parent.holes.push(cycle.exterior.ensure_cw());
                break;
            }
        }
        // Keep every bounded cycle as its own face. Nested cycles also become
        // holes of the containing ring so the annulus is classified separately
        // from the island.
        nested.push(cycle);
    }
    nested
}

fn sample_in_polygon(poly: &Polygon) -> Option<Coord> {
    if let Some(p) = interior_point(poly) {
        let mp = MultiPolygon::from_polygon(poly.clone());
        if mp.contains_point(p) && !mp.on_boundary(p) {
            return Some(p);
        }
    }
    interior_point(&Polygon {
        exterior: poly.exterior.clone(),
        holes: Vec::new(),
    })
    .and_then(|p| {
        let mp = MultiPolygon::from_polygon(poly.clone());
        if mp.contains_point(p) {
            Some(p)
        } else {
            // Fall back to a point just inside an exterior edge, skipping holes.
            for pair in poly.exterior.closed_coords().windows(2) {
                let mid = Coord::new((pair[0].x + pair[1].x) * 0.5, (pair[0].y + pair[1].y) * 0.5);
                let dx = pair[1].x - pair[0].x;
                let dy = pair[1].y - pair[0].y;
                let len = dx.hypot(dy);
                if len == 0.0 {
                    continue;
                }
                let cand = Coord::new(mid.x - dy / len * 1e-6 * len, mid.y + dx / len * 1e-6 * len);
                if mp.contains_point(cand) {
                    return Some(cand);
                }
            }
            None
        }
    })
}

fn collect_edges(geom: &MultiPolygon, source: u8, out: &mut Vec<Edge>) {
    for poly in &geom.polygons {
        for ring in poly.rings() {
            for (a, b) in ring.closed_coords().windows(2).map(|w| (w[0], w[1])) {
                if !points_equal(a, b) {
                    out.push(Edge { a, b, source });
                }
            }
        }
    }
}

fn close_ring(mut pts: Vec<Coord>) -> Vec<Coord> {
    if let Some(&first) = pts.first()
        && pts.last().copied() != Some(first)
    {
        pts.push(first);
    }
    pts
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct VKey {
    x: u64,
    y: u64,
}

fn vkey(c: Coord) -> VKey {
    VKey {
        x: c.x.to_bits(),
        y: c.y.to_bits(),
    }
}

fn extract_faces(edges: &[Edge]) -> Vec<Vec<Coord>> {
    let mut adj: HashMap<VKey, Vec<(Coord, Coord)>> = HashMap::new();
    let mut coords: HashMap<VKey, Coord> = HashMap::new();
    for e in edges {
        let ka = vkey(e.a);
        let kb = vkey(e.b);
        coords.insert(ka, e.a);
        coords.insert(kb, e.b);
        adj.entry(ka).or_default().push((e.a, e.b));
        adj.entry(kb).or_default().push((e.b, e.a));
    }

    for outs in adj.values_mut() {
        outs.sort_by(|p, q| angle(p.0, p.1).total_cmp(&angle(q.0, q.1)));
        outs.dedup_by(|a, b| points_equal(a.1, b.1));
    }

    let mut used: HashMap<(VKey, VKey), bool> = HashMap::new();
    for e in edges {
        used.insert((vkey(e.a), vkey(e.b)), false);
        used.insert((vkey(e.b), vkey(e.a)), false);
    }

    let mut faces = Vec::new();
    let starts: Vec<(Coord, Coord)> = edges
        .iter()
        .flat_map(|e| [(e.a, e.b), (e.b, e.a)])
        .collect();
    for (start_a, start_b) in starts {
        let key = (vkey(start_a), vkey(start_b));
        if used.get(&key).copied().unwrap_or(true) {
            continue;
        }
        let mut face = Vec::new();
        let mut cur_a = start_a;
        let mut cur_b = start_b;
        let mut guard = 0;
        loop {
            guard += 1;
            if guard > edges.len() * 4 + 8 {
                break;
            }
            used.insert((vkey(cur_a), vkey(cur_b)), true);
            face.push(cur_a);
            let next = next_left(cur_a, cur_b, &adj);
            let Some(nxt) = next else {
                break;
            };
            cur_a = cur_b;
            cur_b = nxt;
            if points_equal(cur_a, start_a) && points_equal(cur_b, start_b) {
                break;
            }
        }
        if face.len() >= 3 {
            faces.push(face);
        }
    }
    faces
}

fn angle(a: Coord, b: Coord) -> f64 {
    (b.y - a.y).atan2(b.x - a.x)
}

fn next_left(prev: Coord, cur: Coord, adj: &HashMap<VKey, Vec<(Coord, Coord)>>) -> Option<Coord> {
    let outs = adj.get(&vkey(cur))?;
    if outs.is_empty() {
        return None;
    }
    // Incoming direction is prev -> cur. Reverse it to cur -> prev, then take
    // the next clockwise outgoing edge so the walk keeps the face on the left.
    let back = angle(cur, prev);
    let mut best: Option<(f64, Coord)> = None;
    for &(_, dest) in outs {
        if points_equal(dest, prev) && outs.len() > 1 {
            continue;
        }
        let ang = angle(cur, dest);
        let mut delta = back - ang;
        while delta <= 0.0 {
            delta += std::f64::consts::TAU;
        }
        while delta > std::f64::consts::TAU {
            delta -= std::f64::consts::TAU;
        }
        match best {
            None => best = Some((delta, dest)),
            Some((best_delta, _)) if delta < best_delta => best = Some((delta, dest)),
            _ => {}
        }
    }
    best.map(|(_, d)| d).or_else(|| {
        outs.iter()
            .find(|(_, d)| points_equal(*d, prev))
            .map(|(_, d)| *d)
    })
}
