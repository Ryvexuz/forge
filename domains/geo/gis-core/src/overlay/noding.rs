//! Split overlay edges at every proper crossing, T-junction and overlap.

use super::geom::Coord;
use super::predicates::{self, SegmentHit, dist2, on_segment, points_equal};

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
                    splits[i].push(edges[j].a);
                    splits[i].push(edges[j].b);
                    splits[j].push(edges[i].a);
                    splits[j].push(edges[i].b);
                }
            }
        }
    }

    let snap = snap_tolerance(edges);
    let mut noded = Vec::new();
    for (edge, mut pts) in edges.iter().zip(splits) {
        pts.retain(|p| {
            on_segment(edge.a, edge.b, *p) || points_equal(*p, edge.a) || points_equal(*p, edge.b)
        });
        for p in &mut pts {
            if !points_equal(*p, edge.a) && !points_equal(*p, edge.b) {
                *p = snap_coord(*p, snap);
            }
        }
        pts.sort_by(|p, q| {
            dist2(edge.a, *p)
                .total_cmp(&dist2(edge.a, *q))
                .then(p.x.total_cmp(&q.x))
                .then(p.y.total_cmp(&q.y))
        });
        pts.dedup_by(|a, b| points_equal(*a, *b) || dist2(*a, *b) <= snap * snap);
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

fn snap_tolerance(edges: &[Edge]) -> f64 {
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

fn snap_coord(p: Coord, snap: f64) -> Coord {
    Coord {
        x: (p.x / snap).round() * snap,
        y: (p.y / snap).round() * snap,
    }
}
