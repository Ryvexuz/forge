//! What bodies feel of a surface: that they feel all of it, and nothing that is not there.

use std::sync::Arc;

use super::tests::ground;
use super::{Height, Mesh, Surface, collide, normal};
use crate::collide::large_tests::{large, stone};
use crate::contact::SurfaceContact;
use crate::distance::{Cloud, Ends, distance};
use crate::hull::Hull;
use crate::manifold::{LocalManifold, LocalPoint};
use crate::math::{Aabb, Pose, Quat, Vec3, boxed, quat_from_axis_angle};
use crate::shape::{Capsule, Shape, Sphere};
use crate::tree::tests::Dice;
use crate::tuning::{MOST_MANIFOLDS, SURFACE_REST};

fn cube(x: f32, y: f32, z: f32) -> Shape {
    Shape::Hull(Arc::new(Hull::cube(Vec3::new(x, y, z)).unwrap()))
}

fn ball(radius: f32) -> Shape {
    Shape::Sphere(Sphere {
        centre: Vec3::ZERO,
        radius,
    })
}

fn capsule(half: Vec3, radius: f32) -> Shape {
    Shape::Capsule(Capsule {
        a: -half,
        b: half,
        radius,
    })
}

fn bodies() -> Vec<Shape> {
    vec![
        cube(0.5, 0.5, 0.5),
        cube(1.7, 0.03, 0.1),
        ball(0.4),
        capsule(Vec3::X * 0.6, 0.3),
        capsule(Vec3::Y * 0.6, 0.3),
        large(&cube(0.5, 0.5, 0.5)),
        large(&cube(1.7, 0.03, 0.1)),
        stone(1000, &mut crate::collide::tests::Dice::new(4)),
    ]
}

fn mesh(vertices: &[Vec3], triangles: &[[u32; 3]]) -> Shape {
    Shape::Mesh {
        mesh: Arc::new(Mesh::new(vertices, triangles).unwrap()),
        scale: Vec3::ONE,
    }
}

fn touch(surface: &Surface, body: &Shape, pose: &Pose) -> Vec<LocalManifold> {
    let mut out = Vec::new();
    collide(
        surface,
        body,
        pose,
        &mut SurfaceContact::default(),
        &mut out,
    );
    out
}

fn least(all: &[LocalManifold]) -> f32 {
    let points = all.iter().flat_map(|m| m.points());
    points.fold(f32::MAX, |m, p| m.min(p.gap))
}

/// How far a body is from the nearest triangle, by asking all of them.
fn gap(surface: &Surface, body: &Shape, pose: &Pose) -> f32 {
    let cloud = Cloud::of(body).unwrap();
    let more = Vec3::splat(0.1);
    let area = boxed(body.bounds(), pose);
    let area = Aabb::new(area.min - more, area.max + more);
    let mut near = Vec::new();
    surface.near(&area, &mut near);
    near.into_iter().fold(f32::MAX, |least, t| {
        let triangle = Cloud::triangle(surface.corners(t));
        least.min(distance(&triangle, &cloud, pose, &mut Ends::default()).gap)
    })
}

/// How far the lowest point of a body is above zero.
fn lowest(body: &Shape, turn: Quat) -> f32 {
    match body {
        Shape::Hull(h) => {
            let heights = h.corners.iter().map(|&c| turn.rotate_vec(c).y);
            heights.fold(f32::MAX, f32::min)
        }
        Shape::Large(h) => {
            let heights = h.corners.iter().map(|&c| turn.rotate_vec(c).y);
            heights.fold(f32::MAX, f32::min)
        }
        Shape::Capsule(c) => turn.rotate_vec(c.a).y.min(turn.rotate_vec(c.b).y) - c.radius,
        Shape::Sphere(s) => -s.radius,
        _ => 0.0,
    }
}

/// Sliding, turning and leaning a little, a body on flat ground meets one plane that points up,
/// whatever the triangles look like.
#[test]
fn flat_ground_of_many_triangles_feels_like_one_plane() {
    let mut dice = Dice::new(11);
    let (vertices, triangles) = ground(14, &mut dice, |_, _| 0.0);
    let shape = mesh(&vertices, &triangles);
    let surface = Surface::of(&shape).unwrap();
    for (which, body) in bodies().iter().enumerate() {
        let (inner, _) = body.inner_and_outer(Vec3::ZERO);
        let mut seen = SurfaceContact::default();
        let mut out = Vec::new();
        for step in 0..3000 {
            let part = step as f32 / 3000.0;
            let lean = quat_from_axis_angle(dice.vec(1.0).normalize(), dice.range(0.0, 0.01));
            let turn = lean * quat_from_axis_angle(Vec3::Y, 9.0 * part);
            // From well apart to a little too deep, and at times far too deep.
            let deepest = if step % 4 == 0 {
                -0.6 * inner.min(0.2)
            } else {
                -0.008
            };
            let above = dice.range(deepest, 0.012);
            let at = Vec3::new(9.0 * part - 4.5, above - lowest(body, turn), 3.0 * part);
            let pose = Pose::new(at, turn);
            collide(&surface, body, &pose, &mut seen, &mut out);
            let tell = || format!("body {which} step {step} {pose:?}: {out:?}");
            assert_eq!(out.len(), 1, "{}", tell());
            assert!(out[0].normal.y > 0.999_999, "{}", tell());
            assert!(
                (least(&out) - (above - SURFACE_REST)).abs() < 2e-4,
                "{}",
                tell()
            );
            for p in out[0].points() {
                // Halfway between the plane that things rest on and the body.
                assert!(
                    (p.at.y - SURFACE_REST - 0.5 * p.gap).abs() < 1e-4,
                    "{}",
                    tell()
                );
            }
        }
    }
}

/// Wherever a body is close to a surface there is a point that says so, and where it is not there
/// is none.
#[test]
fn nothing_near_goes_unnoticed() {
    let mut dice = Dice::new(5);
    let rough =
        |x: f32, z: f32| 0.6 * (1.7 * x).sin() * (1.3 * z).cos() + 0.2 * (4.0 * x + z).sin();
    let (vertices, triangles) = ground(16, &mut dice, rough);
    let shape = mesh(&vertices, &triangles);
    let surface = Surface::of(&shape).unwrap();
    for (which, body) in bodies().iter().enumerate() {
        let mut met = 0;
        for round in 0..2500 {
            let turn = quat_from_axis_angle(dice.vec(1.0).normalize(), dice.range(0.0, 3.1));
            let side = Vec3::new(dice.range(-5.0, 5.0), 0.0, dice.range(-5.0, 5.0));
            // Down until it is this far away.
            let wanted = dice.range(0.001, 0.014);
            let mut pose = Pose::new(side + Vec3::Y * 3.5, turn);
            for _ in 0..60 {
                let gap = gap(&surface, body, &pose);
                if gap < wanted + 1e-4 {
                    break;
                }
                pose.at.y -= gap.min(0.2) - wanted * 0.99;
            }
            let gap = gap(&surface, body, &pose);
            if !(0.0005..0.015).contains(&gap) {
                continue;
            }
            met += 1;
            let found = touch(&surface, body, &pose);
            let tell = || format!("body {which} round {round} gap {gap} {pose:?}: {found:#?}");
            assert!(
                !found.is_empty() && found.len() <= MOST_MANIFOLDS,
                "{}",
                tell()
            );
            let least = least(&found);
            // Along the normal of a face it can be nearer than the nearest points are.
            assert!(least <= gap - SURFACE_REST + 0.004, "{least} {}", tell());
            for m in &found {
                assert!((m.normal.length() - 1.0).abs() < 1e-5, "{}", tell());
                assert!(m.normal.y > 0.0, "{}", tell());
            }
        }
        assert!(met > 1500, "{which} {met}");
    }
}

/// A box of triangles is felt like a box, from all sides.
#[test]
fn a_box_of_triangles_is_a_box() {
    let mut dice = Dice::new(17);
    let half = Vec3::new(1.0, 0.6, 1.4);
    let hull = Arc::new(Hull::cube(half).unwrap());
    let mut triangles = Vec::new();
    for face in 0..hull.faces.len() {
        let first = hull.faces[face];
        let mut ring = Vec::new();
        let mut edge = first;
        loop {
            ring.push(u32::from(hull.edges[edge as usize].from));
            edge = hull.edges[edge as usize].next;
            if edge == first {
                break;
            }
        }
        triangles.extend([[ring[0], ring[1], ring[2]], [ring[0], ring[2], ring[3]]]);
    }
    let shape = mesh(&hull.corners, &triangles);
    let surface = Surface::of(&shape).unwrap();
    for t in 0..surface.triangles() {
        let p = surface.corners(t);
        assert!(normal(&p).dot(p[0]) > 0.0);
    }
    let solid = Cloud::hull(&hull);
    for (which, body) in bodies().iter().enumerate() {
        let cloud = Cloud::of(body).unwrap();
        let mut met = 0;
        for round in 0..3000 {
            let turn = quat_from_axis_angle(dice.vec(1.0).normalize(), dice.range(0.0, 3.1));
            let mut pose = Pose::new(dice.vec(1.0).normalize() * 4.0, turn);
            let wanted = dice.range(0.0005, 0.01);
            for _ in 0..80 {
                let apart = distance(&solid, &cloud, &pose, &mut Ends::default());
                if apart.gap <= wanted + 1e-4 {
                    break;
                }
                pose.at -= apart.normal * (0.7 * (apart.gap - wanted) + 1e-5);
            }
            let apart = distance(&solid, &cloud, &pose, &mut Ends::default());
            if !(0.0002..0.012).contains(&apart.gap) {
                continue;
            }
            met += 1;
            let found = touch(&surface, body, &pose);
            let tell = || format!("body {which} round {round} {apart:?} {pose:?}: {found:#?}");
            assert!(!found.is_empty(), "{}", tell());
            let best = found
                .iter()
                .fold(-1f32, |m, f| m.max(f.normal.dot(apart.normal)));
            assert!(best > 0.6, "{best} {}", tell());
            let least = least(&found);
            assert!(least <= apart.gap - SURFACE_REST + 0.004, "{}", tell());
            // None of them may say that it is deep inside.
            assert!(least > -SURFACE_REST - 0.02, "{}", tell());
        }
        assert!(met > 1500, "{which} {met}");
    }
}

/// A body that lies still over many triangles gets the same points in the same order each time, and
/// one that slides keeps those at its own corners.
#[test]
fn points_have_the_same_names_from_step_to_step() {
    let mut dice = Dice::new(23);
    let (vertices, triangles) = ground(14, &mut dice, |_, _| 0.0);
    let shape = mesh(&vertices, &triangles);
    let surface = Surface::of(&shape).unwrap();
    let body = cube(1.3, 0.4, 0.8);
    let mut seen = SurfaceContact::default();
    let mut names = None;
    for step in 0..1500 {
        let part = step as f32 / 1500.0;
        let turn = quat_from_axis_angle(Vec3::Y, 2.0 * part);
        let at = Vec3::new(6.0 * part - 3.0, 0.4 + SURFACE_REST, 2.0 * part);
        let mut out = Vec::new();
        collide(&surface, &body, &Pose::new(at, turn), &mut seen, &mut out);
        let found: Vec<u32> = out[0].points().iter().map(|p| p.feature).collect();
        assert_eq!(found.len(), 4);
        assert_eq!(*names.get_or_insert(found.clone()), found, "step {step}");
    }
}

/// Things that fall onto uneven ground in steps of any length feel it from as far away as they should,
/// whatever was near them in the step before.
#[test]
fn what_comes_nearer_step_by_step_is_seen_in_time() {
    let mut dice = Dice::new(7);
    let waves = |x: f32, z: f32| 0.3 * (0.9 * x).sin() * (0.7 * z).cos();
    let (vertices, triangles) = ground(16, &mut dice, waves);
    let shape = mesh(&vertices, &triangles);
    let surface = Surface::of(&shape).unwrap();
    let mut felt = 0;
    for body in bodies() {
        for _ in 0..200 {
            let mut seen = SurfaceContact::default();
            let mut out = Vec::new();
            let turn = quat_from_axis_angle(dice.vec(1.0).normalize(), dice.range(0.0, 3.1));
            let side = Vec3::new(dice.range(-5.0, 5.0), 0.0, dice.range(-5.0, 5.0));
            let mut pose = Pose::new(side + Vec3::Y * 1.5, turn);
            for _ in 0..200 {
                pose.at.y -= dice.range(0.0, 0.05);
                collide(&surface, &body, &pose, &mut seen, &mut out);
                let fresh = touch(&surface, &body, &pose);
                assert_eq!(out.is_empty(), fresh.is_empty(), "{body:?} {pose:?}");
                if !out.is_empty() {
                    felt += 1;
                    break;
                }
            }
        }
    }
    assert!(felt > 150 * bodies().len(), "{felt}");
}

/// A mesh with a scale is felt like one whose corners were scaled before, also if it is mirrored, and not
/// the same along each axis.
#[test]
fn a_scale_is_the_same_as_other_corners() {
    let mut dice = Dice::new(11);
    let hills = |x: f32, z: f32| 0.4 * (1.1 * x).sin() * (0.8 * z).cos();
    let (vertices, triangles) = ground(12, &mut dice, hills);
    let one = Arc::new(Mesh::new(&vertices, &triangles).unwrap());
    let mut touched = 0;
    for scale in [
        Vec3::new(2.0, 2.0, 2.0),
        Vec3::new(-1.0, 1.0, 1.0),
        Vec3::new(0.7, 1.6, 1.3),
        Vec3::new(1.5, 0.5, -0.8),
        Vec3::new(-0.9, 1.2, -1.4),
        Vec3::new(1.3, -1.1, 0.8),
        Vec3::new(-1.2, -0.6, -0.9),
    ] {
        let shape = Shape::Mesh {
            mesh: one.clone(),
            scale,
        };
        // Mirrored corners go around the other way.
        let turns = scale.x * scale.y * scale.z < 0.0;
        let other = |t: &[u32; 3]| if turns { [t[0], t[2], t[1]] } else { *t };
        let scaled: Vec<Vec3> = vertices.iter().map(|&p| p * scale).collect();
        let plain = mesh(&scaled, &triangles.iter().map(other).collect::<Vec<_>>());
        let (a, b) = (Surface::of(&shape).unwrap(), Surface::of(&plain).unwrap());
        let up = scale.y.signum();
        for body in bodies() {
            for _ in 0..150 {
                let turn = quat_from_axis_angle(dice.vec(1.0).normalize(), dice.range(0.0, 3.1));
                let side = Vec3::new(dice.range(-4.0, 4.0), 0.0, dice.range(-4.0, 4.0)) * scale;
                let mut pose = Pose::new(side + Vec3::Y * (4.0 * up), turn);
                for _ in 0..60 {
                    let gap = gap(&b, &body, &pose);
                    if gap < 0.012 {
                        break;
                    }
                    pose.at.y -= up * (gap - 0.01).min(0.3);
                }
                let (one, two) = (touch(&a, &body, &pose), touch(&b, &body, &pose));
                let tell = || format!("{scale:?} {:?} {pose:?}\n{one:?}\n{two:?}", body.bounds());
                assert_eq!(one.is_empty(), two.is_empty(), "{}", tell());
                if one.is_empty() {
                    continue;
                }
                touched += 1;
                assert!((least(&one) - least(&two)).abs() < 1e-3, "{}", tell());
                for m in &one {
                    assert!(m.normal.y * up > 0.0, "{}", tell());
                    let same = |o: &LocalManifold| o.normal.dot(m.normal) > 0.999;
                    assert!(two.iter().any(same), "{}", tell());
                }
            }
        }
    }
    assert!(touched > 3000, "{touched}");
}

/// Small things on ground from heights are looked at in a way of their own. They feel what they feel on a
/// mesh of the same triangles, also at holes and at the end.
#[test]
fn small_things_feel_the_same_on_heights_and_on_a_mesh() {
    let mut dice = Dice::new(29);
    let (columns, rows) = (40, 30);
    let heights: Vec<f32> = (0..columns * rows)
        .map(|_| match dice.below(40) {
            0 => f32::NAN,
            // Flat parts and steep ones.
            n if n < 20 => 0.0,
            _ => dice.range(-0.4, 0.4),
        })
        .collect();
    let size = Vec3::new(19.5, 1.0, 17.4);
    let open = |x: usize, z: usize| (x * 7 + z * 3).is_multiple_of(31);
    let heights = Height::new(&heights, columns, size)
        .unwrap()
        .with_holes(open);
    let all = heights.bounds();
    let (mut vertices, mut triangles) = (Vec::new(), Vec::new());
    heights.each_triangle(&all, |_, corners| {
        triangles.push([0, 1, 2].map(|i| vertices.len() as u32 + i));
        vertices.extend(corners);
    });
    let mesh = mesh(&vertices, &triangles);
    let (mesh, ground) = (Surface::of(&mesh).unwrap(), Surface::Height(&heights));
    let bodies = [
        ball(0.3),
        ball(0.05),
        capsule(Vec3::X * 0.4, 0.25),
        capsule(Vec3::Y * 0.3, 0.1),
        cube(0.3, 0.2, 0.4),
        cube(0.05, 0.05, 0.05),
        Shape::Hull(Arc::new(Hull::cylinder(0.3, 0.2, 16).unwrap())),
        // Too long for the few cells.
        capsule(Vec3::X * 1.8, 0.2),
    ];
    let more = [
        large(&cube(0.3, 0.2, 0.4)),
        stone(300, &mut crate::collide::tests::Dice::new(4)),
    ];
    let (mut touching, mut different) = (0, 0);
    for i in 0..40_000usize {
        let body = match i.checked_sub(32_000) {
            None => &bodies[i % bodies.len()],
            Some(i) => &more[i % more.len()],
        };
        let turn = quat_from_axis_angle(dice.vec(1.0).normalize(), dice.range(0.0, 3.0));
        let at = Vec3::new(dice.range(-10.0, 10.0), 0.0, dice.range(-9.0, 9.0));
        // From well inside to just above.
        let up = dice.range(-0.4, 0.35) - lowest(body, turn);
        let pose = Pose::new(at + Vec3::Y * up, turn);
        let (one, two) = (touch(&ground, body, &pose), touch(&mesh, body, &pose));
        touching += usize::from(!two.is_empty());
        let has = |all: &[LocalManifold], m: &LocalManifold| {
            all.iter().any(|o| {
                let same = |p: &LocalPoint| {
                    let near =
                        |q: &LocalPoint| (p.at - q.at).length() + (p.gap - q.gap).abs() < 1e-3;
                    o.points().iter().any(near)
                };
                o.count == m.count && o.normal.dot(m.normal) > 0.9999 && m.points().iter().all(same)
            })
        };
        let same = one.len() == two.len() && one.iter().all(|m| has(&two, m));
        // Where it meets too many planes, some become one, and whose normal they get depends on the order
        // of the triangles. How deep it is in does not.
        let is_round = i < 32_000 && i % bodies.len() < 4;
        different += usize::from(!same);
        let (deep, too) = (least(&one), least(&two));
        assert!(
            (same || !is_round) && (deep == too || (deep - too).abs() < 1e-3),
            "{i}: {body:?} at {pose:?}: {one:?} but on the mesh {two:?}"
        );
    }
    assert!(different < 40, "{different} of {touching}");
    assert!(touching > 5000, "{touching}");
}

/// Over bumps smaller than itself a stick is near a dozen slopes and more, of which only some are kept.
/// Where it lies on one, that one has to be among them, or the stick sways to and fro for ever.
#[test]
fn a_stick_across_many_bumps_is_held_wherever_it_lies() {
    let wave = |i: usize, often: f32| (0.196_35 * often * i as f32).sin();
    let heights = (0..201 * 201).map(|i| 0.015 * wave(i % 201, 5.9) * wave(i / 201, 4.7));
    let heights: Vec<f32> = heights.collect();
    let ground = Height::new(&heights, 201, Vec3::new(6.25, 1.0, 6.25)).unwrap();
    let surface = Surface::Height(&ground);
    let (half, radius) = (0.2, 0.05);
    let stick = capsule(Vec3::X * half, radius);
    let mut dice = Dice::new(23);
    let (mut looked, mut wrong) = (0, 0);
    for _ in 0..500 {
        let turn = quat_from_axis_angle(Vec3::Y, dice.range(0.0, 6.3))
            * quat_from_axis_angle(Vec3::Z, dice.range(-0.03, 0.03));
        let at = Vec3::new(dice.range(-2.5, 2.5), 0.1, dice.range(-2.5, 2.5));
        let mut pose = Pose::new(at, turn);
        // Down until it lies a little deeper than things do.
        for _ in 0..12 {
            pose.at.y -= gap(&surface, &stick, &pose) - 0.6 * SURFACE_REST;
        }
        let all = touch(&surface, &stick, &pose);
        for part in 0..3 {
            let start = -half + part as f32 * half / 1.5;
            let ends = [start, start + half / 1.5];
            let lowest = |more: f32| {
                let [a, b] = [ends[0] - more, ends[1] + more].map(|x| x.clamp(-half, half));
                let (a, b) = (Vec3::X * a, Vec3::X * b);
                gap(&surface, &Shape::Capsule(Capsule { a, b, radius }), &pose)
            };
            let own = lowest(0.0);
            // What is lower just beyond is for the next part.
            if own > SURFACE_REST || lowest(0.03) < own - 1e-4 {
                continue;
            }
            looked += 1;
            let holds = |p: &LocalPoint| {
                let along = pose.point_in(p.at).x;
                let here = along > ends[0] - 0.03 && along < ends[1] + 0.03;
                here && p.gap < own - SURFACE_REST + 5e-4
            };
            wrong += usize::from(!all.iter().flat_map(|m| m.points()).any(holds));
        }
    }
    assert!(looked > 500, "{looked}");
    assert_eq!(wrong, 0, "of {looked}");
}

/// However it leans, what is lowest of a body is felt as low as it is, also where it has just come over an
/// edge between two triangles and a point at that edge lies next to it. With another point in its place a
/// body sinks in and is pushed out again at each edge.
#[test]
fn what_is_lowest_is_never_left_out() {
    let mut dice = Dice::new(17);
    let (vertices, triangles) = ground(14, &mut dice, |_, _| 0.0);
    let shape = mesh(&vertices, &triangles);
    let surface = Surface::of(&shape).unwrap();
    let cylinder = Shape::Hull(Arc::new(Hull::cylinder(0.4, 0.3, 16).unwrap()));
    let long = cube(0.9, 0.1, 0.3);
    let bodies = [
        cube(0.5, 0.5, 0.5),
        long.clone(),
        cylinder.clone(),
        large(&long),
        large(&cylinder),
        stone(1000, &mut crate::collide::tests::Dice::new(4)),
    ];
    let mut wrong = 0f32;
    for step in 0..40_000 {
        let body = &bodies[step % bodies.len()];
        let lean = quat_from_axis_angle(dice.vec(1.0).normalize(), dice.range(0.0, 0.3));
        let turn = lean * quat_from_axis_angle(Vec3::Y, dice.range(0.0, 6.3));
        let above = dice.range(-0.008, 0.012);
        let (x, z) = (dice.range(-4.5, 4.5), dice.range(-4.5, 4.5));
        let pose = Pose::new(Vec3::new(x, above - lowest(body, turn), z), turn);
        let all = touch(&surface, body, &pose);
        wrong = wrong.max((least(&all) - (above - SURFACE_REST)).abs());
    }
    assert!(wrong < 2e-4, "{wrong}");
}

/// A long thing that lies on the ground is held at each end that is close to it, also if something between
/// them is closer: held in one place only it would tip into the ground.
#[test]
fn both_ends_of_a_capsule_are_held() {
    let (half, radius) = (0.2, 0.05);
    let body = capsule(Vec3::X * half, radius);
    let mut dice = Dice::new(5);
    let height = |x: usize, z: usize| {
        let (x, z) = (x as f32, z as f32);
        0.5 * (1.2566 * x).sin() * (0.6283 * z).sin()
    };
    let heights: Vec<f32> = (0..41 * 41).map(|i| height(i % 41, i / 41)).collect();
    let grid = Shape::Height(Arc::new(
        Height::new(&heights, 41, Vec3::new(40.0, 1.0, 40.0)).unwrap(),
    ));
    let surface = Surface::of(&grid).unwrap();
    let end = ball(radius);
    let (mut looked, mut missing) = (0, 0);
    for _ in 0..16_000 {
        let turn = quat_from_axis_angle(Vec3::Y, dice.range(0.0, 6.3))
            * quat_from_axis_angle(Vec3::Z, dice.range(-0.7, 0.7));
        let at = Vec3::new(dice.range(-15.0, 15.0), 0.0, dice.range(-15.0, 15.0));
        // Down to where it touches.
        let mut pose = Pose::new(at + Vec3::Y * 1.5, turn);
        for _ in 0..60 {
            let near = gap(&surface, &body, &pose);
            pose.at.y -= if near > 1.0 { 0.05 } else { near + 0.002 };
        }
        let deep = gap(&surface, &body, &pose);
        if !(-0.01..0.01).contains(&deep) {
            continue;
        }
        let all = touch(&surface, &body, &pose);
        for side in [-half, half] {
            let middle = pose.point(Vec3::X * side);
            let own = gap(&surface, &end, &Pose::new(middle, Quat::IDENTITY));
            if own > 0.01 {
                continue;
            }
            looked += 1;
            let near = |p: &LocalPoint| {
                p.at.distance(middle) < radius + 0.02 && p.gap + SURFACE_REST < own + 0.008
            };
            missing += usize::from(!all.iter().flat_map(|m| m.points()).any(near));
        }
    }
    // It was one in 500. What is left ends a few centimetres past an edge that it is held up to, and
    // that end is still some millimetres above the ground.
    assert!(missing * 5000 < looked, "{missing} of {looked}");
}
