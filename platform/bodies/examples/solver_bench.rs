//! How long each part of the solver takes, on scenes of boxes.
//!
//!   solver_bench <file.scene | name>[,…] <threads>[,…] [steps to skip] [steps to measure]
//!
//! It prints the mean of the measured steps in milliseconds, and the middle one for the whole.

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

fn build(scene: &Scene, threads: usize) -> Any<World> {
    let mut world = World::new(Config {
        gravity: Vec3::new(0.0, GRAVITY, 0.0),
        pool: if threads > 1 {
            Pool::new(threads)
        } else {
            Pool::one()
        },
        sleep: false,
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
    let (skip, measure) = (number(2, 300)?, number(3, 120)?.max(1));
    for name in scenes.split(',') {
        let scene = if name.ends_with(".scene") {
            Scene::read(&std::fs::read_to_string(name)?).ok_or("not a scene")?
        } else {
            Scene::build(name).ok_or("no such scene")?
        };
        for threads in threads.split(',') {
            let mut world = build(&scene, threads.parse()?)?;
            for _ in 0..skip {
                world.step(scene.dt)?;
            }
            let (mut whole, mut parts) = (Vec::new(), [0.0; 8]);
            for _ in 0..measure {
                world.step(scene.dt)?;
                whole.push(world.times().solve);
                for (sum, (_, ms)) in parts.iter_mut().zip(world.solver_times().all()) {
                    *sum += ms;
                }
            }
            let names = world.solver_times().all().map(|(name, _)| name);
            whole.sort_by(f32::total_cmp);
            let mut line = format!(
                "{} threads {threads}: solve {:.3} (middle {:.3}, best {:.3})",
                name.rsplit('/').next().unwrap_or(name),
                whole.iter().sum::<f32>() / measure as f32,
                whole[measure / 2],
                whole[0],
            );
            for (name, sum) in names.iter().zip(parts) {
                line += &format!(" {name} {:.3}", sum / measure as f32);
            }
            println!("{line}");
        }
    }
    Ok(())
}
