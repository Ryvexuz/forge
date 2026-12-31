//! What meshes and ground cost: building, memory, finding triangles, rays, and touching.
//!
//!   surface_bench [build] [query] [touch] [slide] [mesh] [heights] [box] [cylinder] [capsule] [sphere]
//!
//! The ground is the wave of Box3D's `mesh_benchmark.c` (MIT, © Erin Catto), a million triangles of half
//! a metre. `tools/surface_bench.c` does the same in Box3D. Times are the best and the middle of all runs.

use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use bodies::body::Kind;
use bodies::collider::Material;
use bodies::contact::SurfaceContact;
use bodies::hull::Hull;
use bodies::math::{Aabb, Pose, Vec3, quat_from_axis_angle};
use bodies::shape::{Capsule, Shape, Sphere};
use bodies::surface::{Height, Mesh, Surface, collide};
use bodies::world::{Config, NewBody, NewCollider, World};
use threads::Pool;

/// Cells along each side, and how long each is.
const CELLS: usize = 708;
const CELL: f32 = 0.5;
const PLACES: usize = 4096;
/// Everything is done so often, in pieces of so many places. Another program may take the core away for a
/// while, but hardly from the same piece each time.
const RUNS: usize = 15;
const PIECE: usize = 128;

fn height(i: usize, j: usize) -> f32 {
    let (i, j) = (i as f32, j as f32);
    0.5 * (0.31 * i).sin() * (0.23 * j).cos() + 0.25 * (0.07 * (i + 2.0 * j)).sin()
}

fn wave() -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let row = CELLS + 1;
    let corners = (0..row * row).map(|k| {
        let (i, j) = (k / row, k % row);
        Vec3::new(CELL * i as f32, height(i, j), CELL * j as f32)
    });
    let mut triangles = Vec::new();
    for k in (0..CELLS).flat_map(|i| (0..CELLS).map(move |j| i * row + j)) {
        let [a, b, c, d] = [k, k + 1, k + row + 1, k + row].map(|k| k as u32);
        triangles.extend([[a, b, c], [a, c, d]]);
    }
    (corners.collect(), triangles)
}

/// Numbers that look random, the same in every program.
struct Dice(u64);

impl Dice {
    /// From 0 to 1.
    fn one(&mut self) -> f32 {
        self.0 = (self.0)
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 40) as f32 / (1 << 24) as f32
    }

    /// A point on the ground, not too near its end.
    fn place(&mut self) -> Vec3 {
        let mut cell = || 10 + (self.one() * (CELLS - 20) as f32) as usize;
        let (i, j) = (cell(), cell());
        let (x, z) = (self.one(), self.one());
        // In the first triangle of the cell or on the edge to the second.
        let (x, z) = (x.min(z), z);
        let (a, b, c) = (height(i, j), height(i, j + 1), height(i + 1, j + 1));
        let y = a + z * (b - a) + x * (c - b);
        Vec3::new((i as f32 + x) * CELL, y, (j as f32 + z) * CELL)
    }
}

/// Does it for all places `RUNS` times and says how long one took: from the best of each piece, and in the
/// middle of the runs.
fn time(name: &str, mut work: impl FnMut(std::ops::Range<usize>)) {
    let mut best = [f64::MAX; PLACES / PIECE];
    let mut all = Vec::new();
    for _ in 0..RUNS {
        let mut sum = 0.0;
        for (i, best) in best.iter_mut().enumerate() {
            let begin = Instant::now();
            work(i * PIECE..(i + 1) * PIECE);
            let took = begin.elapsed().as_secs_f64();
            *best = best.min(took);
            sum += took;
        }
        all.push(sum);
    }
    all.sort_by(f64::total_cmp);
    let each = |sum: f64| sum * 1e9 / PLACES as f64;
    let (best, middle) = (each(best.iter().sum()), each(all[RUNS / 2]));
    println!("{name:34} {best:9.0} {middle:9.0} ns");
}

fn build(corners: &[Vec3], triangles: &[[u32; 3]]) {
    for threads in [1, 4, 12] {
        let pool = if threads > 1 {
            Pool::new(threads)
        } else {
            Pool::one()
        };
        let name = format!("build on {threads} threads");
        let begin = Instant::now();
        let mut all: Vec<f64> = Vec::new();
        while all.len() < 3 || begin.elapsed().as_secs() < 3 && all.len() < RUNS {
            let one = Instant::now();
            black_box(Mesh::on(&pool, corners, triangles, &[]).expect("a mesh"));
            all.push(one.elapsed().as_secs_f64() * 1e3);
        }
        all.sort_by(f64::total_cmp);
        println!("{name:34} {:9.1} {:9.1} ms", all[0], all[all.len() / 2]);
    }
}

fn shapes() -> [(&'static str, Shape, f32); 4] {
    let hull = |hull| Shape::Hull(Arc::new(hull));
    [
        (
            "box",
            hull(Hull::cube(Vec3::new(0.5, 0.4, 0.35)).unwrap()),
            0.4,
        ),
        ("cylinder", hull(Hull::cylinder(0.4, 0.3, 16).unwrap()), 0.3),
        (
            "capsule",
            Shape::Capsule(Capsule {
                a: Vec3::new(-0.4, 0.0, 0.0),
                b: Vec3::new(0.4, 0.0, 0.0),
                radius: 0.25,
            }),
            0.25,
        ),
        (
            "sphere",
            Shape::Sphere(Sphere {
                centre: Vec3::ZERO,
                radius: 0.4,
            }),
            0.4,
        ),
    ]
}

fn query(name: &str, surface: &Surface, off: Vec3) {
    let mut dice = Dice(1);
    for half in [0.5, 2.0] {
        let areas: Vec<Aabb> = (0..PLACES)
            .map(|_| {
                let (at, half) = (dice.place() - off, Vec3::splat(half));
                Aabb {
                    min: at - half,
                    max: at + half,
                }
            })
            .collect();
        let mut list = Vec::new();
        let mut found = 0;
        for area in &areas {
            surface.each_triangle(area, &mut list, |_, _| found += 1);
        }
        let each = found as f64 / PLACES as f64;
        time(
            &format!("{name}: box of {} m, {each:.1} found", 2.0 * half),
            |some| {
                for area in &areas[some] {
                    surface.each_triangle(area, &mut list, |_, [a, b, c]| {
                        black_box(a.x + b.x + c.x);
                    });
                }
            },
        );
    }
    let rays: Vec<(Vec3, Vec3)> = (0..PLACES)
        .map(|_| {
            let to = dice.place() - off;
            let from = to + Vec3::new(20.0 * dice.one() - 10.0, 10.0, 20.0 * dice.one() - 10.0);
            (from, (to - from).normalize())
        })
        .collect();
    let hits = rays
        .iter()
        .filter(|r| surface.ray(r.0, r.1, 100.0).is_some());
    let name = format!("{name}: ray, {} of {PLACES} hit", hits.count());
    time(&name, |some| {
        for &(from, way) in &rays[some] {
            black_box(surface.ray(from, way, 100.0));
        }
    });
}

fn touch(name: &str, surface: &Surface, off: Vec3, wants: &dyn Fn(&str) -> bool) {
    for (shape_name, shape, high) in shapes().iter().filter(|s| wants(s.0)) {
        let mut dice = Dice(2);
        let poses: Vec<[Pose; 2]> = (0..PLACES)
            .map(|_| {
                let at = dice.place() - off + Vec3::Y * (high - 0.01);
                let turn = 6.0 * dice.one();
                let pose = |by: f32| {
                    let turn = quat_from_axis_angle(Vec3::Y, turn + by);
                    Pose::new(at + Vec3::new(by, 0.0, by), turn)
                };
                [pose(0.0), pose(0.02)]
            })
            .collect();
        let mut out = Vec::new();
        let (mut manifolds, mut points) = (0, 0);
        for pose in &poses {
            collide(
                surface,
                shape,
                &pose[0],
                &mut SurfaceContact::default(),
                &mut out,
            );
            manifolds += out.len();
            points += out.iter().map(|m| m.count).sum::<usize>();
        }
        let per = |n: usize| n as f64 / PLACES as f64;
        println!(
            "{shape_name}: {:.2} manifolds, {:.2} points",
            per(manifolds),
            per(points)
        );
        time(&format!("{name}: {shape_name} anew"), |some| {
            for pose in &poses[some] {
                let mut seen = SurfaceContact::default();
                collide(surface, shape, &pose[0], &mut seen, &mut out);
                black_box(&out);
            }
        });
        let mut seen = vec![SurfaceContact::default(); PLACES];
        let mut step = 0;
        time(&format!("{name}: {shape_name} again"), |some| {
            if some.start == 0 {
                step ^= 1;
            }
            for (pose, seen) in poses[some.clone()].iter().zip(&mut seen[some]) {
                collide(surface, shape, &pose[step], seen, &mut out);
                black_box(&out);
            }
        });
    }
}

/// Two thousand bodies that slide over the ground, so that all contacts are found anew in each step.
fn slide(name: &str, ground: &Shape, at: Vec3, wants: &dyn Fn(&str) -> bool) {
    let slippery = Material {
        friction: 0.0,
        ..Material::default()
    };
    for (shape_name, shape, high) in shapes().into_iter().filter(|s| wants(s.0)) {
        let mut world = World::new(Config {
            pool: Pool::one(),
            sleep: false,
            times: true,
            ..Config::default()
        })
        .expect("a world");
        let mut add = |body: &NewBody, shape: &Shape| {
            let body = world.add_body(body).expect("a body");
            let new = NewCollider {
                material: slippery,
                ..NewCollider::new(shape.clone())
            };
            world.add_collider(body, &new).expect("a collider");
        };
        let place = Pose::new(at, bodies::math::Quat::IDENTITY);
        add(
            &NewBody {
                pose: place,
                ..NewBody::default()
            },
            ground,
        );
        let mut dice = Dice(3);
        for _ in 0..2000 {
            let new = NewBody {
                kind: Kind::Dynamic,
                pose: Pose::new(dice.place() + Vec3::Y * (high + 0.1), place.turn),
                velocity: Vec3::new(6.0 * dice.one() - 3.0, 0.0, 6.0 * dice.one() - 3.0),
                ..NewBody::default()
            };
            add(&new, &shape);
        }
        let mut times = Vec::new();
        for step in 0..120 {
            let begin = Instant::now();
            world.step(1.0 / 60.0).expect("a step");
            if step >= 60 {
                let all = begin.elapsed().as_secs_f32() * 1e3;
                times.push((world.times().collide, all));
            }
        }
        let middle = |of: fn(&(f32, f32)) -> f32| {
            let mut all: Vec<f32> = times.iter().map(of).collect();
            all.sort_by(f32::total_cmp);
            (all[3], all[30])
        };
        let (collide, all) = (middle(|t| t.0), middle(|t| t.1));
        println!(
            "{name}: 2000 of {shape_name} slide    collide {:.2} {:.2} ms, step {:.2} {:.2} ms",
            collide.0, collide.1, all.0, all.1
        );
    }
}

fn main() {
    let asked: Vec<String> = std::env::args().skip(1).collect();
    // Of what belongs together all are done, unless some of it is asked for.
    let wants_of = |all: &[&str], what: &str| {
        let has = |what: &str| asked.iter().any(|a| a == what);
        has(what) || !all.iter().any(|one| has(one))
    };
    let wants = |what: &str| wants_of(&["build", "query", "touch", "slide"], what);
    let wants_shape = |what: &str| wants_of(&["box", "cylinder", "capsule", "sphere"], what);
    let (corners, triangles) = wave();
    println!("{:34} {:>9} {:>9}", "", "best", "middle");
    if wants("build") {
        build(&corners, &triangles);
    }
    let mesh = Arc::new(Mesh::new(&corners, &triangles).expect("a mesh"));
    let row = CELLS + 1;
    // Its rows run along z.
    let heights: Vec<f32> = (0..row * row).map(|k| height(k % row, k / row)).collect();
    let long = CELL * CELLS as f32;
    let begin = Instant::now();
    let field = Height::new(&heights, row, Vec3::new(long, 1.0, long)).expect("ground");
    let field_ms = begin.elapsed().as_secs_f64() * 1e3;
    let count = triangles.len() as f64;
    if wants("build") {
        println!("height field built in {field_ms:.1} ms");
        println!(
            "bytes for each triangle: mesh {:.1}, height field {:.2}",
            mesh.memory() as f64 / count,
            field.memory() as f64 / count
        );
    }
    let scale = Vec3::ONE;
    let mesh = Shape::Mesh { mesh, scale };
    let field = Shape::Height(Arc::new(field));
    let off = Vec3::new(0.5 * long, 0.0, 0.5 * long);
    for (name, shape, off) in [("mesh", &mesh, Vec3::ZERO), ("heights", &field, off)] {
        if !wants_of(&["mesh", "heights"], name) {
            continue;
        }
        let surface = Surface::of(shape).expect("a surface");
        if wants("query") {
            query(name, &surface, off);
        }
        if wants("touch") {
            touch(name, &surface, off, &wants_shape);
        }
        if wants("slide") {
            slide(name, shape, off, &wants_shape);
        }
    }
}
