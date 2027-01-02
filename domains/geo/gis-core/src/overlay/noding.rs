//! Split overlay edges at every proper crossing, T-junction and overlap.

use super::geom::Coord;
use super::predicates::{self, SegmentHit, dist, dist2, points_equal};

#[derive(Debug, Clone, Copy)]
pub struct Edge {
    pub a: Coord,
    pub b: Coord,
    /// 0 = subject, 1 = clip.
    pub source: u8,
}

pub fn node_edges(edges: &[Edge]) -> Vec<Edge> {
    let mut splits: Vec<Vec<Coord>> = edges.iter().map(|e| vec![e.a, e.b]).collect();

    for i in 0..edges.len() {
        for j in (i + 1)..edges.len() {
            match predicates::segment_intersection(edges[i].a, edges[i].b, edges[j].a, edges[j].b) {
                SegmentHit::None => {}
                SegmentHit::Point(p) => {
                    splits[i].push(p);
                    splits[j].push(p);
                }
                SegmentHit::Overlap { start, end } => {
                    splits[i].push(start);
                    splits[i].push(end);
                    splits[j].push(start);
                    splits[j].push(end);
                    if predicates::on_segment(edges[i].a, edges[i].b, edges[j].a) {
                        splits[i].push(edges[j].a);
                    }
                    if predicates::on_segment(edges[i].a, edges[i].b, edges[j].b) {
                        splits[i].push(edges[j].b);
                    }
                    if predicates::on_segment(edges[j].a, edges[j].b, edges[i].a) {
                        splits[j].push(edges[i].a);
                    }
                    if predicates::on_segment(edges[j].a, edges[j].b, edges[i].b) {
                        splits[j].push(edges[i].b);
                    }
                }
            }
        }
    }

    let tol = snap_tolerance(edges);
    let mut universe = Vec::new();
    for pts in &splits {
        universe.extend(pts.iter().copied());
    }
    let reps = cluster_representatives(&universe, tol);

    let mut noded = Vec::new();
    for (edge, pts) in edges.iter().zip(splits) {
        let mut pts: Vec<Coord> = pts.into_iter().map(|p| canonical(p, &reps, tol)).collect();
        pts.sort_by(|p, q| {
            dist2(edge.a, *p)
                .total_cmp(&dist2(edge.a, *q))
                .then(p.x.total_cmp(&q.x))
                .then(p.y.total_cmp(&q.y))
        });
        pts.dedup_by(|a, b| points_equal(*a, *b) || dist(*a, *b) <= tol);
        for pair in pts.windows(2) {
            if !points_equal(pair[0], pair[1]) {
                noded.push(Edge {
                    a: pair[0],
                    b: pair[1],
                    source: edge.source,
                });
            }
        }
    }
    noded
}

pub fn snap_tolerance(edges: &[Edge]) -> f64 {
    let mut scale: f64 = 1.0;
    for e in edges {
        scale = scale
            .max(e.a.x.abs())
            .max(e.a.y.abs())
            .max(e.b.x.abs())
            .max(e.b.y.abs());
    }
    (scale * 1e-12).max(1e-15)
}

fn cluster_representatives(pts: &[Coord], tol: f64) -> Vec<Coord> {
    let mut reps: Vec<Coord> = Vec::new();
    for &p in pts {
        if !reps.iter().any(|&r| dist(r, p) <= tol) {
            reps.push(p);
        }
    }
    reps
}

fn canonical(p: Coord, reps: &[Coord], tol: f64) -> Coord {
    reps.iter()
        .copied()
        .find(|&r| dist(r, p) <= tol)
        .unwrap_or(p)
}
