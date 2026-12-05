use core::f64::consts::PI;
use numerics::dense::{DMatrix, DVector};
use numerics::fft::{fft, ifft, Complex};
use numerics::ode::{backward_euler, rk4, rk45};
use numerics::optimize::{brent_root, levenberg_marquardt, newton_raphson};
use numerics::sparse::CsrMatrix;

#[test]
fn dense_lu_cholesky_qr_and_eigen_match_reference() {
    // Hilbert 4x4 SPD system: H * [1, 1, 1, 1]^T = b
    let mut h = DMatrix::zeros(4, 4);
    for i in 0..4 {
        for j in 0..4 {
            h[(i, j)] = 1.0 / ((i + j + 1) as f64);
        }
    }
    let x_true = DVector::from_vec(vec![1.0, 1.0, 1.0, 1.0]);
    let b = h.mul_vec(&x_true).unwrap();

    let x_lu = h.solve_lu(&b).unwrap();
    let x_chol = h.solve_cholesky(&b).unwrap();
    for i in 0..4 {
        assert!((x_lu.data[i] - 1.0).abs() < 1e-10);
        assert!((x_chol.data[i] - 1.0).abs() < 1e-10);
    }

    let h_inv = h.inverse().unwrap();
    let prod = h.matmul(&h_inv).unwrap();
    for i in 0..4 {
        for j in 0..4 {
            let expected = if i == j { 1.0 } else { 0.0 };
            assert!((prod[(i, j)] - expected).abs() < 1e-9);
        }
    }

    // Overdetermined QR least squares: fit y = 2 + 3*t over t = [0, 1, 2, 3]
    let a = DMatrix::from_row_major(
        4,
        2,
        vec![1.0, 0.0, 1.0, 1.0, 1.0, 2.0, 1.0, 3.0],
    )
    .unwrap();
    let y = DVector::from_vec(vec![2.1, 4.9, 8.1, 10.9]);
    let coef = a.solve_qr_least_squares(&y).unwrap();
    // Exact normal-equations reference: intercept = 2.06, slope = 2.96
    assert!((coef.data[0] - 2.06).abs() < 1e-12);
    assert!((coef.data[1] - 2.96).abs() < 1e-12);

    // Symmetric Jacobi eigenvalues: [[2, 1], [1, 2]] -> eigenvalues 1 and 3
    let sym = DMatrix::from_row_major(2, 2, vec![2.0, 1.0, 1.0, 2.0]).unwrap();
    let (evals, evecs) = sym.symmetric_eigen_jacobi(1e-14, 50).unwrap();
    assert!((evals.data[0] - 1.0).abs() < 1e-12);
    assert!((evals.data[1] - 3.0).abs() < 1e-12);
    let recon = evecs
        .matmul(&DMatrix::from_row_major(2, 2, vec![evals.data[0], 0.0, 0.0, evals.data[1]]).unwrap())
        .unwrap()
        .matmul(&evecs.transpose())
        .unwrap();
    for i in 0..2 {
        for j in 0..2 {
            assert!((recon[(i, j)] - sym[(i, j)]).abs() < 1e-12);
        }
    }
}

#[test]
fn sparse_cg_and_bicgstab_match_reference() {
    // 1D Poisson tridiagonal SPD matrix (n = 20)
    let n = 20;
    let mut triplets = Vec::new();
    for i in 0..n {
        triplets.push((i, i, 2.0));
        if i + 1 < n {
            triplets.push((i, i + 1, -1.0));
            triplets.push((i + 1, i, -1.0));
        }
    }
    let a = CsrMatrix::from_triplets(n, n, &triplets).unwrap();
    let x_true = DVector::from_vec((1..=n).map(|k| k as f64).collect());
    let b = a.mul_vec(&x_true).unwrap();

    let (x_cg, iters_cg) = a.cg_solve(&b, 1e-12, 200).unwrap();
    assert!(iters_cg <= 50);
    for i in 0..n {
        assert!((x_cg.data[i] - x_true.data[i]).abs() < 1e-9);
    }

    // Non-symmetric sparse system solved with BiCGSTAB
    let ns_triplets = vec![
        (0, 0, 4.0), (0, 1, 1.0),
        (1, 0, -2.0), (1, 1, 5.0), (1, 2, 1.0),
        (2, 1, -1.0), (2, 2, 6.0),
    ];
    let ns = CsrMatrix::from_triplets(3, 3, &ns_triplets).unwrap();
    let x_ns_true = DVector::from_vec(vec![1.0, -2.0, 3.0]);
    let b_ns = ns.mul_vec(&x_ns_true).unwrap();
    let (x_bi, _) = ns.bicgstab_solve(&b_ns, 1e-12, 50).unwrap();
    for i in 0..3 {
        assert!((x_bi.data[i] - x_ns_true.data[i]).abs() < 1e-10);
    }
}

#[test]
fn ode_rk4_rk45_and_stiff_backward_euler() {
    // Harmonic oscillator: y'' = -y, y(0) = 1, y'(0) = 0 -> y(t) = cos(t)
    let rhs = |_t: f64, y: &[f64]| vec![y[1], -y[0]];
    let t_end = 2.0 * PI;
    let sol4 = rk4(rhs, 0.0, t_end, &[1.0, 0.0], 200).unwrap();
    let y4 = sol4.y.last().unwrap();
    assert!((y4[0] - 1.0).abs() < 1e-6);
    assert!(y4[1].abs() < 1e-6);

    let sol45 = rk45(rhs, 0.0, t_end, &[1.0, 0.0], 1e-10, 1e-12, 2000).unwrap();
    let y45 = sol45.y.last().unwrap();
    assert!((y45[0] - 1.0).abs() < 1e-8);
    assert!(y45[1].abs() < 1e-8);

    // Stiff decay y' = -1000 * y, y(0) = 1 -> y(0.1) = exp(-100) ~ 0
    let stiff = backward_euler(|_t, y| vec![-1000.0 * y[0]], 0.0, 0.1, &[1.0], 20).unwrap();
    let y_stiff = stiff.y.last().unwrap()[0];
    assert!(y_stiff.is_finite() && (0.0..1e-10).contains(&y_stiff));
}

#[test]
fn optimize_brent_newton_and_levenberg_marquardt() {
    let root = brent_root(|x| x * x - 2.0, 0.0, 2.0, 1e-12, 100).unwrap();
    assert!((root - core::f64::consts::SQRT_2).abs() < 1e-11);

    // Solve x^2 + y^2 = 5, x - y = 1 -> (2, 1)
    let nr = newton_raphson(
        |v| vec![v[0] * v[0] + v[1] * v[1] - 5.0, v[0] - v[1] - 1.0],
        &[3.0, 0.5],
        1e-12,
        50,
    )
    .unwrap();
    assert!((nr[0] - 2.0).abs() < 1e-10);
    assert!((nr[1] - 1.0).abs() < 1e-10);

    // Fit y = a * exp(-b * t) with true (a=2.5, b=0.8)
    let ts: [f64; 6] = [0.0, 0.5, 1.0, 1.5, 2.0, 3.0];
    let ys: Vec<f64> = ts.iter().map(|&t| 2.5 * (-0.8 * t).exp()).collect();
    let (fit, _) = levenberg_marquardt(
        |p| {
            ts.iter()
                .zip(&ys)
                .map(|(&t, &y)| p[0] * (-p[1] * t).exp() - y)
                .collect()
        },
        &[1.0, 0.2],
        1e-10,
        100,
    )
    .unwrap();
    assert!((fit[0] - 2.5).abs() < 1e-8);
    assert!((fit[1] - 0.8).abs() < 1e-8);
}

#[test]
fn fft_spectrum_and_parseval_round_trip() {
    let n = 64;
    let signal: Vec<Complex> = (0..n)
        .map(|k| {
            let t = (k as f64) / (n as f64);
            let val = (2.0 * PI * 3.0 * t).cos() + 0.5 * (2.0 * PI * 7.0 * t).sin();
            Complex::new(val, 0.0)
        })
        .collect();
    let spec = fft(&signal).unwrap();
    // Peak at bin 3 (magnitude n/2 = 32) and bin 7 (magnitude n/4 = 16)
    assert!((spec[3].norm() - 32.0).abs() < 1e-9);
    assert!((spec[7].norm() - 16.0).abs() < 1e-9);

    let time_energy: f64 = signal.iter().map(|c| c.norm_sq()).sum();
    let freq_energy: f64 = spec.iter().map(|c| c.norm_sq()).sum::<f64>() / (n as f64);
    assert!((time_energy - freq_energy).abs() < 1e-9);

    let recon = ifft(&spec).unwrap();
    for (a, b) in signal.iter().zip(&recon) {
        assert!((a.re - b.re).abs() < 1e-11);
        assert!((a.im - b.im).abs() < 1e-11);
    }
}
