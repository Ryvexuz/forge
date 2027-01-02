//! Boolean overlay via a noded planar arrangement and face classification.

use std::collections::{HashMap, HashSet};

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

    select_faces(&node_edges(&edges), |sample| {
        let in_a = a.contains_point(sample);
        let in_b = b.contains_point(sample);
        match op {
            BooleanOp::Union => in_a || in_b,
            BooleanOp::Intersection => in_a && in_b,
            BooleanOp::Difference => in_a && !in_b,
            BooleanOp::SymmetricDifference => in_a != in_b,
        }
    })
}

/// Dissolve the arrangement faces of `noded` whose interior point passes `keep`.
pub(super) fn select_faces(
    noded: &[Edge],
    keep: impl Fn(Coord) -> bool,
) -> Result<MultiPolygon, OverlayError> {
    let faces = nest_cycles(extract_faces(noded));
    let kept = faces
        .into_iter()
        .filter(|poly| sample_in_polygon(poly).is_some_and(&keep))
        .collect();
    dissolve_polygons(kept)
}

/// Merge faces into shells and holes by dropping the edges they share.
fn dissolve_polygons(polys: Vec<Polygon>) -> Result<MultiPolygon, OverlayError> {
    let mut directed: HashMap<(VKey, VKey), (Coord, Coord, i32)> = HashMap::new();
    for poly in &polys {
        for ring in poly.rings() {
            let pts = ring.closed_coords();
            for pair in pts.windows(2) {
                if points_equal(pair[0], pair[1]) {
                    continue;
                }
                let key = (vkey(pair[0]), vkey(pair[1]));
                directed
                    .entry(key)
                    .and_modify(|e| e.2 += 1)
                    .or_insert((pair[0], pair[1], 1));
            }
        }
    }

    let mut boundary = Vec::new();
    for ((ka, kb), (a, b, count)) in &directed {
        let reverse = directed.get(&(*kb, *ka)).map(|e| e.2).unwrap_or(0);
        if count - reverse > 0 {
            boundary.push((*a, *b));
        }
    }
    // Hash iteration order is random; the result must not be.
    boundary.sort_by(|p, q| {
        p.0.x
            .total_cmp(&q.0.x)
            .then(p.0.y.total_cmp(&q.0.y))
            .then(p.1.x.total_cmp(&q.1.x))
            .then(p.1.y.total_cmp(&q.1.y))
    });
    nest_oriented_rings(trace_rings(&boundary)?)
}

/// Walk directed boundary edges, interior on the left. At a vertex with several
/// exits take the first one clockwise from the way back, which stays on the same
/// piece of interior. Rings that revisit a vertex are split there.
fn trace_rings(boundary: &[(Coord, Coord)]) -> Result<Vec<Vec<Coord>>, OverlayError> {
    let mut exits: HashMap<VKey, Vec<usize>> = HashMap::new();
    for (i, &(a, _)) in boundary.iter().enumerate() {
        exits.entry(vkey(a)).or_default().push(i);
    }
    let open = || OverlayError::Unsupported {
        reason: "overlay boundary does not close".into(),
    };
    let mut used = HashSet::new();
    let mut rings = Vec::new();
    for start in 0..boundary.len() {
        if used.contains(&start) {
            continue;
        }
        let mut walk = Vec::new();
        let mut edge = start;
        loop {
            if !used.insert(edge) {
                return Err(open());
            }
            let (prev, cur) = boundary[edge];
            walk.push(prev);
            let back = angle(cur, prev);
            let turn = |i: &usize| {
                let delta = (back - angle(cur, boundary[*i].1)).rem_euclid(std::f64::consts::TAU);
                if delta == 0.0 {
                    std::f64::consts::TAU
                } else {
                    delta
                }
            };
            edge = exits
                .get(&vkey(cur))
                .and_then(|out| {
                    out.iter()
                        .copied()
                        .min_by(|a, b| turn(a).total_cmp(&turn(b)))
                })
                .ok_or_else(open)?;
            if edge == start {
                break;
            }
        }
        split_at_repeats(walk, &mut rings);
    }
    Ok(rings)
}

fn split_at_repeats(walk: Vec<Coord>, rings: &mut Vec<Vec<Coord>>) {
    let mut stack: Vec<Coord> = Vec::new();
    let mut seen: HashMap<VKey, usize> = HashMap::new();
    for p in walk {
        if let Some(&at) = seen.get(&vkey(p)) {
            rings.push(stack[at..].to_vec());
            for q in stack.drain(at + 1..) {
                seen.remove(&vkey(q));
            }
        } else {
            seen.insert(vkey(p), stack.len());
            stack.push(p);
        }
    }
    rings.push(stack);
    rings.retain(|r| r.len() >= 3);
}

fn nest_oriented_rings(rings: Vec<Vec<Coord>>) -> Result<MultiPolygon, OverlayError> {
    let mut exteriors = Vec::new();
    let mut holes = Vec::new();
    for ring in rings {
        let area = signed_area_coords(&ring);
        if area.abs() <= 1e-18 {
            continue;
        }
        if area > 0.0 {
            exteriors.push(Polygon {
                exterior: LinearRing {
                    coords: close_ring(ring),
                },
                holes: Vec::new(),
            });
        } else {
            holes.push(LinearRing {
                coords: close_ring(ring),
            });
        }
    }
    exteriors.sort_by(|a, b| b.area().total_cmp(&a.area()));
    for hole in holes {
        let sample = hole.open_coords().first().copied();
        let Some(sample) = sample else {
            continue;
        };
        // Use a point just inside the hole ring.
        let hole_poly = Polygon {
            exterior: hole.ensure_ccw(),
            holes: Vec::new(),
        };
        let probe = interior_point(&hole_poly).unwrap_or(sample);
        let hole_area = hole_poly.area();
        let mut placed = false;
        for exterior in exteriors.iter_mut().rev() {
            if exterior.exterior.signed_area().abs() < hole_area {
                continue;
            }
            let shell = MultiPolygon::from_polygon(Polygon {
                exterior: exterior.exterior.clone(),
                holes: Vec::new(),
            });
            let ring_inside = hole
                .open_coords()
                .iter()
                .all(|&c| shell.contains_point(c) || shell.on_boundary(c));
            if ring_inside && (shell.contains_point(probe) || shell.on_boundary(probe)) {
                exterior.holes.push(hole.ensure_cw());
                placed = true;
                break;
            }
        }
        if !placed {
            return Err(OverlayError::Unsupported {
                reason: "overlay hole has no containing shell".into(),
            });
        }
    }
    Ok(MultiPolygon {
        polygons: exteriors,
    })
}

fn nest_cycles(faces: Vec<Vec<Coord>>) -> Vec<Polygon> {
    let mut cycles: Vec<(f64, Polygon)> = Vec::new();
    for face in faces {
        if face.len() < 3 {
            continue;
        }
        let area = signed_area_coords(&face);
        // Clockwise walks from the arrangement are the unbounded face.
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
    let mp = MultiPolygon::from_polygon(poly.clone());
    let mut candidates = Vec::new();
    if let Some(p) = interior_point(poly) {
        candidates.push(p);
    }
    if let Some(p) = interior_point(&Polygon {
        exterior: poly.exterior.clone(),
        holes: Vec::new(),
    }) {
        candidates.push(p);
    }
    for pair in poly.exterior.closed_coords().windows(2) {
        let mid = Coord::new((pair[0].x + pair[1].x) * 0.5, (pair[0].y + pair[1].y) * 0.5);
        let dx = pair[1].x - pair[0].x;
        let dy = pair[1].y - pair[0].y;
        let len = dx.hypot(dy);
        if len == 0.0 {
            continue;
        }
        for scale in [1e-6, 1e-4, 1e-3, 1e-2, 5e-2] {
            candidates.push(Coord::new(
                mid.x - dy / len * scale * len,
                mid.y + dx / len * scale * len,
            ));
        }
    }
    candidates
        .into_iter()
        .find(|&p| mp.contains_point(p) && !mp.on_boundary(p))
}

pub(super) fn collect_edges(geom: &MultiPolygon, source: u8, out: &mut Vec<Edge>) {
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

pub(super) fn extract_faces(edges: &[Edge]) -> Vec<Vec<Coord>> {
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
