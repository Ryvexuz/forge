//! Many small bodies that fall on a wavy surface: does one fall through, how deep do they sink in, and
//! do they come to rest?
//!
//! The scene, its random numbers and its measure are those of Box3D's `shared/mesh_drop.c` and
//! `benchmark/mesh_soak.c` (MIT, © Erin Catto).
#![allow(dead_code)]

use std::f32::consts::TAU;
use std::sync::Arc;

use bodies::body::Kind;
use bodies::collider::{Filter, Material};
use bodies::hull::Hull;
use bodies::math::{Pose, Quat, Vec3};
use bodies::shape::{Capsule, Shape, Sphere};
use bodies::surface::{Height, Mesh};
use bodies::tuning::SLOP;
use bodies::world::{Config, NewBody, NewCollider, World};

pub const SHAPES: [&str; 4] = ["box", "capsule", "cylinder", "sphere"];
/// Depths that count, in slops.
pub const LEVELS: [f32; 4] = [4.0, 8.0, 16.0, 32.0];
const RADIUS: f32 = 0.05;
const HALF_LENGTH: f32 = 0.2;
const ROUGH: Material = Material {
    friction: 0.6,
    bounce: 0.0,
    rolling: 0.0,
    belt: Vec3::ZERO,
};

/// The ground, and what is needed to say how deep something is in it.
pub struct Wave {
    cells: usize,
    cell: f32,
    amplitude: f32,
    along: [Vec<f32>; 2],
    /// Heights on a grid instead of a mesh, which cuts its cells the other way.
    grid: bool,
    shape: Shape,
}

impl Wave {
    /// A `rough` one has bumps smaller than the bodies.
    pub fn new(rough: bool, grid: bool) -> Self {
        let (cells, cell, amplitude, waves) = if rough {
            (640, 0.03125, 0.015, [5.9, 4.7])
        } else {
            (40, 1.0, 0.5, [0.2, 0.1])
        };
        let along = waves.map(|often: f32| -> Vec<f32> {
            let turn = |i| (TAU * often * cell * i as f32).sin();
            (0..=cells).map(turn).collect()
        });
        let mut wave = Self {
            cells,
            cell,
            amplitude,
            along,
            grid,
            shape: Shape::Sphere(Sphere {
                centre: Vec3::ZERO,
                radius: 1.0,
            }),
        };
        let (points, long) = (cells + 1, cells as f32 * cell);
        wave.shape = if grid {
            let heights = (0..points * points).map(|k| wave.point(k % points, k / points).y);
            let heights: Vec<f32> = heights.collect();
            let size = Vec3::new(long, 1.0, long);
            Shape::Height(Arc::new(
                Height::new(&heights, points, size).expect("ground"),
            ))
        } else {
            let corners = (0..points * points).map(|k| wave.point(k / points, k % points));
            let corners: Vec<Vec3> = corners.collect();
            let mut triangles = Vec::new();
            for k in (0..cells).flat_map(|x| (0..cells).map(move |z| x * points + z)) {
                let [a, b, c, d] = [k, k + 1, k + points + 1, k + points].map(|k| k as u32);
                triangles.extend([[a, b, c], [a, c, d]]);
            }
            Shape::Mesh {
                mesh: Arc::new(Mesh::new(&corners, &triangles).expect("a mesh")),
                scale: Vec3::ONE,
            }
        };
        wave
    }

    fn point(&self, x: usize, z: usize) -> Vec3 {
        let start = -0.5 * self.cells as f32 * self.cell;
        Vec3::new(
            start + self.cell * x as f32,
            self.amplitude * self.along[0][x] * self.along[1][z],
            start + self.cell * z as f32,
        )
    }

    /// How far above the triangle under or over it a point is.
    fn distance(&self, p: Vec3) -> f32 {
        let start = -0.5 * self.cells as f32 * self.cell;
        let place = |v: f32| (v - start) / self.cell;
        let cell = |v: f32| (place(v).max(0.0) as usize).min(self.cells - 1);
        let (x, z) = (cell(p.x), cell(p.z));
        let (u, v) = (place(p.x) - x as f32, place(p.z) - z as f32);
        // Two corners on the cut, and the third on the side where the point is.
        let (a, b, third) = if self.grid {
            let third = if u + v < 1.0 { (x, z) } else { (x + 1, z + 1) };
            (self.point(x, z + 1), self.point(x + 1, z), third)
        } else {
            let third = if v >= u { (x, z + 1) } else { (x + 1, z) };
            (self.point(x, z), self.point(x + 1, z + 1), third)
        };
        let normal = (self.point(third.0, third.1) - a).cross(b - a).normalize();
        normal.dot(p - a) * normal.y.signum()
    }
}

/// What happened in one generation, or in several.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Outcome {
    pub bodies: usize,
    /// Fell through.
    pub through: usize,
    /// Never came to rest.
    pub awake: usize,
    /// Were once deeper in the ground than each of [`LEVELS`].
    pub deep: [usize; 4],
    /// In slops.
    pub deepest: f32,
    pub steps: usize,
}

impl Outcome {
    pub fn add(&mut self, other: &Self) {
        self.bodies += other.bodies;
        self.through += other.through;
        self.awake += other.awake;
        for (sum, deep) in self.deep.iter_mut().zip(other.deep) {
            *sum += deep;
        }
        self.deepest = self.deepest.max(other.deepest);
        self.steps = self.steps.max(other.steps);
    }
}

fn hash(mut x: u32) -> u32 {
    x = (x ^ (x >> 16)).wrapping_mul(0x7feb_352d);
    x = (x ^ (x >> 15)).wrapping_mul(0x846c_a68b);
    (x ^ (x >> 16)).max(1)
}

/// Drops `side` times `side` bodies of one of [`SHAPES`] and waits until all sleep. They meet only the
/// ground.
pub fn generation(wave: &Wave, shape: usize, side: usize, number: u32) -> Outcome {
    let mut world = World::new(Config {
        gravity: Vec3::new(0.0, -10.0, 0.0),
        ..Config::default()
    })
    .expect("a world");
    let ground = world.add_body(&NewBody::default()).expect("a body");
    let long = 0.5 * wave.cells as f32 * wave.cell;
    let wall = |x: f32, z: f32| {
        let half = Vec3::new(
            if x == 0.0 { long } else { 0.1 },
            1.0,
            if z == 0.0 { long } else { 0.1 },
        );
        let place = Pose::new(Vec3::new(x, 1.0, z), Quat::IDENTITY);
        let hull = Hull::cube(half).expect("a wall");
        Shape::Hull(Arc::new(hull.scaled(Vec3::ONE, &place).expect("a wall")))
    };
    let walls = [(long, 0.0), (-long, 0.0), (0.0, long), (0.0, -long)].map(|(x, z)| wall(x, z));
    for shape in std::iter::once(wave.shape.clone()).chain(walls) {
        let new = NewCollider {
            material: ROUGH,
            ..NewCollider::new(shape)
        };
        world.add_collider(ground, &new).expect("a collider");
    }

    let (hull, points): (_, Vec<Vec3>) = match shape {
        0 => {
            let hull = Hull::cube(Vec3::new(0.02, 0.2, 0.04)).expect("a box");
            (Some(hull.clone()), hull.corners.clone())
        }
        2 => {
            let ring = (0..12).map(|i| {
                let (sin, cos) = (TAU / 6.0 * (i / 2) as f32).sin_cos();
                let y = if i % 2 == 0 { 0.0 } else { 0.4 };
                Vec3::new(RADIUS * cos, y, RADIUS * sin)
            });
            let ring: Vec<Vec3> = ring.collect();
            (Some(Hull::of(&ring).expect("a cylinder")), ring)
        }
        1 => {
            let end = Vec3::Y * HALF_LENGTH;
            (None, vec![-end, end])
        }
        _ => (None, vec![Vec3::ZERO]),
    };
    let radius = if hull.is_some() { 0.0 } else { RADIUS };
    let shape = match (hull, &points[..]) {
        (Some(hull), _) => Shape::Hull(Arc::new(hull)),
        (None, &[a, b]) => Shape::Capsule(Capsule { a, b, radius }),
        _ => Shape::Sphere(Sphere {
            centre: Vec3::ZERO,
            radius,
        }),
    };
    let reach = points.iter().fold(0f32, |m, p| m.max(p.length())) + radius;

    let mut state = hash(hash(12345).wrapping_add(number));
    let mut dice = |most: f32| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        most * (2.0 * (state % 32768) as f32 / 32767.0 - 1.0)
    };
    let mut all = Vec::new();
    for k in 0..side * side {
        let mut some = |most| Vec3::new(dice(most), dice(most), dice(most));
        let (velocity, spin) = (some(1.0), some(5.0));
        let place = |i: usize| 0.5 * (i as f32 - 0.5 * side as f32);
        let at = Vec3::new(place(k / side), 5.0, place(k % side));
        let body = NewBody {
            kind: Kind::Dynamic,
            pose: Pose::new(at, Quat::IDENTITY),
            velocity,
            spin,
            ..NewBody::default()
        };
        let body = world.add_body(&body).expect("a body");
        let new = NewCollider {
            material: Material {
                rolling: if radius > 0.0 { 0.4 } else { 0.1 },
                ..ROUGH
            },
            filter: Filter {
                is: 2,
                meets: 1,
                group: 0,
            },
            ..NewCollider::new(shape.clone())
        };
        world.add_collider(body, &new).expect("a collider");
        all.push(body);
    }

    let limit = if points.len() == 2 { 3000 } else { 1000 };
    let mut deepest = vec![f32::MIN; all.len()];
    let mut through = vec![false; all.len()];
    let mut steps = 0;
    while steps < limit && world.awake().next().is_some() {
        world.step(1.0 / 60.0).expect("a step");
        steps += 1;
        for (i, body) in all.iter().enumerate() {
            let pose = world.body(*body).expect("a body").pose;
            through[i] |= pose.at.y < -2.0;
            if pose.at.y - reach > wave.amplitude || through[i] {
                continue;
            }
            for p in &points {
                let depth = radius - wave.distance(pose.point(*p));
                deepest[i] = deepest[i].max(depth / SLOP);
            }
        }
    }
    Outcome {
        bodies: all.len(),
        through: through.iter().filter(|&&through| through).count(),
        awake: world.awake().count(),
        deep: LEVELS.map(|level| deepest.iter().filter(|&&d| d > level).count()),
        deepest: deepest.iter().fold(f32::MIN, |m, &d| m.max(d)),
        steps,
    }
}
