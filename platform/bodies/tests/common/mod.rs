//! What the tests of the whole engine share.
#![allow(dead_code)]

use std::sync::Arc;

use bodies::body::{BodyId, Kind};
use bodies::collider::ColliderId;
use bodies::hull::Hull;
use bodies::math::{Pose, Quat, Vec3};
use bodies::shape::{Capsule, Shape, Sphere};
use bodies::world::{Config, NewBody, NewCollider, World};
use threads::Pool;

pub const DT: f32 = 1.0 / 60.0;

pub fn v(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3::new(x, y, z)
}

pub fn at(x: f32, y: f32, z: f32) -> Pose {
    Pose::new(v(x, y, z), Quat::IDENTITY)
}

pub fn cube(half: Vec3) -> Shape {
    Shape::Hull(Arc::new(Hull::cube(half).expect("a box")))
}

pub fn ball(radius: f32) -> Shape {
    let centre = Vec3::ZERO;
    Shape::Sphere(Sphere { centre, radius })
}

pub fn capsule(half: f32, radius: f32) -> Shape {
    let (a, b) = (v(0.0, -half, 0.0), v(0.0, half, 0.0));
    Shape::Capsule(Capsule { a, b, radius })
}

pub fn world() -> World {
    world_with(Pool::one())
}

pub fn world_with(pool: Pool) -> World {
    let config = Config {
        pool,
        ..Config::default()
    };
    World::new(config).expect("a world")
}

pub fn dynamic(pose: Pose) -> NewBody {
    NewBody {
        kind: Kind::Dynamic,
        pose,
        ..NewBody::default()
    }
}

pub fn add(world: &mut World, body: &NewBody, shape: Shape) -> (BodyId, ColliderId) {
    let body = world.add_body(body).expect("a body");
    let collider = world.add_collider(body, &NewCollider::new(shape));
    (body, collider.expect("a collider"))
}

/// A floor whose top is at zero.
pub fn floor(world: &mut World) -> BodyId {
    let below = NewBody {
        pose: at(0.0, -0.5, 0.0),
        ..NewBody::default()
    };
    add(world, &below, cube(v(50.0, 0.5, 50.0))).0
}

pub fn steps(world: &mut World, count: usize) {
    for _ in 0..count {
        world.step(DT).expect("a step");
    }
}

pub fn height(world: &World, body: BodyId) -> f32 {
    world.body(body).expect("it is there").pose.at.y
}

/// Boxes, balls and capsules that fall on a heap in a yard, `count` of them.
pub fn heap(world: &mut World, count: usize, middle: Vec3) {
    let mut dice = Dice(count as u64);
    let place = |x: f32, y: f32, z: f32| {
        let mut pose = at(x, y, z);
        pose.at += middle;
        pose
    };
    let mut wall = |pose, half| {
        let stands = NewBody {
            pose,
            ..NewBody::default()
        };
        add(world, &stands, cube(half));
    };
    wall(place(0.0, -0.5, 0.0), v(20.0, 0.5, 20.0));
    for side in [-4.0, 4.0] {
        wall(place(side, 3.0, 0.0), v(0.5, 4.0, 4.5));
        wall(place(0.0, 3.0, side), v(4.5, 4.0, 0.5));
    }
    for i in 0..count {
        let (x, z) = (i % 6, i / 6 % 6);
        let shape = match i % 5 {
            0 => ball(0.3),
            1 => capsule(0.25, 0.2),
            2 => cube(v(0.5, 0.15, 0.3)),
            _ => cube(Vec3::splat(0.28)),
        };
        let mut pose = place(
            x as f32 - 2.5 + 0.1 * dice.side(),
            1.0 + (i / 36) as f32,
            z as f32 - 2.5 + 0.1 * dice.side(),
        );
        pose.turn = dice.turn();
        add(world, &dynamic(pose), shape);
    }
}

/// All there is to see of the bodies, in one number.
pub fn hash(world: &World) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut add = |bits: u32| hash = (hash ^ u64::from(bits)).wrapping_mul(0x0100_0000_01b3);
    for (id, body) in world.bodies() {
        add(id.index() as u32);
        add(u32::from(body.is_awake()));
        let turn = body.pose.turn.to_xyzw();
        let vectors = [body.pose.at, body.velocity, body.spin].map(Vec3::to_array);
        for x in vectors.iter().flatten().chain(&turn) {
            add(x.to_bits());
        }
    }
    hash
}

/// Numbers that look random and are the same every time.
pub struct Dice(pub u64);

impl Dice {
    pub fn below(&mut self, n: usize) -> usize {
        self.0 = (self.0)
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as usize % n
    }

    /// From -1 to 1.
    pub fn side(&mut self) -> f32 {
        self.below(1 << 20) as f32 / (1 << 19) as f32 - 1.0
    }

    pub fn way(&mut self) -> Vec3 {
        v(self.side(), self.side(), self.side())
    }

    pub fn turn(&mut self) -> Quat {
        let turn = Quat::new(self.side(), self.side(), self.side(), self.side());
        turn.normalize_or_identity(0.01)
    }
}
