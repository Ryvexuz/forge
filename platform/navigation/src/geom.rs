//! Plane geometry. The ground plane of the world is x and z; here they are
//! the `x` and `y` of a `Vec2`, so "left" means counter-clockwise in that plane.

use foundation::vec::{Vec2, Vec3};

pub(crate) fn flat(point: Vec3) -> Vec2 {
    Vec2::new(point.x, point.z)
}

pub(crate) fn cross(a: Vec2, b: Vec2) -> f32 {
    a.x * b.y - a.y * b.x
}

/// The whole number at or below `v`. `floor` is a call into the system's library on the computers that
/// this is built for, and that costs more than what is done with the number here. Beyond two thousand
/// million, where no column is, it stays there.
pub(crate) fn down(v: f32) -> f32 {
    let whole = v as i32 as f32;
    if whole > v { whole - 1.0 } else { whole }
}

/// The whole number at or above `v`, like [`down`].
pub(crate) fn up(v: f32) -> f32 {
    let whole = v as i32 as f32;
    if whole < v { whole + 1.0 } else { whole }
}

/// Positive when `c` is left of the line from `a` to `b`.
pub(crate) fn side(a: Vec2, b: Vec2, c: Vec2) -> f32 {
    cross(b - a, c - a)
}

pub(crate) fn flat_distance(a: Vec3, b: Vec3) -> f32 {
    flat(a).distance(flat(b))
}

/// Where along `a` to `b`, from 0 to 1, the point closest to `p` lies.
pub(crate) fn closest_on_segment(a: Vec2, b: Vec2, p: Vec2) -> f32 {
    let edge = b - a;
    let length_sq = edge.length_sq();
    if length_sq <= 0.0 {
        return 0.0;
    }
    ((p - a).dot(edge) / length_sq).clamp(0.0, 1.0)
}

/// Where along `a` to `b` the shortest way from `from` over the segment to `to`
/// crosses it.
pub(crate) fn crossing_on_portal(a: Vec3, b: Vec3, from: Vec3, to: Vec3) -> f32 {
    let (a, b, from, mut to) = (flat(a), flat(b), flat(from), flat(to));
    let edge = b - a;
    let length_sq = edge.length_sq();
    if length_sq <= 1e-12 {
        return 0.0;
    }
    // With both points on one side, the way bounces off the line, so mirror the target.
    let side_from = cross(edge, from - a);
    let side_to = cross(edge, to - a);
    if side_from * side_to > 0.0 {
        let foot = a + edge * ((to - a).dot(edge) / length_sq);
        to = foot * 2.0 - to;
    }
    let way = to - from;
    let denominator = cross(way, edge);
    if denominator.abs() <= 1e-12 {
        return closest_on_segment(a, b, from);
    }
    (cross(way, from - a) / denominator).clamp(0.0, 1.0)
}
