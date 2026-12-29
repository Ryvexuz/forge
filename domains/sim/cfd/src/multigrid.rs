//! Geometric multigrid Poisson solver on a uniform cell-centred 2D grid (GAP21-01).
//!
//! Solves `-∇²u = f` on an `nx × ny` grid of square cells with spacing `h`, using the
//! standard 5-point Laplacian. Unknowns live at the cell centres `((i + ½)h, (j + ½)h)` and
//! are stored row-major with index `j * nx + i`.
//!
//! Boundaries are imposed through ghost cells half a cell outside each wall:
//!
//! * [`Boundary::Dirichlet`]`(g)`: `u_ghost = 2g - u_interior`, so the wall value is `g`;
//! * [`Boundary::Neumann`]: `u_ghost = u_interior`, zero normal flux.
//!
//! The same condition applies to all four walls.
//!
//! The V-cycle uses red-black Gauss-Seidel smoothing (with optional SOR factor `omega`),
//! 2×2 cell-averaging restriction, piecewise-constant prolongation and a rediscretised
//! coarse operator (spacing `2h`). The hierarchy coarsens until either dimension reaches
//! [`MultigridConfig::coarsest`], where 50 plain Gauss-Seidel sweeps act as the coarse solve.
//!
//! For pure Neumann problems the right-hand side must be compatible
//! (`|mean(f)| ≤ 1e-9 · max|f|`). The tiny admissible mean is projected out before solving,
//! and the solution is shifted to zero mean after every cycle.
//!
//! Convergence is relative: [`solve`] stops once the scaled residual norm drops to
//! `tolerance` times the initial residual norm (of `u = 0`). A zero initial residual is
//! converged after zero cycles.

use std::fmt;

/// Number of Gauss-Seidel sweeps used as the coarsest-level solve.
const COARSEST_SWEEPS: u32 = 50;

/// Relative mean tolerance for a compatible pure-Neumann right-hand side.
const NEUMANN_COMPAT_TOL: f64 = 1e-9;

/// Errors reported by the multigrid solver.
#[derive(Debug, Clone, PartialEq)]
pub enum MultigridError {
    /// Zero, mismatched, odd or non-hierarchical grid dimensions.
    InvalidShape(String),
    /// Grid spacing that is not finite and strictly positive, or mismatched spacings.
    InvalidSpacing(f64),
    /// A NaN or infinite value in a field or boundary value.
    NonFinite(String),
    /// A configuration value outside its admissible range.
    InvalidConfig(String),
    /// A pure-Neumann right-hand side whose mean is not (numerically) zero.
    IncompatibleNeumann {
        /// Mean of the right-hand side.
        mean: f64,
        /// Largest absolute right-hand-side entry.
        max_abs: f64,
    },
    /// The residual became non-finite during cycling.
    Diverged {
        /// Cycle (1-based) after which the residual was non-finite.
        cycle: u32,
    },
}

impl fmt::Display for MultigridError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidShape(msg) => write!(f, "invalid grid shape: {msg}"),
            Self::InvalidSpacing(h) => {
                write!(f, "invalid grid spacing {h}: must be finite and > 0")
            }
            Self::NonFinite(what) => write!(f, "non-finite value in {what}"),
            Self::InvalidConfig(msg) => write!(f, "invalid multigrid config: {msg}"),
            Self::IncompatibleNeumann { mean, max_abs } => write!(
                f,
                "incompatible pure-Neumann right-hand side: mean {mean} exceeds \
                 {NEUMANN_COMPAT_TOL} * max|f| = {}",
                NEUMANN_COMPAT_TOL * max_abs
            ),
            Self::Diverged { cycle } => {
                write!(
                    f,
                    "multigrid diverged: non-finite residual after cycle {cycle}"
                )
            }
        }
    }
}

impl std::error::Error for MultigridError {}

/// Boundary condition applied uniformly to all four walls.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Boundary {
    /// Prescribed wall value.
    Dirichlet(f64),
    /// Zero normal flux.
    Neumann,
}

impl Boundary {
    fn validate(self) -> Result<(), MultigridError> {
        match self {
            Self::Dirichlet(g) if !g.is_finite() => {
                Err(MultigridError::NonFinite("Dirichlet boundary value".into()))
            }
            _ => Ok(()),
        }
    }
}

/// Uniform cell-centred 2D grid, row-major (`data[j * nx + i]`).
#[derive(Debug, Clone, PartialEq)]
pub struct Grid2 {
    /// Cells in x.
    pub nx: usize,
    /// Cells in y.
    pub ny: usize,
    /// Cell size (same in x and y).
    pub h: f64,
    /// Cell values, `nx * ny` entries.
    pub data: Vec<f64>,
}

impl Grid2 {
    /// Zero-filled grid. Rejects zero dimensions and non-positive or non-finite `h`.
    pub fn new(nx: usize, ny: usize, h: f64) -> Result<Self, MultigridError> {
        if nx == 0 || ny == 0 {
            return Err(MultigridError::InvalidShape(format!(
                "dimensions must be non-zero, got {nx}x{ny}"
            )));
        }
        let len = nx.checked_mul(ny).ok_or_else(|| {
            MultigridError::InvalidShape(format!("{nx}x{ny} cells overflow usize"))
        })?;
        check_spacing(h)?;
        Ok(Self {
            nx,
            ny,
            h,
            data: vec![0.0; len],
        })
    }

    /// Value at cell `(i, j)`.
    ///
    /// # Panics
    /// If `i >= nx` or `j >= ny`.
    #[must_use]
    pub fn get(&self, i: usize, j: usize) -> f64 {
        assert!(i < self.nx && j < self.ny, "cell ({i}, {j}) out of range");
        self.data[j * self.nx + i]
    }

    /// Sets the value at cell `(i, j)`.
    ///
    /// # Panics
    /// If `i >= nx` or `j >= ny`.
    pub fn set(&mut self, i: usize, j: usize, v: f64) {
        assert!(i < self.nx && j < self.ny, "cell ({i}, {j}) out of range");
        self.data[j * self.nx + i] = v;
    }

    fn zeros_like_unchecked(nx: usize, ny: usize, h: f64) -> Self {
        Self {
            nx,
            ny,
            h,
            data: vec![0.0; nx * ny],
        }
    }

    /// Structural validation (public fields can be set arbitrarily).
    fn validate(&self, what: &str) -> Result<(), MultigridError> {
        if self.nx == 0 || self.ny == 0 {
            return Err(MultigridError::InvalidShape(format!(
                "{what}: dimensions must be non-zero, got {}x{}",
                self.nx, self.ny
            )));
        }
        if self.nx.checked_mul(self.ny) != Some(self.data.len()) {
            return Err(MultigridError::InvalidShape(format!(
                "{what}: data length {} does not match {}x{}",
                self.data.len(),
                self.nx,
                self.ny
            )));
        }
        check_spacing(self.h)?;
        if self.data.iter().any(|v| !v.is_finite()) {
            return Err(MultigridError::NonFinite(what.into()));
        }
        Ok(())
    }

    fn mean(&self) -> f64 {
        self.data.iter().sum::<f64>() / self.data.len() as f64
    }

    fn subtract(&mut self, c: f64) {
        for v in &mut self.data {
            *v -= c;
        }
    }
}

fn check_spacing(h: f64) -> Result<(), MultigridError> {
    if h.is_finite() && h > 0.0 {
        Ok(())
    } else {
        Err(MultigridError::InvalidSpacing(h))
    }
}

/// V-cycle parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MultigridConfig {
    /// Red-black smoothing sweeps before restriction.
    pub pre_smooth: u32,
    /// Red-black smoothing sweeps after prolongation.
    pub post_smooth: u32,
    /// Maximum number of V-cycles in [`solve`] (must be ≥ 1).
    pub max_cycles: u32,
    /// Relative residual reduction target (must be > 0 and finite).
    pub tolerance: f64,
    /// Coarsest grid dimension; both dimensions must be `coarsest · 2^k` (must be ≥ 1).
    pub coarsest: usize,
    /// SOR factor in the open interval (0, 2); 1.0 is plain Gauss-Seidel.
    pub omega: f64,
}

impl Default for MultigridConfig {
    fn default() -> Self {
        Self {
            pre_smooth: 2,
            post_smooth: 2,
            max_cycles: 50,
            tolerance: 1e-10,
            coarsest: 2,
            omega: 1.0,
        }
    }
}

impl MultigridConfig {
    fn validate(&self) -> Result<(), MultigridError> {
        if !(self.omega.is_finite() && self.omega > 0.0 && self.omega < 2.0) {
            return Err(MultigridError::InvalidConfig(format!(
                "omega {} must lie in (0, 2)",
                self.omega
            )));
        }
        if !(self.tolerance.is_finite() && self.tolerance > 0.0) {
            return Err(MultigridError::InvalidConfig(format!(
                "tolerance {} must be finite and > 0",
                self.tolerance
            )));
        }
        if self.max_cycles == 0 {
            return Err(MultigridError::InvalidConfig(
                "max_cycles must be >= 1".into(),
            ));
        }
        if self.coarsest == 0 {
            return Err(MultigridError::InvalidConfig(
                "coarsest must be >= 1".into(),
            ));
        }
        Ok(())
    }
}

/// Result of [`solve`].
#[derive(Debug, Clone, PartialEq)]
pub struct MultigridReport {
    /// Approximate solution.
    pub u: Grid2,
    /// V-cycles performed.
    pub cycles: u32,
    /// Residual norms: the initial one, then one per cycle.
    pub residual_history: Vec<f64>,
    /// Whether the relative tolerance was reached within `max_cycles`.
    pub converged: bool,
}

// ---------------------------------------------------------------------------
// Discrete operator
// ---------------------------------------------------------------------------

/// Off-diagonal neighbour sum and diagonal weight (in units of `1/h²`) at cell `(i, j)`,
/// with the boundary folded in through ghost cells: `(-∇²u)_ij = (diag·u_ij - sum) / h²`.
#[inline]
fn stencil(u: &Grid2, i: usize, j: usize, bc: Boundary) -> (f64, f64) {
    let (nx, ny) = (u.nx, u.ny);
    let mut diag = 4.0;
    let mut sum = 0.0;
    let wall = |diag: &mut f64, sum: &mut f64| match bc {
        Boundary::Dirichlet(g) => {
            *diag += 1.0;
            *sum += 2.0 * g;
        }
        Boundary::Neumann => *diag -= 1.0,
    };
    if i > 0 {
        sum += u.data[j * nx + i - 1];
    } else {
        wall(&mut diag, &mut sum);
    }
    if i + 1 < nx {
        sum += u.data[j * nx + i + 1];
    } else {
        wall(&mut diag, &mut sum);
    }
    if j > 0 {
        sum += u.data[(j - 1) * nx + i];
    } else {
        wall(&mut diag, &mut sum);
    }
    if j + 1 < ny {
        sum += u.data[(j + 1) * nx + i];
    } else {
        wall(&mut diag, &mut sum);
    }
    (diag, sum)
}

fn residual_into(u: &Grid2, f: &Grid2, bc: Boundary, out: &mut Grid2) {
    let (nx, ny) = (u.nx, u.ny);
    let inv_h2 = 1.0 / (u.h * u.h);
    let ud = &u.data;
    let fd = &f.data;
    let rd = &mut out.data;
    if nx < 2 || ny < 2 {
        for j in 0..ny {
            for i in 0..nx {
                let k = j * nx + i;
                let (diag, sum) = stencil(u, i, j, bc);
                rd[k] = fd[k] - (diag * ud[k] - sum) * inv_h2;
            }
        }
        return;
    }
    let last_x = nx - 1;
    let last_y = ny - 1;
    // Bottom row (j = 0)
    for i in 0..nx {
        let (diag, sum) = stencil(u, i, 0, bc);
        rd[i] = fd[i] - (diag * ud[i] - sum) * inv_h2;
    }
    // Interior rows (1..ny-1)
    for j in 1..last_y {
        let row = j * nx;
        {
            let (diag, sum) = stencil(u, 0, j, bc);
            rd[row] = fd[row] - (diag * ud[row] - sum) * inv_h2;
        }
        let prev = &ud[row - nx..row];
        let curr = &ud[row..row + nx];
        let next = &ud[row + nx..row + 2 * nx];
        let f_row = &fd[row..row + nx];
        let r_row = &mut rd[row..row + nx];
        for i in 1..last_x {
            let sum = curr[i - 1] + curr[i + 1] + prev[i] + next[i];
            r_row[i] = f_row[i] - (4.0 * curr[i] - sum) * inv_h2;
        }
        {
            let k = row + last_x;
            let (diag, sum) = stencil(u, last_x, j, bc);
            rd[k] = fd[k] - (diag * ud[k] - sum) * inv_h2;
        }
    }
    // Top row (j = ny - 1)
    let top = last_y * nx;
    for i in 0..nx {
        let k = top + i;
        let (diag, sum) = stencil(u, i, last_y, bc);
        rd[k] = fd[k] - (diag * ud[k] - sum) * inv_h2;
    }
}

fn residual_norm_unchecked(u: &Grid2, f: &Grid2, bc: Boundary) -> f64 {
    let (nx, ny) = (u.nx, u.ny);
    let inv_h2 = 1.0 / (u.h * u.h);
    let ud = &u.data;
    let fd = &f.data;
    let mut sq = 0.0_f64;
    if nx < 2 || ny < 2 {
        for j in 0..ny {
            for i in 0..nx {
                let k = j * nx + i;
                let (diag, sum) = stencil(u, i, j, bc);
                let r = fd[k] - (diag * ud[k] - sum) * inv_h2;
                sq += r * r;
            }
        }
        return u.h * sq.sqrt();
    }
    let last_x = nx - 1;
    let last_y = ny - 1;
    for i in 0..nx {
        let (diag, sum) = stencil(u, i, 0, bc);
        let r = fd[i] - (diag * ud[i] - sum) * inv_h2;
        sq += r * r;
    }
    for j in 1..last_y {
        let row = j * nx;
        {
            let (diag, sum) = stencil(u, 0, j, bc);
            let r = fd[row] - (diag * ud[row] - sum) * inv_h2;
            sq += r * r;
        }
        let prev = &ud[row - nx..row];
        let curr = &ud[row..row + nx];
        let next = &ud[row + nx..row + 2 * nx];
        let f_row = &fd[row..row + nx];
        for i in 1..last_x {
            let sum = curr[i - 1] + curr[i + 1] + prev[i] + next[i];
            let r = f_row[i] - (4.0 * curr[i] - sum) * inv_h2;
            sq += r * r;
        }
        {
            let k = row + last_x;
            let (diag, sum) = stencil(u, last_x, j, bc);
            let r = fd[k] - (diag * ud[k] - sum) * inv_h2;
            sq += r * r;
        }
    }
    let top = last_y * nx;
    for i in 0..nx {
        let k = top + i;
        let (diag, sum) = stencil(u, i, last_y, bc);
        let r = fd[k] - (diag * ud[k] - sum) * inv_h2;
        sq += r * r;
    }
    u.h * sq.sqrt()
}

fn residual_unchecked(u: &Grid2, f: &Grid2, bc: Boundary) -> Grid2 {
    let mut r = Grid2::zeros_like_unchecked(u.nx, u.ny, u.h);
    residual_into(u, f, bc, &mut r);
    r
}

/// One red-black sweep (red: `(i + j)` even, then black) with SOR factor `omega`.
fn smooth(u: &mut Grid2, f: &Grid2, bc: Boundary, omega: f64) {
    let (nx, ny) = (u.nx, u.ny);
    let h2 = u.h * u.h;
    if nx < 2 || ny < 2 {
        for color in 0..2 {
            for j in 0..ny {
                let start = (j + color) & 1;
                for i in (start..nx).step_by(2) {
                    let (diag, sum) = stencil(u, i, j, bc);
                    if diag == 0.0 {
                        // 1x1 pure-Neumann cell: the operator is identically zero.
                        continue;
                    }
                    let k = j * nx + i;
                    let gs = (h2 * f.data[k] + sum) / diag;
                    u.data[k] += omega * (gs - u.data[k]);
                }
            }
        }
        return;
    }
    let last_x = nx - 1;
    let last_y = ny - 1;
    let (wall_diag, wall_sum) = match bc {
        Boundary::Dirichlet(g) => (1.0, 2.0 * g),
        Boundary::Neumann => (-1.0, 0.0),
    };
    let inv_edge = 1.0 / (4.0 + wall_diag);
    let inv_corner = 1.0 / (4.0 + 2.0 * wall_diag);
    let two_wall_sum = 2.0 * wall_sum;
    let plain_gs = omega == 1.0;
    let ud = &mut u.data;
    let fd = &f.data;

    for color in 0..2 {
        // Bottom row (j = 0)
        {
            let mut i = color;
            if i == 0 {
                let gs = (h2 * fd[0] + ud[1] + ud[nx] + two_wall_sum) * inv_corner;
                ud[0] = if plain_gs {
                    gs
                } else {
                    ud[0] + omega * (gs - ud[0])
                };
                i = 2;
            }
            while i < last_x {
                let gs = (h2 * fd[i] + ud[i - 1] + ud[i + 1] + ud[nx + i] + wall_sum) * inv_edge;
                ud[i] = if plain_gs {
                    gs
                } else {
                    ud[i] + omega * (gs - ud[i])
                };
                i += 2;
            }
            if i == last_x {
                let gs =
                    (h2 * fd[last_x] + ud[last_x - 1] + ud[nx + last_x] + two_wall_sum) * inv_corner;
                ud[last_x] = if plain_gs {
                    gs
                } else {
                    ud[last_x] + omega * (gs - ud[last_x])
                };
            }
        }
        // Interior rows (1..ny-1)
        if plain_gs {
            for j in 1..last_y {
                let row = j * nx;
                let prev = row - nx;
                let next = row + nx;
                let mut i = (j + color) & 1;
                if i == 0 {
                    ud[row] = (h2 * fd[row] + ud[row + 1] + ud[prev] + ud[next] + wall_sum) * inv_edge;
                    i = 2;
                }
                while i < last_x {
                    let k = row + i;
                    ud[k] = 0.25 * (h2 * fd[k] + ud[k - 1] + ud[k + 1] + ud[prev + i] + ud[next + i]);
                    i += 2;
                }
                if i == last_x {
                    let k = row + last_x;
                    ud[k] = (h2 * fd[k] + ud[k - 1] + ud[prev + last_x] + ud[next + last_x] + wall_sum)
                        * inv_edge;
                }
            }
        } else {
            for j in 1..last_y {
                let row = j * nx;
                let prev = row - nx;
                let next = row + nx;
                let mut i = (j + color) & 1;
                if i == 0 {
                    let gs =
                        (h2 * fd[row] + ud[row + 1] + ud[prev] + ud[next] + wall_sum) * inv_edge;
                    ud[row] += omega * (gs - ud[row]);
                    i = 2;
                }
                while i < last_x {
                    let k = row + i;
                    let gs =
                        0.25 * (h2 * fd[k] + ud[k - 1] + ud[k + 1] + ud[prev + i] + ud[next + i]);
                    ud[k] += omega * (gs - ud[k]);
                    i += 2;
                }
                if i == last_x {
                    let k = row + last_x;
                    let gs = (h2 * fd[k]
                        + ud[k - 1]
                        + ud[prev + last_x]
                        + ud[next + last_x]
                        + wall_sum)
                        * inv_edge;
                    ud[k] += omega * (gs - ud[k]);
                }
            }
        }
        // Top row (j = ny - 1)
        {
            let row = last_y * nx;
            let prev = row - nx;
            let mut i = (last_y + color) & 1;
            if i == 0 {
                let gs = (h2 * fd[row] + ud[row + 1] + ud[prev] + two_wall_sum) * inv_corner;
                ud[row] = if plain_gs {
                    gs
                } else {
                    ud[row] + omega * (gs - ud[row])
                };
                i = 2;
            }
            while i < last_x {
                let k = row + i;
                let gs = (h2 * fd[k] + ud[k - 1] + ud[k + 1] + ud[prev + i] + wall_sum) * inv_edge;
                ud[k] = if plain_gs {
                    gs
                } else {
                    ud[k] + omega * (gs - ud[k])
                };
                i += 2;
            }
            if i == last_x {
                let k = row + last_x;
                let gs = (h2 * fd[k] + ud[k - 1] + ud[prev + last_x] + two_wall_sum) * inv_corner;
                ud[k] = if plain_gs {
                    gs
                } else {
                    ud[k] + omega * (gs - ud[k])
                };
            }
        }
    }
}

fn restrict_into(fine: &Grid2, coarse: &mut Grid2) {
    let (fnx, cnx, cny) = (fine.nx, coarse.nx, coarse.ny);
    let fd = &fine.data;
    let cd = &mut coarse.data;
    for jc in 0..cny {
        let r0 = &fd[2 * jc * fnx..2 * jc * fnx + fnx];
        let r1 = &fd[(2 * jc + 1) * fnx..(2 * jc + 1) * fnx + fnx];
        let dst = &mut cd[jc * cnx..jc * cnx + cnx];
        for (ic, dst_val) in dst.iter_mut().enumerate() {
            let fi = 2 * ic;
            *dst_val = 0.25 * ((r0[fi] + r0[fi + 1]) + (r1[fi] + r1[fi + 1]));
        }
    }
}

fn restrict_unchecked(fine: &Grid2) -> Grid2 {
    let mut c = Grid2::zeros_like_unchecked(fine.nx / 2, fine.ny / 2, 2.0 * fine.h);
    restrict_into(fine, &mut c);
    c
}

fn prolong_add(coarse: &Grid2, fine: &mut Grid2) {
    let (fnx, cnx, cny) = (fine.nx, coarse.nx, coarse.ny);
    let cd = &coarse.data;
    let fd = &mut fine.data;
    for jc in 0..cny {
        let src = &cd[jc * cnx..jc * cnx + cnx];
        let (r0, r1) = fd[2 * jc * fnx..(2 * jc + 2) * fnx].split_at_mut(fnx);
        for (ic, &val) in src.iter().enumerate() {
            let fi = 2 * ic;
            r0[fi] += val;
            r0[fi + 1] += val;
            r1[fi] += val;
            r1[fi + 1] += val;
        }
    }
}

fn prolong_unchecked(coarse: &Grid2, nx: usize, ny: usize) -> Grid2 {
    let mut fine = Grid2::zeros_like_unchecked(nx, ny, 0.5 * coarse.h);
    prolong_add(coarse, &mut fine);
    fine
}

/// Whether `n = coarsest · 2^k` for some `k ≥ 0`.
fn is_hierarchical(n: usize, coarsest: usize) -> bool {
    n >= coarsest && n.is_multiple_of(coarsest) && (n / coarsest).is_power_of_two()
}

fn check_hierarchy(g: &Grid2, coarsest: usize) -> Result<(), MultigridError> {
    if is_hierarchical(g.nx, coarsest) && is_hierarchical(g.ny, coarsest) {
        Ok(())
    } else {
        Err(MultigridError::InvalidShape(format!(
            "{}x{} is not of the form coarsest*2^k with coarsest = {coarsest}",
            g.nx, g.ny
        )))
    }
}

fn check_same_shape(u: &Grid2, f: &Grid2) -> Result<(), MultigridError> {
    if u.nx != f.nx || u.ny != f.ny {
        return Err(MultigridError::InvalidShape(format!(
            "u is {}x{} but f is {}x{}",
            u.nx, u.ny, f.nx, f.ny
        )));
    }
    if u.h != f.h {
        return Err(MultigridError::InvalidSpacing(f.h));
    }
    Ok(())
}

/// Checks pure-Neumann compatibility and returns `f` with its (tiny) mean projected out.
/// For Dirichlet problems returns `f` unchanged.
fn effective_rhs(f: &Grid2, bc: Boundary) -> Result<Grid2, MultigridError> {
    let mut fe = f.clone();
    if bc == Boundary::Neumann {
        let mean = f.mean();
        let max_abs = f.data.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
        if mean.abs() > NEUMANN_COMPAT_TOL * max_abs {
            return Err(MultigridError::IncompatibleNeumann { mean, max_abs });
        }
        fe.subtract(mean);
    }
    Ok(fe)
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Residual `r = f - (-∇²u)` of the 5-point Laplacian with boundary `bc`.
pub fn residual(u: &Grid2, f: &Grid2, bc: Boundary) -> Result<Grid2, MultigridError> {
    u.validate("u")?;
    f.validate("f")?;
    check_same_shape(u, f)?;
    bc.validate()?;
    Ok(residual_unchecked(u, f, bc))
}

/// Discrete L2 norm scaled by the spacing: `sqrt(h² Σ r²)`.
#[must_use]
pub fn residual_norm(r: &Grid2) -> f64 {
    r.h * r.data.iter().map(|v| v * v).sum::<f64>().sqrt()
}

/// 2×2 cell-averaging restriction onto a grid with spacing `2h`. Requires even dimensions.
pub fn restrict(fine: &Grid2) -> Result<Grid2, MultigridError> {
    fine.validate("fine grid")?;
    if !fine.nx.is_multiple_of(2) || !fine.ny.is_multiple_of(2) {
        return Err(MultigridError::InvalidShape(format!(
            "restriction needs even dimensions, got {}x{}",
            fine.nx, fine.ny
        )));
    }
    Ok(restrict_unchecked(fine))
}

/// Piecewise-constant (cell-centred injection) prolongation onto an `nx × ny` grid with
/// spacing `h / 2`. Requires `nx = 2·coarse.nx` and `ny = 2·coarse.ny`.
pub fn prolong(coarse: &Grid2, nx: usize, ny: usize) -> Result<Grid2, MultigridError> {
    coarse.validate("coarse grid")?;
    if coarse.nx.checked_mul(2) != Some(nx) || coarse.ny.checked_mul(2) != Some(ny) {
        return Err(MultigridError::InvalidShape(format!(
            "cannot prolong {}x{} to {nx}x{ny}: target must be exactly twice as large",
            coarse.nx, coarse.ny
        )));
    }
    Ok(prolong_unchecked(coarse, nx, ny))
}

struct LevelScratch {
    r: Grid2,
    rc: Grid2,
    ec: Grid2,
}

fn build_workspace(nx: usize, ny: usize, h: f64, coarsest: usize) -> Vec<LevelScratch> {
    let mut levels = Vec::new();
    let (mut cur_nx, mut cur_ny, mut cur_h) = (nx, ny, h);
    while cur_nx > coarsest && cur_ny > coarsest {
        let (cnx, cny, ch) = (cur_nx / 2, cur_ny / 2, 2.0 * cur_h);
        levels.push(LevelScratch {
            r: Grid2::zeros_like_unchecked(cur_nx, cur_ny, cur_h),
            rc: Grid2::zeros_like_unchecked(cnx, cny, ch),
            ec: Grid2::zeros_like_unchecked(cnx, cny, ch),
        });
        cur_nx = cnx;
        cur_ny = cny;
        cur_h = ch;
    }
    levels
}

fn v_cycle_ws(
    u: &mut Grid2,
    f: &Grid2,
    bc: Boundary,
    cfg: &MultigridConfig,
    ws: &mut [LevelScratch],
) {
    let Some((level, rest)) = ws.split_first_mut() else {
        for _ in 0..COARSEST_SWEEPS {
            smooth(u, f, bc, 1.0);
        }
        return;
    };
    for _ in 0..cfg.pre_smooth {
        smooth(u, f, bc, cfg.omega);
    }
    residual_into(u, f, bc, &mut level.r);
    if bc == Boundary::Neumann {
        let m = level.r.mean();
        level.r.subtract(m);
    }
    restrict_into(&level.r, &mut level.rc);
    // The correction equation is homogeneous: the boundary data are already in `u`.
    let cbc = match bc {
        Boundary::Dirichlet(_) => Boundary::Dirichlet(0.0),
        Boundary::Neumann => Boundary::Neumann,
    };
    level.ec.data.fill(0.0);
    v_cycle_ws(&mut level.ec, &level.rc, cbc, cfg, rest);
    prolong_add(&level.ec, u);
    for _ in 0..cfg.post_smooth {
        smooth(u, f, bc, cfg.omega);
    }
}

fn validate_problem(
    f: &Grid2,
    bc: Boundary,
    cfg: &MultigridConfig,
) -> Result<Grid2, MultigridError> {
    cfg.validate()?;
    f.validate("f")?;
    bc.validate()?;
    check_hierarchy(f, cfg.coarsest)?;
    effective_rhs(f, bc)
}

/// One recursive V-cycle on `u` for `-∇²u = f`, down to `cfg.coarsest`.
///
/// With [`Boundary::Neumann`] the right-hand side must be compatible; its tiny admissible
/// mean is projected out. `u` is left unchanged on error.
pub fn v_cycle(
    u: &mut Grid2,
    f: &Grid2,
    bc: Boundary,
    cfg: &MultigridConfig,
) -> Result<(), MultigridError> {
    u.validate("u")?;
    check_same_shape(u, f)?;
    let fe = validate_problem(f, bc, cfg)?;
    let mut ws = build_workspace(u.nx, u.ny, u.h, cfg.coarsest);
    v_cycle_ws(u, &fe, bc, cfg, &mut ws);
    Ok(())
}

/// Solves `-∇²u = f` from `u = 0` with repeated V-cycles until the residual norm drops to
/// `cfg.tolerance` times the initial one or `cfg.max_cycles` cycles have run.
pub fn solve(
    f: &Grid2,
    bc: Boundary,
    cfg: &MultigridConfig,
) -> Result<MultigridReport, MultigridError> {
    let fe = validate_problem(f, bc, cfg)?;
    let mut u = Grid2::zeros_like_unchecked(f.nx, f.ny, f.h);
    let r0 = residual_norm_unchecked(&u, &fe, bc);
    if !r0.is_finite() {
        return Err(MultigridError::Diverged { cycle: 0 });
    }
    let mut history = vec![r0];
    if r0 == 0.0 {
        return Ok(MultigridReport {
            u,
            cycles: 0,
            residual_history: history,
            converged: true,
        });
    }
    let mut ws = build_workspace(f.nx, f.ny, f.h, cfg.coarsest);
    let target = cfg.tolerance * r0;
    let mut cycles = 0;
    let mut converged = false;
    while cycles < cfg.max_cycles {
        v_cycle_ws(&mut u, &fe, bc, cfg, &mut ws);
        cycles += 1;
        if bc == Boundary::Neumann {
            let m = u.mean();
            u.subtract(m);
        }
        let r = residual_norm_unchecked(&u, &fe, bc);
        if !r.is_finite() {
            return Err(MultigridError::Diverged { cycle: cycles });
        }
        history.push(r);
        if r <= target {
            converged = true;
            break;
        }
    }
    Ok(MultigridReport {
        u,
        cycles,
        residual_history: history,
        converged,
    })
}
