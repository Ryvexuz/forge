//! Release performance benchmark for `domains/sim/cfd`.
//!
//! Covers the primary user-facing entry points:
//! 1. `cfd_mac_cavity_64x64_50steps`: MacCavity lexicographic SOR step
//! 2. `cfd_mac_cavity_rb_64x64_50steps`: MacCavity red-black SOR (4 workers)
//! 3. `cfd_multigrid_256x256_x5`: 2D geometric multigrid Poisson solve (Dirichlet)
//! 4. `cfd_lbm_128x128_200steps`: D2Q9 TRT lattice Boltzmann with obstacle + body force
//! 5. `cfd_weno5_2048_100steps`: 1D WENO5-JS Burgers advection

use cfd::lattice_boltzmann::{Lattice, LbmConfig};
use cfd::multigrid::{Boundary, Grid2, MultigridConfig, solve as mg_solve};
use cfd::weno5::{Flux, Weno5Config, advance as weno_advance};
use cfd::MacCavity;
use std::f64::consts::PI;
use std::hint::black_box;
use std::time::Instant;

fn run_mac_cavity() -> (f64, String) {
    let mut cav = MacCavity::new(64, 64, 1.0, 1.0, 400.0, 1.0, 256).expect("cavity");
    let t0 = Instant::now();
    let mut last_div = 0.0;
    for _ in 0..50 {
        last_div = cav.step(0.002, 80, 1.7).expect("step");
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let sum: f64 = cav.u.iter().chain(&cav.v).map(|v| v.abs()).sum();
    black_box((sum, last_div));
    (ms, format!("{sum:.9e}"))
}

fn run_mac_cavity_rb() -> (f64, String) {
    let mut cav = MacCavity::new(64, 64, 1.0, 1.0, 400.0, 1.0, 256).expect("cavity");
    let t0 = Instant::now();
    let mut last_div = 0.0;
    for _ in 0..50 {
        last_div = cav.step_red_black(0.002, 80, 1.7, 4).expect("step_rb");
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let sum: f64 = cav.u.iter().chain(&cav.v).map(|v| v.abs()).sum();
    black_box((sum, last_div));
    (ms, format!("{sum:.9e}"))
}

fn run_multigrid() -> (f64, String) {
    let n = 256usize;
    let h = 1.0 / n as f64;
    let mut f = Grid2::new(n, n, h).expect("grid");
    for j in 0..n {
        let y = (j as f64 + 0.5) * h;
        for i in 0..n {
            let x = (i as f64 + 0.5) * h;
            let val = 2.0 * PI * PI * (PI * x).sin() * (PI * y).sin();
            f.set(i, j, val);
        }
    }
    let cfg = MultigridConfig::default();
    let t0 = Instant::now();
    let mut check = 0.0;
    for _ in 0..5 {
        let rep = mg_solve(&f, Boundary::Dirichlet(0.0), &cfg).expect("mg");
        check += rep.u.data.iter().sum::<f64>();
        black_box(rep);
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    (ms, format!("{check:.9e}"))
}

fn run_lbm() -> (f64, String) {
    let cfg = LbmConfig::new(128, 128, 0.7)
        .with_trt_magic()
        .with_body_force([1e-6, 0.0]);
    let mut lat = Lattice::new(cfg).expect("lbm");
    for y in 52..76 {
        for x in 32..56 {
            let dx = x as f64 - 44.0;
            let dy = y as f64 - 64.0;
            if dx * dx + dy * dy <= 100.0 {
                lat.set_solid(x, y).expect("solid");
            }
        }
    }
    lat.init_equilibrium(1.0, [0.0, 0.0]).expect("init");
    let t0 = Instant::now();
    lat.run(200).expect("lbm run");
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let hash = lat.state_hash();
    black_box(hash);
    (ms, format!("0x{hash:016x}"))
}

fn run_weno5() -> (f64, String) {
    let n = 2048usize;
    let dx = 1.0 / n as f64;
    let u0: Vec<f64> = (0..n)
        .map(|i| 0.5 + 0.4 * (2.0 * PI * (i as f64 + 0.5) * dx).sin())
        .collect();
    let cfg = Weno5Config::new(dx, 0.4);
    let t0 = Instant::now();
    let mut check = 0.0;
    for _ in 0..5 {
        let u = weno_advance(&u0, Flux::Burgers, &cfg, 0.05).expect("weno");
        check += u.iter().map(|v| v * v).sum::<f64>();
        black_box(u);
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    (ms, format!("{check:.9e}"))
}

type CaseFn = fn() -> (f64, String);

fn main() {
    let cases: [(&str, CaseFn); 5] = [
        ("cfd_mac_cavity_64x64_50steps", run_mac_cavity),
        ("cfd_mac_cavity_rb_64x64_50steps", run_mac_cavity_rb),
        ("cfd_multigrid_256x256_x5", run_multigrid),
        ("cfd_lbm_128x128_200steps", run_lbm),
        ("cfd_weno5_2048_x5", run_weno5),
    ];
    for (name, f) in cases {
        let (ms, check) = f();
        println!("{name}: {ms:.3} ms (check={check})");
    }
}
