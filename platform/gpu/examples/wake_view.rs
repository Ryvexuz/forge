//! Pictures of what moving things leave behind in water, and what that costs on the graphics card.
//! Usage: `wake_view FOLDER [--only NAME] [--measure]`.
use gpu::scene::{
    Camera, Detail, Environment, Frame, GpuTimes, Instance, Material, Mesh, Quality, SceneCapture,
    Stir, Surface, Water, WaterShape, World,
};
use live_link::level_document::Waves;
use live_link::water::Swell;
use std::error::Error;
use std::path::Path;

const SIZE: (u32, u32) = (1920, 1080);
const STEP: f64 = 1.0 / 60.0;

fn paint(color: [f32; 3], roughness: f32) -> Material {
    let surface = Surface {
        base_color: color,
        roughness,
        ..Surface::default()
    };
    surface.into()
}

fn world() -> World {
    let bottom = Instance::at(0, 0, [0.0, -5.0, 0.0]).scaled([400.0, 0.5, 400.0]);
    let wall = Instance::at(0, 1, [0.0, 3.0, -130.0]).scaled([400.0, 12.0, 1.0]);
    World {
        meshes: vec![Mesh::cuboid([1.0; 3]), Mesh::sphere(1.0, 32)],
        materials: vec![
            paint([0.30, 0.26, 0.18], 0.95),
            paint([0.05, 0.09, 0.04], 0.9),
            paint([0.75, 0.72, 0.66], 0.5),
            paint([0.45, 0.28, 0.14], 0.8),
        ],
        instances: vec![bottom, wall],
        ..World::default()
    }
}

fn lake(time: f64) -> Water {
    let swell = Swell::new(&Waves {
        height: 0.06,
        length: 4.0,
        to: 160.0,
    });
    Water {
        shape: WaterShape::Lake {
            middle: [0.0; 3],
            right: [1.0, 0.0],
            half: [300.0; 2],
        },
        waves: swell.shown(time),
        time,
        flow: [0.0; 2],
        color: [0.012, 0.035, 0.04],
        clear: 3.5,
        foam: 0.35,
        at_eye: Some(0.0),
    }
}

/// Something that goes through the water: how large it is, where it is at the end, and how it goes there.
struct Thing {
    half: [f32; 3],
    end: [f32; 3],
    speed: [f32; 2],
    /// It falls from so many metres above, and is in the water for so many seconds at the end.
    falls: Option<f32>,
    mesh: u32,
}

impl Thing {
    fn at(&self, before_end: f32) -> [f32; 3] {
        let up = self.falls.map_or(0.0, |ago| {
            let since = ago - before_end;
            // It hits the water, goes under and comes up again.
            match since < 0.0 {
                true => 4.9 * since * (since - 1.2),
                false => -0.9 * (since * 5.0).sin() * (-since * 1.6).exp(),
            }
        });
        [
            self.end[0] - self.speed[0] * before_end,
            self.end[1] + up,
            self.end[2] - self.speed[1] * before_end,
        ]
    }

    fn shown(&self, id: u64, before_end: f32) -> (Instance, Stir) {
        let at = self.at(before_end);
        let long = self.speed[0].hypot(self.speed[1]);
        let ahead = match long > 0.0 {
            true => self.speed.map(|v| v / long),
            false => [0.0, 1.0],
        };
        let right = [ahead[1], -ahead[0]];
        let mut instance = Instance::at(self.mesh, if self.mesh == 0 { 3 } else { 2 }, at);
        for (row, k) in [(0, 0), (2, 1)] {
            instance.transform[row][0] = right[k];
            instance.transform[row][2] = ahead[k];
        }
        let instance = instance.scaled(self.half);
        let stir = Stir {
            id,
            at: [at[0], at[2]],
            right,
            half: [self.half[0], self.half[2]],
            tall: self.half[1] * 2.0,
            deep: self.half[1] - at[1],
        };
        (instance, stir)
    }
}

fn boat(end: [f32; 2], speed: [f32; 2]) -> Thing {
    Thing {
        half: [2.4, 0.75, 6.0],
        end: [end[0], 0.0, end[1]],
        speed,
        falls: None,
        mesh: 1,
    }
}

fn swimmer(end: [f32; 2], speed: [f32; 2]) -> Thing {
    Thing {
        half: [0.26, 0.26, 0.32],
        end: [end[0], -0.08, end[1]],
        speed,
        falls: None,
        mesh: 1,
    }
}

fn middle(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples.get(samples.len() / 2).copied().unwrap_or(f64::NAN)
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let folder = args.first().ok_or("a folder for the pictures")?;
    let only = args.iter().skip_while(|arg| *arg != "--only").nth(1);
    let measures = args.iter().any(|arg| arg == "--measure");
    std::fs::create_dir_all(folder)?;
    let context = SceneCapture::new()?.renderer().context().clone();
    gpu::require_named_adapter(&context.adapter_info.name)?;
    println!("{}", context.adapter_info.name);
    let mut scene = SceneCapture::with_context(context, Detail::Compact)?;
    scene.load(&world())?;
    scene.renderer_mut().set_quality(Quality::HIGH);
    let falls = |ago| Thing {
        half: [0.4; 3],
        end: [0.0, 0.1, 0.0],
        speed: [0.0; 2],
        falls: Some(ago),
        mesh: 0,
    };
    type Shot = (&'static str, [f32; 3], [f32; 3], Vec<Thing>);
    let shots: Vec<Shot> = vec![
        (
            "ferry",
            [-14.0, 2.6, 16.0],
            [6.0, 0.0, -14.0],
            vec![boat([-6.0, -6.0], [-2.6, 1.5])],
        ),
        (
            "ferry_high",
            [0.0, 34.0, 30.0],
            [2.0, 0.0, -4.0],
            vec![boat([-6.0, -6.0], [-3.0, 0.0])],
        ),
        (
            "ferry_far",
            [-20.0, 3.0, 70.0],
            [10.0, 0.0, -14.0],
            vec![boat([-6.0, -6.0], [-3.0, 0.0])],
        ),
        (
            "meet",
            [0.0, 14.0, 24.0],
            [0.0, 0.0, -4.0],
            vec![
                boat([-10.0, -4.0], [-3.0, 0.0]),
                boat([12.0, -8.0], [2.6, -1.5]),
            ],
        ),
        (
            "swimmer",
            [-3.0, 1.7, 5.0],
            [0.6, 0.0, 0.0],
            vec![swimmer([0.0, 0.0], [-1.2, 0.3])],
        ),
        ("crate", [-2.0, 1.8, 5.0], [0.0, 0.0, 0.0], vec![falls(0.7)]),
        (
            "crate_later",
            [-2.0, 1.8, 5.0],
            [0.0, 0.0, 0.0],
            vec![falls(2.0)],
        ),
    ];
    for (name, eye, to, things) in shots {
        if only.is_some_and(|only| only != name) {
            continue;
        }
        let camera = Camera::look_at(eye, to, 1.0);
        let env = Environment {
            mirrors: 1.0,
            ..Environment::default()
        };
        let steps = 60 * 20;
        let mut spent: Vec<[f64; 2]> = Vec::new();
        for step in (0..=steps).rev() {
            let before_end = f64::from(step) * STEP;
            let time = 100.0 - before_end;
            let all = things.iter().zip(1..);
            let all = all.map(|(thing, id)| thing.shown(id, before_end as f32));
            let (instances, stirs): (Vec<_>, Vec<_>) = all.unzip();
            let waters = [lake(time)];
            let frame = Frame {
                instances: &instances,
                waters: &waters,
                stirs: &stirs,
                time: time as f32,
                cut: step == steps,
                ..Frame::new(camera, env)
            };
            // Only the last ones have to be there in full.
            let size = if step > 60 { (320, 180) } else { SIZE };
            if step > 0 {
                scene.renderer_mut().take_gpu_times();
                scene.draw(&frame, size.0, size.1)?;
                if step % 8 == 0 {
                    gpu::wait_idle(&scene.renderer().context().device);
                    let times = scene.renderer_mut().take_gpu_times();
                    if let Some(times) = times.filter(|_| step <= 56) {
                        let water = GpuTimes::PARTS.iter().position(|part| *part == "water");
                        spent.push([
                            times.total_ms,
                            water.map_or(f64::NAN, |at| times.part_ms[at]),
                        ]);
                    }
                }
                continue;
            }
            let image = scene.capture(&frame, SIZE.0, SIZE.1)?;
            let png = mediaio::png::export_rgba_png_bytes(SIZE.0, SIZE.1, &image.rgba)?;
            std::fs::write(Path::new(&folder).join(format!("{name}.png")), png)?;
        }
        if measures {
            let of = |k: usize| middle(spent.iter().map(|times| times[k]).collect());
            println!("{name:12} total {:6.2}  water {:5.2}", of(0), of(1));
        }
    }
    Ok(())
}
