//! Breakable objects for games: cutting a closed model into pieces, knowing
//! what holds them up, and breaking them on `game-physics`.
//!
//! ```
//! use destruction_kit::{Anchor, Breakable, Destruction, Fractured, Material, Mesh, Settings};
//! use foundation::{quat::Quat, vec::Vec3};
//! use std::sync::Arc;
//!
//! let wall = Mesh::cuboid(Vec3::new(4.0, 2.0, 0.3));
//! let shape = Fractured::new(&wall, &Settings::default()).unwrap();
//! let asset = Arc::new(Breakable::new(shape, Material::default(), &Anchor::Below(-0.9)));
//!
//! let mut world = game_physics::World::new(game_physics::Config::default()).unwrap();
//! let mut destruction = Destruction::new(1 << 48);
//! destruction.add(&mut world, 1, asset, Vec3::new(0.0, 1.0, 0.0), Quat::IDENTITY).unwrap();
//! destruction.blast(Vec3::new(0.0, 1.5, 0.3), 1.5, 4000.0, 6.0);
//! for _ in 0..60 {
//!     world.step(1.0 / 60.0).unwrap();
//!     destruction.update(&mut world, 1.0 / 60.0).unwrap();
//! }
//! assert!(destruction.clusters(&world).count() > 1);
//! ```

#![forbid(unsafe_code)]

mod bytes;
mod clip;
pub mod convex;
mod cook;
mod fracture;
pub mod mass_props;
mod material;
mod mesh;
mod pattern;
pub mod quickhull;
mod runtime;
mod shells;
mod stress;
pub mod support_graph;
mod triangulate;

pub use bytes::LoadError;
pub use fracture::{Bond, FractureError, Fractured, Piece, Settings};
pub use material::{Anchor, Breakable, Material};
pub use mesh::{Mesh, MeshError, RepairReport};
pub use pattern::{Axis, Pattern};
pub use runtime::{
    BreakEvent, Cause, ClusterView, Destruction, Limits, Marks, SoundEvent, Told,
};
pub use shells::Shells;

use foundation::vec::DVec3;

/// The representative of `x` in a union-find forest.
fn root(parent: &mut [u32], mut x: u32) -> u32 {
    while parent[x as usize] != x {
        parent[x as usize] = parent[parent[x as usize] as usize];
        x = parent[x as usize];
    }
    x
}

/// Joins two sets, keeping the lower representative.
fn union(parent: &mut [u32], a: u32, b: u32) {
    let (a, b) = (root(parent, a), root(parent, b));
    parent[a.max(b) as usize] = a.min(b);
}

/// Whether `p` is inside the closed surface of `triangles`, by the parity of
/// crossings along a ray. A ray that grazes an edge is tried another way.
fn inside(triangles: &[[DVec3; 3]], p: DVec3) -> bool {
    let ways = [
        DVec3::new(1.0, 0.012_3, 0.037_1),
        DVec3::new(0.021_7, 1.0, 0.016_9),
        DVec3::new(0.033_1, 0.027_7, 1.0),
        DVec3::new(-0.61, 0.53, 0.59),
    ];
    'next: for way in ways {
        let mut crossed = 0;
        for [a, b, c] in triangles {
            let (e1, e2) = (*b - *a, *c - *a);
            let h = way.cross(e2);
            let det = e1.dot(h);
            if det.abs() <= 1e-14 * e1.length() * e2.length() * way.length() {
                continue;
            }
            let s = p - *a;
            let u = s.dot(h) / det;
            let q = s.cross(e1);
            let v = way.dot(q) / det;
            let t = e2.dot(q) / det;
            let edge = 1e-9;
            if u < -edge || v < -edge || u + v > 1.0 + edge || t <= 0.0 {
                continue;
            }
            if u < edge || v < edge || u + v > 1.0 - edge {
                continue 'next;
            }
            crossed += 1;
        }
        return crossed % 2 == 1;
    }
    false
}
