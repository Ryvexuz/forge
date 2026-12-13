//! Explicit (RK4, adaptive Dormand-Prince RK45) and implicit (Backward Euler) ODE solvers.

use crate::dense::{DMatrix, DVector};
use crate::NumericsError;

#[derive(Debug, Clone)]
pub struct OdeSolution {
    pub t: Vec<f64>,
    pub y: Vec<Vec<f64>>,
}

/// Fixed-step 4th-order Runge-Kutta integration on `[t0, t1]`.
pub fn rk4<F>(
    mut rhs: F,
    t0: f64,
    t1: f64,
    y0: &[f64],
    steps: usize,
) -> Result<OdeSolution, NumericsError>
where
    F: FnMut(f64, &[f64]) -> Vec<f64>,
{
    if steps == 0 || !t0.is_finite() || !t1.is_finite() || t1 <= t0 {
        return Err(NumericsError::InvalidInput("rk4 requires steps > 0 and finite t1 > t0"));
    }
    if y0.iter().any(|v| !v.is_finite()) {
        return Err(NumericsError::InvalidInput("rk4 initial state contains non-finite values"));
    }
    let n = y0.len();
    let h = (t1 - t0) / (steps as f64);
    let mut t = t0;
    let mut y = y0.to_vec();
    let mut ts = Vec::with_capacity(steps + 1);
    let mut ys = Vec::with_capacity(steps + 1);
    ts.push(t);
    ys.push(y.clone());

    let mut tmp = vec![0.0; n];
    let check_rhs = |k: &[f64]| -> Result<(), NumericsError> {
        if k.len() != n {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{n}"),
                got: format!("{}", k.len()),
            });
        }
        if k.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::InvalidInput("rk4 rhs returned non-finite derivative"));
        }
        Ok(())
    };
    for step in 0..steps {
        let k1 = rhs(t, &y);
        check_rhs(&k1)?;
        for i in 0..n {
            tmp[i] = y[i] + 0.5 * h * k1[i];
        }
        let k2 = rhs(t + 0.5 * h, &tmp);
        check_rhs(&k2)?;
        for i in 0..n {
            tmp[i] = y[i] + 0.5 * h * k2[i];
        }
        let k3 = rhs(t + 0.5 * h, &tmp);
        check_rhs(&k3)?;
        for i in 0..n {
            tmp[i] = y[i] + h * k3[i];
        }
        let k4 = rhs(t + h, &tmp);
        check_rhs(&k4)?;
        for i in 0..n {
            y[i] += (h / 6.0) * (k1[i] + 2.0 * k2[i] + 2.0 * k3[i] + k4[i]);
            if !y[i].is_finite() {
                return Err(NumericsError::InvalidInput("rk4 step produced non-finite state"));
            }
        }
        t = if step + 1 == steps { t1 } else { t0 + ((step + 1) as f64) * h };
        ts.push(t);
        ys.push(y.clone());
    }
    Ok(OdeSolution { t: ts, y: ys })
}

// Keep the original evaluation order for ordinary inputs. Individual tableau
// products can overflow even when h times their sum is small. Every row has
// absolute coefficient sum below 32, so divide by this exact power of two
// before combining derivatives and restore the scale after adding the state.
fn rk45_stage<const N: usize>(
    y: f64,
    h: f64,
    terms: [(f64, f64); N],
) -> Result<f64, NumericsError> {
    let sum = terms.iter().fold(0.0, |s, &(a, k)| s + a * k);
    let trial = y + h * sum;
    if trial.is_finite() {
        return Ok(trial);
    }
    let reduced = terms.iter().fold(0.0, |s, &(a, k)| s + (a / 32.0) * k);
    let trial = (y / 32.0 + h * reduced) * 32.0;
    if !trial.is_finite() {
        return Err(NumericsError::InvalidInput("rk45 step produced non-finite state"));
    }
    Ok(trial)
}

/// Adaptive Dormand-Prince RK45 solver on `[t0, t1]`.
/// `max_steps` limits trial steps, including rejected trials. An accepted
/// step reaching `t1` completes the integration even on the final attempt.
pub fn rk45<F>(
    mut rhs: F,
    t0: f64,
    t1: f64,
    y0: &[f64],
    rtol: f64,
    atol: f64,
    max_steps: usize,
) -> Result<OdeSolution, NumericsError>
where
    F: FnMut(f64, &[f64]) -> Vec<f64>,
{
    if !t0.is_finite()
        || !t1.is_finite()
        || t1 <= t0
        || !rtol.is_finite()
        || rtol <= 0.0
        || !atol.is_finite()
        || atol <= 0.0
    {
        return Err(NumericsError::InvalidInput("invalid interval or tolerances"));
    }
    if y0.iter().any(|v| !v.is_finite()) {
        return Err(NumericsError::InvalidInput("rk45 initial state contains non-finite values"));
    }
    let n = y0.len();
    let mut t = t0;
    let mut y = y0.to_vec();
    let mut h = ((t1 - t0) * 0.01).min(0.05).max(t0.next_up() - t0);
    let mut ts = vec![t];
    let mut ys = vec![y.clone()];

    // Dormand-Prince Butcher tableau coefficients.
    let c2 = 1.0 / 5.0;
    let c3 = 3.0 / 10.0;
    let c4 = 4.0 / 5.0;
    let c5 = 8.0 / 9.0;

    let a21 = 1.0 / 5.0;
    let a31 = 3.0 / 40.0;
    let a32 = 9.0 / 40.0;
    let a41 = 44.0 / 45.0;
    let a42 = -56.0 / 15.0;
    let a43 = 32.0 / 9.0;
    let a51 = 19372.0 / 6561.0;
    let a52 = -25360.0 / 2187.0;
    let a53 = 64448.0 / 6561.0;
    let a54 = -212.0 / 729.0;
    let a61 = 9017.0 / 3168.0;
    let a62 = -355.0 / 33.0;
    let a63 = 46732.0 / 5247.0;
    let a64 = 49.0 / 176.0;
    let a65 = -5103.0 / 18656.0;

    let b1 = 35.0 / 384.0;
    let b3 = 500.0 / 1113.0;
    let b4 = 125.0 / 192.0;
    let b5 = -2187.0 / 6784.0;
    let b6 = 11.0 / 84.0;

    let e1 = 71.0 / 57600.0;
    let e3 = -71.0 / 16695.0;
    let e4 = 71.0 / 1920.0;
    let e5 = -17253.0 / 339200.0;
    let e6 = 22.0 / 525.0;
    let e7 = -1.0 / 40.0;

    let check_rhs = |k: &[f64]| -> Result<(), NumericsError> {
        if k.len() != n {
            return Err(NumericsError::DimensionMismatch {
                expected: format!("{n}"),
                got: format!("{}", k.len()),
            });
        }
        if k.iter().any(|v| !v.is_finite()) {
            return Err(NumericsError::InvalidInput("rk45 rhs returned non-finite derivative"));
        }
        Ok(())
    };
    let mut k1 = rhs(t, &y);
    check_rhs(&k1)?;
    for attempt in 0..max_steps {
        // Integrate the time increment we can actually represent. A retry
        // smaller than the clock resolution must not advance y at fixed t.
        let next_t = (t + h).min(t1);
        if next_t <= t {
            return Err(NumericsError::DidNotConverge { iterations: attempt });
        }
        h = next_t - t;
        let mut stage = vec![0.0; n];
        for i in 0..n {
            stage[i] = y[i] + h * a21 * k1[i];
            if !stage[i].is_finite() {
                stage[i] = rk45_stage(y[i], h, [(a21, k1[i])])?;
            }
        }
        let k2 = rhs(t + c2 * h, &stage);
        check_rhs(&k2)?;
        for i in 0..n {
            stage[i] = rk45_stage(y[i], h, [(a31, k1[i]), (a32, k2[i])])?;
        }
        let k3 = rhs(t + c3 * h, &stage);
        check_rhs(&k3)?;
        for i in 0..n {
            stage[i] = rk45_stage(y[i], h, [(a41, k1[i]), (a42, k2[i]), (a43, k3[i])])?;
        }
        let k4 = rhs(t + c4 * h, &stage);
        check_rhs(&k4)?;
        for i in 0..n {
            stage[i] = rk45_stage(y[i], h, [
                (a51, k1[i]), (a52, k2[i]), (a53, k3[i]), (a54, k4[i]),
            ])?;
        }
        let k5 = rhs(t + c5 * h, &stage);
        check_rhs(&k5)?;
        for i in 0..n {
            stage[i] = rk45_stage(y[i], h, [
                (a61, k1[i]), (a62, k2[i]), (a63, k3[i]), (a64, k4[i]), (a65, k5[i]),
            ])?;
        }
        let k6 = rhs(next_t, &stage);
        check_rhs(&k6)?;

        let mut y_next = vec![0.0; n];
        for i in 0..n {
            y_next[i] = rk45_stage(y[i], h, [
                (b1, k1[i]), (b3, k3[i]), (b4, k4[i]), (b5, k5[i]), (b6, k6[i]),
            ])?;
        }
        let k7 = rhs(next_t, &y_next);
        check_rhs(&k7)?;

        let mut err_norm = 0.0_f64;
        for i in 0..n {
            let err_i = h * (e1 * k1[i] + e3 * k3[i] + e4 * k4[i] + e5 * k5[i] + e6 * k6[i] + e7 * k7[i]);
            let scale = atol + rtol * y[i].abs().max(y_next[i].abs());
            err_norm += (err_i / scale) * (err_i / scale);
        }
        err_norm = (err_norm / (n.max(1) as f64)).sqrt();
        if !err_norm.is_finite() {
            return Err(NumericsError::InvalidInput("rk45 error norm became non-finite"));
        }

        if err_norm <= 1.0 {
            t = next_t;
            y = y_next;
            k1 = k7;
            ts.push(t);
            ys.push(y.clone());
            if t == t1 {
                return Ok(OdeSolution { t: ts, y: ys });
            }
        }
        let factor = if err_norm == 0.0 {
            5.0
        } else {
            (0.9 * err_norm.powf(-0.2)).clamp(0.2, 5.0)
        };
        h *= factor;
    }

    Err(NumericsError::DidNotConverge {
        iterations: max_steps,
    })
}

/// Implicit Backward Euler solver using Newton-Raphson + finite-difference Jacobian (good for stiff ODEs).
pub fn backward_euler<F>(
    mut rhs: F,
    t0: f64,
    t1: f64,
    y0: &[f64],
    steps: usize,
) -> Result<OdeSolution, NumericsError>
where
    F: FnMut(f64, &[f64]) -> Vec<f64>,
{
    if steps == 0 || !t0.is_finite() || !t1.is_finite() || t1 <= t0 {
        return Err(NumericsError::InvalidInput("backward_euler requires steps > 0 and finite t1 > t0"));
    }
    if y0.iter().any(|v| !v.is_finite()) {
        return Err(NumericsError::InvalidInput("backward_euler initial state contains non-finite values"));
    }
    let n = y0.len();
    let h = (t1 - t0) / (steps as f64);
    let mut t = t0;
    let mut y = y0.to_vec();
    let mut ts = Vec::with_capacity(steps + 1);
    let mut ys = Vec::with_capacity(steps + 1);
    ts.push(t);
    ys.push(y.clone());

    for step in 0..steps {
        let t_next = if step + 1 == steps { t1 } else { t0 + ((step + 1) as f64) * h };
        let mut y_next = y.clone();
        let mut converged = false;
        for _iter in 0..30 {
            let f_val = rhs(t_next, &y_next);
            if f_val.len() != n || f_val.iter().any(|v| !v.is_finite()) {
                return Err(NumericsError::InvalidInput("backward_euler rhs returned invalid or non-finite values"));
            }
            let mut g = vec![0.0; n];
            let mut norm_g = 0.0;
            for i in 0..n {
                g[i] = y_next[i] - y[i] - h * f_val[i];
                norm_g += g[i] * g[i];
            }
            let norm_g_l2 = norm_g.sqrt();
            if !norm_g_l2.is_finite() {
                return Err(NumericsError::InvalidInput("backward_euler residual became non-finite"));
            }
            if norm_g_l2 <= 1e-12 {
                converged = true;
                break;
            }
            let mut jac = DMatrix::identity(n);
            for j in 0..n {
                let eps = 1e-7 * y_next[j].abs().max(1.0);
                let mut y_pert = y_next.clone();
                y_pert[j] += eps;
                let f_pert = rhs(t_next, &y_pert);
                if f_pert.len() != n || f_pert.iter().any(|v| !v.is_finite()) {
                    return Err(NumericsError::InvalidInput("backward_euler perturbed rhs returned non-finite values"));
                }
                for i in 0..n {
                    jac[(i, j)] -= h * (f_pert[i] - f_val[i]) / eps;
                }
            }
            let neg_g = DVector::from_vec(g.iter().map(|v| -v).collect());
            let delta = jac.solve_lu(&neg_g)?;
            for i in 0..n {
                y_next[i] += delta.data[i];
            }
            if delta.norm_l2() <= 1e-12 {
                converged = true;
                break;
            }
        }
        if !converged {
            return Err(NumericsError::DidNotConverge { iterations: 30 });
        }
        t = t_next;
        y = y_next;
        ts.push(t);
        ys.push(y.clone());
    }
    Ok(OdeSolution { t: ts, y: ys })
}
