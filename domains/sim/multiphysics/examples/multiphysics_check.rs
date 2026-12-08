use std::fs;
use std::path::PathBuf;

use multiphysics::{
    solve_bimetallic_strip, timoshenko_bimetallic_tip_deflection, MultiPhysicsConfig,
};

fn main() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = MultiPhysicsConfig::load_from_crate_dir(&crate_dir).expect("load config");
    let (l, w, t1, t2, e1, e2, a1, a2, dt) = (0.20, 0.01, 0.001, 0.001, 200e9, 100e9, 12e-6, 24e-6, 80.0);
    let fem_tip = solve_bimetallic_strip(l, w, t1, t2, e1, e2, a1, a2, dt, 32, cfg.max_elems).expect("bimetallic");
    let analytic = timoshenko_bimetallic_tip_deflection(l, t1, t2, e1, e2, a1, a2, dt);
    let rel_err_pct = ((fem_tip.abs() - analytic.abs()) / analytic.abs()).abs() * 100.0;

    let out_dir = crate_dir.join("..").join("..").join("..").join("..").join("scratch").join(&cfg.artifact_subdir);
    fs::create_dir_all(&out_dir).expect("mkdir");
    fs::write(
        out_dir.join("multiphysics_report.txt"),
        format!("run_id={}\nfem_tip={fem_tip:.9e}\ntimoshenko={analytic:.9e}\nrel_err_pct={rel_err_pct:.6}\n", cfg.run_id),
    )
    .expect("write");

    println!("multiphysics_check: ok tip={fem_tip:.6e} timoshenko={analytic:.6e} rel_err_pct={rel_err_pct:.6}");
}
