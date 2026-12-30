//! Cylinders and cones against what is known of them, and against every direction there is.

use std::f32::consts::PI;
use std::sync::Arc;

use super::*;
use crate::collide::convex;
use crate::collide::tests::Dice;
use crate::manifold::{Cache, LocalManifold};
use crate::math::Quat;
use crate::shape::{Capsule, Shape, Sphere};
use crate::tuning::{SLOP, SPECULATIVE};

fn cylinder(radius: f32, half: f32) -> Shape {
    let round = Round::cylinder(radius, half, Pose::IDENTITY);
    Shape::Round(Arc::new(round.unwrap()))
}

fn round(bottom: f32, top: f32, half: f32, pose: Pose) -> Round {
    Round::new(bottom, top, half, pose).unwrap()
}

fn cube(half: Vec3) -> Shape {
    Shape::Hull(Arc::new(Hull::cube(half).unwrap()))
}

fn all_kinds(dice: &mut Dice) -> Vec<Round> {
    let mut some = Vec::new();
    for (bottom, top, half) in [
        (0.5, 0.5, 0.4),
        (0.2, 0.2, 1.0),
        (0.6, 0.6, 0.05),
        (0.5, 0.0, 0.5),
        (0.0, 0.4, 0.6),
        (0.6, 0.3, 0.3),
    ] {
        let pose = Pose::new(dice.vec() * 0.3, dice.turn());
        some.push(round(bottom, top, half, pose));
        some.push(round(bottom, top, half, Pose::IDENTITY));
    }
    some
}

#[test]
fn what_cannot_be_round_says_why() {
    let new = |a, b, h| Round::new(a, b, h, Pose::IDENTITY).map(|_| ());
    assert_eq!(new(0.0, 0.0, 1.0), Err(ShapeError::TooThin));
    assert_eq!(new(1.0, 1.0, 0.0), Err(ShapeError::TooThin));
    assert_eq!(new(-1.0, 1.0, 1.0), Err(ShapeError::TooThin));
    assert_eq!(new(f32::NAN, 1.0, 1.0), Err(ShapeError::NotFinite));
    assert_eq!(new(1.0, 1.0, f32::INFINITY), Err(ShapeError::NotFinite));
    assert_eq!(new(1.0, 0.0, 1.0), Ok(()));
}

/// Points all over it, on the rims most of all.
fn points_on(round: &Round, dice: &mut Dice) -> Vec<Vec3> {
    let mut some = Vec::new();
    for _ in 0..200 {
        let y = (1.5 * dice.one()).clamp(-1.0, 1.0) * round.half_height;
        let (sin, cos) = (dice.one() * PI).sin_cos();
        let r = round.side(y).0;
        some.push(round.pose.point(Vec3::new(r * cos, y, r * sin)));
    }
    some
}

#[test]
fn it_can_be_scaled() {
    let mut dice = Dice::new(8);
    let (mut rounds, mut ovals) = (0, 0);
    for round in all_kinds(&mut dice) {
        let upright = round.pose.turn == Quat::IDENTITY;
        for scale in [
            Vec3::splat(2.5),
            Vec3::splat(-0.4),
            Vec3::new(2.0, -2.0, 2.0),
            Vec3::new(1.5, 0.3, -1.5),
            Vec3::new(1.0, 1.0, 2.0),
        ] {
            let pose = Pose::new(dice.vec(), dice.turn());
            let size = scale.abs();
            let shape = round.scaled(scale, &pose).unwrap();
            let still = size.x == size.z && (size.y == size.x || upright);
            assert_eq!(
                matches!(shape, Shape::Round(_)),
                still,
                "{scale:?} {round:?}"
            );
            for p in points_on(&round, &mut dice) {
                let p = pose.point(p * scale);
                match &shape {
                    Shape::Round(r) => {
                        rounds += 1;
                        assert!(
                            r.closest(p).2.abs() < 3e-6 * (1.0 + p.length()),
                            "{scale:?}"
                        );
                    }
                    Shape::Hull(h) => {
                        ovals += 1;
                        let far = |m: f32, plane: &crate::hull::Plane| m.max(plane.distance(p));
                        let out = h.planes.iter().fold(f32::MIN, far);
                        assert!(out < 1e-5 && out > -0.01, "{out} {scale:?}");
                    }
                    _ => unreachable!("neither"),
                }
            }
        }
    }
    assert!(rounds > 5000 && ovals > 2000, "{rounds} {ovals}");
    let flat =
        round(0.5, 0.5, 0.5, Pose::IDENTITY).scaled(Vec3::new(1.0, 0.0, 1.0), &Pose::IDENTITY);
    assert_eq!(flat, Err(ShapeError::TooThin));
}

/// What moves fast is stopped by the hull, so nothing round may stick out of that.
#[test]
fn the_hull_lies_around_it() {
    let mut dice = Dice::new(9);
    for round in all_kinds(&mut dice) {
        let wide = round.bottom.max(round.top);
        for p in points_on(&round, &mut dice) {
            let out = round
                .hull
                .planes
                .iter()
                .fold(f32::MIN, |m, plane| m.max(plane.distance(p)));
            assert!(out < 1e-6, "{out}");
        }
        for &corner in &round.hull.corners {
            assert!(round.closest(corner).2 < 0.003 * wide);
        }
    }
}

#[test]
fn mass_is_what_the_books_say() {
    let close = |a: f32, b: f32| assert!((a / b - 1.0).abs() < 1e-5, "{a} {b}");
    let (r, h) = (0.7, 1.6);
    let m = round(r, r, 0.5 * h, Pose::IDENTITY).mass(3.0);
    close(m.mass, 3.0 * PI * r * r * h);
    close(m.inertia.cols[1].y, 0.5 * m.mass * r * r);
    close(m.inertia.cols[0].x, m.mass * (3.0 * r * r + h * h) / 12.0);
    // A cone upside down and somewhere else.
    let pose = Pose::new(Vec3::new(1.0, 2.0, 3.0), Quat::new(0.0, 0.0, 0.0, 1.0));
    let m = round(r, 0.0, 0.5 * h, pose).mass(3.0);
    close(m.mass, PI * r * r * h);
    assert!(
        m.centre
            .approx_eq(Vec3::new(1.0, 2.0 + 0.25 * h, 3.0), 1e-6)
    );
    close(m.inertia.cols[1].y, 0.3 * m.mass * r * r);
    close(
        m.inertia.cols[2].z,
        m.mass * (0.15 * r * r + 0.0375 * h * h),
    );
}

#[test]
fn bounds_and_balls_fit_exactly() {
    let mut dice = Dice::new(1);
    for round in all_kinds(&mut dice) {
        let bounds = round.bounds();
        for (axis, low, high) in [
            (Vec3::X, bounds.min.x, bounds.max.x),
            (Vec3::Y, bounds.min.y, bounds.max.y),
            (Vec3::Z, bounds.min.z, bounds.max.z),
        ] {
            assert!((round.support(axis).dot(axis) - high).abs() < 1e-5);
            assert!((round.support(-axis).dot(axis) - low).abs() < 1e-5);
        }
        let centre = round.mass(1.0).centre;
        let (inner, outer) = round.inner_and_outer(centre);
        assert!(inner > 0.0);
        let (mut near, mut far) = (f32::MAX, 0f32);
        for _ in 0..20000 {
            let way = dice.way();
            let p = round.support(way);
            near = near.min((p - centre).dot(way));
            far = far.max(p.distance(centre));
        }
        assert!(near > inner - 1e-4 && far < outer + 1e-5, "{round:?}");
        assert!(far > outer - 0.02, "{far} {outer}");
    }
}

#[test]
fn the_closest_point_is_where_a_plane_fits_between() {
    let mut dice = Dice::new(2);
    for round in all_kinds(&mut dice) {
        for _ in 0..3000 {
            let p = round.pose.point(dice.vec() * 1.2);
            let (on, normal, far) = round.closest(p);
            assert!((normal.length() - 1.0).abs() < 1e-3, "{normal:?} {far}");
            let rest = (p - on - normal * far).length();
            assert!(
                rest < 1e-4,
                "{rest} {far} {on:?} {normal:?} {p:?} {round:?}"
            );
            // All of it is behind the plane.
            let reach = round.support(normal).dot(normal);
            assert!((reach - on.dot(normal)).abs() < 3e-4, "{far} {normal:?}");
        }
    }
}

#[test]
fn rays_end_where_it_begins() {
    let mut dice = Dice::new(3);
    let (mut hits, mut misses, mut within) = (0, 0, 0);
    for round in all_kinds(&mut dice) {
        for _ in 0..3000 {
            let from = round.pose.point(dice.vec() * 1.2);
            let way = round.pose.point(dice.vec() * 0.7) - from;
            let outside = |t: f64| {
                let p = from + way * t as f32;
                round.closest(p).2
            };
            if let Some((part, normal)) = round.ray(from.into(), way.into()) {
                if normal == DVec3::ZERO {
                    assert!(part == 0.0 && outside(0.0) < 1e-5);
                    within += 1;
                    continue;
                }
                hits += 1;
                assert!(outside(part).abs() < 1e-5, "{part} {round:?}");
                assert!(normal.dot(way.into()) <= 1e-6);
                assert!((normal.length() - 1.0).abs() < 1e-6);
                for i in 0..20 {
                    assert!(outside(part * f64::from(i) / 20.0) > -1e-5);
                }
            } else {
                misses += 1;
                for i in 0..60 {
                    assert!(outside(f64::from(i) / 20.0) > -1e-5);
                }
            }
        }
    }
    assert!(
        hits > 5000 && misses > 1000 && within > 500,
        "{hits} {misses} {within}"
    );
}

/// How far two shapes are apart along `way`, which leads from the first to the second.
fn apart(a: &Shape, b: &Shape, b_in_a: &Pose, way: Vec3) -> f32 {
    let reach = |shape: &Shape, way: Vec3| match shape {
        Shape::Round(r) => r.support(way).dot(way),
        Shape::Hull(h) => h.corners[h.support(way)].dot(way),
        Shape::Capsule(c) => c.a.dot(way).max(c.b.dot(way)) + c.radius,
        Shape::Sphere(s) => s.centre.dot(way) + s.radius,
        _ => unreachable!("not convex"),
    };
    b_in_a.at.dot(way) - reach(a, way) - reach(b, b_in_a.way_in(-way))
}

/// The best of many directions, and then of ever smaller changes to it.
fn best_apart(a: &Shape, b: &Shape, b_in_a: &Pose, from: Vec3, dice: &mut Dice) -> f32 {
    let mut best = (apart(a, b, b_in_a, from), from);
    let mut size = 1.0;
    for i in 0..400 {
        let way = (best.1 + dice.vec() * size).normalize();
        let far = apart(a, b, b_in_a, way);
        if far > best.0 {
            best = (far, way);
        }
        if i > 100 {
            size *= 0.97;
        }
    }
    best.0
}

#[test]
fn everything_round_agrees_with_all_directions_tried() {
    let mut dice = Dice::new(4);
    let rounds: Vec<Shape> = all_kinds(&mut dice)
        .into_iter()
        .map(|r| Shape::Round(Arc::new(r)))
        .collect();
    let others = [
        cube(Vec3::new(0.5, 0.3, 0.7)),
        cube(Vec3::new(3.0, 0.5, 3.0)),
        Shape::Capsule(Capsule {
            a: Vec3::X * -0.5,
            b: Vec3::X * 0.5,
            radius: 0.2,
        }),
        Shape::Sphere(Sphere {
            centre: Vec3::ZERO,
            radius: 0.4,
        }),
        cylinder(0.4, 0.5),
        Shape::Round(Arc::new(round(0.5, 0.0, 0.5, Pose::IDENTITY))),
    ];
    let mut touching = 0;
    let (mut worst, mut exact, mut far_off) = (0f32, 0, 0);
    let mut moves = Dice::new(5);
    let (mut later, mut kept, mut lost) = (0, 0, 0f32);
    for a in &rounds {
        for b in &others {
            let (a, b) = if a.rank() >= b.rank() { (a, b) } else { (b, a) };
            for _ in 0..60 {
                // Just touching, or a little inside of each other.
                let way = dice.way();
                let mut pose = Pose::new(way * 2.0, dice.turn());
                for _ in 0..12 {
                    let far = best_apart(a, b, &pose, way, &mut dice);
                    pose.at -= way * (far + 0.004);
                }
                let (mut out, mut cache) = (LocalManifold::default(), Cache::Nothing);
                convex(a, b, &pose, &mut cache, &mut out);
                let mut best = best_apart(a, b, &pose, way, &mut dice);
                for _ in 0..if out.count == 0 { 100 } else { 0 } {
                    let from = dice.way();
                    best = best.max(best_apart(a, b, &pose, from, &mut dice));
                }
                if best < -0.03 || best > 0.9 * SPECULATIVE {
                    continue;
                }
                touching += 1;
                let (box_a, box_b) = (a.bounds(), b.bounds());
                assert!(out.count > 0, "{best} {box_a:?} {box_b:?} {pose:?}");
                let least = out.points().iter().fold(f32::MAX, |m, p| m.min(p.gap));
                let along = apart(a, b, &pose, out.normal);
                // What was tried finds only the best way nearby.
                let best = best.max(along);
                worst = worst.max((least - best).abs());
                let about = || {
                    format!(
                        "{least} {along} {best} {out:?}\n{:?}\n{:?}\n{pose:?}",
                        a.bounds(),
                        b.bounds()
                    )
                };
                // As deep as they really are, and pushed apart by no more than the points say.
                // As deep as they really are, which pushes them just free of each other.
                assert!((least - best).abs() < 2.0 * SLOP, "{}", about());
                assert!((along - least).abs() < 0.15 * SLOP, "{}", about());
                // Rarely another way out is a little better.
                far_off += usize::from((least - best).abs() > 0.5 * SLOP);
                exact += usize::from(along > best - 0.1 * SLOP);
                // A few steps later, going on from what it remembers.
                let (move_on, spin) = (moves.vec() * 0.002, moves.vec() * 0.02);
                for _ in 0..4 {
                    pose.at += move_on;
                    pose.turn = crate::math::turned(pose.turn, spin);
                    convex(a, b, &pose, &mut cache, &mut out);
                }
                let mut anew = LocalManifold::default();
                convex(a, b, &pose, &mut Cache::Nothing, &mut anew);
                let gap = |out: &LocalManifold| {
                    let along = apart(a, b, &pose, out.normal);
                    let least = out.points().iter().fold(f32::MAX, |m, p| m.min(p.gap));
                    assert!(
                        (along - least).abs() < 0.15 * SLOP,
                        "{along} {out:?} {pose:?}"
                    );
                    along
                };
                if anew.count == 0 || out.count == 0 {
                    let some = if out.count > 0 { &out } else { &anew };
                    assert!(some.count == 0 || gap(some) > 0.9 * SPECULATIVE, "{some:?}");
                    continue;
                }
                let (best, along) = (gap(&anew).max(gap(&out)), gap(&out));
                later += 1;
                lost = lost.max(best - along);
                kept += usize::from(along > best - 0.1 * SLOP);
            }
        }
    }
    println!("{touching} touch, {exact} along the best way, {far_off} far off, {worst} at most");
    println!("{later} later, {kept} still, off by {lost} at most");
    assert!(later > 3000 && kept * 100 > later * 97 && lost < 1.5 * SLOP);
    assert!(touching > 3000 && exact * 100 > touching * 97 && far_off * 1000 < touching);
}

/// It must be equally high however it is turned about its axis, and touch along one line only.
#[test]
fn a_cylinder_rolls_over_the_ground_without_steps() {
    let ground = cube(Vec3::new(5.0, 0.5, 5.0));
    let lying = Quat::new(0.5f32.sqrt(), 0.5f32.sqrt(), 0.0, 0.0);
    for (shape, up) in [(cylinder(0.5, 0.4), 0.5), (cylinder(0.05, 0.4), 0.05)] {
        let mut cache = Cache::Nothing;
        let mut features = Vec::new();
        for i in 0..500 {
            let (sin, cos) = (i as f32 * 0.0137).sin_cos();
            let pose = Pose::new(
                Vec3::Y * (0.5 + up - 0.001),
                lying * Quat::new(cos, 0.0, sin, 0.0),
            );
            let mut out = LocalManifold::default();
            convex(&ground, &shape, &pose, &mut cache, &mut out);
            assert!(out.normal.approx_eq(Vec3::Y, 1e-5));
            let deep: Vec<_> = out.points().iter().filter(|p| p.gap < 1e-4).collect();
            assert_eq!(deep.len(), 2, "{i} {out:?}");
            for p in &deep {
                assert!((p.gap + 0.001).abs() < 2e-6, "{i} {out:?}");
                assert!(p.at.x.abs() < 1e-5 && (p.at.z.abs() - 0.4).abs() < 1e-5);
            }
            let mut names: Vec<u32> = deep.iter().map(|p| p.feature).collect();
            names.sort_unstable();
            features.push(names);
        }
        features.dedup();
        assert_eq!(features.len(), 1, "the points keep their names");
    }
}

#[test]
fn points_exist_before_a_round_thing_touches() {
    let ground = cube(Vec3::new(5.0, 0.5, 5.0));
    for half in [0.5, 0.05] {
        for (gap, some) in [(0.9, true), (1.1, false)] {
            let pose = Pose::new(Vec3::Y * (0.5 + half + gap * SPECULATIVE), Quat::IDENTITY);
            let mut out = LocalManifold::default();
            convex(
                &ground,
                &cylinder(0.5, half),
                &pose,
                &mut Cache::Nothing,
                &mut out,
            );
            assert_eq!(out.count > 0, some, "{out:?}");
        }
    }
}
