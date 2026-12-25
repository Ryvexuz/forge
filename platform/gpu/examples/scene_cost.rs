//! What a plain room costs on the graphics card, and each part of its light. Usage:
//! `scene_cost [part of a name...]`.
//!
//! Draws at 1080p for about two seconds in each of several ways, in bursts with as much rest, and
//! prints the time of each stage. Times only compare at the same clock, so that is there too where the
//! system tells it.
use gpu::scene::{
    Camera, Detail, Environment, Frame, Instance, Mesh, PointLight, Quality, SceneCapture, Surface,
    World,
};
use std::error::Error;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const SIZE: (u32, u32) = (1920, 1080);

/// Where the Linux driver of a Radeon says how fast it runs.
fn clock_file() -> Option<PathBuf> {
    let cards = std::fs::read_dir("/sys/class/drm").ok()?;
    let meters = cards
        .flatten()
        .filter_map(|card| std::fs::read_dir(card.path().join("device/hwmon")).ok());
    let mut files = meters
        .flatten()
        .flatten()
        .map(|meter| meter.path().join("freq1_input"));
    files.find(|file| file.is_file())
}

fn middle(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples.get(samples.len() / 2).copied().unwrap_or(f64::NAN)
}

/// 18,000 triangles in about 90 things.
fn room() -> World {
    let paint = |color, metallic, roughness| {
        let surface = Surface {
            base_color: color,
            metallic,
            roughness,
            ..Surface::default()
        };
        surface.into()
    };
    let mut instances = vec![
        Instance::at(0, 0, [0.0, -0.1, 0.0]),
        Instance::at(1, 1, [0.0, 2.0, -6.0]),
        Instance::at(2, 1, [-8.0, 2.0, 0.0]),
        Instance::at(2, 1, [8.0, 2.0, 0.0]),
    ];
    for i in 0..84 {
        let (column, row) = (i % 14, i / 14);
        let place = [
            (column as f32 - 6.5) * 1.1,
            0.3 + 0.35 * (i % 3) as f32,
            (row as f32 - 3.2) * 1.7,
        ];
        let mesh = if i % 7 == 0 { 4 } else { 3 };
        instances.push(Instance::at(mesh, 2 + i % 3, place));
    }
    World {
        meshes: vec![
            Mesh::cuboid([8.0, 0.1, 6.0]),
            Mesh::cuboid([8.0, 2.0, 0.1]),
            Mesh::cuboid([0.1, 2.0, 6.0]),
            Mesh::cuboid([0.3, 0.3, 0.3]),
            Mesh::sphere(0.35, 27),
        ],
        materials: vec![
            paint([0.35, 0.33, 0.30], 0.0, 0.8),
            paint([0.55, 0.52, 0.46], 0.0, 0.9),
            paint([0.60, 0.15, 0.10], 0.0, 0.5),
            paint([0.15, 0.35, 0.60], 0.0, 0.4),
            paint([0.80, 0.65, 0.30], 1.0, 0.3),
        ],
        instances,
        ..World::default()
    }
}

/// What a way changes.
struct Way {
    env: Environment,
    camera: Camera,
    lamps: Vec<PointLight>,
    quality: Quality,
}

fn main() -> Result<(), Box<dyn Error>> {
    let only: Vec<String> = std::env::args().skip(1).collect();
    let context = SceneCapture::new()?.renderer().context().clone();
    gpu::require_named_adapter(&context.adapter_info.name)?;
    println!("{}", context.adapter_info.name);
    let mut scene = SceneCapture::with_context(context, Detail::Compact)?;
    scene.load(&room())?;
    let clock = clock_file();
    let base = || {
        let mut env = Environment::default();
        env.sun.direction = [0.35, 0.8, 0.45];
        let lamp = |x, z| PointLight {
            position: [x, 2.6, z],
            color: [14.0, 10.0, 6.0],
            range: 7.0,
            radius: 0.15,
            shadow: true,
            ..PointLight::default()
        };
        Way {
            env,
            camera: Camera::look_at([0.0, 4.2, 8.5], [0.0, 0.8, 0.0], 1.0),
            lamps: vec![lamp(-5.0, -3.0), lamp(5.0, -3.0), lamp(0.0, 2.0)],
            quality: Quality::HIGH,
        }
    };
    type Change = fn(&mut Way);
    let ways: [(&str, Change); 11] = [
        ("everything", |_| {}),
        ("hard shadows", |w| w.quality.soft_shadows = false),
        ("no sun", |w| w.env.sun.color = [0.0; 3]),
        ("lamps without shadows", |w| {
            w.lamps.iter_mut().for_each(|l| l.shadow = false);
        }),
        ("no lamps", |w| w.lamps.clear()),
        ("no occlusion", |w| w.env.post.occlusion = 0.0),
        ("no bloom", |w| w.env.post.bloom = 0.0),
        ("hard shadows, no lamps", |w| {
            w.quality.soft_shadows = false;
            w.lamps.clear();
        }),
        ("no fog", |w| w.env.fog.limit = 0.0),
        ("only sky in view", |w| {
            w.camera = Camera::look_at([0.0, 4.2, 8.5], [0.0, 12.0, 8.0], 1.0);
        }),
        ("everything again", |_| {}),
    ];
    println!("  MHz shadow  depth  scene   post  total   less  ms on the GPU");
    let mut whole = None;
    for (name, change) in ways {
        if !only.is_empty() && !only.iter().any(|part| name.contains(part.as_str())) {
            continue;
        }
        let mut way = base();
        change(&mut way);
        scene.renderer_mut().set_quality(way.quality);
        let mut frame = Frame::new(way.camera, way.env);
        frame.lights = &way.lamps;
        let mut times: [Vec<f64>; 5] = Default::default();
        let mut speeds = Vec::new();
        // Work without a gap, or a graphics card lowers its clock. Then as long a rest.
        for _ in 0..3 {
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(700) {
                for _ in 0..3 {
                    scene.renderer_mut().take_gpu_times();
                    scene.draw(&frame, SIZE.0, SIZE.1)?;
                }
                gpu::wait_idle(&scene.renderer().context().device);
                let read = clock.as_ref().map(std::fs::read_to_string);
                let settled = start.elapsed() > Duration::from_millis(350);
                if let (Some(t), true) = (scene.renderer_mut().take_gpu_times(), settled) {
                    let all = [t.shadow_ms, t.depth_ms, t.scene_ms, t.post_ms, t.total_ms];
                    times.iter_mut().zip(all).for_each(|(s, t)| s.push(t));
                    if let Some(Ok(hertz)) = read {
                        speeds.push(hertz.trim().parse::<f64>()? * 1e-6);
                    }
                }
            }
            std::thread::sleep(start.elapsed());
        }
        let [shadow, depth, lit, post, total] = times.map(middle);
        let less = *whole.get_or_insert(total) - total;
        println!(
            "{:5.0} {shadow:6.2} {depth:6.2} {lit:6.2} {post:6.2} {total:6.2} {less:6.2}  {name}",
            middle(speeds)
        );
    }
    Ok(())
}
