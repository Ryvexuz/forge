use std::sync::Arc;

use gpu::{GpuNedoKernel, NedoComputeTier, NedoGpuContext};
use numerics::nedo::{MeshGraphCsr, NedoConfig, NedoCpuOptimizer, NedoHistory, NedoWeights};

fn build_grid_graph(nx: u32, ny: u32) -> (MeshGraphCsr, Vec<bool>) {
    let n = (nx * ny) as usize;
    let mut edges = Vec::new();
    for j in 0..ny {
        for i in 0..nx {
            let v = j * nx + i;
            if i + 1 < nx {
                edges.push([v, v + 1]);
            }
            if j + 1 < ny {
                edges.push([v, v + nx]);
            }
        }
    }
    let graph = MeshGraphCsr::from_edges(n, &edges).unwrap();
    let mut pinned = vec![false; n];
    pinned[0] = true;
    pinned[(nx - 1) as usize] = true;
    (graph, pinned)
}

fn check_cpu_gpu_parity(tier_pref: NedoComputeTier, tol_upd: f32, tol_ls: f32) {
    let ctx = match NedoGpuContext::new(tier_pref) {
        Ok(c) => Arc::new(c),
        Err(e) => {
            if tier_pref == NedoComputeTier::F16Subgroup {
                eprintln!("SKIP F16Subgroup on this adapter/backend: {e}");
                return;
            }
            panic!("failed to initialize NedoGpuContext({tier_pref:?}): {e}");
        }
    };

    let (graph, pinned) = build_grid_graph(9, 9);
    let n = graph.n_verts;
    let weights = NedoWeights::embedded_2026_12_05().unwrap();
    let cfg = NedoConfig {
        max_log_scale: -3.0,
        ..Default::default()
    };

    let cpu = NedoCpuOptimizer::new(weights.clone(), cfg);
    let mut cpu_hist = NedoHistory::new(n, cfg.initial_scale);
    let gpu_kernel = GpuNedoKernel::new(ctx.clone(), &graph, &weights, cfg).unwrap();

    let mut max_upd_err = 0.0_f32;
    let mut max_ls_err = 0.0_f32;
    for step_idx in 0..3usize {
        let grads: Vec<[f32; 3]> = (0..n)
            .map(|i| {
                let f = i as f32 * 0.17 + step_idx as f32 * 0.23;
                [(f.sin() * 2.5), (f * 0.7).cos() * 1.9, ((i % 7) as f32 - 3.0) * 0.4]
            })
            .collect();
        let cpu_res = cpu.step(&graph, &grads, &pinned, &mut cpu_hist).unwrap();
        let gpu_res = gpu_kernel.step(&grads, &pinned).unwrap();

        for c in 0..3 {
            max_ls_err = max_ls_err.max((cpu_res.log_scale[c] - gpu_res.log_scale[c]).abs());
        }
        for i in 0..n {
            if !pinned[i] {
                for c in 0..3 {
                    max_upd_err =
                        max_upd_err.max((cpu_res.updates[i][c] - gpu_res.updates[i][c]).abs());
                }
            } else {
                assert_eq!(gpu_res.updates[i], [0.0; 3]);
            }
        }
    }
    eprintln!(
        "NEDO_GPU_PARITY backend={} adapter='{}' tier={:?} max_upd_err={max_upd_err:.3e} max_ls_err={max_ls_err:.3e}",
        ctx.adapter_info.backend, ctx.adapter_info.name, ctx.tier
    );
    assert!(
        max_upd_err <= tol_upd,
        "GPU/CPU update parity exceeded {tol_upd:.1e}: {max_upd_err:.3e} on {:?}",
        ctx.tier
    );
    assert!(
        max_ls_err <= tol_ls,
        "GPU/CPU log_scale parity exceeded {tol_ls:.1e}: {max_ls_err:.3e} on {:?}",
        ctx.tier
    );
}

#[test]
fn nedo_gpu_portable_f32_matches_cpu() {
    check_cpu_gpu_parity(NedoComputeTier::PortableF32, 1.0e-5, 1.0e-5);
}

#[test]
fn nedo_gpu_f16_subgroup_matches_cpu() {
    check_cpu_gpu_parity(NedoComputeTier::F16Subgroup, 1.0e-4, 5.0e-4);
}

#[test]
fn nedo_gpu_auto_tier_works_everywhere() {
    check_cpu_gpu_parity(NedoComputeTier::Auto, 1.0e-4, 5.0e-4);
}

#[test]
fn nedo_gpu_zero_nonfinite_policy_matches_cpu() {
    use numerics::nedo::GradSanitizePolicy;
    let ctx = Arc::new(NedoGpuContext::new(NedoComputeTier::PortableF32).unwrap());
    let (graph, pinned) = build_grid_graph(5, 5);
    let n = graph.n_verts;
    let weights = NedoWeights::embedded_2026_12_05().unwrap();
    let cfg = NedoConfig {
        grad_policy: GradSanitizePolicy::ZeroNonFinite,
        max_log_scale: -3.0,
        ..Default::default()
    };
    let cpu = NedoCpuOptimizer::new(weights.clone(), cfg);
    let mut cpu_hist = NedoHistory::new(n, cfg.initial_scale);
    let gpu_kernel = GpuNedoKernel::new(ctx.clone(), &graph, &weights, cfg).unwrap();

    let mut grads = vec![[0.5_f32, -0.25, 0.125]; n];
    grads[6] = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    let cpu_res = cpu.step(&graph, &grads, &pinned, &mut cpu_hist).unwrap();
    let gpu_res = gpu_kernel.step(&grads, &pinned).unwrap();
    assert_eq!(cpu_res.sanitized_nonfinite, 3);
    assert_eq!(gpu_res.is_software_fallback, ctx.is_software_fallback());
    assert!(!gpu_res.backend_label.is_empty());
    if ctx.is_software_fallback() {
        assert!(
            gpu_res.backend_label.contains("software-emulation"),
            "software fallback step must be explicitly labeled, got {}",
            gpu_res.backend_label
        );
    }
    for i in 0..n {
        for c in 0..3 {
            assert!(gpu_res.updates[i][c].is_finite());
            assert!(
                (cpu_res.updates[i][c] - gpu_res.updates[i][c]).abs() <= 1.0e-5,
                "ZeroNonFinite mismatch at {i}[{c}]"
            );
        }
    }
}
