use std::time::Instant;

use numerics::nedo::{compare_fairing_solvers, MeshFairingProblem, NedoConfig};

fn main() {
    for &(nx, ny) in &[(16usize, 16usize), (32, 32)] {
        for &ratio in &[1.0_f32, 100.0_f32] {
            let prob = MeshFairingProblem::perturbed_patch(nx, ny, 2.0, 2.0, ratio).unwrap();
            let cfg = NedoConfig {
                initial_scale: 1.0e-3,
                max_log_scale: -2.0,
                ..Default::default()
            };
            let t0 = Instant::now();
            let cmp = compare_fairing_solvers(&prob, 120, cfg).unwrap();
            let total_ms = t0.elapsed().as_secs_f64() * 1.0e3;
            println!(
                "FAIRING {nx}x{ny} ({}v) ratio={ratio:>3.0}:1 total_ms={total_ms:.2} | E0={:.4} -> GD={:.4} (g={:.2e}) CG={:.4} (g={:.2e}) NeDO={:.4} (g={:.2e})",
                prob.graph.n_verts,
                cmp.initial_energy,
                cmp.gd_energy,
                cmp.gd_grad_rms,
                cmp.cg_energy,
                cmp.cg_grad_rms,
                cmp.nedo_energy,
                cmp.nedo_grad_rms,
            );
        }
    }
}
