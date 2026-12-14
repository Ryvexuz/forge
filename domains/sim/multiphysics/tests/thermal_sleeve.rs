//! Analytic 3D checks for bilateral sliding walls. All quantities are SI.
//! For theta=T-Tref, normal constraints on y and z admit u=(u(x),0,0).
//! Equilibrium makes sigma_x constant. With both ends fixed, integral
//! u' dx = 0, so u' = B(theta-mean(theta)), B=alpha*(1+nu)/(1-nu).
//! Von Mises is |sigma_x-sigma_y|=E|u'|/(1+nu), sigma_y=sigma_z.
//! Mean stress on each axis is -E alpha mean(theta)/(1-2nu).
use fem::FemConfig;
use multiphysics::{AxialRestraint, MultiPhysicsConfig, ThermalBox, ThermalStudy};
use std::path::Path;

const L: f64 = 0.4;
const SIZE: [f64; 3] = [L, 0.12, 0.08];
const E: f64 = 200e9;
const NU: f64 = 0.3;
const ALPHA: f64 = 12e-6;
const B: f64 = ALPHA * (1. + NU) / (1. - NU);
const K: f64 = 45.;
const Q: f64 = 72_000.;
const T0: f64 = 300.;
const D: f64 = Q * L * L / (2. * K);
const VM: f64 = E * ALPHA * D / (1. - NU);

fn fixture(n: usize) -> ThermalBox {
    ThermalBox {
        size_m: SIZE,
        cells: [4 * n, n, n],
        conductivity_w_m_k: K,
        heat_source_w_m3: Q,
        end_k: [T0; 2],
        reference_k: T0,
        young_pa: E,
        poisson: NU,
        alpha_per_k: ALPHA,
        restraint: AxialRestraint::BothEnds,
    }
}

fn close(x: f64, expected: f64, tol: f64) {
    assert!(
        (x - expected).abs() <= tol,
        "{x:e} vs {expected:e}, tol {tol:e}"
    );
}

fn solve(b: ThermalBox) -> ThermalStudy {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"));
    let f = FemConfig::load_from_crate_dir(&path.join("../fem")).unwrap();
    let m = MultiPhysicsConfig::load_from_crate_dir(path).unwrap();
    let s = b.solve_in_sleeve(&f, &m).unwrap();
    let power = b.heat_source_w_m3 * L * SIZE[1] * SIZE[2];
    let conduct = K * SIZE[1] * SIZE[2] * (b.end_k[1] - b.end_k[0]) / L;
    close(s.generated_w, power, 1e-9);
    close(s.heat_in_w[0], -power / 2. - conduct, 1e-8);
    close(s.heat_in_w[1], -power / 2. + conduct, 1e-8);
    assert_eq!(s.mechanics.displacements.len(), s.nodes_m.len() * 3);
    assert_eq!(s.mechanics.vertex_peaks_pa.len(), s.temperatures_k.len());
    s
}

// Recover the six signed totals directly from the support rows, checking
// each normal restraint (including mid-edges) and excluding tangential pins.
fn faces(s: &ThermalStudy, ends_fixed: bool) -> [[f64; 2]; 3] {
    let mut totals = [[0.; 2]; 3];
    let mut rows = s.support_dofs.iter().copied();
    let mut forces = s.mechanics.reactions_n.iter();
    for (i, p) in s.nodes_m.iter().enumerate() {
        for (axis, x) in p.to_array().into_iter().enumerate() {
            if (axis != 0 || ends_fixed || i == 0) && (x == 0. || x == SIZE[axis]) {
                let dof = 3 * i + axis;
                assert_eq!(rows.next(), Some(dof));
                close(s.mechanics.displacements[dof], 0., 1e-13);
                totals[axis][usize::from(x != 0.)] += forces.next().unwrap();
            }
        }
    }
    assert_eq!(rows.next(), None);
    assert_eq!(forces.next(), None);
    for (axis, [a, b]) in totals.into_iter().enumerate() {
        close(a + b, 0., 1e-4);
        close(s.net_force_n.to_array()[axis], 0., 1e-4);
        close(s.net_moment_nm.to_array()[axis], 0., 1e-4);
    }
    assert_eq!(s.axial_reactions_n, totals[0]);
    println!(
        "faces_N={totals:?} net_N={:?} net_Nm={:?} heat_W={:?}",
        s.net_force_n, s.net_moment_nm, s.heat_in_w
    );
    totals
}

fn area(axis: usize) -> f64 {
    SIZE[(axis + 1) % 3] * SIZE[(axis + 2) % 3]
}

#[test]
fn fixed_heated_sleeve_refines_temperature_translation_reactions_and_stress() {
    // Internal generation gives theta=D*t*(1-t), t=x/L. Its dimensionless
    // mean and variance are 1/6 and 1/180, respectively. The stationary
    // points of u are at t=(1 +/- 1/sqrt(3))/2.
    let umax = B * D * L / (36. * 3_f64.sqrt());
    let pressure = E * ALPHA * D / (6. * (1. - 2. * NU));
    let mut errors = Vec::new();
    for n in 1..=3 {
        let s = solve(fixture(n));
        let totals = faces(&s, true);
        let mut df = 0_f64;
        for (axis, [a, b]) in totals.into_iter().enumerate() {
            let force = pressure * area(axis);
            assert!(a > 0. && b < 0.);
            df = df.max((a / force - 1.).abs()).max((b / force + 1.).abs());
        }
        let mut du = 0_f64;
        let mut dt = 0_f64;
        let mut ds = 0_f64;
        for (i, p) in s.nodes_m.iter().enumerate() {
            let t = p.x / L;
            let u = B * D * L * t * (t / 2. - t * t / 3. - 1. / 6.);
            for (axis, exact) in [u, 0., 0.].into_iter().enumerate() {
                let err = (s.mechanics.displacements[i * 3 + axis] - exact).abs();
                assert!(err.is_finite());
                du = du.max(err);
            }
            if i < s.temperatures_k.len() {
                let h = t * (1. - t);
                let terr = (s.temperatures_k[i] - T0 - D * h).abs();
                let serr = (s.mechanics.vertex_peaks_pa[i] - VM * (h - 1. / 6.).abs()).abs();
                assert!(terr.is_finite() && serr.is_finite());
                dt = dt.max(terr);
                ds = ds.max(serr);
            }
        }
        let peak = s.mechanics.max_von_mises_pa;
        let rms = s.mechanics.rms_von_mises_pa;
        println!(
            "fixed n={n} dt_K={dt:e} du_m={du:e} df_rel={df:e} peak_Pa={peak:e} rms_Pa={rms:e} vertex_error_Pa={ds:e}"
        );
        errors.push([
            dt / (D / 4.),
            du / umax,
            df,
            (peak / (VM / 6.) - 1.).abs(),
            (rms * 180_f64.sqrt() / VM - 1.).abs(),
            ds / (VM / 6.),
        ]);
    }
    for (i, tol) in [0.01, 0.07, 0.01, 0.1, 0.05, 0.15].into_iter().enumerate() {
        assert!(
            errors[2][i] < tol && errors[2][i] < errors[0][i],
            "quantity {i}: {errors:?}"
        );
    }
}

#[test]
fn sliding_ends_follow_an_affine_temperature_crossing_the_reference() {
    let b = ThermalBox {
        heat_source_w_m3: 0.,
        end_k: [285., 345.],
        restraint: AxialRestraint::Free,
        ..fixture(2)
    };
    let s = solve(b);
    let totals = faces(&s, false);
    // sigma_x=0 gives u'=B*theta and sigma_y=sigma_z=-E*alpha*theta/(1-nu).
    let modulus = E * ALPHA / (1. - NU);
    close(totals[0][0], 0., 1e-4);
    for (axis, [a, b]) in totals.into_iter().enumerate().skip(1) {
        let force = modulus * 15. * area(axis);
        close(a, force, 1e-4);
        close(b, -force, 1e-4);
    }
    for (i, p) in s.nodes_m.iter().enumerate() {
        close(
            s.mechanics.displacements[3 * i],
            B * p.x * (-15. + 30. * p.x / L),
            1e-11,
        );
        close(s.mechanics.displacements[3 * i + 1], 0., 1e-11);
        close(s.mechanics.displacements[3 * i + 2], 0., 1e-11);
        if i < s.temperatures_k.len() {
            let theta = -15. + 60. * p.x / L;
            close(s.temperatures_k[i], T0 + theta, 1e-8);
            close(s.mechanics.vertex_peaks_pa[i], modulus * theta.abs(), 0.1);
        }
    }
    close(s.mechanics.max_von_mises_pa, 45. * modulus, 0.1);
    close(s.mechanics.rms_von_mises_pa, 525_f64.sqrt() * modulus, 0.1);
}

#[test]
fn wrong_expansion_reverses_the_load_and_misses_the_reference_despite_balance() {
    let b = fixture(2);
    let right = solve(b);
    let wrong = solve(ThermalBox {
        alpha_per_k: -2. * ALPHA,
        ..b
    });
    let actual = faces(&wrong, true);
    let expected = faces(&right, true);
    for (a, b) in actual.iter().flatten().zip(expected.iter().flatten()) {
        close(*a, -2. * b, 1e-4);
    }
    assert_eq!(right.temperatures_k, wrong.temperatures_k);
    for (a, b) in wrong
        .mechanics
        .displacements
        .iter()
        .zip(&right.mechanics.displacements)
    {
        close(*a, -2. * b, 1e-11);
    }
    let reference = E * ALPHA * D * area(0) / (6. * (1. - 2. * NU));
    let rms = wrong.mechanics.rms_von_mises_pa;
    println!("wrong left_N={} rms_Pa={rms:e}", actual[0][0]);
    assert!((expected[0][0] / reference - 1.).abs() < 0.02);
    assert!(actual[0][0] < -1.9 * reference);
    close(rms, 2. * right.mechanics.rms_von_mises_pa, 0.1);
    assert!(rms > 1.8 * VM / 180_f64.sqrt());
}
