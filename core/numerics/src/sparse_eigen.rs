//! Sparse symmetric (generalized) eigensolver for the smallest eigenpairs.
//!
//! Solves `A x = λ M x` with `A` symmetric and `M` symmetric positive definite
//! by restarted shift-invert Lanczos in the `M`-inner product. The operator
//! `(A - σ M)⁻¹ M` is applied through one reusable [`SparseCholeskyFactor`],
//! so `A - σ M` must be symmetric positive definite (`σ < λ_min`). Its
//! eigenvalues `θ = 1 / (λ - σ)` are positive, and the largest `θ` belong to the
//! smallest `λ`.
//!
//! Each cycle builds a fully reorthogonalized Krylov basis in the
//! `M`-orthogonal complement of the locked (converged) eigenvectors and
//! solves the projected tridiagonal problem with
//! [`DMatrix::symmetric_eigen_faer`]. Converged Ritz pairs are locked from the
//! top of the spectrum down. A restart continues from the top unconverged Ritz
//! vector. After a lock, a full-weight deterministic pseudo-random vector is
//! mixed in, so the next Krylov space also contains further directions of
//! repeated eigenvalues. The solver stops only when a cycle in the complement
//! converges to an eigenvalue no smaller than the k-th locked one.
//!
//! A pair converges when its true relative residual
//! `‖A x - λ M x‖₂ / (‖A x‖₂ + |λ| ‖M x‖₂)` is at most `tol`, when the residual
//! is at the roundoff level of forming it, or when the Ritz value has settled
//! and further restarts stop reducing the residual (working precision).

use crate::NumericsError;
use crate::dense::{DMatrix, DVector};
use crate::sparse::{CsrMatrix, SparseCholeskyFactor};
use std::collections::HashMap;

/// Options for [`sparse_symmetric_eigen_smallest`] and [`sparse_generalized_eigen_smallest`].
#[derive(Debug, Clone, PartialEq)]
pub struct SparseEigenConfig {
    /// Shift `σ`. `A - σ M` must be symmetric positive definite, so `σ` must be
    /// below the smallest eigenvalue.
    pub shift: f64,
    /// Maximum number of Lanczos restarts after the first cycle.
    pub max_restarts: usize,
    /// Krylov basis size per cycle. The solver uses at least `2k + 2` and at
    /// most the dimension of the unlocked complement.
    pub subspace_size: usize,
    /// Convergence tolerance on the relative residual
    /// `‖A x - λ M x‖₂ / (‖A x‖₂ + |λ| ‖M x‖₂)`.
    pub tol: f64,
}

impl Default for SparseEigenConfig {
    fn default() -> Self {
        Self {
            shift: 0.0,
            max_restarts: 100,
            subspace_size: 20,
            tol: 1e-12,
        }
    }
}

/// Smallest eigenpairs in ascending order.
#[derive(Debug, Clone, PartialEq)]
pub struct SparseEigenResult {
    /// Eigenvalues `λ` in ascending order (Rayleigh quotients of the vectors).
    pub values: Vec<f64>,
    /// `M`-orthonormal eigenvectors; `vectors[i]` belongs to `values[i]`.
    pub vectors: Vec<DVector>,
    /// Relative residuals `‖A x - λ M x‖₂ / (‖A x‖₂ + |λ| ‖M x‖₂)`.
    pub residual_norms: Vec<f64>,
    /// Number of Lanczos cycles run (first cycle plus restarts).
    pub iterations: usize,
}

/// Smallest `k` eigenpairs of the symmetric sparse matrix `a` (`A x = λ x`).
///
/// `A - σ I` must be symmetric positive definite, otherwise
/// [`NumericsError::NotPositiveDefinite`] is returned.
pub fn sparse_symmetric_eigen_smallest(
    a: &CsrMatrix,
    k: usize,
    cfg: &SparseEigenConfig,
) -> Result<SparseEigenResult, NumericsError> {
    solve(a, None, k, cfg)
}

/// Smallest `k` eigenpairs of the symmetric generalized problem `A x = λ M x`.
///
/// `M` must be symmetric positive definite and `A - σ M` symmetric positive
/// definite, otherwise [`NumericsError::NotPositiveDefinite`] is returned.
/// Eigenvectors are `M`-orthonormal.
pub fn sparse_generalized_eigen_smallest(
    a: &CsrMatrix,
    m: &CsrMatrix,
    k: usize,
    cfg: &SparseEigenConfig,
) -> Result<SparseEigenResult, NumericsError> {
    solve(a, Some(m), k, cfg)
}

fn check_structure(mat: &CsrMatrix) -> Result<(), NumericsError> {
    if mat.rows != mat.cols {
        return Err(NumericsError::NotSquare);
    }
    let ok = mat.row_ptr.len() == mat.rows + 1
        && mat.row_ptr.first() == Some(&0)
        && mat.row_ptr.windows(2).all(|w| w[0] <= w[1])
        && mat.row_ptr.last() == Some(&mat.col_idx.len())
        && mat.col_idx.len() == mat.values.len()
        && mat.col_idx.iter().all(|&c| c < mat.cols);
    if !ok {
        return Err(NumericsError::InvalidInput(
            "malformed CSR matrix structure",
        ));
    }
    if mat.values.iter().any(|v| !v.is_finite()) {
        return Err(NumericsError::InvalidInput(
            "sparse matrix contains non-finite values",
        ));
    }
    Ok(())
}

/// Summed entries keyed by `(row, col)`, so duplicate entries are merged.
fn entry_map(mat: &CsrMatrix) -> HashMap<(usize, usize), f64> {
    let mut map = HashMap::with_capacity(mat.values.len());
    for r in 0..mat.rows {
        for idx in mat.row_ptr[r]..mat.row_ptr[r + 1] {
            *map.entry((r, mat.col_idx[idx])).or_insert(0.0) += mat.values[idx];
        }
    }
    map
}

fn check_symmetric(mat: &CsrMatrix, msg: &'static str) -> Result<(), NumericsError> {
    let map = entry_map(mat);
    for (&(r, c), &v) in &map {
        if r != c {
            let mirror = map.get(&(c, r)).copied().unwrap_or(0.0);
            if (v - mirror).abs() > (8.0 * f64::EPSILON) * v.abs().max(mirror.abs()) {
                return Err(NumericsError::InvalidInput(msg));
            }
        }
    }
    Ok(())
}

fn identity_csr(n: usize) -> CsrMatrix {
    CsrMatrix {
        rows: n,
        cols: n,
        row_ptr: (0..=n).collect(),
        col_idx: (0..n).collect(),
        values: vec![1.0; n],
    }
}

/// `A - σ M` as a CSR matrix.
fn shifted(a: &CsrMatrix, m: &CsrMatrix, sigma: f64) -> Result<CsrMatrix, NumericsError> {
    let mut triplets = Vec::with_capacity(a.values.len() + m.values.len());
    for r in 0..a.rows {
        for idx in a.row_ptr[r]..a.row_ptr[r + 1] {
            triplets.push((r, a.col_idx[idx], a.values[idx]));
        }
    }
    if sigma != 0.0 {
        for r in 0..m.rows {
            for idx in m.row_ptr[r]..m.row_ptr[r + 1] {
                triplets.push((r, m.col_idx[idx], -sigma * m.values[idx]));
            }
        }
    }
    CsrMatrix::from_triplets(a.rows, a.cols, &triplets)
}

fn dot(x: &[f64], y: &[f64]) -> f64 {
    x.iter().zip(y).map(|(a, b)| a * b).sum()
}

fn norm(x: &[f64]) -> f64 {
    dot(x, x).sqrt()
}

/// Deterministic xorshift vector with entries in `[-1, 1)`.
fn pseudo_random(n: usize, seed: u64) -> Vec<f64> {
    let mut s = seed
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(0xD1B5_4A32_D192_ED03)
        | 1;
    (0..n)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            ((s >> 11) as f64) / ((1u64 << 52) as f64) - 1.0
        })
        .collect()
}

/// `M`-inner-product context; `m == None` is the identity.
struct Metric<'a> {
    m: Option<&'a CsrMatrix>,
}

impl Metric<'_> {
    fn apply(&self, x: &[f64]) -> Result<Vec<f64>, NumericsError> {
        match self.m {
            None => Ok(x.to_vec()),
            Some(m) => Ok(m.mul_vec(&DVector::from_vec(x.to_vec()))?.data),
        }
    }
}

/// Two passes of classical Gram-Schmidt of `w` against the `M`-orthonormal
/// sets `(basis, m_basis)`. Returns the accumulated coefficients.
fn m_orthogonalize(w: &mut [f64], basis: &[Vec<f64>], m_basis: &[Vec<f64>]) -> Vec<f64> {
    let mut coeffs = vec![0.0; basis.len()];
    for _ in 0..2 {
        for (i, (q, mq)) in basis.iter().zip(m_basis).enumerate() {
            let h = dot(mq, w);
            coeffs[i] += h;
            for (wv, qv) in w.iter_mut().zip(q) {
                *wv -= h * qv;
            }
        }
    }
    coeffs
}

struct Cycle {
    /// Ritz values `θ`, descending.
    theta: Vec<f64>,
    /// Ritz vectors matching `theta`.
    vectors: Vec<Vec<f64>>,
}

#[allow(clippy::too_many_arguments)]
fn lanczos_cycle(
    factor: &SparseCholeskyFactor,
    metric: &Metric<'_>,
    locked: &[Vec<f64>],
    m_locked: &[Vec<f64>],
    start: Vec<f64>,
    steps: usize,
    fallback_seed: u64,
) -> Result<Option<Cycle>, NumericsError> {
    // M-normalized start vector in the complement of the locked vectors.
    let mut q0 = start;
    m_orthogonalize(&mut q0, locked, m_locked);
    let mut mq0 = metric.apply(&q0)?;
    let mut nrm = dot(&q0, &mq0).max(0.0).sqrt();
    if nrm <= 1e-8 * norm(&q0).max(f64::MIN_POSITIVE) || nrm == 0.0 {
        q0 = pseudo_random(q0.len(), fallback_seed);
        m_orthogonalize(&mut q0, locked, m_locked);
        mq0 = metric.apply(&q0)?;
        nrm = dot(&q0, &mq0).max(0.0).sqrt();
        if nrm == 0.0 || !nrm.is_finite() {
            return Ok(None);
        }
    }
    let inv = 1.0 / nrm;
    q0.iter_mut().for_each(|v| *v *= inv);
    mq0.iter_mut().for_each(|v| *v *= inv);

    let mut basis = vec![q0];
    let mut m_basis = vec![mq0];
    let mut alpha: Vec<f64> = Vec::with_capacity(steps);
    let mut beta: Vec<f64> = Vec::with_capacity(steps);

    for j in 0..steps {
        let mut w = factor.solve(&DVector::from_vec(m_basis[j].clone()))?.data;
        let w_scale = norm(&w);
        m_orthogonalize(&mut w, locked, m_locked);
        let coeffs = m_orthogonalize(&mut w, &basis, &m_basis);
        alpha.push(coeffs[j]);
        let mw = metric.apply(&w)?;
        let b = dot(&w, &mw).max(0.0).sqrt();
        // Stop at the step limit or on an invariant subspace.
        let breakdown = b.is_nan() || b <= 64.0 * f64::EPSILON * w_scale.max(alpha[j].abs());
        if j + 1 == steps || breakdown {
            break;
        }
        beta.push(b);
        let inv = 1.0 / b;
        basis.push(w.iter().map(|v| v * inv).collect());
        m_basis.push(mw.iter().map(|v| v * inv).collect());
    }

    let p = alpha.len();
    let mut t = DMatrix::zeros(p, p);
    for i in 0..p {
        t[(i, i)] = alpha[i];
        if i + 1 < p {
            t[(i, i + 1)] = beta[i];
            t[(i + 1, i)] = beta[i];
        }
    }
    let (evals, evecs) = t.symmetric_eigen_faer()?;
    let n = basis[0].len();
    let mut cycle = Cycle {
        theta: Vec::with_capacity(p),
        vectors: Vec::with_capacity(p),
    };
    for c in (0..p).rev() {
        let mut y = vec![0.0; n];
        for (i, q) in basis.iter().enumerate() {
            let s = evecs[(i, c)];
            for (yv, qv) in y.iter_mut().zip(q) {
                *yv += s * qv;
            }
        }
        cycle.theta.push(evals.data[c]);
        cycle.vectors.push(y);
    }
    Ok(Some(cycle))
}

/// `‖ |A| |x| ‖₂`, the roundoff scale of computing `A x`.
fn abs_mul_norm(mat: &CsrMatrix, x: &[f64]) -> f64 {
    let mut sum = 0.0;
    for r in 0..mat.rows {
        let mut row = 0.0;
        for idx in mat.row_ptr[r]..mat.row_ptr[r + 1] {
            row += (mat.values[idx] * x[mat.col_idx[idx]]).abs();
        }
        sum += row * row;
    }
    sum.sqrt()
}

/// An `M`-normalized candidate eigenpair with its true residual.
struct Pair {
    lambda: f64,
    x: Vec<f64>,
    mx: Vec<f64>,
    residual: f64,
    converged: bool,
}

fn evaluate(
    a: &CsrMatrix,
    m: Option<&CsrMatrix>,
    metric: &Metric<'_>,
    y: &[f64],
    tol: f64,
) -> Result<Pair, NumericsError> {
    let my = metric.apply(y)?;
    let mnorm = dot(y, &my).max(0.0).sqrt();
    if mnorm == 0.0 || !mnorm.is_finite() {
        return Err(NumericsError::InvalidInput("Ritz vector has zero M-norm"));
    }
    let x: Vec<f64> = y.iter().map(|v| v / mnorm).collect();
    let mx = metric.apply(&x)?;
    let ax = a.mul_vec(&DVector::from_vec(x.clone()))?.data;
    let lambda = dot(&x, &ax) / dot(&x, &mx);
    let r: Vec<f64> = ax.iter().zip(&mx).map(|(p, q)| p - lambda * q).collect();
    let r_norm = norm(&r);
    let denom = norm(&ax) + lambda.abs() * norm(&mx);
    let residual = if denom > 0.0 { r_norm / denom } else { r_norm };
    // Accept either the requested relative residual or the roundoff level of
    // forming `A x - λ M x` itself (needed for near-zero modes such as
    // rigid-body modes, where the relative measure is meaningless).
    let m_scale = match m {
        Some(m) => abs_mul_norm(m, &x),
        None => norm(&x),
    };
    let floor = 16.0 * f64::EPSILON * (abs_mul_norm(a, &x) + lambda.abs() * m_scale);
    let converged = r_norm <= tol * denom || r_norm <= floor;
    Ok(Pair {
        lambda,
        x,
        mx,
        residual,
        converged,
    })
}

/// Relative change of the top Ritz value below which it counts as settled.
const STALL_THETA_RTOL: f64 = 1e-10;
/// Consecutive non-improving restarts before a settled pair is accepted.
const STALL_CYCLES: usize = 2;
/// Largest relative residual a stalled pair may have and still be accepted.
const STALL_MAX_RESIDUAL: f64 = 1e-8;

fn solve(
    a: &CsrMatrix,
    m: Option<&CsrMatrix>,
    k: usize,
    cfg: &SparseEigenConfig,
) -> Result<SparseEigenResult, NumericsError> {
    check_structure(a)?;
    if let Some(m) = m {
        check_structure(m)?;
        if m.rows != a.rows {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{}x{}", a.rows, a.cols),
                got: format!("{}x{}", m.rows, m.cols),
            });
        }
    }
    let n = a.rows;
    if k == 0 || k >= n {
        return Err(NumericsError::InvalidInput(
            "number of eigenpairs k must satisfy 1 <= k < n",
        ));
    }
    if !cfg.shift.is_finite() {
        return Err(NumericsError::InvalidInput("shift must be finite"));
    }
    if !cfg.tol.is_finite() || cfg.tol <= 0.0 {
        return Err(NumericsError::InvalidInput(
            "tol must be finite and positive",
        ));
    }
    check_symmetric(a, "matrix A is not symmetric")?;
    let owned_identity;
    let m_mat = match m {
        Some(m) => {
            check_symmetric(m, "matrix M is not symmetric")?;
            SparseCholeskyFactor::factorize(m)?;
            m
        }
        None => {
            owned_identity = identity_csr(n);
            &owned_identity
        }
    };
    let factor = SparseCholeskyFactor::factorize(&shifted(a, m_mat, cfg.shift)?)?;
    let metric = Metric { m };

    let mut locked: Vec<Vec<f64>> = Vec::new();
    let mut m_locked: Vec<Vec<f64>> = Vec::new();
    let mut locked_theta: Vec<f64> = Vec::new();
    let mut locked_pairs: Vec<Pair> = Vec::new();
    let mut start = pseudo_random(n, n as u64);
    let mut cycles = 0;
    // (θ, best residual, stalled cycles) of the top unconverged candidate.
    let mut stall: Option<(f64, f64, usize)> = None;

    loop {
        if cycles > cfg.max_restarts {
            return Err(NumericsError::DidNotConverge { iterations: cycles });
        }
        cycles += 1;
        let free = n - locked.len();
        if free == 0 {
            break;
        }
        let steps = cfg.subspace_size.max(2 * k + 2).min(free);
        let seed = (n as u64) ^ ((cycles as u64) << 32);
        let Some(cycle) = lanczos_cycle(&factor, &metric, &locked, &m_locked, start, steps, seed)?
        else {
            // The complement is numerically empty.
            break;
        };
        if cycle.theta[0] <= 0.0 {
            return Err(NumericsError::NotPositiveDefinite);
        }

        // k-th largest locked θ before this cycle (the k-th smallest λ).
        let kth_theta = if locked_theta.len() >= k {
            let mut sorted = locked_theta.clone();
            sorted.sort_by(|x, y| y.total_cmp(x));
            Some(sorted[k - 1])
        } else {
            None
        };

        // Lock the converged Ritz pairs contiguous from the top of the spectrum.
        let mut i = 0;
        let mut done = false;
        while i < cycle.theta.len() && cycle.theta[i] > 0.0 {
            let mut pair = evaluate(a, m, &metric, &cycle.vectors[i], cfg.tol)?;
            if !pair.converged && i == 0 {
                // Converged to working precision: the Ritz value has settled and
                // restarts no longer halve the residual, so `tol` lies below the
                // attainable accuracy for this pair.
                let theta = cycle.theta[0];
                stall = match stall {
                    Some((prev_theta, best, count))
                        if (theta - prev_theta).abs() <= STALL_THETA_RTOL * theta =>
                    {
                        if pair.residual > 0.5 * best {
                            Some((theta, best, count + 1))
                        } else {
                            Some((theta, pair.residual, 0))
                        }
                    }
                    _ => Some((theta, pair.residual, 0)),
                };
                if let Some((_, best, count)) = stall {
                    pair.converged = count >= STALL_CYCLES && best <= STALL_MAX_RESIDUAL;
                }
            }
            if !pair.converged {
                break;
            }
            stall = None;
            // The complement holds nothing below the k-th locked eigenvalue.
            if let Some(kth) = kth_theta
                && i == 0
                && cycle.theta[0] <= kth * (1.0 + cfg.tol)
            {
                done = true;
                break;
            }
            locked.push(pair.x.clone());
            m_locked.push(pair.mx.clone());
            locked_theta.push(cycle.theta[i]);
            locked_pairs.push(pair);
            i += 1;
        }
        if done {
            break;
        }

        // Restart from the top unconverged Ritz vector. After locking, mix in a
        // full-weight random vector so that further directions of repeated
        // eigenvalues are present in the next Krylov space.
        let random_weight = if i > 0 || i == cycle.theta.len() {
            1.0
        } else {
            1e-6
        };
        let mut next = pseudo_random(n, seed.wrapping_add(0x5EED));
        let rnorm = norm(&next).max(f64::MIN_POSITIVE);
        next.iter_mut().for_each(|v| *v *= random_weight / rnorm);
        if let Some(y) = cycle.vectors.get(i) {
            let yn = norm(y).max(f64::MIN_POSITIVE);
            for (nv, yv) in next.iter_mut().zip(y) {
                *nv += yv / yn;
            }
        }
        start = next;
    }

    if locked_pairs.len() < k {
        return Err(NumericsError::DidNotConverge { iterations: cycles });
    }

    locked_pairs.sort_by(|x, y| x.lambda.total_cmp(&y.lambda));
    locked_pairs.truncate(k);
    let mut values = Vec::with_capacity(k);
    let mut vectors = Vec::with_capacity(k);
    let mut residual_norms = Vec::with_capacity(k);
    for pair in locked_pairs {
        values.push(pair.lambda);
        vectors.push(DVector::from_vec(pair.x));
        residual_norms.push(pair.residual);
    }
    Ok(SparseEigenResult {
        values,
        vectors,
        residual_norms,
        iterations: cycles,
    })
}
