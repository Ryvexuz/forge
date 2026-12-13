use cfd::{CfdConfig, measure_cavity};
use std::{env, fs, path::PathBuf, process::ExitCode};

fn validate() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args().skip(1).collect();
    let (grids, lid): (&[usize], f64) = match args.as_slice() {
        [] => (&[32, 40, 48], 1.0),
        [flag] if flag == "--bad-lid" => (&[32], 1.5),
        [flag] if flag == "--coarse" => (&[16], 1.0),
        _ => return Err("usage: cfd_check [--bad-lid|--coarse]".into()),
    };
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = CfdConfig::load_from_crate_dir(&dir)?;
    let mut report = format!(
        "run_id={}\nsor_iters={} omega={}\n",
        cfg.run_id, cfg.pressure_iters, cfg.sor_omega
    );
    let mut passed = true;
    for &n in grids {
        let case = measure_cavity(n, lid, &cfg)?;
        passed &= case.passes(&cfg);
        let row = format!(
            "{} passed={} u={:?} v={:?}",
            case,
            case.passes(&cfg),
            case.u,
            case.v
        );
        println!("cfd_check: {row}");
        report.push_str(&row);
        report.push('\n');
    }
    if !passed {
        return Err("cavity benchmark criteria failed".into());
    }
    let scratch = env::var_os("FORGE_SCRATCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join("../../../../../scratch"));
    let out = scratch.join(&cfg.artifact_subdir);
    fs::create_dir_all(&out)?;
    fs::write(out.join("cavity_report.txt"), report)?;
    println!("cfd_check: ok re=100 grids={grids:?}");
    Ok(())
}

fn main() -> ExitCode {
    if let Err(e) = validate() {
        eprintln!("cfd_check: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
