//! Root-finding and nonlinear optimization: Brent's 1D root finder, Newton-Raphson, Levenberg-Marquardt.

use crate::NumericsError;
use crate::dense::{DMatrix, DVector};

/// Brent's method for a continuous function with a sign-changing bracket.
/// `tol` bounds the bracket width in x, with an allowance for roundoff.
/// Endpoint checks do not consume the budget of `max_iter` trial points.
pub fn brent_root<F>(
    mut f: F,
    mut a: f64,
    mut b: f64,
    tol: f64,
    max_iter: usize,
) -> Result<f64, NumericsError>
where
    F: FnMut(f64) -> f64,
{
    if !a.is_finite() || !b.is_finite() || !tol.is_finite() || tol <= 0.0 {
        return Err(NumericsError::InvalidInput(
            "brent_root requires finite bounds and tol > 0",
        ));
    }
    let mut fa = f(a);
    let mut fb = f(b);
    if !fa.is_finite() || !fb.is_finite() {
        return Err(NumericsError::InvalidInput(
            "brent_root endpoint evaluation is non-finite",
        ));
    }
    if fa == 0.0 {
        return Ok(a);
    }
    if fb == 0.0 {
        return Ok(b);
    }
    // A product of two tiny same-sign values can underflow to zero.
    if fa.is_sign_positive() == fb.is_sign_positive() {
        return Err(NumericsError::InvalidInput(
            "root bracket endpoints must have opposite signs",
        ));
    }
    let mut c = a;
    let mut fc = fa;
    let mut d = b - a;
    let mut e = d;

    for iteration in 0..=max_iter {
        // b and c bracket the root. a is the previous estimate and can be
        // arbitrarily close to b even when the bracket is still wide.
        if fb == 0.0 {
            return Ok(b);
        }
        if fc.abs() < fb.abs() {
            (a, b, c) = (b, c, b);
            (fa, fb, fc) = (fb, fc, fb);
        }
        let width = (c - b).abs();
        if width.is_finite() && width <= tol + 4.0 * f64::EPSILON * b.abs() {
            return Ok(b);
        }
        if iteration == max_iter {
            break;
        }
        let tol1 = 2.0 * f64::EPSILON * b.abs() + 0.5 * tol;
        let midpoint = b.midpoint(c);
        let xm = midpoint - b;

        if e.abs() >= tol1 && fa.abs() > fb.abs() {
            let s = fb / fa;
            let (p, q) = if a == c {
                (2.0 * xm * s, 1.0 - s)
            } else {
                let q1 = fa / fc;
                let r1 = fb / fc;
                let p = s * (2.0 * xm * q1 * (q1 - r1) - (b - a) * (r1 - 1.0));
                let q = (q1 - 1.0) * (r1 - 1.0) * (s - 1.0);
                (p, q)
            };
            let (p, q) = if p > 0.0 { (p, -q) } else { (-p, q) };
            let cond1 = 2.0 * p < 3.0 * xm * q - (tol1 * q).abs();
            let cond2 = 2.0 * p < (e * q).abs();
            if cond1 && cond2 {
                e = d;
                d = p / q;
            } else {
                d = xm;
                e = d;
            }
        } else {
            d = xm;
            e = d;
        }
        a = b;
        fa = fb;
        let trial = b + if d.abs() > tol1 { d } else { tol1.copysign(xm) };
        // Roundoff or overflow in interpolation must never escape the bracket.
        b = if trial > a.min(c) && trial < a.max(c) {
            trial
        } else {
            midpoint
        };
        fb = f(b);
        if !fb.is_finite() {
            return Err(NumericsError::InvalidInput(
                "brent_root function returned non-finite value",
            ));
        }
        if fb.is_sign_positive() == fc.is_sign_positive() {
            c = a;
            fc = fa;
            e = b - a;
            d = e;
        }
    }
    Err(NumericsError::DidNotConverge {
        iterations: max_iter,
    })
}

/// Multi-dimensional Newton-Raphson solver for `F(x) = 0` using finite-difference Jacobian.
/// Success requires an evaluated residual with Euclidean norm at most `tol`.
/// `max_iter` counts updates, including the last update whose residual is checked.
pub fn newton_raphson<F>(
    mut f: F,
    x0: &[f64],
    tol: f64,
    max_iter: usize,
) -> Result<Vec<f64>, NumericsError>
where
    F: FnMut(&[f64]) -> Vec<f64>,
{
    if !tol.is_finite() || tol <= 0.0 || x0.iter().any(|v| !v.is_finite()) {
        return Err(NumericsError::InvalidInput(
            "newton_raphson requires finite x0 and tol > 0",
        ));
    }
    let n = x0.len();
    let mut x = x0.to_vec();
    for iteration in 0..=max_iter {
        let fx = f(&x);
        if fx.len() != n {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{n}"),
                got: format!("{}", fx.len()),
            });
        }
        if fx.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::InvalidInput(
                "newton_raphson function returned non-finite values",
            ));
        }
        let norm = fx.iter().copied().fold(0.0_f64, f64::hypot);
        if norm <= tol {
            return Ok(x);
        }
        if iteration == max_iter {
            break;
        }
        let mut jac = DMatrix::zeros(n, n);
        for j in 0..n {
            let eps = 1e-7 * x[j].abs().max(1.0);
            let mut xp = x.clone();
            xp[j] += eps;
            if !xp[j].is_finite() {
                xp[j] = x[j] - eps;
            }
            let delta = xp[j] - x[j];
            let fp = f(&xp);
            if fp.len() != n || fp.iter().any(|v| !v.is_finite()) {
                return Err(NumericsError::InvalidInput(
                    "newton_raphson perturbed function returned non-finite values",
                ));
            }
            for i in 0..n {
                jac[(i, j)] = (fp[i] - fx[i]) / delta;
            }
        }
        let rhs = DVector::from_vec(fx.iter().map(|v| -v).collect());
        let step = jac.solve_lu(&rhs)?;
        let mut moved = false;
        for (xi, dx) in x.iter_mut().zip(step.data) {
            let next = *xi + dx;
            if !next.is_finite() {
                return Err(NumericsError::InvalidInput(
                    "newton_raphson update is non-finite",
                ));
            }
            moved |= next != *xi;
            *xi = next;
        }
        if !moved {
            return Err(NumericsError::DidNotConverge {
                iterations: iteration + 1,
            });
        }
    }
    Err(NumericsError::DidNotConverge {
        iterations: max_iter,
    })
}

/// Levenberg-Marquardt nonlinear least squares `min sum_i r_i(x)^2`.
pub fn levenberg_marquardt<F>(
    mut residual: F,
    x0: &[f64],
    tol: f64,
    max_iter: usize,
) -> Result<(Vec<f64>, usize), NumericsError>
where
    F: FnMut(&[f64]) -> Vec<f64>,
{
    if !tol.is_finite() || tol <= 0.0 || x0.iter().any(|v| !v.is_finite()) {
        return Err(NumericsError::InvalidInput("levenberg_marquardt requires finite x0 and tol > 0"));
    }
    let n = x0.len();
    let mut x = x0.to_vec();
    let mut lambda = 1e-3_f64;

    let mut r = residual(&x);
    let m = r.len();
    if m < n {
        return Err(NumericsError::InvalidInput("LM requires residuals >= parameters"));
    }
    if r.iter().any(|v| !v.is_finite()) {
        return Err(NumericsError::InvalidInput("LM initial residual contains non-finite values"));
    }
    let mut cost: f64 = 0.5 * r.iter().map(|v| v * v).sum::<f64>();
    if !cost.is_finite() {
        return Err(NumericsError::InvalidInput("LM initial cost is non-finite"));
    }

    for iter in 1..=max_iter {
        let mut jac = DMatrix::zeros(m, n);
        for j in 0..n {
            let eps = 1e-7 * x[j].abs().max(1.0);
            let mut xp = x.clone();
            xp[j] += eps;
            let rp = residual(&xp);
            if rp.len() != m || rp.iter().any(|v| !v.is_finite()) {
                return Err(NumericsError::InvalidInput("LM perturbed residual returned non-finite values"));
            }
            for i in 0..m {
                jac[(i, j)] = (rp[i] - r[i]) / eps;
            }
        }
        let jt = jac.transpose();
        let jtj = jt.matmul(&jac)?;
        let g = jt.mul_vec(&DVector::from_vec(r.clone()))?;
        if g.norm_l2() <= tol {
            return Ok((x, iter));
        }

        let mut a = jtj;
        for i in 0..n {
            a[(i, i)] += lambda * a[(i, i)].max(1.0);
        }
        let rhs = DVector::from_vec(g.data.iter().map(|v| -v).collect());
        if let Ok(step) = a.solve_lu(&rhs) {
            if step.norm_l2() <= tol {
                return Ok((x, iter));
            }
            let x_try: Vec<f64> = (0..n).map(|i| x[i] + step.data[i]).collect();
            let r_try = residual(&x_try);
            if r_try.len() != m || r_try.iter().any(|v| !v.is_finite()) {
                return Err(NumericsError::InvalidInput("LM trial residual returned non-finite values"));
            }
            let cost_try = 0.5 * r_try.iter().map(|v| v * v).sum::<f64>();
            if cost_try.is_finite() && cost_try < cost {
                x = x_try;
                r = r_try;
                let improvement = (cost - cost_try).abs();
                cost = cost_try;
                lambda = (lambda * 0.3).max(1e-12);
                if improvement <= tol * tol {
                    return Ok((x, iter));
                }
                continue;
            }
        }
        lambda *= 10.0;
        if lambda > 1e16 {
            break;
        }
    }

    Err(NumericsError::DidNotConverge {
        iterations: max_iter,
    })
}
