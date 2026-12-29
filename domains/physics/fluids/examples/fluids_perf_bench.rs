//! Release performance benchmark for `domains/physics/fluids`.
//!
//! Covers the primary user-facing entry points:
//! 1. `fluids_sph_1250p_15steps`: 2D SPH dam-break (1250 particles, 4 workers) + continuity_metrics
//! 2. `fluids_smoke_24x32x24_10steps`: 3D SmokeSim step (MacCormack advection + 3D PCG pressure)
//! 3. `fluids_flip_48x32_15steps`: 2D FLIP dam-break (P2G/G2P + 2D PCG pressure)
//! 4. `fluids_levelset_48x48x48_redistance`: 3D LevelSet3 fast-sweeping redistance

use fluids::config::FluidsConfig;
use fluids::flip::FlipSim;
use fluids::levelset::LevelSet3;
use fluids::smoke::SmokeSim;
use fluids::sph::SphSim;
use std::hint::black_box;
use std::path::Path;
use std::time::Instant;

fn load_cfg() -> FluidsConfig {
    let mut cfg = FluidsConfig::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR")))
        .expect("load fluids config");
    cfg.max_workers = 4;
    cfg.max_cells = 500_000;
    cfg.max_particles = 100_000;
    cfg
}

fn run_sph() -> (f64, f64) {
    let cfg = load_cfg();
    // 0.5 x 0.4 block at spacing 0.0125 => 40 x 32 = 1280 particles
    let mut sim = SphSim::new_block(
        1.5, 0.8, 0.0, 0.5, 0.0, 0.4, 0.0125, 1000.0, 9.81, 20.0, true, &cfg,
    )
    .expect("sph");
    let t0 = Instant::now();
    for _ in 0..15 {
        sim.step(0.005, &cfg).expect("sph step");
    }
    let metrics = sim.continuity_metrics();
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let check = metrics.effective_volume + metrics.velocity_divergence_rms;
    black_box(check);
    (ms, check)
}

fn run_smoke() -> (f64, f64) {
    let cfg = load_cfg();
    let mut sim = SmokeSim::new(
        [24, 32, 24],
        0.05,
        true,
        300.0,
        0.1,
        0.02,
        true,
        &cfg,
    )
    .expect("smoke");
    sim.inject_sphere_source([0.6, 0.25, 0.6], 0.18, 1.0, 450.0, &cfg)
        .expect("inject");
    let t0 = Instant::now();
    for _ in 0..10 {
        sim.step(0.02, &cfg).expect("smoke step");
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let check = sim.total_density() + sim.density_centroid_y();
    black_box(check);
    (ms, check)
}

fn run_flip() -> (f64, f64) {
    let cfg = load_cfg();
    let mut sim = FlipSim::new_block(
        1.5, 1.0, 0.0, 0.6, 0.0, 0.6, 0.03125, 1000.0, 9.81, true, &cfg,
    )
    .expect("flip");
    let t0 = Instant::now();
    for _ in 0..15 {
        sim.step(0.01, &cfg).expect("flip step");
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let check = sim.front_x() + sim.pos.iter().map(|p| p[0] + p[1]).sum::<f64>();
    black_box(check);
    (ms, check)
}

fn run_levelset() -> (f64, f64) {
    let n = 48usize;
    let dx = 1.0 / n as f64;
    let mut ls = LevelSet3::sphere(n, n, n, dx, [0.0, 0.0, 0.0], [0.5, 0.5, 0.5], 0.3)
        .expect("sphere");
    let t0 = Instant::now();
    for _ in 0..2 {
        ls.redistance(4);
    }
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let check = ls.phi().iter().map(|v| v.abs()).sum::<f64>();
    black_box(check);
    (ms, check)
}

type CaseFn = fn() -> (f64, f64);

fn main() {
    let cases: [(&str, CaseFn); 4] = [
        ("fluids_sph_1280p_15steps", run_sph),
        ("fluids_smoke_24x32x24_10steps", run_smoke),
        ("fluids_flip_48x32_15steps", run_flip),
        ("fluids_levelset_48x48x48_redistance_x2", run_levelset),
    ];
    for (name, f) in cases {
        let (ms, check) = f();
        println!("{name}: {ms:.3} ms (check={check:.9e})");
    }
}
