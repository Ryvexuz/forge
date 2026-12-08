use std::env;
use std::fs;
use std::path::PathBuf;
use std::process;

use scene::character::CharacterBundle;
use soft_body::{SoftBodyConfig, simulate_bundle};

struct CliArgs {
    input: PathBuf,
    output: PathBuf,
    steps: Option<usize>,
    dt: Option<f64>,
    substeps: Option<usize>,
    report: Option<PathBuf>,
}

fn parse_args() -> Result<CliArgs, String> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut steps: Option<usize> = None;
    let mut dt: Option<f64> = None;
    let mut substeps: Option<usize> = None;
    let mut report: Option<PathBuf> = None;

    let mut it = env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--in" => {
                let v = it.next().ok_or("--in requires a path")?;
                input = Some(PathBuf::from(v));
            }
            "--out" => {
                let v = it.next().ok_or("--out requires a path")?;
                output = Some(PathBuf::from(v));
            }
            "--steps" => {
                let v = it.next().ok_or("--steps requires an integer")?;
                let parsed = v
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --steps '{v}'"))?;
                steps = Some(parsed);
            }
            "--dt" => {
                let v = it.next().ok_or("--dt requires a float")?;
                let parsed = v.parse::<f64>().map_err(|_| format!("invalid --dt '{v}'"))?;
                dt = Some(parsed);
            }
            "--substeps" => {
                let v = it.next().ok_or("--substeps requires an integer")?;
                let parsed = v
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --substeps '{v}'"))?;
                substeps = Some(parsed);
            }
            "--report" => {
                let v = it.next().ok_or("--report requires a path")?;
                report = Some(PathBuf::from(v));
            }
            "--help" | "-h" => {
                eprintln!(
                    "Usage: soft_body_sim --in <in.bschar> --out <out.bschar> [--steps <N>] [--dt <DT>] [--substeps <S>] [--report <report.json>]"
                );
                process::exit(0);
            }
            other => {
                return Err(format!("unknown argument '{other}'"));
            }
        }
    }

    let input = input.ok_or("missing required --in <path>")?;
    let output = output.ok_or("missing required --out <path>")?;
    Ok(CliArgs {
        input,
        output,
        steps,
        dt,
        substeps,
        report,
    })
}

fn run() -> Result<(), String> {
    let args = parse_args()?;
    let mut cfg = SoftBodyConfig::default();
    if let Some(s) = args.steps {
        cfg.steps = s;
    }
    if let Some(dt) = args.dt {
        cfg.dt = dt;
    }
    if let Some(sub) = args.substeps {
        cfg.substeps = sub;
    }
    cfg.validate().map_err(|e| e.to_string())?;

    let mut bundle = CharacterBundle::load(&args.input).map_err(|e| e.to_string())?;
    let report = simulate_bundle(&mut bundle, &cfg).map_err(|e| e.to_string())?;
    bundle.save(&args.output).map_err(|e| e.to_string())?;

    if let Some(report_path) = args.report {
        if let Some(parent) = report_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        fs::write(&report_path, report.to_json()).map_err(|e| e.to_string())?;
    }

    println!(
        "soft_body_sim: panels={} cloth_skin_pen={:.6e} hair_skin_pen={:.6e} layer_inv={:.6e} joint_viol={:.6e} max_speed={:.6e} hash={}",
        report.per_panel.len(),
        report.max_cloth_skin_penetration_m,
        report.max_hair_skin_penetration_m,
        report.max_cloth_layer_inversion_m,
        report.max_joint_limit_violation_rad,
        report.max_vertex_speed,
        report.deterministic_hash,
    );

    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("soft_body_sim error: {err}");
        process::exit(1);
    }
}
