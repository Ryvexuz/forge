//! Rapier half of the Rapier / Jolt comparison. See bench/README.md.
//!
//!   parity_bench dump <dir>
//!   parity_bench run <scene> <threads> <solver-iterations> <poses-file>
//!   parity_bench judge <scene> <poses-file>

#[path = "../bench/scene.rs"]
mod scene;

use std::io::{Read, Write};
use std::time::Instant;

use rapier3d::control::{DynamicRayCastVehicleController, WheelTuning};
use rapier3d::prelude::*;
use scene::{Analyzer, FRICTION, GRAVITY, Joint, Q4, Scene, Shape, V3};

fn v(p: V3) -> Vector {
    Vector::new(p[0], p[1], p[2])
}

fn rot(q: Q4) -> Rotation {
    Rotation::from_xyzw(q[0], q[1], q[2], q[3]).normalize()
}

struct Sim {
    world: PhysicsWorld,
    handles: Vec<RigidBodyHandle>,
    car: Option<DynamicRayCastVehicleController>,
}

fn build(scene: &Scene, iterations: usize) -> Sim {
    let mut world = PhysicsWorld::new();
    world.gravity = Vector::new(0.0, GRAVITY, 0.0);
    world.integration_parameters.dt = scene.dt;
    // As game-physics does: only the padding changes with the unit.
    let lengths = &mut world.integration_parameters;
    lengths.length_unit = scene.unit;
    for length in [
        &mut lengths.normalized_allowed_linear_error,
        &mut lengths.normalized_max_corrective_velocity,
        &mut lengths.normalized_prediction_distance,
        &mut lengths.normalized_max_linear_velocity,
        &mut lengths.normalized_contact_recycle_distance,
    ] {
        *length /= scene.unit;
    }
    // 0 keeps Rapier's defaults. Anything else is what rigid-body's Rapier backend sets:
    // that many solver iterations and Coulomb friction.
    if iterations != 0 {
        world.integration_parameters.num_solver_iterations = iterations;
        world.integration_parameters.friction_model = FrictionModel::Coulomb;
    }
    let mut handles = Vec::with_capacity(scene.bodies.len());
    for b in &scene.bodies {
        let pose = Pose::from_parts(v(b.position), rot(b.rotation));
        let body = if b.mass == 0.0 {
            RigidBodyBuilder::fixed()
        } else {
            RigidBodyBuilder::dynamic().can_sleep(scene.sleep.is_some())
        };
        let collider = match &scene.shapes[b.shape] {
            Shape::Box(h) => ColliderBuilder::cuboid(h[0], h[1], h[2]),
            Shape::Capsule {
                half_height,
                radius,
            } => ColliderBuilder::capsule_y(*half_height, *radius),
            Shape::Hull(points) => {
                let points: Vec<Vector> = points.iter().map(|p| v(*p)).collect();
                ColliderBuilder::convex_hull(&points).expect("hull")
            }
        }
        .friction(FRICTION)
        .restitution(0.0);
        let collider = if b.mass == 0.0 {
            collider
        } else {
            collider.mass(b.mass)
        };
        let body = body.pose(pose).linvel(v(b.velocity)).angvel(v(b.spin));
        let handle = world.insert(body, collider).0;
        if let Some([speed, after]) = scene.sleep
            && b.mass > 0.0
        {
            let activation = world.bodies[handle].activation_mut();
            activation.normalized_linear_threshold = speed / scene.unit;
            activation.time_until_sleep = after;
        }
        handles.push(handle);
    }
    if !scene.mesh_vertices.is_empty() {
        let vertices = scene.mesh_vertices.iter().map(|p| v(*p)).collect();
        let collider = ColliderBuilder::trimesh_with_flags(
            vertices,
            scene.mesh_triangles.clone(),
            TriMeshFlags::FIX_INTERNAL_EDGES,
        )
        .expect("mesh")
        .friction(FRICTION);
        world.insert(RigidBodyBuilder::fixed(), collider);
    }
    for joint in &scene.joints {
        let (a, b, anchor) = joint.bodies();
        let local = |i: usize| {
            let body = &scene.bodies[i];
            v(scene::rotate(
                scene::conj(body.rotation),
                scene::sub(anchor, body.position),
            ))
        };
        let (axis, mask) = match joint {
            Joint::Swing { axis, .. } => (*axis, JointAxesMask::LOCKED_SPHERICAL_AXES),
            Joint::Hinge { axis, .. } => (*axis, JointAxesMask::LOCKED_REVOLUTE_AXES),
        };
        // One joint frame in world space, expressed in each body, so both
        // bodies agree on the zero angle.
        let frame = Rotation::from_rotation_arc(Vector::X, v(axis));
        let in_body = |i: usize| rot(scene.bodies[i].rotation).inverse() * frame;
        let mut data = GenericJointBuilder::new(mask)
            .local_frame1(Pose::from_parts(local(a), in_body(a)))
            .local_frame2(Pose::from_parts(local(b), in_body(b)))
            .contacts_enabled(false);
        match *joint {
            Joint::Swing { swing, twist, .. } => {
                data = data
                    .limits(JointAxis::AngX, twist)
                    .limits(JointAxis::AngY, [-swing, swing])
                    .limits(JointAxis::AngZ, [-swing, swing]);
            }
            Joint::Hinge { limits, .. } => data = data.limits(JointAxis::AngX, limits),
        }
        world
            .impulse_joints
            .insert(handles[a], handles[b], data.build(), true);
    }
    let car = scene.vehicle.as_ref().map(|spec| {
        let mut car = DynamicRayCastVehicleController::new(handles[spec.body]);
        car.index_forward_axis = 2;
        let tuning = WheelTuning {
            suspension_stiffness: 30.0,
            suspension_compression: 3.0,
            suspension_damping: 4.0,
            max_suspension_travel: spec.wheels[0].travel,
            friction_slip: 1.5,
            side_friction_stiffness: 1.0,
            max_suspension_force: 30_000.0,
        };
        for w in &spec.wheels {
            car.add_wheel(
                v(w.position),
                -Vector::Y,
                -Vector::X,
                w.rest_length,
                w.radius,
                &tuning,
            );
        }
        for (wheel, w) in car.wheels_mut().iter_mut().zip(&spec.wheels) {
            if w.drive {
                wheel.engine_force = spec.throttle * 3000.0;
            }
        }
        car
    });
    Sim {
        world,
        handles,
        car,
    }
}

impl Sim {
    fn step(&mut self) {
        if let Some(car) = &mut self.car {
            let dt = self.world.integration_parameters.dt;
            let chassis = car.chassis;
            let queries = self.world.broad_phase.as_query_pipeline_mut(
                self.world.narrow_phase.query_dispatcher(),
                &mut self.world.bodies,
                &mut self.world.colliders,
                QueryFilter::default().exclude_rigid_body(chassis),
            );
            car.update_vehicle(dt, queries);
        }
        self.world.step();
    }

    fn blow(&mut self, blow: &scene::Blow) {
        for &handle in &self.handles {
            let body = &mut self.world.bodies[handle];
            let p = body.translation();
            if let Some(gain) = blow.gain([p.x, p.y, p.z])
                && body.is_dynamic()
            {
                let linvel = body.linvel() + v(gain);
                body.set_linvel(linvel, true);
            }
        }
    }

    fn awake(&self) -> usize {
        self.handles
            .iter()
            .map(|&h| &self.world.bodies[h])
            .filter(|b| b.is_dynamic() && !b.is_sleeping())
            .count()
    }

    fn poses(&self) -> Vec<(V3, Q4)> {
        self.handles
            .iter()
            .map(|&h| {
                let body = &self.world.bodies[h];
                let (p, q) = (body.translation(), *body.rotation());
                ([p.x, p.y, p.z], [q.x, q.y, q.z, q.w])
            })
            .collect()
    }
}

fn write_poses(out: &mut impl Write, poses: &[(V3, Q4)]) {
    for (p, q) in poses {
        for f in p.iter().chain(q) {
            out.write_all(&f.to_le_bytes()).expect("write poses");
        }
    }
}

fn judge(scene: &Scene, path: &str) -> scene::Quality {
    let mut file = std::io::BufReader::new(std::fs::File::open(path).expect("open poses"));
    let mut frame = vec![0u8; scene.bodies.len() * 28];
    let mut analyzer = Analyzer::new(scene);
    let mut last = Vec::new();
    while file.read_exact(&mut frame).is_ok() {
        let f = |i: usize| f32::from_le_bytes(frame[4 * i..4 * i + 4].try_into().unwrap());
        last = (0..scene.bodies.len())
            .map(|b| {
                let i = 7 * b;
                (
                    [f(i), f(i + 1), f(i + 2)],
                    [f(i + 3), f(i + 4), f(i + 5), f(i + 6)],
                )
            })
            .collect();
        analyzer.sample(&last);
    }
    analyzer.finish(&last)
}

/// Kilobytes from /proc/self/status, 0 where it does not exist.
fn memory_kb(field: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with(field))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|n| n.parse().ok())
        })
        .unwrap_or(0)
}

fn report(quality: &scene::Quality) -> String {
    format!(
        "pen_max_m={:.4} pen_end_m={:.4} joint_err_m={:.4} drift_m={:.4} escaped={}",
        quality.penetration,
        quality.final_penetration,
        quality.joint_error,
        quality.drift,
        quality.escaped
    )
}

/// A scene by name, or from a file that ends in `.scene`.
fn load(name: &str) -> Scene {
    if name.ends_with(".scene") {
        let text = std::fs::read_to_string(name).expect("read scene");
        Scene::read(&text).expect("a scene of boxes and hulls")
    } else {
        Scene::build(name).expect("unknown scene")
    }
}

fn run(name: &str, threads: usize, iterations: usize, poses_path: &str) {
    let scene = load(name);
    let before = memory_kb("VmRSS:");
    let mut sim = build(&scene, iterations);
    #[cfg(feature = "parallel")]
    if threads > 1 {
        sim.world
            .configure_thread_pool(threads)
            .expect("thread pool");
    } else {
        sim.world.configure_thread_pool(1).expect("thread pool");
    }
    #[cfg(not(feature = "parallel"))]
    assert_eq!(threads, 1, "built without the parallel feature");

    let mut out = std::io::BufWriter::new(std::fs::File::create(poses_path).expect("create poses"));
    let mut times = Vec::with_capacity(scene.steps as usize);
    write_poses(&mut out, &sim.poses());
    let budget = Instant::now();
    let mut awake_at_blow = 0;
    for step in 1..=scene.steps {
        for blow in scene.blows.iter().filter(|b| b.step == step) {
            awake_at_blow = sim.awake();
            sim.blow(blow);
        }
        let start = Instant::now();
        sim.step();
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        if step % scene.sample_every == 0 {
            write_poses(&mut out, &sim.poses());
        }
        // A run that is cut short says so in its output.
        if budget.elapsed().as_secs() >= 180 {
            break;
        }
    }
    out.flush().expect("flush poses");
    let peak = memory_kb("VmHWM:");
    if let Some(line) = scene::phases(&scene.blows, &times) {
        println!(
            "{line} awake_at_blow={awake_at_blow} awake_at_end={}",
            sim.awake()
        );
    }
    let done = times.len();
    times.sort_by(f64::total_cmp);
    let mean = times.iter().sum::<f64>() / done as f64;
    let car = sim.car.as_ref().map_or_else(String::new, |car| {
        format!(" car_speed={:.2}", car.current_vehicle_speed)
    });
    println!(
        "engine=rapier scene={} threads={threads} iters={iterations} steps={done}/{} median_ms={:.3} p99_ms={:.3} worst_ms={:.3} mean_ms={mean:.3} mem_mb={:.1} {}{car}",
        scene.name,
        scene.steps,
        times[done / 2],
        times[(done * 99 / 100).min(done - 1)],
        times[done - 1],
        peak.saturating_sub(before) as f64 / 1024.0,
        report(&judge(&scene, poses_path)),
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["dump", dir] => {
            for name in scene::SCENES {
                let text = Scene::build(name).expect("scene").write();
                std::fs::write(format!("{dir}/{name}.scene"), text).expect("write scene");
            }
        }
        ["run", name, threads, iterations, poses] => run(
            name,
            threads.parse().expect("threads"),
            iterations.parse().expect("iterations"),
            poses,
        ),
        ["judge", name, poses] => {
            let scene = load(name);
            println!("{}", report(&judge(&scene, poses)));
        }
        _ => {
            eprintln!(
                "usage: parity_bench dump <dir> | run <scene> <threads> <iters> <poses> | judge <scene> <poses>"
            );
            std::process::exit(2);
        }
    }
}
