//! A wood as it looks and what it costs. Usage:
//! `wood_view FOLDER [picture.png] [eye x y z] [ahead x y z]`.
//!
//! FOLDER has the plants that `make_plants.py` of the example "wood" writes. Without a picture it flies
//! through the wood and prints times; with one it draws a single view at full detail.
use gpu::scene::{
    Blade, Camera, Detail, Environment, Fog, Frame, GpuTimes, Instance, Material, Meadow, Mesh,
    Model, ModelId, SceneCapture, Stand, StandCopy, StandLevel, StandPatch, Surface, World,
};
use std::error::Error;
use std::path::Path;
use std::time::{Duration, Instant};

const SIZE: (u32, u32) = (1920, 1080);
/// Side of the whole wood, and of a patch of it.
const WIDE: f32 = 1024.0;

struct Kind {
    name: &'static str,
    /// Metres between two of them, and how far one sees them.
    every: f32,
    reach: f32,
    patch: f32,
    size: [f32; 2],
    sway: f32,
    /// Pixels below which they are flat.
    flat: f32,
    shadows: bool,
    /// Where they grow: on more or less of the ground.
    share: f32,
}

const KINDS: [Kind; 7] = [
    Kind {
        name: "oak",
        every: 9.0,
        reach: 1000.0,
        patch: 64.0,
        size: [0.8, 1.3],
        sway: 1.0,
        flat: 150.0,
        shadows: true,
        share: 0.45,
    },
    Kind {
        name: "birch",
        every: 8.0,
        reach: 1000.0,
        patch: 64.0,
        size: [0.7, 1.2],
        sway: 1.2,
        flat: 150.0,
        shadows: true,
        share: 0.35,
    },
    Kind {
        name: "pine",
        every: 8.0,
        reach: 1000.0,
        patch: 64.0,
        size: [0.7, 1.3],
        sway: 0.8,
        flat: 150.0,
        shadows: true,
        share: 0.4,
    },
    Kind {
        name: "bush",
        every: 6.0,
        reach: 220.0,
        patch: 32.0,
        size: [0.7, 1.4],
        sway: 0.8,
        flat: 60.0,
        shadows: true,
        share: 0.4,
    },
    Kind {
        name: "fern",
        every: 2.2,
        reach: 70.0,
        patch: 16.0,
        size: [0.7, 1.2],
        sway: 0.6,
        flat: 40.0,
        shadows: false,
        share: 0.5,
    },
    Kind {
        name: "flower",
        every: 1.3,
        reach: 40.0,
        patch: 16.0,
        size: [0.8, 1.3],
        sway: 0.6,
        flat: 20.0,
        shadows: false,
        share: 0.35,
    },
    Kind {
        name: "boulder",
        every: 21.0,
        reach: 300.0,
        patch: 64.0,
        size: [0.4, 2.2],
        sway: 0.0,
        flat: 40.0,
        shadows: true,
        share: 0.4,
    },
];

/// Numbers from zero to one that look like chance.
fn luck(x: i32, z: i32, seed: u32) -> f32 {
    let mut n = (x as u32).wrapping_mul(0x9e37_79b1) ^ (z as u32).wrapping_mul(0x85eb_ca77) ^ seed;
    n = (n ^ n >> 15).wrapping_mul(0x2c1b_3c6d);
    n = (n ^ n >> 12).wrapping_mul(0x297a_2d39);
    ((n ^ n >> 15) & 0xff_ffff) as f32 / 16_777_216.0
}

fn hill(x: f32, z: f32) -> f32 {
    6.0 * (x * 0.012).sin() * (z * 0.015).cos() + 1.5 * (x * 0.05 + z * 0.03).sin()
}

struct Grown {
    levels: Vec<StandLevel>,
    flat: ModelId,
    reach: f32,
    shadows: bool,
    patches: Vec<StandPatch>,
}

fn grow(
    kind: &Kind,
    seed: u32,
    bounds: ([f32; 3], f32),
) -> Result<(Vec<StandPatch>, usize), String> {
    let patches = (WIDE / kind.patch) as i32;
    let per = (kind.patch / kind.every) as i32;
    let (mut out, mut count) = (Vec::new(), 0);
    for i in 0..patches * patches {
        let (px, pz) = (i % patches, i / patches);
        let mut copies = Vec::new();
        for k in 0..per * per {
            let (cx, cz) = (px * per + k % per, pz * per + k / per);
            let chance = |n: u32| luck(cx, cz, seed * 64 + n);
            let step = kind.patch / per as f32;
            let x = (cx as f32 + 0.1 + 0.8 * chance(0)) * step - WIDE * 0.5;
            let z = (cz as f32 + 0.1 + 0.8 * chance(1)) * step - WIDE * 0.5;
            // Groups with clearings between them.
            let group = 0.5
                + 0.5 * ((x * 0.021 + seed as f32).sin() * (z * 0.024 + seed as f32 * 2.0).cos());
            if chance(2) > kind.share * 2.0 * group {
                continue;
            }
            let size = kind.size[0] + (kind.size[1] - kind.size[0]) * chance(3);
            let (s, c) = (chance(4) * std::f32::consts::TAU).sin_cos();
            let shade = 0.75 + 0.4 * chance(5);
            copies.push(StandCopy {
                place: [
                    [c * size, 0.0, s * size, x],
                    [0.0, size, 0.0, hill(x, z) - 0.05],
                    [-s * size, 0.0, c * size, z],
                ],
                tint: [shade * (0.9 + 0.3 * chance(6)), shade, shade * 0.9],
                sway: kind.sway,
                luck: chance(7),
            });
        }
        count += copies.len();
        out.push(StandPatch::new(&copies, bounds)?);
    }
    Ok((out, count))
}

fn grass() -> Result<Vec<Meadow>, String> {
    let mut out = Vec::new();
    const PATCH: i32 = 16;
    for i in 0..16 * 16 {
        let (px, pz) = (i % 16 - 8, i / 16 - 8);
        let mut blades = Vec::new();
        for k in 0..PATCH * PATCH * 25 {
            let (cx, cz) = (
                px * PATCH * 5 + k % (PATCH * 5),
                pz * PATCH * 5 + k / (PATCH * 5),
            );
            let chance = |n: u32| luck(cx, cz, 900 + n);
            let x = (cx as f32 + chance(0)) * 0.2;
            let z = (cz as f32 + chance(1)) * 0.2;
            let shade = 0.6 + 0.6 * chance(2);
            blades.push(Blade {
                root: [x, hill(x, z) - 0.02, z],
                yaw: chance(3) * 6.3,
                height: 0.12 + 0.3 * chance(4),
                lean: chance(5) * 2.0 - 1.0,
                color: [0.13 * shade, 0.23 * shade, 0.05 * shade],
            });
        }
        out.push(Meadow::new(&blades, 60.0, 0.8)?);
    }
    Ok(out)
}

fn ground() -> World {
    let n = 256;
    let step = WIDE / n as f32;
    let mut mesh = Mesh::default();
    for z in 0..=n {
        for x in 0..=n {
            let (x, z) = (x as f32 * step - WIDE * 0.5, z as f32 * step - WIDE * 0.5);
            let across = hill(x + 0.5, z) - hill(x - 0.5, z);
            let along = hill(x, z + 0.5) - hill(x, z - 0.5);
            let len = (across * across + along * along + 1.0).sqrt();
            let normal = [-across / len, 1.0 / len, -along / len];
            mesh.vertices
                .push(gpu::scene::Vertex::new([x, hill(x, z), z], normal));
        }
    }
    let row = n + 1;
    for z in 0..n {
        for x in 0..n {
            let a = z * row + x;
            mesh.indices
                .extend([a, a + row, a + 1, a + 1, a + row, a + row + 1]);
        }
    }
    let soil: Material = Surface {
        base_color: [0.07, 0.10, 0.035],
        accent: Some([0.12, 0.10, 0.05]),
        roughness: 0.95,
        ..Surface::default()
    }
    .into();
    World {
        meshes: vec![mesh],
        materials: vec![soil],
        instances: vec![Instance::at(0, 0, [0.0; 3])],
        ..World::default()
    }
}

fn day() -> Environment {
    let mut env = Environment::default();
    env.sun.direction = [0.55, 0.62, 0.45];
    env.sun.shadow_distance = 160.0;
    env.fog = Fog {
        start: 60.0,
        range: 900.0,
        limit: 0.75,
        ..env.fog
    };
    env
}

fn middle(samples: &mut [f64]) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples.get(samples.len() / 2).copied().unwrap_or(f64::NAN)
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let folder = args.first().ok_or("which folder has the models?")?;
    let picture = args.get(1);
    let numbers: Vec<f32> = args
        .iter()
        .skip(2)
        .map(|a| a.parse())
        .collect::<Result<_, _>>()?;
    let detail = if picture.is_some() {
        Detail::Full
    } else {
        Detail::Compact
    };
    let ctx = SceneCapture::new()?.renderer().context().clone();
    let mut scene = SceneCapture::with_context(ctx, detail)?;
    scene.load(&ground())?;
    let mut all = Vec::new();
    let begun = Instant::now();
    for (i, kind) in KINDS.iter().enumerate() {
        let bytes = std::fs::read(Path::new(folder).join(kind.name).with_extension("glb"))?;
        let model = Model::from_gltf(&bytes, |_| Err("no other files".into()))?;
        let baking = Instant::now();
        let flat = model.impostor();
        let baking = baking.elapsed();
        let (patches, count) = grow(kind, i as u32 + 1, model.bounds())?;
        println!(
            "{:8} {count:6}, its flat pictures took {baking:.0?}",
            kind.name
        );
        let renderer = scene.renderer_mut();
        all.push(Grown {
            levels: {
                let mut levels = vec![StandLevel {
                    model: renderer.add_model(&model)?,
                    from: kind.flat,
                }];
                if let Some(lighter) = model.lighter() {
                    levels[0].from = kind.flat * 4.0;
                    levels.push(StandLevel {
                        model: renderer.add_model(&lighter)?,
                        from: kind.flat,
                    });
                    println!(
                        "  {} and {} triangles",
                        model.triangles(),
                        lighter.triangles()
                    );
                }
                levels
            },
            flat: renderer.add_model(&flat)?,
            reach: kind.reach,
            shadows: kind.shadows,
            patches,
        });
    }
    let meadows = grass()?;
    println!("grown in {:.1?}", begun.elapsed());
    let stands: Vec<Stand> = all
        .iter()
        .flat_map(|kind| {
            kind.patches.iter().map(|patch| Stand {
                patch,
                levels: &kind.levels,
                flat: Some(kind.flat),
                dresses: &[],
                reach: kind.reach,
                shadows: kind.shadows,
            })
        })
        .collect();
    let meadows: Vec<&Meadow> = meadows.iter().collect();
    let without = std::env::var("WITHOUT").unwrap_or_default();
    let view = |eye: [f32; 3], forward, time| Frame {
        stands: if without.contains("stands") {
            &[]
        } else {
            &stands
        },
        meadows: if without.contains("grass") {
            &[]
        } else {
            &meadows
        },
        time,
        ..Frame::new(
            Camera {
                eye,
                forward,
                up: [0.0, 1.0, 0.0],
                fov_y: 1.0,
                near: 0.1,
                parallel: None,
            },
            day(),
        )
    };
    if let Some(path) = picture {
        let at = |i: usize, otherwise: f32| numbers.get(i).copied().unwrap_or(otherwise);
        let eye = [
            at(0, 0.0),
            at(1, 1.7) + hill(at(0, 0.0), at(2, 0.0)),
            at(2, 0.0),
        ];
        let frame = view(eye, [at(3, 0.0), at(4, 0.0), at(5, -1.0)], at(6, 3.0));
        let image = scene.capture(&frame, SIZE.0, SIZE.1)?;
        println!("{:?}", scene.renderer().stats());
        std::fs::write(
            path,
            mediaio::png::export_rgba_png_bytes(SIZE.0, SIZE.1, &image.rgba)?,
        )?;
        return Ok(());
    }
    // Along a line through the wood, in bursts with as much rest.
    let (mut card, mut own) = (Vec::new(), Vec::new());
    let mut stages: std::collections::BTreeMap<String, Vec<f64>> = Default::default();
    for burst in 0..8 {
        let begun = Instant::now();
        for i in 0..30 {
            let t = (burst * 30 + i) as f32 / 240.0;
            let (x, z) = (-100.0 + 200.0 * t, 60.0 * (t * 6.0).sin());
            let turn = t * 5.0;
            let eye = [x, hill(x, z) + 1.7, z];
            let start = Instant::now();
            scene.draw(
                &view(eye, [turn.sin(), 0.02, turn.cos()], t * 8.0),
                SIZE.0,
                SIZE.1,
            )?;
            own.push(start.elapsed().as_secs_f64() * 1e3);
            if let Some(times) = scene.renderer_mut().take_gpu_times() {
                card.push(times.total_ms);
                for (name, ms) in GpuTimes::PARTS.iter().zip(times.part_ms) {
                    stages.entry((*name).to_owned()).or_default().push(ms);
                }
            }
        }
        if burst % 3 == 1 {
            println!("{:?}", scene.renderer().stats());
        }
        std::thread::sleep(begun.elapsed().min(Duration::from_secs(2)));
    }
    println!(
        "card {:.2} ms, own thread {:.2} ms",
        middle(&mut card),
        middle(&mut own)
    );
    for (name, mut samples) in stages {
        println!("  {name:14} {:.2}", middle(&mut samples));
    }
    Ok(())
}
