//! Plays a crash-sim `gltf-replay 1` directory into binary PPM files.
//!
//! ```text
//! play_dir --dir <replay> --out <directory> [--width W] [--height H]
//! ```
//!
//! `--dir` holds `manifest.txt` and `frame_000000.gltf` onward. The player stops at the
//! manifest's `frames` count. `--out` receives `frame_000000.ppm` onward, written only
//! after every listed frame has drawn. The camera looks at the origin from `(4, 2, 6)`.
//! The manifest does not store a camera. Width and height default to 320 by 180.
//!
//! Exit 2 is a bad argument. Exit 1 is a directory that did not play. Exit 0 prints
//! `play_dir: ok frames=<n> dt=<dt> structure=<name> width=<w> height=<h>`.

use render::{play_gltf_directory, AntiAlias, Camera, GltfPlay, ImageLight, PbrLight, Vec3};
use std::path::PathBuf;

struct Args {
    dir: PathBuf,
    out: PathBuf,
    width: usize,
    height: usize,
}

fn parse_args() -> Result<Args, String> {
    let mut dir = None;
    let mut out = None;
    let mut width = 320usize;
    let mut height = 180usize;
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |name: &str| -> Result<String, String> {
            it.next().ok_or_else(|| format!("{name} needs a value"))
        };
        match arg.as_str() {
            "--dir" => dir = Some(PathBuf::from(value("--dir")?)),
            "--out" => out = Some(PathBuf::from(value("--out")?)),
            "--width" => {
                width = value("--width")?
                    .parse()
                    .map_err(|_| "--width needs a whole number".to_string())?
            }
            "--height" => {
                height = value("--height")?
                    .parse()
                    .map_err(|_| "--height needs a whole number".to_string())?
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    let dir =
        dir.ok_or("usage: play_dir --dir <replay> --out <directory> [--width W] [--height H]")?;
    let out =
        out.ok_or("usage: play_dir --dir <replay> --out <directory> [--width W] [--height H]")?;
    if width == 0 || height == 0 {
        return Err("width and height must be at least 1".into());
    }
    Ok(Args {
        dir,
        out,
        width,
        height,
    })
}

fn camera(width: usize, height: usize) -> Camera {
    let position = Vec3::new(4.0, 2.0, 6.0);
    let target = Vec3::new(0.0, 0.0, 0.0);
    let f = (target - position).normalize_recip();
    Camera {
        position,
        yaw: f.x.atan2(-f.z),
        pitch: f.y.asin(),
        fov_y: 45f32.to_radians(),
        aspect: width as f32 / height as f32,
        near: 0.05,
        far: 200.0,
        move_speed: 1.0,
        turn_speed: 1.0,
    }
}

fn fail(msg: &str, code: i32) -> ! {
    eprintln!("play_dir: {msg}");
    std::process::exit(code);
}

fn main() {
    let args = parse_args().unwrap_or_else(|e| fail(&e, 2));
    let cam = camera(args.width, args.height);
    let play = GltfPlay {
        camera: &cam,
        width: args.width,
        height: args.height,
        light: PbrLight {
            to_light: Vec3::new(-0.4, 1.0, 0.3),
            color: [5.0, 4.8, 4.4],
        },
        image: ImageLight::procedural(),
        shadow: None,
        pcf_radius: 0,
        background_srgb: 0x0020_2430,
        exposure: 1.0,
        aa: AntiAlias::None,
    };
    let played = play_gltf_directory(&args.dir, &play).unwrap_or_else(|e| fail(&e.to_string(), 1));
    if let Err(e) = std::fs::create_dir_all(&args.out) {
        fail(&format!("cannot create {}: {e}", args.out.display()), 1);
    }
    for (i, frame) in played.frames.iter().enumerate() {
        let path = args.out.join(format!("frame_{i:06}.ppm"));
        if let Err(e) = std::fs::write(&path, frame.to_ppm()) {
            fail(&format!("cannot write {}: {e}", path.display()), 1);
        }
    }
    println!(
        "play_dir: ok frames={} dt={} structure={} width={} height={}",
        played.frames.len(),
        played.manifest.dt,
        played.manifest.structure,
        args.width,
        args.height
    );
}
