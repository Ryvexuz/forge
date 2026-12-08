use std::path::PathBuf;

use multiphysics::{
    solve_bimetallic_strip, solve_coupled_thermo_bar, solve_weak_form_1d,
    timoshenko_bimetallic_tip_deflection, ConfigError, MultiPhysicsConfig, MultiPhysicsError,
};

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn multiphysics_inventory_and_rejections() {
    let cfg = MultiPhysicsConfig::load_from_crate_dir(&crate_dir()).unwrap();
    assert!(cfg.bimetallic_tol_rel <= 0.01);
    assert_eq!(MultiPhysicsConfig::parse_toml_str("bad"), Err(ConfigError::MalformedLine(1)));
}

#[test]
fn multiphysics_weak_form_poisson_reference() {
    let cfg = MultiPhysicsConfig::load_from_crate_dir(&crate_dir()).unwrap();
    // -u''(x) = 2 on [0, 1], u(0)=0, u(1)=0 => exact u(x) = x*(1 - x)
    let n_elems = 32;
    let u = solve_weak_form_1d(1.0, n_elems, cfg.max_elems, 1.0, 0.0, |_| 2.0, &[(0, 0.0), (n_elems, 0.0)]).unwrap();
    for (i, &ui) in u.iter().enumerate() {
        let x = i as f64 / n_elems as f64;
        let exact = x * (1.0 - x);
        assert!((ui - exact).abs() <= cfg.poisson_tol, "x={x}: {ui} vs {exact}");
    }
}

#[test]
fn multiphysics_free_and_constrained_thermal_expansion() {
    let cfg = MultiPhysicsConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let (l, area, e, alpha, dt) = (2.0, 0.01, 200e9, 12e-6, 100.0);

    let (_t, _u, free_res) = solve_coupled_thermo_bar(l, area, e, alpha, 50.0, 10, cfg.max_elems, 100.0, 100.0, 0.0, false).unwrap();
    let exact_dl = alpha * l * dt;
    assert!((free_res.elongation - exact_dl).abs() <= cfg.thermal_tol);

    let (_t2, _u2, clamped_res) = solve_coupled_thermo_bar(l, area, e, alpha, 50.0, 10, cfg.max_elems, 100.0, 100.0, 0.0, true).unwrap();
    let exact_stress = -e * alpha * dt;
    assert!(((clamped_res.constrained_stress - exact_stress) / exact_stress).abs() <= 1e-6);
}

#[test]
fn multiphysics_bimetallic_strip_timoshenko_reference() {
    let cfg = MultiPhysicsConfig::load_from_crate_dir(&crate_dir()).unwrap();
    let (l, w, t1, t2, e1, e2, a1, a2, dt) = (0.20, 0.01, 0.001, 0.001, 200e9, 100e9, 12e-6, 24e-6, 80.0);
    let fem_tip = solve_bimetallic_strip(l, w, t1, t2, e1, e2, a1, a2, dt, 32, cfg.max_elems).unwrap();
    let analytic = timoshenko_bimetallic_tip_deflection(l, t1, t2, e1, e2, a1, a2, dt);
    let rel_err = ((fem_tip.abs() - analytic.abs()) / analytic.abs()).abs();
    assert!(rel_err <= cfg.bimetallic_tol_rel, "fem={fem_tip} analytic={analytic} rel_err={rel_err}");
}

#[test]
fn multiphysics_rejects_singular_bc_and_bad_params() {
    let cfg = MultiPhysicsConfig::load_from_crate_dir(&crate_dir()).unwrap();
    assert_eq!(
        solve_weak_form_1d(1.0, 8, cfg.max_elems, 1.0, 0.0, |_| 1.0, &[]),
        Err(MultiPhysicsError::SingularSystem)
    );
    assert!(matches!(
        solve_weak_form_1d(-1.0, 8, cfg.max_elems, 1.0, 1.0, |_| 1.0, &[]),
        Err(MultiPhysicsError::InvalidParams(_))
    ));
}
