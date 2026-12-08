use std::fs;
use std::path::PathBuf;

use fem::{cantilever_fundamental_omega1, solve_cantilever_beam, FemConfig};

fn main() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = FemConfig::load_from_crate_dir(&crate_dir).expect("load config");
    let (l, e, i_z, p, rho_a) = (2.0_f64, 210e9_f64, 4.0e-6_f64, -1200.0_f64, 5.0_f64);
    let dofs = solve_cantilever_beam(l, e, i_z, p, 24, &cfg).expect("beam");
    let w_tip = dofs[2 * 24];
    let analytic = p * l * l * l / (3.0 * e * i_z);
    let err_pct = ((w_tip - analytic) / analytic).abs() * 100.0;

    let omega1 = cantilever_fundamental_omega1(l, e, i_z, rho_a, 16).expect("modal");
    let out_dir = crate_dir.join("..").join("..").join("..").join("..").join("scratch").join(&cfg.artifact_subdir);
    fs::create_dir_all(&out_dir).expect("mkdir");
    fs::write(
        out_dir.join("fem_report.txt"),
        format!("run_id={}\ntip_w={w_tip:.9e}\nanalytic={analytic:.9e}\nerr_pct={err_pct:.6}\nomega1={omega1:.6}\n", cfg.run_id),
    )
    .expect("write");

    println!("fem_check: ok tip_err_pct={err_pct:.6} omega1={omega1:.4}");
}
