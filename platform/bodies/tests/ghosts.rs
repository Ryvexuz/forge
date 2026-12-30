//! Box3D's scan for pushes from edges that nobody can touch, with its scenes, its judgement and its
//! results to compare with: no such push at all, and nobody slower at the end.
//!
//! After `shared/ghost_collisions.c` and `benchmark/ghost_scan.c` (MIT, © Erin Catto). Its bodies there
//! can do without contacts before they touch, which it uses for the chamfers; ours always have them.

mod common;

use std::f32::consts::PI;
use std::sync::Arc;

use bodies::body::BodyId;
use bodies::collider::Material;
use bodies::hull::Hull;
use bodies::math::{Aabb, Pose, Quat, Vec3, boxed, quat_from_axis_angle};
use bodies::shape::{Capsule, Shape};
use bodies::surface::{Height, Mesh};
use bodies::world::{NewBody, NewCollider, World};
use common::*;
use threads::Pool;

const CELL: f32 = 0.25;
const RAIL: f32 = 0.35;
const CHAMFER: f32 = 0.05;
const DROP: f32 = CHAMFER / 1.5;
/// Columns, metres between them and where the body begins, of the meshes of PEEL.
const PEEL: [(usize, f32, f32); 4] = [
    (4, 4.0, -55.0),
    (4, 4.0, -54.0),
    (4, 0.4, -55.0),
    (16, 0.4, -54.0),
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Scene {
    Flat,
    Ramp,
    Cliff,
    Crest,
    Bumps,
    Peel(usize),
    Chamfer,
    Rail,
    Beams,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Slider {
    Box,
    Capsule,
    Upright,
    Sphere,
    Cylinder,
}

#[derive(Debug, Clone, Copy)]
struct Case {
    scene: Scene,
    slider: Slider,
    mirror: bool,
    heights: bool,
}

/// Points of the ground from left to right, `x` and `y`. For the rail `z` and `y`.
fn profile(scene: Scene, heights: bool) -> Vec<[f32; 2]> {
    match scene {
        Scene::Flat => vec![[-20.0, 0.0], [20.0, 0.0]],
        Scene::Ramp => vec![
            [-20.0, 20.0 * (8.0 * PI / 180.0).tan()],
            [0.0, 0.0],
            [20.0, 0.0],
        ],
        Scene::Cliff => {
            let foot = if heights { CELL } else { 0.0 };
            vec![[-20.0, 3.0], [0.0, 3.0], [foot, 0.0], [20.0, 0.0]]
        }
        Scene::Crest => vec![
            [-20.0, 0.0],
            [-10.0, 0.0],
            [0.0, 1.0],
            [10.0, 0.0],
            [20.0, 0.0],
        ],
        Scene::Bumps => (0..=80)
            .map(|i| {
                let x = -20.0 + 0.5 * i as f32;
                let bump = 0.05 * (1.0 - (PI * x).cos());
                [x, if x < -10.0 { 0.0 } else { bump }]
            })
            .collect(),
        Scene::Peel(_) => (0..32)
            .rev()
            .map(|i| [62.0 - 4.0 * i as f32, 1.0 + 0.1 * 1.25f32.powi(i)])
            .collect(),
        Scene::Chamfer => {
            let mut points = vec![[-20.0, 0.0]];
            for i in 0..28 {
                let x = -8.0 + i as f32;
                points.extend([
                    [x, 0.0],
                    [x + CHAMFER, -DROP],
                    [x + 2.0 * CHAMFER, -DROP],
                    [x + 3.0 * CHAMFER, 0.0],
                ]);
            }
            points.push([20.0, 0.0]);
            points
        }
        Scene::Rail => vec![
            [-6.0, 0.0],
            [0.0, 0.0],
            [0.0, RAIL],
            [0.08, RAIL],
            [0.08, -0.4],
        ],
        Scene::Beams => {
            let wall = if heights { CHAMFER } else { 0.0 };
            let mut points = vec![[-20.0, 0.0]];
            for i in 0..19 {
                let left = -8.0 + 0.75 * i as f32 + 0.4;
                let right = -8.0 + 0.75 * (i + 1) as f32;
                points.extend([
                    [left - CHAMFER, 0.0],
                    [left, -DROP],
                    [left + wall, -0.8],
                    [right - wall, -0.8],
                    [right, -DROP],
                    [right + CHAMFER, 0.0],
                ]);
            }
            points.push([20.0, 0.0]);
            points
        }
    }
}

fn cells(length: f32, size: f32) -> usize {
    ((length / size - 0.01).ceil() as usize).max(1)
}

/// The points and those between them, no farther apart than a cell.
fn finer(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let mut all = vec![points[0]];
    for two in points.windows(2) {
        let [a, b] = [two[0], two[1]];
        let n = cells((b[0] - a[0]).hypot(b[1] - a[1]), CELL);
        for i in 1..=n {
            let part = i as f32 / n as f32;
            all.push([a[0] + part * (b[0] - a[0]), a[1] + part * (b[1] - a[1])]);
        }
    }
    all
}

struct Ground {
    profile: Vec<[f32; 2]>,
    half_length: f32,
    half_width: f32,
}

fn stand(world: &mut World, pose: Pose, shape: Shape) {
    let new = NewBody {
        pose,
        ..NewBody::default()
    };
    slippery(world, &new, shape);
}

/// Box3D takes the root of the product of both frictions, so there one of zero is enough.
fn slippery(world: &mut World, body: &NewBody, shape: Shape) -> BodyId {
    let id = world.add_body(body).expect("a body");
    let material = Material {
        friction: 0.0,
        ..Material::default()
    };
    let new = NewCollider {
        material,
        ..NewCollider::new(shape)
    };
    world.add_collider(id, &new).expect("a collider");
    id
}

fn lay(world: &mut World, case: &Case) -> Ground {
    let rail = case.scene == Scene::Rail;
    let mut ground = Ground {
        profile: profile(case.scene, case.heights),
        half_length: if rail { 10.0 } else { 20.0 },
        half_width: if rail { 6.0 } else { 3.0 },
    };
    let mut wide = cells(2.0 * ground.half_width, CELL);
    if let Scene::Peel(preset) = case.scene {
        wide = PEEL[preset].0 - 1;
        ground.half_width = 0.5 * PEEL[preset].1 * wide as f32;
        stand(world, at(65.0, -1.0, 0.0), cube(v(140.0, 1.0, 30.0)));
    }
    if case.heights {
        lay_heights(world, case, &ground, wide);
    } else {
        lay_mesh(world, case, &ground, wide);
    }
    ground
}

fn lay_mesh(world: &mut World, case: &Case, ground: &Ground, wide: usize) {
    let rail = case.scene == Scene::Rail;
    let peel = matches!(case.scene, Scene::Peel(_));
    let points = if peel {
        ground.profile.clone()
    } else {
        finer(&ground.profile)
    };
    // Along the other way.
    let (half, count) = if rail {
        (ground.half_length, cells(2.0 * ground.half_length, CELL))
    } else {
        (ground.half_width, wide)
    };
    // The data has x the other way around and the scale turns it back.
    let sign = if case.mirror { -1.0 } else { 1.0 };
    let mut vertices = Vec::new();
    for &[along, y] in &points {
        for j in 0..=count {
            let across = -half + 2.0 * half * j as f32 / count as f32;
            vertices.push(if rail {
                v(sign * across, y, along)
            } else {
                v(sign * along, y, across)
            });
        }
    }
    let stride = count as u32 + 1;
    let mut triangles = Vec::new();
    for i in 0..points.len() as u32 - 1 {
        for j in 0..count as u32 {
            let a = i * stride + j;
            let (b, c, d) = (a + 1, a + stride + 1, a + stride);
            let two = if !peel && (i + j) & 1 != 0 {
                [[a, b, d], [b, c, d]]
            } else {
                [[a, b, c], [c, d, a]]
            };
            triangles.extend(two.map(|[a, b, c]| {
                // The rail runs the other way.
                if case.mirror != rail {
                    [a, c, b]
                } else {
                    [a, b, c]
                }
            }));
        }
    }
    let mesh = Arc::new(Mesh::new(&vertices, &triangles).expect("a mesh"));
    let scale = v(sign, 1.0, 1.0);
    stand(world, Pose::IDENTITY, Shape::Mesh { mesh, scale });
}

fn lay_heights(world: &mut World, case: &Case, ground: &Ground, wide: usize) {
    let points = &ground.profile;
    let (from, to) = match case.scene {
        Scene::Peel(_) => (points[0][0], points[points.len() - 1][0]),
        _ => (-ground.half_length, ground.half_length),
    };
    let long = match case.scene {
        Scene::Peel(_) => points.len() - 1,
        Scene::Chamfer | Scene::Beams => cells(to - from, CHAMFER),
        _ => cells(to - from, CELL),
    };
    let height = |x: f32| {
        let k = points.windows(2).position(|p| x <= p[1][0]);
        let Some(k) = k else {
            return points[points.len() - 1][1];
        };
        let (a, b) = (points[k], points[k + 1]);
        let dx = b[0] - a[0];
        let part = if dx > 0.0 {
            ((x - a[0]) / dx).clamp(0.0, 1.0)
        } else {
            1.0
        };
        a[1] + part * (b[1] - a[1])
    };
    let cell = 2.0 * ground.half_width / wide as f32;
    let over_rail = |z: f32| match z {
        _ if z < -0.5 * cell => 0.0,
        _ if z < 0.5 * cell => RAIL,
        _ => -0.4,
    };
    let turned = if case.mirror { -1.0 } else { 1.0 };
    let middle = 0.5 * (from + to);
    let mut heights = Vec::new();
    for row in 0..=wide {
        let z = turned * (row as f32 * cell - ground.half_width);
        for column in 0..=long {
            let part = column as f32 / long as f32 - 0.5;
            let x = middle + turned * part * (to - from);
            heights.push(if case.scene == Scene::Rail {
                over_rail(z)
            } else {
                height(x)
            });
        }
    }
    let size = v(to - from, 1.0, 2.0 * ground.half_width);
    let field = Height::new(&heights, long + 1, size).expect("ground");
    let turn = if case.mirror {
        Quat::new(0.0, 0.0, 1.0, 0.0)
    } else {
        Quat::IDENTITY
    };
    let pose = Pose::new(v(middle, 0.0, 0.0), turn);
    stand(world, pose, Shape::Height(Arc::new(field)));
}

fn slider(case: &Case) -> Shape {
    let peel = matches!(case.scene, Scene::Peel(_));
    let round = |half: Vec3, radius| {
        Shape::Capsule(Capsule {
            a: -half,
            b: half,
            radius,
        })
    };
    let (half, radius) = if peel { (2.0, 1.0) } else { (0.4, 0.2) };
    match case.slider {
        Slider::Box if peel => cube(Vec3::ONE),
        Slider::Box => cube(v(0.4, 0.2, 0.4)),
        Slider::Capsule => round(v(0.0, 0.0, half), radius),
        Slider::Upright => round(v(0.0, half, 0.0), radius),
        Slider::Sphere => ball(if peel { 1.0 } else { 0.25 }),
        Slider::Cylinder => {
            let (radius, half) = if peel { (1.0, 1.0) } else { (0.4, 0.2) };
            Shape::Hull(Arc::new(
                Hull::cylinder(radius, half, 16).expect("a cylinder"),
            ))
        }
    }
}

fn launch(world: &mut World, case: &Case, ground: &Ground) -> BodyId {
    let speed = if case.scene == Scene::Beams { 8.0 } else { 6.0 };
    let mut new = dynamic(Pose::IDENTITY);
    new.may_sleep = false;
    if matches!(case.scene, Scene::Chamfer | Scene::Beams) {
        new.locked = 8 | 16 | 32;
    }
    match case.scene {
        Scene::Peel(preset) => new.pose = at(PEEL[preset].2, 80.0, 0.0),
        Scene::Rail => {
            new.pose = at(-5.3, RAIL + 0.45, -0.15);
            new.pose.turn = quat_from_axis_angle(Vec3::Z, PI / 3.0);
            new.velocity = v(speed, 0.0, 0.0);
        }
        _ => {
            let points = &ground.profile;
            let k = points
                .windows(2)
                .position(|p| p[1][0] > -16.0)
                .expect("ground");
            let (a, b) = (points[k], points[k + 1]);
            let along = v(b[0] - a[0], b[1] - a[1], 0.0).normalize();
            let lift = match case.slider {
                Slider::Sphere => 0.25,
                Slider::Upright => 0.6,
                _ => 0.2,
            } + 0.01;
            let foot = v(-16.0, a[1] + (-16.0 - a[0]) * along.y / along.x, 0.0);
            new.pose.at = foot + v(-along.y, along.x, 0.0) * lift;
            new.pose.turn = quat_from_axis_angle(Vec3::Z, along.y.atan2(along.x));
            new.velocity = along * speed;
        }
    }
    slippery(world, &new, slider(case))
}

/// Whether nothing under the body can push it that way, give or take five degrees.
fn is_ghost(case: &Case, ground: &Ground, normal: Vec3, seen: &Aabb, z: [f32; 2]) -> bool {
    let least = (5.0 * PI / 180.0).sin();
    if case.scene == Scene::Rail {
        // It is the same all along x.
        return normal.x.abs() > least;
    }
    if normal.z.abs() > least {
        let at_side = if normal.z < 0.0 {
            z[0] < -ground.half_width + 0.05
        } else {
            z[1] > ground.half_width - 0.05
        };
        if !at_side {
            return true;
        }
    }
    let flat = normal.x.hypot(normal.y);
    if flat < least {
        return false;
    }
    let notches = matches!(case.scene, Scene::Chamfer | Scene::Beams);
    let (mut lower, mut upper) = (PI, -PI);
    for two in ground.profile.windows(2) {
        let [a, b] = [two[0], two[1]];
        let away = b[0].max(a[0]) < seen.min.x - 0.1 || seen.max.x + 0.1 < a[0].min(b[0]);
        // A flat bottom on edges keeps its own normal.
        if away || notches && (a[1] < 0.0 || b[1] < 0.0) {
            continue;
        }
        let angle = (b[0] - a[0]).atan2(a[1] - b[1]);
        (lower, upper) = (angle.min(lower), angle.max(upper));
    }
    let angle = normal.y.atan2(normal.x);
    let off = (lower - angle).max(angle - upper);
    off > 0.0 && (off > 0.5 * PI || flat * off.sin() > least)
}

/// What nobody could have touched, and how often the body got to the end.
fn scan(case: &Case) -> (Vec<String>, usize) {
    let mut world = world();
    let ground = lay(&mut world, case);
    let mut id = launch(&mut world, case, &ground);
    let shape = slider(case);
    let bounds = |world: &World, id| boxed(shape.bounds(), &world.body(id).unwrap().pose);
    let mut seen = bounds(&world, id);
    let (mut ghosts, mut runs, mut steps, mut pushes) = (Vec::new(), 0, 0, 0);
    for step in 0..900 {
        world.step(DT).expect("a step");
        let centre = world.body(id).unwrap().centre;
        let done = match case.scene {
            Scene::Peel(_) => centre.x > 100.0 || centre.y < -3.0 || steps > 900,
            _ => centre.x > ground.half_length - 1.0 || centre.y < -3.0,
        };
        if done {
            runs += 1;
            let over = centre.x.abs() < ground.half_length && centre.z.abs() < ground.half_width;
            if centre.y < -3.0 && over {
                ghosts.push(format!("step {step}: it fell through"));
            }
            world.remove_body(id).unwrap();
            id = launch(&mut world, case, &ground);
            seen = bounds(&world, id);
            steps = 0;
            continue;
        }
        steps += 1;
        for contact in world.contacts_of(id).filter(|c| c.surface.is_some()) {
            for m in contact.manifolds() {
                let push: f32 = m.pushes.total.iter().sum();
                if push <= 0.0 {
                    continue;
                }
                pushes += 1;
                let z = (0..m.points().len()).fold([f32::MAX, f32::MIN], |[l, h], i| {
                    let z = centre.z + m.from_second(i).z;
                    [l.min(z), h.max(z)]
                });
                if is_ghost(case, &ground, m.normal, &seen, z) {
                    let (n, p) = (m.normal.to_array(), (centre + m.from_second(0)).to_array());
                    ghosts.push(format!(
                        "step {step} normal {n:.3?} at {p:.2?} push {push:.3}"
                    ));
                }
            }
        }
        seen = bounds(&world, id);
    }
    assert!(pushes > 100, "{case:?}: hardly anything touched");
    (ghosts, runs)
}

/// How often it gets to the end in Box3D.
fn runs_there(case: &Case) -> usize {
    use Slider::*;
    match (case.scene, case.slider, case.heights) {
        (Scene::Ramp | Scene::Beams, ..) => 3,
        (Scene::Bumps, ..) => 1,
        (Scene::Rail, Box | Upright | Sphere, true) | (Scene::Rail, Upright, _) => 5,
        (Scene::Rail, _, true) | (Scene::Rail, Sphere, _) => 4,
        (Scene::Rail, Cylinder, _) => 3,
        _ => 2,
    }
}

fn scan_all(heights: bool) {
    let peel = (0..4).map(Scene::Peel);
    let scenes = [
        Scene::Flat,
        Scene::Ramp,
        Scene::Cliff,
        Scene::Crest,
        Scene::Bumps,
        Scene::Chamfer,
        Scene::Rail,
        Scene::Beams,
    ];
    let mut cases = Vec::new();
    for scene in scenes.into_iter().chain(peel) {
        for mirror in [false, true] {
            for slider in [
                Slider::Box,
                Slider::Capsule,
                Slider::Upright,
                Slider::Sphere,
                Slider::Cylinder,
            ] {
                let flat = matches!(slider, Slider::Box | Slider::Cylinder);
                if flat || !matches!(scene, Scene::Chamfer | Scene::Beams) {
                    cases.push(Case {
                        scene,
                        slider,
                        mirror,
                        heights,
                    });
                }
            }
        }
    }
    let found = Pool::new(3).each(cases.len(), |i| scan(&cases[i]));
    let mut bad = Vec::new();
    for (case, (ghosts, runs)) in cases.iter().zip(&found) {
        let there = runs_there(case);
        println!("{case:?}: {} ghosts, {runs} runs of {there}", ghosts.len());
        if !ghosts.is_empty() || *runs < there {
            let first = ghosts.first().cloned().unwrap_or_default();
            bad.push(format!(
                "{case:?}: {} ghosts, {runs} runs of {there}; {first}",
                ghosts.len()
            ));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[test]
fn no_ghosts_on_meshes() {
    scan_all(false);
}

#[test]
fn no_ghosts_on_height_fields() {
    scan_all(true);
}
