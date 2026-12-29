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
//! top of the spectrum down. Restarts are thick restarts: the next cycle keeps
//! the unconverged Ritz vectors and continues the same Krylov space, so
//! progress carries over between cycles and unconverged pairs are never
//! perturbed. Only a lock made once `k` pairs are locked is followed by a fresh
//! restart from the top unconverged Ritz vector with a full-weight
//! deterministic pseudo-random vector mixed in, so the next Krylov space also
//! contains further directions of repeated eigenvalues. The solver stops only
//! when such a cycle in the complement converges to an eigenvalue no smaller
//! than the k-th locked one.
//!
//! A pair converges when its true relative residual
//! `‖A x - λ M x‖₂ / (‖A x‖₂ + |λ| ‖M x‖₂)` is at most `tol`, or when the
//! residual is at the roundoff level `16 ε (‖|A| |x|‖₂ + |λ| ‖|M| |x|‖₂)` of
//! forming `A x - λ M x` itself. The second test is what accepts near-zero
//! (rigid-body) modes, whose relative residual is a `0 / 0` ratio near 1, and
//! strongly cancelling modes for which `tol` is below the attainable accuracy.
//! There is no other acceptance path: a pair that reaches neither level makes
//! the solver return [`NumericsError::DidNotConverge`].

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
    /// `‖A x - λ M x‖₂ / (‖A x‖₂ + |λ| ‖M x‖₂)`. A pair whose residual is at
    /// the roundoff level of forming it is also accepted (see the module docs).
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
    /// Relative residuals `‖A x - λ M x‖₂ / (‖A x‖₂ + |λ| ‖M x‖₂)`. Each is at
    /// most `tol` unless the pair was accepted at the roundoff level; for a
    /// near-zero (rigid-body) mode this ratio is `0 / 0` and reads about 1.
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
    if mat.is_strictly_sorted_finite()? {
        let (csc, _) = mat.to_faer_csc()?;
        return mat
            .check_symmetry_sorted_csc(&csc)
            .map_err(|_| NumericsError::InvalidInput(msg));
    }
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
    if sigma == 0.0 && a.is_strictly_sorted_finite()? {
        return Ok(a.clone());
    }
    if a.is_strictly_sorted_finite()? && m.is_strictly_sorted_finite()? {
        let rows = a.rows;
        let mut row_ptr = Vec::with_capacity(rows + 1);
        let mut col_idx = Vec::with_capacity(a.values.len().max(m.values.len()));
        let mut values = Vec::with_capacity(a.values.len().max(m.values.len()));
        row_ptr.push(0);
        for r in 0..rows {
            let mut pa = a.row_ptr[r];
            let pa_end = a.row_ptr[r + 1];
            let mut pm = m.row_ptr[r];
            let pm_end = m.row_ptr[r + 1];
            while pa < pa_end && pm < pm_end {
                let ca = a.col_idx[pa];
                let cm = m.col_idx[pm];
                let (c, v) = if ca == cm {
                    let v = a.values[pa] - sigma * m.values[pm];
                    pa += 1;
                    pm += 1;
                    (ca, v)
                } else if ca < cm {
                    let v = a.values[pa];
                    pa += 1;
                    (ca, v)
                } else {
                    let v = -sigma * m.values[pm];
                    pm += 1;
                    (cm, v)
                };
                if !v.is_finite() {
                    return Err(NumericsError::InvalidInput(
                        "shifted matrix entry overflowed",
                    ));
                }
                col_idx.push(c);
                values.push(v);
            }
            while pa < pa_end {
                col_idx.push(a.col_idx[pa]);
                values.push(a.values[pa]);
                pa += 1;
            }
            while pm < pm_end {
                let v = -sigma * m.values[pm];
                if !v.is_finite() {
                    return Err(NumericsError::InvalidInput(
                        "shifted matrix entry overflowed",
                    ));
                }
                col_idx.push(m.col_idx[pm]);
                values.push(v);
                pm += 1;
            }
            row_ptr.push(col_idx.len());
        }
        return Ok(CsrMatrix {
            rows,
            cols: a.cols,
            row_ptr,
            col_idx,
            values,
        });
    }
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
            Some(m) => {
                let mut out = vec![0.0; x.len()];
                m.spmv_unchecked_into(x, &mut out)?;
                Ok(out)
            }
        }
    }
}

/// Two passes of modified Gram-Schmidt of `w` against the `M`-orthonormal
/// locked set `(locked, m_locked)` and then the `M`-orthonormal Krylov basis
/// `(basis, m_basis)`. Returns the accumulated coefficients of each set.
///
/// Both sets are covered in every pass. Orthogonalizing against the locked
/// set only once, before the basis, would let the roundoff-level locked
/// components of the basis vectors leak back into `w`; normalizing by a small
/// `β` then amplifies them at every Lanczos step.
fn m_orthogonalize(
    w: &mut [f64],
    locked: (&[Vec<f64>], &[Vec<f64>]),
    basis: (&[Vec<f64>], &[Vec<f64>]),
) -> (Vec<f64>, Vec<f64>) {
    let mut coeffs = (vec![0.0; locked.0.len()], vec![0.0; basis.0.len()]);
    for _ in 0..2 {
        for (set, acc) in [(locked, &mut coeffs.0), (basis, &mut coeffs.1)] {
            for (i, (q, mq)) in set.0.iter().zip(set.1).enumerate() {
                let h = dot(mq, w);
                acc[i] += h;
                for (wv, qv) in w.iter_mut().zip(q) {
                    *wv -= h * qv;
                }
            }
        }
    }
    coeffs
}

fn sum_sq(x: &[f64]) -> f64 {
    dot(x, x)
}

/// How a Lanczos cycle starts.
enum Start {
    /// A fresh Krylov space from this vector.
    Vector(Vec<f64>),
    /// Thick restart: keep the `M`-orthonormal Ritz vectors `ritz` (with Ritz
    /// values `theta`) of the previous cycle and continue the Krylov space from
    /// its outgoing residual direction `next`.
    Thick {
        ritz: Vec<Vec<f64>>,
        theta: Vec<f64>,
        next: Vec<f64>,
    },
}

struct Cycle {
    /// Ritz values `θ`, descending.
    theta: Vec<f64>,
    /// Ritz vectors matching `theta`.
    vectors: Vec<Vec<f64>>,
    /// `M`-normalized continuation direction of the Krylov space, `None` when
    /// the cycle ended on an invariant subspace.
    next: Option<Vec<f64>>,
}

/// A vector and its product with `M`.
type VecPair = (Vec<f64>, Vec<f64>);

/// `M`-orthogonalizes `v` against the locked vectors and `(basis, m_basis)` and
/// `M`-normalizes it. Falls back to a pseudo-random vector when `v` lies
/// (numerically) in their span. `None` if the complement is empty.
fn m_normalized(
    metric: &Metric<'_>,
    locked: &[Vec<f64>],
    m_locked: &[Vec<f64>],
    basis: &[Vec<f64>],
    m_basis: &[Vec<f64>],
    v: Vec<f64>,
    fallback_seed: u64,
) -> Result<Option<VecPair>, NumericsError> {
    let mut q = v;
    // Both norms are `M`-norms, so the cancellation test is invariant to the
    // scale of `M`.
    let before = dot(&q, &metric.apply(&q)?).max(0.0).sqrt();
    m_orthogonalize(&mut q, (locked, m_locked), (basis, m_basis));
    let mut mq = metric.apply(&q)?;
    let mut nrm = dot(&q, &mq).max(0.0).sqrt();
    if nrm.is_nan() || nrm <= 1e-8 * before {
        q = pseudo_random(q.len(), fallback_seed);
        m_orthogonalize(&mut q, (locked, m_locked), (basis, m_basis));
        mq = metric.apply(&q)?;
        nrm = dot(&q, &mq).max(0.0).sqrt();
        if nrm == 0.0 || !nrm.is_finite() {
            return Ok(None);
        }
    }
    let inv = 1.0 / nrm;
    q.iter_mut().for_each(|v| *v *= inv);
    mq.iter_mut().for_each(|v| *v *= inv);
    Ok(Some((q, mq)))
}

/// One Lanczos cycle of the operator `(A - σ M)⁻¹ M` in the `M`-orthogonal
/// complement of `locked`, with at most `steps` basis vectors.
///
/// The projected matrix is assembled from the Gram-Schmidt coefficients, so it
/// is the Rayleigh-Ritz matrix of the whole basis, including the Ritz vectors
/// kept by a thick restart.
#[allow(clippy::too_many_arguments)]
fn lanczos_cycle(
    factor: &SparseCholeskyFactor,
    metric: &Metric<'_>,
    locked: &[Vec<f64>],
    m_locked: &[Vec<f64>],
    start: Start,
    steps: usize,
    fallback_seed: u64,
) -> Result<Option<Cycle>, NumericsError> {
    let mut basis: Vec<Vec<f64>> = Vec::with_capacity(steps);
    let mut m_basis: Vec<Vec<f64>> = Vec::with_capacity(steps);
    let mut t = DMatrix::zeros(steps, steps);
    let first = match start {
        Start::Vector(v) => v,
        Start::Thick { ritz, theta, next } => {
            // Kept Ritz vectors are mutually M-orthogonal and diagonalize the
            // previous projection: their block of the new projection is
            // diag(θ). Their coupling to `next` comes from its coefficients.
            for (i, (y, th)) in ritz.into_iter().zip(theta).enumerate() {
                let my = metric.apply(&y)?;
                basis.push(y);
                m_basis.push(my);
                t[(i, i)] = th;
            }
            next
        }
    };
    let Some((q0, mq0)) = m_normalized(
        metric,
        locked,
        m_locked,
        &basis,
        &m_basis,
        first,
        fallback_seed,
    )?
    else {
        if basis.is_empty() {
            return Ok(None);
        }
        return finish(&basis, &t, None).map(Some);
    };
    basis.push(q0);
    m_basis.push(mq0);

    let mut next = None;
    let mut j = basis.len() - 1;
    let mut w = vec![0.0; basis[0].len()];
    loop {
        w.copy_from_slice(&m_basis[j]);
        factor.solve_in_place_slice(&mut w)?;
        let (locked_coeffs, coeffs) =
            m_orthogonalize(&mut w, (locked, m_locked), (&basis, &m_basis));
        for (i, &c) in coeffs.iter().enumerate() {
            t[(i, j)] = c;
            t[(j, i)] = c;
        }
        let mut mw = metric.apply(&w)?;
        let b = dot(&w, &mw).max(0.0).sqrt();
        // `M`-norm of `w` before orthogonalization (the bases are
        // M-orthonormal), so the test is invariant to the scale of `M`.
        let w_scale = (b * b + sum_sq(&locked_coeffs) + sum_sq(&coeffs)).sqrt();
        // Stop on an invariant subspace (also catches NaN).
        if b.is_nan() || b <= 64.0 * f64::EPSILON * w_scale {
            break;
        }
        let inv = 1.0 / b;
        let q: Vec<f64> = w.iter().map(|v| v * inv).collect();
        if j + 1 == steps {
            next = Some(q);
            break;
        }
        mw.iter_mut().for_each(|v| *v *= inv);
        basis.push(q);
        m_basis.push(mw);
        j += 1;
    }
    finish(&basis, &t, next).map(Some)
}

/// Ritz pairs of the projected matrix `t` (leading `basis.len()` block).
fn finish(basis: &[Vec<f64>], t: &DMatrix, next: Option<Vec<f64>>) -> Result<Cycle, NumericsError> {
    let p = basis.len();
    let mut tp = DMatrix::zeros(p, p);
    for i in 0..p {
        for j in 0..p {
            tp[(i, j)] = t[(i, j)];
        }
    }
    let (evals, evecs) = tp.symmetric_eigen_faer()?;
    let n = basis[0].len();
    let mut cycle = Cycle {
        theta: Vec::with_capacity(p),
        vectors: Vec::with_capacity(p),
        next,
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
    Ok(cycle)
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
    let mut ax = vec![0.0; x.len()];
    a.spmv_unchecked_into(&x, &mut ax)?;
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
    let mut start = Start::Vector(pseudo_random(n, n as u64));
    let mut cycles = 0;

    loop {
        let free = n - locked.len();
        if free == 0 {
            break;
        }
        if cycles > cfg.max_restarts {
            return Err(NumericsError::DidNotConverge { iterations: cycles });
        }
        cycles += 1;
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

        // k-th largest locked θ before this cycle (the k-th smallest λ), and a
        // roundoff margin for ties with it.
        let kth_theta = if locked_theta.len() >= k {
            let mut sorted = locked_theta.clone();
            sorted.sort_by(|x, y| y.total_cmp(x));
            Some((sorted[k - 1], 64.0 * f64::EPSILON * sorted[0]))
        } else {
            None
        };

        // Lock the converged Ritz pairs contiguous from the top of the spectrum.
        let mut i = 0;
        let mut done = false;
        while i < cycle.theta.len() && cycle.theta[i] > 0.0 {
            let pair = evaluate(a, m, &metric, &cycle.vectors[i], cfg.tol)?;
            if !pair.converged {
                break;
            }
            // The complement holds nothing below the k-th locked eigenvalue.
            if let Some((kth, margin)) = kth_theta
                && i == 0
                && cycle.theta[0] <= kth + margin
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

        // Thick restart keeps the unconverged Ritz vectors `i..` and continues
        // the same Krylov space, so convergence carries over between cycles
        // without perturbing the unconverged pairs. Once `k` pairs are locked,
        // a lock is followed by a fresh restart instead (below): the cycle
        // that ends the solve must explore the whole complement, including
        // further copies of repeated eigenvalues that a single Krylov space
        // cannot contain.
        let next_steps = cfg.subspace_size.max(2 * k + 2).min(n - locked.len());
        let keep = (next_steps / 2).min(cycle.theta.len() - i);
        let thick = (i == 0 || locked.len() < k) && keep > 0 && keep + 1 < next_steps;
        start = match cycle.next {
            Some(next) if thick => Start::Thick {
                ritz: cycle.vectors[i..i + keep].to_vec(),
                theta: cycle.theta[i..i + keep].to_vec(),
                next,
            },
            // Fresh restart (after the k-th or a later lock, or on an
            // invariant subspace): the top unconverged Ritz vector plus a
            // full-weight pseudo-random vector, so further directions of
            // repeated eigenvalues enter the next Krylov space.
            _ => {
                let mut v = pseudo_random(n, seed.wrapping_add(0x5EED));
                let rnorm = norm(&v).max(f64::MIN_POSITIVE);
                v.iter_mut().for_each(|x| *x /= rnorm);
                if let Some(y) = cycle.vectors.get(i) {
                    let yn = norm(y).max(f64::MIN_POSITIVE);
                    for (vv, yv) in v.iter_mut().zip(y) {
                        *vv += yv / yn;
                    }
                }
                Start::Vector(v)
            }
        };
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
