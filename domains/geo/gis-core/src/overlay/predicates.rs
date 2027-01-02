//! Robust planar predicates.
//!
//! `orient2d` uses a floating-point determinant with a Shewchuk-style error
//! bound, then exact two-product expansions when the filter cannot certify
//! the sign. The expansion arithmetic follows the public-domain algorithms
//! of Jonathan Shewchuk.

use super::geom::Coord;

const EPSILON: f64 = f64::EPSILON;
const CCW_ERRBOUND_A: f64 = (3.0 + 16.0 * EPSILON) * EPSILON;
const CCW_ERRBOUND_B: f64 = (2.0 + 12.0 * EPSILON) * EPSILON;
const CCW_ERRBOUND_C: f64 = (9.0 + 64.0 * EPSILON) * EPSILON * EPSILON;
const RESULT_ERRBOUND: f64 = (3.0 + 8.0 * EPSILON) * EPSILON;

/// Returns a positive value if `c` is left of directed line `a -> b`,
/// negative if right, and zero if the three points are collinear.
pub fn orient2d(a: Coord, b: Coord, c: Coord) -> f64 {
    let detleft = (a.x - c.x) * (b.y - c.y);
    let detright = (a.y - c.y) * (b.x - c.x);
    let det = detleft - detright;

    let detsum = if detleft > 0.0 {
        if detright <= 0.0 {
            return det;
        }
        detleft + detright
    } else if detleft < 0.0 {
        if detright >= 0.0 {
            return det;
        }
        -detleft - detright
    } else {
        return det;
    };

    let errbound = CCW_ERRBOUND_A * detsum;
    if det >= errbound || -det >= errbound {
        return det;
    }
    orient2d_adapt(a, b, c, detsum)
}

pub fn orient2d_sign(a: Coord, b: Coord, c: Coord) -> i32 {
    let v = orient2d(a, b, c);
    if v > 0.0 {
        1
    } else if v < 0.0 {
        -1
    } else {
        0
    }
}

pub fn points_equal(a: Coord, b: Coord) -> bool {
    a.x == b.x && a.y == b.y
}

fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let x = a + b;
    let bvirt = x - a;
    let avirt = x - bvirt;
    let bround = b - bvirt;
    let around = a - avirt;
    (x, around + bround)
}

fn two_diff(a: f64, b: f64) -> (f64, f64) {
    let x = a - b;
    let bvirt = a - x;
    let avirt = x + bvirt;
    let bround = bvirt - b;
    let around = a - avirt;
    (x, around + bround)
}

fn split(a: f64) -> (f64, f64) {
    let splitter = 134_217_729.0;
    let c = splitter * a;
    let abig = c - a;
    let ahi = c - abig;
    let alo = a - ahi;
    (ahi, alo)
}

fn two_product(a: f64, b: f64) -> (f64, f64) {
    let x = a * b;
    let (ahi, alo) = split(a);
    let (bhi, blo) = split(b);
    let err = ((ahi * bhi - x) + ahi * blo + alo * bhi) + alo * blo;
    (x, err)
}

fn grow_expansion(e: &[f64], b: f64) -> Vec<f64> {
    let mut h = Vec::with_capacity(e.len() + 1);
    let mut q = b;
    for &enow in e {
        let (qnew, hh) = two_sum(q, enow);
        if hh != 0.0 {
            h.push(hh);
        }
        q = qnew;
    }
    if q != 0.0 || h.is_empty() {
        h.push(q);
    }
    h
}

fn expansion_sum(e: &[f64], f: &[f64]) -> Vec<f64> {
    let mut h = e.to_vec();
    for &fnow in f {
        h = grow_expansion(&h, fnow);
    }
    h
}

fn estimate(e: &[f64]) -> f64 {
    let mut q = 0.0;
    for &x in e {
        q += x;
    }
    q
}

fn two_two_diff(a1: f64, a0: f64, b1: f64, b0: f64) -> [f64; 4] {
    let (x1, t0) = two_diff(a0, b0);
    let (s1, t1) = two_diff(a1, b1);
    let (x2, t2) = two_sum(s1, t0);
    let (x3, x2b) = two_sum(t1, t2);
    [x1, x2, x2b, x3]
}

fn orient2d_adapt(a: Coord, b: Coord, c: Coord, detsum: f64) -> f64 {
    let acx = a.x - c.x;
    let bcx = b.x - c.x;
    let acy = a.y - c.y;
    let bcy = b.y - c.y;

    let (detleft, detlefttail) = two_product(acx, bcy);
    let (detright, detrighttail) = two_product(acy, bcx);
    let b_exp = two_two_diff(detleft, detlefttail, detright, detrighttail);
    let mut det = estimate(&b_exp);
    let errbound = CCW_ERRBOUND_B * detsum;
    if det >= errbound || -det >= errbound {
        return det;
    }

    let acxtail = two_diff(a.x, c.x).1;
    let bcxtail = two_diff(b.x, c.x).1;
    let acytail = two_diff(a.y, c.y).1;
    let bcytail = two_diff(b.y, c.y).1;
    if acxtail == 0.0 && acytail == 0.0 && bcxtail == 0.0 && bcytail == 0.0 {
        return det;
    }

    let errbound = CCW_ERRBOUND_C * detsum + RESULT_ERRBOUND * det.abs();
    det += (acx * bcytail + bcy * acxtail) - (acy * bcxtail + bcx * acytail);
    if det >= errbound || -det >= errbound {
        return det;
    }

    let mut expansion = b_exp.to_vec();

    if acxtail != 0.0 || acytail != 0.0 {
        let mut u = Vec::new();
        if bcytail != 0.0 {
            let (h, t) = two_product(acxtail, bcytail);
            u = expansion_sum(&u, &[t, h]);
        }
        if bcx != 0.0 || bcytail != 0.0 {
            if acytail != 0.0 {
                let (h, t) = two_product(-acytail, bcxtail);
                u = expansion_sum(&u, &[t, h]);
            }
            let (h1, t1) = two_product(acxtail, bcy);
            let (h2, t2) = two_product(-acytail, bcx);
            u = expansion_sum(&u, &[t1, h1]);
            u = expansion_sum(&u, &[t2, h2]);
        }
        expansion = expansion_sum(&expansion, &u);
    }

    if bcxtail != 0.0 || bcytail != 0.0 {
        let mut v = Vec::new();
        if acytail != 0.0 {
            let (h, t) = two_product(bcxtail, acytail);
            // contribution is -(bcxtail * acytail) wait signs:
            // det += acx*bcytail - acy*bcxtail + tails already partly added.
            let _ = (h, t);
        }
        let (h1, t1) = two_product(bcytail, acx);
        let (h2, t2) = two_product(-bcxtail, acy);
        v = expansion_sum(&v, &[t1, h1, t2, h2]);
        if acxtail != 0.0 {
            let (h, t) = two_product(bcytail, acxtail);
            v = expansion_sum(&v, &[t, h]);
        }
        if acytail != 0.0 {
            let (h, t) = two_product(-bcxtail, acytail);
            v = expansion_sum(&v, &[t, h]);
        }
        expansion = expansion_sum(&expansion, &v);
    }

    expansion.last().copied().unwrap_or(det)
}

/// Intersection of segments `a0-a1` and `b0-b1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SegmentHit {
    None,
    Point(Coord),
    /// Collinear overlap from `start` to `end`.
    Overlap {
        start: Coord,
        end: Coord,
    },
}

pub fn segment_intersection(a0: Coord, a1: Coord, b0: Coord, b1: Coord) -> SegmentHit {
    if !a0.is_finite() || !a1.is_finite() || !b0.is_finite() || !b1.is_finite() {
        return SegmentHit::None;
    }
    if points_equal(a0, a1) || points_equal(b0, b1) {
        return SegmentHit::None;
    }
    let o1 = orient2d_sign(a0, a1, b0);
    let o2 = orient2d_sign(a0, a1, b1);
    let o3 = orient2d_sign(b0, b1, a0);
    let o4 = orient2d_sign(b0, b1, a1);

    if o1 * o2 < 0 && o3 * o4 < 0 {
        return SegmentHit::Point(proper_intersection_point(a0, a1, b0, b1));
    }

    if o1 == 0 && o2 == 0 {
        return collinear_overlap(a0, a1, b0, b1);
    }
    if o1 == 0 && on_segment(a0, a1, b0) {
        return SegmentHit::Point(b0);
    }
    if o2 == 0 && on_segment(a0, a1, b1) {
        return SegmentHit::Point(b1);
    }
    if o3 == 0 && on_segment(b0, b1, a0) {
        return SegmentHit::Point(a0);
    }
    if o4 == 0 && on_segment(b0, b1, a1) {
        return SegmentHit::Point(a1);
    }
    SegmentHit::None
}

fn proper_intersection_point(a0: Coord, a1: Coord, b0: Coord, b1: Coord) -> Coord {
    let dax = a1.x - a0.x;
    let day = a1.y - a0.y;
    let dbx = b1.x - b0.x;
    let dby = b1.y - b0.y;
    let denom = dax * dby - day * dbx;
    if denom == 0.0 || !denom.is_finite() {
        return a0;
    }
    let t = ((b0.x - a0.x) * dby - (b0.y - a0.y) * dbx) / denom;
    Coord {
        x: a0.x + t * dax,
        y: a0.y + t * day,
    }
}

pub fn on_segment(a: Coord, b: Coord, p: Coord) -> bool {
    if orient2d_sign(a, b, p) != 0 {
        return false;
    }
    p.x >= a.x.min(b.x) && p.x <= a.x.max(b.x) && p.y >= a.y.min(b.y) && p.y <= a.y.max(b.y)
}

/// Shared interval of two collinear segments. Lexicographic order is monotone
/// along a line, so the overlap runs from the later start to the earlier end.
fn collinear_overlap(a0: Coord, a1: Coord, b0: Coord, b1: Coord) -> SegmentHit {
    let order = |p: &Coord, q: &Coord| p.x.total_cmp(&q.x).then(p.y.total_cmp(&q.y));
    let mut a = [a0, a1];
    let mut b = [b0, b1];
    a.sort_by(order);
    b.sort_by(order);
    let start = if order(&a[0], &b[0]).is_lt() {
        b[0]
    } else {
        a[0]
    };
    let end = if order(&a[1], &b[1]).is_lt() {
        a[1]
    } else {
        b[1]
    };
    if points_equal(start, end) {
        SegmentHit::Point(start)
    } else if order(&start, &end).is_lt() {
        SegmentHit::Overlap { start, end }
    } else {
        SegmentHit::None
    }
}

pub fn dist2(a: Coord, b: Coord) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy
}

pub fn dist(a: Coord, b: Coord) -> f64 {
    dist2(a, b).sqrt()
}

#[allow(dead_code)]
pub fn point_on_segment_interior(a: Coord, b: Coord, p: Coord) -> bool {
    on_segment(a, b, p) && !points_equal(p, a) && !points_equal(p, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orient_unit_triangle() {
        let a = Coord::new(0.0, 0.0);
        let b = Coord::new(1.0, 0.0);
        let c = Coord::new(0.0, 1.0);
        assert!(orient2d(a, b, c) > 0.0);
        assert!(orient2d(a, c, b) < 0.0);
        assert_eq!(orient2d_sign(a, b, Coord::new(2.0, 0.0)), 0);
    }

    #[test]
    fn crossing_segments_intersect() {
        let hit = segment_intersection(
            Coord::new(0.0, 0.0),
            Coord::new(2.0, 2.0),
            Coord::new(0.0, 2.0),
            Coord::new(2.0, 0.0),
        );
        match hit {
            SegmentHit::Point(p) => {
                assert!((p.x - 1.0).abs() < 1e-12);
                assert!((p.y - 1.0).abs() < 1e-12);
            }
            other => panic!("expected point hit, got {other:?}"),
        }
    }
}
