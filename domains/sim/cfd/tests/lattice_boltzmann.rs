use std::f64::consts::PI;

use cfd::lattice_boltzmann::{
    CS2, Lattice, LbmConfig, LbmError, MAX_CELLS, OPPOSITE, Q, VELOCITIES, WEIGHTS, collide,
    equilibrium, magic_omega_minus, moments,
};

/// Channel periodic in x with solid rows at y = 0 and y = ny - 1.
fn channel(nx: usize, height: usize, cfg: LbmConfig) -> Lattice {
    let mut lat = Lattice::new(LbmConfig {
        nx,
        ny: height + 2,
        ..cfg
    })
    .unwrap();
    for x in 0..nx {
        lat.set_solid(x, 0).unwrap();
        lat.set_solid(x, height + 1).unwrap();
    }
    lat.init_equilibrium(1.0, [0.0, 0.0]).unwrap();
    lat
}

/// Analytic Poiseuille velocity with half-way walls at y = 0.5 and y = H + 0.5.
fn poiseuille_exact(force: f64, nu: f64, height: usize, y: usize) -> f64 {
    let yf = y as f64;
    force / (2.0 * nu) * (yf - 0.5) * (height as f64 + 0.5 - yf)
}

/// Relative L2 error of the x velocity along the channel centre column.
fn poiseuille_error(lat: &Lattice, force: f64, height: usize) -> f64 {
    let nu = lat.config().viscosity();
    let mut num = 0.0;
    let mut den = 0.0;
    for y in 1..=height {
        let m = lat.macroscopic(1, y).unwrap();
        let exact = poiseuille_exact(force, nu, height, y);
        num += (m.ux - exact).powi(2);
        den += exact * exact;
    }
    (num / den).sqrt()
}

fn run_poiseuille(cfg: LbmConfig, height: usize, steps: u64) -> Lattice {
    let mut lat = channel(4, height, cfg);
    lat.run(steps).unwrap();
    lat
}

fn taylor_green(n: usize, tau: f64, u0: f64) -> Lattice {
    let mut lat = Lattice::new(LbmConfig::new(n, n, tau)).unwrap();
    let k = 2.0 * PI / n as f64;
    for y in 0..n {
        for x in 0..n {
            let (xf, yf) = (x as f64, y as f64);
            let ux = -u0 * (k * xf).cos() * (k * yf).sin();
            let uy = u0 * (k * xf).sin() * (k * yf).cos();
            let rho = 1.0 - 3.0 * u0 * u0 / 4.0 * ((2.0 * k * xf).cos() + (2.0 * k * yf).cos());
            lat.set_equilibrium(x, y, rho, [ux, uy]).unwrap();
        }
    }
    lat
}

fn taylor_green_viscosity(tau: f64) -> f64 {
    let n = 32;
    let mut lat = taylor_green(n, tau, 0.01);
    let k = 2.0 * PI / n as f64;
    lat.run(100).unwrap();
    let e1 = lat.kinetic_energy();
    let span = 400;
    lat.run(span).unwrap();
    let e2 = lat.kinetic_energy();
    // E(t) ~ exp(-2 nu (kx^2 + ky^2) t) * ... squared => exp(-4 nu k^2 t).
    (e1 / e2).ln() / (4.0 * k * k * span as f64)
}

fn mixed_setup(cfg: LbmConfig) -> Lattice {
    let mut lat = Lattice::new(cfg).unwrap();
    for y in 0..cfg.ny {
        for x in 0..cfg.nx {
            let ux = 0.02 * (2.0 * PI * y as f64 / cfg.ny as f64).sin();
            let uy = 0.01 * (2.0 * PI * x as f64 / cfg.nx as f64).cos();
            lat.set_equilibrium(x, y, 1.0, [ux, uy]).unwrap();
        }
    }
    for y in 5..8 {
        for x in 6..9 {
            lat.set_solid(x, y).unwrap();
        }
    }
    lat
}

#[test]
fn weights_sum_to_one_and_lattice_is_isotropic() {
    let sum: f64 = WEIGHTS.iter().sum();
    assert!((sum - 1.0).abs() < 1e-15);
    let mut first = [0.0; 2];
    let mut second = [[0.0; 2]; 2];
    for i in 0..Q {
        for a in 0..2 {
            let ca = f64::from(VELOCITIES[i][a]);
            first[a] += WEIGHTS[i] * ca;
            for b in 0..2 {
                second[a][b] += WEIGHTS[i] * ca * f64::from(VELOCITIES[i][b]);
            }
        }
    }
    assert!(first.iter().all(|v| v.abs() < 1e-15));
    assert!((second[0][0] - CS2).abs() < 1e-15);
    assert!((second[1][1] - CS2).abs() < 1e-15);
    assert!(second[0][1].abs() < 1e-15);
}

#[test]
fn opposite_table_reverses_velocities() {
    for i in 0..Q {
        let o = OPPOSITE[i];
        assert_eq!(OPPOSITE[o], i);
        assert_eq!(VELOCITIES[o][0], -VELOCITIES[i][0]);
        assert_eq!(VELOCITIES[o][1], -VELOCITIES[i][1]);
        assert_eq!(WEIGHTS[o], WEIGHTS[i]);
    }
}

#[test]
fn equilibrium_moments_recover_density_velocity_and_stress() {
    let rho = 1.07;
    let u = [0.04, -0.025];
    let feq = equilibrium(rho, u);
    let m = moments(&feq, [0.0, 0.0]).unwrap();
    assert!((m.rho - rho).abs() < 1e-14);
    assert!((m.ux - u[0]).abs() < 1e-15);
    assert!((m.uy - u[1]).abs() < 1e-15);
    // Second moment: rho cs^2 delta + rho u u.
    for a in 0..2 {
        for b in 0..2 {
            let pi: f64 = (0..Q)
                .map(|i| feq[i] * f64::from(VELOCITIES[i][a]) * f64::from(VELOCITIES[i][b]))
                .sum();
            let delta = if a == b { 1.0 } else { 0.0 };
            let expected = rho * CS2 * delta + rho * u[a] * u[b];
            assert!((pi - expected).abs() < 1e-14, "Pi[{a}][{b}] = {pi}");
        }
    }
    assert!(feq.iter().all(|&v| v > 0.0));
}

#[test]
fn config_rejects_tau_at_or_below_half() {
    for tau in [0.5, 0.3, 0.0, -1.0] {
        assert_eq!(
            LbmConfig::new(8, 8, tau).validate(),
            Err(LbmError::InvalidTau(tau))
        );
    }
    assert!(LbmConfig::new(8, 8, 0.500_001).validate().is_ok());
}

#[test]
fn config_rejects_nan_and_inf() {
    assert_eq!(
        LbmConfig::new(8, 8, f64::NAN).validate(),
        Err(LbmError::NonFinite("tau"))
    );
    assert_eq!(
        LbmConfig::new(8, 8, f64::INFINITY).validate(),
        Err(LbmError::NonFinite("tau"))
    );
    assert_eq!(
        LbmConfig::new(8, 8, 0.8)
            .with_body_force([f64::NAN, 0.0])
            .validate(),
        Err(LbmError::NonFinite("body_force"))
    );
    assert_eq!(
        LbmConfig::new(8, 8, 0.8)
            .with_body_force([0.0, f64::NEG_INFINITY])
            .validate(),
        Err(LbmError::NonFinite("body_force"))
    );
    assert_eq!(
        LbmConfig::new(8, 8, 0.8)
            .with_omega_minus(f64::NAN)
            .validate(),
        Err(LbmError::NonFinite("omega_minus"))
    );
}

#[test]
fn config_rejects_small_and_zero_dimensions() {
    for (nx, ny) in [(0, 8), (8, 0), (0, 0), (2, 8), (8, 2)] {
        assert_eq!(
            LbmConfig::new(nx, ny, 0.8).validate(),
            Err(LbmError::InvalidDimensions { nx, ny })
        );
    }
    assert!(LbmConfig::new(3, 3, 0.8).validate().is_ok());
}

#[test]
fn config_rejects_oversized_and_overflowing_lattices() {
    assert_eq!(
        LbmConfig::new(MAX_CELLS, 3, 0.8).validate(),
        Err(LbmError::TooLarge {
            nx: MAX_CELLS,
            ny: 3
        })
    );
    assert_eq!(
        LbmConfig::new(usize::MAX, usize::MAX, 0.8).validate(),
        Err(LbmError::TooLarge {
            nx: usize::MAX,
            ny: usize::MAX
        })
    );
}

#[test]
fn config_rejects_force_exceeding_mach_limit() {
    let cfg = LbmConfig::new(64, 64, 0.8).with_body_force([1e-3, 0.0]);
    match cfg.validate() {
        Err(LbmError::MachTooHigh { mach }) => assert!(mach > 0.3),
        other => panic!("expected MachTooHigh, got {other:?}"),
    }
    let ok = LbmConfig::new(64, 64, 0.8).with_body_force([1e-6, 1e-6]);
    assert!(ok.validate().is_ok());
    assert!(ok.force_mach_estimate() < 0.3);
}

#[test]
fn config_rejects_out_of_range_omega_minus() {
    for w in [0.0, -0.5, 2.0, 2.5] {
        assert_eq!(
            LbmConfig::new(8, 8, 0.8).with_omega_minus(w).validate(),
            Err(LbmError::InvalidOmegaMinus(w))
        );
    }
    let magic = LbmConfig::new(8, 8, 0.8).with_trt_magic();
    assert!(magic.validate().is_ok());
    let w = magic.omega_minus.unwrap();
    let lambda = (magic.tau - 0.5) * (1.0 / w - 0.5);
    assert!((lambda - 0.25).abs() < 1e-15);
}

#[test]
fn lattice_new_propagates_validation_errors() {
    assert_eq!(
        Lattice::new(LbmConfig::new(8, 8, 0.4)).unwrap_err(),
        LbmError::InvalidTau(0.4)
    );
    assert_eq!(
        Lattice::new(LbmConfig::new(1, 8, 0.8)).unwrap_err(),
        LbmError::InvalidDimensions { nx: 1, ny: 8 }
    );
    let lat = Lattice::new(LbmConfig::new(5, 4, 0.8)).unwrap();
    assert_eq!(lat.fluid_cells(), 20);
    assert!((lat.total_mass() - 20.0).abs() < 1e-13);
}

#[test]
fn cell_accessors_reject_out_of_bounds_and_solid_cells() {
    let mut lat = Lattice::new(LbmConfig::new(6, 5, 0.8)).unwrap();
    let oob = LbmError::OutOfBounds { x: 6, y: 0 };
    assert_eq!(lat.set_solid(6, 0), Err(oob));
    assert_eq!(lat.macroscopic(6, 0), Err(oob));
    assert_eq!(lat.populations(6, 0), Err(oob));
    assert_eq!(
        lat.is_solid(0, 5),
        Err(LbmError::OutOfBounds { x: 0, y: 5 })
    );
    assert_eq!(
        lat.set_equilibrium(0, 9, 1.0, [0.0, 0.0]),
        Err(LbmError::OutOfBounds { x: 0, y: 9 })
    );
    lat.set_solid(2, 3).unwrap();
    assert_eq!(lat.is_solid(2, 3), Ok(true));
    assert_eq!(
        lat.set_equilibrium(2, 3, 1.0, [0.0, 0.0]),
        Err(LbmError::SolidCell { x: 2, y: 3 })
    );
    assert_eq!(
        lat.set_populations(2, 3, [0.1; Q]),
        Err(LbmError::SolidCell { x: 2, y: 3 })
    );
    let m = lat.macroscopic(2, 3).unwrap();
    assert_eq!((m.rho, m.ux, m.uy), (0.0, 0.0, 0.0));
    assert_eq!(lat.velocity_field().len(), 30);
    assert_eq!(lat.velocity_field()[3 * 6 + 2], [0.0, 0.0]);
}

#[test]
fn init_rejects_invalid_density_and_velocity() {
    let mut lat = Lattice::new(LbmConfig::new(6, 6, 0.8)).unwrap();
    let before = lat.state_hash();
    assert_eq!(
        lat.init_equilibrium(0.0, [0.0, 0.0]),
        Err(LbmError::InvalidDensity(0.0))
    );
    assert_eq!(
        lat.init_equilibrium(-1.0, [0.0, 0.0]),
        Err(LbmError::InvalidDensity(-1.0))
    );
    assert_eq!(
        lat.init_equilibrium(f64::NAN, [0.0, 0.0]),
        Err(LbmError::NonFinite("density"))
    );
    assert_eq!(
        lat.init_equilibrium(1.0, [f64::INFINITY, 0.0]),
        Err(LbmError::NonFinite("velocity"))
    );
    assert!(matches!(
        lat.init_equilibrium(1.0, [0.5, 0.0]),
        Err(LbmError::MachTooHigh { .. })
    ));
    assert!(matches!(
        lat.set_equilibrium(1, 1, 1.0, [0.0, -0.2]),
        Err(LbmError::MachTooHigh { .. })
    ));
    assert_eq!(lat.state_hash(), before, "rejected input must not mutate");
}

#[test]
fn equilibrium_is_fixed_point_of_collision() {
    let feq = equilibrium(0.97, [0.03, -0.05]);
    for (wp, wm) in [
        (1.0 / 0.8, 1.0 / 0.8),
        (1.0 / 0.8, magic_omega_minus(0.8, 0.25)),
    ] {
        let post = collide(&feq, wp, wm, [0.0, 0.0]).unwrap();
        for i in 0..Q {
            assert!((post[i] - feq[i]).abs() < 1e-16, "dir {i}");
        }
    }
    assert!(collide(&[-0.1; Q], 1.0, 1.0, [0.0, 0.0]).is_none());
    assert!(collide(&[f64::NAN; Q], 1.0, 1.0, [0.0, 0.0]).is_none());
}

#[test]
fn uniform_equilibrium_is_fixed_point_of_step() {
    for cfg in [
        LbmConfig::new(7, 5, 0.9),
        LbmConfig::new(7, 5, 0.9).with_trt_magic(),
    ] {
        let mut lat = Lattice::new(cfg).unwrap();
        lat.init_equilibrium(1.02, [0.05, 0.02]).unwrap();
        let start = lat.populations(3, 2).unwrap();
        lat.run(20).unwrap();
        for y in 0..5 {
            for x in 0..7 {
                let f = lat.populations(x, y).unwrap();
                for i in 0..Q {
                    assert!((f[i] - start[i]).abs() < 1e-15);
                }
            }
        }
        let m = lat.macroscopic(4, 4).unwrap();
        assert!((m.ux - 0.05).abs() < 1e-15 && (m.uy - 0.02).abs() < 1e-15);
    }
}

#[test]
fn mass_is_conserved_over_1000_steps_with_walls_obstacle_and_force() {
    for cfg in [
        LbmConfig::new(16, 14, 0.7).with_body_force([2e-6, -1e-6]),
        LbmConfig::new(16, 14, 0.7)
            .with_body_force([2e-6, -1e-6])
            .with_trt_magic(),
    ] {
        let mut lat = mixed_setup(cfg);
        for x in 0..16 {
            lat.set_solid(x, 0).unwrap();
            lat.set_solid(x, 13).unwrap();
        }
        let m0 = lat.total_mass();
        lat.run(1000).unwrap();
        let rel = (lat.total_mass() - m0).abs() / m0;
        assert!(rel < 1e-12, "relative mass drift {rel}");
        assert_eq!(lat.steps(), 1000);
    }
}

#[test]
fn momentum_is_conserved_in_periodic_box() {
    let cfg = LbmConfig::new(12, 10, 0.65);
    let mut lat = Lattice::new(cfg).unwrap();
    for y in 0..10 {
        for x in 0..12 {
            let ux = 0.03 * (2.0 * PI * y as f64 / 10.0).sin() + 0.01;
            let uy = 0.02 * (2.0 * PI * x as f64 / 12.0).cos() - 0.005;
            lat.set_equilibrium(x, y, 1.0 + 0.01 * ((x + y) % 3) as f64, [ux, uy])
                .unwrap();
        }
    }
    let p0 = lat.total_momentum();
    lat.run(500).unwrap();
    let p1 = lat.total_momentum();
    assert!((p1[0] - p0[0]).abs() < 1e-12, "{p0:?} -> {p1:?}");
    assert!((p1[1] - p0[1]).abs() < 1e-12, "{p0:?} -> {p1:?}");
}

#[test]
fn body_force_adds_exact_momentum_per_step() {
    let force = [3e-6, -2e-6];
    let mut lat = Lattice::new(LbmConfig::new(10, 8, 0.8).with_body_force(force)).unwrap();
    let cells = lat.fluid_cells() as f64;
    let p0 = lat.total_momentum();
    assert!(p0[0].abs() < 1e-13 && p0[1].abs() < 1e-13, "{p0:?}");
    let steps = 200;
    lat.run(steps).unwrap();
    let p = lat.total_momentum();
    for a in 0..2 {
        let expected = force[a] * cells * steps as f64;
        assert!(
            (p[a] - expected).abs() < 1e-12,
            "axis {a}: {} vs {expected}",
            p[a]
        );
    }
}

#[test]
fn bounce_back_gives_no_slip_walls() {
    let force = 1e-6;
    let height = 16;
    let lat = run_poiseuille(
        LbmConfig::new(4, height + 2, 0.8).with_body_force([force, 0.0]),
        height,
        8000,
    );
    let u = |y: usize| lat.macroscopic(1, y).unwrap().ux;
    let u_max = u(height / 2);
    assert!(u_max > 0.0);
    // Quadratic extrapolation from y = 1, 2, 3 to the half-way wall at y = 0.5.
    let u_wall = 15.0 / 8.0 * u(1) - 5.0 / 4.0 * u(2) + 3.0 / 8.0 * u(3);
    assert!(u_wall.abs() < 1e-2 * u_max, "wall slip {u_wall} vs {u_max}");
    // No normal flow through the walls, and the profile is symmetric.
    for y in 1..=height {
        assert!(lat.macroscopic(1, y).unwrap().uy.abs() < 1e-12 * u_max.max(1.0));
        let mirror = u(height + 1 - y);
        assert!((u(y) - mirror).abs() < 1e-12, "asymmetric at {y}");
    }
}

#[test]
fn poiseuille_bgk_matches_analytic_profile() {
    let force = 1e-6;
    let height = 24;
    for tau in [0.8, 1.0] {
        let lat = run_poiseuille(
            LbmConfig::new(4, height + 2, tau).with_body_force([force, 0.0]),
            height,
            15_000,
        );
        let err = poiseuille_error(&lat, force, height);
        assert!(err < 0.02, "tau {tau}: L2 relative error {err}");
    }
}

#[test]
fn poiseuille_trt_magic_is_near_exact() {
    let force = 1e-6;
    let height = 24;
    let lat = run_poiseuille(
        LbmConfig::new(4, height + 2, 0.7)
            .with_body_force([force, 0.0])
            .with_trt_magic(),
        height,
        25_000,
    );
    let err = poiseuille_error(&lat, force, height);
    assert!(err < 1e-3, "TRT L2 relative error {err}");
}

#[test]
fn taylor_green_decay_matches_lattice_viscosity() {
    for tau in [0.7, 0.9] {
        let nu = (tau - 0.5) / 3.0;
        let measured = taylor_green_viscosity(tau);
        let rel = (measured - nu).abs() / nu;
        assert!(rel < 0.03, "tau {tau}: nu {measured} vs {nu} ({rel})");
    }
}

#[test]
fn trt_at_magic_parameter_matches_bgk() {
    // BGK has Lambda = (tau - 1/2)^2, which equals 1/4 at tau = 1, so TRT with
    // the magic parameter must reproduce BGK there.
    let base = LbmConfig::new(16, 14, 1.0).with_body_force([1e-6, 5e-7]);
    let trt = base.with_trt_magic();
    assert_eq!(trt.omega_minus, Some(1.0));
    let mut a = mixed_setup(base);
    let mut b = mixed_setup(trt);
    a.run(300).unwrap();
    b.run(300).unwrap();
    let va = a.velocity_field();
    let vb = b.velocity_field();
    for (p, q) in va.iter().zip(&vb) {
        assert!((p[0] - q[0]).abs() < 1e-15 && (p[1] - q[1]).abs() < 1e-15);
    }

    // Away from tau = 1 both still agree closely on a smooth channel flow.
    let force = 1e-6;
    let height = 16;
    let bgk = run_poiseuille(
        LbmConfig::new(4, height + 2, 0.8).with_body_force([force, 0.0]),
        height,
        8000,
    );
    let trt = run_poiseuille(
        LbmConfig::new(4, height + 2, 0.8)
            .with_body_force([force, 0.0])
            .with_trt_magic(),
        height,
        8000,
    );
    let mut diff = 0.0;
    let mut norm = 0.0;
    for y in 1..=height {
        let ub = bgk.macroscopic(1, y).unwrap().ux;
        let ut = trt.macroscopic(1, y).unwrap().ux;
        diff += (ub - ut).powi(2);
        norm += ut * ut;
    }
    assert!((diff / norm).sqrt() < 0.02);
}

#[test]
fn identical_runs_are_bit_identical() {
    let cfg = LbmConfig::new(16, 14, 0.75)
        .with_body_force([1e-6, 0.0])
        .with_trt_magic();
    let mut a = mixed_setup(cfg);
    let mut b = mixed_setup(cfg);
    assert_eq!(a.state_hash(), b.state_hash());
    a.run(250).unwrap();
    b.run(250).unwrap();
    assert_eq!(a.state_hash(), b.state_hash());
    assert_eq!(a, b);
    let mut c = mixed_setup(cfg);
    c.run(249).unwrap();
    assert_ne!(c.state_hash(), a.state_hash());
}

#[test]
fn step_fails_closed_on_negative_density() {
    let mut lat = Lattice::new(LbmConfig::new(6, 6, 0.8)).unwrap();
    let neg = equilibrium(1.0, [0.0, 0.0]).map(|v| -v);
    for y in 0..6 {
        for x in 0..6 {
            lat.set_populations(x, y, neg).unwrap();
        }
    }
    let before = lat.clone();
    assert_eq!(
        lat.step(),
        Err(LbmError::Diverged {
            step: 1,
            x: 0,
            y: 0
        })
    );
    assert_eq!(lat, before, "failed step must leave the lattice untouched");
    assert!(lat.run(5).is_err());
    assert_eq!(lat.steps(), 0);
}

#[test]
fn step_fails_closed_when_one_cell_goes_negative() {
    let mut lat = Lattice::new(LbmConfig::new(8, 8, 0.8)).unwrap();
    lat.run(3).unwrap();
    lat.set_populations(3, 5, [-0.1; Q]).unwrap();
    let before = lat.state_hash();
    let snapshot = lat.clone();
    assert_eq!(
        lat.step(),
        Err(LbmError::Diverged {
            step: 4,
            x: 3,
            y: 5
        })
    );
    assert_eq!(lat.state_hash(), before);
    assert_eq!(lat.steps(), 3);
    // Cells before (3, 5) already wrote the streaming buffer; equality must
    // still hold because that buffer is not part of the lattice state.
    assert_eq!(
        lat, snapshot,
        "failed step must compare equal to the snapshot"
    );
}

#[test]
fn set_populations_rejects_non_finite_values() {
    let mut lat = Lattice::new(LbmConfig::new(5, 5, 0.8)).unwrap();
    let mut f = equilibrium(1.0, [0.0, 0.0]);
    f[4] = f64::NAN;
    assert_eq!(
        lat.set_populations(1, 1, f),
        Err(LbmError::NonFinite("populations"))
    );
    f[4] = f64::INFINITY;
    assert_eq!(
        lat.set_populations(1, 1, f),
        Err(LbmError::NonFinite("populations"))
    );
    assert!(lat.step().is_ok());
}

#[test]
fn zou_he_boundaries_impose_inlet_velocity_and_outlet_density() {
    let mut lat = Lattice::new(LbmConfig::new(10, 7, 0.8)).unwrap();
    lat.init_equilibrium(1.01, [0.01, 0.0]).unwrap();
    lat.step().unwrap();
    lat.apply_zou_he_velocity_inlet([0.04, 0.01]).unwrap();
    lat.apply_zou_he_pressure_outlet(0.99).unwrap();
    for y in 0..7 {
        let inlet = lat.macroscopic(0, y).unwrap();
        assert!((inlet.ux - 0.04).abs() < 1e-14, "inlet ux {}", inlet.ux);
        assert!((inlet.uy - 0.01).abs() < 1e-14, "inlet uy {}", inlet.uy);
        let outlet = lat.macroscopic(9, y).unwrap();
        assert!(
            (outlet.rho - 0.99).abs() < 1e-14,
            "outlet rho {}",
            outlet.rho
        );
        assert!(outlet.uy.abs() < 1e-14);
    }
    let before = lat.state_hash();
    assert!(matches!(
        lat.apply_zou_he_velocity_inlet([0.9, 0.0]),
        Err(LbmError::MachTooHigh { .. })
    ));
    assert_eq!(
        lat.apply_zou_he_pressure_outlet(0.0),
        Err(LbmError::InvalidDensity(0.0))
    );
    assert_eq!(
        lat.apply_zou_he_pressure_outlet(f64::NAN),
        Err(LbmError::NonFinite("density"))
    );
    assert_eq!(lat.state_hash(), before);
}

#[test]
fn zou_he_channel_reaches_consistent_steady_flux() {
    let nx = 40;
    let height = 11;
    let u_in = 0.03;
    let mut lat = channel(nx, height, LbmConfig::new(nx, height + 2, 0.8));
    for _ in 0..4000 {
        lat.step().unwrap();
        lat.apply_zou_he_velocity_inlet([u_in, 0.0]).unwrap();
        lat.apply_zou_he_pressure_outlet(1.0).unwrap();
    }
    let flux = |x: usize| -> f64 {
        (1..=height)
            .map(|y| {
                let m = lat.macroscopic(x, y).unwrap();
                m.rho * m.ux
            })
            .sum()
    };
    let inlet = flux(0);
    for x in [nx / 4, nx / 2, 3 * nx / 4] {
        let rel = (flux(x) - inlet).abs() / inlet;
        assert!(rel < 0.03, "flux at x={x} differs by {rel}");
    }
    // Pressure drops along the channel, and the core flow is fastest mid-channel.
    let rho_mid = |x: usize| lat.macroscopic(x, height / 2 + 1).unwrap().rho;
    assert!(rho_mid(nx / 4) > rho_mid(3 * nx / 4));
    let mid = lat.macroscopic(nx / 2, height / 2 + 1).unwrap().ux;
    let near_wall = lat.macroscopic(nx / 2, 1).unwrap().ux;
    assert!(mid > near_wall && near_wall > 0.0);
}

#[test]
fn error_messages_are_descriptive() {
    let errors = [
        LbmError::InvalidDimensions { nx: 1, ny: 2 },
        LbmError::TooLarge { nx: 9, ny: 9 },
        LbmError::NonFinite("tau"),
        LbmError::InvalidTau(0.5),
        LbmError::InvalidOmegaMinus(2.0),
        LbmError::MachTooHigh { mach: 0.5 },
        LbmError::InvalidDensity(-1.0),
        LbmError::OutOfBounds { x: 1, y: 2 },
        LbmError::SolidCell { x: 1, y: 2 },
        LbmError::Diverged {
            step: 3,
            x: 1,
            y: 2,
        },
    ];
    let mut messages: Vec<String> = errors.iter().map(ToString::to_string).collect();
    assert!(messages.iter().all(|m| !m.is_empty()));
    messages.sort();
    messages.dedup();
    assert_eq!(messages.len(), errors.len());
}

#[test]
fn equilibrium_init_rejects_force_shift_beyond_mach_limit() {
    let cfg = LbmConfig::new(8, 8, 0.8).with_body_force([1e-3, 0.0]);
    let mut lat = Lattice::new(cfg).unwrap();
    lat.run(2).unwrap();
    let before = lat.clone();
    // shift = -F / (2 rho) is finite but far beyond MAX_MACH.
    for rho in [1e-308, 5e-4] {
        assert!(matches!(
            lat.init_equilibrium(rho, [0.0, 0.0]),
            Err(LbmError::MachTooHigh { .. })
        ));
        assert!(matches!(
            lat.set_equilibrium(3, 3, rho, [0.0, 0.0]),
            Err(LbmError::MachTooHigh { .. })
        ));
    }
    // F / (2 rho) overflows to infinity for the smallest subnormal density.
    let tiny = f64::from_bits(1);
    assert_eq!(
        lat.init_equilibrium(tiny, [0.0, 0.0]),
        Err(LbmError::NonFinite("velocity"))
    );
    assert_eq!(
        lat.set_equilibrium(3, 3, tiny, [0.0, 0.0]),
        Err(LbmError::NonFinite("velocity"))
    );
    assert_eq!(lat, before, "rejected equilibrium must not mutate");
    assert_eq!(lat.steps(), 2);
    // A density large enough to keep the shift small is still accepted.
    lat.init_equilibrium(1.0, [0.0, 0.0]).unwrap();
    assert!(
        lat.populations(3, 3)
            .unwrap()
            .iter()
            .all(|v| v.is_finite() && *v > 0.0)
    );
}

#[test]
fn step_rejects_density_overflow_from_finite_populations() {
    let mut lat = Lattice::new(LbmConfig::new(7, 7, 0.8)).unwrap();
    let rho = 1.7e308;
    lat.set_equilibrium(3, 3, rho, [0.0, 0.0]).unwrap();
    // Every neighbour moves towards (3, 3) at |u| = 0.16 (Mach ~0.28).
    for (i, c) in VELOCITIES.iter().enumerate().skip(1) {
        let x = (3 + c[0]) as usize;
        let y = (3 + c[1]) as usize;
        let inward = [-f64::from(c[0]), -f64::from(c[1])];
        let norm = inward[0].hypot(inward[1]);
        let u = [0.16 * inward[0] / norm, 0.16 * inward[1] / norm];
        lat.set_equilibrium(x, y, rho, u).unwrap();
        assert!(lat.populations(x, y).unwrap()[OPPOSITE[i]].is_finite());
    }
    let before = lat.clone();
    assert_eq!(
        lat.step(),
        Err(LbmError::Diverged {
            step: 1,
            x: 3,
            y: 3
        })
    );
    assert_eq!(lat, before, "overflowing density must not be committed");
    assert_eq!(lat.steps(), 0);
}

/// Populations whose `f[2] - f[4]` overflows while `f[2] + f[4]` cancels.
fn overflowing_transverse_populations() -> [f64; Q] {
    let mut f = equilibrium(1.0, [0.0, 0.0]);
    f[0] = 1.0;
    f[2] = 1e308;
    f[4] = -1e308;
    f
}

#[test]
fn zou_he_inlet_rejects_non_finite_reconstruction() {
    let mut lat = Lattice::new(LbmConfig::new(10, 7, 0.8)).unwrap();
    lat.set_populations(0, 3, overflowing_transverse_populations())
        .unwrap();
    let before = lat.clone();
    assert_eq!(
        lat.apply_zou_he_velocity_inlet([0.04, 0.0]),
        Err(LbmError::Diverged {
            step: 0,
            x: 0,
            y: 3
        })
    );
    assert_eq!(lat, before, "rejected inlet must not mutate");
}

#[test]
fn zou_he_outlet_rejects_non_finite_reconstruction() {
    let mut lat = Lattice::new(LbmConfig::new(10, 7, 0.8)).unwrap();
    lat.set_populations(9, 3, overflowing_transverse_populations())
        .unwrap();
    let before = lat.clone();
    assert_eq!(
        lat.apply_zou_he_pressure_outlet(1.0),
        Err(LbmError::Diverged {
            step: 0,
            x: 9,
            y: 3
        })
    );
    assert_eq!(lat, before, "rejected outlet must not mutate");
}

#[test]
fn lattice_equality_ignores_streaming_buffer_but_not_state() {
    let mut a = Lattice::new(LbmConfig::new(6, 6, 0.8)).unwrap();
    let b = a.clone();
    a.set_populations(4, 4, [-0.1; Q]).unwrap();
    let mut c = a.clone();
    assert_ne!(a, b, "different populations must compare unequal");
    // The failed step fills part of the streaming buffer of `c` only.
    assert!(c.step().is_err());
    assert_eq!(c, a);
    let mut d = b.clone();
    d.step().unwrap();
    assert_ne!(d, b, "the step counter and populations are compared");
}
