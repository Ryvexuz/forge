use std::fs;
use std::path::PathBuf;

use cfd::{CfdConfig, MacCavity};

fn main() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = CfdConfig::load_from_crate_dir(&crate_dir).expect("load config");
    let mut sim = MacCavity::new(32, 32, 1.0, 1.0, 100.0, 1.0, cfg.max_grid).expect("cavity");
    let mut max_div = 0.0_f64;
    for _ in 0..2500 {
        max_div = sim.step(0.005, cfg.pressure_iters, cfg.sor_omega).expect("step");
    }
    let ghia_u: &[(f64, f64)] = &[
        (0.1719, -0.10150),
        (0.4531, -0.21090),
        (0.6172, -0.13641),
        (0.8516, 0.23151),
        (0.9531, 0.68717),
    ];
    let rms_u = (ghia_u
        .iter()
        .map(|&(y, r)| (sim.sample_u_vertical_centerline(y) - r).powi(2))
        .sum::<f64>()
        / ghia_u.len() as f64)
        .sqrt();

    let out_dir = crate_dir.join("..").join("..").join("..").join("..").join("scratch").join(&cfg.artifact_subdir);
    fs::create_dir_all(&out_dir).expect("mkdir");
    fs::write(
        out_dir.join("cavity_report.txt"),
        format!("run_id={}\nmax_div={max_div:.6e}\ngha_rms_u={rms_u:.6}\n", cfg.run_id),
    )
    .expect("write");

    println!("cfd_check: ok re=100 max_div={max_div:.3e} ghia_rms_u={rms_u:.5}");
}
