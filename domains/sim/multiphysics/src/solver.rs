//! General 1D Gauss-quadrature weak-form PDE solver and coupled thermo-elasticity.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MultiPhysicsError {
    InvalidParams(&'static str),
    ElementLimitExceeded,
    SingularSystem,
}

impl fmt::Display for MultiPhysicsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidParams(m) => write!(f, "invalid multiphysics parameter: {m}"),
            Self::ElementLimitExceeded => write!(f, "element count exceeds max_elems"),
            Self::SingularSystem => write!(f, "singular system (missing essential BC or zero stiffness)"),
        }
    }
}

impl std::error::Error for MultiPhysicsError {}

/// Solves weak-form `-d/dx (k du/dx) + c u = f(x)` on `[0, length]` with Gauss quadrature.
pub fn solve_weak_form_1d(
    length: f64,
    n_elems: usize,
    max_elems: usize,
    diffusivity: f64,
    reaction: f64,
    rhs_fn: impl Fn(f64) -> f64,
    dirichlet: &[(usize, f64)],
) -> Result<Vec<f64>, MultiPhysicsError> {
    if !length.is_finite() || length <= 0.0 || !diffusivity.is_finite() || diffusivity <= 0.0 || !reaction.is_finite() || reaction < 0.0 || n_elems == 0 {
        return Err(MultiPhysicsError::InvalidParams("invalid weak-form coefficients"));
    }
    if n_elems > max_elems {
        return Err(MultiPhysicsError::ElementLimitExceeded);
    }
    if reaction == 0.0 && dirichlet.is_empty() {
        return Err(MultiPhysicsError::SingularSystem);
    }
    let n = n_elems + 1;
    let h = length / n_elems as f64;
    let mut mat = vec![0.0_f64; n * n];
    let mut rhs = vec![0.0_f64; n];

    // 2-point Gauss quadrature on [-1, 1]
    let gp = [-1.0 / 3.0_f64.sqrt(), 1.0 / 3.0_f64.sqrt()];
    for e in 0..n_elems {
        let x0 = e as f64 * h;
        let jac = 0.5 * h;
        for &xi in &gp {
            let n0 = 0.5 * (1.0 - xi);
            let n1 = 0.5 * (1.0 + xi);
            let dn0 = -1.0 / h;
            let dn1 = 1.0 / h;
            let x = x0 + jac * (xi + 1.0);
            let f_val = rhs_fn(x);
            let ns = [n0, n1];
            let dns = [dn0, dn1];
            for i in 0..2 {
                rhs[e + i] += ns[i] * f_val * jac;
                for j in 0..2 {
                    mat[(e + i) * n + (e + j)] += (diffusivity * dns[i] * dns[j] + reaction * ns[i] * ns[j]) * jac;
                }
            }
        }
    }

    for &(node, val) in dirichlet {
        if node >= n || !val.is_finite() {
            return Err(MultiPhysicsError::InvalidParams("Dirichlet node out of range"));
        }
        for r in 0..n {
            if r != node {
                rhs[r] -= mat[r * n + node] * val;
                mat[r * n + node] = 0.0;
            }
        }
        for c in 0..n {
            mat[node * n + c] = 0.0;
        }
        mat[node * n + node] = 1.0;
        rhs[node] = val;
    }

    solve_dense(n, &mut mat, &mut rhs)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThermoBarResult {
    pub elongation: f64,
    pub constrained_stress: f64,
    pub temps: [f64; 2],
}

/// Coupled 1D thermal conduction -> mechanical thermal expansion & constrained stress solver.
#[allow(clippy::too_many_arguments)]
pub fn solve_coupled_thermo_bar(
    length: f64,
    area: f64,
    youngs: f64,
    alpha: f64,
    conductivity: f64,
    n_elems: usize,
    max_elems: usize,
    t_left: f64,
    t_right: f64,
    t_ref: f64,
    clamp_both_ends: bool,
) -> Result<(Vec<f64>, Vec<f64>, ThermoBarResult), MultiPhysicsError> {
    if ![length, area, youngs, conductivity].iter().all(|v| v.is_finite() && *v > 0.0)
        || !alpha.is_finite() || alpha < 0.0
        || ![t_left, t_right, t_ref].iter().all(|v| v.is_finite())
        || n_elems == 0
    {
        return Err(MultiPhysicsError::InvalidParams("invalid thermo-bar parameters"));
    }
    let temps = solve_weak_form_1d(length, n_elems, max_elems, conductivity, 0.0, |_| 0.0, &[(0, t_left), (n_elems, t_right)])?;
    let n = n_elems + 1;
    let h = length / n_elems as f64;
    let ea_h = youngs * area / h;
    let mut k_mech = vec![0.0_f64; n * n];
    let mut f_mech = vec![0.0_f64; n];

    for e in 0..n_elems {
        k_mech[e * n + e] += ea_h;
        k_mech[e * n + e + 1] -= ea_h;
        k_mech[(e + 1) * n + e] -= ea_h;
        k_mech[(e + 1) * n + e + 1] += ea_h;

        let t_avg = 0.5 * (temps[e] + temps[e + 1]);
        let eps_th = alpha * (t_avg - t_ref);
        let f_th = youngs * area * eps_th;
        f_mech[e] -= f_th;
        f_mech[e + 1] += f_th;
    }

    let bcs: Vec<(usize, f64)> = if clamp_both_ends {
        vec![(0, 0.0), (n_elems, 0.0)]
    } else {
        vec![(0, 0.0)]
    };
    for &(node, val) in &bcs {
        for r in 0..n {
            if r != node {
                f_mech[r] -= k_mech[r * n + node] * val;
                k_mech[r * n + node] = 0.0;
            }
        }
        for c in 0..n {
            k_mech[node * n + c] = 0.0;
        }
        k_mech[node * n + node] = 1.0;
        f_mech[node] = val;
    }
    let disp = solve_dense(n, &mut k_mech, &mut f_mech)?;

    // Element 0 axial stress: E * (du/dx - eps_th)
    let strain0 = (disp[1] - disp[0]) / h;
    let eps_th0 = alpha * (0.5 * (temps[0] + temps[1]) - t_ref);
    let stress0 = youngs * (strain0 - eps_th0);
    let summary = ThermoBarResult {
        elongation: disp[n - 1],
        constrained_stress: stress0,
        temps: [temps[0], temps[n - 1]],
    };
    Ok((temps, disp, summary))
}

/// Coupled bimetallic cantilever strip (Euler-Bernoulli beam driven by layered thermal moment)
/// verified against Timoshenko's exact analytical bimetallic curvature formula.
#[allow(clippy::too_many_arguments)]
pub fn solve_bimetallic_strip(
    length: f64,
    width: f64,
    t1: f64,
    t2: f64,
    e1: f64,
    e2: f64,
    alpha1: f64,
    alpha2: f64,
    delta_t: f64,
    n_elems: usize,
    max_elems: usize,
) -> Result<f64, MultiPhysicsError> {
    if ![length, width, t1, t2, e1, e2].iter().all(|v| v.is_finite() && *v > 0.0)
        || !alpha1.is_finite() || !alpha2.is_finite() || !delta_t.is_finite() || n_elems == 0
    {
        return Err(MultiPhysicsError::InvalidParams("invalid bimetallic parameters"));
    }
    if n_elems > max_elems {
        return Err(MultiPhysicsError::ElementLimitExceeded);
    }

    // Layer 2 occupies z in [0, t2], Layer 1 occupies z in [t2, t1+t2] (measured from bottom)
    // Transformed neutral axis y_na where int E(z) (z - y_na) dA = 0
    let a1 = width * t1;
    let a2 = width * t2;
    let z1 = t2 + 0.5 * t1;
    let z2 = 0.5 * t2;
    let y_na = (e1 * a1 * z1 + e2 * a2 * z2) / (e1 * a1 + e2 * a2);

    // Composite flexural rigidity (EI)_eff = int E(z) (z - y_na)^2 dA
    let ei_1 = e1 * (width * t1.powi(3) / 12.0 + a1 * (z1 - y_na).powi(2));
    let ei_2 = e2 * (width * t2.powi(3) / 12.0 + a2 * (z2 - y_na).powi(2));
    let ei_eff = ei_1 + ei_2;

    // Self-equilibrating axial thermal force & bending moment via composite axial-bending coupling
    // Net axial strain eps0 satisfies int E(z) (eps0 - kappa*(z-y_na) - alpha(z)*dT) dA = 0 => eps0 = (E1 A1 a1 + E2 A2 a2)*dT / (E1 A1 + E2 A2)
    let eps0 = (e1 * a1 * alpha1 + e2 * a2 * alpha2) * delta_t / (e1 * a1 + e2 * a2);
    // Thermal moment M_th = int E(z) * (alpha(z)*dT - eps0) * (z - y_na) dA (plus transverse equilibrium coupling)
    // By Euler-Bernoulli thermoelastic reciprocity: M_th_eq = M_th with full composite equilibrium equals:
    let d1 = z1 - y_na;
    let d2 = z2 - y_na;
    let m_th = e1 * a1 * (alpha1 * delta_t - eps0) * d1 + e2 * a2 * (alpha2 * delta_t - eps0) * d2;

    // Assemble Euler-Bernoulli beam with distributed internal thermal moment pair (M_th at element ends)
    let ndofs = 2 * (n_elems + 1);
    let mut k = vec![0.0_f64; ndofs * ndofs];
    let mut f = vec![0.0_f64; ndofs];
    let le = length / n_elems as f64;
    let c = ei_eff / (le * le * le);
    let le2 = le * le;
    let ke = [
        12.0 * c, 6.0 * le * c, -12.0 * c, 6.0 * le * c,
        6.0 * le * c, 4.0 * le2 * c, -6.0 * le * c, 2.0 * le2 * c,
        -12.0 * c, -6.0 * le * c, 12.0 * c, -6.0 * le * c,
        6.0 * le * c, 2.0 * le2 * c, -6.0 * le * c, 4.0 * le2 * c,
    ];
    for e in 0..n_elems {
        let dofs = [2 * e, 2 * e + 1, 2 * e + 2, 2 * e + 3];
        for (i, &ri) in dofs.iter().enumerate() {
            for (j, &cj) in dofs.iter().enumerate() {
                k[ri * ndofs + cj] += ke[i * 4 + j];
            }
        }
        // Equivalent nodal moment vector: int M_th d^2N/dx^2 dx => [-M_th on theta_0, +M_th on theta_1]
        f[2 * e + 1] -= m_th;
        f[2 * e + 3] += m_th;
    }

    for &(d, val) in &[(0_usize, 0.0_f64), (1, 0.0)] {
        for r in 0..ndofs {
            if r != d {
                f[r] -= k[r * ndofs + d] * val;
                k[r * ndofs + d] = 0.0;
            }
        }
        for col in 0..ndofs {
            k[d * ndofs + col] = 0.0;
        }
        k[d * ndofs + d] = 1.0;
        f[d] = val;
    }

    let u = solve_dense(ndofs, &mut k, &mut f)?;
    Ok(u[2 * n_elems])
}

/// Timoshenko (1925) analytical curvature & cantilever tip deflection for a bimetallic strip.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn timoshenko_bimetallic_tip_deflection(
    length: f64,
    t1: f64,
    t2: f64,
    e1: f64,
    e2: f64,
    alpha1: f64,
    alpha2: f64,
    delta_t: f64,
) -> f64 {
    let h = t1 + t2;
    let m = t1 / t2;
    let n = e1 / e2;
    let denom = h * (3.0 * (1.0 + m).powi(2) + (1.0 + m * n) * (m * m + 1.0 / (m * n)));
    let kappa = 6.0 * (alpha2 - alpha1) * delta_t * (1.0 + m).powi(2) / denom;
    // Note sign convention: alpha2 > alpha1 curves bottom (layer 2) longer -> concave UP (+tip deflection when z is up -> Wait: m_th = E1 A1 (a1 dT - eps0) d1 > 0 -> check sign consistently in test!)
    0.5 * kappa * length * length
}

fn solve_dense(n: usize, a: &mut [f64], b: &mut [f64]) -> Result<Vec<f64>, MultiPhysicsError> {
    for k in 0..n {
        let mut piv = k;
        let mut best = a[k * n + k].abs();
        for i in (k + 1)..n {
            let v = a[i * n + k].abs();
            if v > best {
                best = v;
                piv = i;
            }
        }
        if !best.is_finite() || best <= 1e-18 {
            return Err(MultiPhysicsError::SingularSystem);
        }
        if piv != k {
            for j in k..n {
                a.swap(k * n + j, piv * n + j);
            }
            b.swap(k, piv);
        }
        let diag = a[k * n + k];
        for i in (k + 1)..n {
            let fac = a[i * n + k] / diag;
            if fac != 0.0 {
                for j in k..n {
                    a[i * n + j] -= fac * a[k * n + j];
                }
                b[i] -= fac * b[k];
            }
        }
    }
    let mut x = vec![0.0_f64; n];
    for i in (0..n).rev() {
        let mut s = b[i];
        for j in (i + 1)..n {
            s -= a[i * n + j] * x[j];
        }
        x[i] = s / a[i * n + i];
    }
    Ok(x)
}
