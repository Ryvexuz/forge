// Scenes shared by the Rapier and Jolt benchmarks, as plain data.
// `write` emits the text form that jolt_bench.cpp reads, so both engines get
// the same numbers. The analysis works on poses alone, so both are judged by
// the same code.

use std::collections::HashMap;
use std::fmt::Write as _;

pub type V3 = [f32; 3];
pub type Q4 = [f32; 4]; // x, y, z, w

pub fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
pub fn scale(a: V3, s: f32) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
pub fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub fn len(a: V3) -> f32 {
    dot(a, a).sqrt()
}
pub fn norm(a: V3) -> V3 {
    scale(a, 1.0 / len(a).max(1e-20))
}
pub fn rotate(q: Q4, v: V3) -> V3 {
    let u = [q[0], q[1], q[2]];
    let t = scale(cross(u, v), 2.0);
    add(add(v, scale(t, q[3])), cross(u, t))
}
pub fn conj(q: Q4) -> Q4 {
    [-q[0], -q[1], -q[2], q[3]]
}
pub fn axis_angle(axis: V3, angle: f32) -> Q4 {
    let a = norm(axis);
    let s = (angle * 0.5).sin();
    [a[0] * s, a[1] * s, a[2] * s, (angle * 0.5).cos()]
}

#[derive(Clone)]
pub enum Shape {
    Box(V3),
    Capsule { half_height: f32, radius: f32 },
    Hull(Vec<V3>),
}

pub struct Body {
    pub shape: usize,
    pub mass: f32, // 0 = static
    pub position: V3,
    pub rotation: Q4,
    pub velocity: V3,
    pub spin: V3,
}

pub enum Joint {
    Swing {
        a: usize,
        b: usize,
        anchor: V3,
        axis: V3,
        swing: f32,
        twist: [f32; 2],
    },
    Hinge {
        a: usize,
        b: usize,
        anchor: V3,
        axis: V3,
        limits: [f32; 2],
    },
}

impl Joint {
    pub fn bodies(&self) -> (usize, usize, V3) {
        match *self {
            Joint::Swing { a, b, anchor, .. } | Joint::Hinge { a, b, anchor, .. } => (a, b, anchor),
        }
    }
}

pub struct Wheel {
    pub position: V3, // suspension attachment in chassis space
    pub radius: f32,
    pub width: f32,
    pub rest_length: f32,
    pub travel: f32,
    pub steer: bool,
    pub drive: bool,
}

pub struct Vehicle {
    pub body: usize,
    pub wheels: Vec<Wheel>,
    pub throttle: f32,
}

pub struct Scene {
    pub name: &'static str,
    pub dt: f32,
    pub steps: u32,
    pub sample_every: u32,
    pub shapes: Vec<Shape>,
    pub bodies: Vec<Body>,
    pub mesh_vertices: Vec<V3>,
    pub mesh_triangles: Vec<[u32; 3]>,
    pub joints: Vec<Joint>,
    pub vehicle: Option<Vehicle>,
    /// Whether final drift from the start pose is meaningful (resting stacks).
    pub resting: bool,
    /// The game's settings, in scenes from a file: Rapier's length unit in
    /// metres, and the sleep speed and seconds of every body, without which
    /// none sleeps.
    pub unit: f32,
    pub sleep: Option<[f32; 2]>,
    /// Blows during the run, in order of their steps.
    pub blows: Vec<Blow>,
}

/// Before step `step`, everything within `radius` of `at` is thrown away from
/// it at `speed`.
pub struct Blow {
    pub step: u32,
    pub at: V3,
    pub radius: f32,
    pub speed: f32,
}

impl Blow {
    /// What a body at `position` gains from the blow.
    pub fn gain(&self, position: V3) -> Option<V3> {
        let away = sub(position, self.at);
        let far = away.iter().map(|a| a * a).sum::<f32>().sqrt();
        (far <= self.radius && far > 0.0).then(|| away.map(|a| a / far * self.speed))
    }
}

pub const FRICTION: f32 = 0.5;
pub const GRAVITY: f32 = -9.81;
pub const SCENES: [&str; 6] = ["column", "pyramid", "rain", "hulls", "ragdolls", "vehicle"];

struct Lcg(u64);
impl Lcg {
    fn unit(&mut self) -> f32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 40) as f32 / (1u32 << 24) as f32
    }
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }
}

/// Step times of a run with a blow: settling before it, the two seconds from
/// it, and the last second. Nothing without a blow or with a run cut short.
pub fn phases(blows: &[Blow], times: &[f64]) -> Option<String> {
    let at = blows.first()?.step as usize - 1;
    if times.len() < at + 180 {
        return None;
    }
    let of = |name: &str, part: &[f64]| {
        let mut sorted = part.to_vec();
        sorted.sort_by(f64::total_cmp);
        let mean = sorted.iter().sum::<f64>() / sorted.len() as f64;
        format!(
            "{name}_ms={mean:.2}/{:.2}/{:.2}",
            sorted[sorted.len() * 99 / 100],
            sorted[sorted.len() - 1]
        )
    };
    Some(format!(
        "phases mean/p99/worst {} {} {}",
        of("settle", &times[..at]),
        of("blow", &times[at..at + 120]),
        of("rest", &times[times.len() - 60..])
    ))
}

impl Scene {
    fn empty(name: &'static str, dt: f32, steps: u32, sample_every: u32) -> Self {
        Self {
            name,
            dt,
            steps,
            sample_every,
            shapes: Vec::new(),
            bodies: Vec::new(),
            mesh_vertices: Vec::new(),
            mesh_triangles: Vec::new(),
            joints: Vec::new(),
            vehicle: None,
            resting: false,
            unit: 1.0,
            sleep: None,
            blows: Vec::new(),
        }
    }

    fn shape(&mut self, shape: Shape) -> usize {
        self.shapes.push(shape);
        self.shapes.len() - 1
    }

    fn body(&mut self, shape: usize, mass: f32, position: V3, rotation: Q4) -> usize {
        self.bodies.push(Body {
            shape,
            mass,
            position,
            rotation,
            velocity: [0.0; 3],
            spin: [0.0; 3],
        });
        self.bodies.len() - 1
    }

    fn floor(&mut self, half: f32) {
        let s = self.shape(Shape::Box([half, 0.5, half]));
        self.body(s, 0.0, [0.0, -0.5, 0.0], [0.0, 0.0, 0.0, 1.0]);
    }

    fn terrain(&mut self, half: f32, cells: u32, height: impl Fn(f32, f32) -> f32) {
        let step = 2.0 * half / cells as f32;
        for iz in 0..=cells {
            for ix in 0..=cells {
                let x = -half + ix as f32 * step;
                let z = -half + iz as f32 * step;
                self.mesh_vertices.push([x, height(x, z), z]);
            }
        }
        for iz in 0..cells {
            for ix in 0..cells {
                let i = iz * (cells + 1) + ix;
                let j = i + cells + 1;
                self.mesh_triangles.push([i, j, i + 1]);
                self.mesh_triangles.push([i + 1, j, j + 1]);
            }
        }
    }

    pub fn build(name: &str) -> Option<Scene> {
        let upright = [0.0, 0.0, 0.0, 1.0];
        let mut rng = Lcg(0x5eed_1234);
        Some(match name {
            // rigid-body's acceptance scene: one column of 1000 boxes.
            "column" => {
                let mut s = Scene::empty("column", 1.0 / 120.0, 7200, 60);
                s.resting = true;
                s.floor(100.0);
                let cube = s.shape(Shape::Box([0.5; 3]));
                for i in 0..1000 {
                    s.body(cube, 1.0, [0.0, 0.5 + i as f32, 0.0], upright);
                }
                s
            }
            // 1015 boxes in one connected island, the usual stack test.
            "pyramid" => {
                let mut s = Scene::empty("pyramid", 1.0 / 60.0, 3600, 30);
                s.resting = true;
                s.floor(100.0);
                let cube = s.shape(Shape::Box([0.5; 3]));
                let base = 14;
                for layer in 0..base {
                    let side = base - layer;
                    let start = -0.505 * (side - 1) as f32;
                    for x in 0..side {
                        for z in 0..side {
                            let p = [
                                start + 1.01 * x as f32,
                                0.5 + layer as f32,
                                start + 1.01 * z as f32,
                            ];
                            s.body(cube, 1.0, p, upright);
                        }
                    }
                }
                s
            }
            // 10,000 boxes falling into a walled yard.
            "rain" => {
                let mut s = Scene::empty("rain", 1.0 / 60.0, 300, 10);
                s.floor(30.0);
                for (p, h) in [
                    ([9.0, 4.0, 0.0], [0.5, 4.0, 9.5]),
                    ([-9.0, 4.0, 0.0], [0.5, 4.0, 9.5]),
                    ([0.0, 4.0, 9.0], [9.5, 4.0, 0.5]),
                    ([0.0, 4.0, -9.0], [9.5, 4.0, 0.5]),
                ] {
                    let wall = s.shape(Shape::Box(h));
                    s.body(wall, 0.0, p, upright);
                }
                let cube = s.shape(Shape::Box([0.25; 3]));
                for y in 0..25 {
                    for x in 0..20 {
                        for z in 0..20 {
                            let p = [
                                -6.65 + 0.7 * x as f32 + rng.range(-0.08, 0.08),
                                1.0 + 0.7 * y as f32,
                                -6.65 + 0.7 * z as f32 + rng.range(-0.08, 0.08),
                            ];
                            s.body(cube, 1.0, p, upright);
                        }
                    }
                }
                s
            }
            // 1000 mixed convex hulls on a bumpy triangle mesh.
            "hulls" => {
                let mut s = Scene::empty("hulls", 1.0 / 60.0, 600, 10);
                s.terrain(20.0, 80, |x, z| {
                    let r2 = (x * x + z * z) / 289.0;
                    0.6 * (x * 0.6).sin() * (z * 0.54).cos() + 3.0 * r2 * r2 * r2 * r2
                });
                let mut kinds = Vec::new();
                for _ in 0..16 {
                    let radii = [
                        rng.range(0.3, 0.6),
                        rng.range(0.3, 0.6),
                        rng.range(0.3, 0.6),
                    ];
                    let points = (0..12)
                        .map(|_| {
                            let d = norm([
                                rng.range(-1.0, 1.0),
                                rng.range(-1.0, 1.0),
                                rng.range(-1.0, 1.0),
                            ]);
                            [d[0] * radii[0], d[1] * radii[1], d[2] * radii[2]]
                        })
                        .collect();
                    kinds.push(s.shape(Shape::Hull(points)));
                }
                for y in 0..10 {
                    for x in 0..10 {
                        for z in 0..10 {
                            let p = [
                                -5.85 + 1.3 * x as f32,
                                3.0 + 1.3 * y as f32,
                                -5.85 + 1.3 * z as f32,
                            ];
                            let q = axis_angle(
                                [rng.range(-1.0, 1.0), rng.range(-1.0, 1.0), 0.3],
                                rng.range(0.0, 3.1),
                            );
                            s.body(kinds[(x + 3 * y + 7 * z) % 16], 1.0, p, q);
                        }
                    }
                }
                s
            }
            "ragdolls" => {
                let mut s = Scene::empty("ragdolls", 1.0 / 60.0, 300, 5);
                s.floor(40.0);
                for row in 0..10 {
                    for col in 0..10 {
                        let origin = [
                            -9.0 + 2.0 * col as f32,
                            0.3 + 0.4 * ((row * 3 + col) % 5) as f32,
                            -9.0 + 2.0 * row as f32,
                        ];
                        let yaw =
                            axis_angle([0.0, 1.0, 0.0], rng.range(0.0, std::f32::consts::TAU));
                        let lean = axis_angle([1.0, 0.0, 0.0], rng.range(-0.25, 0.25));
                        s.ragdoll(origin, multiply(yaw, lean));
                    }
                }
                s
            }
            "vehicle" => {
                let mut s = Scene::empty("vehicle", 1.0 / 60.0, 600, 10);
                s.terrain(150.0, 200, |x, z| 0.4 * (x * 0.11).sin() * (z * 0.09).sin());
                let chassis = s.shape(Shape::Box([0.9, 0.3, 2.0]));
                let body = s.body(chassis, 1500.0, [0.0, 1.4, -60.0], upright);
                let wheel = |x: f32, z: f32, steer: bool, drive: bool| Wheel {
                    position: [x, -0.2, z],
                    radius: 0.35,
                    width: 0.25,
                    rest_length: 0.4,
                    travel: 0.2,
                    steer,
                    drive,
                };
                s.vehicle = Some(Vehicle {
                    body,
                    wheels: vec![
                        wheel(0.9, 1.4, true, false),
                        wheel(-0.9, 1.4, true, false),
                        wheel(0.9, -1.4, false, true),
                        wheel(-0.9, -1.4, false, true),
                    ],
                    throttle: 0.6,
                });
                s
            }
            _ => return None,
        })
    }

    /// Eleven capsules, ten joints with limits.
    fn ragdoll(&mut self, origin: V3, turn: Q4) {
        let pivot = [0.0, 1.0, 0.0];
        let place = |p: V3| add(origin, add(pivot, rotate(turn, sub(p, pivot))));
        let part = |s: &mut Scene, p: V3, half_height: f32, radius: f32, mass: f32| {
            let shape = s.shape(Shape::Capsule {
                half_height,
                radius,
            });
            s.body(shape, mass, place(p), turn)
        };
        let pelvis = part(self, [0.0, 0.95, 0.0], 0.05, 0.13, 12.0);
        let torso = part(self, [0.0, 1.32, 0.0], 0.10, 0.13, 25.0);
        let head = part(self, [0.0, 1.72, 0.0], 0.04, 0.10, 5.0);
        let mut joint_up = Vec::new();
        joint_up.push((pelvis, torso, [0.0, 1.12, 0.0], [0.0, 1.0, 0.0], 0.4));
        joint_up.push((torso, head, [0.0, 1.57, 0.0], [0.0, 1.0, 0.0], 0.5));
        let mut hinges = Vec::new();
        for side in [-1.0f32, 1.0] {
            let upper_arm = part(self, [side * 0.24, 1.30, 0.0], 0.11, 0.055, 2.5);
            let lower_arm = part(self, [side * 0.24, 0.96, 0.0], 0.11, 0.05, 1.8);
            let thigh = part(self, [side * 0.12, 0.60, 0.0], 0.13, 0.08, 8.0);
            let shin = part(self, [side * 0.12, 0.17, 0.0], 0.13, 0.065, 4.0);
            joint_up.push((
                torso,
                upper_arm,
                [side * 0.21, 1.47, 0.0],
                [0.0, -1.0, 0.0],
                1.2,
            ));
            joint_up.push((
                pelvis,
                thigh,
                [side * 0.12, 0.83, 0.0],
                [0.0, -1.0, 0.0],
                0.8,
            ));
            hinges.push((upper_arm, lower_arm, [side * 0.24, 1.13, 0.0], [-2.4, 0.0]));
            hinges.push((thigh, shin, [side * 0.12, 0.385, 0.0], [0.0, 2.4]));
        }
        for (a, b, anchor, axis, swing) in joint_up {
            self.joints.push(Joint::Swing {
                a,
                b,
                anchor: place(anchor),
                axis: rotate(turn, axis),
                swing,
                twist: [-0.5, 0.5],
            });
        }
        for (a, b, anchor, limits) in hinges {
            self.joints.push(Joint::Hinge {
                a,
                b,
                anchor: place(anchor),
                axis: rotate(turn, [1.0, 0.0, 0.0]),
                limits,
            });
        }
    }

    /// Reads back a scene of boxes and hulls that something else wrote, such as
    /// the blown-apart walls of `destruction-kit`'s `pile_scene` example.
    pub fn read(text: &str) -> Option<Scene> {
        let mut scene = Scene::empty("file", 1.0 / 60.0, 0, 1);
        for line in text.lines() {
            let (kind, rest) = line.split_once(' ')?;
            let n: Vec<f32> = rest
                .split_whitespace()
                .map(|w| w.parse().ok())
                .collect::<Option<_>>()?;
            let three = |i: usize| Some([*n.get(i)?, *n.get(i + 1)?, *n.get(i + 2)?]);
            match kind {
                "run" => {
                    scene.dt = *n.first()?;
                    scene.steps = *n.get(1)? as u32;
                    scene.sample_every = *n.get(2)? as u32;
                }
                "box" => {
                    scene.shape(Shape::Box(three(0)?));
                }
                "hull" => {
                    let points = (0..*n.first()? as usize)
                        .map(|i| three(1 + 3 * i))
                        .collect::<Option<_>>()?;
                    scene.shape(Shape::Hull(points));
                }
                "capsule" => {
                    let (half_height, radius) = (*n.first()?, *n.get(1)?);
                    scene.shape(Shape::Capsule {
                        half_height,
                        radius,
                    });
                }
                "v" => scene.mesh_vertices.push(three(0)?),
                "t" => scene
                    .mesh_triangles
                    .push(three(0)?.map(|corner| corner as u32)),
                "swing" | "hinge" => {
                    let (a, b) = (*n.first()? as usize, *n.get(1)? as usize);
                    let (anchor, axis) = (three(2)?, three(5)?);
                    scene.joints.push(if kind == "swing" {
                        let (swing, twist) = (*n.get(8)?, [*n.get(9)?, *n.get(10)?]);
                        Joint::Swing {
                            a,
                            b,
                            anchor,
                            axis,
                            swing,
                            twist,
                        }
                    } else {
                        let limits = [*n.get(8)?, *n.get(9)?];
                        Joint::Hinge {
                            a,
                            b,
                            anchor,
                            axis,
                            limits,
                        }
                    });
                }
                "body" => {
                    let turn = [*n.get(5)?, *n.get(6)?, *n.get(7)?, *n.get(8)?];
                    scene.body(*n.first()? as usize, *n.get(1)?, three(2)?, turn);
                }
                "unit" => scene.unit = *n.first()?,
                "sleep" => scene.sleep = Some([*n.first()?, *n.get(1)?]),
                "blow" => scene.blows.push(Blow {
                    step: *n.first()? as u32,
                    at: three(1)?,
                    radius: *n.get(4)?,
                    speed: *n.get(5)?,
                }),
                "vel" => {
                    let body = scene.bodies.get_mut(*n.first()? as usize)?;
                    body.velocity = three(1)?;
                    body.spin = three(4)?;
                }
                _ => return None,
            }
        }
        Some(scene)
    }

    pub fn write(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "run {} {} {}", self.dt, self.steps, self.sample_every);
        if self.unit != 1.0 {
            let _ = writeln!(out, "unit {}", self.unit);
        }
        if let Some([speed, after]) = self.sleep {
            let _ = writeln!(out, "sleep {speed} {after}");
        }
        for b in &self.blows {
            let (p, at) = (b.at, b.step);
            let _ = writeln!(
                out,
                "blow {at} {} {} {} {} {}",
                p[0], p[1], p[2], b.radius, b.speed
            );
        }
        for shape in &self.shapes {
            match shape {
                Shape::Box(h) => {
                    let _ = writeln!(out, "box {} {} {}", h[0], h[1], h[2]);
                }
                Shape::Capsule {
                    half_height,
                    radius,
                } => {
                    let _ = writeln!(out, "capsule {half_height} {radius}");
                }
                Shape::Hull(points) => {
                    let _ = write!(out, "hull {}", points.len());
                    for p in points {
                        let _ = write!(out, " {} {} {}", p[0], p[1], p[2]);
                    }
                    out.push('\n');
                }
            }
        }
        for v in &self.mesh_vertices {
            let _ = writeln!(out, "v {} {} {}", v[0], v[1], v[2]);
        }
        for t in &self.mesh_triangles {
            let _ = writeln!(out, "t {} {} {}", t[0], t[1], t[2]);
        }
        for b in &self.bodies {
            let (p, q) = (b.position, b.rotation);
            let _ = writeln!(
                out,
                "body {} {} {} {} {} {} {} {} {}",
                b.shape, b.mass, p[0], p[1], p[2], q[0], q[1], q[2], q[3]
            );
        }
        for (i, b) in self.bodies.iter().enumerate() {
            let (v, w) = (b.velocity, b.spin);
            if v != [0.0; 3] || w != [0.0; 3] {
                let _ = writeln!(
                    out,
                    "vel {i} {} {} {} {} {} {}",
                    v[0], v[1], v[2], w[0], w[1], w[2]
                );
            }
        }
        for joint in &self.joints {
            match *joint {
                Joint::Swing {
                    a,
                    b,
                    anchor: p,
                    axis: x,
                    swing,
                    twist,
                } => {
                    let _ = writeln!(
                        out,
                        "swing {a} {b} {} {} {} {} {} {} {swing} {} {}",
                        p[0], p[1], p[2], x[0], x[1], x[2], twist[0], twist[1]
                    );
                }
                Joint::Hinge {
                    a,
                    b,
                    anchor: p,
                    axis: x,
                    limits,
                } => {
                    let _ = writeln!(
                        out,
                        "hinge {a} {b} {} {} {} {} {} {} {} {}",
                        p[0], p[1], p[2], x[0], x[1], x[2], limits[0], limits[1]
                    );
                }
            }
        }
        if let Some(car) = &self.vehicle {
            let _ = writeln!(out, "vehicle {} {}", car.body, car.throttle);
            for w in &car.wheels {
                let _ = writeln!(
                    out,
                    "wheel {} {} {} {} {} {} {} {} {}",
                    w.position[0],
                    w.position[1],
                    w.position[2],
                    w.radius,
                    w.width,
                    w.rest_length,
                    w.travel,
                    u8::from(w.steer),
                    u8::from(w.drive)
                );
            }
        }
        out
    }
}

pub fn multiply(a: Q4, b: Q4) -> Q4 {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// Face normals and edge directions of a convex point set, by brute force.
struct Convex {
    points: Vec<V3>,
    faces: Vec<V3>,
    edges: Vec<V3>,
    radius: f32,
}

fn push_unique(list: &mut Vec<V3>, v: V3) {
    if !list.iter().any(|u| dot(*u, v).abs() > 0.9999) {
        list.push(v);
    }
}

fn convex_of(shape: &Shape) -> Option<Convex> {
    let points = match shape {
        Shape::Box(h) => (0..8)
            .map(|i| {
                [
                    if i & 1 == 0 { -h[0] } else { h[0] },
                    if i & 2 == 0 { -h[1] } else { h[1] },
                    if i & 4 == 0 { -h[2] } else { h[2] },
                ]
            })
            .collect::<Vec<_>>(),
        Shape::Hull(points) => points.clone(),
        Shape::Capsule { .. } => return None,
    };
    let (mut faces, mut edges) = (Vec::new(), Vec::new());
    if matches!(shape, Shape::Box(_)) {
        faces = vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        edges = faces.clone();
    } else {
        for i in 0..points.len() {
            for j in i + 1..points.len() {
                for k in j + 1..points.len() {
                    let n = cross(sub(points[j], points[i]), sub(points[k], points[i]));
                    if len(n) < 1e-7 {
                        continue;
                    }
                    let n = norm(n);
                    let (mut above, mut below) = (false, false);
                    for p in &points {
                        let d = dot(n, sub(*p, points[i]));
                        above |= d > 1e-5;
                        below |= d < -1e-5;
                    }
                    if above && below {
                        continue;
                    }
                    push_unique(&mut faces, n);
                    for (a, b) in [(i, j), (j, k), (i, k)] {
                        push_unique(&mut edges, norm(sub(points[b], points[a])));
                    }
                }
            }
        }
    }
    let radius = points.iter().map(|p| len(*p)).fold(0.0, f32::max);
    Some(Convex {
        points,
        faces,
        edges,
        radius,
    })
}

struct Placed {
    points: Vec<V3>,
    faces: Vec<V3>,
    edges: Vec<V3>,
    min: V3,
    max: V3,
}

fn place(c: &Convex, p: V3, q: Q4) -> Placed {
    let points: Vec<V3> = c.points.iter().map(|v| add(p, rotate(q, *v))).collect();
    let mut min = points[0];
    let mut max = points[0];
    for v in &points {
        for k in 0..3 {
            min[k] = min[k].min(v[k]);
            max[k] = max[k].max(v[k]);
        }
    }
    Placed {
        faces: c.faces.iter().map(|v| rotate(q, *v)).collect(),
        edges: c.edges.iter().map(|v| rotate(q, *v)).collect(),
        points,
        min,
        max,
    }
}

/// Separating-axis overlap depth of two convex solids, 0 when apart.
fn overlap(a: &Placed, b: &Placed) -> f32 {
    for k in 0..3 {
        if a.min[k] >= b.max[k] || b.min[k] >= a.max[k] {
            return 0.0;
        }
    }
    let span = |pts: &[V3], n: V3| {
        pts.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| {
            let d = dot(*p, n);
            (lo.min(d), hi.max(d))
        })
    };
    let mut best = f32::MAX;
    let mut test = |n: V3| {
        let (a0, a1) = span(&a.points, n);
        let (b0, b1) = span(&b.points, n);
        best = best.min((a1 - b0).min(b1 - a0));
        best > 0.0
    };
    for n in a.faces.iter().chain(&b.faces) {
        if !test(*n) {
            return 0.0;
        }
    }
    for e in &a.edges {
        for f in &b.edges {
            let n = cross(*e, *f);
            if len(n) > 1e-3 && !test(norm(n)) {
                return 0.0;
            }
        }
    }
    best
}

/// Distance between two segments.
fn segment_distance(p1: V3, q1: V3, p2: V3, q2: V3) -> f32 {
    let d1 = sub(q1, p1);
    let d2 = sub(q2, p2);
    let r = sub(p1, p2);
    let (a, e, f) = (dot(d1, d1), dot(d2, d2), dot(d2, r));
    let c = dot(d1, r);
    let b = dot(d1, d2);
    let denom = a * e - b * b;
    let mut s = if denom > 1e-12 {
        ((b * f - c * e) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mut t = (b * s + f) / e;
    if t < 0.0 {
        t = 0.0;
        s = (-c / a).clamp(0.0, 1.0);
    } else if t > 1.0 {
        t = 1.0;
        s = ((b - c) / a).clamp(0.0, 1.0);
    }
    len(sub(add(p1, scale(d1, s)), add(p2, scale(d2, t))))
}

#[derive(Default, Debug)]
pub struct Quality {
    /// Deepest overlap of two bodies, or of a body below the mesh, in metres.
    pub penetration: f32,
    /// Largest overlap over the last sample alone.
    pub final_penetration: f32,
    /// Largest gap that opened at a joint anchor.
    pub joint_error: f32,
    /// Largest distance of a resting body from where it started, at the end.
    pub drift: f32,
    /// Bodies that ended below y = -1.
    pub escaped: usize,
}

pub struct Analyzer<'a> {
    scene: &'a Scene,
    convex: Vec<Option<Convex>>,
    anchors: Vec<(V3, V3)>,
    jointed: std::collections::HashSet<(usize, usize)>,
    pub quality: Quality,
}

impl<'a> Analyzer<'a> {
    pub fn new(scene: &'a Scene) -> Self {
        let anchors = scene
            .joints
            .iter()
            .map(|j| {
                let (a, b, anchor) = j.bodies();
                let local = |i: usize| {
                    let body = &scene.bodies[i];
                    rotate(conj(body.rotation), sub(anchor, body.position))
                };
                (local(a), local(b))
            })
            .collect();
        let jointed = scene
            .joints
            .iter()
            .map(|j| {
                let (a, b, _) = j.bodies();
                (a.min(b), a.max(b))
            })
            .collect();
        Self {
            convex: scene.shapes.iter().map(convex_of).collect(),
            scene,
            anchors,
            jointed,
            quality: Quality::default(),
        }
    }

    /// Height of the terrain grid under (x, z) and the slope's normal y.
    fn ground(&self, x: f32, z: f32) -> Option<(f32, f32)> {
        let v = &self.scene.mesh_vertices;
        let side = (v.len() as f32).sqrt().round() as usize;
        let half = -v[0][0];
        let step = 2.0 * half / (side - 1) as f32;
        let (fx, fz) = ((x + half) / step, (z + half) / step);
        if fx < 0.0 || fz < 0.0 || fx >= (side - 1) as f32 || fz >= (side - 1) as f32 {
            return None;
        }
        let cell = fz as usize * (side - 1) + fx as usize;
        let upper = (fx.fract() + fz.fract()) > 1.0;
        let tri = self.scene.mesh_triangles[cell * 2 + usize::from(upper)];
        let [a, b, c] = tri.map(|i| v[i as usize]);
        let n = norm(cross(sub(b, a), sub(c, a)));
        Some((
            a[1] - (n[0] * (x - a[0]) + n[2] * (z - a[2])) / n[1],
            n[1].abs(),
        ))
    }

    pub fn sample(&mut self, poses: &[(V3, Q4)]) {
        let scene = self.scene;
        let mut worst = 0.0f32;
        for (joint, (la, lb)) in scene.joints.iter().zip(&self.anchors) {
            let (a, b, _) = joint.bodies();
            let pa = add(poses[a].0, rotate(poses[a].1, *la));
            let pb = add(poses[b].0, rotate(poses[b].1, *lb));
            self.quality.joint_error = self.quality.joint_error.max(len(sub(pa, pb)));
        }

        // Broad phase: hash every dynamic body into cells.
        let mut placed: Vec<Option<Placed>> = Vec::with_capacity(poses.len());
        let mut segments: Vec<Option<(V3, V3, f32)>> = Vec::with_capacity(poses.len());
        let mut cells: HashMap<[i32; 3], Vec<u32>> = HashMap::new();
        let mut statics = Vec::new();
        const CELL: f32 = 1.25;
        for (i, body) in scene.bodies.iter().enumerate() {
            let (p, q) = poses[i];
            let mut solid = None;
            let mut segment = None;
            let radius;
            match &scene.shapes[body.shape] {
                Shape::Capsule {
                    half_height,
                    radius: r,
                } => {
                    let axis = rotate(q, [0.0, *half_height, 0.0]);
                    segment = Some((sub(p, axis), add(p, axis), *r));
                    radius = half_height + r;
                }
                _ => {
                    let c = self.convex[body.shape].as_ref().expect("convex shape");
                    radius = c.radius;
                    solid = Some(place(c, p, q));
                }
            }
            placed.push(solid);
            segments.push(segment);
            if body.mass == 0.0 {
                statics.push(i);
                continue;
            }
            let lo = [0, 1, 2].map(|k| ((p[k] - radius) / CELL).floor() as i32);
            let hi = [0, 1, 2].map(|k| ((p[k] + radius) / CELL).floor() as i32);
            for x in lo[0]..=hi[0] {
                for y in lo[1]..=hi[1] {
                    for z in lo[2]..=hi[2] {
                        cells.entry([x, y, z]).or_default().push(i as u32);
                    }
                }
            }
        }

        let mut seen = std::collections::HashSet::new();
        for list in cells.values() {
            for (n, &i) in list.iter().enumerate() {
                for &j in &list[n + 1..] {
                    let (i, j) = (i.min(j) as usize, i.max(j) as usize);
                    if !seen.insert((i, j)) || self.jointed.contains(&(i, j)) {
                        continue;
                    }
                    if let (Some(a), Some(b)) = (&placed[i], &placed[j]) {
                        worst = worst.max(overlap(a, b));
                    } else if let (Some(a), Some(b)) = (segments[i], segments[j]) {
                        worst = worst.max(a.2 + b.2 - segment_distance(a.0, a.1, b.0, b.1));
                    }
                }
            }
        }

        for (i, body) in scene.bodies.iter().enumerate() {
            if body.mass == 0.0 {
                continue;
            }
            if let Some(a) = &placed[i] {
                for &s in &statics {
                    if let Some(b) = &placed[s] {
                        worst = worst.max(overlap(a, b));
                    }
                }
                if !scene.mesh_vertices.is_empty() {
                    for v in &a.points {
                        if let Some((h, ny)) = self.ground(v[0], v[2]) {
                            worst = worst.max((h - v[1]) * ny);
                        }
                    }
                }
            }
            // Ragdoll floors are flat with their top at y = 0.
            if let Some((a, b, r)) = segments[i] {
                worst = worst.max(r - a[1].min(b[1]));
            }
        }
        self.quality.penetration = self.quality.penetration.max(worst);
        self.quality.final_penetration = worst;
    }

    pub fn finish(mut self, poses: &[(V3, Q4)]) -> Quality {
        for (body, (p, _)) in self.scene.bodies.iter().zip(poses) {
            if body.mass == 0.0 {
                continue;
            }
            if self.scene.resting {
                self.quality.drift = self.quality.drift.max(len(sub(*p, body.position)));
            }
            if p[1] < -1.0 {
                self.quality.escaped += 1;
            }
        }
        self.quality
    }
}
