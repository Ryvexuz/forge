//! Our own engine on the scenes that Rapier, Jolt and Box3D are measured with. The scenes and the
//! judge are those of `game-physics`, see its bench/README.md.
//!
//!   parity_bodies <scene> <threads> <substeps> <poses-file>

#[path = "../../game-physics/bench/scene.rs"]
#[allow(dead_code)]
mod scene;

use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use bodies::body::{BodyId, Kind};
use bodies::collider::Material;
use bodies::hull::Hull;
use bodies::joint::{Hinge, JointKind, SwingTwist};
use bodies::math::{Pose, Quat, Vec3};
use bodies::shape::{Capsule, Shape};
use bodies::surface::Mesh;
use bodies::world::{Config, NewBody, NewCollider, NewJoint, Weight, World};
use scene::{FRICTION, GRAVITY, Joint, Q4, Scene, V3};
use threads::Pool;

type Any<T> = Result<T, Box<dyn std::error::Error>>;

fn v(p: V3) -> Vec3 {
    Vec3::from_array(p)
}

struct Sim {
    world: World,
    ids: Vec<BodyId>,
}

fn build(scene: &Scene, threads: usize, substeps: u32) -> Any<Sim> {
    let mut world = World::new(Config {
        gravity: Vec3::new(0.0, GRAVITY, 0.0),
        pool: if threads > 1 {
            Pool::new(threads)
        } else {
            Pool::one()
        },
        substeps,
        sleep: scene.sleep.is_some(),
        ..Config::default()
    })?;
    let mut shapes = Vec::new();
    for shape in &scene.shapes {
        shapes.push(match shape {
            scene::Shape::Box(half) => Shape::Hull(Arc::new(Hull::cube(v(*half))?)),
            scene::Shape::Capsule {
                half_height,
                radius,
            } => Shape::Capsule(Capsule {
                a: Vec3::Y * -*half_height,
                b: Vec3::Y * *half_height,
                radius: *radius,
            }),
            scene::Shape::Hull(points) => {
                let points: Vec<Vec3> = points.iter().copied().map(v).collect();
                Shape::Hull(Arc::new(Hull::of(&points)?))
            }
        });
    }
    let material = Material {
        friction: FRICTION,
        ..Material::default()
    };
    let [sleep_speed, sleep_after] = scene.sleep.unwrap_or([0.05, 0.5]);
    let mut ids = Vec::new();
    for body in &scene.bodies {
        let id = world.add_body(&NewBody {
            kind: if body.mass == 0.0 {
                Kind::Static
            } else {
                Kind::Dynamic
            },
            pose: Pose::new(v(body.position), Quat::from_xyzw(body.rotation)),
            velocity: v(body.velocity),
            spin: v(body.spin),
            // Rapier sleeps below twice its sleep speed, and the others do so here too.
            sleep_speed: 2.0 * sleep_speed,
            sleep_after,
            ..NewBody::default()
        })?;
        world.add_collider(
            id,
            &NewCollider {
                weight: Weight::Mass(body.mass),
                material,
                ..NewCollider::new(shapes[body.shape].clone())
            },
        )?;
        ids.push(id);
    }
    if !scene.mesh_vertices.is_empty() {
        let vertices: Vec<Vec3> = scene.mesh_vertices.iter().copied().map(v).collect();
        let ground = Shape::Mesh {
            mesh: Arc::new(Mesh::new(&vertices, &scene.mesh_triangles)?),
            scale: Vec3::ONE,
        };
        let id = world.add_body(&NewBody::default())?;
        let ground = NewCollider {
            material,
            ..NewCollider::new(ground)
        };
        world.add_collider(id, &ground)?;
    }
    for joint in &scene.joints {
        let (a, b, anchor) = joint.bodies();
        let (axis, kind) = match *joint {
            Joint::Swing {
                axis, swing, twist, ..
            } => (
                axis,
                JointKind::SwingTwist(SwingTwist::circular(swing, twist)),
            ),
            Joint::Hinge { axis, limits, .. } => {
                let mut hinge = Hinge::new();
                hinge.limits = Some(limits);
                (axis, JointKind::Hinge(hinge))
            }
        };
        // One frame in the world, seen from each body, so that both agree on where zero is.
        let frame = Pose::new(v(anchor), from_x_to(v(axis)));
        let within = |i: usize| {
            let body = &scene.bodies[i];
            Pose::new(v(body.position), Quat::from_xyzw(body.rotation)).seen(&frame)
        };
        let frames = [within(a), within(b)];
        world.add_joint(&NewJoint::new(Some(ids[a]), ids[b], frames, kind))?;
    }
    Ok(Sim { world, ids })
}

/// The shortest turn that takes `x` to a unit vector.
fn from_x_to(to: Vec3) -> Quat {
    let axis = Vec3::X.cross(to);
    let w = 1.0 + to.x;
    if w < 1e-6 {
        return Quat::new(0.0, 0.0, 1.0, 0.0);
    }
    Quat::new(w, axis.x, axis.y, axis.z).normalize()
}

impl Sim {
    fn poses(&self) -> Vec<(V3, Q4)> {
        let bodies = self.ids.iter().filter_map(|&id| self.world.body(id));
        let poses = bodies.map(|body| (body.pose.at.to_array(), body.pose.turn.to_xyzw()));
        poses.collect()
    }

    fn blow(&mut self, blow: &scene::Blow) -> Any<()> {
        for &id in &self.ids {
            let Some(body) = self.world.body(id) else {
                continue;
            };
            if let Some(gain) = blow.gain(body.pose.at.to_array())
                && body.kind == Kind::Dynamic
            {
                let (velocity, spin) = (body.velocity + v(gain), body.spin);
                self.world.set_velocity(id, velocity, spin)?;
            }
        }
        Ok(())
    }
}

fn write_poses(out: &mut impl Write, poses: &[(V3, Q4)]) -> Any<()> {
    for (p, q) in poses {
        for f in p.iter().chain(q) {
            out.write_all(&f.to_le_bytes())?;
        }
    }
    Ok(())
}

/// Megabytes from /proc/self/status, 0 where it does not exist.
fn memory(field: &str) -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let line = status.lines().find(|l| l.starts_with(field));
    let kb = line.and_then(|l| l.split_whitespace().nth(1)?.parse::<f64>().ok());
    kb.unwrap_or(0.0) / 1024.0
}

fn main() -> Any<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [name, threads, substeps, poses_file] = args.as_slice() else {
        return Err("usage: parity_bodies <scene> <threads> <substeps> <poses-file>".into());
    };
    let threads: usize = threads.parse()?;
    let scene = if name.ends_with(".scene") {
        Scene::read(&std::fs::read_to_string(name)?).ok_or("not a scene")?
    } else {
        Scene::build(name).ok_or("no such scene")?
    };
    let before = memory("VmRSS:");
    let mut sim = build(&scene, threads, substeps.parse()?)?;
    let mut out = std::io::BufWriter::new(std::fs::File::create(poses_file)?);
    write_poses(&mut out, &sim.poses())?;

    let mut times = Vec::with_capacity(scene.steps as usize);
    let mut parts = [0.0f64; 8];
    let mut awake_at_blow = 0;
    let budget = Instant::now();
    for step in 1..=scene.steps {
        for blow in scene.blows.iter().filter(|b| b.step == step) {
            awake_at_blow = sim.world.awake().count();
            sim.blow(blow)?;
        }
        let start = Instant::now();
        sim.world.step(scene.dt)?;
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        for (sum, (_, ms)) in parts.iter_mut().zip(sim.world.times().all()) {
            *sum += f64::from(ms);
        }
        if step % scene.sample_every == 0 {
            write_poses(&mut out, &sim.poses())?;
        }
        // A run that is cut short says so in its output.
        if budget.elapsed().as_secs() >= 50 {
            break;
        }
    }
    out.flush()?;
    let peak = memory("VmHWM:");

    if let Some(line) = scene::phases(&scene.blows, &times) {
        let awake = sim.world.awake().count();
        println!("{line} awake_at_blow={awake_at_blow} awake_at_end={awake}");
    }
    let done = times.len();
    let names = sim.world.times().all().map(|(name, _)| name);
    let parts: Vec<String> = (names.iter().zip(parts))
        .map(|(name, sum)| format!("{name}={:.3}", sum / done as f64))
        .collect();
    println!("parts of the mean step in ms: {}", parts.join(" "));
    times.sort_by(f64::total_cmp);
    println!(
        "engine=ours scene={} threads={threads} substeps={substeps} steps={done}/{} median_ms={:.3} p99_ms={:.3} worst_ms={:.3} mean_ms={:.3} mem_mb={:.1}",
        scene.name,
        scene.steps,
        times[done / 2],
        times[(done * 99 / 100).min(done - 1)],
        times[done - 1],
        times.iter().sum::<f64>() / done as f64,
        (peak - before).max(0.0),
    );
    Ok(())
}
