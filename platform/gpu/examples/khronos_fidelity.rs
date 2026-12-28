//! Draws the scenarios of the Khronos glTF render fidelity set as its viewers do, for
//! comparison with their published pictures.
//!
//! Usage: `khronos_fidelity [--bounced] [--all-triangles] <set directory> <output directory> [part of a scenario name...]`.
//! The set directory holds `config.json`, `Models` and `environments`. Writes
//! `<scenario>.png`, twice the size of the scenario like the published pictures.
//!
//! The light of the surroundings goes through everything, as it does in those viewers that do not trace rays. With
//! `--bounced` surfaces block it and pass it on, as they do in games. Models are never made simpler with
//! `--all-triangles`.
use gpu::scene::{
    Backdrop, Camera, Environment, Frame, Model, Panorama, Placed, Quality, SceneCapture,
    Surrounded, Tone,
};
use mediaio::png::export_rgba_png_bytes;
use scene::json::{self, Value};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::time::Duration;

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Frames in which light finds its way.
const LEARNING: u32 = 500;

fn main() -> Result<()> {
    let mut args: Vec<_> = std::env::args_os().skip(1).collect();
    let mut flag = |name: &str| {
        let before = args.len();
        args.retain(|arg| arg != name);
        args.len() < before
    };
    let (bounced, whole) = (flag("--bounced"), flag("--all-triangles"));
    let mut args = args.into_iter();
    let mut path = |what| args.next().map(PathBuf::from).ok_or(what);
    let set = path("expected the directory of the set")?;
    let out = path("expected an output directory")?;
    let only: Vec<String> = args.map(|a| a.to_string_lossy().into_owned()).collect();
    std::fs::create_dir_all(&out)?;
    let config = json::read(&std::fs::read_to_string(set.join("config.json"))?)
        .map_err(|e| format!("config.json: {e:?}"))?;
    let Some(Value::Array(scenarios)) = field(&config, "scenarios") else {
        return Err("config.json has no scenarios".into());
    };
    let mut scene = SceneCapture::new()?;
    let adapter = scene.renderer().context().adapter_info.name.clone();
    gpu::require_named_adapter(&adapter)?;
    if whole {
        let quality = Quality {
            models: 0,
            ..Quality::default()
        };
        scene.renderer_mut().set_quality(quality);
    }
    println!("Adapter: {adapter}");
    let mut light = PathBuf::new();
    let mut failed = 0;
    for scenario in scenarios {
        let name = text(scenario, "name").ok_or("a scenario has no name")?;
        let model = local(&set, text(scenario, "model").unwrap_or_default());
        let wanted = only.is_empty() || only.iter().any(|part| name.contains(part.as_str()));
        if !wanted || !model.is_file() {
            continue;
        }
        match draw(&mut scene, scenario, (&set, &model), &mut light, bounced) {
            Ok((png, note)) => {
                std::fs::write(out.join(format!("{name}.png")), png)?;
                println!("{name}: {note}");
            }
            Err(e) => {
                failed += 1;
                println!("{name}: FAILED {e}");
            }
        }
        // Leaves the graphics card to others about half of the time.
        std::thread::sleep(Duration::from_millis(60));
    }
    if failed > 0 {
        return Err(format!("{failed} scenarios failed").into());
    }
    Ok(())
}

fn draw(
    scene: &mut SceneCapture,
    scenario: &Value,
    (set, model): (&Path, &Path),
    light: &mut PathBuf,
    bounced: bool,
) -> Result<(Vec<u8>, String)> {
    let lighting = text(scenario, "lighting").unwrap_or("environments/lightroom_14b.hdr");
    let lighting = local(set, lighting);
    if *light != lighting {
        let bytes = std::fs::read(&lighting).map_err(|e| format!("{lighting:?}: {e}"))?;
        let panorama = Panorama::from_file(&bytes)?;
        scene.renderer_mut().set_panorama(Some(&panorama))?;
        *light = lighting;
    }
    let folder = model.parent().unwrap_or(Path::new("."));
    let read = |uri: &str| std::fs::read(folder.join(uri)).map_err(|e| e.to_string());
    let model = Model::from_gltf(&std::fs::read(model)?, read)?;
    let (_, size) = model.bounds();

    let of = |group: &str, name: &str, default: f64| {
        let group = field(scenario, group);
        match group.and_then(|g| field(g, name)) {
            Some(Value::Number(n)) => *n,
            _ => default,
        }
    };
    let width = 2 * of("dimensions", "width", 768.0) as u32;
    let height = 2 * of("dimensions", "height", 768.0) as u32;
    let radius = of("orbit", "radius", 1.0);
    let (st, ct) = of("orbit", "theta", 0.0).to_radians().sin_cos();
    let (sp, cp) = of("orbit", "phi", 90.0).to_radians().sin_cos();
    let away = [sp * st, cp, sp * ct];
    let target = ["x", "y", "z"].map(|k| of("target", k, 0.0));
    let camera = Camera {
        eye: std::array::from_fn(|k| (target[k] + radius * away[k]) as f32),
        forward: away.map(|v| -v as f32),
        up: [(-cp * st) as f32, sp as f32, (-cp * ct) as f32],
        fov_y: 45.0_f32.to_radians(),
        near: radius as f32 * 1e-3,
        parallel: None,
    };
    let mut environment = Environment::default();
    environment.sun.color = [0.0; 3];
    environment.sky.ambient = 1.0;
    environment.sky.panorama = Some(Surrounded::default());
    environment.fog.limit = 0.0;
    environment.post.tone = Tone::Film;
    environment.post.bloom = 0.0;
    if bounced {
        environment.bounce = 1.0;
        environment.mirrors = 1.0;
    } else {
        environment.post.occlusion = 0.0;
    }
    let id = scene.renderer_mut().add_model(&model)?;
    let here = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
    ];
    let models = [Placed::new(id, here)];
    let sky = matches!(field(scenario, "renderSkybox"), Some(Value::Bool(true)));
    let frame = Frame {
        models: &models,
        backdrop: if sky { Backdrop::Sky } else { Backdrop::Clear },
        ..Frame::new(camera, environment)
    };
    // Light needs some time to get everywhere, and that does not depend on the size of the picture.
    for _ in 0..if bounced { LEARNING } else { 0 } {
        scene.capture(&frame, width / 8, height / 8)?;
    }
    let image = scene.capture(&frame, width, height);
    scene.renderer_mut().remove_model(id);
    let png = export_rgba_png_bytes(width, height, &image?.rgba)?;
    let stats = scene.renderer().stats();
    let times = scene.renderer_mut().take_gpu_times();
    let ms = times.map_or(0.0, |t| t.total_ms);
    let note = format!(
        "{width}x{height}, radius {size:.3}, {} triangles, {} draws, GPU {ms:.1} ms",
        stats.triangles, stats.draws
    );
    Ok((png, note))
}

fn field<'a>(value: &'a Value, name: &str) -> Option<&'a Value> {
    match value {
        Value::Object(fields) => fields.iter().find(|(k, _)| k == name).map(|(_, v)| v),
        _ => None,
    }
}

fn text<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    match field(value, name) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}

/// Where a path of the original repository lies in the set.
fn local(set: &Path, path: &str) -> PathBuf {
    let from = ["Models/", "environments/"];
    let start = from.iter().filter_map(|part| path.find(part)).min();
    set.join(&path[start.unwrap_or(0)..])
}
