//! Consistent-mass inverse power iteration modal frequency solver for Euler-Bernoulli beams.

use crate::solver::SolverError;
use numerics::dense::{DMatrix, DVector};

/// Returns fundamental natural circular frequency `omega_1` (rad/s) for a clamped-free beam.
pub fn cantilever_fundamental_omega1(
    length: f64,
    e_modulus: f64,
    inertia_z: f64,
    mass_per_length: f64,
    n_elems: usize,
) -> Result<f64, SolverError> {
    if !length.is_finite() || length <= 0.0
        || !e_modulus.is_finite() || e_modulus <= 0.0
        || !inertia_z.is_finite() || inertia_z <= 0.0
        || !mass_per_length.is_finite() || mass_per_length <= 0.0
        || n_elems < 2
    {
        return Err(SolverError::InvalidInput("invalid modal parameters"));
    }
    let total_dofs = 2 * (n_elems + 1);
    let free = total_dofs - 2; // DOFs 0, 1 clamped at root
    let mut k_free = vec![0.0_f64; free * free];
    let mut m_free = vec![0.0_f64; free * free];

    let le = length / n_elems as f64;
    let le2 = le * le;
    let c = e_modulus * inertia_z / (le * le2);
    let ke = [
        12.0 * c, 6.0 * le * c, -12.0 * c, 6.0 * le * c,
        6.0 * le * c, 4.0 * le2 * c, -6.0 * le * c, 2.0 * le2 * c,
        -12.0 * c, -6.0 * le * c, 12.0 * c, -6.0 * le * c,
        6.0 * le * c, 2.0 * le2 * c, -6.0 * le * c, 4.0 * le2 * c,
    ];
    let mc = mass_per_length * le / 420.0;
    let me = [
        156.0 * mc, 22.0 * le * mc, 54.0 * mc, -13.0 * le * mc,
        22.0 * le * mc, 4.0 * le2 * mc, 13.0 * le * mc, -3.0 * le2 * mc,
        54.0 * mc, 13.0 * le * mc, 156.0 * mc, -22.0 * le * mc,
        -13.0 * le * mc, -3.0 * le2 * mc, -22.0 * le * mc, 4.0 * le2 * mc,
    ];

    for e in 0..n_elems {
        let dofs = [2 * e, 2 * e + 1, 2 * e + 2, 2 * e + 3];
        for (i, &ri) in dofs.iter().enumerate() {
            if ri < 2 { continue; }
            for (j, &cj) in dofs.iter().enumerate() {
                if cj < 2 { continue; }
                let idx = (ri - 2) * free + (cj - 2);
                k_free[idx] += ke[i * 4 + j];
                m_free[idx] += me[i * 4 + j];
            }
        }
    }

    // Inverse iteration on K * x_next = M * x, factoring K once via faer LU.
    let k_mat = DMatrix::from_row_major(free, free, k_free.clone())
        .map_err(|_| SolverError::DimensionMismatch)?;
    let k_lu = k_mat.lu_faer().map_err(|_| SolverError::SingularSystem)?;
    let mut x = vec![1.0_f64; free];
    let mut omega1_sq = 0.0_f64;
    for _ in 0..32 {
        let mut mx = vec![0.0_f64; free];
        for r in 0..free {
            let mut s = 0.0;
            for c_i in 0..free {
                s += m_free[r * free + c_i] * x[c_i];
            }
            mx[r] = s;
        }
        let y = k_lu
            .solve(&DVector::from_vec(mx))
            .map_err(|_| SolverError::SingularSystem)?
            .data;
        let mut norm_sq = 0.0;
        for v in &y {
            norm_sq += v * v;
        }
        let norm = norm_sq.sqrt();
        if !norm.is_finite() || norm <= 1e-18 {
            return Err(SolverError::SingularSystem);
        }
        for i in 0..free {
            x[i] = y[i] / norm;
        }
        // Rayleigh quotient x^T K x / x^T M x
        let mut num = 0.0;
        let mut den = 0.0;
        for r in 0..free {
            let (mut kr, mut mr) = (0.0, 0.0);
            for c_i in 0..free {
                kr += k_free[r * free + c_i] * x[c_i];
                mr += m_free[r * free + c_i] * x[c_i];
            }
            num += x[r] * kr;
            den += x[r] * mr;
        }
        if !num.is_finite() || !den.is_finite() || den <= 0.0 {
            return Err(SolverError::SingularSystem);
        }
        omega1_sq = num / den;
    }

    if !omega1_sq.is_finite() || omega1_sq < 0.0 {
        return Err(SolverError::SingularSystem);
    }
    Ok(omega1_sq.sqrt())
}
