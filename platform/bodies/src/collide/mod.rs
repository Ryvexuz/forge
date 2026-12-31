//! Where two convex shapes touch.
//!
//! Follows Box3D's `convex_manifold.c` and `manifold.c` (MIT, © Erin Catto), except for hulls
//! against spheres and capsules, which here need no search for the closest points.
//!
//! Points exist from [`crate::tuning::SPECULATIVE`] on, before the shapes touch.

mod axis;
mod clip;
mod hulls;
pub(crate) mod large;
#[cfg(test)]
pub(crate) mod large_tests;
pub(crate) mod rolling;
mod round;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) use hulls::{BESIDE, opposite_face};

use large::Solid;

use crate::manifold::{Cache, Feature, LocalManifold, LocalPoint};
use crate::math::{Pose, Vec3};
use crate::shape::Shape;

/// Finds the points where `a` and `b` touch, in the space of `a`. The first must not rank below the
/// second, see [`Shape::rank`]. `cache` comes from the last call for the same pair, or is
/// [`Cache::Nothing`]; what comes out depends on it a little, so it belongs to the state of a world.
pub fn convex(a: &Shape, b: &Shape, b_in_a: &Pose, cache: &mut Cache, out: &mut LocalManifold) {
    debug_assert!(a.rank() >= b.rank());
    out.count = 0;
    match (a, b) {
        (Shape::Hull(a), Shape::Hull(b)) => {
            hulls::hull_hull(a, b, b_in_a, hulls::Prefer::Points, cache, out)
        }
        (Shape::Hull(a), Shape::Capsule(b)) => {
            let ends = [b_in_a.point(b.a), b_in_a.point(b.b)];
            round::hull_capsule(a, ends, b.radius, cache, out);
        }
        (Shape::Hull(a), Shape::Sphere(b)) => {
            round::hull_sphere(a, b_in_a.point(b.centre), b.radius, cache, out);
        }
        (Shape::Capsule(a), Shape::Capsule(b)) => {
            let ends = [b_in_a.point(b.a), b_in_a.point(b.b)];
            round::capsules(a, ends, b.radius, out);
        }
        (Shape::Capsule(a), Shape::Sphere(b)) => {
            let centre = b_in_a.point(b.centre);
            round::balls(
                closest_on_segment(a.a, a.b, centre),
                a.radius,
                centre,
                b.radius,
                out,
            );
        }
        (Shape::Sphere(a), Shape::Sphere(b)) => {
            round::balls(a.centre, a.radius, b_in_a.point(b.centre), b.radius, out);
        }
        (Shape::Round(a), Shape::Sphere(b)) => {
            rolling::round_sphere(a, b_in_a.point(b.centre), b.radius, out);
        }
        (Shape::Large(a), Shape::Large(b)) => {
            let solids = (Solid::Large(a), Solid::Large(b));
            large::solids(
                solids.0,
                solids.1,
                b_in_a,
                hulls::Prefer::Points,
                cache,
                out,
            );
        }
        (Shape::Large(a), Shape::Hull(b)) => {
            let solids = (Solid::Large(a), Solid::Hull(b));
            large::solids(
                solids.0,
                solids.1,
                b_in_a,
                hulls::Prefer::Points,
                cache,
                out,
            );
        }
        (Shape::Hull(a), Shape::Large(b)) => {
            let solids = (Solid::Hull(a), Solid::Large(b));
            large::solids(
                solids.0,
                solids.1,
                b_in_a,
                hulls::Prefer::Points,
                cache,
                out,
            );
        }
        (Shape::Large(a), Shape::Capsule(b)) => {
            let ends = [b_in_a.point(b.a), b_in_a.point(b.b)];
            large::capsule(a, ends, b.radius, cache, out);
        }
        (Shape::Large(a), Shape::Sphere(b)) => {
            large::capsule(a, [b_in_a.point(b.centre); 2], b.radius, cache, out);
        }
        (
            Shape::Round(_),
            Shape::Round(_) | Shape::Hull(_) | Shape::Large(_) | Shape::Capsule(_),
        )
        | (Shape::Hull(_) | Shape::Large(_), Shape::Round(_)) => {
            rolling::rolling(a, b, b_in_a, cache, out)
        }
        // The caller has mixed up the order.
        _ => {}
    }
}

/// One point halfway between the surfaces.
fn one(out: &mut LocalManifold, normal: Vec3, at: Vec3, gap: f32, feature: Feature) {
    out.normal = normal;
    out.points[0] = LocalPoint { at, gap, feature };
    out.count = 1;
}

/// The point between `a` and `b` that is closest to `p`.
pub(crate) fn closest_on_segment(a: Vec3, b: Vec3, p: Vec3) -> Vec3 {
    let along = b - a;
    let t = along.dot(p - a);
    let whole = along.length_sq();
    if t <= 0.0 {
        a
    } else if t >= whole {
        b
    } else {
        a + along * (t / whole)
    }
}

/// The closest points of two segments, as parts of the way from their first end to the second.
pub(crate) fn closest_of_segments(a: [Vec3; 2], b: [Vec3; 2]) -> (f32, f32) {
    closest_and_cross(a, b).0
}

/// The same, and the way that is square to both and as long as both lengths and the sine between
/// them.
#[inline(always)]
fn closest_and_cross(a: [Vec3; 2], b: [Vec3; 2]) -> ((f32, f32), Vec3) {
    let (along_a, along_b, r) = (a[1] - a[0], b[1] - b[0], a[0] - b[0]);
    let (aa, ab, bb) = (
        along_a.length_sq(),
        along_a.dot(along_b),
        along_b.length_sq(),
    );
    let (ar, br) = (along_a.dot(r), along_b.dot(r));
    let part = |over: f32, under: f32| {
        if under > 0.0 {
            (over / under).clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    // The same as `aa bb - ab²` and `ab br - ar bb`, but exact when they are nearly parallel. When they
    // are, any point will do, so the first end stands.
    let cross = along_a.cross(along_b);
    let across = cross.length_sq();
    let s = if across > 1e-12 * aa * bb {
        part(cross.dot(along_b.cross(r)), across)
    } else {
        0.0
    };
    let t = ab * s + br;
    let places = if t <= 0.0 {
        (part(-ar, aa), 0.0)
    } else if t >= bb {
        (part(ab - ar, aa), 1.0)
    } else {
        (s, t / bb)
    };
    (places, cross)
}
