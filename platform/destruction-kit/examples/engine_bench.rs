//! Rapier and Jolt under `game-physics`, on the scenes a game has. One process runs one scene on
//! one engine, so that the memory it reports is that engine's:
//!
//!   engine_bench <rapier|jolt> <scene> <threads>
//!
//! Scenes: `walls1`, `walls5`, `walls10` (walls of 1,000 pieces blown into a pile, and a blow into
//! the pile once it lies), `ragdolls`, `cars`, `walkers`, `balls`.
//!
//! It prints the time of every step in milliseconds, a line for each phase, and then what there is
//! to say about where things ended up, with a fingerprint of that: the same scene with the same
//! engine gives the same one, however many threads there are.

#[path = "../tests/common/mod.rs"]
mod common;

use common::v;
use destruction_kit::{
    Anchor, Breakable, Destruction, Fractured, Material, Mesh, Pattern, Settings,
};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_physics::{
    BodySpec, BodyType, CharacterSpec, Config, Engine, Id, Joining, JointSettings, JointSpec,
    RagdollSpec, Shape, VehicleInput, VehicleSpec, WheelSpec, World,
};
use std::sync::Arc;
use std::time::Instant;

const DT: f32 = 1.0 / 60.0;

/// Kilobytes of the process that are in memory.
fn resident() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find_map(|l| l.strip_prefix("VmRSS:"));
    line.and_then(|l| l.split_whitespace().next()?.parse().ok())
        .unwrap_or(0)
}

struct Bench {
    world: World,
    /// Memory before there was a world, and the most since.
    before: u64,
    most: u64,
    steps: usize,
}

impl Bench {
    fn new(engine: Engine, threads: usize) -> Self {
        let before = resident();
        let world = World::new(Config {
            engine,
            threads,
            ..Config::default()
        })
        .expect("world");
        Self {
            world,
            before,
            most: before,
            steps: 0,
        }
    }

    fn step(&mut self) -> f64 {
        let start = Instant::now();
        self.world.step(DT).expect("step");
        let took = start.elapsed().as_secs_f64() * 1e3;
        self.steps += 1;
        if self.steps.is_multiple_of(10) {
            self.most = self.most.max(resident());
        }
        took
    }

    fn done(&self) {
        let most = self.most.max(resident());
        println!("memory_mb {:.1}", (most - self.before) as f64 / 1024.0);
    }
}

/// FNV-1a over where the bodies are and how they move, to the last bit.
fn fingerprint(world: &World, ids: &[Id]) {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for body in ids.iter().filter_map(|&id| world.body(id)) {
        let place = body.transform.translation.to_array();
        let turn = body.transform.rotation.to_xyzw();
        let speed = body.velocity.to_array();
        for number in place.into_iter().chain(turn).chain(speed) {
            for byte in number.to_bits().to_le_bytes() {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    println!("state_hash {hash:016x}");
}

fn phase(name: &str, times: &[f64]) {
    let times: Vec<String> = times.iter().map(|t| format!("{t:.3}")).collect();
    println!("phase {name} {}", times.join(" "));
}

fn floor(world: &mut World, id: Id, half: f32) {
    let ground = BodySpec::new(
        Shape::Box(v(2.0 * half, 1.0, 2.0 * half)),
        BodyType::Static,
        v(0.0, -0.5, 0.0),
    );
    world.add(id, &ground).expect("floor");
}

/// Flat ground of triangles a metre wide, as models and roads are.
fn triangles(world: &mut World, id: Id, half: i32) {
    let across = 2 * half + 1;
    let vertices = (0..across * across)
        .map(|i| v((i % across - half) as f32, 0.0, (i / across - half) as f32))
        .collect();
    let indices = (0..2 * half)
        .flat_map(|z| {
            (0..2 * half).flat_map(move |x| {
                let at = (z * across + x) as u32;
                let below = at + across as u32;
                [[at, below, at + 1], [at + 1, below, below + 1]]
            })
        })
        .collect();
    let mesh = Shape::TriMesh { vertices, indices };
    let ground = BodySpec::new(mesh, BodyType::Static, Vec3::ZERO);
    world.add(id, &ground).expect("mesh");
}

fn walls(engine: Engine, threads: usize, walls: u32) {
    let settings = Settings {
        levels: vec![Pattern::Voronoi {
            pieces: 1000,
            seed: 1,
        }],
        ..Settings::default()
    };
    let shape = Fractured::new(&Mesh::cuboid(v(4.0, 2.0, 0.4)), &settings).expect("fracture");
    let asset = Arc::new(Breakable::new(shape, Material::default(), &Anchor::None));
    let mut bench = Bench::new(engine, threads);
    floor(&mut bench.world, 1, 100.0);
    let mut breaking = Destruction::new(1000);
    breaking.limits.max_loose = usize::MAX;
    breaking.limits.lifetime = f32::INFINITY;
    breaking.limits.distance = f32::INFINITY;
    breaking.limits.small_lifetime = f32::INFINITY;
    let at = |i: u32| v((i % 5) as f32 * 5.0 - 10.0, 1.0, (i / 5) as f32 * 3.0);
    for i in 0..walls {
        breaking
            .add(
                &mut bench.world,
                i.into(),
                asset.clone(),
                at(i),
                Quat::IDENTITY,
            )
            .expect("wall");
    }
    bench.step();
    breaking.update(&mut bench.world, DT).expect("update");
    for i in 0..walls {
        breaking.blast(at(i), 4.0, 1.0e9, 3.0);
    }
    breaking.update(&mut bench.world, DT).expect("update");

    let mut run = |bench: &mut Bench, steps: usize, whole: &mut Vec<f64>| {
        let times: Vec<f64> = (0..steps)
            .map(|_| {
                let step = bench.step();
                let start = Instant::now();
                breaking.update(&mut bench.world, DT).expect("update");
                whole.push(step + start.elapsed().as_secs_f64() * 1e3);
                step
            })
            .collect();
        let bodies: Vec<Id> = breaking.clusters(&bench.world).map(|c| c.body).collect();
        (times, bodies)
    };
    let mut whole = Vec::new();
    let (falls, _) = run(&mut bench, 300, &mut whole);
    let (lies, _) = run(&mut bench, 240, &mut whole);
    let (rest, bodies) = run(&mut bench, 60, &mut whole);
    let count = |world: &World, bodies: &[Id], test: fn(Vec3, bool) -> bool| {
        let states = bodies.iter().filter_map(|&id| world.body(id));
        states
            .filter(|b| test(b.transform.translation, b.sleeping))
            .count()
    };
    let asleep = count(&bench.world, &bodies, |_, asleep| asleep);
    let lost = count(&bench.world, &bodies, |at, _| at.y < -0.5);
    println!("bodies {}", bodies.len());
    println!("asleep_before_blow {asleep}");
    println!("lost_before_blow {lost}");
    phase("falls", &falls);
    phase("lies", &lies);
    phase("rest", &rest);

    // A blow into the middle of the pile.
    whole.clear();
    let start = Instant::now();
    breaking.blast(v(0.0, 0.3, 1.5), 4.0, 1.0e6, 6.0);
    breaking.update(&mut bench.world, DT).expect("update");
    println!("blast_ms {:.3}", start.elapsed().as_secs_f64() * 1e3);
    let mut run = |bench: &mut Bench, steps: usize, whole: &mut Vec<f64>| {
        (0..steps)
            .map(|_| {
                let step = bench.step();
                let start = Instant::now();
                breaking.update(&mut bench.world, DT).expect("update");
                whole.push(step + start.elapsed().as_secs_f64() * 1e3);
                step
            })
            .collect::<Vec<f64>>()
    };
    let after = run(&mut bench, 120, &mut whole);
    phase("after_blow", &after);
    phase("after_blow_with_breaking", &whole);
    let later = run(&mut bench, 480, &mut Vec::new());
    phase("later", &later);
    let bodies: Vec<Id> = breaking.clusters(&bench.world).map(|c| c.body).collect();
    let asleep = count(&bench.world, &bodies, |_, asleep| asleep);
    let lost = count(&bench.world, &bodies, |at, _| at.y < -0.5);
    println!("asleep_at_end {asleep}");
    println!("lost_at_end {lost}");
    fingerprint(&bench.world, &bodies);
    bench.done();
}

/// A figure of eleven capsules and ten joints with limits.
fn ragdoll(first: Id, at: Vec3) -> RagdollSpec {
    let bone = |n: Id, radius: f32, height: f32, mass: f32, x: f32, y: f32, flat: bool| {
        let mut spec = BodySpec::new(
            Shape::Capsule { radius, height },
            BodyType::Dynamic { mass },
            v(at.x + x, at.y + y, at.z),
        );
        if flat {
            let (s, c) = (std::f32::consts::FRAC_PI_4).sin_cos();
            spec.transform.rotation = Quat::from_xyzw([0.0, 0.0, s, c]);
        }
        (first + n, spec)
    };
    let bones = vec![
        bone(0, 0.11, 0.30, 12.0, 0.0, 0.0, true),
        bone(1, 0.13, 0.40, 18.0, 0.0, 0.30, false),
        bone(2, 0.11, 0.24, 5.0, 0.0, 0.64, false),
        bone(3, 0.05, 0.30, 2.5, -0.33, 0.42, true),
        bone(4, 0.045, 0.30, 1.8, -0.64, 0.42, true),
        bone(5, 0.05, 0.30, 2.5, 0.33, 0.42, true),
        bone(6, 0.045, 0.30, 1.8, 0.64, 0.42, true),
        bone(7, 0.07, 0.42, 7.0, -0.11, -0.30, false),
        bone(8, 0.06, 0.42, 4.0, -0.11, -0.72, false),
        bone(9, 0.07, 0.42, 7.0, 0.11, -0.30, false),
        bone(10, 0.06, 0.42, 4.0, 0.11, -0.72, false),
    ];
    let joint = |a: Id, b: Id, spec: JointSpec| Joining {
        a: Some(first + a),
        b: first + b,
        spec,
        settings: JointSettings::default(),
        rest: None,
    };
    let place = |x: f32, y: f32| v(at.x + x, at.y + y, at.z);
    let limb = |x: f32, y: f32, axis: Vec3, swing: f32| JointSpec::SwingTwist {
        anchor: place(x, y),
        axis,
        swing,
        twist: [-0.5, 0.5],
    };
    let hinge = |x: f32, y: f32, axis: Vec3, limits: [f32; 2]| JointSpec::Hinge {
        anchor: place(x, y),
        axis,
        limits: Some(limits),
    };
    let (up, down) = (v(0.0, 1.0, 0.0), v(0.0, -1.0, 0.0));
    let (left, right) = (v(-1.0, 0.0, 0.0), v(1.0, 0.0, 0.0));
    RagdollSpec {
        bones,
        joints: vec![
            joint(0, 1, limb(0.0, 0.12, up, 0.5)),
            joint(1, 2, limb(0.0, 0.52, up, 0.6)),
            joint(1, 3, limb(-0.17, 0.42, left, 1.4)),
            joint(3, 4, hinge(-0.485, 0.42, up, [0.0, 2.3])),
            joint(1, 5, limb(0.17, 0.42, right, 1.4)),
            joint(5, 6, hinge(0.485, 0.42, up, [-2.3, 0.0])),
            joint(0, 7, limb(-0.11, -0.07, down, 1.0)),
            joint(7, 8, hinge(-0.11, -0.51, right, [0.0, 2.3])),
            joint(0, 9, limb(0.11, -0.07, down, 1.0)),
            joint(9, 10, hinge(0.11, -0.51, right, [0.0, 2.3])),
        ],
        through: vec![(first + 7, first + 9)],
    }
}

fn ragdolls(engine: Engine, threads: usize) {
    let mut bench = Bench::new(engine, threads);
    floor(&mut bench.world, 1, 50.0);
    let mut ids = Vec::new();
    for n in 0..64_u32 {
        let (x, z, y) = (n % 4, (n / 4) % 4, n / 16);
        let at = v(
            x as f32 * 1.1 - 1.65 + y as f32 * 0.13,
            1.2 + y as f32 * 1.9,
            z as f32 * 0.6 - 0.9 + y as f32 * 0.07,
        );
        let first = 100 + u64::from(n) * 11;
        bench
            .world
            .add_ragdoll(&ragdoll(first, at))
            .expect("ragdoll");
        ids.extend(first..first + 11);
    }
    let falls: Vec<f64> = (0..300).map(|_| bench.step()).collect();
    let lies: Vec<f64> = (0..600).map(|_| bench.step()).collect();
    phase("falls", &falls);
    phase("lies", &lies);
    report(&bench.world, &ids);
    bench.done();
}

/// How many sleep, went through the floor, and how fast the fastest is.
fn report(world: &World, ids: &[Id]) {
    let states: Vec<_> = ids.iter().filter_map(|&id| world.body(id)).collect();
    println!("bodies {}", states.len());
    let asleep = states.iter().filter(|b| b.sleeping).count();
    println!("asleep_at_end {asleep}");
    let lost = states.iter().filter(|b| b.transform.translation.y < -0.5);
    println!("lost_at_end {}", lost.count());
    let fastest = states
        .iter()
        .map(|b| b.velocity.length())
        .fold(0.0, f32::max);
    println!("fastest_at_end {fastest:.3}");
    fingerprint(world, ids);
}

fn car(world: &mut World, id: Id, at: Vec3) {
    let weight = BodyType::Dynamic { mass: 1200.0 };
    let chassis = BodySpec::new(Shape::Box(v(1.8, 0.6, 4.0)), weight, at);
    world.add(id, &chassis).expect("chassis");
    let wheel = |x: f32, z: f32, steered, driven| WheelSpec {
        attach: v(x, -0.1, z),
        radius: 0.35,
        rest_length: 0.3,
        travel: 0.2,
        stiffness: 60.0,
        damping: 10.0,
        steered,
        driven,
        braked: true,
    };
    let spec = VehicleSpec {
        wheels: vec![
            wheel(0.85, 1.35, true, false),
            wheel(-0.85, 1.35, true, false),
            wheel(0.85, -1.35, false, true),
            wheel(-0.85, -1.35, false, true),
        ],
        drive_force: 6000.0,
        top_speed: 40.0,
        brake_force: 9000.0,
        max_steer: 0.3,
        grip: 1.2,
        drag: 1.0,
        down_force: 0.0,
        stabilizer: 0.5,
        lock: 0.0,
        roll: 0.3,
        gears: 0,
        backwards: false,
    };
    world.add_vehicle(id, &spec).expect("vehicle");
}

fn cars(engine: Engine, threads: usize) {
    let mut bench = Bench::new(engine, threads);
    triangles(&mut bench.world, 1, 150);
    let ids: Vec<Id> = (10..30).collect();
    for (n, &id) in ids.iter().enumerate() {
        let at = v(
            (n % 5) as f32 * 7.0 - 14.0,
            0.9,
            (n / 5) as f32 * 9.0 - 14.0,
        );
        car(&mut bench.world, id, at);
    }
    let times: Vec<f64> = (0..900)
        .map(|step| {
            for (n, &id) in ids.iter().enumerate() {
                let turn = if (step / 180 + n) % 2 == 0 { 0.6 } else { -0.6 };
                let input = VehicleInput {
                    throttle: 0.5,
                    steer: turn,
                    ..VehicleInput::default()
                };
                bench.world.drive(id, input).expect("drive");
            }
            bench.step()
        })
        .collect();
    phase("drive", &times);
    report(&bench.world, &ids);
    bench.done();
}

fn walkers(engine: Engine, threads: usize) {
    let mut bench = Bench::new(engine, threads);
    floor(&mut bench.world, 1, 50.0);
    // Ledges to step onto, slopes to walk up and crates to push.
    let mut id = 2;
    for x in -3_i32..=3 {
        for z in -3_i32..=3 {
            let at = v(x as f32 * 6.0, 0.0, z as f32 * 6.0);
            let (shape, y, tilt, kind) = match (x + 2 * z).rem_euclid(3) {
                0 => (Shape::Box(v(2.0, 0.4, 2.0)), 0.0, 0.0, BodyType::Static),
                1 => (Shape::Box(v(3.0, 0.5, 2.0)), 0.0, 0.3, BodyType::Static),
                _ => (
                    Shape::Box(v(0.5, 0.5, 0.5)),
                    0.25,
                    0.0,
                    BodyType::Dynamic { mass: 20.0 },
                ),
            };
            let mut spec = BodySpec::new(shape, kind, v(at.x + 3.0, y, at.z + 3.0));
            let (s, c) = (tilt / 2.0_f32).sin_cos();
            spec.transform.rotation = Quat::from_xyzw([0.0, 0.0, s, c]);
            bench.world.add(id, &spec).expect("thing");
            id += 1;
        }
    }
    let ids: Vec<Id> = (1000..1200).collect();
    for (n, &id) in ids.iter().enumerate() {
        let at = v(
            (n % 20) as f32 * 1.5 - 14.0,
            1.5,
            (n / 20) as f32 * 1.5 - 7.0,
        );
        bench
            .world
            .add_character(id, &CharacterSpec::default(), at)
            .expect("walker");
    }
    let times: Vec<f64> = (0..900)
        .map(|step| {
            if step % 30 == 0 {
                for (n, &id) in ids.iter().enumerate() {
                    let way = (n * 37 + step / 90 * 101) % 360;
                    let (s, c) = (way as f32).to_radians().sin_cos();
                    bench
                        .world
                        .walk(id, v(2.5 * c, 0.0, 2.5 * s))
                        .expect("walk");
                }
            }
            bench.step()
        })
        .collect();
    phase("walk", &times);
    report(&bench.world, &ids);
    bench.done();
}

/// Balls rolling over flat ground of triangles: how high the edges between them throw them.
fn balls(engine: Engine, threads: usize) {
    let mut bench = Bench::new(engine, threads);
    triangles(&mut bench.world, 1, 60);
    let ids: Vec<Id> = (10..110).collect();
    let radius = 0.25;
    for (n, &id) in ids.iter().enumerate() {
        let at = v(
            (n % 10) as f32 * 1.3 - 40.0,
            radius,
            (n / 10) as f32 * 1.3 - 7.0,
        );
        let weight = BodyType::Dynamic { mass: 2.0 };
        let mut ball = BodySpec::new(Shape::Sphere { radius }, weight, at);
        ball.velocity = v(8.0, 0.0, 1.0);
        ball.can_sleep = false;
        bench.world.add(id, &ball).expect("ball");
    }
    let mut highest = 0.0_f32;
    let mut lowest = radius;
    let times: Vec<f64> = (0..600)
        .map(|_| {
            let took = bench.step();
            for &id in &ids {
                let at = bench.world.body(id).expect("ball").transform.translation;
                highest = highest.max(at.y - radius);
                lowest = lowest.min(at.y);
            }
            took
        })
        .collect();
    phase("roll", &times);
    println!("bounce_mm {:.2}", highest * 1000.0);
    println!("sink_mm {:.2}", (radius - lowest) * 1000.0);
    report(&bench.world, &ids);
    bench.done();
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [engine, scene, threads] = &args[..] else {
        panic!("engine_bench <rapier|jolt> <scene> <threads>");
    };
    let engine = match engine.as_str() {
        "rapier" => Engine::Rapier,
        "jolt" => Engine::Jolt,
        other => panic!("no engine {other}"),
    };
    let threads = threads.parse().expect("threads");
    match scene.as_str() {
        "walls1" => walls(engine, threads, 1),
        "walls5" => walls(engine, threads, 5),
        "walls10" => walls(engine, threads, 10),
        "ragdolls" => ragdolls(engine, threads),
        "cars" => cars(engine, threads),
        "walkers" => walkers(engine, threads),
        "balls" => balls(engine, threads),
        other => panic!("no scene {other}"),
    }
}
