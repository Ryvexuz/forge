//! Stefan-Boltzmann radiative faces solved by damped Newton-Raphson, checked
//! against radiative equilibrium, a closed-form 1D slab with convection and
//! radiation, finite-difference tangents and global energy balance; and the
//! transient thermo-elastic history driver converging to the steady
//! thermo-elastic solution.

use fem::{ElasticMaterial, FemConfig, TetMesh};
use multiphysics::{
    BoundaryFace, CoupledThermalProblem, CoupledThermoElasticProblem, MultiPhysicsConfig,
    MultiPhysicsError, NonlinearThermalOptions, NonlinearThermalSolution, RadiativeFace,
    STEFAN_BOLTZMANN_W_M2_K4, ThermalGeometry, ThermalMaterial,
};
use std::path::Path;

const SIGMA: f64 = STEFAN_BOLTZMANN_W_M2_K4;

fn configs() -> (FemConfig, MultiPhysicsConfig) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    (
        FemConfig::load_from_crate_dir(&dir.join("../fem")).unwrap(),
        MultiPhysicsConfig::load_from_crate_dir(dir).unwrap(),
    )
}

fn limits() -> MultiPhysicsConfig {
    configs().1
}

fn rel(a: f64, b: f64) -> f64 {
    (a - b).abs() / b.abs()
}

fn uniform_bar(len: f64, n: usize, area: f64, k: f64) -> CoupledThermalProblem {
    CoupledThermalProblem::new(
        ThermalGeometry::Bar {
            x_m: (0..=n).map(|i| len * i as f64 / n as f64).collect(),
            area_m2: area,
        },
        vec![ThermalMaterial::conductive(k)],
        vec![0; n],
    )
}

fn tet_box(lx: f64, ly: f64, lz: f64, nx: usize, ny: usize, nz: usize) -> CoupledThermalProblem {
    let mesh = TetMesh::structured_box(lx, ly, lz, nx, ny, nz);
    let n = mesh.tets.len();
    CoupledThermalProblem::new(
        ThermalGeometry::Tet(mesh),
        vec![ThermalMaterial {
            conductivity_w_m_k: 45.0,
            density_kg_m3: 7800.0,
            specific_heat_j_kg_k: 480.0,
        }],
        vec![0; n],
    )
}

fn invalid_msg(err: MultiPhysicsError) -> &'static str {
    match err {
        MultiPhysicsError::InvalidParams(m) => m,
        other => panic!("expected InvalidParams, got {other:?}"),
    }
}

/// The global energy residual is the sum of the free-node Newton residuals,
/// so it is bounded by `sqrt(free nodes) * |R|_2`.
fn closure_bound(s: &NonlinearThermalSolution) -> f64 {
    (s.thermal.temperatures_k.len() as f64).sqrt() * s.residual_norm_w.max(s.tolerance_w)
}

#[test]
fn stefan_boltzmann_constant_is_codata() {
    assert_eq!(STEFAN_BOLTZMANN_W_M2_K4, 5.670_374_419e-8);
}

#[test]
fn radiative_equilibrium_at_ambient_is_exactly_invariant() {
    let t = 612.5;
    let mut p = tet_box(0.1, 0.06, 0.05, 3, 2, 2);
    for face in p.boundary_faces() {
        p.add_radiation(face, 0.7, t).unwrap();
    }
    let s = p.solve_steady_nonlinear(&limits()).unwrap();
    assert_eq!(s.iterations, 0);
    assert!(s.thermal.temperatures_k.iter().all(|&x| x == t));
    assert!(s.radiation_heat_in_w.iter().all(|&q| q == 0.0));
    assert_eq!(s.thermal.energy.radiation_w, 0.0);
    assert!(s.thermal.energy.residual_w.abs() < 1e-12);
    assert!(s.residual_norm_w <= s.tolerance_w || s.converged_on_step);

    // Bar with a fixed end, convection and radiation all at the same level.
    let mut b = uniform_bar(0.3, 6, 0.01, 15.0);
    b.fix_temperature(0, t)
        .add_convection(BoundaryFace::BarEnd(6), 25.0, t);
    b.add_radiation(BoundaryFace::BarEnd(6), 0.9, t).unwrap();
    let s = b.solve_steady_nonlinear(&limits()).unwrap();
    assert!(s.thermal.temperatures_k.iter().all(|&x| x == t));
    assert_eq!(s.radiation_heat_in_w, vec![0.0]);
    assert!(s.thermal.dirichlet_heat_in_w[0].abs() < 1e-12);

    // Starting away from equilibrium, Newton returns to the constant field.
    let opts = NonlinearThermalOptions {
        initial_k: Some(vec![t + 180.0; p.node_count()]),
        ..NonlinearThermalOptions::default()
    };
    let s = p.solve_steady_nonlinear_with(&limits(), &opts).unwrap();
    assert!(s.iterations > 0);
    for &x in &s.thermal.temperatures_k {
        assert!(rel(x, t) < 1e-12, "{x}");
    }
    let total: f64 = s.radiation_heat_in_w.iter().map(|q| q.abs()).sum();
    assert!(total < 1e-8, "{total}");
}

/// Exact surface temperature of a slab held at `t0` on one side, with
/// convection to `ta` and radiation to `tr` on the other.
fn slab_surface_temperature(k: f64, len: f64, t0: f64, h: f64, ta: f64, eps: f64, tr: f64) -> f64 {
    let f = |tl: f64| k * (t0 - tl) / len - h * (tl - ta) - eps * SIGMA * (tl.powi(4) - tr.powi(4));
    let (mut lo, mut hi) = (1.0, t0);
    assert!(f(lo) > 0.0 && f(hi) < 0.0);
    for _ in 0..200 {
        let mid = 0.5 * (lo + hi);
        if f(mid) > 0.0 { lo = mid } else { hi = mid }
    }
    0.5 * (lo + hi)
}

#[test]
fn slab_with_convection_and_radiation_matches_closed_form_and_balances_energy() {
    let (k, len, area, n) = (1.2, 0.08, 0.5, 10);
    let (t0, h, ta, eps, tr) = (1100.0, 18.0, 300.0, 0.85, 250.0);
    let mut p = uniform_bar(len, n, area, k);
    p.fix_temperature(0, t0)
        .add_convection(BoundaryFace::BarEnd(n), h, ta);
    p.add_radiation(BoundaryFace::BarEnd(n), eps, tr).unwrap();
    let s = p.solve_steady_nonlinear(&limits()).unwrap();
    let tl = slab_surface_temperature(k, len, t0, h, ta, eps, tr);
    let temps = &s.thermal.temperatures_k;
    // Linear elements without sources are nodally exact in 1D.
    for (i, &x) in temps.iter().enumerate() {
        let exact = t0 + (tl - t0) * i as f64 / n as f64;
        assert!(rel(x, exact) < 1e-11, "node {i}: {x} vs {exact}");
    }
    let q_cond = k * area * (t0 - tl) / len;
    assert!(rel(s.thermal.dirichlet_heat_in_w[0], q_cond) < 1e-9);
    assert!(rel(s.thermal.convection_heat_in_w[0], h * area * (ta - tl)) < 1e-9);
    let q_rad = eps * SIGMA * area * (tr.powi(4) - tl.powi(4));
    assert!(rel(s.radiation_heat_in_w[0], q_rad) < 1e-9);
    assert_eq!(s.thermal.energy.radiation_w, s.radiation_heat_in_w[0]);
    // Flux conservation: what enters at the hot face leaves by convection and radiation.
    let e = s.thermal.energy;
    assert!(e.relative_residual < 1e-10, "{e:?}");
    assert!(e.residual_w.abs() <= closure_bound(&s), "{e:?}");
    assert!(rel(e.dirichlet_w, -(e.convection_w + e.radiation_w)) < 1e-10);
    // Uniform conductive flux through every element.
    for f in &s.thermal.element_heat_flux_w_m2 {
        assert!(rel(f.x, q_cond / area) < 1e-9);
    }
    // Nodal residual vanishes at free nodes and is minus the reaction at the fixed one.
    let r = p.nonlinear_residual_w(&limits(), temps).unwrap();
    for &v in &r[1..] {
        assert!(v.abs() <= s.tolerance_w.max(s.residual_norm_w));
    }
    assert!(rel(-r[0], s.thermal.dirichlet_heat_in_w[0]) < 1e-12);
}

#[test]
fn tet_box_with_source_convection_and_radiation_balances_energy() {
    let mut p = tet_box(0.12, 0.05, 0.04, 4, 2, 2);
    for e in 0..p.element_count() {
        p.add_volumetric_source(e, 2.0e6);
    }
    let hot = p.boundary_faces_where(|c| c.x > 0.12 - 1e-9);
    let sides = p.boundary_faces_where(|c| c.y < 1e-9 || c.y > 0.05 - 1e-9);
    for f in hot {
        p.add_radiation(f, 0.6, 400.0).unwrap();
    }
    for f in sides {
        p.add_convection(f, 30.0, 290.0);
        p.add_radiation(f, 0.3, 280.0).unwrap();
    }
    let s = p.solve_steady_nonlinear(&limits()).unwrap();
    let e = s.thermal.energy;
    assert!(e.relative_residual < 1e-10, "{e:?}");
    assert!(e.residual_w.abs() <= closure_bound(&s), "{e:?}");
    assert!(rel(e.source_w, 2.0e6 * 0.12 * 0.05 * 0.04) < 1e-12);
    assert!(rel(-(e.convection_w + e.radiation_w), e.source_w) < 1e-10);
    assert!(e.radiation_w < 0.0);
    assert_eq!(e.radiation_w, s.radiation_heat_in_w.iter().sum::<f64>());
    assert!(s.thermal.temperatures_k.iter().all(|&t| t > 400.0));
}

/// Radiation-dominated bar used by the Newton tests.
fn newton_bar() -> CoupledThermalProblem {
    let n = 12;
    let mut p = uniform_bar(0.05, n, 0.02, 3.0);
    for e in 0..n {
        p.add_volumetric_source(e, 4.0e6);
    }
    p.add_convection(BoundaryFace::BarEnd(0), 5.0, 300.0);
    p.add_radiation(BoundaryFace::BarEnd(0), 0.4, 320.0)
        .unwrap();
    p.add_radiation(BoundaryFace::BarEnd(n), 0.95, 300.0)
        .unwrap();
    p
}

#[test]
fn newton_converges_quadratically_with_exact_tangent() {
    let p = newton_bar();
    let s = p.solve_steady_nonlinear(&limits()).unwrap();
    let h = &s.residual_history_w;
    assert!(s.iterations <= 12, "{h:?}");
    assert_eq!(h.len(), s.iterations + 1);
    assert!(s.residual_norm_w <= s.tolerance_w || s.converged_on_step);
    // Quadratic convergence: once the residual is small relative to the
    // start, each step roughly squares the relative error.
    let e: Vec<f64> = h.iter().map(|r| r / h[0]).collect();
    let mut checked = 0;
    for w in e.windows(2) {
        if w[0] < 1e-2 && w[1] > 1e-13 {
            assert!(w[1] < 50.0 * w[0] * w[0], "{e:?}");
            checked += 1;
        }
    }
    assert!(checked >= 1, "no asymptotic step observed: {e:?}");
    for w in h.windows(2) {
        assert!(w[1] < w[0], "{h:?}");
    }
    let r = p
        .nonlinear_residual_w(&limits(), &s.thermal.temperatures_k)
        .unwrap();
    assert!(
        r.iter()
            .all(|v| v.abs() <= s.tolerance_w.max(s.residual_norm_w))
    );
    assert!(s.thermal.energy.relative_residual < 1e-12);
    assert!(s.thermal.energy.residual_w.abs() <= closure_bound(&s));
}

#[test]
fn tangent_matches_central_finite_differences() {
    let face = RadiativeFace::new(BoundaryFace::BarEnd(0), 0.8, 350.0).unwrap();
    for t in [50.0, 300.0, 350.0, 900.0, 2500.0] {
        let d = 1e-5 * t;
        let fd = -(face.net_flux_in_w_m2(t + d) - face.net_flux_in_w_m2(t - d)) / (2.0 * d);
        assert!(rel(face.tangent_w_m2_k(t), fd) < 1e-8, "{t}");
        assert!(rel(face.tangent_w_m2_k(t), 4.0 * 0.8 * SIGMA * t.powi(3)) < 1e-15);
    }
    assert_eq!(face.net_flux_in_w_m2(350.0), 0.0);

    let mut p = tet_box(0.1, 0.05, 0.05, 2, 2, 2);
    for (i, f) in p.boundary_faces().into_iter().enumerate() {
        if i % 3 == 0 {
            p.add_convection(f, 12.0, 310.0);
        }
        p.add_radiation(f, 0.2 + 0.05 * (i % 10) as f64, 280.0 + i as f64)
            .unwrap();
    }
    p.fix_temperature(0, 700.0);
    let n = p.node_count();
    let temps: Vec<f64> = (0..n)
        .map(|i| 500.0 + 37.0 * ((i * 7) % 11) as f64)
        .collect();
    let v: Vec<f64> = (0..n).map(|i| ((i * 5) % 7) as f64 - 3.0).collect();
    let jv = p.nonlinear_tangent_apply(&limits(), &temps, &v).unwrap();
    let step = 1e-3;
    let shift = |sgn: f64| -> Vec<f64> {
        temps
            .iter()
            .zip(&v)
            .map(|(t, d)| t + sgn * step * d)
            .collect()
    };
    let rp = p.nonlinear_residual_w(&limits(), &shift(1.0)).unwrap();
    let rm = p.nonlinear_residual_w(&limits(), &shift(-1.0)).unwrap();
    let scale = jv.iter().map(|x| x.abs()).fold(0.0, f64::max);
    for i in 0..n {
        let fd = -(rp[i] - rm[i]) / (2.0 * step);
        assert!(
            (fd - jv[i]).abs() < 1e-7 * scale,
            "node {i}: {fd} vs {}",
            jv[i]
        );
    }
}

#[test]
fn damped_newton_recovers_from_far_initial_guesses() {
    let p = newton_bar();
    let reference = p.solve_steady_nonlinear(&limits()).unwrap();
    for guess in [5.0, 1.0e5] {
        let opts = NonlinearThermalOptions {
            initial_k: Some(vec![guess; p.node_count()]),
            max_iterations: 200,
            ..NonlinearThermalOptions::default()
        };
        let s = p.solve_steady_nonlinear_with(&limits(), &opts).unwrap();
        for (a, b) in s
            .thermal
            .temperatures_k
            .iter()
            .zip(&reference.thermal.temperatures_k)
        {
            assert!(rel(*a, *b) < 1e-10, "guess {guess}: {a} vs {b}");
        }
        if guess < 10.0 {
            // A full Newton step from near 0 K overshoots by orders of
            // magnitude; the line search must halve it.
            assert!(s.step_halvings > 0, "{s:?}");
        }
        for w in s.residual_history_w.windows(2) {
            assert!(w[1] < w[0]);
        }
    }
}

#[test]
fn non_convergence_and_line_search_limits_fail_closed() {
    let p = newton_bar();
    let far = Some(vec![5.0; p.node_count()]);
    let opts = NonlinearThermalOptions {
        initial_k: far.clone(),
        max_iterations: 2,
        ..NonlinearThermalOptions::default()
    };
    let msg = invalid_msg(p.solve_steady_nonlinear_with(&limits(), &opts).unwrap_err());
    assert!(msg.contains("did not converge"), "{msg}");
    let opts = NonlinearThermalOptions {
        initial_k: far,
        max_step_halvings: 0,
        ..NonlinearThermalOptions::default()
    };
    let msg = invalid_msg(p.solve_steady_nonlinear_with(&limits(), &opts).unwrap_err());
    assert!(msg.contains("line search"), "{msg}");
    for bad in [
        NonlinearThermalOptions {
            max_iterations: 0,
            ..NonlinearThermalOptions::default()
        },
        NonlinearThermalOptions {
            residual_abs_tol_w: 0.0,
            residual_rel_tol: 0.0,
            ..NonlinearThermalOptions::default()
        },
        NonlinearThermalOptions {
            residual_rel_tol: f64::NAN,
            ..NonlinearThermalOptions::default()
        },
        NonlinearThermalOptions {
            residual_abs_tol_w: -1.0,
            ..NonlinearThermalOptions::default()
        },
    ] {
        assert!(p.solve_steady_nonlinear_with(&limits(), &bad).is_err());
    }
}

#[test]
fn overflowing_radiation_residual_fails_closed() {
    // T_amb^4 overflows f64, so the residual and its scale are +inf; an
    // `inf <= inf` threshold test must not report convergence.
    let mut p = uniform_bar(0.1, 4, 0.01, 10.0);
    p.fix_temperature(0, 300.0);
    p.add_radiation(BoundaryFace::BarEnd(4), 0.5, 1e100)
        .unwrap();
    let opts = NonlinearThermalOptions {
        initial_k: Some(vec![300.0; 5]),
        ..NonlinearThermalOptions::default()
    };
    let msg = invalid_msg(p.solve_steady_nonlinear_with(&limits(), &opts).unwrap_err());
    assert!(msg.contains("not finite"), "{msg}");
    // Default start (mean of 300 K and 1e100 K): T^4 overflows too.
    let msg = invalid_msg(p.solve_steady_nonlinear(&limits()).unwrap_err());
    assert!(msg.contains("not finite"), "{msg}");
}

/// Bar held at 300 K at both ends with a heat sink strong enough that the
/// linear solution dips far below 0 K at mid-span.
fn overcooled_bar() -> CoupledThermalProblem {
    let n = 8;
    let mut p = uniform_bar(1.0, n, 1.0, 1.0);
    for e in 0..n {
        p.add_volumetric_source(e, -1.0e5);
    }
    p.fix_temperature(0, 300.0);
    p.fix_temperature(n, 300.0);
    p
}

#[test]
fn step_criterion_never_accepts_non_positive_kelvin() {
    // The exact Newton step lands below 0 K. A permissive step_rel_tol
    // must not let the step criterion accept it.
    let p = overcooled_bar();
    for step_rel_tol in [1e-13, 1.0, 1e6] {
        let opts = NonlinearThermalOptions {
            step_rel_tol,
            ..NonlinearThermalOptions::default()
        };
        match p.solve_steady_nonlinear_with(&limits(), &opts) {
            Ok(s) => panic!("step_rel_tol {step_rel_tol}: accepted {s:?}"),
            Err(e) => {
                invalid_msg(e);
            }
        }
    }
}

#[test]
fn zero_step_rel_tol_disables_step_criterion() {
    let p = newton_bar();
    let opts = NonlinearThermalOptions {
        step_rel_tol: 0.0,
        residual_rel_tol: 1e-11,
        ..NonlinearThermalOptions::default()
    };
    let s = p.solve_steady_nonlinear_with(&limits(), &opts).unwrap();
    assert!(!s.converged_on_step, "{s:?}");
    assert!(s.residual_norm_w <= s.tolerance_w, "{s:?}");
    // An unreachable residual tolerance with the step criterion disabled
    // must fail closed rather than stop on a (possibly zero) step.
    let opts = NonlinearThermalOptions {
        step_rel_tol: 0.0,
        residual_abs_tol_w: 0.0,
        residual_rel_tol: 1e-300,
        ..NonlinearThermalOptions::default()
    };
    match p.solve_steady_nonlinear_with(&limits(), &opts) {
        Ok(s) => panic!("converged on an unreachable tolerance: {s:?}"),
        Err(e) => {
            invalid_msg(e);
        }
    }
    // A residual (~1e-151 W) above tolerance whose Newton step (~1e-331 K)
    // underflows to exactly zero: `0 <= 0 * max T` must not count as step
    // convergence. The tiny (subnormal but positive) kelvin keeps `K T`
    // from absorbing the load in round-off.
    let t0 = 1e-320;
    let mut stiff = uniform_bar(1.0, 2, 1.0, 1e180);
    for e in 0..2 {
        stiff.add_volumetric_source(e, 1e-150);
    }
    stiff.fix_temperature(0, t0);
    let opts = NonlinearThermalOptions {
        step_rel_tol: 0.0,
        residual_abs_tol_w: 1e-200,
        residual_rel_tol: 0.0,
        initial_k: Some(vec![t0; 3]),
        ..NonlinearThermalOptions::default()
    };
    match stiff.solve_steady_nonlinear_with(&limits(), &opts) {
        Ok(s) => panic!("zero step accepted with step_rel_tol = 0: {s:?}"),
        Err(e) => {
            let msg = invalid_msg(e);
            assert!(msg.contains("line search"), "{msg}");
        }
    }
}

#[test]
fn invalid_radiation_inputs_are_rejected() {
    let mut p = uniform_bar(0.1, 4, 0.01, 10.0);
    let end = BoundaryFace::BarEnd(4);
    for eps in [0.0, -0.1, 1.0 + 1e-12, 1.5, f64::NAN, f64::INFINITY] {
        assert!(p.add_radiation(end, eps, 300.0).is_err(), "{eps}");
    }
    for amb in [0.0, -5.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(p.add_radiation(end, 0.5, amb).is_err(), "{amb}");
    }
    assert!(p.radiative_faces().is_empty());
    assert!(RadiativeFace::new(end, 1.0, 1e-3).is_ok());

    // Non-positive kelvin: fixed temperatures, initial guesses, probes.
    let mut q = p.clone();
    q.add_radiation(end, 1.0, 300.0).unwrap();
    assert_eq!(q.radiative_faces().len(), 1);
    let mut cold = q.clone();
    cold.fix_temperature(0, 0.0);
    assert!(cold.solve_steady_nonlinear(&limits()).is_err());
    let mut neg = q.clone();
    neg.fix_temperature(0, -10.0);
    assert!(neg.solve_steady_nonlinear(&limits()).is_err());
    for init in [
        vec![0.0; 5],
        vec![-1.0; 5],
        vec![f64::NAN; 5],
        vec![f64::INFINITY; 5],
        vec![300.0; 4],
    ] {
        let opts = NonlinearThermalOptions {
            initial_k: Some(init.clone()),
            ..NonlinearThermalOptions::default()
        };
        assert!(q.solve_steady_nonlinear_with(&limits(), &opts).is_err());
        assert!(q.nonlinear_residual_w(&limits(), &init).is_err());
    }
    assert!(
        q.nonlinear_tangent_apply(&limits(), &[300.0; 5], &[f64::NAN; 5])
            .is_err()
    );

    // Linear solvers refuse to drop the radiative faces silently.
    q.fix_temperature(0, 400.0);
    assert!(q.solve_steady(&limits()).is_err());
    let mut tq = CoupledThermalProblem::new(
        q.geometry().clone(),
        vec![ThermalMaterial {
            conductivity_w_m_k: 10.0,
            density_kg_m3: 1000.0,
            specific_heat_j_kg_k: 500.0,
        }],
        vec![0; 4],
    );
    tq.add_radiation(end, 0.5, 300.0).unwrap();
    assert!(tq.solve_transient(&limits(), &[300.0; 5], 1.0, 2).is_err());
    assert!(q.solve_steady_nonlinear(&limits()).is_ok());

    // A face that is not on the boundary fails at solve time.
    let mut interior = p.clone();
    interior.fix_temperature(0, 400.0);
    interior
        .add_radiation(BoundaryFace::BarEnd(2), 0.5, 300.0)
        .unwrap();
    assert!(interior.solve_steady_nonlinear(&limits()).is_err());

    // Nothing anchors an insulated bar with no radiation or fixed node.
    let opts = NonlinearThermalOptions {
        initial_k: Some(vec![300.0; 5]),
        ..NonlinearThermalOptions::default()
    };
    assert_eq!(
        p.solve_steady_nonlinear_with(&limits(), &opts).unwrap_err(),
        MultiPhysicsError::SingularSystem
    );
}

const STEEL: ElasticMaterial = ElasticMaterial {
    youngs_pa: 200e9,
    poisson: 0.3,
    alpha_per_k: 12e-6,
};
const T_REF: f64 = 293.15;

#[test]
fn transient_thermo_elastic_history_converges_to_steady_solution() {
    let (fem_cfg, mp) = configs();
    let (lx, ly, lz) = (0.2, 0.04, 0.04);
    let mut thermal = tet_box(lx, ly, lz, 5, 1, 1);
    let mesh = match thermal.geometry() {
        ThermalGeometry::Tet(m) => m.clone(),
        ThermalGeometry::Bar { .. } => unreachable!(),
    };
    let hot = 450.0;
    let root: Vec<usize> = (0..mesh.nodes.len())
        .filter(|&i| mesh.nodes[i].x.abs() < 1e-12)
        .collect();
    for &n in &root {
        thermal.fix_temperature(n, hot);
    }
    for f in thermal.boundary_faces_where(|c| c.x > lx - 1e-9) {
        thermal.add_convection(f, 400.0, T_REF);
    }
    let mut te = CoupledThermoElasticProblem::new(&thermal, vec![STEEL], T_REF).unwrap();
    for &n in &root {
        te.clamp_node(n);
    }
    let steady_t = thermal.solve_steady(&mp).unwrap();
    let steady = te.solve(&steady_t, &fem_cfg).unwrap();
    let steady_u = (0..mesh.nodes.len())
        .map(|n| steady.elastic.displacement(n).length())
        .fold(0.0, f64::max);
    let steady_vm = steady
        .elastic
        .element_von_mises_pa
        .iter()
        .copied()
        .fold(0.0, f64::max);
    assert!(steady_u > 0.0 && steady_vm > 0.0);

    let steps = 60;
    let dt = 400.0;
    let initial = vec![T_REF; mesh.nodes.len()];
    let hist = te
        .solve_transient(&thermal, &mp, &fem_cfg, &initial, dt, steps)
        .unwrap();
    assert_eq!(hist.steps.len(), steps);
    for (i, s) in hist.steps.iter().enumerate() {
        assert!(rel(s.time_s, (i + 1) as f64 * dt) < 1e-14);
        assert!(s.peak_temperature_k <= hot + 1e-9);
        assert!(s.min_temperature_k > 0.0);
        assert!(s.peak_von_mises_pa >= 0.0 && s.peak_abs_stress_pa >= 0.0);
        assert!(s.thermal_energy.relative_residual < 1e-9);
    }
    // Monotone approach: the displacement error never grows and the mean
    // temperature rises toward the steady field.
    let err_u: Vec<f64> = hist
        .steps
        .iter()
        .map(|s| (s.peak_displacement_m - steady_u).abs() / steady_u)
        .collect();
    for w in err_u.windows(2) {
        assert!(w[1] <= w[0] * (1.0 + 1e-12), "{err_u:?}");
    }
    for w in hist.steps.windows(2) {
        assert!(w[1].peak_displacement_m >= w[0].peak_displacement_m * (1.0 - 1e-12));
    }
    // Asymptotic: the last step matches the steady thermo-elastic solution.
    let last = hist.steps.last().unwrap();
    assert!(*err_u.last().unwrap() < 1e-6, "{err_u:?}");
    assert!(rel(last.peak_von_mises_pa, steady_vm) < 1e-6);
    assert!(
        last.thermal_energy.storage_rate_w.abs() < 1e-6 * last.thermal_energy.dirichlet_w.abs()
    );
    let fin = &hist.final_solution;
    let du = fin
        .elastic
        .displacements
        .iter()
        .zip(&steady.elastic.displacements)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f64::max);
    assert!(du < 1e-6 * steady_u, "{du}");
    for (a, b) in fin
        .elastic
        .element_stress_pa
        .iter()
        .zip(&steady.elastic.element_stress_pa)
    {
        for c in 0..6 {
            assert!((a[c] - b[c]).abs() < 1e-6 * steady_vm);
        }
    }
    // Envelope summary agrees with the per-step records.
    let max_u = hist
        .steps
        .iter()
        .map(|s| s.peak_displacement_m)
        .fold(0.0, f64::max);
    assert_eq!(hist.peak_displacement_m, max_u);
    let at = hist
        .steps
        .iter()
        .find(|s| s.peak_displacement_m == max_u)
        .unwrap();
    assert_eq!(hist.peak_displacement_time_s, at.time_s);
    assert!(hist.peak_von_mises_pa >= last.peak_von_mises_pa);
    assert!(hist.peak_abs_stress_pa >= last.peak_abs_stress_pa);
    assert!(hist.peak_temperature_k <= hot + 1e-9);
    assert!(hist.peak_temperature_time_s > 0.0 && hist.peak_von_mises_time_s > 0.0);
}

#[test]
fn transient_thermo_elastic_rejects_mismatched_or_invalid_inputs() {
    let (fem_cfg, mp) = configs();
    let mut thermal = tet_box(0.1, 0.04, 0.04, 2, 1, 1);
    thermal.fix_temperature(0, 400.0);
    let mut te = CoupledThermoElasticProblem::new(&thermal, vec![STEEL], T_REF).unwrap();
    let mesh = te.mesh().clone();
    for (n, x) in mesh.nodes.iter().enumerate() {
        if x.x.abs() < 1e-12 {
            te.clamp_node(n);
        }
    }
    let n = mesh.nodes.len();
    let other = tet_box(0.1, 0.04, 0.04, 3, 1, 1);
    assert!(
        te.solve_transient(
            &other,
            &mp,
            &fem_cfg,
            &vec![T_REF; other.node_count()],
            1.0,
            1
        )
        .is_err()
    );
    let ok = vec![T_REF; n];
    assert!(
        te.solve_transient(&thermal, &mp, &fem_cfg, &ok, 0.0, 1)
            .is_err()
    );
    assert!(
        te.solve_transient(&thermal, &mp, &fem_cfg, &ok, f64::NAN, 1)
            .is_err()
    );
    assert!(
        te.solve_transient(&thermal, &mp, &fem_cfg, &ok, 1.0, 0)
            .is_err()
    );
    assert!(
        te.solve_transient(&thermal, &mp, &fem_cfg, &vec![T_REF; n - 1], 1.0, 1)
            .is_err()
    );
    let mut nan = ok.clone();
    nan[1] = f64::NAN;
    assert!(
        te.solve_transient(&thermal, &mp, &fem_cfg, &nan, 1.0, 1)
            .is_err()
    );
    // A transient that drives temperatures non-positive is rejected by the elastic step.
    let mut freezing = thermal.clone();
    freezing.fix_temperature(1, -5.0);
    assert!(
        te.solve_transient(&freezing, &mp, &fem_cfg, &ok, 1.0, 1)
            .is_err()
    );
    let h = te
        .solve_transient(&thermal, &mp, &fem_cfg, &ok, 10.0, 3)
        .unwrap();
    assert_eq!(h.steps.len(), 3);
    assert_eq!(h.final_solution.temperatures_k.len(), n);
}
