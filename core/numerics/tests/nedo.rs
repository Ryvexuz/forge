#![cfg(feature = "nedo")]

#[test]
fn subnormal_gradient_rms_preserves_sign_symmetry_and_excludes_pins() {
    use numerics::nedo::cpu::try_compute_free_rms;

    for bits in [1, 0x0010_0000, 0x0020_0000, 0x0040_0000, 0x0080_0000] {
        let v = f32::from_bits(bits);
        let g = [[v, -v, v], [f32::MAX; 3]];
        let rms = try_compute_free_rms(&g, &[false, true]).unwrap();
        assert_eq!(rms.to_bits(), bits);
    }
    let v = f32::from_bits(0x0010_0000);
    let expected = (f64::from(v) * (1.25_f64 / 3.).sqrt()) as f32;
    let mixed = try_compute_free_rms(&[[0., -v, v * 0.5]], &[false]).unwrap();
    assert_eq!(mixed.to_bits(), expected.to_bits());
    assert!(try_compute_free_rms(&[[v, f32::NAN, v]], &[false]).is_err());
}

#[test]
fn subnormal_optimizer_inputs_use_the_normalization_floor() {
    let config = NedoConfig::default();
    let opt = NedoCpuOptimizer::with_embedded_weights(config).unwrap();
    let graph = MeshGraphCsr::from_edges(1, &[]).unwrap();
    for bits in [0, 1, 0x0010_0000, 0x0020_0000, 0x0040_0000, 0x0080_0000] {
        let v = f32::from_bits(bits);
        let mut history = NedoHistory::new(1, config.initial_scale);
        let result = opt
            .step(&graph, &[[v, -v, v]], &[false], &mut history)
            .unwrap();
        assert_eq!(result.grad_rms, f32::MIN_POSITIVE);
        assert_eq!(result.sanitized_nonfinite, 0);
    }
}

#[test]
fn rejected_warm_start_spends_only_the_attempted_step() {
    // The first oversized proposal must be discarded. With a two-step
    // budget, the hybrid should still get one Jacobi-PCG iteration.
    let cfg = NedoConfig {
        initial_scale: 0.5,
        ..NedoConfig::default()
    };
    let results = numerics::nedo::run_greg_e0_quadratic_suite(cfg, 2).unwrap();
    let stiff = results
        .iter()
        .find(|r| r.case_id == "tri_grid_30x30_k1000_scale_1e-3")
        .unwrap();
    let warm = stiff
        .solvers
        .iter()
        .find(|s| s.name.starts_with("ArmA:"))
        .unwrap();
    assert_eq!(warm.fallback_steps, 1);
    assert_eq!(warm.iterations, 2);
    assert!(
        warm.final_energy < 0.5 * warm.initial_energy,
        "one PCG step after rejection should reduce energy, got {} from {}",
        warm.final_energy,
        warm.initial_energy
    );
    // Independent stencil calculation for the FP32-rounded initial guess,
    // p = D^-1 r and alpha = (p.r)/(p.Ap) on I + 1000 L.
    assert!((warm.final_energy - 0.0001667503605512813).abs() < 1e-13);
    assert!((warm.final_grad_rms - 0.022069913719578355).abs() < 1e-11);
}

use numerics::nedo::{
    EMBEDDED_F16_BYTES, EMBEDDED_F32_BYTES, EMBEDDED_VECS_BYTES, GradSanitizePolicy,
    MeshFairingProblem, MeshGraphCsr, NedoChecksums, NedoConfig, NedoCpuOptimizer, NedoHistory,
    NedoVerifyFallbackConfig, NedoWeights, SHA256_2026_12_05_F16, SHA256_2026_12_05_F32,
    SHA256_2026_12_05_VECS, compare_fairing_solvers, compare_fairing_solvers_strong, f16_to_f32,
    f32_to_f16, greedy_graph_coloring, sha256_hex,
};

#[test]
fn nedo_embedded_weights_and_corruption_rejected() {
    // Compile-time-constant embedded blobs are verified in unit tests rather than re-hashed on every runtime load.
    assert_eq!(sha256_hex(EMBEDDED_F16_BYTES), SHA256_2026_12_05_F16);
    assert_eq!(sha256_hex(EMBEDDED_F32_BYTES), SHA256_2026_12_05_F32);
    assert_eq!(sha256_hex(EMBEDDED_VECS_BYTES), SHA256_2026_12_05_VECS);

    let weights = NedoWeights::embedded_2026_12_05().expect("embedded weights valid");
    assert_eq!(weights.f16_sha256, SHA256_2026_12_05_F16);
    assert_eq!(weights.f32_sha256, SHA256_2026_12_05_F32);
    assert_eq!(weights.vecs_sha256, SHA256_2026_12_05_VECS);
    assert_eq!(weights.matrices_f32.len(), 115_200);
    assert_eq!(weights.vecs_f32.len(), 1_568);

    // Corrupted f16 bytes must be rejected by SHA-256 verification
    let mut bad_f16 = EMBEDDED_F16_BYTES.to_vec();
    bad_f16[123] ^= 0x01;
    assert!(
        NedoWeights::from_bytes(
            Some(&bad_f16),
            Some(EMBEDDED_F32_BYTES),
            EMBEDDED_VECS_BYTES,
            Some(NedoChecksums::embedded_2026_12_05()),
        )
        .is_err()
    );

    // Corrupted vecs bytes must be rejected
    let mut bad_vecs = EMBEDDED_VECS_BYTES.to_vec();
    bad_vecs[0] ^= 0xff;
    assert!(
        NedoWeights::from_bytes(
            Some(EMBEDDED_F16_BYTES),
            Some(EMBEDDED_F32_BYTES),
            &bad_vecs,
            Some(NedoChecksums::embedded_2026_12_05()),
        )
        .is_err()
    );

    // Wrong byte length rejected
    assert!(
        NedoWeights::from_bytes(
            Some(&EMBEDDED_F16_BYTES[..100]),
            None,
            EMBEDDED_VECS_BYTES,
            None,
        )
        .is_err()
    );

    // Pure-Rust f16 <-> f32 decode/encode parity on embedded f16 blob
    let (f16_chunks, f16_rem) = EMBEDDED_F16_BYTES.as_chunks::<2>();
    assert!(f16_rem.is_empty());
    for &c in f16_chunks {
        let bits = u16::from_le_bytes(c);
        let val = f16_to_f32(bits);
        assert!(val.is_finite());
        let rt = f32_to_f16(val);
        // Zero signs (-0.0 vs +0.0) may canonicalize, otherwise bit-identical
        if val != 0.0 {
            assert_eq!(rt, bits, "f16 roundtrip mismatch for 0x{bits:04x} ({val})");
        }
    }
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn nedo_cpu_matches_pytorch_3_steps_exact() {
    // Reference values generated directly from zhojyu/nedo LearnedOptimizer + checkpoints/2026-12-05.pt
    let mut edges = Vec::new();
    for j in 0..3u32 {
        for i in 0..3u32 {
            let v = j * 3 + i;
            if i + 1 < 3 {
                edges.push([v, v + 1]);
            }
            if j + 1 < 3 {
                edges.push([v, v + 3]);
            }
        }
    }
    let graph = MeshGraphCsr::from_edges(9, &edges).unwrap();
    let pinned = [true, false, true, false, false, false, false, false, false];

    let expected_ls = [
        [-8.2103405_f32, -8.2103405, -8.2103405],
        [-7.2103405_f32, -7.2103405, -7.2103405],
        [-6.2103405_f32, -6.2103405, -6.2103405],
    ];
    let expected_upd_step0: [[f32; 3]; 9] = [
        [0.0, 0.0, 0.0], // pinned
        [6.806_879e-5, -0.00022165656, -9.068916e-05],
        [0.0, 0.0, 0.0], // pinned
        [-0.0002440833, -0.00021931266, 0.00012589837],
        [-0.000264533, -0.000_249_102_9, -3.6695525e-05],
        [-0.00027030142, -0.00024582795, -0.00014431709],
        [-0.00027136234, -0.00025056078, 0.0001301648],
        [-0.00027174098, -0.00025667704, -3.5843295e-05],
        [-0.000_271_796_9, -0.00025719995, -0.00018226467],
    ];
    let expected_upd_step2: [[f32; 3]; 9] = [
        [0.0, 0.0, 0.0],
        [-0.0019666988, 0.00080636825, -0.0013009309],
        [0.0, 0.0, 0.0],
        [-0.0020077454, -0.0016620744, 0.0017776492],
        [-0.002007727, -0.0014242143, -0.00088529935],
        [-0.0020083338, -0.0015526087, -0.0019555148],
        [-0.0020080984, -0.0017405564, 0.0014076893],
        [-0.0020081564, -0.0016684299, -0.0007295708],
        [-0.002008286, -0.0016037186, -0.00184203],
    ];

    let opt = NedoCpuOptimizer::with_embedded_weights(NedoConfig::default()).unwrap();
    let mut history = NedoHistory::new(9, opt.config.initial_scale);

    let mut max_ls_err = 0.0_f32;
    let mut max_upd_err = 0.0_f32;
    for (s, exp_ls) in expected_ls.iter().enumerate() {
        let grad: Vec<[f32; 3]> = (0..9)
            .map(|i| {
                [
                    i as f32 * 0.37 + s as f32 * 0.19 - 0.5,
                    i as f32 * 0.11 - s as f32 * 0.23 + 0.2,
                    (i % 3) as f32 * 0.41 - 0.3,
                ]
            })
            .collect();
        let res = opt.step(&graph, &grad, &pinned, &mut history).unwrap();
        for (c, &exp_val) in exp_ls.iter().enumerate() {
            max_ls_err = max_ls_err.max((res.log_scale[c] - exp_val).abs());
        }
        if s == 0 || s == 2 {
            let exp = if s == 0 {
                &expected_upd_step0
            } else {
                &expected_upd_step2
            };
            for i in 0..9 {
                for c in 0..3 {
                    max_upd_err = max_upd_err.max((res.updates[i][c] - exp[i][c]).abs());
                }
            }
        }
    }
    assert!(
        max_ls_err < 1e-6,
        "log_scale diverged from PyTorch: max_ls_err={max_ls_err:.3e}"
    );
    assert!(
        max_upd_err < 1e-6,
        "updates diverged from PyTorch: max_upd_err={max_upd_err:.3e}"
    );
}

#[test]
fn nedo_non_physics_mesh_fairing_pilot() {
    for &stiff_ratio in &[1.0_f32, 100.0_f32] {
        let prob = MeshFairingProblem::perturbed_patch(13, 13, 1.0, 1.0, stiff_ratio).unwrap();
        let cmp = compare_fairing_solvers(
            &prob,
            30,
            NedoConfig {
                initial_scale: 1e-3,
                max_log_scale: 2.0,
                ..Default::default()
            },
        )
        .unwrap();
        eprintln!(
            "FAIRING_PILOT ratio={stiff_ratio}: E_init={:.4} -> NeDO={:.4} (grad_rms {:.3e}->{:.3e}), GD={:.4} (grad_rms {:.3e}), CG={:.4} (grad_rms {:.3e})",
            cmp.initial_energy,
            cmp.nedo_energy,
            cmp.initial_grad_rms,
            cmp.nedo_grad_rms,
            cmp.gd_energy,
            cmp.gd_grad_rms,
            cmp.cg_energy,
            cmp.cg_grad_rms,
        );
        assert!(
            cmp.nedo_energy < cmp.initial_energy && cmp.nedo_energy <= cmp.gd_energy + 1e-5,
            "NeDO failed to reduce geometric fairing energy at ratio {stiff_ratio}: init={:.4}, nedo={:.4}, gd={:.4}, cg={:.4}",
            cmp.initial_energy,
            cmp.nedo_energy,
            cmp.gd_energy,
            cmp.cg_energy,
        );
        assert!(
            cmp.nedo_grad_rms < cmp.initial_grad_rms * 0.05,
            "NeDO failed to reduce geometric fairing grad_rms at ratio {stiff_ratio}: {:.3e} -> {:.3e}",
            cmp.initial_grad_rms,
            cmp.nedo_grad_rms,
        );
    }
}

#[test]
fn nedo_adversarial_nan_isolated_and_disconnected_graph() {
    // 1. Isolated degree-0 vertices & two disconnected components
    let graph = MeshGraphCsr::from_edges(6, &[[0, 1], [3, 4]]).unwrap();
    // Vertices 2 and 5 are isolated degree-0 (have self-loop degree 1)
    assert_eq!(graph.degree(2), 1);
    assert_eq!(graph.degree(5), 1);

    let pinned = [false; 6];
    let grad_ok = [[1.0, -2.0, 0.5]; 6];

    // RejectNonFinite rejects NaN/Inf safely
    let opt_reject = NedoCpuOptimizer::with_embedded_weights(NedoConfig::default()).unwrap();
    let mut h1 = NedoHistory::new(6, 1e-4);
    let mut grad_nan = grad_ok;
    grad_nan[2][1] = f32::NAN;
    assert!(
        opt_reject
            .step(&graph, &grad_nan, &pinned, &mut h1)
            .is_err()
    );

    let mut grad_inf = grad_ok;
    grad_inf[5][0] = f32::INFINITY;
    assert!(
        opt_reject
            .step(&graph, &grad_inf, &pinned, &mut h1)
            .is_err()
    );

    // ZeroNonFinite sanitizes NaN/Inf cleanly with zero NaN output
    let opt_sanitize = NedoCpuOptimizer::with_embedded_weights(NedoConfig {
        grad_policy: GradSanitizePolicy::ZeroNonFinite,
        ..Default::default()
    })
    .unwrap();
    let mut h2 = NedoHistory::new(6, 1e-4);
    let res = opt_sanitize
        .step(&graph, &grad_nan, &pinned, &mut h2)
        .unwrap();
    assert_eq!(res.sanitized_nonfinite, 1);
    assert!(res.updates.iter().flatten().all(|v| v.is_finite()));
    assert!(res.log_scale.iter().all(|v| v.is_finite()));

    // All-zero gradient on isolated vertices must not divide by zero
    let zero_grad = [[0.0_f32; 3]; 6];
    let res_z = opt_reject
        .step(&graph, &zero_grad, &pinned, &mut h2)
        .unwrap();
    assert!(res_z.updates.iter().flatten().all(|v| v.is_finite()));

    // Greedy graph coloring on disconnected + isolated mesh assigns valid independent sets
    let edges: Vec<[u32; 2]> = vec![[0, 1], [1, 2], [2, 0], [4, 5]];
    let cliques: Vec<&[u32]> = edges.iter().map(|e| e.as_slice()).collect();
    let coloring = greedy_graph_coloring(6, cliques).unwrap();
    assert!(coloring.num_colors >= 3);
    for e in &edges {
        assert_ne!(
            coloring.vert_colors[e[0] as usize],
            coloring.vert_colors[e[1] as usize]
        );
    }
}

#[test]
fn nedo_verify_then_fallback_catches_offdomain_divergence_and_strong_comparators() {
    // 1. Adversarial non-mesh / ill-scaled quadratic where pure NeDO overshoots and increases energy.
    // Force initial_scale = 0.5 on a stiff 1D-chain quadratic with A = diag(1e4) + L so pure NeDO
    // diverges on step 0 unless verified and rejected.
    let n = 16usize;
    let edges: Vec<[u32; 2]> = (0..(n - 1) as u32).map(|i| [i, i + 1]).collect();
    let graph = MeshGraphCsr::from_edges(n, &edges).unwrap();
    let pinned = vec![false; n];
    let mut pos_pure: Vec<[f32; 3]> = (0..n)
        .map(|i| [1.0e-4 * (i as f32 + 1.0), -2.0e-4, 1.5e-4])
        .collect();
    let mut pos_vf = pos_pure.clone();

    let eval_stiff = |p: &[[f32; 3]], g: &mut [[f32; 3]]| -> f32 {
        let mut e = 0.0_f64;
        for (i, pos) in p.iter().enumerate() {
            let k = if i % 2 == 0 { 1.0e4_f64 } else { 10.0_f64 };
            let x = pos[0] as f64;
            let y = pos[1] as f64;
            let z = pos[2] as f64;
            e += 0.5 * k * (x * x + y * y + z * z);
            g[i] = [(k * x) as f32, (k * y) as f32, (k * z) as f32];
        }
        e as f32
    };

    let cfg = NedoConfig {
        initial_scale: 0.5,
        max_log_scale: 2.0,
        ..Default::default()
    };
    let opt = NedoCpuOptimizer::with_embedded_weights(cfg).unwrap();
    let rep_pure = opt
        .minimize_energy(&graph, &mut pos_pure, &pinned, 3, 1.0e-12, eval_stiff, None)
        .unwrap();
    assert!(
        rep_pure.final_energy > rep_pure.initial_energy,
        "expected unverified large-scale NeDO to overshoot/increase energy on stiff diagonal quadratic (init={} final={})",
        rep_pure.initial_energy,
        rep_pure.final_energy
    );

    let rep_vf = opt
        .minimize_energy_verified(
            &graph,
            &mut pos_vf,
            &pinned,
            40,
            1.0e-8,
            NedoVerifyFallbackConfig {
                monotone_window: 1,
                ..Default::default()
            },
            eval_stiff,
            None,
        )
        .unwrap();
    assert!(
        rep_vf.rejected_proposals > 0 && rep_vf.fallback_steps > 0,
        "verify-then-fallback must reject divergent NeDO proposal and invoke classical fallback"
    );
    assert!(
        rep_vf.final_energy < rep_vf.initial_energy * 1.0e-4,
        "verify-then-fallback failed to drive stiff quadratic energy down: init={} final={}",
        rep_vf.initial_energy,
        rep_vf.final_energy
    );

    // 2. Strong comparators on fairing (11x11, 100:1)
    let prob = MeshFairingProblem::perturbed_patch(11, 11, 1.0, 1.0, 100.0).unwrap();
    let strong = compare_fairing_solvers_strong(
        &prob,
        120,
        NedoConfig {
            initial_scale: 1.0e-3,
            max_log_scale: 2.0,
            ..Default::default()
        },
    )
    .unwrap();
    let lbfgs = strong
        .solvers
        .iter()
        .find(|s| s.name.contains("L-BFGS"))
        .expect("L-BFGS comparator present");
    let newton_llt = strong
        .solvers
        .iter()
        .find(|s| s.name.contains("faer LLT"))
        .expect("Newton faer LLT comparator present");
    assert!(
        lbfgs.final_grad_rms < 1.0e-6 && newton_llt.final_grad_rms < 1.0e-6,
        "strong comparators failed to converge fairing 100:1: lbfgs={:.3e} newton={:.3e}",
        lbfgs.final_grad_rms,
        newton_llt.final_grad_rms
    );

    // 3. Off-domain non-mesh heavy-tailed graph check (fast 24-vert unit test; full 7-case 900-vert
    //    Greg E0 suite runs in --release via `examples/nedo_fairing_bench.rs`).
    let nh = 24usize;
    let mut h_edges = Vec::new();
    for i in 0..nh {
        h_edges.push([i as u32, ((i + 1) % nh) as u32]);
        if i % 4 == 0 {
            for j in (i + 1)..nh {
                h_edges.push([i as u32, j as u32]);
            }
        }
    }
    let h_graph = MeshGraphCsr::from_edges(nh, &h_edges).unwrap();
    let h_pinned = vec![false; nh];
    let mut h_pos_pure: Vec<[f32; 3]> = (0..nh)
        .map(|i| [0.02 * ((i % 5) as f32 - 2.0), 0.015, -0.01 * (i as f32)])
        .collect();
    let mut h_pos_vf = h_pos_pure.clone();
    let eval_heavy = |p: &[[f32; 3]], g: &mut [[f32; 3]]| -> f32 {
        for gg in g.iter_mut() {
            *gg = [0.0, 0.0, 0.0];
        }
        let mut e = 0.0_f64;
        for (i, pos) in p.iter().enumerate() {
            e += 0.5
                * (pos[0] as f64 * pos[0] as f64
                    + pos[1] as f64 * pos[1] as f64
                    + pos[2] as f64 * pos[2] as f64);
            g[i][0] += pos[0];
            g[i][1] += pos[1];
            g[i][2] += pos[2];
        }
        for (ei, &[a, b]) in h_edges.iter().enumerate() {
            let w = if ei % 3 == 0 { 100.0_f64 } else { 1.0_f64 };
            let au = a as usize;
            let bu = b as usize;
            for c in 0..3 {
                let d = p[au][c] as f64 - p[bu][c] as f64;
                e += 0.5 * w * d * d;
                g[au][c] += (w * d) as f32;
                g[bu][c] -= (w * d) as f32;
            }
        }
        e as f32
    };
    let h_opt = NedoCpuOptimizer::with_embedded_weights(NedoConfig::default()).unwrap();
    let h_pure = h_opt
        .minimize_energy(
            &h_graph,
            &mut h_pos_pure,
            &h_pinned,
            20,
            1.0e-7,
            eval_heavy,
            None,
        )
        .unwrap();
    let h_vf = h_opt
        .minimize_energy_verified(
            &h_graph,
            &mut h_pos_vf,
            &h_pinned,
            20,
            1.0e-7,
            NedoVerifyFallbackConfig::default(),
            eval_heavy,
            None,
        )
        .unwrap();
    assert!(
        h_vf.final_energy <= h_pure.final_energy + 1.0e-9,
        "verify-fallback on heavy-tailed graph ({:.3e}) should be <= pure NeDO ({:.3e})",
        h_vf.final_energy,
        h_pure.final_energy
    );
}

#[test]
fn nedo_rejects_nonfinite_gradients_and_preserves_pinned_vertices_in_fallback() {
    use numerics::NumericsError;
    use numerics::nedo::compute_free_rms;
    use numerics::nedo::cpu::try_compute_free_rms;

    // 1. compute_free_rms & try_compute_free_rms must never swallow NaN/Inf via IEEE 0.0.max(NaN) == 0.0.
    let all_nan = [[f32::NAN; 3]; 3];
    let pinned_none = [false; 3];
    assert!(compute_free_rms(&all_nan, &pinned_none).is_nan());
    assert!(matches!(
        try_compute_free_rms(&all_nan, &pinned_none),
        Err(NumericsError::InvalidInput(_))
    ));

    let mut single_nan = [[1.0_f32, -2.0, 0.5]; 3];
    single_nan[1][2] = f32::NAN;
    assert!(compute_free_rms(&single_nan, &pinned_none).is_nan());
    assert!(matches!(
        try_compute_free_rms(&single_nan, &pinned_none),
        Err(NumericsError::InvalidInput(_))
    ));

    let mut inf_grad = [[1.0_f32, 0.0, 0.0]; 3];
    inf_grad[2][0] = f32::NEG_INFINITY;
    assert!(compute_free_rms(&inf_grad, &pinned_none).is_nan());
    assert!(matches!(
        try_compute_free_rms(&inf_grad, &pinned_none),
        Err(NumericsError::InvalidInput(_))
    ));

    // Pinned NaN does not affect unpinned RMS.
    let pinned_first = [true, false, false];
    let mut pinned_nan = [[0.0_f32, 3.0, 4.0]; 3];
    pinned_nan[0] = [f32::NAN; 3];
    assert!(try_compute_free_rms(&pinned_nan, &pinned_first).is_ok());

    // 2. minimize_energy and minimize_energy_verified fail closed on all-NaN, single-NaN, and Inf gradients.
    let graph = MeshGraphCsr::from_edges(3, &[[0, 1], [1, 2]]).unwrap();
    let opt = NedoCpuOptimizer::with_embedded_weights(NedoConfig::default()).unwrap();

    for bad_grad_case in [all_nan, single_nan, inf_grad] {
        let mut p1 = [[0.1_f32, 0.0, 0.0]; 3];
        let res1 = opt.minimize_energy(
            &graph,
            &mut p1,
            &pinned_none,
            5,
            1e-6,
            |_, g| {
                g.copy_from_slice(&bad_grad_case);
                1.0
            },
            None,
        );
        assert!(
            matches!(res1, Err(NumericsError::InvalidInput(_))),
            "minimize_energy must fail closed on non-finite gradient, got {res1:?}"
        );

        let mut p2 = [[0.1_f32, 0.0, 0.0]; 3];
        let res2 = opt.minimize_energy_verified(
            &graph,
            &mut p2,
            &pinned_none,
            5,
            1e-6,
            NedoVerifyFallbackConfig::default(),
            |_, g| {
                g.copy_from_slice(&bad_grad_case);
                1.0
            },
            None,
        );
        assert!(
            matches!(res2, Err(NumericsError::InvalidInput(_))),
            "minimize_energy_verified must fail closed on non-finite gradient, got {res2:?}"
        );
    }

    // 3. minimize_energy_verified fallback Armijo path must restore pinned vertices after post_step_project.
    let pinned_anchor = [true, false, false];
    let mut p_pin = [[42.0_f32, -7.0, 3.0], [1.0, -2.0, 0.5], [-0.5, 1.5, -1.0]];
    let opt_huge = NedoCpuOptimizer::with_embedded_weights(NedoConfig {
        initial_scale: 100.0,
        max_log_scale: 4.0,
        ..Default::default()
    })
    .unwrap();
    let mut bad_proj = |cand: &mut [[f32; 3]], _prev: &[[f32; 3]]| {
        // Deliberately perturb pinned vertex 0 inside projection callback to verify restoration.
        cand[0] = [-999.0, -999.0, -999.0];
    };
    let rep = opt_huge
        .minimize_energy_verified(
            &graph,
            &mut p_pin,
            &pinned_anchor,
            10,
            1e-6,
            NedoVerifyFallbackConfig::default(),
            |p, g| {
                let mut e = 0.0_f64;
                for (i, pos) in p.iter().enumerate() {
                    if pinned_anchor[i] {
                        g[i] = [0.0; 3];
                    } else {
                        let k = 1.0e4_f64;
                        e += 0.5
                            * k
                            * ((pos[0] as f64).powi(2)
                                + (pos[1] as f64).powi(2)
                                + (pos[2] as f64).powi(2));
                        g[i] = [
                            (k * pos[0] as f64) as f32,
                            (k * pos[1] as f64) as f32,
                            (k * pos[2] as f64) as f32,
                        ];
                    }
                }
                e as f32
            },
            Some(&mut bad_proj),
        )
        .unwrap();
    assert!(rep.fallback_steps > 0, "expected fallback path to execute");
    assert_eq!(
        p_pin[0],
        [42.0_f32, -7.0, 3.0],
        "pinned vertex position must remain invariant across fallback post_step_project"
    );
}
