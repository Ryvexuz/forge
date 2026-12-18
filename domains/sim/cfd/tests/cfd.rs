use std::path::PathBuf;

use cfd::{CfdConfig, CfdError, ConfigError, KEpsilonState, MacCavity, solve_poiseuille_channel};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn cfd_inventory_and_rejections() {
    let cfg = CfdConfig::load_from_crate_dir(&crate_dir()).unwrap();
    assert_eq!(cfg.max_grid, 256);
    assert_eq!(
        CfdConfig::parse_toml_str("bad"),
        Err(ConfigError::MalformedLine(1))
    );
    assert_eq!(
        MacCavity::new(32, 32, 1.0, 1.0, -10.0, 1.0, cfg.max_grid).unwrap_err(),
        CfdError::InvalidPhysics("Re, domain, and u_lid must be positive finite")
    );
}

#[test]
fn cfd_poiseuille_channel_analytic_parabola() {
    let cfg = CfdConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let (ny, height, mu, neg_dp_dx) = (32_usize, 1.0, 0.05, 0.4);
    let u = solve_poiseuille_channel(ny, height, mu, neg_dp_dx, 8000).unwrap();
    let dy = height / ny as f64;
    let mut max_err = 0.0_f64;
    for (j, &uj) in u.iter().enumerate() {
        let y = j as f64 * dy;
        let exact = (neg_dp_dx / (2.0 * mu)) * y * (height - y);
        max_err = max_err.max((uj - exact).abs());
    }
    assert!(max_err <= cfg.poiseuille_tol, "Poiseuille err {max_err}");
}

#[test]
fn cfd_lid_driven_cavity_ghia_re100() {
    let cfg = CfdConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut sim = MacCavity::new(32, 32, 1.0, 1.0, 100.0, 1.0, cfg.max_grid).unwrap();
    let dt = 0.005_f64;
    let mut max_div = 0.0_f64;
    for _ in 0..2500 {
        max_div = sim.step(dt, cfg.pressure_iters, cfg.sor_omega).unwrap();
    }
    assert!(
        max_div <= cfg.div_tol,
        "divergence {max_div} > {}",
        cfg.div_tol
    );

    // Ghia, Ghia & Shin (1982) Re=100 vertical centerline u(0.5, y)
    let ghia_u: &[(f64, f64)] = &[
        (0.0000, 0.00000),
        (0.0547, -0.03717),
        (0.1016, -0.06434),
        (0.1719, -0.10150),
        (0.2813, -0.15662),
        (0.4531, -0.21090),
        (0.5000, -0.20581),
        (0.6172, -0.13641),
        (0.7344, 0.00332),
        (0.8516, 0.23151),
        (0.9531, 0.68717),
        (0.9688, 0.78871),
        (1.0000, 1.00000),
    ];
    let ghia_v: &[(f64, f64)] = &[
        (0.0000, 0.00000),
        (0.0625, 0.09233),
        (0.1563, 0.16077),
        (0.2344, 0.17527),
        (0.5000, 0.05454),
        (0.8047, -0.24533),
        (0.8594, -0.22445),
        (0.9063, -0.16914),
        (0.9453, -0.10313),
        (1.0000, 0.00000),
    ];

    let rms_u = (ghia_u
        .iter()
        .map(|&(y, u_ref)| (sim.sample_u_vertical_centerline(y) - u_ref).powi(2))
        .sum::<f64>()
        / ghia_u.len() as f64)
        .sqrt();
    let rms_v = (ghia_v
        .iter()
        .map(|&(x, v_ref)| (sim.sample_v_horizontal_centerline(x) - v_ref).powi(2))
        .sum::<f64>()
        / ghia_v.len() as f64)
        .sqrt();

    assert!(
        rms_u <= cfg.ghia_rms_tol,
        "Ghia u RMS {rms_u:.5} > {}",
        cfg.ghia_rms_tol
    );
    assert!(
        rms_v <= cfg.ghia_rms_tol,
        "Ghia v RMS {rms_v:.5} > {}",
        cfg.ghia_rms_tol
    );
}

#[test]
fn cfd_k_epsilon_turbulence_positivity_and_eddy_viscosity() {
    let mut turb = KEpsilonState::new(0.05, 0.02).unwrap();
    for _ in 0..100 {
        turb.advance(4.0, 0.01).unwrap();
        assert!(turb.k > 0.0 && turb.eps > 0.0 && turb.nu_t > 0.0);
        let expected_nut = KEpsilonState::C_MU * turb.k * turb.k / turb.eps;
        assert!((turb.nu_t - expected_nut).abs() < 1e-12);
    }
}

#[test]
fn cfd_negative_controls_reject_invalid_re_and_cfl() {
    let cfg = CfdConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let mut sim = MacCavity::new(16, 16, 1.0, 1.0, 100.0, 1.0, cfg.max_grid).unwrap();
    assert_eq!(
        sim.step(1.0, cfg.pressure_iters, cfg.sor_omega),
        Err(CfdError::UnstableCfl)
    );
}
