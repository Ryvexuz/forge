//! Falsifiable `--release` benchmark harness (`M5b-2`) comparing:
//! 1. `SymplecticEuler`: `Serial` (AoS baseline) vs `SoA` vs `RcmSoA` vs `ParallelColored` (`ThreadPool`)
//!    across small (28 beams), medium (~1,500 beams), large (~10,000 beams), and XL (~50,000 beams).
//! 2. `ImplicitEuler`: `LinearSolver::Pcg` (`sparse.rs`) vs `LinearSolver::FaerCholesky` (`numerics::sparse`)
//!    across well-conditioned 500-DOF and stiff multi-scale 2,400–6,000-DOF meshes.

use crash_sim_core::solver::{BeamExecMode, Solver, State, SymplecticEuler};
use crash_sim_core::solver_implicit::{ImplicitEuler, LinearSolver, Tolerances};
use crash_sim_core::vec3::Vec3;
use crash_sim_core::{Beam, Config, Sim};
use std::time::Instant;

fn lattice(nx: usize, ny: usize, nz: usize, stiffness: f64, damping: f64) -> (Vec<Vec3>, Vec<Vec3>, Vec<Beam>, Vec<f64>) {
    let n = nx * ny * nz;
    let mut pos = Vec::with_capacity(n);
    let mut vel = Vec::with_capacity(n);
    let mut mass = vec![1.0; n];
    let idx = |ix: usize, iy: usize, iz: usize| (ix * ny + iy) * nz + iz;
    for ix in 0..nx {
        for iy in 0..ny {
            for iz in 0..nz {
                pos.push(Vec3::new(ix as f64 * 0.25, 2.0 + iy as f64 * 0.25, iz as f64 * 0.25));
                vel.push(Vec3::new(if ix == 0 { 4.0 } else { 0.0 }, 0.0, 0.0));
                mass[idx(ix, iy, iz)] = 1.0 + 0.25 * ((ix + 2 * iy + iz) % 5) as f64;
            }
        }
    }
    let mut beams = Vec::new();
    let mut add = |a: usize, b: usize, k_mult: f64| {
        let rest = (pos[b] - pos[a]).length();
        beams.push(Beam {
            a,
            b,
            rest,
            stiffness: stiffness * k_mult,
            damping,
        });
    };
    for ix in 0..nx {
        for iy in 0..ny {
            for iz in 0..nz {
                let u = idx(ix, iy, iz);
                let km = if (ix + iy) % 4 == 0 { 10.0 } else { 1.0 };
                if ix + 1 < nx {
                    add(u, idx(ix + 1, iy, iz), km);
                }
                if iy + 1 < ny {
                    add(u, idx(ix, iy + 1, iz), 1.0);
                }
                if iz + 1 < nz {
                    add(u, idx(ix, iy, iz + 1), 1.0);
                }
                if ix + 1 < nx && iy + 1 < ny {
                    add(u, idx(ix + 1, iy + 1, iz), 1.0);
                }
                if ix + 1 < nx && iz + 1 < nz {
                    add(u, idx(ix + 1, iy, iz + 1), 1.0);
                }
                if iy + 1 < ny && iz + 1 < nz {
                    add(u, idx(ix, iy + 1, iz + 1), 1.0);
                }
            }
        }
    }
    (pos, vel, beams, mass)
}

fn stats(samples: &[f64]) -> (f64, f64, f64, f64, f64) {
    let mut s = samples.to_vec();
    s.sort_by(f64::total_cmp);
    let median = s[s.len() / 2];
    let min = s[0];
    let max = s[s.len() - 1];
    let mean = s.iter().sum::<f64>() / s.len() as f64;
    let var = s.iter().map(|&x| (x - mean) * (x - mean)).sum::<f64>() / s.len() as f64;
    let cv_pct = if mean > 0.0 { 100.0 * var.sqrt() / mean } else { 0.0 };
    (median, min, max, mean, cv_pct)
}

fn bench_explicit_cube(reps: usize, steps: usize, mode: BeamExecMode, threads: usize) -> (Vec<f64>, Vec<Vec3>) {
    let cfg = Config::default();
    let mut times = Vec::with_capacity(reps);
    let mut last_pos = Vec::new();
    // 1 warmup
    {
        let mut s = Sim::with_solver(cfg.clone(), Box::new(SymplecticEuler::with_mode_and_threads(mode, threads)));
        for _ in 0..10 {
            s.advance();
        }
    }
    for _ in 0..reps {
        let mut s = Sim::with_solver(cfg.clone(), Box::new(SymplecticEuler::with_mode_and_threads(mode, threads)));
        let t0 = Instant::now();
        for _ in 0..steps {
            s.advance();
        }
        times.push(t0.elapsed().as_secs_f64());
        s.check().unwrap();
        last_pos = s.pos;
    }
    (times, last_pos)
}

#[allow(clippy::too_many_arguments)]
fn bench_explicit_lattice(
    reps: usize,
    steps: usize,
    p0: &[Vec3],
    v0: &[Vec3],
    beams: &[Beam],
    mass: &[f64],
    mode: BeamExecMode,
    threads: usize,
) -> (Vec<f64>, Vec<Vec3>, usize) {
    let mut times = Vec::with_capacity(reps);
    let mut last_pos = Vec::new();
    let mut colors = 0usize;
    let h = 0.0002;
    // 1 warmup
    {
        let mut solver = SymplecticEuler::with_mode_and_threads(mode, threads);
        let mut p = p0.to_vec();
        let mut v = v0.to_vec();
        for _ in 0..5 {
            solver.step(State { pos: &mut p, vel: &mut v, beams, mass, gravity: 9.81 }, h);
        }
    }
    for _ in 0..reps {
        let mut solver = SymplecticEuler::with_mode_and_threads(mode, threads);
        let mut p = p0.to_vec();
        let mut v = v0.to_vec();
        let t0 = Instant::now();
        for _ in 0..steps {
            solver.step(State { pos: &mut p, vel: &mut v, beams, mass, gravity: 9.81 }, h);
        }
        times.push(t0.elapsed().as_secs_f64());
        assert!(solver.check().is_none(), "{:?}", solver.check());
        colors = solver.color_count();
        last_pos = p;
    }
    (times, last_pos, colors)
}

fn bench_implicit_lattice(
    reps: usize,
    steps: usize,
    p0: &[Vec3],
    v0: &[Vec3],
    beams: &[Beam],
    mass: &[f64],
    linear: LinearSolver,
) -> (Vec<f64>, Vec<Vec3>, u64, u64) {
    let tol = Tolerances {
        newton_rtol: 1e-10,
        newton_max_iter: 50,
        cg_rtol: 1e-12,
        cg_max_iter: 20_000,
    };
    let h = 0.002;
    // Warmup
    {
        let mut solver = ImplicitEuler::new_with_linear(tol, linear).unwrap();
        let mut p = p0.to_vec();
        let mut v = v0.to_vec();
        solver.step(State { pos: &mut p, vel: &mut v, beams, mass, gravity: 9.81 }, h);
    }
    let mut times = Vec::with_capacity(reps);
    let mut last_pos = Vec::new();
    let mut total_newton = 0;
    let mut total_cg = 0;
    for _ in 0..reps {
        let mut solver = ImplicitEuler::new_with_linear(tol, linear).unwrap();
        let mut p = p0.to_vec();
        let mut v = v0.to_vec();
        let t0 = Instant::now();
        for _ in 0..steps {
            solver.step(State { pos: &mut p, vel: &mut v, beams, mass, gravity: 9.81 }, h);
        }
        times.push(t0.elapsed().as_secs_f64());
        assert!(solver.check().is_none(), "{:?}", solver.check());
        let st = solver.stats();
        total_newton = st.newton_iters;
        total_cg = st.cg_iters;
        last_pos = p;
    }
    (times, last_pos, total_newton, total_cg)
}

fn max_pos_diff(a: &[Vec3], b: &[Vec3]) -> f64 {
    a.iter().zip(b).map(|(&x, &y)| (x - y).length()).fold(0.0_f64, f64::max)
}

fn main() {
    let reps = 5usize;
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8);
    println!("bench_parallel_solver reps={reps} threads={threads}");

    // W1: Small cube (28 beams, 500 steps = 5000 substeps)
    let (w1_ser, p_w1_ser) = bench_explicit_cube(reps, 500, BeamExecMode::Serial, threads);
    let (m_w1_ser, _, _, _, cv_w1_ser) = stats(&w1_ser);
    for mode in [BeamExecMode::SoA, BeamExecMode::RcmSoA, BeamExecMode::ParallelColored, BeamExecMode::Auto] {
        let (t, p) = bench_explicit_cube(reps, 500, mode, threads);
        let (med, min, max, _, cv) = stats(&t);
        let dp = max_pos_diff(&p_w1_ser, &p);
        println!("W1_cube_28beams mode={mode:?} med={med:.6}s min={min:.6}s max={max:.6}s cv={cv:.2}% speedup={:.3}x dp={dp:.3e}", m_w1_ser / med);
    }
    println!("W1_baseline Serial med={m_w1_ser:.6}s cv={cv_w1_ser:.2}%");

    // W2..W4: Lattice sweep
    let cases = [
        ("W2_medium_1500b", 8, 5, 8, 1000usize),
        ("W3_large_10200b", 16, 6, 20, 400usize),
        ("W4_xlarge_50400b", 30, 10, 30, 150usize),
    ];
    for (name, nx, ny, nz, steps) in cases {
        let (p0, v0, beams, mass) = lattice(nx, ny, nz, 25_000.0, 20.0);
        let (t_ser, p_ser, _) = bench_explicit_lattice(reps, steps, &p0, &v0, &beams, &mass, BeamExecMode::Serial, threads);
        let (m_ser, min_s, max_s, _, cv_s) = stats(&t_ser);
        println!("{name} nodes={} beams={} steps={steps} mode=Serial med={m_ser:.6}s min={min_s:.6}s max={max_s:.6}s cv={cv_s:.2}%", p0.len(), beams.len());
        for mode in [BeamExecMode::SoA, BeamExecMode::RcmSoA, BeamExecMode::ParallelColored] {
            let (t, p, nc) = bench_explicit_lattice(reps, steps, &p0, &v0, &beams, &mass, mode, threads);
            let (med, min, max, _, cv) = stats(&t);
            let dp = max_pos_diff(&p_ser, &p);
            println!("{name} nodes={} beams={} steps={steps} mode={mode:?} med={med:.6}s min={min:.6}s max={max:.6}s cv={cv:.2}% speedup={:.3}x dp={dp:.3e} colors={nc}", p0.len(), beams.len(), m_ser / med);
        }
    }

    // I1..I3: Implicit PCG vs Faer Sparse Cholesky
    let imp_cases = [
        ("I1_soft_576dof", 6, 4, 8, 1.0e5, 20.0, 10usize),
        ("I2_stiff_1620dof", 9, 5, 12, 5.0e7, 200.0, 5usize),
        ("I3_stiff_4500dof", 15, 5, 20, 5.0e7, 200.0, 3usize),
    ];
    for (name, nx, ny, nz, k, c, steps) in imp_cases {
        let (p0, v0, beams, mass) = lattice(nx, ny, nz, k, c);
        let dofs = p0.len() * 3;
        let (t_pcg, p_pcg, n_pcg, cg_iters) = bench_implicit_lattice(reps, steps, &p0, &v0, &beams, &mass, LinearSolver::Pcg);
        let (m_pcg, min_p, max_p, _, cv_p) = stats(&t_pcg);
        let (t_faer, p_faer, n_faer, _) = bench_implicit_lattice(reps, steps, &p0, &v0, &beams, &mass, LinearSolver::FaerCholesky);
        let (m_faer, min_f, max_f, _, cv_f) = stats(&t_faer);
        let dp = max_pos_diff(&p_pcg, &p_faer);
        println!("{name} dofs={dofs} beams={} steps={steps} PCG med={m_pcg:.6}s min={min_p:.6}s max={max_p:.6}s cv={cv_p:.2}% newton={n_pcg} cg={cg_iters}", beams.len());
        println!("{name} dofs={dofs} beams={} steps={steps} FaerCholesky med={m_faer:.6}s min={min_f:.6}s max={max_f:.6}s cv={cv_f:.2}% newton={n_faer} speedup={:.3}x dp={dp:.3e}", beams.len(), m_pcg / m_faer);
    }
}
