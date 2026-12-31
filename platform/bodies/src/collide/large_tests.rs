//! Large hulls: some of few corners, where all ways out can be tried and small ones say the same, and some
//! that are really large.

use std::sync::Arc;

use foundation::vec::DVec3;

use super::convex;
use super::tests::{
    Dice, ball, best_gap, capsule, check, cube, gap_along, odd_hulls, touch, try_pairs,
};
use crate::depth::depth_wide;
use crate::distance::{Cloud, Ends, Place, cores_wide};
use crate::hull::{Hull, Large};
use crate::manifold::{Cache, LocalManifold};
use crate::math::{Pose, Quat, Vec3, turned};
use crate::round::Round;
use crate::shape::Shape;
use crate::simd::Plain;
use crate::tuning::SPECULATIVE;

/// The same shape as a large hull.
pub fn large(shape: &Shape) -> Shape {
    match shape {
        Shape::Hull(h) => Shape::Large(Arc::new(Large::of(&h.corners))),
        other => other.clone(),
    }
}

/// A stone of so many corners, about half a metre in size.
pub fn stone(count: usize, dice: &mut Dice) -> Shape {
    let points: Vec<Vec3> = (0..count)
        .map(|_| dice.way() * Vec3::new(0.35, 0.25, 0.3))
        .collect();
    Shape::hull(&points).unwrap()
}

fn least(out: &LocalManifold) -> f32 {
    out.points().iter().fold(f32::MAX, |m, p| m.min(p.gap))
}

#[test]
fn large_hulls_agree_with_all_directions_tried() {
    let mut shapes: Vec<Shape> = odd_hulls().iter().map(large).collect();
    // The one with most corners takes most time.
    shapes.remove(3);
    shapes.extend([
        large(&cube(0.5, 0.3, 0.4)),
        large(&cube(2.0, 0.05, 0.6)),
        cube(0.5, 0.3, 0.4),
        capsule(0.7, 0.3),
        ball(0.5),
    ]);
    let (touching, deep) = try_pairs(&shapes, 60);
    assert!(touching > 1500 && deep > 400, "{touching} {deep}");
}

/// The way out that is found is the shortest there is, for pairs that are deep in each other too.
#[test]
fn the_way_out_is_the_shortest() {
    let mut dice = Dice::new(31);
    let shapes: Vec<Shape> = odd_hulls().iter().map(large).collect();
    let (mut worst, mut over) = (0f32, 0);
    for a in &shapes {
        for b in shapes.iter().chain([&capsule(0.7, 0.0), &ball(0.0)]) {
            for i in 0..40 {
                let pose = Pose::new(dice.vec() * (0.03 * i as f32), dice.turn());
                let (one, two) = (Cloud::of(a).unwrap(), Cloud::of(b).unwrap());
                let place = Place::from(&pose);
                let mut ends = Ends::default();
                let apart = cores_wide::<Plain>(&one, &two, &place, &mut ends, f64::INFINITY);
                if apart.gap > 0.0 {
                    continue;
                }
                over += 1;
                let found = depth_wide::<Plain>(&one, &two, &place, &mut ends).unwrap();
                let (gap, way) = (found.gap as f32, Vec3::from(found.normal));
                let best = best_gap(a, b, &pose);
                worst = worst.max(best - gap);
                // It really parts them, and the two points say so.
                assert!((gap_along(a, b, &pose, way) - gap).abs() < 1e-5);
                assert!(((found.b - found.a).dot(found.normal) - found.gap).abs() < 1e-6);
                assert!(gap >= best - 2e-5, "{gap} {best} {pose:?}");
            }
        }
    }
    println!("{over} over each other, the way out longer by {worst} m at most");
    assert!(over > 800, "{over}");
}

/// Round stones around one centre have no way out that is much shorter than others.
#[test]
fn stones_in_each_other_get_the_shortest_way_out_too() {
    let mut dice = Dice::new(5);
    for count in [300, 1000, 4000] {
        let (a, b) = (stone(count, &mut dice), stone(count, &mut dice));
        for i in 0..6 {
            let pose = Pose::new(dice.vec() * (0.02 * i as f32), dice.turn());
            let (one, two) = (Cloud::of(&a).unwrap(), Cloud::of(&b).unwrap());
            let place = Place::from(&pose);
            let mut ends = Ends::default();
            cores_wide::<Plain>(&one, &two, &place, &mut ends, f64::INFINITY);
            let found = depth_wide::<Plain>(&one, &two, &place, &mut ends).unwrap();
            let gap = found.gap as f32;
            assert!((gap_along(&a, &b, &pose, Vec3::from(found.normal)) - gap).abs() < 1e-5);
            assert!(((found.b - found.a).dot(found.normal) - found.gap).abs() < 1e-6);
            for _ in 0..3000 {
                let other = gap_along(&a, &b, &pose, dice.way());
                assert!(other <= gap + 2e-5, "{count} {i}: {gap} but {other}");
            }
        }
    }
}

/// Elsewhere, turned, stretched and mirrored it has the corners and faces that it had, and its triangles hold
/// what it weighs.
#[test]
fn a_large_hull_keeps_its_faces_wherever_it_is_put() {
    let mut dice = Dice::new(12);
    let Shape::Large(hull) = stone(1000, &mut dice) else {
        panic!("a large one")
    };
    for scale in [Vec3::splat(1.0), Vec3::new(2.0, 0.5, -1.5)] {
        let pose = Pose::new(dice.vec() * 20.0, dice.turn());
        let moved = hull.scaled(scale, &pose).unwrap();
        assert_eq!(moved.planes.len(), hull.planes.len());
        assert_eq!(moved.corners.len(), hull.corners.len());
        for (a, b) in hull.corners.iter().zip(&moved.corners) {
            assert_eq!(pose.point(*a * scale), *b);
        }
        for plane in &moved.planes {
            let highest = moved.corners[moved.support(plane.normal)];
            assert!(plane.distance(highest).abs() < 2e-5);
        }
        let grown = (scale.x * scale.y * scale.z).abs();
        assert!((moved.volume / hull.volume - grown).abs() < 1e-3);
        let tip = DVec3::from(moved.centre);
        let six = moved.triangles().iter().fold(0.0, |sum, corners| {
            let [a, b, c] = corners.map(|i| DVec3::from(moved.corners[i as usize]) - tip);
            sum + a.dot(b.cross(c))
        });
        assert!((six as f32 / 6.0 / moved.volume - 1.0).abs() < 1e-4);
    }
    assert!(hull.scaled(Vec3::splat(f32::MAX), &Pose::IDENTITY).is_err());
    assert!(hull.scaled(Vec3::X, &Pose::IDENTITY).is_err());
}

/// More corners than numbers for them: what is left out is next to nothing.
#[test]
fn a_hull_of_any_number_of_corners_has_all_of_them_in_it() {
    let mut dice = Dice::new(8);
    let points: Vec<Vec3> = (0..40_000)
        .map(|_| dice.way() * Vec3::new(0.5, 0.4, 0.3))
        .collect();
    let shape = Shape::hull(&points).unwrap();
    let Shape::Large(hull) = &shape else {
        panic!("a large one")
    };
    let count = hull.corners.len();
    println!("{count} corners of 40000");
    assert!(count > 5_000 && count + hull.planes.len() - 2 <= 65_535);
    for _ in 0..3000 {
        let way = dice.way();
        let far = points.iter().fold(f32::MIN, |m, p| m.max(p.dot(way)));
        let ours = hull.corners[hull.support(way)].dot(way);
        assert!((far - ours).abs() < 2e-4, "{far} {ours}");
    }
}

/// What is remembered from step to step gives what a fresh look gives, or something as good.
#[test]
fn large_hulls_remember_nothing_that_is_wrong() {
    let mut dice = Dice::new(3);
    let mut hulls = odd_hulls();
    let small = cube(0.5, 0.3, 0.6);
    let round = |r: Result<Round, _>| Shape::Round(Arc::new(r.unwrap()));
    let others = [
        large(&hulls[2]),
        large(&small),
        small,
        hulls.remove(3),
        capsule(0.6, 0.2),
        ball(0.4),
        round(Round::cylinder(0.4, 0.3, Pose::IDENTITY)),
        round(Round::cone(0.5, 0.4, Pose::IDENTITY)),
    ];
    let shapes = [
        large(&hulls[1]),
        large(&cube(0.7, 0.2, 0.5)),
        stone(1000, &mut dice),
        stone(4000, &mut dice),
    ];
    let (mut touching, mut worst) = (0, 0f32);
    for a in &shapes {
        for b in &others {
            for flip in [false, true] {
                let (a, b) = if flip && a.rank() == b.rank() {
                    (b, a)
                } else {
                    (a, b)
                };
                for _ in 0..12 {
                    let from = dice.way().normalize();
                    let mut pose = Pose::new(from * 2.0, dice.turn());
                    let (mut near, mut far) = (0.0, 3.0);
                    for _ in 0..14 {
                        let middle = 0.5 * (near + far);
                        pose.at = from * middle;
                        if touch(a, b, &pose).count > 0 {
                            near = middle;
                        } else {
                            far = middle;
                        }
                    }
                    let (way, spin) = (dice.vec() * 0.002 - from * 0.0004, dice.vec() * 0.02);
                    let mut cache = Cache::Nothing;
                    for _ in 0..60 {
                        let mut out = LocalManifold::default();
                        convex(a, b, &pose, &mut cache, &mut out);
                        let anew = touch(a, b, &pose);
                        let tell = || {
                            format!(
                                "{:?} {:?} {pose:?}\n{out:?}\n{anew:?}",
                                a.bounds(),
                                b.bounds()
                            )
                        };
                        if anew.count > 0 && least(&anew) < 0.7 * SPECULATIVE {
                            assert!(out.count > 0, "{}", tell());
                            touching += 1;
                            worst = worst.max(least(&out) - least(&anew));
                        }
                        for p in out.points() {
                            assert!(p.at.is_finite() && p.gap.is_finite(), "{}", tell());
                        }
                        pose.at += way;
                        pose.turn = turned(pose.turn, spin);
                    }
                }
            }
        }
    }
    println!("{touching} touching, missed at most {worst} m");
    assert!(touching > 10_000 && worst < 0.03, "{touching} {worst}");
}

/// With thousands of corners there is no trying all ways, but there is a small hull inside of it and what
/// each says about a ball, a box and a stone has to lie as close as the two hulls do.
#[test]
fn stones_of_thousands_of_corners_are_felt_as_they_are() {
    let mut dice = Dice::new(8);
    for count in [300, 1000, 4096] {
        let one = stone(count, &mut dice);
        let Shape::Large(hull) = &one else {
            panic!("{count} corners fit into a small hull")
        };
        let floor = cube(5.0, 0.5, 5.0);
        for round in 0..300 {
            let turn = dice.turn();
            let low = hull.corners.iter().map(|&p| turn.rotate_vec(p).y);
            let low = low.fold(f32::MAX, f32::min);
            let gap = dice.way().x * 0.018;
            let pose = Pose::new(Vec3::new(0.3, 0.5 - low + gap, -0.2), turn);
            let out = touch(&floor, &one, &pose);
            assert!(
                out.normal.approx_eq(Vec3::Y, 1e-4),
                "{count} {round} {out:?}"
            );
            assert!(
                (least(&out) - gap).abs() < 1e-5,
                "{count} {round} {gap} {out:?}"
            );
            check(&floor, &one, &pose, &out, 2.0);
            // The other way around.
            let back = touch(&one, &floor, &pose.seen(&Pose::IDENTITY));
            assert!((least(&back) - gap).abs() < 1e-5);
            assert_eq!(back.count, out.count);
        }
    }
}

#[test]
fn a_disc_of_two_thousand_sides_rests_on_four_points_far_out() {
    let ring = |y: f32| {
        (0..2000).map(move |i| {
            let (sin, cos) = (i as f64 * std::f64::consts::TAU / 2000.0).sin_cos();
            Vec3::new(0.5 * cos as f32, y, 0.5 * sin as f32)
        })
    };
    let points: Vec<Vec3> = ring(-0.1).chain(ring(0.1)).collect();
    let disc = Shape::hull(&points).unwrap();
    assert!(matches!(disc, Shape::Large(_)));
    let floor = cube(5.0, 0.5, 5.0);
    for (below, up) in [(&floor, 0.5), (&disc, 0.1)] {
        let out = touch(
            below,
            &disc,
            &Pose::new(Vec3::Y * (up + 0.099), Quat::IDENTITY),
        );
        assert_eq!(out.count, 4, "{out:?}");
        assert!(out.normal.approx_eq(Vec3::Y, 1e-5));
        for i in 0..16 {
            let (sin, cos) = (i as f32 * 0.4).sin_cos();
            let far = |m: f32, p: &crate::manifold::LocalPoint| m.max(p.at.x * cos + p.at.z * sin);
            assert!(
                out.points().iter().fold(f32::MIN, far) > 0.25,
                "{i} {out:?}"
            );
        }
        for p in out.points() {
            assert!((p.gap + 0.001).abs() < 1e-5, "{out:?}");
        }
    }
}

/// Along any way the corner that is found is the farthest, and the box and the mass are those of a small
/// hull of the same corners.
#[test]
fn a_large_hull_is_what_a_small_one_of_the_same_corners_is() {
    let mut dice = Dice::new(12);
    for shape in odd_hulls() {
        let (Shape::Hull(small), Shape::Large(big)) = (&shape, &large(&shape)) else {
            unreachable!()
        };
        assert_eq!(small.planes.len(), big.planes.len());
        let (one, two) = (shape.mass(700.0), Shape::Large(big.clone()).mass(700.0));
        assert!((one.mass / two.mass - 1.0).abs() < 1e-5);
        assert!(one.centre.approx_eq(two.centre, 1e-6) && one.inertia.approx_eq(two.inertia, 1e-3));
        assert!((small.inner - big.inner).abs() < 1e-6);
        for _ in 0..200 {
            let pose = Pose::new(dice.vec(), dice.turn());
            let (one, two) = (small.bounds_in(&pose), big.bounds_in(&pose));
            assert!(one.min.approx_eq(two.min, 1e-6) && one.max.approx_eq(two.max, 1e-6));
        }
    }
    for count in [1000, 4096, 9000] {
        let Shape::Large(big) = stone(count, &mut dice) else {
            unreachable!()
        };
        let normals = big.planes.iter().map(|p| p.normal);
        let ways = (0..2000).map(|_| dice.way()).chain(normals).chain([
            Vec3::X,
            -Vec3::Y,
            Vec3::Z,
            Vec3::ZERO,
        ]);
        for way in ways {
            let far = big.corners.iter().fold(f32::MIN, |m, p| m.max(p.dot(way)));
            let found = big.corners[big.support(way)].dot(way);
            assert!(found >= far - 1e-6, "{count} {way:?}: {found} {far}");
        }
    }
}

/// What a small hull says about what is far away or deep, the large one says too.
#[test]
fn rays_and_casts_meet_both_kinds_alike() {
    let mut dice = Dice::new(14);
    for shape in odd_hulls() {
        let big = large(&shape);
        let (mut hits, mut casts) = (0, 0);
        for _ in 0..500 {
            let (from, way) = (dice.vec() * 2.0, dice.way());
            let same = |a: Option<f32>, b: Option<f32>| match (a, b) {
                (Some(a), Some(b)) => (a - b).abs() < 1e-4,
                (a, b) => a == b,
            };
            let rays = [&shape, &big].map(|s| s.ray(from, way, 5.0).map(|h| h.part));
            assert!(same(rays[0], rays[1]), "{rays:?}");
            hits += usize::from(rays[0].is_some());
            let near = [&shape, &big].map(|s| s.closest(from, 5.0).map(|n| n.gap));
            assert!(same(near[0], near[1]), "{near:?}");
            let pose = Pose::new(from * 1.5, dice.turn());
            let cast = crate::cast::Cast::new(-from.normalize(), 4.0);
            let met = [&shape, &big].map(|s| {
                let hit = s.cast(&cube(0.2, 0.1, 0.3), &pose, &cast);
                hit.map(|h| h.part)
            });
            assert!(same(met[0], met[1]), "{met:?}");
            casts += usize::from(met[0].is_some());
        }
        assert!(hits > 5 && casts > 200, "{hits} {casts}");
    }
}

#[test]
fn too_many_corners_and_too_thin_ones_are_errors_not_panics() {
    let mut dice = Dice::new(2);
    let mut flat: Vec<Vec3> = (0..1000).map(|_| dice.way()).collect();
    flat.iter_mut().for_each(|p| p.y = 0.0);
    assert!(Shape::hull(&flat).is_err());
    flat[7].x = f32::NAN;
    assert!(Shape::hull(&flat).is_err());
    assert!(Shape::hull(&[]).is_err());
    let same = Hull::of(&(0..8).map(|_| dice.way()).collect::<Vec<_>>()).unwrap();
    assert_eq!(
        Shape::hull(&same.corners),
        Hull::of(&same.corners).map(|h| Shape::Hull(h.into()))
    );
}
