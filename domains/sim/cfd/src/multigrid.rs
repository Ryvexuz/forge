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

fn residual_unchecked(u: &Grid2, f: &Grid2, bc: Boundary) -> Grid2 {
    let inv_h2 = 1.0 / (u.h * u.h);
    let mut r = Grid2::zeros_like_unchecked(u.nx, u.ny, u.h);
    for j in 0..u.ny {
        for i in 0..u.nx {
            let k = j * u.nx + i;
            let (diag, sum) = stencil(u, i, j, bc);
            r.data[k] = f.data[k] - (diag * u.data[k] - sum) * inv_h2;
        }
    }
    r
}

/// One red-black sweep (red: `(i + j)` even, then black) with SOR factor `omega`.
fn smooth(u: &mut Grid2, f: &Grid2, bc: Boundary, omega: f64) {
    let h2 = u.h * u.h;
    for color in 0..2 {
        for j in 0..u.ny {
            let start = (j + color) % 2;
            for i in (start..u.nx).step_by(2) {
                let (diag, sum) = stencil(u, i, j, bc);
                if diag == 0.0 {
                    // 1x1 pure-Neumann cell: the operator is identically zero.
                    continue;
                }
                let k = j * u.nx + i;
                let gs = (h2 * f.data[k] + sum) / diag;
                u.data[k] += omega * (gs - u.data[k]);
            }
        }
    }
}

fn restrict_unchecked(fine: &Grid2) -> Grid2 {
    let (cnx, cny) = (fine.nx / 2, fine.ny / 2);
    let mut c = Grid2::zeros_like_unchecked(cnx, cny, 2.0 * fine.h);
    for jc in 0..cny {
        for ic in 0..cnx {
            let k = 2 * jc * fine.nx + 2 * ic;
            let a = fine.data[k] + fine.data[k + 1];
            let b = fine.data[k + fine.nx] + fine.data[k + fine.nx + 1];
            c.data[jc * cnx + ic] = 0.25 * (a + b);
        }
    }
    c
}

fn prolong_unchecked(coarse: &Grid2, nx: usize, ny: usize) -> Grid2 {
    let mut fine = Grid2::zeros_like_unchecked(nx, ny, 0.5 * coarse.h);
    for j in 0..ny {
        for i in 0..nx {
            fine.data[j * nx + i] = coarse.data[(j / 2) * coarse.nx + i / 2];
        }
    }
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

fn v_cycle_rec(u: &mut Grid2, f: &Grid2, bc: Boundary, cfg: &MultigridConfig) {
    if u.nx <= cfg.coarsest || u.ny <= cfg.coarsest {
        for _ in 0..COARSEST_SWEEPS {
            smooth(u, f, bc, 1.0);
        }
        return;
    }
    for _ in 0..cfg.pre_smooth {
        smooth(u, f, bc, cfg.omega);
    }
    let mut r = residual_unchecked(u, f, bc);
    if bc == Boundary::Neumann {
        let m = r.mean();
        r.subtract(m);
    }
    let rc = restrict_unchecked(&r);
    // The correction equation is homogeneous: the boundary data are already in `u`.
    let cbc = match bc {
        Boundary::Dirichlet(_) => Boundary::Dirichlet(0.0),
        Boundary::Neumann => Boundary::Neumann,
    };
    let mut ec = Grid2::zeros_like_unchecked(rc.nx, rc.ny, rc.h);
    v_cycle_rec(&mut ec, &rc, cbc, cfg);
    let e = prolong_unchecked(&ec, u.nx, u.ny);
    for (v, d) in u.data.iter_mut().zip(&e.data) {
        *v += d;
    }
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
    v_cycle_rec(u, &fe, bc, cfg);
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
    let r0 = residual_norm(&residual_unchecked(&u, &fe, bc));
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
    let target = cfg.tolerance * r0;
    let mut cycles = 0;
    let mut converged = false;
    while cycles < cfg.max_cycles {
        v_cycle_rec(&mut u, &fe, bc, cfg);
        cycles += 1;
        if bc == Boundary::Neumann {
            let m = u.mean();
            u.subtract(m);
        }
        let r = residual_norm(&residual_unchecked(&u, &fe, bc));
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
