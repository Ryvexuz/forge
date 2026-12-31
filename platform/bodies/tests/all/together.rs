//! What is fast, but hardly moves against its neighbours, is held by them as if all were slow.

use crate::common::*;
use bodies::body::{BodyId, Kind};
use bodies::collider::Material;
use bodies::math::Vec3;
use bodies::shape::Shape;
use bodies::world::{Config, NewBody, NewCollider, Weight, World};

fn put(world: &mut World, body: &NewBody, shape: Shape, friction: f32) -> BodyId {
    let id = world.add_body(body).expect("a body");
    let collider = NewCollider {
        material: Material {
            friction,
            ..Material::default()
        },
        weight: Weight::Density(1700.0),
        ..NewCollider::new(shape)
    };
    world.add_collider(id, &collider).expect("a collider");
    id
}

/// How far the top of twenty cubes gets to the side within twenty seconds, on a wagon with this speed.
fn sway(speed: f32) -> f32 {
    let mut world = World::new(Config {
        sleep: false,
        ..Config::default()
    })
    .expect("a world");
    let velocity = v(speed, 0.0, 0.0);
    let wagon = NewBody {
        kind: Kind::Kinematic,
        pose: at(0.0, -0.5, 0.0),
        velocity,
        ..NewBody::default()
    };
    let wagon = put(&mut world, &wagon, cube(v(2.0, 0.5, 2.0)), 0.5);
    let cubes = (0..20).map(|i| {
        let body = NewBody {
            velocity,
            ..dynamic(at(0.0, 0.5 + i as f32, 0.0))
        };
        put(&mut world, &body, cube(Vec3::splat(0.5)), 0.5)
    });
    let top = cubes.last().expect("a cube");
    let mut most = 0.0f32;
    for _ in 0..1200 {
        steps(&mut world, 1);
        let [top, below] = [top, wagon].map(|b| world.body(b).expect("a body").pose.at);
        most = most.max((top.x - below.x).hypot(top.z - below.z));
    }
    most
}

#[test]
fn a_tower_stands_on_a_fast_wagon_as_on_the_ground() {
    for speed in [0.0, 20.0] {
        let sway = sway(speed);
        println!("{speed} m/s: {sway} m");
        assert!(sway < 0.02, "{sway} m at {speed} m/s");
    }
}

/// Speed of something is worth so much, in joules, if it turns or not.
fn moving(world: &World, all: &[BodyId]) -> f32 {
    let one = |&body: &BodyId| {
        let body = world.body(body).expect("a body");
        // A brick is hard to turn like its mass at about this distance.
        let turning = body.spin.length_sq() * 0.012;
        0.5 * (body.velocity.length_sq() + turning) / body.inverse_mass
    };
    all.iter().map(one).sum()
}

/// A wall of loose bricks between two pillars gets a blow from one side, like after a blast. Returns how
/// much of what it was given still moves after seven steps.
fn left_of_a_blow(start: usize) -> f32 {
    let mut world = world();
    put(
        &mut world,
        &NewBody::default(),
        cube(v(50.0, 0.001, 50.0)),
        0.5,
    );
    for x in [-2.1, 2.1] {
        let pillar = NewBody {
            pose: at(x, 1.8, 0.0),
            ..NewBody::default()
        };
        put(&mut world, &pillar, cube(v(0.4, 1.8, 0.4)), 0.6);
    }
    let side = if start.is_multiple_of(2) { 0.9 } else { -0.9 };
    let blows = [0.5, 1.5].map(|y| v(0.03 * start as f32 - 0.1, y, side));
    let mut bricks = Vec::new();
    for (row, deep) in (0..12).flat_map(|row| [(row, 0), (row, 1)]) {
        let mut x = -1.7f32;
        let mut wide = if (row + deep) % 2 == 0 { 0.4 } else { 0.2 };
        while x < 1.699 {
            wide = f32::min(wide, 1.7 - x);
            let place = v(
                x + 0.5 * wide,
                0.096 + 0.19 * row as f32,
                0.1 - 0.2 * deep as f32,
            );
            let mut velocity = Vec3::ZERO;
            for blow in blows {
                let way = place - blow;
                let far = way.length();
                velocity += way * (5.0 * (1.0 - far / 2.6).max(0.0) / far);
            }
            let brick = NewBody {
                velocity,
                ..dynamic(at(place.x, place.y, place.z))
            };
            let shape = cube(v(0.5 * wide, 0.095, 0.1));
            bricks.push(put(&mut world, &brick, shape, 0.6));
            x += wide;
            wide = 0.4;
        }
    }
    let given = moving(&world, &bricks);
    steps(&mut world, 7);
    moving(&world, &bricks) / given
}

/// Such a wall jams between its pillars: in steps so short that shorter ones change nothing two hundredths
/// are left. When what was fast had its points looked for anew in each step it kept more than a quarter, as
/// they lost their grip on each other.
#[test]
fn loose_bricks_that_a_blow_drives_together_jam() {
    let left: f32 = (0..4).map(|start| 0.25 * left_of_a_blow(start)).sum();
    println!("{left} left");
    assert!(left < 0.2, "{left} left");
}
