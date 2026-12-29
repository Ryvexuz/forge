//! Meshless shape matching (Müller et al. 2005, "Meshless Deformations Based on
//! Shape Matching").
//!
//! A [`ShapeMatchBody`] stores a rest configuration and per-point masses. For a
//! deformed configuration it computes goal positions `g_i = T·(x⁰_i − c⁰) + c`,
//! where `T` is either the best-fit rotation (rigid mode) or a blend of that
//! rotation with the volume-normalised best-fit linear map (linear mode). The
//! explicit integrator [`ShapeMatchBody::step`] pulls points towards their goals.
//!
//! The module works on plain `[f64; 3]` values and row-major `[[f64; 3]; 3]`
//! matrices so it stays independent of the rest of the crate. Every entry point
//! validates its inputs and fails closed with a typed [`ShapeMatchError`].

use std::fmt;

/// A 3-vector.
pub type V3 = [f64; 3];
/// A row-major 3×3 matrix: `m[row][col]`.
pub type M3 = [[f64; 3]; 3];

/// Maximum number of scaled Newton iterations in [`polar_rotation`].
const POLAR_MAX_ITERS: usize = 64;
/// Convergence threshold on the Frobenius norm of the Newton update.
const POLAR_TOL: f64 = 1e-14;
/// Relative determinant threshold below which a matrix counts as singular.
const SINGULAR_REL_DET: f64 = 1e-12;
/// Update size below which Newton scaling is switched off (Higham's advice to
/// avoid disturbing the final quadratically convergent iterations).
const SCALING_CUTOFF: f64 = 1e-2;
/// Maximum number of cyclic Jacobi sweeps for the symmetric eigensolver.
const JACOBI_MAX_SWEEPS: usize = 64;

/// Errors raised by the shape-matching module.
#[derive(Debug, Clone, PartialEq)]
pub enum ShapeMatchError {
    /// No points were supplied.
    Empty,
    /// Two slices that must have equal length do not.
    LengthMismatch {
        /// Expected length.
        expected: usize,
        /// Length that was supplied.
        found: usize,
    },
    /// A coordinate, velocity, acceleration or matrix entry is NaN or infinite.
    NonFinite {
        /// Which input held the non-finite value.
        what: &'static str,
    },
    /// A mass is zero, negative or non-finite.
    InvalidMass {
        /// Index of the offending mass.
        index: usize,
    },
    /// A scalar parameter is outside its valid range.
    InvalidParameter {
        /// Parameter name.
        name: &'static str,
        /// Supplied value.
        value: f64,
    },
    /// The configuration is singular (collinear/coplanar points or a
    /// rank-deficient matrix) and no unique transform exists.
    Degenerate,
    /// The polar iteration did not converge within its iteration budget.
    NoConvergence,
}

impl fmt::Display for ShapeMatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "shape matching needs at least one point"),
            Self::LengthMismatch { expected, found } => {
                write!(f, "length mismatch: expected {expected}, found {found}")
            }
            Self::NonFinite { what } => write!(f, "non-finite value in {what}"),
            Self::InvalidMass { index } => {
                write!(f, "mass at index {index} must be finite and > 0")
            }
            Self::InvalidParameter { name, value } => {
                write!(f, "parameter {name} = {value} is out of range")
            }
            Self::Degenerate => write!(f, "degenerate configuration: transform is singular"),
            Self::NoConvergence => write!(f, "polar decomposition did not converge"),
        }
    }
}

impl std::error::Error for ShapeMatchError {}

/// Shape-matching transform model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Mode {
    /// Goals follow the best-fit rotation only.
    Rigid,
    /// Goals follow `β·A/∛det(A) + (1 − β)·R`, with `β ∈ [0, 1]`.
    Linear {
        /// Blend weight of the volume-normalised linear map.
        beta: f64,
    },
}

// ---------------------------------------------------------------------------
// Small matrix helpers
// ---------------------------------------------------------------------------

fn m_is_finite(a: &M3) -> bool {
    a.iter().flatten().all(|x| x.is_finite())
}

fn v_is_finite(v: &V3) -> bool {
    v.iter().all(|x| x.is_finite())
}

fn fro(a: &M3) -> f64 {
    a.iter().flatten().map(|x| x * x).sum::<f64>().sqrt()
}

fn det(a: &M3) -> f64 {
    a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1])
        - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
        + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0])
}

/// Cofactor matrix: `cof(A) = det(A)·A⁻ᵀ` for invertible `A`.
fn cofactor(a: &M3) -> M3 {
    [
        [
            a[1][1] * a[2][2] - a[1][2] * a[2][1],
            a[1][2] * a[2][0] - a[1][0] * a[2][2],
            a[1][0] * a[2][1] - a[1][1] * a[2][0],
        ],
        [
            a[0][2] * a[2][1] - a[0][1] * a[2][2],
            a[0][0] * a[2][2] - a[0][2] * a[2][0],
            a[0][1] * a[2][0] - a[0][0] * a[2][1],
        ],
        [
            a[0][1] * a[1][2] - a[0][2] * a[1][1],
            a[0][2] * a[1][0] - a[0][0] * a[1][2],
            a[0][0] * a[1][1] - a[0][1] * a[1][0],
        ],
    ]
}

fn scale(a: &M3, s: f64) -> M3 {
    let mut out = *a;
    for x in out.iter_mut().flatten() {
        *x *= s;
    }
    out
}

fn add_scaled(a: &M3, b: &M3, s: f64) -> M3 {
    let mut out = *a;
    for (r, row) in out.iter_mut().enumerate() {
        for (c, x) in row.iter_mut().enumerate() {
            *x += s * b[r][c];
        }
    }
    out
}

fn mul(a: &M3, b: &M3) -> M3 {
    let mut out = [[0.0; 3]; 3];
    for (r, row) in out.iter_mut().enumerate() {
        for (c, x) in row.iter_mut().enumerate() {
            *x = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

fn transpose(a: &M3) -> M3 {
    let mut out = [[0.0; 3]; 3];
    for (r, row) in a.iter().enumerate() {
        for (c, x) in row.iter().enumerate() {
            out[c][r] = *x;
        }
    }
    out
}

fn mul_v(a: &M3, v: &V3) -> V3 {
    [
        a[0][0] * v[0] + a[0][1] * v[1] + a[0][2] * v[2],
        a[1][0] * v[0] + a[1][1] * v[1] + a[1][2] * v[2],
        a[2][0] * v[0] + a[2][1] * v[1] + a[2][2] * v[2],
    ]
}

fn sub_v(a: &V3, b: &V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// Returns `true` when `a` is numerically singular relative to its own scale
/// (`|det A| < 1e-12·‖A‖³_F`), including the all-zero matrix.
fn is_singular(a: &M3) -> bool {
    normalized_with_det(a).is_none()
}

/// `a / ‖a‖_F` and `det(a / ‖a‖_F)`, or `None` when `a` is singular relative
/// to its own scale. Working on the unit-norm matrix keeps the determinant
/// from overflowing or underflowing for finite, well-conditioned inputs of any
/// magnitude.
fn normalized_with_det(a: &M3) -> Option<(M3, f64, f64)> {
    let n = fro(a);
    if n == 0.0 || !n.is_finite() {
        return None;
    }
    let unit = scale(a, 1.0 / n);
    let d = det(&unit);
    if !d.is_finite() || d.abs() < SINGULAR_REL_DET {
        return None;
    }
    Some((unit, n, d))
}

/// Inverse via the adjugate of the Frobenius-normalised matrix; `None` when
/// singular or when the inverse is not representable.
///
/// `A⁻¹ = adj(Â) / (det(Â)·‖A‖_F)` with `Â = A/‖A‖_F`, so neither `det A`
/// nor `adj A` is ever formed at the original scale.
fn inverse(a: &M3) -> Option<M3> {
    let (unit, n, d) = normalized_with_det(a)?;
    let inv = scale(&scale(&transpose(&cofactor(&unit)), 1.0 / d), 1.0 / n);
    m_is_finite(&inv).then_some(inv)
}

/// Unit eigenvector of the smallest eigenvalue of a symmetric matrix, using
/// cyclic Jacobi rotations. Ties resolve to the lowest index, so the result is
/// deterministic.
fn smallest_eigenvector(sym: &M3) -> V3 {
    let mut a = *sym;
    let mut v: M3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for _ in 0..JACOBI_MAX_SWEEPS {
        let off = a[0][1] * a[0][1] + a[0][2] * a[0][2] + a[1][2] * a[1][2];
        let diag = a[0][0] * a[0][0] + a[1][1] * a[1][1] + a[2][2] * a[2][2];
        if off <= 1e-32 * diag || off == 0.0 {
            break;
        }
        for (p, q) in [(0usize, 1usize), (0, 2), (1, 2)] {
            let apq = a[p][q];
            if apq == 0.0 {
                continue;
            }
            let theta = (a[q][q] - a[p][p]) / (2.0 * apq);
            let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
            let t = if theta == 0.0 { 1.0 } else { t };
            let c = 1.0 / (t * t + 1.0).sqrt();
            let s = t * c;
            // a ← Jᵀ a J with J the Givens rotation in the (p, q) plane.
            for row in a.iter_mut() {
                let akp = row[p];
                let akq = row[q];
                row[p] = c * akp - s * akq;
                row[q] = s * akp + c * akq;
            }
            let (row_p, row_q) = (a[p], a[q]);
            for k in 0..3 {
                a[p][k] = c * row_p[k] - s * row_q[k];
                a[q][k] = s * row_p[k] + c * row_q[k];
            }
            for row in v.iter_mut() {
                let vp = row[p];
                let vq = row[q];
                row[p] = c * vp - s * vq;
                row[q] = s * vp + c * vq;
            }
        }
    }
    let mut best = 0;
    for i in 1..3 {
        if a[i][i] < a[best][best] {
            best = i;
        }
    }
    let e = [v[0][best], v[1][best], v[2][best]];
    let n = (e[0] * e[0] + e[1] * e[1] + e[2] * e[2]).sqrt();
    [e[0] / n, e[1] / n, e[2] / n]
}

// ---------------------------------------------------------------------------
// Polar decomposition
// ---------------------------------------------------------------------------

/// Rotation factor of the polar decomposition `A = R·S`.
///
/// Uses Higham's scaled Newton iteration `X ← ½(γX + γ⁻¹X⁻ᵀ)` with Frobenius
/// scaling (at most 64 iterations, stopping when `‖ΔX‖_F < 1e-14`). If the
/// orthogonal factor is a reflection (`det < 0`), the column paired with the
/// smallest singular direction is negated so the result is a proper rotation.
///
/// # Errors
/// [`ShapeMatchError::NonFinite`] for NaN/Inf entries,
/// [`ShapeMatchError::Degenerate`] when `|det A| < 1e-12·‖A‖³_F`, and
/// [`ShapeMatchError::NoConvergence`] if the iteration budget is exhausted.
pub fn polar_rotation(a: &M3) -> Result<M3, ShapeMatchError> {
    if !m_is_finite(a) {
        return Err(ShapeMatchError::NonFinite { what: "matrix" });
    }
    if is_singular(a) {
        return Err(ShapeMatchError::Degenerate);
    }
    // The orthogonal polar factor is scale invariant; normalising keeps the
    // iteration well away from overflow and underflow.
    let mut x = scale(a, 1.0 / fro(a));
    let mut converged = false;
    let mut scaling = true;
    for _ in 0..POLAR_MAX_ITERS {
        let d = det(&x);
        if d == 0.0 || !d.is_finite() {
            return Err(ShapeMatchError::Degenerate);
        }
        let inv_t = scale(&cofactor(&x), 1.0 / d);
        let gamma = if scaling {
            (fro(&inv_t) / fro(&x)).sqrt()
        } else {
            1.0
        };
        let mut next = scale(&x, 0.5 * gamma);
        next = add_scaled(&next, &inv_t, 0.5 / gamma);
        if !m_is_finite(&next) {
            return Err(ShapeMatchError::Degenerate);
        }
        let delta = fro(&add_scaled(&next, &x, -1.0));
        x = next;
        if delta < POLAR_TOL {
            converged = true;
            break;
        }
        if delta < SCALING_CUTOFF {
            scaling = false;
        }
    }
    if !converged {
        return Err(ShapeMatchError::NoConvergence);
    }
    if det(&x) < 0.0 {
        // A = U·H with H = Uᵀ·A symmetric positive definite. Negating the
        // singular direction of the smallest singular value: R = U(I − 2vvᵀ).
        // H is only used for its eigenvectors, which are scale invariant;
        // the unit-norm input keeps the Jacobi sums away from overflow.
        let h = mul(&transpose(&x), &scale(a, 1.0 / fro(a)));
        let h = [
            [
                h[0][0],
                0.5 * (h[0][1] + h[1][0]),
                0.5 * (h[0][2] + h[2][0]),
            ],
            [
                0.5 * (h[0][1] + h[1][0]),
                h[1][1],
                0.5 * (h[1][2] + h[2][1]),
            ],
            [
                0.5 * (h[0][2] + h[2][0]),
                0.5 * (h[1][2] + h[2][1]),
                h[2][2],
            ],
        ];
        let v = smallest_eigenvector(&h);
        let mut reflect: M3 = [[0.0; 3]; 3];
        for (r, row) in reflect.iter_mut().enumerate() {
            for (c, e) in row.iter_mut().enumerate() {
                let id = if r == c { 1.0 } else { 0.0 };
                *e = id - 2.0 * v[r] * v[c];
            }
        }
        x = mul(&x, &reflect);
    }
    Ok(x)
}

/// Best-fit rotation for `Apq`, tolerating a rank-2 `Apq` (three or more
/// coplanar, non-collinear points). For rank 2 the missing direction is
/// supplied by the cofactor matrix, which is the rank-1 product of the two
/// null singular vectors with the orientation that keeps `det R = +1`.
fn best_fit_rotation(apq: &M3) -> Result<M3, ShapeMatchError> {
    if !is_singular(apq) {
        return polar_rotation(apq);
    }
    let n = fro(apq);
    if n == 0.0 || !n.is_finite() {
        return Err(ShapeMatchError::Degenerate);
    }
    let unit = scale(apq, 1.0 / n);
    let cof = cofactor(&unit);
    // ‖cof‖_F of a unit-norm rank-1 matrix is zero; rank 2 gives σ1σ2 > 0.
    if fro(&cof) < SINGULAR_REL_DET.sqrt() {
        return Err(ShapeMatchError::Degenerate);
    }
    polar_rotation(&add_scaled(&unit, &cof, 1.0))
}

// ---------------------------------------------------------------------------
// Validation helpers
// ---------------------------------------------------------------------------

fn validate_masses(masses: &[f64]) -> Result<(), ShapeMatchError> {
    for (index, m) in masses.iter().enumerate() {
        if !m.is_finite() || *m <= 0.0 {
            return Err(ShapeMatchError::InvalidMass { index });
        }
    }
    Ok(())
}

fn validate_points(pts: &[V3], what: &'static str) -> Result<(), ShapeMatchError> {
    if pts.iter().all(v_is_finite) {
        Ok(())
    } else {
        Err(ShapeMatchError::NonFinite { what })
    }
}

fn check_len(expected: usize, found: usize) -> Result<(), ShapeMatchError> {
    if expected == found {
        Ok(())
    } else {
        Err(ShapeMatchError::LengthMismatch { expected, found })
    }
}

fn com_unchecked(pts: &[V3], masses: &[f64]) -> V3 {
    let mut total = 0.0;
    let mut acc = [0.0; 3];
    for (p, m) in pts.iter().zip(masses) {
        total += m;
        for k in 0..3 {
            acc[k] += m * p[k];
        }
    }
    [acc[0] / total, acc[1] / total, acc[2] / total]
}

/// Mass-weighted centre of mass `Σ mᵢxᵢ / Σ mᵢ`.
///
/// # Errors
/// [`ShapeMatchError::Empty`], [`ShapeMatchError::LengthMismatch`],
/// [`ShapeMatchError::InvalidMass`] or [`ShapeMatchError::NonFinite`].
pub fn center_of_mass(pts: &[V3], masses: &[f64]) -> Result<V3, ShapeMatchError> {
    if pts.is_empty() {
        return Err(ShapeMatchError::Empty);
    }
    check_len(pts.len(), masses.len())?;
    validate_masses(masses)?;
    validate_points(pts, "points")?;
    let c = com_unchecked(pts, masses);
    if v_is_finite(&c) {
        Ok(c)
    } else {
        Err(ShapeMatchError::NonFinite {
            what: "center of mass",
        })
    }
}

// ---------------------------------------------------------------------------
// Shape-matching body
// ---------------------------------------------------------------------------

/// A meshless shape-matching body: rest positions, masses and the precomputed
/// rest-shape moment matrix inverse `Aqq⁻¹` (absent for coplanar rest shapes).
#[derive(Debug, Clone, PartialEq)]
pub struct ShapeMatchBody {
    rest: Vec<V3>,
    masses: Vec<f64>,
    rest_com: V3,
    rest_q: Vec<V3>,
    inv_total_mass: f64,
    max_q: f64,
    aqq_inv: Option<M3>,
}

impl ShapeMatchBody {
    /// Builds a body from rest positions and per-point masses.
    ///
    /// # Errors
    /// [`ShapeMatchError::Empty`], [`ShapeMatchError::LengthMismatch`],
    /// [`ShapeMatchError::InvalidMass`] or [`ShapeMatchError::NonFinite`].
    pub fn new(rest: Vec<V3>, masses: Vec<f64>) -> Result<Self, ShapeMatchError> {
        let rest_com = center_of_mass(&rest, &masses)?;
        let total_mass: f64 = masses.iter().sum();
        let inv_total_mass = 1.0 / total_mass;
        let mut rest_q = Vec::with_capacity(rest.len());
        let mut max_q = 0.0_f64;
        let mut aqq = [[0.0; 3]; 3];
        for (x0, &m) in rest.iter().zip(&masses) {
            let q = sub_v(x0, &rest_com);
            rest_q.push(q);
            max_q = max_q.max(q[0].abs()).max(q[1].abs()).max(q[2].abs());
            let mq0 = m * q[0];
            let mq1 = m * q[1];
            let mq2 = m * q[2];
            aqq[0][0] += mq0 * q[0];
            aqq[0][1] += mq0 * q[1];
            aqq[0][2] += mq0 * q[2];
            aqq[1][0] += mq1 * q[0];
            aqq[1][1] += mq1 * q[1];
            aqq[1][2] += mq1 * q[2];
            aqq[2][0] += mq2 * q[0];
            aqq[2][1] += mq2 * q[1];
            aqq[2][2] += mq2 * q[2];
        }
        if !m_is_finite(&aqq) {
            return Err(ShapeMatchError::NonFinite {
                what: "rest moment matrix",
            });
        }
        Ok(Self {
            rest,
            masses,
            rest_com,
            rest_q,
            inv_total_mass,
            max_q,
            aqq_inv: inverse(&aqq),
        })
    }

    /// Rest positions.
    pub fn rest(&self) -> &[V3] {
        &self.rest
    }

    /// Per-point masses.
    pub fn masses(&self) -> &[f64] {
        &self.masses
    }

    /// Rest-shape centre of mass `c⁰`.
    pub fn rest_com(&self) -> V3 {
        self.rest_com
    }

    /// Number of points.
    pub fn len(&self) -> usize {
        self.rest.len()
    }

    /// Always `false`: construction rejects empty bodies.
    pub fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    fn compute_transform(
        &self,
        current: &[V3],
        mode: Mode,
    ) -> Result<(V3, M3, f64), ShapeMatchError> {
        check_len(self.rest.len(), current.len())?;
        if let Mode::Linear { beta } = mode
            && !(0.0..=1.0).contains(&beta)
        {
            return Err(ShapeMatchError::InvalidParameter {
                name: "beta",
                value: beta,
            });
        }
        // Single pass: validate finiteness, compute centre of mass, and track max |x|.
        let mut acc = [0.0_f64; 3];
        let mut max_x = 0.0_f64;
        for (p, &m) in current.iter().zip(&self.masses) {
            let (px, py, pz) = (p[0], p[1], p[2]);
            if !(px.is_finite() & py.is_finite() & pz.is_finite()) {
                return Err(ShapeMatchError::NonFinite {
                    what: "current positions",
                });
            }
            max_x = max_x.max(px.abs()).max(py.abs()).max(pz.abs());
            acc[0] += m * px;
            acc[1] += m * py;
            acc[2] += m * pz;
        }
        let inv_m = self.inv_total_mass;
        let c = [acc[0] * inv_m, acc[1] * inv_m, acc[2] * inv_m];
        let mut apq = [[0.0; 3]; 3];
        for ((x, q), &m) in current.iter().zip(&self.rest_q).zip(&self.masses) {
            let mp0 = m * (x[0] - c[0]);
            let mp1 = m * (x[1] - c[1]);
            let mp2 = m * (x[2] - c[2]);
            let (q0, q1, q2) = (q[0], q[1], q[2]);
            apq[0][0] += mp0 * q0;
            apq[0][1] += mp0 * q1;
            apq[0][2] += mp0 * q2;
            apq[1][0] += mp1 * q0;
            apq[1][1] += mp1 * q1;
            apq[1][2] += mp1 * q2;
            apq[2][0] += mp2 * q0;
            apq[2][1] += mp2 * q1;
            apq[2][2] += mp2 * q2;
        }
        if !m_is_finite(&apq) || !v_is_finite(&c) {
            return Err(ShapeMatchError::NonFinite {
                what: "current moment matrix",
            });
        }
        let t = match mode {
            Mode::Rigid => best_fit_rotation(&apq)?,
            Mode::Linear { beta } => {
                let aqq_inv = self.aqq_inv.ok_or(ShapeMatchError::Degenerate)?;
                let a = mul(&apq, &aqq_inv);
                // A/∛det(A) is scale invariant, so evaluate it on the unit-norm
                // matrix: det(A) itself can overflow or underflow.
                let (unit, _, d) = normalized_with_det(&a).ok_or(ShapeMatchError::Degenerate)?;
                let linear = scale(&unit, 1.0 / d.cbrt());
                let rot = best_fit_rotation(&apq)?;
                add_scaled(&scale(&rot, 1.0 - beta), &linear, beta)
            }
        };
        Ok((c, t, max_x))
    }

    /// Goal positions `gᵢ = T·(x⁰ᵢ − c⁰) + c` for the current configuration.
    ///
    /// # Errors
    /// [`ShapeMatchError::LengthMismatch`], [`ShapeMatchError::NonFinite`],
    /// [`ShapeMatchError::InvalidParameter`] (β outside `[0, 1]`) and
    /// [`ShapeMatchError::Degenerate`] (rigid mode on collinear points, linear
    /// mode on coplanar points or a singular best-fit linear map).
    pub fn goals(&self, current: &[V3], mode: Mode) -> Result<Vec<V3>, ShapeMatchError> {
        let (c, t, _) = self.compute_transform(current, mode)?;
        let mut goals = Vec::with_capacity(self.rest_q.len());
        for q in &self.rest_q {
            let g = [
                t[0][0] * q[0] + t[0][1] * q[1] + t[0][2] * q[2] + c[0],
                t[1][0] * q[0] + t[1][1] * q[1] + t[1][2] * q[2] + c[1],
                t[2][0] * q[0] + t[2][1] * q[1] + t[2][2] * q[2] + c[2],
            ];
            if !v_is_finite(&g) {
                return Err(ShapeMatchError::NonFinite { what: "goals" });
            }
            goals.push(g);
        }
        Ok(goals)
    }

    /// One explicit Müller 2005 step: `v += α(g − x)/dt + dt·a_ext`, then
    /// `x += dt·v`. On error `x` and `v` are left untouched.
    ///
    /// # Errors
    /// [`ShapeMatchError::InvalidParameter`] for `dt ≤ 0` or non-finite, `α`
    /// outside `(0, 1]`; [`ShapeMatchError::NonFinite`] for non-finite
    /// velocities or acceleration; plus every error of [`Self::goals`].
    pub fn step(
        &self,
        x: &mut [V3],
        v: &mut [V3],
        dt: f64,
        alpha: f64,
        external_accel: V3,
        mode: Mode,
    ) -> Result<(), ShapeMatchError> {
        if !(dt.is_finite() && dt > 0.0) {
            return Err(ShapeMatchError::InvalidParameter {
                name: "dt",
                value: dt,
            });
        }
        if !(alpha > 0.0 && alpha <= 1.0) {
            return Err(ShapeMatchError::InvalidParameter {
                name: "alpha",
                value: alpha,
            });
        }
        if !v_is_finite(&external_accel) {
            return Err(ShapeMatchError::NonFinite {
                what: "external acceleration",
            });
        }
        check_len(self.rest.len(), x.len())?;
        check_len(self.rest.len(), v.len())?;
        let mut max_v = 0.0_f64;
        for vi in v.iter() {
            if !(vi[0].is_finite() & vi[1].is_finite() & vi[2].is_finite()) {
                return Err(ShapeMatchError::NonFinite { what: "velocities" });
            }
            max_v = max_v.max(vi[0].abs()).max(vi[1].abs()).max(vi[2].abs());
        }
        let (c, t, max_x) = self.compute_transform(x, mode)?;

        let dt_a = [
            dt * external_accel[0],
            dt * external_accel[1],
            dt * external_accel[2],
        ];
        let t_max = t.iter().flatten().fold(0.0_f64, |acc, &e| acc.max(e.abs()));
        let c_max = c[0].abs().max(c[1].abs()).max(c[2].abs());
        let a_max = dt_a[0].abs().max(dt_a[1].abs()).max(dt_a[2].abs());
        let g_bound = 3.0 * t_max * self.max_q + c_max;
        let alpha_over_dt = alpha / dt;
        let nv_bound = max_v + alpha_over_dt * (g_bound + max_x) + a_max;
        let nx_bound = max_x + dt * nv_bound;

        // Fast zero-allocation in-place pass when overflow to non-finite is provably impossible.
        if g_bound < 1e100 && nv_bound < 1e100 && nx_bound < 1e100 {
            let (t00, t01, t02) = (t[0][0], t[0][1], t[0][2]);
            let (t10, t11, t12) = (t[1][0], t[1][1], t[1][2]);
            let (t20, t21, t22) = (t[2][0], t[2][1], t[2][2]);
            let (cx, cy, cz) = (c[0], c[1], c[2]);
            for ((xi, vi), q) in x.iter_mut().zip(v.iter_mut()).zip(&self.rest_q) {
                let g0 = t00 * q[0] + t01 * q[1] + t02 * q[2] + cx;
                let g1 = t10 * q[0] + t11 * q[1] + t12 * q[2] + cy;
                let g2 = t20 * q[0] + t21 * q[1] + t22 * q[2] + cz;
                let nv0 = vi[0] + alpha * (g0 - xi[0]) / dt + dt_a[0];
                let nv1 = vi[1] + alpha * (g1 - xi[1]) / dt + dt_a[1];
                let nv2 = vi[2] + alpha * (g2 - xi[2]) / dt + dt_a[2];
                vi[0] = nv0;
                vi[1] = nv1;
                vi[2] = nv2;
                xi[0] += dt * nv0;
                xi[1] += dt * nv1;
                xi[2] += dt * nv2;
            }
            return Ok(());
        }

        // Fallback staging path for extreme magnitudes so x and v remain untouched on overflow.
        let mut new_x = Vec::with_capacity(x.len());
        let mut new_v = Vec::with_capacity(v.len());
        for ((xi, vi), q) in x.iter().zip(v.iter()).zip(&self.rest_q) {
            let g = mul_v(&t, q);
            let gi = [g[0] + c[0], g[1] + c[1], g[2] + c[2]];
            if !v_is_finite(&gi) {
                return Err(ShapeMatchError::NonFinite { what: "goals" });
            }
            let mut nv = *vi;
            let mut nx = *xi;
            for k in 0..3 {
                nv[k] += alpha * (gi[k] - xi[k]) / dt + dt_a[k];
                nx[k] += dt * nv[k];
            }
            if !v_is_finite(&nv) || !v_is_finite(&nx) {
                return Err(ShapeMatchError::NonFinite {
                    what: "integrated state",
                });
            }
            new_x.push(nx);
            new_v.push(nv);
        }
        x.copy_from_slice(&new_x);
        v.copy_from_slice(&new_v);
        Ok(())
    }
}
