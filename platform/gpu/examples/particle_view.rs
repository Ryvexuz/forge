//! Smoke, fire, sparks, dust and trails through `gpu::scene`. Usage: `particle_view <directory>`.
//!
//! Writes a picture, then draws 100,000 particles over a third of a 1080p view for two seconds in
//! each of several ways, and a few large ones, and prints what that costs.
use gpu::scene::noise::fbm;
use gpu::scene::{
    Blend, Camera, Detail, Environment, Facing, Frame, Instance, Mesh, Particle, ParticleBatch,
    ParticleLook, Picture, PointLight, RibbonBatch, RibbonPoint, SceneCapture, Surface, World,
};
use mediaio::png::export_rgba_png_bytes;
use std::error::Error;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const SIZE: (u32, u32) = (1920, 1080);
const MANY: u32 = 100_000;

/// Evenly spread numbers from 0 to 1 that are always the same.
fn random(i: u32, k: u32) -> f32 {
    let mut v = i.wrapping_mul(747_796_405).wrapping_add(k * 1_640_531_527);
    v = (v ^ v >> 16).wrapping_mul(2_246_822_519);
    v = (v ^ v >> 13).wrapping_mul(3_266_489_917);
    (v ^ v >> 16) as f32 / u32::MAX as f32
}

/// Four by four pictures of a puff that breaks up.
fn puffs() -> Picture {
    const CELL: u32 = 128;
    let side = CELL * 4;
    let texel = |i: u32| {
        let (x, y) = (i % side, i / side);
        let frame = (y / CELL * 4 + x / CELL) as f32 / 15.0;
        let at = |v: u32| (v % CELL) as f32 / CELL as f32;
        let (u, v) = (at(x), at(y));
        let r = (u * 2.0 - 1.0).hypot(v * 2.0 - 1.0);
        let shape = fbm(u * 0.5 + frame * 0.1, v * 0.5 + 0.3, 5, 5, 17);
        let body = (1.0 - r + 0.55 * shape - 0.45 * frame).clamp(0.0, 1.0);
        let edge = ((1.0 - r) * 5.0).clamp(0.0, 1.0);
        let light = ((0.86 + 0.25 * shape).clamp(0.0, 1.0) * 255.0) as u8;
        let cover = (body * (1.6 - frame) * edge).clamp(0.0, 1.0) * 255.0;
        [light, light, light, cover as u8]
    };
    Picture {
        width: side,
        height: side,
        rgba: (0..side * side).flat_map(texel).collect(),
    }
}

fn middle(samples: &mut [f64]) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples.get(samples.len() / 2).copied().unwrap_or(f64::NAN)
}

fn main() -> Result<(), Box<dyn Error>> {
    let dir = PathBuf::from(std::env::args_os().nth(1).ok_or("a directory is missing")?);
    std::fs::create_dir_all(&dir)?;
    let context = SceneCapture::new()?.renderer().context().clone();
    gpu::require_named_adapter(&context.adapter_info.name)?;
    println!("{}", context.adapter_info.name);
    let mut scene = SceneCapture::with_context(context, Detail::Compact)?;
    let grey = |v: f32| Surface {
        base_color: [v, v * 0.95, v * 0.88],
        roughness: 0.9,
        ..Surface::default()
    };
    scene.load(&World {
        meshes: vec![
            Mesh::cuboid([60.0, 0.5, 60.0]),
            Mesh::cuboid([1.5, 1.0, 1.5]),
        ],
        materials: vec![grey(0.22).into(), grey(0.35).into()],
        instances: vec![
            Instance::at(0, 0, [0.0, -0.5, 0.0]),
            Instance::at(1, 1, [4.0, 1.0, 0.0]),
            Instance::at(1, 1, [-5.5, 1.0, -3.0]),
        ],
        ..World::default()
    })?;
    let picture = Some(scene.renderer_mut().add_picture(&puffs().into())?);
    let mut env = Environment::default();
    env.sun.direction = [-0.6, 0.55, -0.35];
    env.sun.color = [9.0, 7.6, 5.8];
    let camera = Camera::look_at([0.0, 2.6, 11.0], [0.0, 2.4, 0.0], 0.9);

    let smoke: Vec<Particle> = (0..700)
        .map(|i| {
            let age = random(i, 0);
            let spread = 0.25 + 1.6 * age;
            Particle {
                position: [
                    (random(i, 1) - 0.5) * spread + age * 2.2,
                    age * 7.0,
                    (random(i, 2) - 0.5) * spread,
                ],
                size: 0.7 + 2.0 * age,
                angle: random(i, 3) * std::f32::consts::TAU,
                color: [0.55, 0.53, 0.5, 0.35 * (1.0 - age) * (age * 8.0).min(1.0)],
                frame: age * 15.0,
                ..Particle::default()
            }
        })
        .collect();
    let fire: Vec<Particle> = (0..220)
        .map(|i| {
            let age = random(i, 4);
            Particle {
                position: [
                    (random(i, 5) - 0.5) * (0.9 - 0.6 * age),
                    age * 1.6,
                    (random(i, 6) - 0.5) * (0.9 - 0.6 * age),
                ],
                size: 0.75 - 0.35 * age,
                angle: random(i, 7) * std::f32::consts::TAU,
                color: [5.0, 1.5 - age, 0.25, 0.30 * (1.0 - age)],
                frame: age * 12.0,
                ..Particle::default()
            }
        })
        .collect();
    let sparks: Vec<Particle> = (0..160)
        .map(|i| {
            let (age, turn) = (random(i, 8), random(i, 9) * std::f32::consts::TAU);
            let out = 1.0 + 2.5 * random(i, 10);
            let velocity = [turn.cos() * out, 5.0 - 9.8 * age, turn.sin() * out];
            Particle {
                position: [
                    velocity[0] * age,
                    0.4 + 5.0 * age - 4.9 * age * age,
                    velocity[2] * age,
                ],
                size: 0.035,
                velocity,
                color: [14.0, 6.0, 1.2, 1.0 - age],
                ..Particle::default()
            }
        })
        .collect();
    let dust: Vec<Particle> = (0..260)
        .map(|i| Particle {
            position: [
                (random(i, 11) - 0.5) * 26.0,
                0.15 + 0.35 * random(i, 12),
                (random(i, 13) - 0.5) * 16.0,
            ],
            size: 1.5 + 2.0 * random(i, 14),
            angle: random(i, 15) * std::f32::consts::TAU,
            color: [0.6, 0.5, 0.38, 0.13],
            frame: random(i, 16) * 9.0,
            ..Particle::default()
        })
        .collect();
    let trail: Vec<RibbonPoint> = (0..80)
        .map(|i| {
            let t = i as f32 / 79.0;
            RibbonPoint {
                position: [
                    -7.0 + 8.0 * t,
                    3.2 + 1.2 * (t * 9.0).sin(),
                    1.5 * (t * 7.0).cos(),
                ],
                width: 0.05 + 0.3 * t,
                color: [0.3, 2.2, 5.0, t * t],
                along: t,
            }
        })
        .collect();
    let puffy = ParticleLook {
        picture,
        grid: [4, 4],
        lit: 1.0,
        soft: 0.6,
        ..ParticleLook::default()
    };
    let batch = |look, particles, bounds| ParticleBatch {
        look,
        particles,
        bounds,
    };
    let batches = [
        batch(puffy, &smoke[..], ([1.0, 3.5, 0.0], 6.5)),
        batch(
            ParticleLook {
                blend: Blend::Add,
                lit: 0.0,
                soft: 0.3,
                ..puffy
            },
            &fire[..],
            ([0.0, 0.8, 0.2], 1.8),
        ),
        batch(
            ParticleLook {
                blend: Blend::Add,
                facing: Facing::Velocity { stretch: 0.04 },
                ..ParticleLook::default()
            },
            &sparks[..],
            ([0.0, 0.5, 0.3], 5.0),
        ),
        batch(puffy, &dust[..], ([0.0, 0.3, 0.1], 16.0)),
    ];
    let whole = 0..trail.len() as u32;
    let ribbons = [RibbonBatch {
        look: ParticleLook {
            blend: Blend::Add,
            ..ParticleLook::default()
        },
        points: &trail,
        strips: std::slice::from_ref(&whole),
        bounds: ([-3.0, 3.2, 0.0], 6.0),
    }];
    let lamps = [PointLight {
        position: [0.0, 0.9, 0.3],
        color: [30.0, 11.0, 2.5],
        range: 9.0,
        radius: 0.3,
        ..PointLight::default()
    }];
    let mut frame = Frame::new(camera, env);
    frame.particles = &batches;
    frame.ribbons = &ribbons;
    frame.lights = &lamps;
    let image = scene.capture(&frame, SIZE.0, SIZE.1)?;
    std::fs::write(
        dir.join("particles.png"),
        export_rgba_png_bytes(image.width, image.height, &image.rgba)?,
    )?;

    // A cloud over the middle third of the picture.
    let cloud: Vec<Particle> = (0..MANY)
        .map(|i| Particle {
            position: [
                (random(i, 17) - 0.5) * 5.6,
                2.4 + (random(i, 18) - 0.5) * 7.0,
                (random(i, 19) - 0.5) * 5.0,
            ],
            size: 0.09,
            angle: random(i, 20) * std::f32::consts::TAU,
            color: [0.5, 0.5, 0.5, 0.25],
            frame: random(i, 21) * 15.0,
            ..Particle::default()
        })
        .collect();
    // Smoke that fills the same part of the view with few and large puffs.
    let large: Vec<Particle> = cloud[..600]
        .iter()
        .map(|p| Particle { size: 2.5, ..*p })
        .collect();
    // What a layer costs before anything is in it.
    let few = cloud[..100].to_vec();
    let dots = ParticleLook::default();
    let ways = [
        ("nothing", None, &cloud),
        ("a hundred dots", Some(dots), &few),
        ("dots", Some(dots), &cloud),
        (
            "dots that add light",
            Some(ParticleLook {
                blend: Blend::Add,
                ..dots
            }),
            &cloud,
        ),
        (
            "flipbook",
            Some(ParticleLook {
                lit: 0.0,
                soft: 0.0,
                ..puffy
            }),
            &cloud,
        ),
        (
            "flipbook, lit",
            Some(ParticleLook { soft: 0.0, ..puffy }),
            &cloud,
        ),
        (
            "flipbook, soft",
            Some(ParticleLook { lit: 0.0, ..puffy }),
            &cloud,
        ),
        ("flipbook, lit and soft", Some(puffy), &cloud),
        ("large smoke", Some(puffy), &large),
    ];
    let mut bare = 0.0;
    for (name, look, particles) in ways {
        let (mut cpu, mut parts) = (Vec::new(), Vec::new());
        let mut next = Instant::now();
        for step in 0..120 {
            let batches = look.map(|look| batch(look, particles, ([0.0, 2.4, 0.0], 6.0)));
            let mut frame = Frame::new(camera, env);
            frame.particles = batches.as_slice();
            // Two pictures without particles first. Left idle, a graphics card lowers its clock, and
            // the ways could not be compared.
            for _ in 0..2 {
                scene.draw(&Frame::new(camera, env), SIZE.0, SIZE.1)?;
            }
            gpu::wait_idle(&scene.renderer().context().device);
            scene.renderer_mut().take_gpu_times();
            let start = Instant::now();
            scene.draw(&frame, SIZE.0, SIZE.1)?;
            cpu.push(start.elapsed().as_secs_f64() * 1e3);
            gpu::wait_idle(&scene.renderer().context().device);
            if let (Some(times), true) = (scene.renderer_mut().take_gpu_times(), step > 20) {
                parts.push(times.total_ms);
            }
            next += Duration::from_nanos(16_666_667);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
        let (cpu, gpu_ms) = (middle(&mut cpu), middle(&mut parts));
        if look.is_none() {
            bare = gpu_ms;
        }
        println!(
            "{name}: {gpu_ms:.2} ms on the GPU, {:.2} more than without; CPU {cpu:.2} ms",
            gpu_ms - bare
        );
        let mut frame = Frame::new(camera, env);
        let batches = look.map(|look| batch(look, particles, ([0.0, 2.4, 0.0], 6.0)));
        frame.particles = batches.as_slice();
        let image = scene.capture(&frame, SIZE.0, SIZE.1)?;
        let file = format!("cloud-{}.png", name.replace([' ', ','], "-"));
        std::fs::write(
            dir.join(file),
            export_rgba_png_bytes(image.width, image.height, &image.rgba)?,
        )?;
    }
    Ok(())
}
