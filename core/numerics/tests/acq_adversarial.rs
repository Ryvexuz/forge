use core::f64::consts::PI;
use numerics::dense::{DMatrix, DVector};
use numerics::fft::{fft, fft_std, ifft, Complex, FftPlan, FftPlanF32};
use numerics::sparse::{CsrMatrix, SparseCholeskyFactor};
use numerics::NumericsError;

fn build_spd_matrix(n: usize) -> DMatrix {
    let mut a = DMatrix::zeros(n, n);
    for i in 0..n {
        for j in 0..n {
            if i == j {
                a[(i, j)] = (n as f64) * 2.0 + 1.0;
            } else {
                let d = (i as isize - j as isize).unsigned_abs() as f64;
                a[(i, j)] = 1.0 / (d + 1.0);
            }
        }
    }
    a
}

fn rel_residual(a: &DMatrix, x: &DVector, b: &DVector) -> f64 {
    let ax = a.mul_vec(x).unwrap();
    let mut r_sq = 0.0;
    for i in 0..b.len() {
        let d = ax.data[i] - b.data[i];
        r_sq += d * d;
    }
    r_sq.sqrt() / b.norm_l2().max(1e-30)
}

#[test]
fn faer_vs_std_dense_parity() {
    let n = 64;
    let a = build_spd_matrix(n);
    let x_true = DVector::from_vec((0..n).map(|i| ((i as f64) * 0.37).sin() + 0.5).collect());
    let b = a.mul_vec(&x_true).unwrap();

    let x_lu_std = a.solve_lu_std(&b).unwrap();
    let x_lu_faer = a.solve_lu_faer(&b).unwrap();
    let x_chol_std = a.solve_cholesky_std(&b).unwrap();
    let x_chol_faer = a.solve_cholesky_faer(&b).unwrap();

    assert!(rel_residual(&a, &x_lu_faer, &b) < 1e-13);
    assert!(rel_residual(&a, &x_chol_faer, &b) < 1e-13);
    for i in 0..n {
        assert!((x_lu_faer.data[i] - x_lu_std.data[i]).abs() < 1e-12);
        assert!((x_chol_faer.data[i] - x_chol_std.data[i]).abs() < 1e-12);
    }

    let a16 = build_spd_matrix(16);
    let (evals_j, _) = a16.symmetric_eigen_jacobi(1e-12, 500).unwrap();
    let (evals_f16, _) = a16.symmetric_eigen_faer().unwrap();
    for i in 0..16 {
        assert!((evals_f16.data[i] - evals_j.data[i]).abs() < 1e-10);
    }

    let (evals_f, evecs_f) = a.symmetric_eigen_faer().unwrap();
    // Verify A * V = V * diag(lambda) on 64x64
    let av = a.matmul(&evecs_f).unwrap();
    let vd = evecs_f.matmul(&DMatrix::from_diag(&evals_f)).unwrap();
    let mut max_diff = 0.0_f64;
    for (x, y) in av.data.iter().zip(vd.data.iter()) {
        max_diff = max_diff.max((x - y).abs());
    }
    assert!(max_diff < 1e-10, "eigh residual {max_diff}");
}

#[test]
fn adversarial_singular_ill_conditioned_and_nonfinite_rejected() {
    // 1. Exact singular 64x64 matrix (duplicate rows) -> Err(SingularMatrix), no NaN, no panic
    let n = 64;
    let mut sing = build_spd_matrix(n);
    for j in 0..n {
        sing[(n - 1, j)] = sing[(0, j)];
    }
    let b = DVector::from_vec(vec![1.0; n]);
    assert_eq!(sing.lu_faer().unwrap_err(), NumericsError::SingularMatrix);
    assert_eq!(sing.solve_lu_faer(&b).unwrap_err(), NumericsError::SingularMatrix);
    assert_eq!(sing.solve_qr_least_squares_faer(&b).unwrap_err(), NumericsError::SingularMatrix);

    // 2. Severely ill-conditioned matrix (ratio 1e-16 below pivot_tol 1e-14) -> Err(SingularMatrix)
    let mut ill = DMatrix::identity(4);
    ill[(3, 3)] = 1e-16;
    let b4 = DVector::from_vec(vec![1.0; 4]);
    assert_eq!(ill.solve_lu_faer(&b4).unwrap_err(), NumericsError::SingularMatrix);

    // 3. Non-finite entries -> Err(InvalidInput)
    let mut nan_mat = DMatrix::identity(3);
    nan_mat[(1, 2)] = f64::NAN;
    let b3 = DVector::from_vec(vec![1.0; 3]);
    assert!(matches!(nan_mat.lu_faer(), Err(NumericsError::InvalidInput(_))));
    assert!(matches!(nan_mat.cholesky_faer(), Err(NumericsError::InvalidInput(_))));
    assert!(matches!(nan_mat.svd_faer(), Err(NumericsError::InvalidInput(_))));
    assert!(matches!(nan_mat.symmetric_eigen_faer(), Err(NumericsError::InvalidInput(_))));

    let mut inf_rhs = b3.clone();
    inf_rhs.data[0] = f64::INFINITY;
    assert!(matches!(DMatrix::identity(3).solve_lu_faer(&inf_rhs), Err(NumericsError::InvalidInput(_))));

    // 4. Indefinite matrix -> Err(NotPositiveDefinite) on dense & sparse Cholesky
    let indef = DMatrix::from_row_major(2, 2, vec![1.0, 2.0, 2.0, 1.0]).unwrap();
    assert_eq!(indef.cholesky_faer().unwrap_err(), NumericsError::NotPositiveDefinite);

    let sp_singular = CsrMatrix::from_triplets(3, 3, &[(0, 0, 2.0), (1, 1, 2.0)]).unwrap();
    assert_eq!(sp_singular.cholesky_solve_faer(&b3).unwrap_err(), NumericsError::NotPositiveDefinite);
    assert_eq!(sp_singular.lu_solve_faer(&b3).unwrap_err(), NumericsError::SingularMatrix);

    // 5. Sparse SPD direct solve + reusable factor parity
    let sp_spd = CsrMatrix::from_triplets(
        3,
        3,
        &[
            (0, 0, 4.0), (0, 1, -1.0),
            (1, 0, -1.0), (1, 1, 4.0), (1, 2, -1.0),
            (2, 1, -1.0), (2, 2, 4.0),
        ],
    )
    .unwrap();
    let factor = SparseCholeskyFactor::factorize(&sp_spd).unwrap();
    let x_sp = factor.solve(&b3).unwrap();
    let x_lu = sp_spd.lu_solve_faer(&b3).unwrap();
    let (x_cg, _) = sp_spd.cg_solve(&b3, 1e-13, 100).unwrap();
    for i in 0..3 {
        assert!((x_sp.data[i] - x_cg.data[i]).abs() < 1e-11);
        assert!((x_lu.data[i] - x_cg.data[i]).abs() < 1e-11);
    }
}

#[test]
fn adversarial_fft_zero_size_and_non_power_of_two() {
    // 1. Zero-size FFT rejected cleanly
    assert!(matches!(FftPlan::new(0), Err(NumericsError::InvalidInput(_))));
    assert!(matches!(FftPlanF32::new(0), Err(NumericsError::InvalidInput(_))));
    assert!(matches!(fft(&[]), Err(NumericsError::InvalidInput(_))));
    assert!(matches!(fft_std(&[]), Err(NumericsError::InvalidInput(_))));

    // 2. Dimension mismatch rejected cleanly
    let plan8 = FftPlan::new(8).unwrap();
    let mut wrong_buf = vec![Complex::default(); 7];
    assert!(matches!(
        plan8.forward_in_place(&mut wrong_buf),
        Err(NumericsError::DimensionMismatch { .. })
    ));

    // 3. Non-power-of-two: fft_std rejects, while FftPlan / fft / ifft match naive DFT
    for &n in &[1usize, 7, 12, 37, 100] {
        let signal: Vec<Complex> = (0..n)
            .map(|k| {
                let t = (k as f64) / (n as f64);
                Complex::new((2.0 * PI * 2.0 * t).cos(), (2.0 * PI * 3.0 * t).sin())
            })
            .collect();
        if !n.is_power_of_two() {
            assert!(matches!(fft_std(&signal), Err(NumericsError::InvalidInput(_))));
        }

        let spec = fft(&signal).unwrap();
        let recon = ifft(&spec).unwrap();

        // Naive O(N^2) DFT reference
        for k in 0..n {
            let mut sum = Complex::default();
            for (j, s) in signal.iter().enumerate() {
                let angle = -2.0 * PI * ((k * j) as f64) / (n as f64);
                let w = Complex::new(angle.cos(), angle.sin());
                sum = sum + (*s * w);
            }
            assert!((spec[k].re - sum.re).abs() < 1e-10, "n={n} k={k} re");
            assert!((spec[k].im - sum.im).abs() < 1e-10, "n={n} k={k} im");
        }
        for (a, b) in signal.iter().zip(&recon) {
            assert!((a.re - b.re).abs() < 1e-11);
            assert!((a.im - b.im).abs() < 1e-11);
        }
    }
}
