//! What a level editor asks of `gpu::scene`: ground under a brush, outlines, lines, a grid, four
//! views and three ways to draw. Usage: `editor_view <directory>`.
//!
//! Writes pictures, then drags a brush over a ground of 2049 by 2049 points for four seconds at 60
//! images a second and prints what that costs.
use gpu::scene::noise::fbm;
use gpu::scene::{
    Camera, Display, Environment, Frame, Grid, Ground, GroundLayer, GroundMix, Instance, Line,
    Mesh, Outline, Picture, PictureFile, Region, SceneCapture, Surface, World,
};
use mediaio::png::export_rgba_png_bytes;
use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SIDE: u32 = 2049;
/// Metres from point to point.
const CELL: f32 = 0.5;
const MIX_SIDE: u32 = 513;
const SIZE: (u32, u32) = (1920, 1080);

fn height(x: f32, z: f32) -> f32 {
    let at = |v: f32| v / 1024.0 + 0.5;
    let hills = 70.0 * fbm(at(x), at(z), 6, 6, 3);
    // Level around the middle, where the objects stand.
    let away = (x.hypot(z) / 40.0 - 0.4).clamp(0.0, 1.0);
    hills * away * away * (3.0 - 2.0 * away)
}

/// Mottled colour around one, with grain.
fn picture(seed: u32, strength: f32) -> Picture {
    let size = 512;
    let texel = |i: u32| {
        let (u, v) = (
            (i % size) as f32 / size as f32,
            (i / size) as f32 / size as f32,
        );
        let light = 0.75 + strength * fbm(u, v, 8, 6, seed);
        let v = (light.clamp(0.0, 1.0) * 255.0) as u8;
        [v, v, v, 255]
    };
    Picture {
        width: size,
        height: size,
        rgba: (0..size * size).flat_map(texel).collect(),
    }
}

/// A hill that a brush raises at a place, for the points around it.
fn brush(heights: &mut [f32], x: f32, z: f32, radius: f32, by: f32) -> (Region, Vec<f32>) {
    let point = |v: f32| ((v / CELL) + (SIDE - 1) as f32 * 0.5).clamp(0.0, (SIDE - 1) as f32);
    let [column, row] = [point(x - radius), point(z - radius)].map(|v| v as u32);
    let [right, bottom] = [point(x + radius), point(z + radius)].map(|v| v.ceil() as u32);
    let region = Region {
        column,
        row,
        columns: right - column + 1,
        rows: bottom - row + 1,
    };
    let mut out = Vec::new();
    for row in row..=bottom {
        for column in column..=right {
            let place = |i: u32| (i as f32 - (SIDE - 1) as f32 * 0.5) * CELL;
            let away = (place(column) - x).hypot(place(row) - z) / radius;
            let at = (row * SIDE + column) as usize;
            heights[at] += by * (1.0 - away * away).max(0.0).powi(2);
            out.push(heights[at]);
        }
    }
    (region, out)
}

/// The circle of a brush on the ground.
fn circle(x: f32, z: f32, radius: f32, heights: &[f32]) -> Vec<Line> {
    let at = |i: u32| {
        let (s, c) = (i as f32 / 64.0 * std::f32::consts::TAU).sin_cos();
        let (x, z) = (x + radius * c, z + radius * s);
        let point = |v: f32| (v / CELL + (SIDE - 1) as f32 * 0.5).round() as u32;
        [x, heights[(point(z) * SIDE + point(x)) as usize] + 0.05, z]
    };
    (0..64)
        .map(|i| Line {
            width: 2.5,
            ..Line::new(at(i), at(i + 1), [1.0, 0.8, 0.1])
        })
        .collect()
}

fn middle(samples: &mut [f64]) -> (f64, f64) {
    samples.sort_by(f64::total_cmp);
    let at = |share: usize| samples.get(samples.len() * share / 100).copied();
    (at(50).unwrap_or(f64::NAN), at(95).unwrap_or(f64::NAN))
}

fn main() -> Result<(), Box<dyn Error>> {
    let dir = PathBuf::from(std::env::args_os().nth(1).ok_or("expected a directory")?);
    std::fs::create_dir_all(&dir)?;
    let mut scene = SceneCapture::new()?;
    let adapter = scene.renderer().context().adapter_info.name.clone();
    gpu::require_named_adapter(&adapter)?;

    let color = |base_color| Surface {
        base_color,
        ..Surface::default()
    };
    scene.load(&World {
        meshes: vec![Mesh::cuboid([1.0; 3]), Mesh::sphere(1.0, 32)],
        materials: vec![
            color([0.55, 0.20, 0.12]).into(),
            color([0.20, 0.34, 0.60]).into(),
            color([0.60, 0.58, 0.55]).into(),
        ],
        ..World::default()
    })?;
    let side = |i: u32, count: u32| (i as f32 / (count - 1) as f32 - 0.5) * 1024.0;
    let mut heights: Vec<f32> = (0..SIDE * SIDE)
        .map(|i| height(side(i % SIDE, SIDE), side(i / SIDE, SIDE)))
        .collect();
    let pictures = [(1, 0.7), (2, 0.9), (4, 0.5)]
        .map(|(seed, strength)| Arc::new(PictureFile::from(picture(seed, strength))));
    let layer = |i: usize, tint, tile, roughness| GroundLayer {
        color: Some(&pictures[i]),
        tint,
        tile,
        roughness,
        ..GroundLayer::default()
    };
    let layers = [
        layer(0, [0.16, 0.24, 0.07], 3.0, 0.95),
        layer(1, [0.34, 0.30, 0.26], 6.0, 0.85),
        layer(2, [0.45, 0.33, 0.20], 4.0, 0.9),
    ];
    // Rock where it is steep, a path of sand along X.
    let shares: Vec<u8> = (0..MIX_SIDE * MIX_SIDE)
        .flat_map(|i| {
            let (x, z) = (side(i % MIX_SIDE, MIX_SIDE), side(i / MIX_SIDE, MIX_SIDE));
            let slope = (height(x + 1.0, z) - height(x - 1.0, z))
                .hypot(height(x, z + 1.0) - height(x, z - 1.0))
                * 0.5;
            let rock = ((slope - 0.35) * 4.0).clamp(0.0, 1.0);
            let path = (1.6 - (z - 9.0 * (x * 0.05).sin()).abs() * 0.4).clamp(0.0, 1.0);
            let rock = (rock * (1.0 - path) * 255.0) as u8;
            let path = (path * 255.0) as u8;
            [255 - rock - path, rock, path]
        })
        .collect();
    let started = Instant::now();
    let ground = scene.renderer_mut().add_ground(&Ground {
        center: [0.0; 3],
        size: [1024.0; 2],
        columns: SIDE,
        rows: SIDE,
        heights: &heights,
        layers: &layers,
        mix: Some(GroundMix {
            columns: MIX_SIDE,
            rows: MIX_SIDE,
            shares: &shares,
        }),
    })?;
    println!("{adapter}");
    println!(
        "adding {SIDE} by {SIDE} points: {:.0} ms",
        started.elapsed().as_secs_f64() * 1e3
    );

    let instances = [
        Instance::at(0, 0, [-3.0, 1.0, 0.0]),
        Instance::at(1, 1, [1.0, 1.0, -3.0]),
        Instance::at(0, 2, [2.5, 1.5, 2.0]).scaled([0.5, 1.5, 2.0]),
    ];
    let outlines = [Outline {
        instances: &[1],
        ..Outline::default()
    }];
    let grounds = [ground];
    let grid = Some(Grid {
        at: [0.0, 0.02, 0.0],
        color: [0.9, 0.9, 0.9, 0.5],
        ..Grid::default()
    });
    let mut env = Environment::default();
    env.sun.size = 0.01;
    env.sun.shadow_distance = 200.0;
    let lines = circle(9.0, -4.0, 4.0, &heights);
    let near = Camera::look_at([10.0, 6.5, 13.0], [0.0, 0.5, -1.0], 0.9);
    let down = [0.0, -1.0, 0.0];
    let north = [0.0, 0.0, -1.0];
    let views = [
        ("lit", near, Display::Lit),
        ("flat", near, Display::Flat),
        ("wire", near, Display::Wire),
        (
            "far",
            Camera::look_at([-60.0, 45.0, 150.0], [0.0; 3], 0.9),
            Display::Lit,
        ),
        (
            "top",
            Camera::orthographic([0.0, 100.0, 0.0], down, north, 24.0),
            Display::Lit,
        ),
        (
            "front",
            Camera::orthographic([0.0, 2.0, 50.0], north, [0.0, 1.0, 0.0], 12.0),
            Display::Lit,
        ),
        (
            "map",
            Camera::orthographic([0.0, 100.0, 0.0], down, north, 1100.0),
            Display::Lit,
        ),
    ];
    for (name, camera, display) in views {
        let mut frame = Frame::new(camera, env);
        frame.display = display;
        frame.instances = &instances;
        frame.grounds = &grounds;
        frame.outlines = &outlines;
        frame.lines = &lines;
        frame.grid = grid;
        let image = scene.capture(&frame, SIZE.0, SIZE.1)?;
        let png = export_rgba_png_bytes(SIZE.0, SIZE.1, &image.rgba)?;
        std::fs::write(dir.join(format!("editor_{name}.png")), png)?;
        println!("{name}: {:?}", scene.renderer().stats());
    }

    // A brush ten metres wide on its way through the view.
    let mut change = Vec::new();
    let mut whole = Vec::new();
    let mut graphics = Vec::new();
    let mut next = Instant::now();
    for step in 0..240 {
        let t = step as f32 / 60.0;
        let (x, z) = (-20.0 + 10.0 * t, -14.0 + 6.0 * (t * 1.3).sin());
        let started = Instant::now();
        let (region, raised) = brush(&mut heights, x, z, 10.0, 0.1);
        let renderer = scene.renderer_mut();
        renderer.set_heights(ground, region, &raised)?;
        change.push(started.elapsed().as_secs_f64() * 1e3);
        let lines = circle(x, z, 10.0, &heights);
        let mut frame = Frame::new(near, env);
        frame.instances = &instances;
        frame.grounds = &grounds;
        frame.outlines = &outlines;
        frame.lines = &lines;
        frame.grid = grid;
        scene.draw(&frame, SIZE.0, SIZE.1)?;
        gpu::wait_idle(&scene.renderer().context().device);
        whole.push(started.elapsed().as_secs_f64() * 1e3);
        if let Some(times) = scene.renderer_mut().take_gpu_times() {
            graphics.push((times.total_ms, times));
        }
        next += Duration::from_nanos(16_666_667);
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    let show = |name: &str, samples: &mut Vec<f64>| {
        let (half, most) = middle(samples);
        println!("{name}: {half:.2} ms, 95% within {most:.2} ms");
    };
    show("changing the heights", &mut change);
    show("change, draw and wait", &mut whole);
    let part = |name: &str, pick: fn(&gpu::scene::GpuTimes) -> f64| {
        let mut all: Vec<f64> = graphics.iter().map(|(_, t)| pick(t)).collect();
        show(name, &mut all);
    };
    part("GPU, all", |t| t.total_ms);
    part("GPU, shadows", |t| t.shadow_ms);
    part("GPU, depth and crevices", |t| t.depth_ms);
    part("GPU, scene", |t| t.scene_ms);
    part("GPU, finish and marks", |t| t.post_ms);
    Ok(())
}
