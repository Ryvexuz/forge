//! All pairs of shapes against brute force and against what a user would notice.

#[cfg(target_arch = "x86_64")]
use crate::simd::Sse2;
use crate::simd::{Plain, Wide};
use std::sync::Arc;

use super::*;
use crate::hull::Hull;
use crate::math::{Quat, unit};
use crate::shape::{Capsule, Sphere};
use crate::tuning::{SLOP, SPECULATIVE};

/// The same numbers in every run.
pub struct Dice(u64);

impl Dice {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    /// From -1 to 1.
    pub fn one(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1 << 23) as f32 - 1.0
    }
    pub fn vec(&mut self) -> Vec3 {
        Vec3::new(self.one(), self.one(), self.one())
    }
    pub fn way(&mut self) -> Vec3 {
        loop {
            let v = self.vec();
            if v.length_sq() < 1.0
                && let Some(v) = v.try_normalize(0.01)
            {
                return v;
            }
        }
    }
    pub fn turn(&mut self) -> Quat {
        loop {
            let q = Quat::new(self.one(), self.one(), self.one(), self.one());
            if q.norm_sq() < 1.0 && q.norm_sq() > 0.01 {
                return unit(q);
            }
        }
    }
}

pub fn cube(x: f32, y: f32, z: f32) -> Shape {
    Shape::Hull(Arc::new(Hull::cube(Vec3::new(x, y, z)).unwrap()))
}

pub fn ball(radius: f32) -> Shape {
    Shape::Sphere(Sphere {
        centre: Vec3::ZERO,
        radius,
    })
}

pub fn capsule(half: f32, radius: f32) -> Shape {
    Shape::Capsule(Capsule {
        a: Vec3::X * -half,
        b: Vec3::X * half,
        radius,
    })
}

fn at(x: f32, y: f32, z: f32) -> Pose {
    Pose::new(Vec3::new(x, y, z), Quat::IDENTITY)
}

/// The rotation by `degrees` about an axis.
fn about(axis: Vec3, degrees: f32) -> Quat {
    let half = 0.5 * degrees.to_radians();
    let v = axis.normalize() * half.sin();
    Quat::new(half.cos(), v.x, v.y, v.z)
}

pub fn touch(a: &Shape, b: &Shape, b_in_a: &Pose) -> LocalManifold {
    let mut out = LocalManifold::default();
    convex(a, b, b_in_a, &mut Cache::Nothing, &mut out);
    out
}

/// The points that a shape is the hull of, less its radius.
fn core(shape: &Shape) -> (Vec<Vec3>, f32) {
    match shape {
        Shape::Sphere(s) => (vec![s.centre], s.radius),
        Shape::Capsule(c) => (vec![c.a, c.b], c.radius),
        Shape::Hull(h) => (h.corners.clone(), 0.0),
        Shape::Large(h) => (h.corners.clone(), 0.0),
        #[allow(unreachable_patterns)]
        _ => unreachable!("not convex"),
    }
}

/// How far `b` is from `a` along `way`.
pub fn gap_along(a: &Shape, b: &Shape, b_in_a: &Pose, way: Vec3) -> f32 {
    let ((a, ra), (b, rb)) = (core(a), core(b));
    let far = a.iter().fold(f32::MIN, |m, p| m.max(p.dot(way)));
    let near = b
        .iter()
        .fold(f32::MAX, |m, &p| m.min(b_in_a.point(p).dot(way)));
    near - far - ra - rb
}

/// How far apart two shapes are, or how much they overlap at least, by trying every direction that
/// can be the one: square to a face, to two edges, to an edge and through a corner, or through two
/// corners.
pub fn best_gap(a: &Shape, b: &Shape, b_in_a: &Pose) -> f32 {
    let edges = |s: &Shape| match s {
        Shape::Hull(h) => (0..h.edges.len()).step_by(2).map(|e| h.ends(e)).collect(),
        Shape::Large(h) => h.edges(),
        Shape::Capsule(c) => vec![(c.a, c.b)],
        _ => Vec::new(),
    };
    let mut ways: Vec<Vec3> = Vec::new();
    let normals = |s: &Shape| match s {
        Shape::Hull(h) => h.planes.iter().map(|p| p.normal).collect(),
        Shape::Large(h) => h.planes.iter().map(|p| p.normal).collect(),
        _ => Vec::new(),
    };
    ways.extend(normals(a));
    ways.extend(normals(b).into_iter().map(|n| b_in_a.way(n)));
    let corners_a = core(a).0;
    let corners_b: Vec<Vec3> = core(b).0.iter().map(|&p| b_in_a.point(p)).collect();
    let edges_a = edges(a);
    let edges_b: Vec<_> = edges(b)
        .iter()
        .map(|e| (b_in_a.point(e.0), b_in_a.point(e.1)))
        .collect();
    for &p in &corners_a {
        ways.extend(corners_b.iter().map(|&q| q - p));
        ways.extend(edges_b.iter().map(|e| closest_on_segment(e.0, e.1, p) - p));
    }
    for &p in &corners_b {
        ways.extend(edges_a.iter().map(|e| closest_on_segment(e.0, e.1, p) - p));
    }
    for u in &edges_a {
        let u = (u.1 - u.0).normalize();
        ways.extend(
            edges_b
                .iter()
                .filter_map(|v| u.cross((v.1 - v.0).normalize()).try_normalize(0.006)),
        );
    }
    let size = ways.iter().fold(0f32, |m, w| m.max(w.length()));
    ways.iter()
        .filter_map(|w| w.try_normalize(1e-3 * size))
        .flat_map(|w| [w, -w])
        .fold(f32::MIN, |m, w| m.max(gap_along(a, b, b_in_a, w)))
}

/// How far `p` is outside of a shape; at most that much, near corners.
fn outside(shape: &Shape, p: Vec3) -> f32 {
    match shape {
        Shape::Sphere(s) => p.distance(s.centre) - s.radius,
        Shape::Capsule(c) => p.distance(closest_on_segment(c.a, c.b, p)) - c.radius,
        Shape::Hull(_) | Shape::Large(_) => {
            let planes = match shape {
                Shape::Hull(h) => &h.planes,
                Shape::Large(h) => &h.planes,
                _ => unreachable!(),
            };
            let out = planes.iter().map(|plane| plane.distance(p));
            out.fold(f32::MIN, f32::max)
        }
        #[allow(unreachable_patterns)]
        _ => unreachable!("not convex"),
    }
}

/// What must hold for whatever comes out.
pub fn check(a: &Shape, b: &Shape, b_in_a: &Pose, out: &LocalManifold, size: f32) {
    let small = 2e-5 * size;
    let about = || format!("{:?}\n{:?}\n{b_in_a:?}\n{out:?}", a.bounds(), b.bounds());
    if out.count == 0 {
        return;
    }
    assert!((out.normal.length() - 1.0).abs() < 1e-4, "{}", about());
    let least = out.points().iter().fold(f32::MAX, |m, p| m.min(p.gap));
    assert!(least <= SPECULATIVE, "{}", about());
    for (i, p) in out.points().iter().enumerate() {
        // Halfway between the surfaces: on the one half the gap back, on the other half ahead.
        // Edges that are nearly parallel are left out, and then rounding may leave no other point.
        let hulls = matches!((a, b), (Shape::Hull(_), Shape::Hull(_)));
        let last_resort = hulls && p.feature == 0;
        let half = 0.5 * p.gap.abs() + if last_resort { 0.005 * size } else { small };
        assert!(outside(a, p.at) <= half, "{i} of a: {}", about());
        assert!(
            outside(b, b_in_a.point_in(p.at)) <= half,
            "{i} of b: {}",
            about()
        );
        for q in &out.points()[..i] {
            assert_ne!(p.feature, q.feature, "{}", about());
        }
    }
}

fn shapes() -> Vec<Shape> {
    vec![
        ball(0.5),
        capsule(0.7, 0.3),
        capsule(0.1, 0.5),
        cube(0.5, 0.5, 0.5),
        cube(0.1, 1.0, 0.4),
        cube(2.0, 0.05, 0.6),
    ]
}

fn hull(points: &[Vec3]) -> Shape {
    Shape::Hull(Arc::new(Hull::of(points).unwrap()))
}

/// Hulls that are no boxes, from few corners to many.
pub fn odd_hulls() -> Vec<Shape> {
    let mut dice = Dice::new(20);
    let mut some =
        |count: usize, size: Vec3| hull(&(0..count).map(|_| dice.way() * size).collect::<Vec<_>>());
    let round =
        |radius, half, sides| Shape::Hull(Arc::new(Hull::cylinder(radius, half, sides).unwrap()));
    vec![
        some(4, Vec3::ONE),
        some(9, Vec3::new(1.0, 0.3, 0.7)),
        some(20, Vec3::splat(0.7)),
        some(200, Vec3::splat(0.6)),
        // A wedge.
        hull(&[
            Vec3::new(-0.5, 0.0, -0.8),
            Vec3::new(-0.5, 0.0, 0.8),
            Vec3::new(0.7, 0.0, -0.8),
            Vec3::new(0.7, 0.0, 0.8),
            Vec3::new(0.7, 0.2, -0.8),
            Vec3::new(0.7, 0.2, 0.8),
        ]),
        round(0.5, 0.4, 6),
        round(0.6, 0.1, 42),
    ]
}

#[test]
fn every_pair_agrees_with_all_directions_tried() {
    let (touching, deep) = try_pairs(&shapes(), 1500);
    assert!(touching > 5000 && deep > 1000, "{touching} {deep}");
}

#[test]
fn odd_hulls_agree_with_all_directions_tried() {
    let mut shapes = odd_hulls();
    // The one with most corners has a test of its own.
    shapes.remove(3);
    shapes.extend([cube(0.5, 0.3, 0.4), capsule(0.7, 0.3), ball(0.5)]);
    let (touching, deep) = try_pairs(&shapes, 60);
    assert!(touching > 800 && deep > 200, "{touching} {deep}");
}

#[test]
fn a_hull_of_many_corners_agrees_with_all_directions_tried() {
    let big = odd_hulls().remove(3);
    let (touching, _) = try_pairs(&[big, cube(0.5, 0.3, 0.4), capsule(0.7, 0.3)], 60);
    assert!(touching > 100, "{touching}");
}

/// Every pair in `rounds` random poses, checked against [`best_gap`]. Says how many touched, and how
/// many of them deep.
pub fn try_pairs(shapes: &[Shape], rounds: usize) -> (usize, usize) {
    let mut dice = Dice::new(1);
    let (mut touching, mut deep) = (0, 0);
    for a in shapes {
        for b in shapes.iter().filter(|b| b.rank() <= a.rank()) {
            for _ in 0..rounds {
                let pose = Pose::new(dice.vec() * 1.3, dice.turn());
                let out = touch(a, b, &pose);
                check(a, b, &pose, &out, 2.0);
                let best = best_gap(a, b, &pose);
                if out.count == 0 {
                    assert!(
                        best > -1e-4,
                        "{best} {:?} {:?} {pose:?}",
                        a.bounds(),
                        b.bounds()
                    );
                    continue;
                }
                touching += 1;
                deep += usize::from(best < -0.1);
                // Pushing them apart by what the points say frees them, and no other way out is much
                // shorter.
                let least = out.points().iter().fold(f32::MAX, |m, p| m.min(p.gap));
                let along = gap_along(a, b, &pose, out.normal);
                assert!(
                    along <= least + 1e-4 && least > best.min(0.0) - 1.5 * SLOP,
                    "{along} {least} {best} {:?} {:?} {pose:?} {out:?}",
                    a.bounds(),
                    b.bounds()
                );
            }
        }
    }
    (touching, deep)
}

#[test]
fn round_things_near_a_hull_find_its_closest_point() {
    let mut dice = Dice::new(2);
    let mut near = 0;
    let mut hulls = odd_hulls();
    hulls.push(cube(0.5, 0.3, 0.8));
    for i in 0..40000 {
        let hull = &hulls[i / 2 % hulls.len()];
        let b = if i % 2 == 0 {
            ball(0.5)
        } else {
            capsule(0.4, 0.5)
        };
        let pose = Pose::new(dice.vec() * 1.7, dice.turn());
        let out = touch(hull, &b, &pose);
        if out.count != 1 || out.points[0].gap < -0.49 {
            continue;
        }
        near += 1;
        let gap = out.points[0].gap;
        if i % 20 < 2 {
            let best = best_gap(hull, &b, &pose);
            assert!((gap - best).abs() < 1e-5, "{gap} {best} {b:?} {pose:?}");
        }
        // The closest points are where a plane fits between. Where a hull is nearly flat, points a
        // little apart are equally close but for rounding, so the plane may lean by that much.
        let along = gap_along(hull, &b, &pose, out.normal);
        assert!((gap - along).abs() < 5e-4, "{gap} {along} {b:?} {pose:?}");
    }
    assert!(near > 2000, "{near}");
}

#[test]
fn a_box_on_a_box_rests_on_four_corners() {
    let (ground, small) = (cube(5.0, 0.5, 5.0), cube(0.5, 0.5, 0.5));
    let out = touch(&ground, &small, &at(1.0, 0.99, -2.0));
    assert_eq!((out.normal, out.count), (Vec3::Y, 4));
    let mut seen = [false; 4];
    for p in out.points() {
        assert!((p.gap + 0.01).abs() < 1e-6);
        assert!((p.at.y - 0.495).abs() < 1e-6);
        let (x, z) = (p.at.x - 1.0, p.at.z + 2.0);
        assert!((x.abs() - 0.5).abs() < 1e-6 && (z.abs() - 0.5).abs() < 1e-6);
        seen[usize::from(x > 0.0) + 2 * usize::from(z > 0.0)] = true;
    }
    assert_eq!(seen, [true; 4]);
}

/// One point between two edges, where the face is about as deep, would let it tip over.
#[test]
fn a_tilted_box_keeps_the_four_points_of_its_face() {
    let one = cube(0.5, 0.5, 0.5);
    let mut dice = Dice::new(41);
    for _ in 0..500 {
        let to = Vec3::new(0.4 * dice.one(), 1.0, 0.4 * dice.one());
        let turn = about(dice.way(), 20.0 * dice.one());
        let (mut near, mut far) = (0.0, 3.0);
        for _ in 0..30 {
            let middle = 0.5 * (near + far);
            let out = touch(&one, &one, &Pose::new(to * middle, turn));
            if out.points().iter().all(|p| p.gap > -0.003) {
                far = middle;
            } else {
                near = middle;
            }
        }
        let pose = Pose::new(to * near, turn);
        let out = touch(&one, &one, &pose);
        assert_eq!(out.count, 4, "{pose:?} {out:?}");
    }
}

#[test]
fn equal_boxes_stacked_exactly_touch_at_four_corners() {
    for half in [0.01, 0.5, 40.0] {
        let b = cube(half, half, half);
        for turn in [0.0, 1e-5, 45.0, 90.0] {
            let pose = Pose::new(Vec3::Y * (2.0 * half), about(Vec3::Y, turn));
            let out = touch(&b, &b, &pose);
            assert_eq!(out.count, 4, "{half} {turn} {out:?}");
            assert!(out.normal.approx_eq(Vec3::Y, 1e-4));
            let spread = out.points[0].at.distance(out.points[1].at);
            assert!(spread > half, "{half} {turn} {out:?}");
        }
    }
}

#[test]
fn points_exist_before_anything_touches_and_not_from_afar() {
    let one = [ball(0.5), capsule(0.5, 0.5), cube(0.5, 0.5, 0.5)];
    for a in &one {
        for b in one.iter().filter(|b| b.rank() <= a.rank()) {
            let out = touch(a, b, &at(0.0, 1.0 + 0.9 * SPECULATIVE, 0.0));
            assert!(out.count > 0, "{a:?} {b:?}");
            assert!(out.normal.approx_eq(Vec3::Y, 1e-6));
            for p in out.points() {
                assert!((p.gap - 0.9 * SPECULATIVE).abs() < 1e-6);
            }
            let out = touch(a, b, &at(0.0, 1.0 + 1.1 * SPECULATIVE, 0.0));
            assert_eq!(out.count, 0);
        }
    }
}

#[test]
fn a_box_on_its_edge_across_another_touches_in_one_point() {
    let (a, b) = (cube(0.5, 0.5, 2.0), cube(2.0, 0.5, 0.5));
    let up = 0.5 * 2f32.sqrt();
    // Both stand on an edge, one along z and the other along x.
    let on_edge = Pose::new(Vec3::ZERO, about(Vec3::Z, 45.0));
    let other = Pose::new(Vec3::Y * (2.0 * up - 0.01), about(Vec3::X, 45.0));
    let out = touch(&a, &b, &on_edge.seen(&other));
    assert_eq!(out.count, 1);
    assert!(on_edge.way(out.normal).approx_eq(Vec3::Y, 1e-3));
    assert!((out.points[0].gap + 0.01).abs() < 1e-5);
    let at = on_edge.point(out.points[0].at);
    assert!(at.approx_eq(Vec3::Y * (up - 0.005), 1e-3), "{at:?}");
}

#[test]
fn whatever_shares_its_centre_is_still_pushed_apart() {
    let shapes = shapes();
    for a in &shapes {
        for b in shapes.iter().filter(|b| b.rank() <= a.rank()) {
            for pose in [
                Pose::IDENTITY,
                Pose::new(Vec3::ZERO, about(Vec3::Z, 90.0)),
                Pose::new(Vec3::ZERO, about(Vec3::new(1.0, 2.0, 3.0), 50.0)),
            ] {
                let out = touch(a, b, &pose);
                check(a, b, &pose, &out, 2.0);
                assert!(
                    out.count > 0 && out.points[0].gap < 0.0,
                    "{:?} {:?} {pose:?} {out:?}",
                    a.bounds(),
                    b.bounds()
                );
            }
        }
    }
}

#[test]
fn a_capsule_lies_on_two_points_and_stands_on_one() {
    let ground = cube(5.0, 0.5, 5.0);
    let lying = touch(&ground, &capsule(0.5, 0.2), &at(0.0, 0.69, 0.0));
    assert_eq!((lying.count, lying.normal), (2, Vec3::Y));
    assert!((lying.points[0].at.x - lying.points[1].at.x).abs() > 0.99);
    let standing = Pose::new(Vec3::Y * 1.19, about(Vec3::Z, 90.0));
    let out = touch(&ground, &capsule(0.5, 0.2), &standing);
    assert_eq!((out.count, out.normal), (1, Vec3::Y));
    assert!((out.points[0].gap + 0.01).abs() < 1e-5);
    // Half over the edge it lies on what is below it.
    let out = touch(&ground, &capsule(0.5, 0.2), &at(5.0, 0.69, 0.0));
    assert_eq!(out.count, 2);
    let far = out.points().iter().fold(f32::MIN, |m, p| m.max(p.at.x));
    assert!((far - 5.0).abs() < 1e-5);
    // Side by side with another one.
    let out = touch(&capsule(0.5, 0.2), &capsule(0.5, 0.2), &at(0.3, 0.39, 0.0));
    assert_eq!(out.count, 2);
    assert!(out.normal.approx_eq(Vec3::Y, 1e-6));
}

/// With only the closest place the point jumped from one end to the other as two shins in a heap tipped by
/// a degree, and they never came to rest.
#[test]
fn capsules_side_by_side_are_held_at_both_ends() {
    let one = capsule(0.15, 0.05);
    let ends = |out: &LocalManifold| {
        let mut along: Vec<f32> = out.points().iter().map(|p| p.at.x).collect();
        along.sort_by(f32::total_cmp);
        along
    };
    for degrees in [-6.0, -4.0, -1.0, 0.0, 1.0, 4.0, 6.0f32] {
        // One end comes nearer and the other one goes away.
        let tips = Pose::new(Vec3::Y * 0.098, about(Vec3::Z, degrees));
        let out = touch(&one, &one, &tips);
        assert_eq!(out.count, 2, "{degrees}");
        assert!(ends(&out)[0] < -0.14 && ends(&out)[1] > 0.14, "{degrees}");
        // They cross over each other, so they are closest in the middle.
        let crosses = Pose::new(Vec3::Y * 0.098, about(Vec3::Y, degrees));
        let out = touch(&one, &one, &crosses);
        assert!(out.normal.y > 0.999, "{degrees}");
        assert!(
            (best_gap(&one, &one, &crosses) - least(&out)).abs() < 6e-4,
            "{degrees}"
        );
        assert!(
            ends(&out)[0] < -0.14 && *ends(&out).last().unwrap() > 0.14,
            "{degrees}"
        );
    }
    let cross = touch(
        &one,
        &one,
        &Pose::new(Vec3::Y * 0.098, about(Vec3::Y, 30.0)),
    );
    assert_eq!(cross.count, 1);
}

fn least(out: &LocalManifold) -> f32 {
    out.points()
        .iter()
        .fold(f32::MAX, |least, p| least.min(p.gap))
}

/// The cached way must give what the whole search gives, or something as good.
#[test]
fn what_is_remembered_does_not_change_the_answer_much() {
    let mut dice = Dice::new(3);
    let mut kept = 0;
    for _ in 0..300 {
        let (a, b) = (cube(0.5, 0.4, 0.6), cube(0.3, 0.5, 0.7));
        let from = dice.way();
        let mut pose = Pose::new(from * 3.0, dice.turn());
        for _ in 0..20 {
            let gap = best_gap(&a, &b, &pose) + 0.01;
            pose.at -= from * gap;
        }
        let (way, spin) = (dice.vec() * 0.003, dice.vec() * 0.004);
        let mut cache = Cache::Nothing;
        let mut before = cache;
        for _ in 0..100 {
            let mut out = LocalManifold::default();
            convex(&a, &b, &pose, &mut cache, &mut out);
            check(&a, &b, &pose, &out, 2.0);
            let best = best_gap(&a, &b, &pose);
            if out.count > 0 {
                let least = out.points().iter().fold(f32::MAX, |m, p| m.min(p.gap));
                assert!(least > best.min(0.0) - 0.041 - SLOP, "{least} {best}");
            } else {
                assert!(best > -1e-4);
            }
            kept += usize::from(cache == before && cache != Cache::Nothing);
            before = cache;
            pose.at += way;
            pose.turn = crate::math::turned(pose.turn, spin);
        }
    }
    assert!(kept > 15000, "{kept}");
}

/// Where a face was touched its points stay as they were while the other one tips over its edge, and
/// only a corner beside the face goes down.
#[test]
fn what_tips_over_the_edge_of_a_face_is_noticed() {
    let mut dice = Dice::new(21);
    let shapes: Vec<Shape> = (odd_hulls().into_iter())
        .chain([cube(0.5, 0.3, 0.8)])
        .collect();
    let least = |out: &LocalManifold| out.points().iter().fold(SPECULATIVE, |m, p| m.min(p.gap));
    let (mut worst, mut deep) = (0f32, 0);
    for (a, b) in shapes
        .iter()
        .flat_map(|a| shapes.iter().map(move |b| (a, b)))
    {
        for _ in 0..12 {
            let from = dice.way();
            let mut pose = Pose::new(Vec3::ZERO, dice.turn());
            // As far out as they just touch.
            let (mut near, mut far) = (0.0, 4.0);
            for _ in 0..16 {
                let middle = 0.5 * (near + far);
                pose.at = from * middle;
                if least(&touch(a, b, &pose)) < -0.002 {
                    near = middle;
                } else {
                    far = middle;
                }
            }
            let mut cache = Cache::Nothing;
            let mut out = LocalManifold::default();
            convex(a, b, &pose, &mut cache, &mut out);
            let Some(pivot) = out.points().first().map(|p| p.at) else {
                continue;
            };
            let spin = dice.way() * 0.02;
            for _ in 0..40 {
                let turn = crate::math::turned(Quat::IDENTITY, spin);
                pose.at = pivot + turn.rotate_vec(pose.at - pivot);
                pose.turn = crate::math::unit(turn * pose.turn);
                let mut out = LocalManifold::default();
                convex(a, b, &pose, &mut cache, &mut out);
                let anew = least(&touch(a, b, &pose));
                if anew < -SLOP {
                    deep += 1;
                    worst = worst.max(least(&out) - anew);
                }
            }
        }
    }
    println!("{deep} deep, missed at most {worst} m");
    assert!(deep > 5000 && worst < 0.03, "{deep} {worst}");
}

/// For balls and capsules it is even the same answer, and mostly no search is needed.
#[test]
fn what_a_ball_or_a_capsule_remembers_does_not_change_the_answer() {
    let mut dice = Dice::new(12);
    let hulls = odd_hulls().into_iter().chain([cube(0.5, 0.3, 0.8)]);
    let (mut touching, mut kept) = (0, 0);
    for hull in hulls {
        for other in [ball(0.3), ball(0.02), capsule(0.6, 0.2), capsule(0.1, 0.05)] {
            for _ in 0..8 {
                let from = dice.way();
                let mut pose = Pose::new(from * 4.0, dice.turn());
                for _ in 0..20 {
                    pose.at -= from * (best_gap(&hull, &other, &pose) + 0.002);
                }
                let (way, spin) = (dice.vec() * 0.004, dice.vec() * 0.02);
                let mut cache = Cache::Nothing;
                for _ in 0..60 {
                    let before = cache;
                    let mut again = LocalManifold::default();
                    convex(&hull, &other, &pose, &mut cache, &mut again);
                    let anew = touch(&hull, &other, &pose);
                    assert_eq!(anew.count, again.count, "{anew:?} {again:?} {pose:?}");
                    if anew.count > 0 {
                        let same = anew.normal.approx_eq(again.normal, 2e-3);
                        assert!(same, "{anew:?} {again:?}");
                        touching += 1;
                        kept += usize::from(before == cache);
                    }
                    for (p, q) in anew.points().iter().zip(again.points()) {
                        assert!((p.gap - q.gap).abs() < 1e-5, "{anew:?} {again:?}");
                        assert!(p.at.approx_eq(q.at, 2e-3), "{anew:?} {again:?}");
                    }
                    pose.at += way;
                    pose.turn = crate::math::turned(pose.turn, spin);
                }
            }
        }
    }
    assert!(
        touching > 5000 && kept * 10 > touching * 8,
        "{kept} of {touching}"
    );
}

#[test]
fn features_stay_while_a_box_slides_and_turns_over_another() {
    let (ground, b) = (cube(5.0, 0.5, 5.0), cube(0.5, 0.5, 0.5));
    let mut cache = Cache::Nothing;
    let mut known: Option<Vec<u32>> = None;
    for i in 0..200 {
        let i = i as f32;
        let pose = Pose::new(
            Vec3::new(0.01 * i - 1.0, 0.999, 0.013 * i),
            about(Vec3::Y, 0.4 * i),
        );
        // The ground's face or the box's: the names are the same.
        for flip in [false, true] {
            let mut out = LocalManifold::default();
            if flip {
                cache = Cache::Axis {
                    kind: crate::manifold::AxisKind::FaceB,
                    a: 0,
                    b: 2,
                    gap: -0.001,
                    lowest: 0.0,
                };
            }
            convex(&ground, &b, &pose, &mut cache, &mut out);
            let mut features: Vec<u32> = out.points().iter().map(|p| p.feature).collect();
            features.sort_unstable();
            assert_eq!(features.len(), 4);
            assert_eq!(
                *known.get_or_insert(features.clone()),
                features,
                "{i} {flip}"
            );
        }
    }
}

#[test]
fn huge_and_tiny_boxes_work_alike() {
    let mut dice = Dice::new(4);
    for scale in [0.01, 100.0] {
        for _ in 0..3000 {
            let (a, b) = (
                cube(0.5 * scale, 0.4 * scale, 0.6 * scale),
                cube(0.3 * scale, 0.5 * scale, 0.7 * scale),
            );
            let pose = Pose::new(dice.vec() * (1.2 * scale), dice.turn());
            let out = touch(&a, &b, &pose);
            check(&a, &b, &pose, &out, 5.0 * scale.max(0.1));
            let best = best_gap(&a, &b, &pose);
            assert!(out.count > 0 || best > -1e-4 * scale, "{best}");
        }
    }
}

#[test]
fn many_sided_things_rest_on_four_points_far_out() {
    let ground = cube(5.0, 0.5, 5.0);
    for (sides, scale) in [(6, 1.0), (12, 1.0), (42, 1.0), (42, 0.02), (20, 50.0)] {
        let b = Shape::Hull(Arc::new(
            Hull::cylinder(0.5 * scale, 0.5 * scale, sides).unwrap(),
        ));
        for (a, up) in [(&ground, 0.5), (&b, 0.5 * scale)] {
            let pose = Pose::new(Vec3::Y * (up + 0.5 * scale - 0.001), about(Vec3::Y, 7.0));
            let out = touch(a, &b, &pose);
            assert_eq!(out.count, 4, "{sides} {scale}");
            assert!(out.normal.approx_eq(Vec3::Y, 1e-5));
            // The middle is well between them, so nothing tips over.
            for i in 0..16 {
                let (s, c) = (i as f32 * 0.4).sin_cos();
                let far = out
                    .points()
                    .iter()
                    .fold(f32::MIN, |m, p| m.max(p.at.x * c + p.at.z * s));
                assert!(far > 0.2 * scale.min(10.0), "{sides} {scale} {i} {out:?}");
            }
        }
    }
}

#[test]
fn a_wedge_lies_on_its_flat_side() {
    let wedge = &odd_hulls()[4];
    let out = touch(&cube(5.0, 0.5, 5.0), wedge, &at(0.0, 0.499, 0.0));
    assert_eq!((out.count, out.normal), (4, Vec3::Y));
    assert!(out.points().iter().all(|p| (p.gap + 0.001).abs() < 1e-6));
}

/// The answer with one kind of instructions, and what is remembered.
fn answer_with<W: Wide>(a: &Hull, b: &Shape, pose: &Pose, cache: &mut Cache) -> String {
    let mut out = LocalManifold::default();
    match b {
        Shape::Hull(b) => {
            hulls::hull_hull_wide::<W>(a, b, pose, hulls::Prefer::Points, cache, &mut out)
        }
        Shape::Capsule(b) => {
            let ends = [pose.point(b.a), pose.point(b.b)];
            round::hull_capsule_wide::<W>(a, ends, b.radius, cache, &mut out);
        }
        Shape::Sphere(b) => {
            round::hull_sphere_wide::<W>(a, pose.point(b.centre), b.radius, cache, &mut out);
        }
        _ => unreachable!("not convex"),
    }
    // Written out in full, so different numbers look different.
    format!("{:?} {:?} {cache:?}", out.normal, out.points())
}

#[test]
fn every_processor_finds_the_same_points() {
    let mut dice = Dice::new(9);
    let hulls = odd_hulls().into_iter().chain([cube(0.5, 0.3, 0.8)]);
    let shapes: Vec<Shape> = hulls.chain([capsule(0.7, 0.3), ball(0.5)]).collect();
    for a in &shapes {
        let Shape::Hull(hull) = a else { continue };
        for b in &shapes {
            for _ in 0..20 {
                let mut pose = Pose::new(dice.vec() * 1.1, dice.turn());
                let mut caches = [Cache::Nothing; 3];
                // Anew, and with what is remembered.
                for _ in 0..2 {
                    let plain = answer_with::<Plain>(hull, b, &pose, &mut caches[0]);
                    #[cfg(target_arch = "x86_64")]
                    let four = answer_with::<Sse2>(hull, b, &pose, &mut caches[1]);
                    #[cfg(target_arch = "x86_64")]
                    assert_eq!(plain, four);
                    let mut out = LocalManifold::default();
                    convex(a, b, &pose, &mut caches[2], &mut out);
                    let widest = format!("{:?} {:?} {:?}", out.normal, out.points(), caches[2]);
                    assert_eq!(plain, widest);
                    pose.at += dice.vec() * 1e-3;
                }
            }
        }
    }
}

/// The same on triangles: many small ones, and at the end of the ground.
#[test]
fn what_tips_over_an_edge_on_triangles_is_noticed() {
    use crate::contact::SurfaceContact;
    use crate::surface::{Mesh, Surface, collide};
    let mut dice = Dice::new(22);
    let shapes: Vec<Shape> = (odd_hulls().into_iter())
        .chain([cube(0.5, 0.3, 0.8)])
        .collect();
    let (mut worst, mut deep) = ([0f32; 2], 0);
    for (which, cell) in [0.2f32, 1.5].into_iter().enumerate() {
        let n = 8u32;
        let height = |i: u32, j: u32| 0.25 * cell * ((i * 7 + j * 5) % 4) as f32;
        let places: Vec<Vec3> = (0..=n * (n + 2))
            .map(|k| (k / (n + 1), k % (n + 1)))
            .map(|(i, j)| {
                Vec3::new(
                    (i as f32 - 4.0) * cell,
                    height(i, j),
                    (j as f32 - 4.0) * cell,
                )
            })
            .collect();
        let mut triangles = Vec::new();
        for i in 0..n {
            for j in 0..n {
                let k = i * (n + 1) + j;
                triangles.extend([[k, k + 1, k + n + 1], [k + 1, k + n + 2, k + n + 1]]);
            }
        }
        let shape = Shape::Mesh {
            mesh: std::sync::Arc::new(Mesh::new(&places, &triangles).unwrap()),
            scale: Vec3::ONE,
        };
        let surface = Surface::of(&shape).unwrap();
        for hull in &shapes {
            for _ in 0..60 {
                let look = |pose: &Pose, seen: &mut SurfaceContact| {
                    let mut out = Vec::new();
                    collide(&surface, hull, pose, seen, &mut out);
                    let gaps = out
                        .iter()
                        .flat_map(|m| m.points().iter().map(|p| p.gap).collect::<Vec<_>>());
                    let least = gaps.fold(SPECULATIVE, f32::min);
                    (
                        least,
                        out.first().and_then(|m| m.points().first().map(|p| p.at)),
                    )
                };
                let mut pose = Pose::new(Vec3::ZERO, dice.turn());
                let side = dice.way() * (4.0 * cell);
                let (mut near, mut far) = (-1.0, 4.0);
                for _ in 0..16 {
                    let middle = 0.5 * (near + far);
                    pose.at = Vec3::new(side.x, middle, side.z);
                    if look(&pose, &mut SurfaceContact::default()).0 < -0.002 {
                        near = middle;
                    } else {
                        far = middle;
                    }
                }
                pose.at.y = near;
                let mut seen = SurfaceContact::default();
                let Some(pivot) = look(&pose, &mut seen).1 else {
                    continue;
                };
                let spin = dice.way() * 0.02;
                for _ in 0..40 {
                    let turn = crate::math::turned(Quat::IDENTITY, spin);
                    pose.at = pivot + turn.rotate_vec(pose.at - pivot);
                    pose.turn = crate::math::unit(turn * pose.turn);
                    let known = look(&pose, &mut seen).0;
                    let anew = look(&pose, &mut SurfaceContact::default()).0;
                    if anew < -SLOP {
                        deep += 1;
                        worst[which] = worst[which].max(known - anew);
                    }
                }
            }
        }
    }
    println!("{deep} deep, missed at most {worst:?} m");
    // 0.077 if only the points on the triangle count.
    assert!(
        deep > 5000 && worst[0].max(worst[1]) < 0.045,
        "{deep} {worst:?}"
    );
}
