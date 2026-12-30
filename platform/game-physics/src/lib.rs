//! Rigid-body simulation for games, on our own engine in `platform/bodies`.
//!
//! The game names every object with its own `u64` entity id. Bodies, sensors,
//! characters and vehicles share that id space, whatever they are made of.
//!
//! The same calls in the same order give the same results, bit for bit, for any
//! thread count and on every operating system and processor.
//!
//! ```
//! use foundation::vec::Vec3;
//! use game_physics::{BodySpec, BodyType, Config, Shape, World};
//!
//! let mut world = World::new(Config::default()).unwrap();
//! let floor = Shape::Box(Vec3::new(10.0, 1.0, 10.0));
//! world.add(1, &BodySpec::new(floor, BodyType::Static, Vec3::new(0.0, -0.5, 0.0))).unwrap();
//! let ball = Shape::Sphere { radius: 0.5 };
//! world.add(2, &BodySpec::new(ball, BodyType::Dynamic { mass: 1.0 }, Vec3::new(0.0, 3.0, 0.0))).unwrap();
//! for _ in 0..120 {
//!     world.step(1.0 / 60.0).unwrap();
//! }
//! assert!((world.body(2).unwrap().transform.translation.y - 0.5).abs() < 0.01);
//! ```

#![forbid(unsafe_code)]

mod character;
mod cover;
mod gap;
mod ground;
mod joint;
mod mesh;
mod query;
mod shape;
mod sweep;
mod types;
mod vehicle;
mod water;
mod world;

pub use cover::Surface;
pub use gap::{hull_faces, hull_gaps, shape_gap, shape_ray};
pub use ground::{GroundTile, Post};
pub use mesh::{Make, Mesh, Prepared, Triangles};
pub use shape::ReadyShape;
pub use types::*;
pub use vehicle::guess_engine;
pub use water::{Swim, WATER_DENSITY, WaterSurface, Wet};
pub use world::World;
