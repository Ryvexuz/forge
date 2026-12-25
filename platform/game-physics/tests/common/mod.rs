//! Helpers shared by the test files.
#![allow(dead_code)] // Each test file uses its own selection.

use foundation::vec::Vec3;
use game_physics::*;

pub const DT: f32 = 1.0 / 60.0;
pub const G: f32 = 9.81;

pub fn v(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3::new(x, y, z)
}

pub fn world() -> World {
    World::new(Config::default()).unwrap()
}

pub fn cube(size: Vec3) -> Shape {
    Shape::Box(size)
}

pub fn ball(radius: f32) -> Shape {
    Shape::Sphere { radius }
}

pub fn dynamic(shape: Shape, mass: f32, at: Vec3) -> BodySpec {
    BodySpec::new(shape, BodyType::Dynamic { mass }, at)
}

pub fn fixed(shape: Shape, at: Vec3) -> BodySpec {
    BodySpec::new(shape, BodyType::Static, at)
}

/// A flat floor with its top at y = 0.
pub fn floor(w: &mut World, id: Id) {
    let spec = fixed(cube(v(400.0, 2.0, 400.0)), v(0.0, -1.0, 0.0));
    w.add(id, &spec).unwrap();
}

pub fn run(w: &mut World, seconds: f32) {
    for _ in 0..(seconds / DT).round() as usize {
        w.step(DT).unwrap();
    }
}

#[track_caller]
pub fn close(actual: f32, expected: f32, tolerance: f32) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{actual} is not within {tolerance} of {expected}"
    );
}
