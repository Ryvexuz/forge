//! Opt-in red-black SOR pressure solve: thread-count invariance, agreement with
//! the default lexicographic solver, wall conditions and degenerate inputs.

use std::f64::consts::PI;

use cfd::{CfdError, MacCavity};

const WORKERS: [usize; 6] = [1, 2, 3, 4, 8, 64];

fn cavity(nx: usize, ny: usize, lx: f64, ly: f64) -> MacCavity {
    MacCavity::new(nx, ny, lx, ly, 100.0, 1.0, 256).unwrap()
}

fn bits(field: &[f64]) -> Vec<u64> {
    field.iter().map(|x| x.to_bits()).collect()
}

fn state_bits(sim: &MacCavity) -> [Vec<u64>; 3] {
    [bits(&sim.u), bits(&sim.v), bits(&sim.p)]
}

fn max_abs(field: &[f64]) -> f64 {
    field.iter().fold(0.0, |m, x| m.max(x.abs()))
}

fn max_diff(a: &[f64], b: &[f64]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).fold(0.0, |m, (x, y)| m.max((x - y).abs()))
}

/// Deterministic, irregular values in `[-1, 1)` with no grid symmetry.
fn scrambled(len: usize) -> Vec<f64> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f64 / (1_u64 << 52) as f64 - 1.0
        })
        .collect()
}

fn zero_sum(mut rhs: Vec<f64>) -> Vec<f64> {
    let mean = rhs.iter().sum::<f64>() / rhs.len() as f64;
    rhs.iter_mut().for_each(|x| *x -= mean);
    rhs
}

/// `-laplacian(p)` with zero normal gradient at every wall.
fn neumann_operator(sim: &MacCavity, p: &[f64]) -> Vec<f64> {
    let (nx, ny) = (sim.nx, sim.ny);
    let mut out = vec![0.0; nx * ny];
    for j in 0..ny {
        for i in 0..nx {
            let c = p[j * nx + i];
            let w = if i > 0 { c - p[j * nx + i - 1] } else { 0.0 };
            let e = if i + 1 < nx {
                c - p[j * nx + i + 1]
            } else {
                0.0
            };
            let s = if j > 0 { c - p[(j - 1) * nx + i] } else { 0.0 };
            let n = if j + 1 < ny {
                c - p[(j + 1) * nx + i]
            } else {
                0.0
            };
            out[j * nx + i] = (w + e) / sim.dx.powi(2) + (s + n) / sim.dy.powi(2);
        }
    }
    out
}

/// Smallest nonzero eigenvalue of `neumann_operator`.
fn smallest_eigenvalue(sim: &MacCavity) -> f64 {
    let mode = |n: usize, h: f64| (2.0 / h * (PI / (2.0 * n as f64)).sin()).powi(2);
    mode(sim.nx, sim.dx).min(mode(sim.ny, sim.dy))
}

/// Largest possible gap between two gauge-pinned solutions whose residuals
/// differ by at most `residual_gap` in any cell.
///
/// With `A = neumann_operator`, `A (p_a - p_b)` equals the residual gap `r`. On
/// the zero-mean subspace `|p_a - p_b|_2 <= |r|_2 / lambda_min`, and
/// `|r|_2 <= sqrt(cells) * max|r|`. Pinning `p[0]` subtracts one entry of the
/// difference from another, which at most doubles the maximum norm.
fn pressure_bound(sim: &MacCavity, residual_gap: f64) -> f64 {
    2.0 * (sim.p.len() as f64).sqrt() * residual_gap / smallest_eigenvalue(sim)
}

/// Rounding in one evaluated cell divergence: two face differences per cell,
/// each face carrying a few rounded operations.
fn divergence_rounding(sim: &MacCavity) -> f64 {
    16.0 * f64::EPSILON * ((max_abs(&sim.u) + 1.0) / sim.dx + (max_abs(&sim.v) + 1.0) / sim.dy)
}

#[test]
fn solver_is_bit_identical_for_any_worker_count() {
    for (nx, ny) in [(4, 4), (5, 4), (4, 7), (17, 13), (32, 33)] {
        let mut sim = cavity(nx, ny, 1.0, 0.7);
        sim.p = scrambled(nx * ny);
        let mut rhs = scrambled(nx * ny + 1);
        rhs.remove(0);
        let rhs = zero_sum(rhs);
        for iters in [1, 2, 25] {
            let one = sim.solve_pressure_red_black(&rhs, iters, 1.75, 1).unwrap();
            for workers in WORKERS {
                let many = sim
                    .solve_pressure_red_black(&rhs, iters, 1.75, workers)
                    .unwrap();
                assert_eq!(
                    bits(&one),
                    bits(&many),
                    "{nx}x{ny}, {iters} sweeps, {workers} workers"
                );
            }
        }
    }
}

#[test]
fn step_is_bit_identical_for_any_worker_count() {
    let run = |workers| {
        let mut sim = cavity(19, 16, 1.0, 1.0);
        let divs: Vec<f64> = (0..30)
            .map(|_| sim.step_red_black(0.005, 40, 1.75, workers).unwrap())
            .collect();
        (state_bits(&sim), bits(&divs))
    };
    let one = run(1);
    for workers in WORKERS {
        assert_eq!(one, run(workers), "{workers} workers");
    }
}

/// Each colour is relaxed from a snapshot, so a sweep that read a value of its
/// own colour or a stale value of the other one would not match.
#[test]
fn sweep_matches_two_colour_jacobi_reference() {
    let (nx, ny, omega) = (9, 6, 1.6);
    let mut sim = cavity(nx, ny, 1.0, 1.0);
    sim.p = scrambled(nx * ny);
    let rhs = zero_sum(scrambled(nx * ny));
    let mut p = sim.p.clone();
    for _ in 0..3 {
        for colour in 0..2 {
            let residual = neumann_operator(&sim, &p);
            for j in 0..ny {
                for i in 0..nx {
                    if (i + j) % 2 == colour {
                        let x_links = if i == 0 || i + 1 == nx { 1.0 } else { 2.0 };
                        let y_links = if j == 0 || j + 1 == ny { 1.0 } else { 2.0 };
                        let diagonal = x_links / sim.dx.powi(2) + y_links / sim.dy.powi(2);
                        let idx = j * nx + i;
                        p[idx] += omega * (rhs[idx] - residual[idx]) / diagonal;
                    }
                }
            }
        }
    }
    let p0 = p[0];
    p.iter_mut().for_each(|x| *x -= p0);
    let solved = sim.solve_pressure_red_black(&rhs, 3, omega, 4).unwrap();
    // Same arithmetic in another order: only rounding of O(1) values remains.
    let gap = max_diff(&p, &solved);
    assert!(gap <= 1e-13, "gap {gap}");
}

#[test]
fn step_agrees_with_default_solver_within_residual_bound() {
    for (nx, ny, lx, ly) in [
        (4, 4, 1.0, 1.0),
        (5, 7, 1.0, 1.0),
        (16, 16, 1.0, 1.0),
        (20, 12, 1.0, 0.5),
    ] {
        let dt = 0.004;
        let mut start = cavity(nx, ny, lx, ly);
        for _ in 0..20 {
            start.step(dt, 80, 1.75).unwrap();
        }
        let (mut default, mut red_black) = (start.clone(), start);
        let div_default = default.step(dt, 3000, 1.75).unwrap();
        let div_red_black = red_black.step_red_black(dt, 3000, 1.75, 4).unwrap();

        // Both steps share u* and rhs, and the divergence left by a projection
        // is dt times the residual of its pressure solve.
        let residual_gap = (div_default + div_red_black + 2.0 * divergence_rounding(&default)) / dt;
        let p_tol = pressure_bound(&default, residual_gap);
        assert!(p_tol <= 1e-8, "{nx}x{ny}: solves not converged, {p_tol}");
        assert!(max_abs(&default.p) > 1e-2, "{nx}x{ny}: trivial pressure");

        let p_gap = max_diff(&default.p, &red_black.p);
        assert!(p_gap <= p_tol, "{nx}x{ny}: p gap {p_gap} > {p_tol}");
        // The projection subtracts dt * (p_right - p_left) / h from each face.
        let u_gap = max_diff(&default.u, &red_black.u);
        let v_gap = max_diff(&default.v, &red_black.v);
        assert!(u_gap <= 2.0 * dt * p_tol / default.dx, "{nx}x{ny}: {u_gap}");
        assert!(v_gap <= 2.0 * dt * p_tol / default.dy, "{nx}x{ny}: {v_gap}");
    }
}

/// `cos(pi x / lx) cos(pi y / ly)` at the cell centres is an exact eigenvector
/// of the discrete operator only with zero normal gradient at all four walls.
#[test]
fn neumann_walls_reproduce_discrete_cosine_mode() {
    let sim = cavity(12, 9, 1.5, 1.0);
    let mode = |k: usize, n: usize| (PI * (k as f64 + 0.5) / n as f64).cos();
    let exact: Vec<f64> = (0..sim.ny)
        .flat_map(|j| (0..sim.nx).map(move |i| mode(i, 12) * mode(j, 9)))
        .collect();
    let eigenvalue =
        (2.0 / sim.dx * (PI / 24.0).sin()).powi(2) + (2.0 / sim.dy * (PI / 18.0).sin()).powi(2);
    let rhs: Vec<f64> = exact.iter().map(|p| eigenvalue * p).collect();
    let solved = sim.solve_pressure_red_black(&rhs, 2000, 1.6, 3).unwrap();

    let residual = max_diff(&neumann_operator(&sim, &solved), &rhs);
    let tol = pressure_bound(&sim, residual + 1e-13);
    assert!(tol <= 1e-9, "not converged: {tol}");
    let pinned: Vec<f64> = exact.iter().map(|p| p - exact[0]).collect();
    let gap = max_diff(&solved, &pinned);
    assert!(gap <= tol, "gap {gap} > {tol}");
}

#[test]
fn step_keeps_wall_normal_velocity_zero_and_pins_gauge() {
    let mut sim = cavity(6, 5, 1.0, 1.0);
    for _ in 0..10 {
        sim.step_red_black(0.005, 60, 1.6, 4).unwrap();
    }
    assert!(max_abs(&sim.u) > 0.0);
    for row in sim.u.chunks_exact(sim.nx + 1) {
        assert_eq!((row[0], row[sim.nx]), (0.0, 0.0));
    }
    assert_eq!(max_abs(&sim.v[..sim.nx]), 0.0);
    assert_eq!(max_abs(&sim.v[sim.nx * sim.ny..]), 0.0);
    assert_eq!(sim.p[0], 0.0);
}

#[test]
fn zero_rhs_gives_zero_pressure() {
    let mut sim = cavity(8, 8, 1.0, 1.0);
    let rhs = vec![0.0; 64];
    for workers in WORKERS {
        let p = sim
            .solve_pressure_red_black(&rhs, 10, 1.75, workers)
            .unwrap();
        assert_eq!(max_abs(&p), 0.0);
    }
    // A uniform field is the null space of the Neumann operator.
    sim.p.fill(3.0);
    let p = sim.solve_pressure_red_black(&rhs, 10, 1.75, 4).unwrap();
    assert_eq!(max_abs(&p), 0.0);
}

#[test]
fn invalid_solver_inputs_are_rejected() {
    let settings = CfdError::InvalidPhysics("invalid pressure projection settings");
    let input = CfdError::InvalidPhysics("non-finite pressure input");
    let mut sim = cavity(4, 4, 1.0, 1.0);
    let rhs = vec![0.0; 16];
    for (iters, omega, workers) in [
        (0, 1.5, 2),
        (10, 0.0, 2),
        (10, 2.0, 2),
        (10, f64::NAN, 2),
        (10, 1.5, 0),
    ] {
        assert_eq!(
            sim.solve_pressure_red_black(&rhs, iters, omega, workers),
            Err(settings.clone())
        );
    }
    assert_eq!(
        sim.solve_pressure_red_black(&rhs[1..], 10, 1.5, 2),
        Err(CfdError::InvalidGrid)
    );
    for bad in [f64::NAN, f64::INFINITY] {
        let mut bad_rhs = rhs.clone();
        bad_rhs[5] = bad;
        assert_eq!(
            sim.solve_pressure_red_black(&bad_rhs, 10, 1.5, 2),
            Err(input.clone())
        );
    }
    // Finite input whose relaxation overflows.
    let huge: Vec<f64> = scrambled(16).iter().map(|x| x * f64::MAX).collect();
    assert_eq!(
        sim.solve_pressure_red_black(&huge, 50, 1.9, 2),
        Err(CfdError::InvalidPhysics("non-finite pressure"))
    );
    sim.p[3] = f64::NAN;
    assert_eq!(sim.solve_pressure_red_black(&rhs, 10, 1.5, 2), Err(input));
    sim.p.pop();
    assert_eq!(
        sim.solve_pressure_red_black(&rhs, 10, 1.5, 2),
        Err(CfdError::InvalidGrid)
    );
}

#[test]
fn rejected_step_leaves_state_unchanged() {
    let mut sim = cavity(8, 8, 1.0, 1.0);
    sim.step_red_black(0.005, 40, 1.7, 2).unwrap();
    let before = state_bits(&sim);
    for (dt, iters, omega, workers) in [
        (0.005, 40, 1.7, 0),
        (0.005, 0, 1.7, 2),
        (0.005, 40, 2.0, 2),
        (0.0, 40, 1.7, 2),
        (f64::NAN, 40, 1.7, 2),
        (10.0, 40, 1.7, 2),
    ] {
        assert!(sim.step_red_black(dt, iters, omega, workers).is_err());
        assert_eq!(before, state_bits(&sim));
    }
}
