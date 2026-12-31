//! Steps the chunks that a shattered group leaves behind, with our own engine, `platform/bodies`.
//!
//! A chunk is the hull of its cell, with the cell's mass and its whole inertia, and begins with the
//! speed of the group. Planes stop it with Coulomb friction, and nothing bounces.

use std::sync::Arc;

use bodies::body::{BodyId, Kind};
use bodies::collider::Material;
use bodies::hull::Hull;
use bodies::math::{Mat3, Pose, Quat, Vec3 as Small, quat_between};
use bodies::shape::{Mass, Shape};
use bodies::world::{Config, NewBody, NewCollider, Weight, World};
use crash_sim_core::collide::Plane;
use crash_sim_core::sim::voronoi::{DebrisChunk, DebrisWorld, VoronoiCellInput};
use crash_sim_core::vec3::Vec3;

/// Half as long and wide as the block that stands for an endless plane, in metres.
const ENDLESS: f32 = 4_194_304.0;
/// Faster than anything in a crash, in metres per second.
const MOST_SPEED: f32 = 10_000.0;

#[derive(Clone)]
struct Debris {
    world: World,
    chunks: Vec<BodyId>,
}

fn small(v: Vec3) -> Small {
    Small::new(v.x as f32, v.y as f32, v.z as f32)
}

fn large(v: Small) -> Vec3 {
    Vec3::new(f64::from(v.x), f64::from(v.y), f64::from(v.z))
}

fn part(hull: Hull) -> NewCollider {
    NewCollider {
        material: Material {
            friction: 0.5,
            bounce: 0.0,
            ..Material::default()
        },
        ..NewCollider::new(Shape::Hull(Arc::new(hull)))
    }
}

/// A block whose upper side is the plane.
fn block(plane: &Plane) -> Result<(NewBody, NewCollider), String> {
    let normal = small(plane.normal)
        .try_normalize(f32::MIN_POSITIVE)
        .ok_or("a plane has no direction")?;
    let corners: Vec<Small> = (0..8)
        .map(|i| {
            let side = |bit: i32| if i & bit == 0 { -ENDLESS } else { ENDLESS };
            Small::new(side(1), if i & 2 == 0 { -ENDLESS } else { 0.0 }, side(4))
        })
        .collect();
    let body = NewBody {
        pose: Pose::new(small(plane.point), quat_between(Small::Y, normal)),
        ..NewBody::default()
    };
    let hull = Hull::of(&corners).map_err(|e| e.to_string())?;
    Ok((body, part(hull)))
}

fn chunk(
    cell: &VoronoiCellInput<'_>,
    mass: f64,
    speed: Vec3,
) -> Result<(NewBody, NewCollider), String> {
    let corners: Vec<Small> = cell
        .vertices
        .iter()
        .map(|&p| small(p - cell.center))
        .collect();
    let [xx, yy, zz, xy, xz, yz] = cell.inertia.map(|i| (i * mass / cell.volume) as f32);
    let hull = Hull::of(&corners).map_err(|e| format!("a Voronoi cell has no convex hull: {e}"))?;
    let mass = Mass {
        mass: mass as f32,
        centre: Small::ZERO,
        inertia: Mat3::from_cols(
            Small::new(xx, xy, xz),
            Small::new(xy, yy, yz),
            Small::new(xz, yz, zz),
        ),
    };
    let body = NewBody {
        kind: Kind::Dynamic,
        pose: Pose::new(small(cell.center), Quat::IDENTITY),
        velocity: small(speed),
        may_sleep: false,
        ..NewBody::default()
    };
    let part = NewCollider {
        weight: Weight::Exact(mass),
        ..part(hull)
    };
    Ok((body, part))
}

impl DebrisWorld for Debris {
    fn box_clone(&self) -> Box<dyn DebrisWorld> {
        Box::new(self.clone())
    }

    fn step(&mut self, h: f64, gravity: f64) -> Result<(), String> {
        let gravity = Small::new(0.0, -(gravity as f32), 0.0);
        // It wakes everything, so only where it is another one.
        if self.world.config().gravity != gravity {
            self.world.set_gravity(gravity).map_err(|e| e.to_string())?;
        }
        self.world.step(h as f32).map_err(|e| e.to_string())?;
        let all = self.chunks.iter().filter_map(|&id| self.world.body(id));
        if all.clone().any(|body| !body.pose.at.is_finite()) {
            return Err("a debris chunk position is not finite".into());
        }
        Ok(())
    }

    fn chunks(&self, masses: &[f64]) -> Vec<DebrisChunk> {
        let bodies = self.chunks.iter().filter_map(|&id| self.world.body(id));
        let chunk = |(body, &mass): (&bodies::body::Body, &f64)| DebrisChunk {
            // The mass is at the origin of the body.
            position: large(body.pose.at),
            velocity: large(body.velocity),
            mass,
        };
        bodies.zip(masses).map(chunk).collect()
    }
}

/// The chunks as they are one step after the group broke.
pub fn debris_factory(
    cells: &[VoronoiCellInput<'_>],
    masses: &[f64],
    speed: Vec3,
    planes: &[Plane],
    gravity: f64,
    h: f64,
) -> Result<Box<dyn DebrisWorld>, String> {
    let config = Config {
        gravity: Small::new(0.0, -(gravity as f32), 0.0),
        most_speed: MOST_SPEED,
        ..Config::default()
    };
    let mut world = World::new(config).map_err(|e| e.to_string())?;
    let mut add = |(body, part): (NewBody, NewCollider)| {
        let id = world.add_body(&body)?;
        world.add_collider(id, &part)?;
        Ok(id)
    };
    let why = |e: bodies::world::Error| e.to_string();
    for plane in planes {
        add(block(plane)?).map_err(why)?;
    }
    let mut chunks = Vec::with_capacity(cells.len());
    for (cell, &mass) in cells.iter().zip(masses) {
        chunks.push(add(chunk(cell, mass, speed)?).map_err(why)?);
    }
    let mut debris = Debris { world, chunks };
    debris.step(h, gravity)?;
    Ok(Box::new(debris))
}
