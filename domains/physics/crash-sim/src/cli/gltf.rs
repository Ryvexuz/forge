//! `crash-sim gltf`: write one glTF 2.0 file per output step.

use crash_sim::gltf_export::{self, summary, write_gltf_replay, DEFAULT_BEAM_RADIUS};
use crash_sim::replay::parse_replay;
use crash_sim::{format, Body, Config, Sim};
use std::path::{Path, PathBuf};

const USAGE: &str = "\
crash-sim gltf --out <dir> (--duration <s> [--body <file.bsn>] [--dt <s>] [--substeps <n>] [--gravity <m/s^2>] [--drop-height <m>] [--no-tilt] | --replay <file.rpl> --body <file.bsn>) [--beams] [--radius <m>]
  writes frame_NNNNNN.gltf and manifest.txt. docs/GLTF.md";

struct Args {
    out: PathBuf,
    body: Option<PathBuf>,
    replay: Option<PathBuf>,
    duration: Option<f64>,
    dt: Option<f64>,
    substeps: Option<u32>,
    gravity: Option<f64>,
    drop_height: Option<f64>,
    no_tilt: bool,
    beams: bool,
    radius: Option<f64>,
}

pub fn run_gltf_cli(arguments: &[String]) -> i32 {
    match args(arguments).and_then(|opts| execute(&opts)) {
        Ok(text) => {
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            if let Err(e) = std::io::Write::write_all(&mut lock, text.as_bytes())
                .and_then(|()| std::io::Write::flush(&mut lock))
            {
                eprintln!("crash-sim gltf: cannot write output: {e}");
                return 1;
            }
            0
        }
        Err(error) => {
            eprintln!("crash-sim gltf: {error}");
            2
        }
    }
}

fn args(args: &[String]) -> Result<Args, String> {
    let mut out = None;
    let mut body = None;
    let mut replay = None;
    let mut duration = None;
    let mut dt = None;
    let mut substeps = None;
    let mut gravity = None;
    let mut drop_height = None;
    let mut no_tilt = false;
    let mut beams = false;
    let mut radius = None;
    let mut index = 0;
    while index < args.len() {
        let flag = &args[index];
        match flag.as_str() {
            "--no-tilt" => {
                if no_tilt {
                    return Err(format!("duplicate {flag}"));
                }
                no_tilt = true;
                index += 1;
            }
            "--beams" => {
                if beams {
                    return Err(format!("duplicate {flag}"));
                }
                beams = true;
                index += 1;
            }
            "--out" | "--body" | "--replay" | "--duration" | "--dt" | "--substeps"
            | "--gravity" | "--drop-height" | "--radius" => {
                let value = args.get(index + 1).filter(|v| {
                    !v.is_empty() && !v.starts_with("--") && !v.chars().any(char::is_control)
                });
                let Some(value) = value else {
                    return Err(format!("missing or invalid value for {flag}\n{USAGE}"));
                };
                match flag.as_str() {
                    "--out" => set_path(&mut out, flag, value)?,
                    "--body" => set_path(&mut body, flag, value)?,
                    "--replay" => set_path(&mut replay, flag, value)?,
                    "--duration" => duration = Some(number(flag, value)?),
                    "--dt" => dt = Some(number(flag, value)?),
                    "--substeps" => {
                        substeps = Some(parse_substeps(value)?);
                    }
                    "--gravity" => gravity = Some(number(flag, value)?),
                    "--drop-height" => drop_height = Some(number(flag, value)?),
                    "--radius" => radius = Some(number(flag, value)?),
                    _ => unreachable!(),
                }
                index += 2;
            }
            _ => return Err(format!("unknown gltf flag {flag:?}\n{USAGE}")),
        }
    }
    if out.is_none() {
        return Err(format!("missing --out\n{USAGE}"));
    }
    if replay.is_some() {
        if body.is_none() {
            return Err(format!(
                "a replay stores positions only; pass --body for the skin or the beams\n{USAGE}"
            ));
        }
        for (name, present) in [
            ("--duration", duration.is_some()),
            ("--dt", dt.is_some()),
            ("--substeps", substeps.is_some()),
            ("--gravity", gravity.is_some()),
            ("--drop-height", drop_height.is_some()),
            ("--no-tilt", no_tilt),
        ] {
            if present {
                return Err(format!(
                    "{name} applies to a run, and a replay already has its frames"
                ));
            }
        }
    } else if duration.is_none() {
        return Err(format!("missing --duration\n{USAGE}"));
    } else if body.is_some() && (drop_height.is_some() || no_tilt) {
        return Err(
            "--drop-height and --no-tilt apply to the starter cube, and this run has --body".into(),
        );
    }
    Ok(Args {
        out: out.unwrap(),
        body,
        replay,
        duration,
        dt,
        substeps,
        gravity,
        drop_height,
        no_tilt,
        beams,
        radius,
    })
}

fn set_path(slot: &mut Option<PathBuf>, flag: &str, value: &str) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!("duplicate {flag}"));
    }
    *slot = Some(PathBuf::from(value));
    Ok(())
}

fn number(flag: &str, value: &str) -> Result<f64, String> {
    value
        .parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .ok_or_else(|| format!("{flag} {value:?} is not a finite number"))
}

fn parse_substeps(value: &str) -> Result<u32, String> {
    value
        .parse::<u32>()
        .ok()
        .filter(|n| *n >= 1)
        .ok_or_else(|| format!("--substeps {value:?} must be an integer >= 1"))
}

fn execute(opts: &Args) -> Result<String, String> {
    let radius = opts.radius.unwrap_or(DEFAULT_BEAM_RADIUS);
    let replay = if let Some(path) = &opts.replay {
        let body = load_body(opts.body.as_ref().unwrap())?;
        let text = read_text(path)?;
        let recorded = parse_replay(&text)?;
        gltf_export::export_replay(&recorded, &body, opts.beams, radius)?
    } else {
        let mut cfg = Config {
            duration: opts.duration.unwrap(),
            ..Default::default()
        };
        if let Some(dt) = opts.dt {
            cfg.dt = dt;
        }
        if let Some(n) = opts.substeps {
            cfg.substeps = n;
        }
        if let Some(g) = opts.gravity {
            cfg.gravity = g;
        }
        if let Some(h) = opts.drop_height {
            cfg.drop_height = h;
        }
        if opts.no_tilt {
            cfg.tilt = false;
        }
        let sim = match &opts.body {
            Some(path) => {
                let body = load_body(path)?;
                if body.wheels.is_empty() {
                    Sim::from_body(cfg, &body)?
                } else {
                    Sim::from_car(cfg, &body)?
                }
            }
            None => {
                cfg.validate()?;
                Sim::new(cfg)
            }
        };
        gltf_export::export_sim(sim.into(), opts.beams, radius)?
    };
    write_gltf_replay(&opts.out, &replay)?;
    Ok(summary(&replay))
}

fn load_body(path: &Path) -> Result<Body, String> {
    let text = read_text(path)?;
    format::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn read_text(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}
