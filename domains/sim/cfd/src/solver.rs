//! Staggered 2D MAC grid Navier-Stokes projection solver + k-epsilon turbulence.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CfdError {
    InvalidGrid,
    InvalidPhysics(&'static str),
    UnstableCfl,
}

impl fmt::Display for CfdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidGrid => write!(f, "grid size must be in [4, max_grid]"),
            Self::InvalidPhysics(m) => write!(f, "invalid CFD parameter: {m}"),
            Self::UnstableCfl => write!(f, "time step violates CFL/viscous stability bound"),
        }
    }
}

impl std::error::Error for CfdError {}

/// Staggered 2D MAC grid on `[0, lx] x [0, ly]`.
/// `u` lives on vertical cell faces `(nx + 1) x ny`.
/// `v` lives on horizontal cell faces `nx x (ny + 1)`.
/// `p` lives at cell centers `nx x ny`.
#[derive(Debug, Clone)]
pub struct MacCavity {
    pub nx: usize,
    pub ny: usize,
    pub lx: f64,
    pub ly: f64,
    pub dx: f64,
    pub dy: f64,
    pub re: f64,
    pub u_lid: f64,
    pub u: Vec<f64>,
    pub v: Vec<f64>,
    pub p: Vec<f64>,
}

impl MacCavity {
    pub fn new(nx: usize, ny: usize, lx: f64, ly: f64, re: f64, u_lid: f64, max_grid: usize) -> Result<Self, CfdError> {
        if nx < 4 || ny < 4 || nx > max_grid || ny > max_grid {
            return Err(CfdError::InvalidGrid);
        }
        if !lx.is_finite() || lx <= 0.0 || !ly.is_finite() || ly <= 0.0
            || !re.is_finite() || re <= 0.0 || !u_lid.is_finite() || u_lid <= 0.0
        {
            return Err(CfdError::InvalidPhysics("Re, domain, and u_lid must be positive finite"));
        }
        Ok(Self {
            nx,
            ny,
            lx,
            ly,
            dx: lx / nx as f64,
            dy: ly / ny as f64,
            re,
            u_lid,
            u: vec![0.0; (nx + 1) * ny],
            v: vec![0.0; nx * (ny + 1)],
            p: vec![0.0; nx * ny],
        })
    }

    #[inline]
    fn u_at(&self, i: isize, j: isize) -> f64 {
        if i <= 0 || i >= self.nx as isize {
            return 0.0;
        }
        let ii = i as usize;
        if j < 0 {
            return -self.u[ii];
        }
        if j >= self.ny as isize {
            return 2.0 * self.u_lid - self.u[(self.ny - 1) * (self.nx + 1) + ii];
        }
        self.u[(j as usize) * (self.nx + 1) + ii]
    }

    #[inline]
    fn v_at(&self, i: isize, j: isize) -> f64 {
        if j <= 0 || j >= self.ny as isize {
            return 0.0;
        }
        let jj = j as usize;
        if i < 0 {
            return -self.v[jj * self.nx];
        }
        if i >= self.nx as isize {
            return -self.v[jj * self.nx + (self.nx - 1)];
        }
        self.v[jj * self.nx + (i as usize)]
    }

    pub fn step(&mut self, dt: f64, sor_iters: usize, sor_omega: f64) -> Result<f64, CfdError> {
        let nu = 1.0 / self.re;
        let h_min = self.dx.min(self.dy);
        if !dt.is_finite() || dt <= 0.0 || dt * self.u_lid / h_min > 0.8 || dt * nu / (h_min * h_min) > 0.45 {
            return Err(CfdError::UnstableCfl);
        }

        let mut u_star = self.u.clone();
        let mut v_star = self.v.clone();
        let inv_dx = 1.0 / self.dx;
        let inv_dy = 1.0 / self.dy;
        let inv_dx2 = inv_dx * inv_dx;
        let inv_dy2 = inv_dy * inv_dy;

        // 1. Intermediate u* (interior vertical faces i in 1..nx, j in 0..ny)
        for j in 0..self.ny {
            let jj = j as isize;
            for i in 1..self.nx {
                let ii = i as isize;
                let uc = self.u_at(ii, jj);
                let uw = self.u_at(ii - 1, jj);
                let ue = self.u_at(ii + 1, jj);
                let us = self.u_at(ii, jj - 1);
                let un = self.u_at(ii, jj + 1);
                let vc = 0.25 * (self.v_at(ii - 1, jj) + self.v_at(ii, jj) + self.v_at(ii - 1, jj + 1) + self.v_at(ii, jj + 1));

                let du2_dx = 0.25 * inv_dx * ((uc + ue).powi(2) - (uw + uc).powi(2))
                    + 0.20 * 0.25 * inv_dx * ((uc + ue).abs() * (uc - ue) - (uw + uc).abs() * (uw - uc));
                let vn_uv = 0.5 * (self.v_at(ii - 1, jj + 1) + self.v_at(ii, jj + 1));
                let vs_uv = 0.5 * (self.v_at(ii - 1, jj) + self.v_at(ii, jj));
                let duv_dy = 0.25 * inv_dy * ((vc + vn_uv) * (uc + un) - (vs_uv + vc) * (us + uc))
                    + 0.20 * 0.25 * inv_dy * ((vc + vn_uv).abs() * (uc - un) - (vs_uv + vc).abs() * (us - uc));

                let lap = (ue - 2.0 * uc + uw) * inv_dx2 + (un - 2.0 * uc + us) * inv_dy2;
                u_star[j * (self.nx + 1) + i] = uc + dt * (nu * lap - du2_dx - duv_dy);
            }
        }

        // 2. Intermediate v* (interior horizontal faces i in 0..nx, j in 1..ny)
        for j in 1..self.ny {
            let jj = j as isize;
            for i in 0..self.nx {
                let ii = i as isize;
                let vc = self.v_at(ii, jj);
                let vw = self.v_at(ii - 1, jj);
                let ve = self.v_at(ii + 1, jj);
                let vs = self.v_at(ii, jj - 1);
                let vn = self.v_at(ii, jj + 1);
                let uc = 0.25 * (self.u_at(ii, jj - 1) + self.u_at(ii + 1, jj - 1) + self.u_at(ii, jj) + self.u_at(ii + 1, jj));

                let dv2_dy = 0.25 * inv_dy * ((vc + vn).powi(2) - (vs + vc).powi(2))
                    + 0.20 * 0.25 * inv_dy * ((vc + vn).abs() * (vc - vn) - (vs + vc).abs() * (vs - vc));
                let ue_uv = 0.5 * (self.u_at(ii + 1, jj - 1) + self.u_at(ii + 1, jj));
                let uw_uv = 0.5 * (self.u_at(ii, jj - 1) + self.u_at(ii, jj));
                let duv_dx = 0.25 * inv_dx * ((uc + ue_uv) * (vc + ve) - (uw_uv + uc) * (vw + vc))
                    + 0.20 * 0.25 * inv_dx * ((uc + ue_uv).abs() * (vc - ve) - (uw_uv + uc).abs() * (vw - vc));

                let lap = (ve - 2.0 * vc + vw) * inv_dx2 + (vn - 2.0 * vc + vs) * inv_dy2;
                v_star[j * self.nx + i] = vc + dt * (nu * lap - duv_dx - dv2_dy);
            }
        }

        // 3. Pressure Poisson SOR solve with Neumann boundary conditions
        let mut rhs = vec![0.0_f64; self.nx * self.ny];
        let inv_dt = 1.0 / dt;
        for j in 0..self.ny {
            for i in 0..self.nx {
                let div = (u_star[j * (self.nx + 1) + i + 1] - u_star[j * (self.nx + 1) + i]) * inv_dx
                    + (v_star[(j + 1) * self.nx + i] - v_star[j * self.nx + i]) * inv_dy;
                rhs[j * self.nx + i] = -div * inv_dt;
            }
        }

        for _ in 0..sor_iters {
            for j in 0..self.ny {
                for i in 0..self.nx {
                    let mut sum_nb = 0.0;
                    let mut coeff = 0.0;
                    if i > 0 { sum_nb += self.p[j * self.nx + i - 1] * inv_dx2; coeff += inv_dx2; }
                    if i + 1 < self.nx { sum_nb += self.p[j * self.nx + i + 1] * inv_dx2; coeff += inv_dx2; }
                    if j > 0 { sum_nb += self.p[(j - 1) * self.nx + i] * inv_dy2; coeff += inv_dy2; }
                    if j + 1 < self.ny { sum_nb += self.p[(j + 1) * self.nx + i] * inv_dy2; coeff += inv_dy2; }
                    let p_gs = (sum_nb + rhs[j * self.nx + i]) / coeff;
                    let idx = j * self.nx + i;
                    self.p[idx] = self.p[idx] + sor_omega * (p_gs - self.p[idx]);
                }
            }
        }
        // Gauge pin to avoid mean pressure drift
        let p0 = self.p[0];
        for pv in &mut self.p {
            *pv -= p0;
        }

        // 4. Velocity projection
        for j in 0..self.ny {
            for i in 1..self.nx {
                let dp_dx = (self.p[j * self.nx + i] - self.p[j * self.nx + i - 1]) * inv_dx;
                self.u[j * (self.nx + 1) + i] = u_star[j * (self.nx + 1) + i] - dt * dp_dx;
            }
        }
        for j in 1..self.ny {
            for i in 0..self.nx {
                let dp_dy = (self.p[j * self.nx + i] - self.p[(j - 1) * self.nx + i]) * inv_dy;
                self.v[j * self.nx + i] = v_star[j * self.nx + i] - dt * dp_dy;
            }
        }

        // Measure max cell divergence
        let mut max_div = 0.0_f64;
        for j in 0..self.ny {
            for i in 0..self.nx {
                let div = (self.u[j * (self.nx + 1) + i + 1] - self.u[j * (self.nx + 1) + i]) * inv_dx
                    + (self.v[(j + 1) * self.nx + i] - self.v[j * self.nx + i]) * inv_dy;
                max_div = max_div.max(div.abs());
            }
        }
        Ok(max_div)
    }

    /// Interpolates horizontal velocity `u(0.5, y)` along the vertical centerline.
    #[must_use]
    pub fn sample_u_vertical_centerline(&self, y: f64) -> f64 {
        let i_mid = self.nx / 2;
        if y <= 0.0 {
            return 0.0;
        }
        if y >= self.ly {
            return self.u_lid;
        }
        // u cell centers in y are `(j + 0.5) * dy`
        let f = y / self.dy - 0.5;
        let j0 = f.floor() as isize;
        let a = f - j0 as f64;
        let u0 = self.u_at(i_mid as isize, j0);
        let u1 = self.u_at(i_mid as isize, j0 + 1);
        u0 * (1.0 - a) + u1 * a
    }

    /// Interpolates vertical velocity `v(x, 0.5)` along the horizontal centerline.
    #[must_use]
    pub fn sample_v_horizontal_centerline(&self, x: f64) -> f64 {
        let j_mid = self.ny / 2;
        if x <= 0.0 || x >= self.lx {
            return 0.0;
        }
        let f = x / self.dx - 0.5;
        let i0 = f.floor() as isize;
        let a = f - i0 as f64;
        let v0 = self.v_at(i0, j_mid as isize);
        let v1 = self.v_at(i0 + 1, j_mid as isize);
        v0 * (1.0 - a) + v1 * a
    }
}

/// 1D steady/transient Plane Poiseuille channel flow on nodes `y_j = j * dy` (`j in 0..=ny`, `u[0]=u[ny]=0`).
pub fn solve_poiseuille_channel(
    ny: usize,
    height: f64,
    mu: f64,
    neg_dp_dx: f64,
    steps: usize,
) -> Result<Vec<f64>, CfdError> {
    if ny < 4 || !height.is_finite() || height <= 0.0 || !mu.is_finite() || mu <= 0.0 || !neg_dp_dx.is_finite() {
        return Err(CfdError::InvalidPhysics("invalid Poiseuille parameters"));
    }
    let dy = height / ny as f64;
    let dt = 0.25 * dy * dy / mu;
    let mut u = vec![0.0_f64; ny + 1];
    for _ in 0..steps {
        let prev = u.clone();
        for j in 1..ny {
            let lap = (prev[j + 1] - 2.0 * prev[j] + prev[j - 1]) / (dy * dy);
            u[j] = prev[j] + dt * (mu * lap + neg_dp_dx);
        }
    }
    Ok(u)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KEpsilonState {
    pub k: f64,
    pub eps: f64,
    pub nu_t: f64,
}

impl KEpsilonState {
    pub const C_MU: f64 = 0.09;
    pub const C_1: f64 = 1.44;
    pub const C_2: f64 = 1.92;

    pub fn new(k: f64, eps: f64) -> Result<Self, CfdError> {
        if !k.is_finite() || k <= 0.0 || !eps.is_finite() || eps <= 0.0 {
            return Err(CfdError::InvalidPhysics("k and eps must be positive"));
        }
        Ok(Self {
            k,
            eps,
            nu_t: Self::C_MU * k * k / eps,
        })
    }

    pub fn advance(&mut self, strain_rate_sq: f64, dt: f64) -> Result<(), CfdError> {
        if !strain_rate_sq.is_finite() || strain_rate_sq < 0.0 || !dt.is_finite() || dt <= 0.0 {
            return Err(CfdError::InvalidPhysics("invalid k-eps step"));
        }
        let prod = self.nu_t * strain_rate_sq;
        let dk = prod - self.eps;
        let deps = (Self::C_1 * prod - Self::C_2 * self.eps) * (self.eps / self.k);
        // Implicit-style denominator positivity guard
        self.k = (self.k + dt * dk).max(1e-9);
        self.eps = (self.eps + dt * deps).max(1e-9);
        self.nu_t = Self::C_MU * self.k * self.k / self.eps;
        Ok(())
    }
}
