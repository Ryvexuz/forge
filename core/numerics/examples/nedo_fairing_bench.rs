use std::time::Instant;

use numerics::nedo::{
    compare_fairing_solvers_strong, run_greg_e0_quadratic_suite, MeshFairingProblem, NedoConfig,
};

fn median_and_cv(samples: &[f64]) -> (f64, f64) {
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let mid = sorted.len() / 2;
    let median = if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        0.5 * (sorted[mid - 1] + sorted[mid])
    };
    let mean = samples.iter().sum::<f64>() / (samples.len().max(1) as f64);
    let var = samples
        .iter()
        .map(|&v| (v - mean) * (v - mean))
        .sum::<f64>()
        / (samples.len().max(1) as f64);
    let cv_pct = if mean > 0.0 {
        100.0 * var.sqrt() / mean
    } else {
        0.0
    };
    (median, cv_pct)
}

fn main() {
    let reps = 5usize;
    let quad_cfg = NedoConfig::default();

    println!("=== GREG E0/E1 SYNTHETIC SPD QUADRATICS (reps={reps}, iters=100) ===");
    let mut quad_times: Vec<Vec<Vec<f64>>> = Vec::new();
    let mut last_quads = Vec::new();
    for r in 0..reps {
        let rep = run_greg_e0_quadratic_suite(quad_cfg, 100).unwrap();
        if r == 0 {
            quad_times = rep
                .iter()
                .map(|c| vec![Vec::with_capacity(reps); c.solvers.len()])
                .collect();
        }
        for (ci, case) in rep.iter().enumerate() {
            for (si, s) in case.solvers.iter().enumerate() {
                quad_times[ci][si].push(s.wall_ms);
            }
        }
        last_quads = rep;
    }

    for (ci, case) in last_quads.iter().enumerate() {
        println!(
            "QUAD_CASE {} | verts={} edges={} matvec_macs/v={}",
            case.case_id, case.n_verts, case.n_edges, case.approx_macs_per_vert_matvec
        );
        for (si, s) in case.solvers.iter().enumerate() {
            let (med_ms, cv) = median_and_cv(&quad_times[ci][si]);
            println!(
                "  SOLVER {:<30} | it={:>3} med_ms={:>8.3} cv={:>5.1}% | r10={:.3e} r30={:.3e} r100={:.3e} | grad_rms={:.3e} inc={} fb={} macs/v={}",
                s.name,
                s.iterations,
                med_ms,
                cv,
                s.energy_ratio_10,
                s.energy_ratio_30,
                s.energy_ratio_100,
                s.final_grad_rms,
                s.energy_increase_steps,
                s.fallback_steps,
                s.approx_macs_per_vert_iter
            );
        }
    }

    println!("\n=== MESH FAIRING STRONG COMPARATORS (16x16, 32x32, 64x64; 1:1 & 100:1; reps={reps}, iters=120) ===");
    for &(nx, ny) in &[(16usize, 16usize), (32, 32), (64, 64)] {
        for &ratio in &[1.0_f32, 100.0_f32] {
            let prob = MeshFairingProblem::perturbed_patch(nx, ny, 2.0, 2.0, ratio).unwrap();
            let cfg = NedoConfig {
                initial_scale: 1.0e-3,
                max_log_scale: -2.0,
                ..Default::default()
            };
            let mut times: Vec<Vec<f64>> = Vec::new();
            let mut last_cmp = None;
            let t_all = Instant::now();
            for r in 0..reps {
                let cmp = compare_fairing_solvers_strong(&prob, 120, cfg).unwrap();
                if r == 0 {
                    times = vec![Vec::with_capacity(reps); cmp.solvers.len()];
                }
                for (si, s) in cmp.solvers.iter().enumerate() {
                    times[si].push(s.wall_ms);
                }
                last_cmp = Some(cmp);
            }
            let cmp = last_cmp.unwrap();
            println!(
                "FAIRING_CASE {}x{} ({}v, {}e) ratio={ratio:.0}:1 E0={:.6} g0={:.3e} total_bench_s={:.2}",
                nx,
                ny,
                cmp.n_verts,
                cmp.n_edges,
                cmp.initial_energy,
                cmp.initial_grad_rms,
                t_all.elapsed().as_secs_f64()
            );
            for (si, s) in cmp.solvers.iter().enumerate() {
                let (med_ms, cv) = median_and_cv(&times[si]);
                println!(
                    "  SOLVER {:<30} | it={:>3} med_ms={:>8.3} cv={:>5.1}% | E_fin={:.6} g_fin={:.3e} | inc={} fb={} macs/v={}",
                    s.name,
                    s.iterations,
                    med_ms,
                    cv,
                    s.final_energy,
                    s.final_grad_rms,
                    s.energy_increase_steps,
                    s.fallback_steps,
                    s.approx_macs_per_vert_iter
                );
            }
        }
    }
}
