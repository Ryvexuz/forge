//! `crash-sim pipeline`: extrude a nose, crash the car, render it, write an MP4.
//!
//! One command for the stage 12 pass. The picture is the viewport (`replay::Camera`),
//! because the stage 4 rasterizer is not in this repo. docs/STAGE12.md.

use crash_sim::pipeline::{self, Report};
use crash_sim::replay::Camera;
use crash_sim::vec3::Vec3;
use crash_sim::Config;
use std::fs;
use std::path::PathBuf;

const USAGE: &str = "\
crash-sim pipeline --body <file.bsn> --out <dir> --steps <n> --extrude <m> --fps <n> [--dt <s>] [--substeps <n>] [--gravity <m/s^2>] [--width <px>] [--height <px>]
  models the nose, runs that body, renders each step and writes skin.bsm and crash.mp4. docs/STAGE12.md";

struct Args {
    body: PathBuf,
    out: PathBuf,
    steps: u32,
    extrude: f64,
    fps: u32,
    dt: Option<f64>,
    substeps: Option<u32>,
    gravity: Option<f64>,
    width: u32,
    height: u32,
}

pub fn run_pipeline_cli(arguments: &[String]) -> i32 {
    match args(arguments).and_then(|opts| execute(&opts)) {
        Ok(text) => {
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            if let Err(e) = std::io::Write::write_all(&mut lock, text.as_bytes())
                .and_then(|()| std::io::Write::flush(&mut lock))
            {
                eprintln!("crash-sim pipeline: cannot write output: {e}");
                return 1;
            }
            0
        }
        Err(error) => {
            eprintln!("crash-sim pipeline: {error}");
            eprintln!("{USAGE}");
            2
        }
    }
}

fn args(args: &[String]) -> Result<Args, String> {
    let mut body = None;
    let mut out = None;
    let mut steps = None;
    let mut extrude = None;
    let mut fps = None;
    let mut dt = None;
    let mut substeps = None;
    let mut gravity = None;
    let mut width = None;
    let mut height = None;
    let mut index = 0;
    while index < args.len() {
        let flag = &args[index];
        let value = |name: &str| -> Result<String, String> {
            let raw = args
                .get(index + 1)
                .ok_or_else(|| format!("{name} needs a value"))?;
            if raw.is_empty() || raw.starts_with("--") || raw.chars().any(char::is_control) {
                return Err(format!("{name} needs a value"));
            }
            Ok(raw.clone())
        };
        match flag.as_str() {
            "--body" => body = Some(once(body, flag, PathBuf::from(value(flag)?))?),
            "--out" => out = Some(once(out, flag, PathBuf::from(value(flag)?))?),
            "--steps" => steps = Some(once(steps, flag, parse_u32(&value(flag)?, flag)?)?),
            "--extrude" => extrude = Some(once(extrude, flag, parse_f64(&value(flag)?, flag)?)?),
            "--fps" => fps = Some(once(fps, flag, parse_u32(&value(flag)?, flag)?)?),
            "--dt" => dt = Some(once(dt, flag, parse_f64(&value(flag)?, flag)?)?),
            "--substeps" => substeps = Some(once(substeps, flag, parse_u32(&value(flag)?, flag)?)?),
            "--gravity" => gravity = Some(once(gravity, flag, parse_f64(&value(flag)?, flag)?)?),
            "--width" => width = Some(once(width, flag, parse_u32(&value(flag)?, flag)?)?),
            "--height" => height = Some(once(height, flag, parse_u32(&value(flag)?, flag)?)?),
            other => return Err(format!("unknown argument '{other}'")),
        }
        index += 2;
    }
    Ok(Args {
        body: body.ok_or("--body is required")?,
        out: out.ok_or("--out is required")?,
        steps: steps.ok_or("--steps is required")?,
        extrude: extrude.ok_or("--extrude is required")?,
        fps: fps.ok_or("--fps is required")?,
        dt,
        substeps,
        gravity,
        width: width.unwrap_or(64),
        height: height.unwrap_or(64),
    })
}

fn once<T>(slot: Option<T>, flag: &str, value: T) -> Result<T, String> {
    if slot.is_some() {
        Err(format!("duplicate {flag}"))
    } else {
        Ok(value)
    }
}

fn parse_f64(text: &str, flag: &str) -> Result<f64, String> {
    let v: f64 = text
        .parse()
        .map_err(|_| format!("{flag} needs a number, got '{text}'"))?;
    if v.is_finite() {
        Ok(v)
    } else {
        Err(format!("{flag} needs a finite number, got '{text}'"))
    }
}

fn parse_u32(text: &str, flag: &str) -> Result<u32, String> {
    text.parse()
        .map_err(|_| format!("{flag} needs an integer, got '{text}'"))
}

fn execute(opts: &Args) -> Result<String, String> {
    if opts.fps == 0 {
        return Err("--fps must be greater than 0".into());
    }
    let mut cfg = Config::default();
    cfg.duration = opts.steps as f64 * cfg.dt;
    cfg.tilt = false;
    cfg.drop_height = 0.0;
    if let Some(dt) = opts.dt {
        cfg.dt = dt;
    }
    if let Some(substeps) = opts.substeps {
        cfg.substeps = substeps;
    }
    if let Some(gravity) = opts.gravity {
        cfg.gravity = gravity;
    }
    let camera = Camera::new(
        Vec3::new(0.0, 1.2, 8.0),
        Vec3::new(0.5, 1.2, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        opts.width,
        opts.height,
        50.0,
    )?;
    let report = pipeline::run(&opts.body, cfg, opts.steps, &camera, opts.fps, opts.extrude)?;
    fs::create_dir_all(&opts.out).map_err(|e| format!("{}: {e}", opts.out.display()))?;
    let mesh = opts.out.join("skin.bsm");
    let mp4 = opts.out.join("crash.mp4");
    fs::write(&mesh, &report.mesh_text).map_err(|e| format!("{}: {e}", mesh.display()))?;
    fs::write(&mp4, &report.mp4).map_err(|e| format!("{}: {e}", mp4.display()))?;
    Ok(summary(&report))
}

fn summary(report: &Report) -> String {
    format!(
        "model_ms={:.3}\nsim_ms={:.3}\nrender_ms={:.3}\nencode_ms={:.3}\nsteps={}\nframes={}\nmp4_bytes={}\nnose_m={:.6}\nnose_nodes={}\n",
        report.model_ms,
        report.sim_ms,
        report.render_ms,
        report.encode_ms,
        report.steps,
        report.frames.len(),
        report.mp4.len(),
        report.nose_m,
        report.nose_nodes.len()
    )
}
