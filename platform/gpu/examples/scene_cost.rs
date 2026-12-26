//! What a plain room costs on the graphics card, each part of its light, and what decals add. Usage:
//! `scene_cost [--pictures <folder>] [part of a name...]`.
//!
//! Draws at 1080p for about two seconds in each of several ways, in bursts with as much rest, and
//! prints the time of each stage. Times only compare at the same clock, so that is there too where the
//! system tells it.
use gpu::scene::{
    Camera, Decal, DecalPicture, DecalPictureId, Detail, Environment, Frame, Instance, Mesh,
    Picture, PointLight, Quality, SceneCapture, Surface, Track, TrackPoint, World,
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

/// A round mark with relief that fades towards its border.
fn mark(scene: &mut SceneCapture) -> Result<DecalPictureId, Box<dyn Error>> {
    const SIDE: u32 = 256;
    let draw = |texel: &dyn Fn(f32, f32) -> [f32; 4]| {
        let place = |i: u32| (i as f32 + 0.5) / SIDE as f32 * 2.0 - 1.0;
        let texels = (0..SIDE * SIDE).flat_map(|i| texel(place(i % SIDE), place(i / SIDE)));
        Picture {
            width: SIDE,
            height: SIDE,
            rgba: texels.map(|v| (v * 255.0) as u8).collect(),
        }
    };
    let color = draw(&|x, y| {
        let away = x.hypot(y);
        [
            0.3 * away,
            0.25 * away,
            0.2 * away,
            (3.0 - 3.0 * away).clamp(0.0, 1.0),
        ]
    });
    let normal = draw(&|x, y| [0.5 - 0.3 * x, 0.5 + 0.3 * y, 0.95, 1.0]);
    let picture = DecalPicture {
        color: Some(&color),
        normal: Some(&normal),
        ..DecalPicture::default()
    };
    Ok(scene.renderer_mut().add_decal_picture(&picture)?)
}

/// So many marks of this size, spread evenly over the floor and the wall in the back.
fn marks(picture: DecalPictureId, count: usize, size: f32) -> Vec<Decal> {
    let mark = |i: usize| {
        // Steps by the golden ratio and its like fill a plane without a pattern.
        let across = (i as f32 * 0.754_877_7).fract() - 0.5;
        let along = (i as f32 * 0.569_840_3).fract() - 0.5;
        let transform = if i.is_multiple_of(3) {
            let (x, y) = (across * 14.0, 2.0 + along * 3.5);
            [
                [size, 0.0, 0.0, x],
                [0.0, 0.0, -size, y],
                [0.0, 0.3, 0.0, -5.9],
            ]
        } else {
            let (x, z) = (across * 15.0, along * 11.0);
            [
                [size, 0.0, 0.0, x],
                [0.0, 0.3, 0.0, 0.0],
                [0.0, 0.0, size, z],
            ]
        };
        Decal::new(picture, transform)
    };
    (0..count).map(mark).collect()
}

/// Rounds on the floor, one after the other.
fn round_track() -> Vec<TrackPoint> {
    let point = |i: usize| {
        let (sin, cos) = (i as f32 * 0.05).sin_cos();
        let out = 2.0 + i as f32 * 0.002;
        TrackPoint {
            position: [cos * out, 0.0, sin * out],
            normal: [0.0, 1.0, 0.0],
            width: 0.25,
            opacity: 1.0,
        }
    };
    (0..1000).map(point).collect()
}

/// What a way changes.
struct Way {
    mark: DecalPictureId,
    decals: Vec<Decal>,
    track: Vec<TrackPoint>,
    env: Environment,
    camera: Camera,
    lamps: Vec<PointLight>,
    quality: Quality,
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut only: Vec<String> = std::env::args().skip(1).collect();
    let mut folder = None;
    if only.first().is_some_and(|word| word == "--pictures") {
        folder = Some(PathBuf::from(
            only.get(1).ok_or("--pictures needs a folder")?,
        ));
        only.drain(..2);
    }
    let context = SceneCapture::new()?.renderer().context().clone();
    gpu::require_named_adapter(&context.adapter_info.name)?;
    println!("{}", context.adapter_info.name);
    let mut scene = SceneCapture::with_context(context, Detail::Compact)?;
    scene.load(&room())?;
    let clock = clock_file();
    let mark = mark(&mut scene)?;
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
            mark,
            decals: Vec::new(),
            track: Vec::new(),
            env,
            camera: Camera::look_at([0.0, 4.2, 8.5], [0.0, 0.8, 0.0], 1.0),
            lamps: vec![lamp(-5.0, -3.0), lamp(5.0, -3.0), lamp(0.0, 2.0)],
            quality: Quality::HIGH,
        }
    };
    type Change = fn(&mut Way);
    let ways: [(&str, Change); 18] = [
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
        ("one decal", |w| w.decals = marks(w.mark, 1, 0.2)),
        ("100 decals of 20 cm", |w| {
            w.decals = marks(w.mark, 100, 0.2)
        }),
        ("1,000 decals of 20 cm", |w| {
            w.decals = marks(w.mark, 1_000, 0.2)
        }),
        ("1,000 decals of 20 cm and 9,000 out of view", |w| {
            w.decals = marks(w.mark, 10_000, 0.2);
            for decal in &mut w.decals[1_000..] {
                decal.transform[2][3] += 40.0;
            }
        }),
        ("1,000 decals of 1 m, about 5 on each other", |w| {
            w.decals = marks(w.mark, 1_000, 1.0);
        }),
        ("4 decals of 16 m, all over the floor", |w| {
            w.decals = marks(w.mark, 4, 16.0)
        }),
        ("a track of 1,000 points", |w| w.track = round_track()),
    ];
    println!("  MHz shadow  depth  scene   post  total   less  ms on the GPU,  ms to prepare it");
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
        frame.decals = &way.decals;
        let track = [Track::new(1, way.mark, &way.track)];
        if !way.track.is_empty() {
            frame.tracks = &track;
        }
        if let Some(folder) = &folder {
            let image = scene.capture(&frame, SIZE.0, SIZE.1)?;
            let png = mediaio::png::export_rgba_png_bytes(SIZE.0, SIZE.1, &image.rgba)?;
            std::fs::write(folder.join(format!("{}.png", name.replace(' ', "-"))), png)?;
        }
        let mut prepared = Vec::new();
        let mut times: [Vec<f64>; 5] = Default::default();
        let mut speeds = Vec::new();
        // Work without a gap, or a graphics card lowers its clock. Then as long a rest.
        for _ in 0..3 {
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(700) {
                for _ in 0..3 {
                    scene.renderer_mut().take_gpu_times();
                    let start = Instant::now();
                    scene.draw(&frame, SIZE.0, SIZE.1)?;
                    prepared.push(start.elapsed().as_secs_f64() * 1e3);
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
            "{:5.0} {shadow:6.2} {depth:6.2} {lit:6.2} {post:6.2} {total:6.2} {less:6.2} {:6.2}  {name}",
            middle(speeds),
            middle(prepared)
        );
    }
    Ok(())
}
