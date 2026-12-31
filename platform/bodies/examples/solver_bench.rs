//! How long each part of the solver takes, on scenes of boxes.
//!
//!   solver_bench <file.scene | name>[,…] <threads>[,…] [steps to skip] [times to measure]
//!
//! It takes the very same step again and again, so that whatever else the computer does can only make
//! some of them slower, and prints the middle and the best time of each part in milliseconds.

#[path = "../../game-physics/bench/scene.rs"]
#[allow(dead_code)]
mod scene;

use std::sync::Arc;

use bodies::body::Kind;
use bodies::collider::Material;
use bodies::hull::Hull;
use bodies::math::{Pose, Quat, Vec3};
use bodies::shape::Shape;
use bodies::world::{Config, NewBody, NewCollider, Weight, World};
use scene::{FRICTION, GRAVITY, Scene};
use threads::Pool;

type Any<T> = Result<T, Box<dyn std::error::Error>>;

fn build(scene: &Scene) -> Any<World> {
    let mut world = World::new(Config {
        gravity: Vec3::new(0.0, GRAVITY, 0.0),
        // Only until it is measured.
        pool: Pool::new(6),
        sleep: false,
        times: true,
        ..Config::default()
    })?;
    let material = Material {
        friction: FRICTION,
        ..Material::default()
    };
    let mut shapes = Vec::new();
    for shape in &scene.shapes {
        shapes.push(match shape {
            scene::Shape::Box(half) => Shape::Hull(Arc::new(Hull::cube(Vec3::from_array(*half))?)),
            scene::Shape::Hull(points) => {
                let points: Vec<Vec3> = points.iter().map(|&p| Vec3::from_array(p)).collect();
                Shape::Hull(Arc::new(Hull::of(&points)?))
            }
            scene::Shape::Capsule { .. } => return Err("only boxes and hulls".into()),
        });
    }
    for body in &scene.bodies {
        let id = world.add_body(&NewBody {
            kind: if body.mass == 0.0 {
                Kind::Static
            } else {
                Kind::Dynamic
            },
            pose: Pose::new(
                Vec3::from_array(body.position),
                Quat::from_xyzw(body.rotation),
            ),
            velocity: Vec3::from_array(body.velocity),
            spin: Vec3::from_array(body.spin),
            ..NewBody::default()
        })?;
        let collider = NewCollider {
            weight: Weight::Mass(body.mass),
            material,
            ..NewCollider::new(shapes[body.shape].clone())
        };
        world.add_collider(id, &collider)?;
    }
    Ok(world)
}

fn main() -> Any<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(scenes), Some(threads)) = (args.first(), args.get(1)) else {
        return Err("usage: solver_bench <scene,…> <threads,…> [skip] [measure]".into());
    };
    let number = |i: usize, or: usize| args.get(i).map_or(Ok(or), |a| a.parse());
    let (skip, measure) = (number(2, 300)?, number(3, 60)?.max(1));
    for name in scenes.split(',') {
        let scene = if name.ends_with(".scene") {
            Scene::read(&std::fs::read_to_string(name)?).ok_or("not a scene")?
        } else {
            Scene::build(name).ok_or("no such scene")?
        };
        let mut settled = build(&scene)?;
        for _ in 0..skip {
            settled.step(scene.dt)?;
        }
        let short = name.rsplit('/').next().unwrap_or(name);
        println!("{short} pairs that touch: {}", settled.touching().count());
        for threads in threads.split(',') {
            settled.set_pool(match threads.parse()? {
                0 | 1 => Pool::one(),
                many => Pool::new(many),
            });
            let mut parts: Vec<(&str, Vec<f32>)> = vec![("solve", Vec::new())];
            parts.extend(
                settled
                    .solver_times()
                    .all()
                    .map(|(name, _)| (name, Vec::new())),
            );
            for _ in 0..measure {
                // A copy asks for its memory in its first step, so the second one counts.
                let mut world = settled.clone();
                world.step(scene.dt)?;
                world.step(scene.dt)?;
                let all = world.solver_times().all().map(|(_, ms)| ms);
                let times = std::iter::once(world.times().solve).chain(all);
                parts.iter_mut().zip(times).for_each(|(p, ms)| p.1.push(ms));
            }
            parts.iter_mut().for_each(|p| p.1.sort_by(f32::total_cmp));
            for (which, at) in [("middle", measure / 2), ("best", 0)] {
                let line: Vec<String> = (parts.iter())
                    .map(|(name, times)| format!("{name} {:.3}", times[at]))
                    .collect();
                println!("{short} threads {threads} {which}: {}", line.join(" "));
            }
        }
    }
    Ok(())
}
