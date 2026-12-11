use std::path::PathBuf;

use fem::{
    cantilever_fundamental_omega1, solve_cantilever_beam, solve_tet3d_elasticity,
    solve_tet3d_thermal, ConfigError, FemConfig, SolverError, TetMesh, Vec3,
};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn fem_inventory_and_rejections() {
    let cfg = FemConfig::load_from_crate_dir(&crate_dir()).unwrap();
    assert!(cfg.deflection_tol_rel <= 0.01);
    assert_eq!(FemConfig::parse_toml_str("bad"), Err(ConfigError::MalformedLine(1)));
    assert!(matches!(
        solve_cantilever_beam(1.0, -10.0, 1e-4, -100.0, 8, &cfg),
        Err(SolverError::InvalidInput(_))
    ));
}

#[test]
fn fem_cantilever_deflection_within_1pct() {
    let cfg = FemConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let (l, e, i_z, p) = (2.0_f64, 210e9_f64, 4.0e-6_f64, -1200.0_f64);
    let dofs = solve_cantilever_beam(l, e, i_z, p, 16, &cfg).unwrap();
    let w_tip = dofs[2 * 16];
    let analytic = p * l * l * l / (3.0 * e * i_z);
    let rel_err = ((w_tip - analytic) / analytic).abs();
    assert!(rel_err < cfg.deflection_tol_rel, "cantilever rel_err {rel_err:.6} >= 1%");
}

#[test]
fn fem_tet3d_axial_tension_reference() {
    let cfg = FemConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let (lx, ly, lz) = (2.0, 0.2, 0.2);
    let mesh = TetMesh::structured_box(lx, ly, lz, 8, 2, 2);
    let youngs = 70e9_f64;
    let nu = 0.0_f64; // Zero Poisson transverse contraction isolates exact uniform axial strain

    let mut bcs = Vec::new();
    let total_force = 14_000.0_f64;
    let traction = total_force / (ly * lz);
    let mut tip_force_acc = vec![0.0_f64; mesh.nodes.len()];
    for &tet in &mesh.tets {
        let on_tip: Vec<usize> = tet.iter().copied().filter(|&vi| (mesh.nodes[vi].x - lx).abs() < 1e-9).collect();
        if on_tip.len() == 3 {
            let p0 = mesh.nodes[on_tip[0]];
            let p1 = mesh.nodes[on_tip[1]];
            let p2 = mesh.nodes[on_tip[2]];
            let area = 0.5 * (p1.y - p0.y) * (p2.z - p0.z) - 0.5 * (p1.z - p0.z) * (p2.y - p0.y);
            let f_tri = traction * area.abs() / 3.0;
            for &vi in &on_tip {
                tip_force_acc[vi] += f_tri;
            }
        }
    }
    let right_nodes: Vec<usize> = mesh.nodes.iter().enumerate().filter(|(_, p)| (p.x - lx).abs() < 1e-9).map(|(i, _)| i).collect();

    for (i, p) in mesh.nodes.iter().enumerate() {
        if p.x.abs() < 1e-9 {
            bcs.push((i * 3, 0.0));
            bcs.push((i * 3 + 1, 0.0));
            bcs.push((i * 3 + 2, 0.0));
        }
    }
    let forces: Vec<(usize, Vec3)> = tip_force_acc
        .iter()
        .enumerate()
        .filter(|&(_, &fx)| fx > 0.0)
        .map(|(i, &fx)| (i, Vec3::new(fx, 0.0, 0.0)))
        .collect();

    let u = solve_tet3d_elasticity(&mesh, youngs, nu, &bcs, &forces, &cfg).unwrap();
    let mean_ux: f64 = right_nodes.iter().map(|&i| u[i * 3]).sum::<f64>() / right_nodes.len() as f64;
    let analytic_dl = total_force * lx / (youngs * ly * lz);
    let rel_err = ((mean_ux - analytic_dl) / analytic_dl).abs();
    assert!(rel_err < 1e-5, "3D tet axial elongation {mean_ux} vs {analytic_dl} (err {rel_err})");
}

#[test]
fn fem_steady_thermal_reference() {
    let cfg = FemConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let lx = 1.0_f64;
    let mesh = TetMesh::structured_box(lx, 0.2, 0.2, 10, 1, 1);
    let mut bcs = Vec::new();
    for (i, p) in mesh.nodes.iter().enumerate() {
        if p.x.abs() < 1e-9 {
            bcs.push((i, 100.0));
        } else if (p.x - lx).abs() < 1e-9 {
            bcs.push((i, 300.0));
        }
    }
    let temps = solve_tet3d_thermal(&mesh, 50.0, 0.0, &bcs, &cfg).unwrap();
    for (i, p) in mesh.nodes.iter().enumerate() {
        let exact = 100.0 + 200.0 * (p.x / lx);
        assert!((temps[i] - exact).abs() < 1e-7);
    }
}

#[test]
fn fem_cantilever_modal_frequency_reference() {
    let cfg = FemConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let (l, e, i_z, rho_a) = (1.5_f64, 70e9_f64, 2.0e-6_f64, 2.7_f64);
    let omega1 = cantilever_fundamental_omega1(l, e, i_z, rho_a, 12).unwrap();
    let beta1 = 1.875_104_068_711_961_2_f64;
    let exact = (beta1 * beta1 / (l * l)) * (e * i_z / rho_a).sqrt();
    let rel_err = ((omega1 - exact) / exact).abs();
    assert!(rel_err < cfg.modal_tol_rel, "modal omega1 {omega1} vs {exact} (err {rel_err})");
}

#[test]
fn fem_reusable_sparse_cholesky_multi_loadcase() {
    use fem::CsrBuilder;

    let mut builder = CsrBuilder::new(4, 100).unwrap();
    for i in 0..4 {
        builder.add_entry(i, i, 4.0);
        if i + 1 < 4 {
            builder.add_entry(i, i + 1, -1.0);
            builder.add_entry(i + 1, i, -1.0);
        }
    }
    let mat = builder.finish();
    let factor = mat.factorize_direct().unwrap();
    let rhs_a = [1.0, 0.0, 0.0, 1.0];
    let rhs_b = [2.0, -1.0, 3.0, 0.5];
    let xa = factor.solve(&rhs_a).unwrap();
    let xb = factor.solve(&rhs_b).unwrap();
    let check_a = mat.mul_vec(&xa);
    let check_b = mat.mul_vec(&xb);
    for i in 0..4 {
        assert!((check_a[i] - rhs_a[i]).abs() < 1e-12);
        assert!((check_b[i] - rhs_b[i]).abs() < 1e-12);
    }
}

#[test]
fn fem_direct_factor_wins_linear_statics() {
    use fem::{solve_tet3d_nonlinear_nedo, HyperelasticModel, NonlinearFemConfig};
    use std::time::Instant;

    let cfg = FemConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let (lx, ly, lz) = (1.0, 0.2, 0.2);
    let mesh = TetMesh::structured_box(lx, ly, lz, 6, 2, 2);
    let youngs = 1.0e6_f64;
    let nu = 0.0_f64;
    let total_force = 500.0_f64;

    let mut bcs_comp = Vec::new();
    let mut bcs_node = Vec::new();
    let mut tip_nodes = Vec::new();
    for (i, p) in mesh.nodes.iter().enumerate() {
        if p.x.abs() < 1e-9 {
            bcs_comp.push((i * 3, 0.0));
            bcs_comp.push((i * 3 + 1, 0.0));
            bcs_comp.push((i * 3 + 2, 0.0));
            bcs_node.push((i, Vec3::ZERO));
        } else if (p.x - lx).abs() < 1e-9 {
            tip_nodes.push(i);
        }
    }
    let traction = total_force / (ly * lz);
    let mut tip_force_acc = vec![0.0_f64; mesh.nodes.len()];
    for &tet in &mesh.tets {
        let on_tip: Vec<usize> = tet.iter().copied().filter(|&vi| (mesh.nodes[vi].x - lx).abs() < 1e-9).collect();
        if on_tip.len() == 3 {
            let p0 = mesh.nodes[on_tip[0]];
            let p1 = mesh.nodes[on_tip[1]];
            let p2 = mesh.nodes[on_tip[2]];
            let area = 0.5 * (p1.y - p0.y) * (p2.z - p0.z) - 0.5 * (p1.z - p0.z) * (p2.y - p0.y);
            let f_tri = traction * area.abs() / 3.0;
            for &vi in &on_tip {
                tip_force_acc[vi] += f_tri;
            }
        }
    }
    let forces: Vec<(usize, Vec3)> = tip_force_acc
        .iter()
        .enumerate()
        .filter(|&(_, &fx)| fx > 0.0)
        .map(|(i, &fx)| (i, Vec3::new(fx, 0.0, 0.0)))
        .collect();

    let t0 = Instant::now();
    let u_direct = solve_tet3d_elasticity(&mesh, youngs, nu, &bcs_comp, &forces, &cfg).unwrap();
    let dt_direct = t0.elapsed().as_secs_f64();

    let mut nl_cfg = NonlinearFemConfig::for_mesh(&mesh, HyperelasticModel::StVenantKirchhoff);
    nl_cfg.max_iters = 60;
    let nl_res = solve_tet3d_nonlinear_nedo(&mesh, youngs, nu, &bcs_node, &forces, None, &nl_cfg).unwrap();

    let analytic_dl = total_force * lx / (youngs * ly * lz);
    let mean_ux_direct: f64 = tip_nodes.iter().map(|&i| u_direct[i * 3]).sum::<f64>() / tip_nodes.len() as f64;
    let err_direct = ((mean_ux_direct - analytic_dl) / analytic_dl).abs();
    assert!(err_direct < 1e-10, "DirectFactor linear statics should be exact: err={err_direct}");
    assert!(
        dt_direct < nl_res.elapsed_secs,
        "DirectFactor linear statics ({dt_direct:.4}s) should outperform 60-iter nonlinear NeDO ({:.4}s)",
        nl_res.elapsed_secs
    );
    assert!(nl_res.report.final_energy < nl_res.report.initial_energy);
    eprintln!(
        "FEM_LINEAR_COMPARE direct_ms={:.3} direct_rel_err={err_direct:.2e} nedo_60it_ms={:.3} nedo_grad_ratio={:.2e}",
        dt_direct * 1e3,
        nl_res.elapsed_secs * 1e3,
        nl_res.report.final_grad_rms / nl_res.report.initial_grad_rms.max(1e-12),
    );
}

#[test]
fn fem_nedo_solves_large_strain_and_inversion_without_refactorization() {
    use fem::{solve_tet3d_nonlinear_nedo, HyperelasticModel, NonlinearFemConfig};

    let (lx, ly, lz) = (1.0, 0.25, 0.25);
    let mesh = TetMesh::structured_box(lx, ly, lz, 4, 2, 2);
    let youngs = 1.0e5_f64;
    let nu = 0.35_f64;

    // Case A: Extreme 5x uniaxial stretch under Stable Neo-Hookean without sparse Hessian refactorization.
    let mut bcs_5x = Vec::new();
    let mut init_5x = mesh.nodes.clone();
    for (i, p) in mesh.nodes.iter().enumerate() {
        init_5x[i].x = p.x * 5.0;
        if p.x.abs() < 1e-9 {
            bcs_5x.push((i, Vec3::ZERO));
        } else if (p.x - lx).abs() < 1e-9 {
            bcs_5x.push((i, Vec3::new(4.0 * lx, 0.0, 0.0)));
        }
    }
    let mut cfg_nh = NonlinearFemConfig::for_mesh(&mesh, HyperelasticModel::StableNeoHookean);
    cfg_nh.max_iters = 200;
    let res_5x = solve_tet3d_nonlinear_nedo(&mesh, youngs, nu, &bcs_5x, &[], Some(&init_5x), &cfg_nh).unwrap();
    assert!(res_5x.report.final_energy < res_5x.report.initial_energy);
    assert!(res_5x.report.final_grad_rms < res_5x.report.initial_grad_rms * 0.25);
    assert!(res_5x.min_tet_jacobian > 0.5, "min_J={}", res_5x.min_tet_jacobian);

    // Case B: 100% inverted tetrahedra recovery (all interior nodes mirrored negative across x = 0).
    let mut bcs_inv = Vec::new();
    let mut init_inv = mesh.nodes.clone();
    for (i, p) in mesh.nodes.iter().enumerate() {
        if p.x.abs() < 1e-9 {
            bcs_inv.push((i, Vec3::ZERO));
        } else {
            // Invert all tets by flipping x -> -x initially (free nodes recover back to rest).
            init_inv[i].x = -p.x;
        }
    }
    let mut cfg_inv = NonlinearFemConfig::for_mesh(&mesh, HyperelasticModel::StableNeoHookean);
    cfg_inv.max_iters = 250;
    cfg_inv.nedo.initial_scale = 5.0e-3;
    cfg_inv.nedo.max_log_scale = -1.0;
    let res_inv = solve_tet3d_nonlinear_nedo(&mesh, youngs, nu, &bcs_inv, &[], Some(&init_inv), &cfg_inv).unwrap();
    assert!(
        res_inv.min_tet_jacobian > 0.5,
        "100% inverted tet mesh failed to recover positive Jacobians: min_J={}",
        res_inv.min_tet_jacobian
    );
    assert!(res_inv.report.final_energy < res_inv.report.initial_energy * 0.05);

    // Case C: StVenantKirchhoff finite-strain bending under tip shear load.
    let mut bcs_stvk = Vec::new();
    let mut forces_stvk = Vec::new();
    for (i, p) in mesh.nodes.iter().enumerate() {
        if p.x.abs() < 1e-9 {
            bcs_stvk.push((i, Vec3::ZERO));
        } else if (p.x - lx).abs() < 1e-9 {
            forces_stvk.push((i, Vec3::new(0.0, -2.0, 0.0)));
        }
    }
    let mut cfg_stvk = NonlinearFemConfig::for_mesh(&mesh, HyperelasticModel::StVenantKirchhoff);
    cfg_stvk.max_iters = 200;
    let res_stvk = solve_tet3d_nonlinear_nedo(&mesh, youngs, nu, &bcs_stvk, &forces_stvk, None, &cfg_stvk).unwrap();
    assert!(res_stvk.report.final_energy < res_stvk.report.initial_energy);
    assert!(res_stvk.min_tet_jacobian > 0.3);
    eprintln!(
        "FEM_NONLINEAR_NEDO 5x_E_ratio={:.3e} inv_min_J={:.3} stvk_grad_ratio={:.3e}",
        res_5x.report.final_energy / res_5x.report.initial_energy,
        res_inv.min_tet_jacobian,
        res_stvk.report.final_grad_rms / res_stvk.report.initial_grad_rms.max(1e-12),
    );
}
