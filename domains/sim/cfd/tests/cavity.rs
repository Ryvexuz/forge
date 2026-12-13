//! Independent checks on the MAC stencil and the public stepping API.
use cfd::{CfdError, MacCavity};

fn cavity(n: usize) -> MacCavity {
    MacCavity::new(n, n, 1., 1., 100., 1., 256).unwrap()
}

fn reject(mut s: MacCavity, dt: f64, iters: usize, omega: f64) {
    let bits = |s: &MacCavity| {
        s.u.iter()
            .chain(&s.v)
            .chain(&s.p)
            .map(|x| x.to_bits())
            .collect::<Vec<_>>()
    };
    let previous = bits(&s);
    let r = s.step(dt, iters, omega);
    assert!(
        r.is_err(),
        "accepted dt={dt}, iters={iters}, omega={omega}: {r:?}"
    );
    assert_eq!(bits(&s), previous);
}

#[test]
fn similarity_preserves_nondimensional_velocity_when_width_and_speed_change() {
    let mut reference = cavity(8);
    let mut scaled = MacCavity::new(8, 8, 2., 2., 100., 3., 256).unwrap();
    for _ in 0..10 {
        reference.step(0.005, 80, 1.75).unwrap();
        scaled.step(0.005 * 2. / 3., 80, 1.75).unwrap();
    }
    assert!(reference.u[67] > 0.01);
    for (&u, &us) in reference
        .u
        .iter()
        .chain(&reference.v)
        .zip(scaled.u.iter().chain(&scaled.v))
    {
        assert!((us / 3. - u).abs() < 1e-12);
    }
}

#[test]
fn projection_cannot_hide_a_bad_relaxation_parameter() {
    for omega in [f64::NAN, f64::INFINITY, 2., 0., -0.1] {
        reject(cavity(8), 0.005, 80, omega);
    }
    reject(cavity(8), 0.005, 0, 1.75);
}

#[test]
fn cfl_accounts_for_both_diffusion_axes_and_actual_velocity() {
    // Advective CFL 0.512, but 2*nu*dt*(dx^-2 + dy^-2) = 1.31072.
    assert_eq!(cavity(64).step(0.008, 80, 1.75), Err(CfdError::UnstableCfl));
    let mut s = cavity(8);
    s.v[9] = 32.;
    reject(s, 0.005, 80, 1.75);
}

#[test]
fn invalid_fields_and_overflow_do_not_publish_a_partial_solution() {
    let mut s = cavity(8);
    s.u[1] = f64::NAN;
    reject(s, 0.005, 80, 1.75);
    let mut s = cavity(8);
    s.p[3] = f64::MAX;
    reject(s, 0.005, 80, 1.75);
    let mut s = cavity(8);
    s.v.pop();
    reject(s, 0.005, 80, 1.75);
    let mut s = cavity(8);
    s.re = 0.;
    reject(s, 0.005, 80, 1.75);
}

#[test]
fn impermeable_walls_are_enforced() {
    let mut s = cavity(8);
    s.v[2] = 0.25;
    reject(s, 0.005, 80, 1.75);
    let mut s = cavity(8);
    s.u[8] = 0.125;
    reject(s, 0.005, 80, 1.75);
}

#[test]
fn odd_grids_sample_between_center_faces() {
    let mut s = cavity(5);
    s.u[14] = 0.25;
    s.u[15] = 0.75;
    s.v[12] = -0.125;
    s.v[17] = -0.375;
    assert_eq!(s.sample_u_vertical_centerline(0.5), 0.5);
    assert_eq!(s.sample_v_horizontal_centerline(0.5), -0.25);
}

#[test]
fn cross_flux_has_equal_and_opposite_effect_on_adjacent_cells() {
    let dt = 0.005;
    for transpose in [false, true] {
        let mut s = cavity(4);
        // Uniform transported velocity in the interior, and one interior
        // strip of transverse velocity crossing the shared face.
        for j in 0..4 {
            for i in 1..4 {
                let speed = if i == 2 { 0.125 } else { 0. };
                let (u, v) = if transpose {
                    (speed, 0.25)
                } else {
                    (0.25, speed)
                };
                s.u[j * 5 + i] = u;
                s.v[i * 4 + j] = v;
            }
        }
        s.step(dt, 80, 1.75).unwrap();
        for (j, sign) in [(1usize, -1.), (2, 1.)] {
            // Undo just the pressure correction. The longitudinal and
            // viscous terms vanish. The shared flux is 0.25 * 0.125.
            let predictor = if transpose {
                s.v[8 + j] + dt * (s.p[8 + j] - s.p[4 + j]) / s.dy
            } else {
                s.u[j * 5 + 2] + dt * (s.p[j * 4 + 2] - s.p[j * 4 + 1]) / s.dx
            };
            let expected = 0.25 + sign * dt * 4. * 0.25 * 0.125;
            assert!(
                (predictor - expected).abs() < 1e-12,
                "predictor={predictor} expected={expected}"
            );
        }
    }
}
