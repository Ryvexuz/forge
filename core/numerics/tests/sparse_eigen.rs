use core::f64::consts::PI;
use numerics::NumericsError;
use numerics::dense::{DMatrix, DVector};
use numerics::sparse::CsrMatrix;
use numerics::sparse_eigen::{
    SparseEigenConfig, SparseEigenResult, sparse_generalized_eigen_smallest,
    sparse_symmetric_eigen_smallest,
};

fn laplacian_1d(n: usize) -> CsrMatrix {
    let mut t = Vec::new();
    for i in 0..n {
        t.push((i, i, 2.0));
        if i + 1 < n {
            t.push((i, i + 1, -1.0));
            t.push((i + 1, i, -1.0));
        }
    }
    CsrMatrix::from_triplets(n, n, &t).unwrap()
}

fn laplacian_2d(g: usize) -> CsrMatrix {
    let n = g * g;
    let id = |i: usize, j: usize| i * g + j;
    let mut t = Vec::new();
    for i in 0..g {
        for j in 0..g {
            t.push((id(i, j), id(i, j), 4.0));
            if i + 1 < g {
                t.push((id(i, j), id(i + 1, j), -1.0));
                t.push((id(i + 1, j), id(i, j), -1.0));
            }
            if j + 1 < g {
                t.push((id(i, j), id(i, j + 1), -1.0));
                t.push((id(i, j + 1), id(i, j), -1.0));
            }
        }
    }
    CsrMatrix::from_triplets(n, n, &t).unwrap()
}

/// 1D eigenvalue `4 sin²(mπ / (2(n+1)))`.
fn s(m: usize, n: usize) -> f64 {
    let v = (m as f64 * PI / (2.0 * (n as f64 + 1.0))).sin();
    4.0 * v * v
}

fn mat_vec(a: &CsrMatrix, x: &DVector) -> DVector {
    a.mul_vec(x).unwrap()
}

fn norm(x: &DVector) -> f64 {
    x.norm_l2()
}

/// Standard-problem checks: relative residual and orthonormality.
fn check_standard(a: &CsrMatrix, res: &SparseEigenResult, expected: &[f64]) {
    assert_eq!(res.values.len(), expected.len());
    assert_eq!(res.vectors.len(), expected.len());
    assert_eq!(res.residual_norms.len(), expected.len());
    for (i, (&got, &want)) in res.values.iter().zip(expected).enumerate() {
        assert!(
            (got - want).abs() < 1e-10,
            "eigenvalue {i}: got {got:e}, want {want:e}"
        );
        let x = &res.vectors[i];
        let ax = mat_vec(a, x);
        let mut r = ax.clone();
        r.axpy(-got, x).unwrap();
        let rel = norm(&r) / (norm(&ax) + got.abs());
        assert!(rel < 1e-10, "relative residual {i}: {rel:e}");
        assert!(res.residual_norms[i] < 1e-10, "reported residual {i}");
    }
    for i in 0..res.vectors.len() {
        for j in 0..res.vectors.len() {
            let d = res.vectors[i].dot(&res.vectors[j]).unwrap();
            let delta = if i == j { 1.0 } else { 0.0 };
            assert!((d - delta).abs() < 1e-10, "x_{i}^T x_{j} = {d:e}");
        }
    }
    for w in res.values.windows(2) {
        assert!(w[0] <= w[1], "eigenvalues not ascending");
    }
}

#[test]
fn laplacian_1d_matches_analytical_spectrum() {
    for &(n, k) in &[(200usize, 6usize), (400, 8)] {
        let a = laplacian_1d(n);
        let res = sparse_symmetric_eigen_smallest(&a, k, &SparseEigenConfig::default()).unwrap();
        let expected: Vec<f64> = (1..=k).map(|m| s(m, n)).collect();
        check_standard(&a, &res, &expected);
        assert!(res.iterations >= 1);
    }
}

fn laplacian_2d_expected(g: usize, k: usize) -> Vec<f64> {
    let mut all = Vec::new();
    for p in 1..=6 {
        for q in 1..=6 {
            all.push(s(p, g) + s(q, g));
        }
    }
    all.sort_by(|x, y| x.total_cmp(y));
    all.truncate(k);
    all
}

#[test]
fn laplacian_2d_membrane_includes_degenerate_modes() {
    let g = 20;
    let a = laplacian_2d(g);
    assert_eq!(a.rows, 400);
    // k = 6 covers (1,1), (1,2)=(2,1), (2,2), (1,3)=(3,1);
    // k = 5 cuts through the degenerate (1,3)/(3,1) pair.
    for k in [6usize, 5, 3] {
        let res = sparse_symmetric_eigen_smallest(&a, k, &SparseEigenConfig::default()).unwrap();
        let expected = laplacian_2d_expected(g, k);
        check_standard(&a, &res, &expected);
        // λ_{1,2} == λ_{2,1}: both copies are returned with orthogonal vectors.
        let l12 = s(1, g) + s(2, g);
        assert!((res.values[1] - l12).abs() < 1e-10);
        assert!((res.values[2] - l12).abs() < 1e-10);
        assert!((res.values[1] - res.values[2]).abs() < 1e-10);
    }
}

#[test]
fn small_subspace_forces_restarts_and_still_converges() {
    let a = laplacian_1d(200);
    let cfg = SparseEigenConfig {
        subspace_size: 1,
        ..SparseEigenConfig::default()
    };
    let k = 4;
    let res = sparse_symmetric_eigen_smallest(&a, k, &cfg).unwrap();
    assert!(
        res.iterations > 1,
        "expected restarts, got {}",
        res.iterations
    );
    let expected: Vec<f64> = (1..=k).map(|m| s(m, 200)).collect();
    check_standard(&a, &res, &expected);
}

/// Linear-element bar: stiffness `K` and consistent mass `M` on `nodes` nodes.
/// `fixed` removes both end nodes (Dirichlet); otherwise the bar is free-free.
fn bar(nodes: usize, fixed: bool) -> (CsrMatrix, CsrMatrix) {
    let elems = if fixed { nodes + 1 } else { nodes - 1 };
    let h = 1.0 / elems as f64;
    let mut kt = Vec::new();
    let mut mt = Vec::new();
    for e in 0..elems {
        // Global node ids of the element ends, `None` for a fixed node.
        let (a, b) = if fixed {
            (e.checked_sub(1), if e < nodes { Some(e) } else { None })
        } else {
            (Some(e), Some(e + 1))
        };
        let ends = [a, b];
        let ke = [[1.0 / h, -1.0 / h], [-1.0 / h, 1.0 / h]];
        let me = [[2.0 * h / 6.0, h / 6.0], [h / 6.0, 2.0 * h / 6.0]];
        for (li, gi) in ends.iter().enumerate() {
            for (lj, gj) in ends.iter().enumerate() {
                if let (Some(i), Some(j)) = (gi, gj) {
                    kt.push((*i, *j, ke[li][lj]));
                    mt.push((*i, *j, me[li][lj]));
                }
            }
        }
    }
    (
        CsrMatrix::from_triplets(nodes, nodes, &kt).unwrap(),
        CsrMatrix::from_triplets(nodes, nodes, &mt).unwrap(),
    )
}

fn to_dense(a: &CsrMatrix) -> DMatrix {
    let mut d = DMatrix::zeros(a.rows, a.cols);
    for r in 0..a.rows {
        for idx in a.row_ptr[r]..a.row_ptr[r + 1] {
            d[(r, a.col_idx[idx])] += a.values[idx];
        }
    }
    d
}

/// Dense oracle: eigenvalues of `L⁻¹ K L⁻ᵀ` with `M = L Lᵀ`.
fn dense_generalized(k: &CsrMatrix, m: &CsrMatrix) -> Vec<f64> {
    let l = to_dense(m).cholesky().unwrap();
    let linv = l.inverse().unwrap();
    let c = linv
        .matmul(&to_dense(k))
        .unwrap()
        .matmul(&linv.transpose())
        .unwrap();
    let mut sym = c.clone();
    for i in 0..c.rows {
        for j in 0..c.cols {
            sym[(i, j)] = 0.5 * (c[(i, j)] + c[(j, i)]);
        }
    }
    sym.symmetric_eigen_faer().unwrap().0.data
}

fn check_generalized(
    k_mat: &CsrMatrix,
    m_mat: &CsrMatrix,
    res: &SparseEigenResult,
    oracle: &[f64],
) {
    let k = res.values.len();
    for i in 0..k {
        assert!(
            (res.values[i] - oracle[i]).abs() < 1e-9,
            "eigenvalue {i}: sparse {:e}, dense {:e}",
            res.values[i],
            oracle[i]
        );
    }
    let mx: Vec<DVector> = res.vectors.iter().map(|x| mat_vec(m_mat, x)).collect();
    for i in 0..k {
        for (j, mx_j) in mx.iter().enumerate() {
            let d = res.vectors[i].dot(mx_j).unwrap();
            let delta = if i == j { 1.0 } else { 0.0 };
            assert!((d - delta).abs() < 1e-10, "x_{i}^T M x_{j} = {d:e}");
        }
        // Absolute generalized residual against the stiffness scale.
        let mut r = mat_vec(k_mat, &res.vectors[i]);
        r.axpy(-res.values[i], &mx[i]).unwrap();
        let kx = mat_vec(k_mat, &res.vectors[i]);
        let denom = norm(&kx) + res.values[i].abs() * norm(&mx[i]);
        assert!(
            norm(&r) <= 1e-10 * denom.max(1.0),
            "residual {i}: {:e}",
            norm(&r)
        );
    }
}

#[test]
fn consistent_mass_bar_matches_dense_oracle_with_zero_shift() {
    let (k_mat, m_mat) = bar(150, true);
    let oracle = dense_generalized(&k_mat, &m_mat);
    let res = sparse_generalized_eigen_smallest(&k_mat, &m_mat, 6, &SparseEigenConfig::default())
        .unwrap();
    check_generalized(&k_mat, &m_mat, &res, &oracle);
    // Sanity: continuum fixed-fixed bar frequencies λ ≈ (mπ)².
    assert!((res.values[0] - PI * PI).abs() / (PI * PI) < 1e-3);
}

#[test]
fn free_floating_bar_with_negative_shift_finds_rigid_mode() {
    let (k_mat, m_mat) = bar(150, false);
    // K is singular (rigid translation), so σ = 0 must be rejected.
    assert_eq!(
        sparse_generalized_eigen_smallest(&k_mat, &m_mat, 4, &SparseEigenConfig::default()),
        Err(NumericsError::NotPositiveDefinite)
    );
    let oracle = dense_generalized(&k_mat, &m_mat);
    let cfg = SparseEigenConfig {
        shift: -1.0,
        ..SparseEigenConfig::default()
    };
    let res = sparse_generalized_eigen_smallest(&k_mat, &m_mat, 4, &cfg).unwrap();
    check_generalized(&k_mat, &m_mat, &res, &oracle);
    assert!(
        res.values[0].abs() < 1e-9,
        "rigid mode λ = {:e}",
        res.values[0]
    );
    // The rigid mode is constant along the bar.
    let x0 = &res.vectors[0].data;
    for v in x0 {
        assert!((v - x0[0]).abs() < 1e-8);
    }
}

#[test]
fn positive_shift_below_lowest_eigenvalue() {
    let (k_mat, m_mat) = bar(150, true);
    // (K + 5M, M) has eigenvalues λ_K + 5 > 2.
    let mut t = Vec::new();
    for (mat, scale) in [(&k_mat, 1.0), (&m_mat, 5.0)] {
        for r in 0..mat.rows {
            for idx in mat.row_ptr[r]..mat.row_ptr[r + 1] {
                t.push((r, mat.col_idx[idx], scale * mat.values[idx]));
            }
        }
    }
    let a = CsrMatrix::from_triplets(150, 150, &t).unwrap();
    let oracle = dense_generalized(&a, &m_mat);
    let base = dense_generalized(&k_mat, &m_mat);
    for i in 0..5 {
        assert!((oracle[i] - (base[i] + 5.0)).abs() < 1e-8);
    }
    let cfg = SparseEigenConfig {
        shift: 2.0,
        ..SparseEigenConfig::default()
    };
    let res = sparse_generalized_eigen_smallest(&a, &m_mat, 5, &cfg).unwrap();
    check_generalized(&a, &m_mat, &res, &oracle);
}

#[test]
fn rejects_invalid_inputs() {
    let cfg = SparseEigenConfig::default();
    let a = laplacian_1d(10);
    let id = |n: usize| {
        CsrMatrix::from_triplets(n, n, &(0..n).map(|i| (i, i, 1.0)).collect::<Vec<_>>()).unwrap()
    };

    // Non-square A and M.
    let rect = CsrMatrix::from_triplets(10, 9, &[(0, 0, 1.0)]).unwrap();
    assert_eq!(
        sparse_symmetric_eigen_smallest(&rect, 2, &cfg),
        Err(NumericsError::NotSquare)
    );
    assert_eq!(
        sparse_generalized_eigen_smallest(&a, &rect, 2, &cfg),
        Err(NumericsError::NotSquare)
    );

    // Size mismatch between A and M.
    assert!(matches!(
        sparse_generalized_eigen_smallest(&a, &id(9), 2, &cfg),
        Err(NumericsError::DimensionMismatch { .. })
    ));

    // Asymmetric A.
    let mut t: Vec<(usize, usize, f64)> = (0..10).map(|i| (i, i, 2.0)).collect();
    t.push((0, 1, -1.0));
    t.push((1, 0, -0.5));
    let asym = CsrMatrix::from_triplets(10, 10, &t).unwrap();
    assert!(matches!(
        sparse_symmetric_eigen_smallest(&asym, 2, &cfg),
        Err(NumericsError::InvalidInput(_))
    ));
    assert!(matches!(
        sparse_generalized_eigen_smallest(&asym, &id(10), 2, &cfg),
        Err(NumericsError::InvalidInput(_))
    ));

    // Indefinite M (A - 0·M is SPD, so M itself must be checked).
    let mut mt: Vec<(usize, usize, f64)> = (0..10).map(|i| (i, i, 1.0)).collect();
    mt[3].2 = -1.0;
    let m_indef = CsrMatrix::from_triplets(10, 10, &mt).unwrap();
    assert_eq!(
        sparse_generalized_eigen_smallest(&a, &m_indef, 2, &cfg),
        Err(NumericsError::NotPositiveDefinite)
    );

    // Indefinite shifted matrix: σ above λ_1.
    let n = 200;
    let lap = laplacian_1d(n);
    let above = SparseEigenConfig {
        shift: 0.5 * (s(1, n) + s(2, n)),
        ..SparseEigenConfig::default()
    };
    assert_eq!(
        sparse_symmetric_eigen_smallest(&lap, 3, &above),
        Err(NumericsError::NotPositiveDefinite)
    );
    assert_eq!(
        sparse_generalized_eigen_smallest(&lap, &id(n), 3, &above),
        Err(NumericsError::NotPositiveDefinite)
    );

    // k == 0 and k >= n.
    for k in [0usize, 10, 11] {
        assert!(matches!(
            sparse_symmetric_eigen_smallest(&a, k, &cfg),
            Err(NumericsError::InvalidInput(_))
        ));
        assert!(matches!(
            sparse_generalized_eigen_smallest(&a, &id(10), k, &cfg),
            Err(NumericsError::InvalidInput(_))
        ));
    }

    // NaN / Inf entries (built directly; from_triplets already rejects them).
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut a_bad = a.clone();
        a_bad.values[0] = bad;
        assert!(matches!(
            sparse_symmetric_eigen_smallest(&a_bad, 2, &cfg),
            Err(NumericsError::InvalidInput(_))
        ));
        let mut m_bad = id(10);
        m_bad.values[4] = bad;
        assert!(matches!(
            sparse_generalized_eigen_smallest(&a, &m_bad, 2, &cfg),
            Err(NumericsError::InvalidInput(_))
        ));
        let bad_cfg = SparseEigenConfig {
            shift: bad,
            ..SparseEigenConfig::default()
        };
        assert!(matches!(
            sparse_symmetric_eigen_smallest(&a, 2, &bad_cfg),
            Err(NumericsError::InvalidInput(_))
        ));
        let bad_tol = SparseEigenConfig {
            tol: bad,
            ..SparseEigenConfig::default()
        };
        assert!(matches!(
            sparse_symmetric_eigen_smallest(&a, 2, &bad_tol),
            Err(NumericsError::InvalidInput(_))
        ));
    }
}
