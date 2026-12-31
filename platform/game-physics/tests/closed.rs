//! Closed models: rooms seen from inside, and solid things something starts in.

mod common;

use common::*;
use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_physics::*;

const STARTS: usize = 12;

/// The surface of a box 10 m wide and 6 m high round the middle, looking outwards or inwards.
fn room(inwards: bool) -> Shape {
    let side = |i: u32, bit: u32, half: f32| if i & bit > 0 { half } else { -half };
    let corner = |i| v(side(i, 1, 5.0), side(i, 2, 3.0), side(i, 4, 5.0));
    let mut indices = Vec::new();
    for [a, b, c, d] in [
        [0, 4, 6, 2],
        [1, 3, 7, 5],
        [0, 1, 5, 4],
        [2, 6, 7, 3],
        [0, 2, 3, 1],
        [4, 5, 7, 6],
    ] {
        indices.extend([[a, b, c], [a, c, d]]);
    }
    if inwards {
        indices.iter_mut().for_each(|t| t.swap(1, 2));
    }
    Shape::TriMesh {
        vertices: (0..8).map(corner).collect(),
        indices,
    }
}

/// What is let go, and how far its lowest point is below its middle when it stands.
fn things() -> [(&'static str, Shape, f32); 3] {
    let capsule = Shape::Capsule {
        radius: 0.3,
        height: 1.4,
    };
    [
        ("ball", ball(0.3), 0.3),
        ("box", cube(v(0.6, 0.6, 0.6)), 0.3),
        ("capsule", capsule, 0.7),
    ]
}

/// Where the thing is after four seconds, let go upright with its middle at `height`. `None` is a walker.
fn ends_at(inwards: bool, thing: Option<&Shape>, height: f32, start: usize) -> Vec3 {
    let mut w = world();
    w.add(1, &fixed(room(inwards), Vec3::ZERO)).unwrap();
    let at = v(0.31 * start as f32 - 1.7, height, 0.17 * start as f32);
    match thing {
        Some(shape) => {
            let mut spec = dynamic(shape.clone(), 10.0, at);
            spec.transform.rotation = Quat::from_axis_angle(Vec3::Y, 0.1 * start as f32);
            w.add(2, &spec).unwrap();
        }
        None => w.add_character(2, &CharacterSpec::default(), at).unwrap(),
    }
    run(&mut w, 4.0);
    w.body(2).unwrap().transform.translation
}

#[test]
fn a_room_holds_what_is_in_it_whichever_way_its_sides_look() {
    for inwards in [false, true] {
        for start in 0..STARTS {
            for (name, shape, _) in things() {
                let end = ends_at(inwards, Some(&shape), 0.013 * start as f32, start);
                // A capsule may have fallen over.
                let held = (-2.71..-2.2).contains(&end.y);
                assert!(held, "{name}, inwards {inwards}, start {start}: {end:?}");
            }
            let end = ends_at(inwards, None, 0.0, start);
            assert!(
                (end.y + 2.1).abs() < 0.06,
                "walker, inwards {inwards}, start {start}: {end:?}"
            );
        }
    }
}

/// What starts partly in a solid model comes out while its middle is outside, and is inside for good
/// once its middle is: a surface has two sides, and the nearer one is where a thing belongs.
#[test]
fn what_starts_in_a_solid_model_goes_to_the_side_its_middle_is_on() {
    for inwards in [false, true] {
        for start in 0..STARTS {
            for (name, shape, half) in things() {
                let above = ends_at(inwards, Some(&shape), 3.0 + 0.3 * half, start).y;
                assert!(
                    above > 3.25,
                    "{name}, inwards {inwards}, start {start}: {above}"
                );
                let below = ends_at(inwards, Some(&shape), 3.0 - 0.3 * half, start).y;
                assert!(
                    (-2.71..-2.2).contains(&below),
                    "{name}, inwards {inwards}, start {start}: {below}"
                );
            }
        }
    }
}

#[test]
fn casts_from_inside_a_room_hit_its_walls() {
    let any = QueryFilter::default();
    for inwards in [false, true] {
        let mut w = world();
        w.add(1, &fixed(room(inwards), Vec3::ZERO)).unwrap();
        w.step(DT).unwrap();
        for start in 0..STARTS {
            let k = start as f32;
            let from = v(0.37 * k - 2.0, 0.11 * k - 0.6, 1.3 - 0.21 * k);
            for (way, wall) in [
                (-Vec3::Y, from.y + 3.0),
                (Vec3::Y, 3.0 - from.y),
                (Vec3::X, 5.0 - from.x),
                (-Vec3::Z, from.z + 5.0),
            ] {
                let hit = w.raycast(from, way, 20.0, &any).expect("a wall");
                close(hit.distance, wall, 1e-3);
                // Towards who looks.
                assert!(hit.normal.dot(way) < -0.999, "{:?}", hit.normal);
                let hit = w.shape_cast(&ball(0.3), from, Quat::IDENTITY, way, 20.0, &any);
                close(hit.unwrap().expect("a wall").distance, wall - 0.3, 2e-3);
            }
        }
    }
}
