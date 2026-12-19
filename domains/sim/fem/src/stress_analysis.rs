//! Principal stresses, stress invariants, failure criteria, and safety-factor reporting.
//!
//! All tensor inputs use the crate's Voigt stress ordering `[xx, yy, zz, xy, yz, zx]`
//! (matching [`crate::elasticity::TetElasticSolution::element_stress_pa`] and
//! [`crate::elasticity::von_mises`]), corresponding to the symmetric Cauchy stress tensor:
//!
//! ```text
//! [ xx  xy  zx ]
//! [ xy  yy  yz ]
//! [ zx  yz  zz ]
//! ```

use crate::elasticity::von_mises;
use std::fmt;

/// Errors returned by stress-analysis and safety-factor routines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StressAnalysisError {
    /// A stress tensor or scalar stress value is non-finite (or negative for scalar von Mises).
    NonFiniteStress,
    /// Yield strength is non-finite or not strictly positive (`<= 0.0`).
    InvalidYieldStrength,
    /// A stress field slice is empty.
    EmptyField,
}

impl fmt::Display for StressAnalysisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFiniteStress => write!(f, "non-finite or invalid stress value"),
            Self::InvalidYieldStrength => {
                write!(f, "yield strength must be finite and strictly positive")
            }
            Self::EmptyField => write!(f, "stress field must not be empty"),
        }
    }
}

impl std::error::Error for StressAnalysisError {}

/// Failure criterion used to reduce a stress state to an equivalent scalar stress.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureCriterion {
    /// Von Mises (distortional energy) equivalent stress via [`crate::elasticity::von_mises`].
    VonMises,
    /// Tresca (maximum shear) equivalent stress `s1 - s3`.
    Tresca,
    /// Maximum absolute principal stress `max(|s1|, |s3|)` (Rankine-style magnitude).
    MaxPrincipal,
}

/// Ordered principal stresses and orthonormal right-handed principal directions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrincipalStresses {
    /// Largest principal stress (`s1 >= s2 >= s3`), Pa.
    pub s1: f64,
    /// Intermediate principal stress (`s1 >= s2 >= s3`), Pa.
    pub s2: f64,
    /// Smallest principal stress (`s1 >= s2 >= s3`), Pa.
    pub s3: f64,
    /// Unit eigenvectors indexed by principal stress: `directions[0]` corresponds to `s1`,
    /// `directions[1]` to `s2`, and `directions[2]` to `s3`.
    ///
    /// The vectors are orthonormal and right-handed: `det([d0, d1, d2]) = +1`, i.e.,
    /// `dot(cross(directions[0], directions[1]), directions[2]) = +1`.
    pub directions: [[f64; 3]; 3],
}

/// Summary of safety factors across a stress field for a given yield strength and criterion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SafetyFactorReport {
    /// Failure criterion used to compute equivalent stresses.
    pub criterion: FailureCriterion,
    /// Yield strength threshold used for evaluation, Pa.
    pub yield_strength_pa: f64,
    /// Maximum equivalent stress across the field, Pa.
    pub peak_equivalent_stress_pa: f64,
    /// First index in the input slice achieving `peak_equivalent_stress_pa` (`0` for all-zero).
    pub peak_index: usize,
    /// `yield_strength_pa / peak_equivalent_stress_pa`, or `f64::INFINITY` when peak stress is `0.0`.
    pub min_safety_factor: f64,
    /// Number of entries with equivalent stress `>= yield_strength_pa`.
    pub yielding_count: usize,
}

#[inline]
fn check_finite_voigt(voigt: &[f64; 6]) -> Result<(), StressAnalysisError> {
    if voigt.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(StressAnalysisError::NonFiniteStress)
    }
}

#[inline]
fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn normalize(v: [f64; 3]) -> [f64; 3] {
    let norm = v[0].hypot(v[1]).hypot(v[2]);
    if norm > 0.0 && norm.is_finite() {
        [v[0] / norm, v[1] / norm, v[2] / norm]
    } else {
        v
    }
}

/// Computes ordered principal stresses (`s1 >= s2 >= s3`) and right-handed orthonormal
/// principal directions for a Voigt stress `[xx, yy, zz, xy, yz, zx]` using a cyclic
/// 3x3 symmetric Jacobi eigensolver.
///
/// `directions[i]` is the unit eigenvector corresponding to the `i`-th principal stress
/// (`directions[0]` for `s1`, `directions[1]` for `s2`, `directions[2]` for `s3`),
/// oriented so that `det([d0, d1, d2]) = +1`.
///
/// Returns [`StressAnalysisError::NonFiniteStress`] if any input component is non-finite
/// or if rescaling the converged eigenvalues overflows.
pub fn principal_stresses(voigt: &[f64; 6]) -> Result<PrincipalStresses, StressAnalysisError> {
    check_finite_voigt(voigt)?;

    let max_abs = voigt.iter().fold(0.0_f64, |acc, &v| acc.max(v.abs()));
    if max_abs == 0.0 {
        return Ok(PrincipalStresses {
            s1: 0.0,
            s2: 0.0,
            s3: 0.0,
            directions: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        });
    }

    // Scale into [-1, 1] to avoid overflow/underflow for extreme magnitudes (including subnormals).
    let [xx, yy, zz, xy, yz, zx] = voigt.map(|v| v / max_abs);
    let mut a = [[xx, xy, zx], [xy, yy, yz], [zx, yz, zz]];
    // Columns of `v` hold eigenvectors: v[row][col].
    let mut v = [[1.0_f64, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

    const PAIRS: [(usize, usize); 3] = [(0, 1), (0, 2), (1, 2)];
    const MAX_SWEEPS: usize = 64;
    const OFF_DIAG_TOL: f64 = 1e-15;

    for _ in 0..MAX_SWEEPS {
        let max_off = a[0][1].abs().max(a[0][2].abs()).max(a[1][2].abs());
        if max_off <= OFF_DIAG_TOL {
            break;
        }
        let mut rotated = false;
        for &(p, q) in &PAIRS {
            let apq = a[p][q];
            if apq == 0.0 {
                continue;
            }
            let diag_sum = a[p][p].abs() + a[q][q].abs();
            if apq.abs() <= f64::EPSILON * 0.25 * diag_sum {
                continue;
            }

            let diff = a[q][q] - a[p][p];
            let t = if apq.abs() * 1e16 < diff.abs() {
                apq / diff
            } else {
                let tau = diff / (2.0 * apq);
                let denom = tau.abs() + tau.hypot(1.0);
                if tau >= 0.0 { 1.0 / denom } else { -1.0 / denom }
            };
            if t == 0.0 || !t.is_finite() {
                continue;
            }

            let c = 1.0 / t.hypot(1.0);
            let s = t * c;
            rotated = true;

            let app = a[p][p];
            let aqq = a[q][q];
            a[p][p] = app - t * apq;
            a[q][q] = aqq + t * apq;
            a[p][q] = 0.0;
            a[q][p] = 0.0;

            let r = 3 - p - q;
            let arp = a[r][p];
            let arq = a[r][q];
            let new_rp = c * arp - s * arq;
            let new_rq = s * arp + c * arq;
            a[r][p] = new_rp;
            a[p][r] = new_rp;
            a[r][q] = new_rq;
            a[q][r] = new_rq;

            for row in &mut v {
                let vrp = row[p];
                let vrq = row[q];
                row[p] = c * vrp - s * vrq;
                row[q] = s * vrp + c * vrq;
            }
        }
        if !rotated {
            break;
        }
    }

    let mut pairs = [
        (a[0][0] * max_abs, normalize([v[0][0], v[1][0], v[2][0]])),
        (a[1][1] * max_abs, normalize([v[0][1], v[1][1], v[2][1]])),
        (a[2][2] * max_abs, normalize([v[0][2], v[1][2], v[2][2]])),
    ];

    if pairs.iter().any(|(val, _)| !val.is_finite()) {
        return Err(StressAnalysisError::NonFiniteStress);
    }

    // Deterministic descending sort: s1 >= s2 >= s3.
    pairs.sort_by(|x, y| y.0.total_cmp(&x.0));

    let d0 = pairs[0].1;
    let d1 = pairs[1].1;
    let mut d2 = pairs[2].1;
    if dot(cross(d0, d1), d2) < 0.0 {
        d2 = [-d2[0], -d2[1], -d2[2]];
    }

    Ok(PrincipalStresses {
        s1: pairs[0].0,
        s2: pairs[1].0,
        s3: pairs[2].0,
        directions: [d0, d1, d2],
    })
}

/// Computes the hydrostatic (mean normal) stress `(xx + yy + zz) / 3.0`.
///
/// Checks that all 6 Voigt components are finite.
pub fn hydrostatic_stress(voigt: &[f64; 6]) -> Result<f64, StressAnalysisError> {
    check_finite_voigt(voigt)?;
    let sum = voigt[0] + voigt[1] + voigt[2];
    let h = if sum.is_finite() {
        sum / 3.0
    } else {
        voigt[0] / 3.0 + voigt[1] / 3.0 + voigt[2] / 3.0
    };
    if !h.is_finite() {
        return Err(StressAnalysisError::NonFiniteStress);
    }
    Ok(h)
}

/// Computes the Tresca equivalent stress `s1 - s3`.
pub fn tresca_stress(voigt: &[f64; 6]) -> Result<f64, StressAnalysisError> {
    let p = principal_stresses(voigt)?;
    let tresca = p.s1 - p.s3;
    if !tresca.is_finite() {
        return Err(StressAnalysisError::NonFiniteStress);
    }
    Ok(tresca)
}

/// Computes stress triaxiality `hydrostatic / von_mises`, reusing [`crate::elasticity::von_mises`].
///
/// Returns `Ok(None)` when `von_mises(voigt) == 0.0` (e.g., pure hydrostatic or zero stress).
pub fn stress_triaxiality(voigt: &[f64; 6]) -> Result<Option<f64>, StressAnalysisError> {
    check_finite_voigt(voigt)?;
    let vm = von_mises(voigt);
    if !vm.is_finite() {
        return Err(StressAnalysisError::NonFiniteStress);
    }
    if vm == 0.0 {
        return Ok(None);
    }
    let hydro = hydrostatic_stress(voigt)?;
    let ratio = hydro / vm;
    if !ratio.is_finite() {
        return Err(StressAnalysisError::NonFiniteStress);
    }
    Ok(Some(ratio))
}

/// Computes the equivalent stress for a Voigt stress `[xx, yy, zz, xy, yz, zx]` under `criterion`:
///
/// - [`FailureCriterion::VonMises`]: delegates to [`crate::elasticity::von_mises`].
/// - [`FailureCriterion::Tresca`]: `s1 - s3` via [`tresca_stress`].
/// - [`FailureCriterion::MaxPrincipal`]: maximum absolute principal stress `s1.abs().max(s3.abs())`
///   (Rankine-style magnitude, not signed `s1`).
pub fn equivalent_stress(
    voigt: &[f64; 6],
    criterion: FailureCriterion,
) -> Result<f64, StressAnalysisError> {
    check_finite_voigt(voigt)?;
    match criterion {
        FailureCriterion::VonMises => {
            let vm = von_mises(voigt);
            if !vm.is_finite() {
                return Err(StressAnalysisError::NonFiniteStress);
            }
            Ok(vm)
        }
        FailureCriterion::Tresca => tresca_stress(voigt),
        FailureCriterion::MaxPrincipal => {
            let p = principal_stresses(voigt)?;
            Ok(p.s1.abs().max(p.s3.abs()))
        }
    }
}

/// Evaluates safety factors over a slice of Voigt stresses `[xx, yy, zz, xy, yz, zx]`.
///
/// Error precedence:
/// 1. Empty slice -> [`StressAnalysisError::EmptyField`].
/// 2. Non-finite or `<= 0.0` `yield_pa` -> [`StressAnalysisError::InvalidYieldStrength`].
/// 3. Non-finite stress (or overflowing equivalent stress) -> [`StressAnalysisError::NonFiniteStress`].
///
/// `yielding_count` counts entries where `equivalent_stress >= yield_pa` (inclusive boundary).
/// `peak_index` is the first index achieving the maximum equivalent stress (`0` for an all-zero field).
/// `min_safety_factor` is `f64::INFINITY` when `peak_equivalent_stress_pa == 0.0`.
pub fn evaluate_field_safety(
    stresses: &[[f64; 6]],
    yield_pa: f64,
    criterion: FailureCriterion,
) -> Result<SafetyFactorReport, StressAnalysisError> {
    if stresses.is_empty() {
        return Err(StressAnalysisError::EmptyField);
    }
    if !yield_pa.is_finite() || yield_pa <= 0.0 {
        return Err(StressAnalysisError::InvalidYieldStrength);
    }

    let mut peak_equivalent_stress_pa = 0.0_f64;
    let mut peak_index = 0_usize;
    let mut yielding_count = 0_usize;

    for (idx, voigt) in stresses.iter().enumerate() {
        let eq = equivalent_stress(voigt, criterion)?;
        if eq >= yield_pa {
            yielding_count += 1;
        }
        if eq > peak_equivalent_stress_pa {
            peak_equivalent_stress_pa = eq;
            peak_index = idx;
        }
    }

    let min_safety_factor = if peak_equivalent_stress_pa == 0.0 {
        f64::INFINITY
    } else {
        yield_pa / peak_equivalent_stress_pa
    };

    Ok(SafetyFactorReport {
        criterion,
        yield_strength_pa: yield_pa,
        peak_equivalent_stress_pa,
        peak_index,
        min_safety_factor,
        yielding_count,
    })
}

/// Evaluates safety factors over a slice of precomputed non-negative scalar von Mises stresses
/// (for example, [`crate::quadratic::Tet10Solution::vertex_peaks_pa`]).
///
/// Always reports [`FailureCriterion::VonMises`].
///
/// Error precedence:
/// 1. Empty slice -> [`StressAnalysisError::EmptyField`].
/// 2. Non-finite or `<= 0.0` `yield_pa` -> [`StressAnalysisError::InvalidYieldStrength`].
/// 3. Negative (`< 0.0`) or non-finite entry -> [`StressAnalysisError::NonFiniteStress`].
///
/// `yielding_count` counts entries where `stress >= yield_pa` (inclusive boundary).
/// `peak_index` is the first index achieving the maximum stress (`0` for an all-zero field).
/// `min_safety_factor` is `f64::INFINITY` when `peak_equivalent_stress_pa == 0.0`.
pub fn evaluate_von_mises_scalar_safety(
    von_mises_pa: &[f64],
    yield_pa: f64,
) -> Result<SafetyFactorReport, StressAnalysisError> {
    if von_mises_pa.is_empty() {
        return Err(StressAnalysisError::EmptyField);
    }
    if !yield_pa.is_finite() || yield_pa <= 0.0 {
        return Err(StressAnalysisError::InvalidYieldStrength);
    }

    let mut peak_equivalent_stress_pa = 0.0_f64;
    let mut peak_index = 0_usize;
    let mut yielding_count = 0_usize;

    for (idx, &eq) in von_mises_pa.iter().enumerate() {
        if !eq.is_finite() || eq < 0.0 {
            return Err(StressAnalysisError::NonFiniteStress);
        }
        if eq >= yield_pa {
            yielding_count += 1;
        }
        if eq > peak_equivalent_stress_pa {
            peak_equivalent_stress_pa = eq;
            peak_index = idx;
        }
    }

    let min_safety_factor = if peak_equivalent_stress_pa == 0.0 {
        f64::INFINITY
    } else {
        yield_pa / peak_equivalent_stress_pa
    };

    Ok(SafetyFactorReport {
        criterion: FailureCriterion::VonMises,
        yield_strength_pa: yield_pa,
        peak_equivalent_stress_pa,
        peak_index,
        min_safety_factor,
        yielding_count,
    })
}
