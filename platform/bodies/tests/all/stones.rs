//! Stones with more corners than one hull may have, as pieces on one body.

use std::sync::Arc;

use crate::common::{Dice, add, at, cube, dynamic, floor, steps, v, world};
use bodies::body::BodyId;
use bodies::hull::{Hull, Pieces};
use bodies::math::{Pose, Vec3};
use bodies::shape::Shape;
use bodies::surface::{Height, Mesh};
use bodies::tuning::SURFACE_REST;
use bodies::world::{NewBody, NewCollider, Weight, World};

/// Points on a ball a little out of shape, so all are corners.
fn stone(count: usize, stretch: Vec3) -> Vec<Vec3> {
    let mut dice = Dice(count as u64);
    let way = |dice: &mut Dice| {
        loop {
            let way = dice.way();
            if way.length() < 1.0
                && let Some(way) = way.try_normalize(0.01)
            {
                return way;
            }
        }
    };
    (0..count).map(|_| way(&mut dice) * stretch).collect()
}

/// A body of one kilogram for each cubic metre made of these pieces.
fn put(world: &mut World, body: &NewBody, pieces: &Pieces) -> BodyId {
    let body = world.add_body(body).unwrap();
    for (i, hull) in pieces.hulls.iter().enumerate() {
        let collider = NewCollider {
            weight: if i == 0 {
                Weight::Exact(pieces.mass)
            } else {
                Weight::Density(0.0)
            },
            ..NewCollider::new(Shape::Hull(Arc::new(hull.clone())))
        };
        world.add_collider(body, &collider).unwrap();
    }
    body
}

/// How far its lowest corner is above the floor.
fn gap(world: &World, body: BodyId, points: &[Vec3]) -> f32 {
    let pose = world.body(body).unwrap().pose;
    let low = points.iter().map(|&p| pose.point(p).y);
    low.fold(f32::MAX, f32::min)
}

#[test]
fn a_stone_of_thousands_of_corners_rests_on_its_real_shape() {
    for count in [1000, 4096] {
        let points = stone(count, v(0.5, 0.35, 0.45));
        let pieces = Hull::pieces(&points, 128).unwrap();
        let mut world = world();
        floor(&mut world);
        let body = put(&mut world, &dynamic(at(0.0, 0.6, 0.0)), &pieces);
        let mut lowest = 0f32;
        for _ in 0..1200 {
            steps(&mut world, 1);
            lowest = lowest.min(gap(&world, body, &points));
        }
        let (gap, now) = (gap(&world, body, &points), world.body(body).unwrap());
        println!(
            "{count} corners, {} pieces: gap {gap}, lowest {lowest}, awake {}",
            pieces.hulls.len(),
            now.is_awake()
        );
        assert!(gap.abs() < 0.005, "{gap}");
        assert!(!now.is_awake());
    }
}

/// The same stone as one hull and in many pieces, thrown and rolling on: the cuts give it no energy, and it
/// gets as far.
#[test]
fn a_stone_rolls_over_its_cuts_as_if_there_were_none() {
    let mut ways = [0f32; 2];
    for seed in 0..12 {
        let points = stone(40 + seed as usize % 3, v(0.5, 0.45, 0.5));
        for (way, most) in ways.iter_mut().zip([128, 16]) {
            let pieces = Hull::pieces(&points, most).unwrap();
            assert_eq!(pieces.hulls.len() > 30, most == 16);
            assert_eq!(pieces.hulls.len() == 1, most == 128);
            let mut world = world();
            floor(&mut world);
            let start = NewBody {
                velocity: v(3.0, 0.0, 0.0),
                spin: v(0.0, 0.0, -6.0),
                may_sleep: false,
                ..dynamic(Pose::new(v(-10.0, 0.55, 0.0), Dice(100 + seed).turn()))
            };
            let body = put(&mut world, &start, &pieces);
            let energy = |world: &World| {
                let b = world.body(body).unwrap();
                let spin = b.pose.turn.to_mat3().transpose().mul_vec3(b.spin);
                let turning = pieces.mass.inertia.mul_vec3(spin).dot(spin) / pieces.mass.mass;
                let high = b.pose.point(pieces.mass.centre).y;
                0.5 * (b.velocity.length_sq() + turning) + 9.81 * high
            };
            let mut last = energy(&world);
            let (mut gained, mut deep) = (0f32, 0f32);
            for _ in 0..300 {
                steps(&mut world, 1);
                let now = energy(&world);
                gained = gained.max(now - last);
                last = now;
                deep = deep.min(gap(&world, body, &points));
            }
            let end = world.body(body).unwrap().pose.at.x + 10.0;
            *way += end / 12.0;
            println!(
                "{seed}, {} pieces: gains {gained} of 11 J/kg, sinks {deep}, gets {end} m",
                pieces.hulls.len()
            );
            assert!(gained < 0.05 && deep > -0.021, "{gained} {deep}");
        }
    }
    println!("on average {ways:?} m");
    assert!((ways[1] / ways[0] - 1.0).abs() < 0.1, "{ways:?}");
}

#[test]
fn a_fast_stone_in_pieces_stops_at_a_thin_wall() {
    let points = stone(1000, v(0.2, 0.2, 0.2));
    let pieces = Hull::pieces(&points, 128).unwrap();
    for i in 0..200 {
        let mut world = world();
        let wall = NewBody {
            pose: at(3.0, 0.0, 0.0),
            ..NewBody::default()
        };
        add(&mut world, &wall, cube(v(0.01, 400.0, 400.0)));
        world.set_gravity(Vec3::ZERO).unwrap();
        let start = NewBody {
            velocity: v(10.0 + 1.9 * i as f32, 1.0, 0.0),
            spin: v(3.0, 2.0, 20.0),
            ..dynamic(at(0.1 * (i % 7) as f32, 0.0, 0.0))
        };
        let body = put(&mut world, &start, &pieces);
        for _ in 0..60 {
            steps(&mut world, 1);
            let x = world.body(body).unwrap().pose.at.x;
            assert!(x < 3.0, "{i}: {x}");
        }
    }
}

/// On a floor, on triangles and on heights: it lies on its real corners as small ones do, and it sleeps.
#[test]
fn a_large_hull_rests_on_its_real_shape_on_any_ground() {
    let long = 21;
    let corner = |i: usize| (i as f32 - 10.0) * 0.5;
    let mut vertices = Vec::new();
    let mut triangles = Vec::new();
    for i in 0..long * long {
        vertices.push(v(corner(i % long), 0.0, corner(i / long)));
        if i % long + 1 < long && i / long + 1 < long {
            let [a, b, c, d] = [i, i + 1, i + long, i + long + 1].map(|i| i as u32);
            triangles.extend([[a, c, b], [b, c, d]]);
        }
    }
    let mesh = Arc::new(Mesh::new(&vertices, &triangles).unwrap());
    let heights = Height::new(&[0.0; 21 * 21], long, v(10.0, 1.0, 10.0)).unwrap();
    let grounds = [
        ("a box", 0.0, at(0.0, -0.5, 0.0), cube(v(5.0, 0.5, 5.0))),
        (
            "a mesh",
            SURFACE_REST,
            Pose::IDENTITY,
            Shape::Mesh {
                mesh,
                scale: Vec3::splat(1.0),
            },
        ),
        (
            "heights",
            SURFACE_REST,
            Pose::IDENTITY,
            Shape::Height(Arc::new(heights)),
        ),
    ];
    for (name, rest, pose, ground) in grounds {
        for count in [30, 40, 300, 1000, 4096] {
            let points = stone(count, v(0.5, 0.35, 0.45));
            let shape = Shape::hull(&points).unwrap();
            assert!(matches!(shape, Shape::Large(_)) == (count > 100));
            let mut world = world();
            let stands = NewBody {
                pose,
                ..NewBody::default()
            };
            add(&mut world, &stands, ground.clone());
            let (body, _) = add(&mut world, &dynamic(at(0.0, 0.6, 0.0)), shape);
            let mut lowest = 0f32;
            for _ in 0..1200 {
                steps(&mut world, 1);
                lowest = lowest.min(gap(&world, body, &points));
            }
            let (gap, now) = (gap(&world, body, &points), world.body(body).unwrap());
            println!(
                "{count} corners on {name}: gap {gap}, lowest {lowest}, awake {}",
                now.is_awake()
            );
            assert!((gap - rest).abs() < 0.001, "{gap}");
            assert!(!now.is_awake());
        }
    }
}

/// The same stone as a small hull, and as a large one because some edges stick out by a millimetre: thrown and
/// rolling on, it gains no energy and gets as far.
#[test]
fn a_large_hull_rolls_as_a_small_one_does() {
    let mut ways = [0f32; 2];
    for seed in 0..12 {
        let points = stone(40 + seed as usize % 3, v(0.5, 0.45, 0.5));
        let mut more = points.clone();
        for (i, &a) in points.iter().enumerate() {
            let near = |b: &&Vec3| (**b - a).length_sq();
            let others = points
                .iter()
                .enumerate()
                .filter(|&(k, _)| k != i)
                .map(|(_, p)| p);
            let b = others.min_by(|a, b| near(a).total_cmp(&near(b))).unwrap();
            let middle = (a + *b) * 0.5;
            more.push(middle * (1.0 + 0.001 / middle.length()));
        }
        let shapes = [&points, &more].map(|points| Shape::hull(points).unwrap());
        assert!(matches!(shapes, [Shape::Hull(_), Shape::Large(_)]));
        for (way, shape) in ways.iter_mut().zip(shapes) {
            let mass = shape.mass(1.0);
            let mut world = world();
            floor(&mut world);
            let start = NewBody {
                velocity: v(3.0, 0.0, 0.0),
                spin: v(0.0, 0.0, -6.0),
                may_sleep: false,
                ..dynamic(Pose::new(v(-10.0, 0.55, 0.0), Dice(100 + seed).turn()))
            };
            let (body, _) = add(&mut world, &start, shape);
            let energy = |world: &World| {
                let b = world.body(body).unwrap();
                let spin = b.pose.turn.to_mat3().transpose().mul_vec3(b.spin);
                let turning = mass.inertia.mul_vec3(spin).dot(spin) / mass.mass;
                let high = b.pose.point(mass.centre).y;
                0.5 * (b.velocity.length_sq() + turning) + 9.81 * high
            };
            let mut last = energy(&world);
            let (mut gained, mut deep) = (0f32, 0f32);
            for _ in 0..300 {
                steps(&mut world, 1);
                let now = energy(&world);
                gained = gained.max(now - last);
                last = now;
                deep = deep.min(gap(&world, body, &points));
            }
            let end = world.body(body).unwrap().pose.at.x + 10.0;
            *way += end / 12.0;
            println!("{seed}: gains {gained} of 11 J/kg, sinks {deep}, gets {end} m");
            assert!(gained < 0.05 && deep > -0.021, "{gained} {deep}");
        }
    }
    println!("on average {ways:?} m");
    assert!((ways[1] / ways[0] - 1.0).abs() < 0.1, "{ways:?}");
}

#[test]
fn a_fast_large_hull_stops_at_a_thin_wall() {
    let shape = Shape::hull(&stone(1000, v(0.2, 0.2, 0.2))).unwrap();
    assert!(matches!(shape, Shape::Large(_)));
    for i in 0..200 {
        let mut world = world();
        let wall = NewBody {
            pose: at(3.0, 0.0, 0.0),
            ..NewBody::default()
        };
        add(&mut world, &wall, cube(v(0.01, 400.0, 400.0)));
        world.set_gravity(Vec3::ZERO).unwrap();
        let start = NewBody {
            velocity: v(10.0 + 1.9 * i as f32, 1.0, 0.0),
            spin: v(3.0, 2.0, 20.0),
            ..dynamic(at(0.1 * (i % 7) as f32, 0.0, 0.0))
        };
        let (body, _) = add(&mut world, &start, shape.clone());
        for _ in 0..60 {
            steps(&mut world, 1);
            let x = world.body(body).unwrap().pose.at.x;
            assert!(x < 3.0, "{i}: {x}");
        }
    }
}
