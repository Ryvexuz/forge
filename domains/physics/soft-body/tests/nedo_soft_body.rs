use gpu::NedoComputeTier;
use soft_body::{
    ClothMatParams, CorrectionAblationConfig, NedoExecMode, NedoSoftBodyBackend,
    NedoSoftBodyConfig, NedoSoftBodyProblem, SoftBodyConfig, SphereCollider,
};

#[test]
fn nedo_soft_body_default_xpbd_profiles_unchanged() {
    let def = SoftBodyConfig::default();
    assert_eq!(def.steps, 120);
    assert_eq!(def.substeps, 4);
    assert_eq!(def.xpbd_constraint_iters, 3);
    assert_eq!(def.joint_xpbd_iters, 4);
    assert_eq!(def.correction_ablation, CorrectionAblationConfig::all_enabled());

    let pure = SoftBodyConfig::pure_xpbd_profile();
    assert_eq!(pure.substeps, 8);
    assert_eq!(pure.xpbd_constraint_iters, 6);
    assert_eq!(pure.joint_xpbd_iters, 16);
    assert_eq!(pure.correction_ablation, CorrectionAblationConfig::pure_xpbd());
}

#[test]
fn nedo_soft_body_cpu_vs_gpu_parity_cloth_and_tet() {
    let mut prob = NedoSoftBodyProblem::cloth_grid(
        7,
        7,
        0.8,
        0.8,
        0.35,
        0.5,
        ClothMatParams::default(),
        0.02,
        true,
    );
    prob.spheres.push(SphereCollider {
        center: [0.0, 0.14, 0.0],
        radius: 0.12,
    });

    let cfg = NedoSoftBodyConfig {
        substeps: 1,
        iters_per_substep: 6,
        ground_y: Some(0.0),
        ..Default::default()
    };

    let mut cpu = NedoSoftBodyBackend::new(prob.clone(), cfg.clone(), NedoExecMode::Cpu).unwrap();
    let mut gpu =
        NedoSoftBodyBackend::new(prob, cfg.clone(), NedoExecMode::Gpu(NedoComputeTier::PortableF32))
            .unwrap();

    for _ in 0..3 {
        let rc = cpu.step_frame().unwrap();
        let rg = gpu.step_frame().unwrap();
        assert!(rc.final_energy <= rc.initial_energy);
        assert!(rg.final_energy <= rg.initial_energy);
        assert_eq!(rc.max_penetration, 0.0);
        assert_eq!(rg.max_penetration, 0.0);
    }
    let mut max_pos_diff = 0.0_f32;
    for (cp, gp) in cpu.positions().iter().zip(gpu.positions()) {
        for c in 0..3 {
            max_pos_diff = max_pos_diff.max((cp[c] - gp[c]).abs());
        }
    }
    assert!(
        max_pos_diff < 5.0e-5,
        "cloth CPU vs GPU PortableF32 max_pos_diff={max_pos_diff:.3e}"
    );

    // Coupled 3D Stable Neo-Hookean tet box CPU vs GPU parity.
    let tet_prob = NedoSoftBodyProblem::tet_box(3, 2, 2, 0.6, 0.2, 0.2, 0.2, 1.5, 4.0e4, 0.3, true);
    let mut cpu_t = NedoSoftBodyBackend::new(tet_prob.clone(), cfg.clone(), NedoExecMode::Cpu).unwrap();
    let mut gpu_t =
        NedoSoftBodyBackend::new(tet_prob, cfg, NedoExecMode::Gpu(NedoComputeTier::Auto)).unwrap();
    let rc_t = cpu_t.step_frame().unwrap();
    let rg_t = gpu_t.step_frame().unwrap();
    assert!(rc_t.min_tet_jacobian > 0.5);
    assert!(rg_t.min_tet_jacobian > 0.5);

    let mut max_tet_diff = 0.0_f32;
    for (cp, gp) in cpu_t.positions().iter().zip(gpu_t.positions()) {
        for c in 0..3 {
            max_tet_diff = max_tet_diff.max((cp[c] - gp[c]).abs());
        }
    }
    assert!(
        max_tet_diff < 5.0e-4,
        "tet CPU vs GPU ({}) max_pos_diff={max_tet_diff:.3e}",
        gpu_t.tier_label()
    );
}

#[test]
fn nedo_soft_body_adversarial_extreme_stretch_inversion_and_ill_conditioning() {
    // (a) 5x extreme stretch recovery on cloth grid + DAT ground clamp + 100:1 stiffness.
    let mut cloth = NedoSoftBodyProblem::cloth_grid(
        8,
        8,
        0.7,
        0.7,
        0.5,
        0.4,
        ClothMatParams::default(),
        0.02,
        true,
    );
    cloth.scale_stiffness(100.0);
    let mut cfg = NedoSoftBodyConfig {
        substeps: 2,
        iters_per_substep: 20,
        ground_y: Some(0.0),
        use_block_newton_safeguard: true,
        dat_planar_clamp: true,
        ..Default::default()
    };
    cfg.nedo.initial_scale = 2.0e-3;
    cfg.nedo.max_log_scale = -1.5;

    let mut sb_cloth = NedoSoftBodyBackend::new(cloth.clone(), cfg.clone(), NedoExecMode::Cpu).unwrap();
    let stretched: Vec<[f32; 3]> = cloth
        .rest_pos
        .iter()
        .enumerate()
        .map(|(i, &p)| {
            if cloth.inv_mass[i] <= 0.0 {
                p
            } else {
                [p[0] * 5.0, p[1] - 0.8, p[2] * 5.0]
            }
        })
        .collect();
    sb_cloth.set_positions(&stretched).unwrap();
    let rep_c0 = sb_cloth.step_frame().unwrap();
    assert!(rep_c0.final_energy < rep_c0.initial_energy);
    let mut rep_c = rep_c0.clone();
    for _ in 0..8 {
        rep_c = sb_cloth.step_frame().unwrap();
        assert_eq!(rep_c.max_penetration, 0.0);
    }
    assert!(
        rep_c.final_energy < rep_c0.initial_energy * 0.05,
        "5x stretch + 100:1 failed >95% recovery: init={} final={}",
        rep_c0.initial_energy,
        rep_c.final_energy
    );

    // (b) 100% inverted tetrahedra recovery in Stable Neo-Hookean soft tissue.
    let tet = NedoSoftBodyProblem::tet_box(3, 2, 2, 0.6, 0.25, 0.25, 0.3, 1.0, 5.0e4, 0.35, true);
    let mut sb_tet =
        NedoSoftBodyBackend::new(tet.clone(), cfg, NedoExecMode::Gpu(NedoComputeTier::PortableF32))
            .unwrap();
    let inverted: Vec<[f32; 3]> = tet
        .rest_pos
        .iter()
        .enumerate()
        .map(|(i, &p)| if tet.inv_mass[i] <= 0.0 { p } else { [-p[0], p[1], p[2]] })
        .collect();
    sb_tet.set_positions(&inverted).unwrap();
    let mut rep_t = sb_tet.step_frame().unwrap();
    for _ in 0..15 {
        rep_t = sb_tet.step_frame().unwrap();
    }
    assert!(
        rep_t.min_tet_jacobian > 0.5,
        "100% inverted tet mesh did not recover positive Jacobians: min_J={}",
        rep_t.min_tet_jacobian
    );
    assert_eq!(rep_t.max_penetration, 0.0);
}

#[test]
fn nedo_soft_body_unseen_topologies_annulus_and_cylinder() {
    let cfg = NedoSoftBodyConfig {
        substeps: 2,
        iters_per_substep: 12,
        ground_y: Some(0.0),
        ..Default::default()
    };

    let ann = NedoSoftBodyProblem::cloth_annulus(
        18,
        5,
        0.15,
        0.55,
        0.22,
        0.3,
        ClothMatParams::default(),
        0.02,
    );
    let mut sb_ann = NedoSoftBodyBackend::new(ann, cfg.clone(), NedoExecMode::Cpu).unwrap();
    for _ in 0..4 {
        let r = sb_ann.step_frame().unwrap();
        assert!(r.final_energy.is_finite());
        assert_eq!(r.max_penetration, 0.0);
        assert!(r.final_grad_rms < r.initial_grad_rms);
    }

    let mut cyl = NedoSoftBodyProblem::cloth_cylinder(
        16,
        6,
        0.25,
        0.6,
        0.08,
        0.4,
        ClothMatParams::default(),
        0.02,
    );
    cyl.spheres.push(SphereCollider {
        center: [0.0, 0.35, 0.0],
        radius: 0.28,
    });
    let mut sb_cyl =
        NedoSoftBodyBackend::new(cyl, cfg, NedoExecMode::Gpu(NedoComputeTier::Auto)).unwrap();
    for _ in 0..4 {
        let r = sb_cyl.step_frame().unwrap();
        assert!(r.final_energy.is_finite());
        assert_eq!(r.max_penetration, 0.0);
        assert_eq!(r.is_software_fallback, sb_cyl.is_software_fallback());
        assert_eq!(r.backend_label, sb_cyl.backend_label());
        assert!(!r.backend_label.is_empty());
        if r.is_software_fallback {
            assert!(
                r.backend_label.contains("software-emulation"),
                "software fallback must be explicitly labeled: {}",
                r.backend_label
            );
        }
    }
}
