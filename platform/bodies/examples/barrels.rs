//! 2,000 barrels and 2,000 mixed hulls fall into a yard until all of them rest.
//!
//!   barrels <threads> <scene-file> <poses-file> [hulls]
//!
//! The scene file is for the other engines and for the judge of `game-physics`:
//! `parity_bench judge <scene-file> <poses-file>`. It has hulls with 24 sides for barrels, which lie
//! inside the round ones; with `hulls` we take those too.

#[path = "../tests/common/bench.rs"]
mod bench;

use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use bench::Any;
use bench::scene::{Body, Q4, Scene, Shape, V3};
use bodies::math::Pose;
use bodies::round::Round;
use bodies::shape;
use bodies::world::{Config, NewCollider, Weight};
use threads::Pool;

const LOOSE: usize = 4000;
const SIDES: usize = 24;
/// Half of the inside of the yard, and how high its walls are.
const YARD: (f32, f32) = (8.5, 10.0);
/// Half a minute.
const MOST_STEPS: u32 = 1800;

struct Dice(u64);

impl Dice {
    fn range(&mut self, low: f32, high: f32) -> f32 {
        self.0 = (self.0)
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        low + (high - low) * ((self.0 >> 40) as f32 / (1 << 24) as f32)
    }

    fn way(&mut self) -> V3 {
        loop {
            let v = [0; 3].map(|_| self.range(-1.0, 1.0));
            let length = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            if length > 0.1 && length < 1.0 {
                return v.map(|x| x / length);
            }
        }
    }
}

/// Radius and half height of the barrels by shape, and the scene.
fn yard() -> Any<(Vec<Option<[f32; 2]>>, Scene)> {
    let mut scene = Scene::build("rain").ok_or("no such scene")?;
    (scene.shapes, scene.bodies) = (Vec::new(), Vec::new());
    (scene.name, scene.steps, scene.sample_every) = ("barrels", MOST_STEPS, 30);
    scene.sleep = Some([0.05, 0.5]);
    let mut barrels = Vec::new();
    let put = |scene: &mut Scene, shape: usize, mass: f32, position: V3, rotation: Q4| {
        scene.bodies.push(Body {
            shape,
            mass,
            position,
            rotation,
            velocity: [0.0; 3],
            spin: [0.0; 3],
        });
    };
    let (half, high) = YARD;
    let upright = [0.0, 0.0, 0.0, 1.0];
    let mut walls = vec![([0.0, -0.5, 0.0], [20.0, 0.5, 20.0])];
    for side in [-half - 0.5, half + 0.5] {
        walls.push(([side, 0.5 * high, 0.0], [0.5, 0.5 * high, half + 1.0]));
        walls.push(([0.0, 0.5 * high, side], [half + 1.0, 0.5 * high, 0.5]));
    }
    for (at, half) in walls {
        scene.shapes.push(Shape::Box(half));
        barrels.push(None);
        put(&mut scene, barrels.len() - 1, 0.0, at, upright);
    }
    let mut dice = Dice(7);
    let first = scene.shapes.len();
    for kind in 0..32 {
        let points = if kind % 2 == 0 {
            let (r, h) = (dice.range(0.2, 0.35), dice.range(0.25, 0.5));
            barrels.push(Some([r, h]));
            let corner = |i: usize| {
                let angle = (i / 2) as f32 * std::f32::consts::TAU / SIDES as f32;
                let up = if i.is_multiple_of(2) { -h } else { h };
                [r * angle.cos(), up, r * angle.sin()]
            };
            (0..2 * SIDES).map(corner).collect()
        } else {
            barrels.push(None);
            let size = [0; 3].map(|_| dice.range(0.25, 0.5));
            let point = |dice: &mut Dice| {
                let way = dice.way();
                [0, 1, 2].map(|i| way[i] * size[i])
            };
            (0..8 + kind / 2).map(|_| point(&mut dice)).collect()
        };
        scene.shapes.push(Shape::Hull(points));
    }
    for i in 0..LOOSE {
        let (x, z, y) = (i % 14, i / 14 % 14, i / 196);
        let at = [
            1.15 * (x as f32 - 6.5) + dice.range(-0.05, 0.05),
            1.0 + 1.2 * y as f32,
            1.15 * (z as f32 - 6.5) + dice.range(-0.05, 0.05),
        ];
        let (way, half) = (dice.way(), dice.range(0.0, std::f32::consts::PI));
        let (sin, cos) = half.sin_cos();
        let turn = [way[0] * sin, way[1] * sin, way[2] * sin, cos];
        put(&mut scene, first + i % 32, 100.0, at, turn);
    }
    Ok((barrels, scene))
}

fn main() -> Any<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [threads, scene_file, poses_file, rest @ ..] = args.as_slice() else {
        return Err("usage: barrels <threads> <scene-file> <poses-file> [hulls]".into());
    };
    let round = rest.is_empty();
    let (barrels, scene) = yard()?;
    std::fs::write(scene_file, scene.write())?;
    let config = Config {
        pool: Pool::new(threads.parse()?),
        times: true,
        ..Config::default()
    };
    let (mut world, ids) = bench::build(&scene, config)?;
    let mut shapes = Vec::new();
    for barrel in &barrels {
        shapes.push(match barrel {
            Some([radius, half]) if round => {
                let round = Round::cylinder(*radius, *half, Pose::IDENTITY)?;
                Some(shape::Shape::Round(Arc::new(round)))
            }
            _ => None,
        });
    }
    for (&id, body) in ids.iter().zip(&scene.bodies) {
        let Some(shape) = &shapes[body.shape] else {
            continue;
        };
        let old = world.colliders_of(id).next().ok_or("no collider")?;
        let mut new = NewCollider::new(shape.clone());
        new.material = world.collider(old).ok_or("no collider")?.material;
        new.weight = Weight::Mass(body.mass);
        world.remove_collider(old)?;
        world.add_collider(id, &new)?;
    }

    let mut out = std::io::BufWriter::new(std::fs::File::create(poses_file)?);
    let mut write = |world: &bodies::world::World| -> Any<()> {
        for body in ids.iter().filter_map(|&id| world.body(id)) {
            let (at, turn) = (body.pose.at.to_array(), body.pose.turn.to_xyzw());
            for number in at.iter().chain(&turn) {
                out.write_all(&number.to_le_bytes())?;
            }
        }
        Ok(())
    };
    write(&world)?;
    let (mut times, mut parts) = (Vec::new(), [0f64; 8]);
    for step in 1..=scene.steps {
        let start = Instant::now();
        world.step(scene.dt)?;
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        for (sum, (_, ms)) in parts.iter_mut().zip(world.times().all()) {
            *sum += f64::from(ms);
        }
        if step % scene.sample_every == 0 {
            write(&world)?;
        }
        if world.awake().next().is_none() {
            break;
        }
    }
    world.check();

    let steps = times.len();
    let outside = |at: bodies::math::Vec3| {
        let wide = at.x.abs().max(at.z.abs());
        wide > YARD.0 || at.y < 0.0
    };
    let loose = ids.iter().zip(&scene.bodies).filter(|(_, b)| b.mass > 0.0);
    let escaped = loose.filter(|(id, _)| world.body(**id).is_none_or(|b| outside(b.centre)));
    println!(
        "round={round} threads={threads} rest_after={:.1}s awake={} escaped={} touching={}",
        steps as f32 * scene.dt,
        world.awake().count(),
        escaped.count(),
        world.touching().count(),
    );
    let names = world.times().all().map(|(name, _)| name);
    let parts = names.iter().zip(parts);
    let parts: Vec<String> = parts
        .map(|(name, sum)| format!("{name}={:.3}", sum / steps as f64))
        .collect();
    println!("parts of the mean step in ms: {}", parts.join(" "));
    let mean = times.iter().sum::<f64>() / steps as f64;
    times.sort_by(f64::total_cmp);
    println!(
        "ms: mean {mean:.2} median {:.2} p99 {:.2} worst {:.2}",
        times[steps / 2],
        times[(steps * 99 / 100).min(steps - 1)],
        times[steps - 1]
    );
    Ok(())
}
