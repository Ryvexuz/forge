//! What the simpler versions of models save and how much of that one can see. Usage:
//! `model_levels MODEL.glb... [out=FOLDER]`.
//!
//! Every model is drawn at the distances where its versions take over, with and without them. With
//! `out` both pictures of every pair are written there, side by side.
use gpu::scene::{Camera, Environment, Frame, Model, Placed, Quality, SceneCapture};
use std::error::Error;
use std::path::Path;
use std::time::{Duration, Instant};

const SIZE: u32 = 512;

fn main() -> Result<(), Box<dyn Error>> {
    let mut out = None;
    let mut scene = SceneCapture::new()?;
    println!("Adapter: {}", scene.renderer().context().adapter_info.name);
    println!("model, making: allowed 1/100 px, pixels high, triangles of all, mean and most off");
    for file in std::env::args().skip(1) {
        if let Some(folder) = file.strip_prefix("out=") {
            std::fs::create_dir_all(folder)?;
            out = Some(folder.to_owned());
            continue;
        }
        let name = file.rsplit('/').next().unwrap_or(&file).to_owned();
        let beside = Path::new(&file).parent().unwrap_or(Path::new(""));
        let model = Model::from_gltf(&std::fs::read(&file)?, |other| {
            std::fs::read(beside.join(other)).map_err(|e| e.to_string())
        })?;
        let (center, radius) = model.bounds();
        let begin = Instant::now();
        let loaded = scene.renderer().loader().load(&model)?;
        let took = begin.elapsed().as_secs_f32() * 1e3;
        let versions = loaded.versions();
        println!("{name} {took:.1} ms");
        for (part, triangles) in &versions {
            println!("    {:.4} of the radius: {triangles}", part / radius);
        }
        drop(loaded);
        let id = scene.renderer_mut().add_model(&model)?;
        for allowed in [50, 100, 150, 250] {
            for (error, _) in &versions[1..] {
                // Just far enough for this one.
                let fov: f32 = 0.6;
                let pixels = 0.5 * SIZE as f32 / (0.5 * fov).tan();
                let away = error * pixels / (allowed as f32 / 100.0) * 1.02 + radius;
                let toward = [0.55, 0.35, 0.76];
                let camera = Camera {
                    eye: std::array::from_fn(|k| center[k] + toward[k] * away),
                    forward: toward.map(|v: f32| -v),
                    fov_y: fov,
                    near: (away * 0.01).min(0.1),
                    up: [0.0, 1.0, 0.0],
                    parallel: None,
                };
                let placed = [Placed::new(
                    id,
                    [
                        [1.0, 0.0, 0.0, 0.0],
                        [0.0, 1.0, 0.0, 0.0],
                        [0.0, 0.0, 1.0, 0.0],
                    ],
                )];
                let mut draw = |models| -> Result<_, Box<dyn Error>> {
                    scene.renderer_mut().set_quality(Quality {
                        models,
                        ..Quality::HIGH
                    });
                    let frame = Frame {
                        models: &placed,
                        ..Frame::new(camera, Environment::default())
                    };
                    let image = scene.capture(&frame, SIZE, SIZE)?;
                    Ok((image, scene.renderer().stats().triangles))
                };
                let (all, before) = draw(0)?;
                let (less, after) = draw(allowed)?;
                let off = (all.rgba.iter().zip(&less.rgba)).map(|(a, b)| a.abs_diff(*b));
                let high = 2.0 * radius * pixels / away;
                // Of the square around it.
                let area = (high * high).min((SIZE * SIZE) as f32) * 3.0;
                let mean = off.clone().map(f32::from).sum::<f32>() / area;
                let most = off.max().unwrap_or(0);
                println!("  {allowed:4} {high:6.0} {after:8} of {before:8} {mean:6.2} {most:4}");
                if let Some(out) = &out {
                    let row = SIZE as usize * 4;
                    let rows = all.rgba.chunks(row).zip(less.rgba.chunks(row));
                    let both: Vec<u8> = rows.flat_map(|(a, b)| [a, b].concat()).collect();
                    let png = mediaio::png::export_rgba_png_bytes(SIZE * 2, SIZE, &both)?;
                    std::fs::write(format!("{out}/{name}-{allowed}-{high:.0}.png"), png)?;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
        }
        scene.renderer_mut().remove_model(id);
    }
    Ok(())
}
