//! How smooth edges look and what they cost, over clips and against a reference. Usage:
//! `smoothing FOLDER [--time] [--pictures OUT] [--size 960x540] [--only word,word] [way@scale...]`.
//!
//! FOLDER has the plants of the example "wood". A way is `temporal` or `samples`, and the scale is what
//! the scene is drawn at, as in `temporal@0.6`. Every clip is drawn once with 16 samples for each pixel
//! and then in each of the ways. Printed are, in steps of 256,
//!
//! - error: how far a picture is from the reference, as a root of mean squares,
//! - flicker: how far its change since the picture before is from the change of the reference,
//! - trail: the error where the reference changes much, which is behind and in front of what moves,
//! - and the time of the card.
//!
//! With `--time` it measures nothing but the time of each stage, with 1920 by 1080 pixels unless told
//! otherwise. The ways take turns, for other work and the clock of the card change what comes out.
use gpu::scene::{
    Blade, Blend, Camera, CapturedImage, Detail, Environment, Frame, GpuTimes, Instance, Material,
    Meadow, Mesh, Model, ModelId, Particle, ParticleBatch, ParticleLook, Placed, Quality, Rows,
    SceneCapture, Smoothing, Stand, StandCopy, StandLevel, StandPatch, Surface, Vertex, World,
};
use std::error::Error;
use std::path::Path;
use std::time::{Duration, Instant};

/// Pictures of a clip. The first ones only count for the time, for they have little to add up.
const LONG: usize = 40;
const EARLY: usize = 16;
const STEP: f32 = 1.0 / 60.0;

#[derive(Clone, Copy, PartialEq)]
enum Clip {
    Still,
    /// The camera slides and turns slowly.
    Slow,
    /// It walks and looks around.
    Walk,
    /// It stands still while things fly past and turn.
    Fast,
    /// The same with a camera that follows.
    Chase,
}

const CLIPS: [(&str, Clip); 5] = [
    ("still", Clip::Still),
    ("slow", Clip::Slow),
    ("walk", Clip::Walk),
    ("fast", Clip::Fast),
    ("chase", Clip::Chase),
];

fn luck(n: u32, seed: u32) -> f32 {
    let mut n = n.wrapping_mul(0x9e37_79b1) ^ seed.wrapping_mul(0x85eb_ca77);
    n = (n ^ n >> 15).wrapping_mul(0x2c1b_3c6d);
    n = (n ^ n >> 12).wrapping_mul(0x297a_2d39);
    ((n ^ n >> 15) & 0xff_ffff) as f32 / 16_777_216.0
}

fn paint(color: [f32; 3], roughness: f32) -> Material {
    Surface {
        base_color: color,
        roughness,
        ..Surface::default()
    }
    .into()
}

/// A field with a tiled floor, a lattice fence, wires between poles and a hut.
fn field() -> World {
    let mut instances = vec![
        Instance::at(0, 0, [0.0, -0.1, 0.0]),
        Instance::at(4, 4, [-6.0, 1.5, -14.0]).turned(0.4),
    ];
    for i in 0..40 {
        let tile = [
            -1.0 + (i % 5) as f32 * 0.62,
            0.01,
            1.0 - (i / 5) as f32 * 0.62,
        ];
        instances.push(Instance::at(5, 1 + i % 2, tile));
    }
    for pole in 0..4 {
        let x = -9.0 + 6.0 * pole as f32;
        instances.push(Instance::at(1, 3, [x, 2.0, -9.0]));
        if pole < 3 {
            for wire in 0..4 {
                let height = 2.4 + 0.45 * wire as f32;
                instances.push(Instance::at(2, 3, [x + 3.0, height, -9.0]));
            }
        }
    }
    for bar in 0..44 {
        instances.push(Instance::at(3, 2, [1.6 + 0.09 * bar as f32, 0.5, -4.0]));
    }
    World {
        meshes: vec![
            Mesh::cuboid([60.0, 0.1, 60.0]),
            Mesh::cuboid([0.06, 2.0, 0.06]),
            Mesh::cuboid([3.0, 0.006, 0.006]),
            Mesh::cuboid([0.012, 0.5, 0.012]),
            Mesh::cuboid([2.0, 1.5, 2.0]),
            Mesh::cuboid([0.3, 0.02, 0.3]),
        ],
        materials: vec![
            paint([0.10, 0.13, 0.05], 0.95),
            paint([0.65, 0.62, 0.55], 0.7),
            paint([0.12, 0.12, 0.14], 0.4),
            paint([0.03, 0.03, 0.03], 0.6),
            paint([0.45, 0.20, 0.13], 0.8),
        ],
        instances,
        ..World::default()
    }
}

/// A ball with stripes as a glTF file, so that one sees whether its surface stays sharp.
fn striped(color: [f32; 3]) -> Result<Model, String> {
    let ball = Mesh::sphere(0.35, 32);
    let mut bin: Vec<u8> = Vec::new();
    let floats = |bin: &mut Vec<u8>, all: Vec<f32>| {
        let from = bin.len();
        bin.extend(all.iter().flat_map(|v| v.to_le_bytes()));
        format!(
            r#"{{"buffer":0,"byteOffset":{from},"byteLength":{}}}"#,
            all.len() * 4
        )
    };
    let corners = &ball.vertices;
    let stripes = |v: &Vertex| {
        let around = v.position[0].atan2(v.position[2]) * 16.0 / std::f32::consts::TAU;
        let light = if around.rem_euclid(2.0) < 1.0 {
            1.0
        } else {
            0.15
        };
        color.map(|c| c * light)
    };
    let views = [
        floats(&mut bin, corners.iter().flat_map(|v| v.position).collect()),
        floats(&mut bin, corners.iter().flat_map(|v| v.normal).collect()),
        floats(&mut bin, corners.iter().flat_map(stripes).collect()),
        {
            let from = bin.len();
            bin.extend(ball.indices.iter().flat_map(|i| i.to_le_bytes()));
            let len = ball.indices.len() * 4;
            format!(r#"{{"buffer":0,"byteOffset":{from},"byteLength":{len}}}"#)
        },
    ]
    .join(",");
    let (n, m) = (corners.len(), ball.indices.len());
    let text = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],
        "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"COLOR_0":2}},"indices":3,
        "material":0}}]}}],"materials":[{{"pbrMetallicRoughness":{{"metallicFactor":0,
        "roughnessFactor":0.5}}}}],"bufferViews":[{views}],"buffers":[{{"uri":"b","byteLength":{}}}],
        "accessors":[{{"bufferView":0,"componentType":5126,"type":"VEC3","count":{n},
        "min":[-0.35,-0.35,-0.35],"max":[0.35,0.35,0.35]}},
        {{"bufferView":1,"componentType":5126,"type":"VEC3","count":{n}}},
        {{"bufferView":2,"componentType":5126,"type":"VEC3","count":{n}}},
        {{"bufferView":3,"componentType":5125,"type":"SCALAR","count":{m}}}]}}"#,
        bin.len()
    );
    Model::from_gltf(text.as_bytes(), |_| Ok(bin.clone()))
}

fn placed(at: [f32; 3], turn: f32) -> Rows {
    let (s, c) = turn.sin_cos();
    [
        [c, 0.0, s, at[0]],
        [0.0, 1.0, 0.0, at[1]],
        [-s, 0.0, c, at[2]],
    ]
}

struct Plants {
    level: [StandLevel; 1],
    flat: ModelId,
    patch: StandPatch,
}

fn plants(scene: &mut SceneCapture, folder: &Path) -> Result<Vec<Plants>, Box<dyn Error>> {
    // Which, how many, where they start, how far apart, and how much they sway.
    let kinds = [
        ("birch", 5, [-5.0, -7.0], [4.1, 0.6], 1.2),
        ("pine", 6, [-14.0, -26.0], [6.0, 1.0], 0.8),
        ("fern_low", 9, [-3.6, -2.6], [0.9, 0.25], 0.6),
        ("bush", 3, [3.4, -6.0], [2.2, 0.5], 0.8),
    ];
    let mut out = Vec::new();
    for (seed, (name, count, from, step, sway)) in (1..).zip(kinds) {
        let bytes = std::fs::read(folder.join(name).with_extension("glb"))?;
        let model = Model::from_gltf(&bytes, |_| Err("no other files".into()))?;
        let copies: Vec<StandCopy> = (0..count)
            .map(|i| StandCopy {
                place: placed(
                    [
                        from[0] + step[0] * i as f32,
                        0.0,
                        from[1] + step[1] * (luck(i, seed) - 0.5) * 6.0,
                    ],
                    luck(i, seed + 9) * 6.0,
                ),
                tint: [1.0; 3],
                sway,
                luck: luck(i, seed + 20),
            })
            .collect();
        let flat = model.impostor();
        let renderer = scene.renderer_mut();
        out.push(Plants {
            level: [StandLevel {
                model: renderer.add_model(&model)?,
                from: 60.0,
            }],
            flat: renderer.add_model(&flat)?,
            patch: StandPatch::new(&copies, model.bounds())?,
        });
    }
    Ok(out)
}

fn grass() -> Result<Meadow, String> {
    let blades: Vec<Blade> = (0..14_000)
        .map(|i| {
            let shade = 0.6 + 0.6 * luck(i, 3);
            Blade {
                root: [-9.0 + 18.0 * luck(i, 1), 0.0, -12.0 + 11.0 * luck(i, 2)],
                yaw: luck(i, 4) * 6.3,
                height: 0.12 + 0.3 * luck(i, 5),
                lean: luck(i, 6) * 2.0 - 1.0,
                color: [0.13 * shade, 0.25 * shade, 0.05 * shade],
            }
        })
        .collect();
    Meadow::new(&blades, 60.0, 0.8)
}

struct Stage {
    plants: Vec<Plants>,
    meadow: Meadow,
    balls: [ModelId; 2],
    environment: Environment,
}

impl Stage {
    fn camera(clip: Clip, t: f32) -> Camera {
        let (eye, turn) = match clip {
            Clip::Still | Clip::Fast => ([0.3, 1.6, 3.0], 0.0),
            Clip::Slow => ([0.3 + 0.12 * t, 1.6, 3.0], 0.03 * t),
            Clip::Walk => (
                [0.3 + 0.3 * t, 1.6 + 0.03 * (t * 11.0).sin(), 3.0 - 1.6 * t],
                0.5 * (t * 2.2).sin(),
            ),
            Clip::Chase => ([0.3 + 3.0 * t, 1.6, 3.0], 0.0),
        };
        Camera {
            eye,
            forward: [turn.sin(), -0.06, -turn.cos()],
            up: [0.0, 1.0, 0.0],
            fov_y: 1.0,
            near: 0.1,
            parallel: None,
        }
    }

    /// Hands picture `i` of a clip to `with`.
    fn show<T>(&self, clip: Clip, i: usize, with: impl FnOnce(&Frame) -> T) -> T {
        let t = i as f32 * STEP;
        let stands: Vec<Stand> = (self.plants.iter())
            .map(|p| Stand {
                patch: &p.patch,
                levels: &p.level,
                flat: Some(p.flat),
                dresses: &[],
                reach: 200.0,
                shadows: true,
            })
            .collect();
        let moves = matches!(clip, Clip::Fast | Clip::Chase);
        let across = if moves { t } else { 0.3 };
        let ball = |model, at, turn, key| Placed {
            key,
            ..Placed::new(model, placed(at, turn))
        };
        let models = [
            ball(
                self.balls[0],
                [-2.6 + 7.0 * across, 1.3, -1.0],
                3.0 * across,
                1,
            ),
            ball(self.balls[1], [3.0 - 3.0 * across, 2.4, -5.0], 0.0, 2),
            ball(self.balls[1], [-0.6, 0.36, -0.4], 2.0 * across, 3),
        ];
        let puffs: Vec<Particle> = (0..24)
            .map(|k| {
                let age = (luck(k, 40) + t * 0.8).fract();
                Particle {
                    position: [
                        1.2 + 0.5 * (luck(k, 41) - 0.5) * age,
                        0.1 + 1.8 * age,
                        -1.6 + 0.3 * luck(k, 42),
                    ],
                    size: 0.05 + 0.25 * age,
                    color: [0.6, 0.6, 0.62, 0.35 * (1.0 - age)],
                    ..Particle::default()
                }
            })
            .collect();
        let sparks: Vec<Particle> = (0..30)
            .map(|k| {
                let age = (luck(k, 50) + t * 1.7).fract();
                Particle {
                    position: [
                        -1.5 + 1.6 * (luck(k, 51) - 0.5) * age,
                        0.2 + 2.2 * age - 1.6 * age * age,
                        -0.8 + 0.6 * (luck(k, 52) - 0.5) * age,
                    ],
                    size: 0.02,
                    color: [9.0, 4.0, 1.0, 1.0],
                    ..Particle::default()
                }
            })
            .collect();
        let particles = [
            ParticleBatch {
                particles: &puffs,
                look: ParticleLook::default(),
                bounds: ([1.2, 1.1, -1.4], 1.6),
            },
            ParticleBatch {
                particles: &sparks,
                look: ParticleLook {
                    blend: Blend::Add,
                    ..ParticleLook::default()
                },
                bounds: ([-1.5, 0.8, -0.8], 1.6),
            },
        ];
        with(&Frame {
            time: 2.0 + t,
            cut: i == 0,
            models: &models,
            stands: &stands,
            meadows: &[&self.meadow],
            particles: &particles,
            ..Frame::new(Self::camera(clip, t), self.environment)
        })
    }
}

fn light(v: u8) -> f32 {
    let v = f32::from(v) / 255.0;
    if v <= 0.040_45 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// The mean light of each two by two pixels.
fn halved(image: &CapturedImage, table: &[f32; 256]) -> Vec<u8> {
    let (w, h) = (image.width as usize / 2, image.height as usize / 2);
    let mut out = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        for x in 0..w {
            for k in 0..3 {
                let at = |dx: usize, dy: usize| {
                    let texel = (y * 2 + dy) * w * 2 + x * 2 + dx;
                    table[usize::from(image.rgba[texel * 4 + k])]
                };
                let sum = at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1);
                out.push(shown(sum * 0.25));
            }
        }
    }
    out
}

fn shown(v: f32) -> u8 {
    let v = if v <= 0.003_130_8 {
        v * 12.92
    } else {
        1.055 * v.powf(1.0 / 2.4) - 0.055
    };
    (v * 255.0).round() as u8
}

fn rgb(image: &CapturedImage) -> Vec<u8> {
    let texels = image.rgba.as_chunks::<4>().0;
    texels.iter().flat_map(|p| [p[0], p[1], p[2]]).collect()
}

fn save(path: &Path, (w, h): (u32, u32), rgb: &[u8]) -> Result<(), Box<dyn Error>> {
    let texels = rgb.as_chunks::<3>().0;
    let rgba: Vec<u8> = (texels.iter().flat_map(|p| [p[0], p[1], p[2], 255])).collect();
    Ok(std::fs::write(
        path,
        mediaio::png::export_rgba_png_bytes(w, h, &rgba)?,
    )?)
}

#[derive(Default)]
struct Score {
    error: f64,
    flicker: f64,
    trail: (f64, u64),
    count: u64,
}

impl Score {
    /// `now` and `was` are pairs of a picture and its reference, and `before` is a reference from
    /// a few pictures ago.
    fn add(&mut self, now: [&[u8]; 2], was: [&[u8]; 2], before: &[u8]) {
        for i in 0..now[0].len() {
            let [a, r] = now.map(|p| f64::from(p[i]));
            let [b, s] = was.map(|p| f64::from(p[i]));
            self.error += (a - r) * (a - r);
            let off = (a - b) - (r - s);
            self.flicker += off * off;
            if (s - r).abs() > 24.0 || (f64::from(before[i]) - r).abs() > 24.0 {
                self.trail.0 += (a - r) * (a - r);
                self.trail.1 += 1;
            }
            self.count += 1;
        }
    }

    fn print(&self) -> String {
        let root = |sum: f64, n: u64| (sum / n.max(1) as f64).sqrt();
        format!(
            "error {:5.2}  flicker {:5.2}  trail {:5.2}",
            root(self.error, self.count),
            root(self.flicker, self.count),
            root(self.trail.0, self.trail.1)
        )
    }
}

fn middle(samples: &mut [f64]) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples.get(samples.len() / 2).copied().unwrap_or(f64::NAN)
}

/// Four rounds of every way, each with half a second of rest.
fn time(
    scene: &mut SceneCapture,
    stage: &Stage,
    ways: &[(&String, Quality, f32)],
    size: (u32, u32),
) -> Result<(), Box<dyn Error>> {
    let mut all = vec![vec![Vec::new(); GpuTimes::PARTS.len() + 1]; ways.len()];
    scene.renderer_mut().set_stills(false);
    for _ in 0..4 {
        for ((_, quality, scale), all) in ways.iter().zip(&mut all) {
            scene.renderer_mut().set_scale(*scale);
            scene.renderer_mut().set_quality(*quality);
            let begun = Instant::now();
            for i in 0..LONG {
                stage.show(Clip::Walk, i, |frame| scene.draw(frame, size.0, size.1))?;
                let times = scene.renderer_mut().take_gpu_times();
                // The first ones still belong to the way before, or make their targets.
                if let Some(times) = times.filter(|_| i >= 8) {
                    all[0].push(times.total_ms);
                    for (samples, ms) in all[1..].iter_mut().zip(times.part_ms) {
                        samples.push(ms);
                    }
                }
            }
            gpu::wait_idle(&scene.renderer().context().device);
            std::thread::sleep(begun.elapsed().min(Duration::from_millis(500)));
        }
    }
    print!("{:20}", "ms");
    ways.iter().for_each(|(way, ..)| print!("{way:>15}"));
    println!();
    let names = std::iter::once(&"all of it").chain(&GpuTimes::PARTS);
    for (row, name) in names.enumerate() {
        let mut line: Vec<f64> = all.iter_mut().map(|all| middle(&mut all[row])).collect();
        if line.iter().any(|ms| *ms > 0.0) {
            print!("{name:20}");
            line.drain(..).for_each(|ms| print!("{ms:15.2}"));
            println!();
        }
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let folder = args.next().ok_or("which folder has the plants?")?;
    let (mut out, mut only, mut ways) = (None, String::new(), Vec::new());
    let (mut size, mut timed) = (None, false);
    while let Some(word) = args.next() {
        let mut next = || args.next().ok_or(format!("{word} needs something"));
        match word.as_str() {
            "--pictures" => out = Some(next()?),
            "--only" => only = next()?,
            "--time" => timed = true,
            "--size" => {
                let words = next()?;
                let (w, h) = words.split_once('x').ok_or("a size is like 960x540")?;
                size = Some((w.parse()?, h.parse()?));
            }
            way => {
                let (name, scale) = way.split_once('@').ok_or("a way is like temporal@0.6")?;
                let smoothing = match name {
                    "temporal" => Smoothing::Temporal,
                    "samples" => Smoothing::Samples,
                    _ => return Err("temporal or samples?".into()),
                };
                ways.push((way.to_owned(), smoothing, scale.parse::<f32>()?));
            }
        }
    }
    let size = size.unwrap_or(if timed { (1920, 1080) } else { (960, 540) });
    let table: [f32; 256] = std::array::from_fn(|i| light(i as u8));
    let ctx = SceneCapture::new()?.renderer().context().clone();
    let mut scene = SceneCapture::with_context(ctx, Detail::Compact)?;
    scene.load(&field())?;
    let mut environment = Environment::default();
    environment.sun.direction = [0.55, 0.62, 0.45];
    environment.sun.shadow_distance = 60.0;
    let stage = Stage {
        plants: plants(&mut scene, Path::new(&folder))?,
        meadow: grass()?,
        balls: [
            scene
                .renderer_mut()
                .add_model(&striped([0.9, 0.35, 0.1])?)?,
            scene
                .renderer_mut()
                .add_model(&striped([0.2, 0.45, 0.9])?)?,
        ],
        environment,
    };
    // Bloom is a share of the picture and would differ between sizes.
    let quality = |smoothing| Quality {
        smoothing,
        bloom: false,
        // The reference has more pixels, for which it would take finer versions.
        models: 0,
        ..Quality::HIGH
    };
    if timed {
        let ways = ways.iter();
        let ways = ways.map(|(way, smoothing, scale)| (way, quality(*smoothing), *scale));
        return time(&mut scene, &stage, &ways.collect::<Vec<_>>(), size);
    }
    for (name, clip) in CLIPS {
        if !only.is_empty() && !only.split(',').any(|word| word == name) {
            continue;
        }
        println!("{name}");
        let renderer = scene.renderer_mut();
        renderer.set_stills(true);
        renderer.set_scale(1.0);
        renderer.set_quality(quality(Smoothing::Samples));
        let mut wanted = Vec::new();
        for i in 0..LONG {
            let draw = |frame: &Frame| scene.capture(frame, size.0 * 2, size.1 * 2);
            wanted.push(halved(&stage.show(clip, i, draw)?, &table));
        }
        let save_at = |way: &str, i: usize, rgb: &[u8]| match &out {
            Some(out) => {
                let file = format!("{name}-{way}-{i:02}.png");
                save(&Path::new(out).join(file), size, rgb)
            }
            None => Ok(()),
        };
        let shown = [EARLY + 8, LONG - 1];
        for i in shown {
            save_at("reference", i, &wanted[i])?;
        }
        for (way, smoothing, scale) in &ways {
            let renderer = scene.renderer_mut();
            renderer.set_stills(false);
            renderer.set_scale(*scale);
            renderer.set_quality(quality(*smoothing));
            let (mut score, mut last, mut card) = (Score::default(), Vec::new(), Vec::new());
            let begun = Instant::now();
            for i in 0..LONG {
                let draw = |frame: &Frame| scene.capture(frame, size.0, size.1);
                let now = rgb(&stage.show(clip, i, draw)?);
                if i >= EARLY {
                    let was = &wanted[i - 1];
                    score.add([&now, &wanted[i]], [&last, was], &wanted[i - 4]);
                }
                if shown.contains(&i) {
                    save_at(way, i, &now)?;
                }
                card.extend((scene.renderer_mut().take_gpu_times()).map(|times| times.total_ms));
                last = now;
            }
            println!("  {way:14} {}  {:5.2} ms", score.print(), middle(&mut card));
            std::thread::sleep(begun.elapsed().min(Duration::from_millis(500)));
        }
    }
    Ok(())
}
