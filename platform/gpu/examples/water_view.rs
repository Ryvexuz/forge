//! Pictures of the sea, a lake, a river and what is below them, and what water costs on the graphics
//! card. Usage: `water_view FOLDER [--measure] [--temporal]`.
use gpu::scene::{
    Camera, Detail, Environment, Frame, GpuTimes, Instance, Material, Mesh, Quality, River,
    RiverBank, SceneCapture, Smoothing, Surface, Vertex, Water, WaterShape, World,
};
use live_link::level_document::Waves;
use live_link::water::Swell;
use std::error::Error;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

const SIZE: (u32, u32) = (1920, 1080);
/// Seconds at which the pictures are.
const NOW: f64 = 12.4;

fn paint(color: [f32; 3], metallic: f32, roughness: f32) -> Material {
    let surface = Surface {
        base_color: color,
        metallic,
        roughness,
        ..Surface::default()
    };
    surface.into()
}

/// Hills with a hollow in the middle, that go down below zero at the far side, and a valley in which a
/// river flows.
fn height(x: f32, z: f32) -> f32 {
    let bumps = (x * 0.21).sin() * (z * 0.17).cos() * 0.5 + (x * 0.53 + z * 0.41).sin() * 0.2;
    let hollow = (-(x * x + z * z) / 260.0).exp() * 4.5;
    let shore = (-z - 34.0).max(0.0) * 0.12;
    let hills = 2.2 + bumps - hollow - shore;
    // A bed with steep sides, along which it goes down.
    let beside = (x - 40.0 - bend(z)).abs();
    let bed = 0.6 + (z + 34.0) * 0.012 + (beside / 4.5).powi(3);
    let near = (1.0 - (beside - 4.0) / 6.0).clamp(0.0, 1.0);
    hills + (bed.min(hills) - hills) * near
}

fn bend(z: f32) -> f32 {
    (z * 0.12).sin() * 5.0
}

fn ground() -> Mesh {
    const SIDE: u32 = 240;
    let at = |i: u32| (i as f32 / (SIDE - 1) as f32 - 0.5) * 160.0;
    let vertices = (0..SIDE * SIDE).map(|i| {
        let (x, z) = (at(i % SIDE), at(i / SIDE));
        let by = |dx: f32, dz: f32| height(x + dx, z + dz) - height(x - dx, z - dz);
        let normal = [-by(0.1, 0.0) * 5.0, 1.0, -by(0.0, 0.1) * 5.0];
        let long = normal.iter().map(|v| v * v).sum::<f32>().sqrt();
        Vertex::new([x, height(x, z), z], normal.map(|v| v / long))
    });
    let quads = (0..(SIDE - 1) * (SIDE - 1)).map(|i| i / (SIDE - 1) * SIDE + i % (SIDE - 1));
    Mesh {
        vertices: vertices.collect(),
        indices: quads
            .flat_map(|a| [a, a + SIDE, a + 1, a + 1, a + SIDE, a + SIDE + 1])
            .collect(),
    }
}

fn world() -> World {
    let mut instances = vec![Instance::at(0, 0, [0.0; 3])];
    for i in 0..9 {
        // Posts of a jetty that leads into the lake, with boards on them.
        let along = i as f32 * 1.6 - 14.0;
        for side in [-0.9, 0.9] {
            let post = Instance::at(1, 1, [along, 0.0, side + 2.0]);
            instances.push(post.scaled([0.08, 1.6, 0.08]));
        }
        instances.push(Instance::at(1, 2, [along, 1.0, 2.0]).scaled([0.78, 0.04, 1.0]));
    }
    for (x, z, size, material) in [
        (4.0, -3.0, 0.9, 3),
        (6.5, 1.0, 0.6, 4),
        (-3.0, -7.0, 1.4, 5),
        (3.0, -58.0, 2.2, 5),
        (-9.0, -52.0, 1.6, 4),
        (39.0, 3.0, 0.5, 5),
    ] {
        let up = height(x, z).max(-0.8) + size * 0.4;
        instances.push(Instance::at(2, material, [x, up, z]).scaled([size; 3]));
    }
    World {
        meshes: vec![ground(), Mesh::cuboid([1.0; 3]), Mesh::sphere(1.0, 32)],
        materials: vec![
            paint([0.42, 0.36, 0.24], 0.0, 0.95),
            paint([0.16, 0.10, 0.06], 0.0, 0.8),
            paint([0.35, 0.24, 0.14], 0.0, 0.7),
            paint([0.7, 0.12, 0.08], 0.0, 0.35),
            paint([0.9, 0.85, 0.7], 0.0, 0.5),
            paint([0.3, 0.3, 0.32], 0.0, 0.9),
        ],
        instances,
        ..World::default()
    }
}

fn swell(height: f32, length: f32) -> Swell {
    let to = 160.0;
    Swell::new(&Waves { height, length, to })
}

fn water(shape: WaterShape, waves: Option<Swell>, time: f64) -> Water {
    Water {
        shape,
        waves: waves.map_or_else(Default::default, |swell| swell.shown(time)),
        time,
        flow: [0.0; 2],
        color: [0.01, 0.045, 0.05],
        clear: 5.0,
        foam: 0.6,
        at_eye: None,
    }
}

fn waters(time: f64) -> [Water; 3] {
    let mut along = 0.0;
    let bank = |i: usize| {
        let z = 66.0 - i as f32 * 2.0;
        let turn = (z * 0.12).cos() * 0.6;
        let long = 1.0_f32.hypot(turn);
        let here = along;
        along += 2.0 * long;
        RiverBank {
            at: [40.0 + bend(z), 1.3 + (z + 34.0) * 0.012, z],
            right: [1.0 / long, -turn / long],
            half: 3.2,
            along: here,
        }
    };
    let river = Arc::new(River::new(&(0..56).map(bank).collect::<Vec<_>>()));
    [
        Water {
            clear: 9.0,
            ..water(WaterShape::Sea(-1.2), Some(swell(0.7, 18.0)), time)
        },
        water(
            WaterShape::Lake {
                middle: [0.0, 0.3, 0.0],
                right: [1.0, 0.0],
                half: [20.0, 20.0],
            },
            Some(swell(0.05, 3.0)),
            time,
        ),
        Water {
            flow: [1.4, 0.0],
            clear: 2.5,
            ..water(WaterShape::River(river), None, time)
        },
    ]
}

fn middle(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples.get(samples.len() / 2).copied().unwrap_or(f64::NAN)
}

fn shown(camera: Camera, env: Environment, waters: &[Water], time: f64) -> Frame<'_> {
    Frame {
        waters,
        time: time as f32,
        ..Frame::new(camera, env)
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let folder = args.first().ok_or("a folder for the pictures")?;
    let has = |name: &str| args.iter().any(|arg| arg == name);
    let measures = has("--measure");
    let temporal = has("--temporal");
    let high = Quality {
        smoothing: match temporal {
            true => Smoothing::Temporal,
            false => Smoothing::Samples,
        },
        ..Quality::HIGH
    };
    std::fs::create_dir_all(folder)?;
    let context = SceneCapture::new()?.renderer().context().clone();
    gpu::require_named_adapter(&context.adapter_info.name)?;
    println!("{}", context.adapter_info.name);
    let mut scene = SceneCapture::with_context(context, Detail::Compact)?;
    // Or every picture stands alone and has samples all the same.
    scene.renderer_mut().set_stills(!temporal);
    scene.load(&world())?;
    let views = [
        ("lake", [-13.0, 2.6, 13.0], [2.0, 0.2, -2.0], None),
        ("shore", [-9.0, 1.3, 9.5], [-6.5, 0.2, 5.0], None),
        ("lake_low", [-4.0, 0.9, 11.0], [2.0, 0.8, -8.0], None),
        ("sea", [0.0, 3.4, -34.0], [1.0, 0.2, -60.0], None),
        ("sea_high", [0.0, 40.0, 0.0], [0.0, 0.0, -70.0], None),
        ("river", [45.5, 4.6, 24.0], [40.0, 1.0, 6.0], None),
        ("below", [-4.0, -0.7, 4.0], [4.0, -0.9, -3.0], Some(0.3)),
        ("half", [-6.0, 0.34, 6.0], [4.0, 0.4, -4.0], Some(0.3)),
        ("up", [0.0, -1.6, 2.0], [2.0, 1.0, -2.0], Some(0.3)),
    ];
    for (name, eye, to, at_eye) in views {
        let camera = Camera::look_at(eye, to, 1.0);
        let env = Environment {
            mirrors: 1.0,
            ..Environment::default()
        };
        let at = |time: f64| {
            let mut waters = waters(time);
            waters[1].at_eye = at_eye;
            waters
        };
        scene.renderer_mut().set_quality(high);
        // Mirrors need a picture before this one, light takes a while to get around, and with
        // temporal smoothing pictures add up.
        const BEFORE: u32 = 40;
        for step in (1..=BEFORE).rev() {
            let time = NOW - f64::from(step) / 60.0;
            let waters = at(time);
            let frame = Frame {
                cut: step == BEFORE,
                ..shown(camera, env, &waters, time)
            };
            scene.capture(&frame, SIZE.0, SIZE.1)?;
        }
        let waters = at(NOW);
        let frame = shown(camera, env, &waters, NOW);
        let image = scene.capture(&frame, SIZE.0, SIZE.1)?;
        let png = mediaio::png::export_rgba_png_bytes(SIZE.0, SIZE.1, &image.rgba)?;
        std::fs::write(Path::new(&folder).join(format!("{name}.png")), png)?;
        if !measures {
            continue;
        }
        let dry = Frame::new(camera, env);
        for (what, frame, quality) in [
            ("dry", &dry, high),
            ("wet", &frame, high),
            ("wet, no mirrors", &frame, Quality { mirrors: 0, ..high }),
            ("dry again", &dry, high),
        ] {
            scene.renderer_mut().set_quality(quality);
            let mut times: [Vec<f64>; 3] = Default::default();
            // Work without a gap, or a graphics card lowers its clock.
            for burst in 0..60 {
                for _ in 0..3 {
                    scene.renderer_mut().take_gpu_times();
                    scene.draw(frame, SIZE.0, SIZE.1)?;
                }
                gpu::wait_idle(&scene.renderer().context().device);
                let found = scene.renderer_mut().take_gpu_times();
                if let Some(t) = found.filter(|_| burst >= 20) {
                    let of = |name| {
                        let at = GpuTimes::PARTS.iter().position(|part| *part == name);
                        at.map_or(f64::NAN, |at| t.part_ms[at])
                    };
                    let all = [t.total_ms, of("water"), of("solid surfaces")];
                    times.iter_mut().zip(all).for_each(|(s, t)| s.push(t));
                }
            }
            let [total, water, solid] = times.map(middle);
            println!("{name:10} {what:16} total {total:6.2}  water {water:5.2}  solid {solid:5.2}");
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    Ok(())
}
