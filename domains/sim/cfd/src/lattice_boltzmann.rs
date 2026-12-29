//! D2Q9 lattice Boltzmann solver with BGK or TRT collision and Guo forcing.
//!
//! The lattice is a row-major `nx * ny` grid (`index = y * nx + x`) in lattice
//! units (`dx = dt = 1`, `cs^2 = 1/3`). Each step fuses collision and streaming:
//! every fluid cell relaxes its populations towards the second-order
//! equilibrium, adds the Guo forcing term and pushes the result to its
//! neighbours. The outer boundary is periodic and solid cells reflect
//! populations with half-way bounce-back, so the effective wall sits half a
//! cell from the solid cell centre. Zou-He helpers impose a velocity inlet on
//! the west column and a pressure outlet on the east column.
//!
//! Collision is BGK with relaxation time `tau` unless `omega_minus` is given,
//! in which case the two-relaxation-time (TRT) operator relaxes the symmetric
//! part with `1/tau` and the antisymmetric part with `omega_minus`.
//! [`LbmConfig::with_trt_magic`] picks the `omega_minus` that sets the magic
//! parameter to `Lambda = 1/4`.
//!
//! Every loop runs in a fixed order and uses only plain `f64` arithmetic, so
//! the results are bit-identical across platforms. A step that produces a
//! non-finite population or a non-positive density returns
//! [`LbmError::Diverged`] and leaves the lattice unchanged.

use std::fmt;

/// Number of discrete velocities.
pub const Q: usize = 9;

/// D2Q9 lattice velocities: rest, the four axis directions, then the diagonals.
pub const VELOCITIES: [[i32; 2]; Q] = [
    [0, 0],
    [1, 0],
    [0, 1],
    [-1, 0],
    [0, -1],
    [1, 1],
    [-1, 1],
    [-1, -1],
    [1, -1],
];

/// D2Q9 quadrature weights, matching [`VELOCITIES`].
pub const WEIGHTS: [f64; Q] = [
    4.0 / 9.0,
    1.0 / 9.0,
    1.0 / 9.0,
    1.0 / 9.0,
    1.0 / 9.0,
    1.0 / 36.0,
    1.0 / 36.0,
    1.0 / 36.0,
    1.0 / 36.0,
];

/// Index of the velocity opposite to each direction.
pub const OPPOSITE: [usize; Q] = [0, 3, 4, 1, 2, 7, 8, 5, 6];

/// Lattice speed of sound squared.
pub const CS2: f64 = 1.0 / 3.0;

/// Largest Mach number accepted for velocities and force-driven estimates.
pub const MAX_MACH: f64 = 0.3;

/// Largest number of cells a lattice may have.
pub const MAX_CELLS: usize = 1 << 24;

/// TRT magic parameter used by [`LbmConfig::with_trt_magic`].
pub const MAGIC_LAMBDA: f64 = 0.25;

/// Errors reported by configuration, setup and time stepping.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LbmError {
    /// `nx` or `ny` is below 3.
    InvalidDimensions { nx: usize, ny: usize },
    /// `nx * ny` exceeds [`MAX_CELLS`] or overflows.
    TooLarge { nx: usize, ny: usize },
    /// A parameter is NaN or infinite.
    NonFinite(&'static str),
    /// `tau` is not above 1/2.
    InvalidTau(f64),
    /// `omega_minus` is outside the open interval (0, 2).
    InvalidOmegaMinus(f64),
    /// A velocity or force-driven velocity estimate exceeds [`MAX_MACH`].
    MachTooHigh { mach: f64 },
    /// A density is not strictly positive.
    InvalidDensity(f64),
    /// A coordinate lies outside the lattice.
    OutOfBounds { x: usize, y: usize },
    /// The operation needs a fluid cell but the cell is solid.
    SolidCell { x: usize, y: usize },
    /// A population became non-finite or a density became non-positive.
    Diverged { step: u64, x: usize, y: usize },
}

impl fmt::Display for LbmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions { nx, ny } => {
                write!(f, "lattice dimensions {nx}x{ny} must both be at least 3")
            }
            Self::TooLarge { nx, ny } => {
                write!(f, "lattice {nx}x{ny} exceeds the {MAX_CELLS}-cell limit")
            }
            Self::NonFinite(what) => write!(f, "{what} must be finite"),
            Self::InvalidTau(tau) => write!(f, "tau {tau} must be greater than 0.5"),
            Self::InvalidOmegaMinus(w) => {
                write!(f, "omega_minus {w} must lie strictly between 0 and 2")
            }
            Self::MachTooHigh { mach } => {
                write!(f, "Mach number {mach} exceeds the limit {MAX_MACH}")
            }
            Self::InvalidDensity(rho) => write!(f, "density {rho} must be positive"),
            Self::OutOfBounds { x, y } => write!(f, "cell ({x}, {y}) is outside the lattice"),
            Self::SolidCell { x, y } => write!(f, "cell ({x}, {y}) is solid"),
            Self::Diverged { step, x, y } => {
                write!(f, "simulation diverged at step {step} in cell ({x}, {y})")
            }
        }
    }
}

impl std::error::Error for LbmError {}

/// Solver configuration in lattice units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LbmConfig {
    /// Cells along x.
    pub nx: usize,
    /// Cells along y.
    pub ny: usize,
    /// Relaxation time of the symmetric (viscous) moments; must exceed 1/2.
    pub tau: f64,
    /// TRT antisymmetric relaxation rate; `None` selects BGK.
    pub omega_minus: Option<f64>,
    /// Uniform body force density applied with the Guo scheme.
    pub body_force: [f64; 2],
}

impl LbmConfig {
    /// BGK configuration without a body force.
    pub fn new(nx: usize, ny: usize, tau: f64) -> Self {
        Self {
            nx,
            ny,
            tau,
            omega_minus: None,
            body_force: [0.0, 0.0],
        }
    }

    /// Sets the uniform body force.
    pub fn with_body_force(mut self, force: [f64; 2]) -> Self {
        self.body_force = force;
        self
    }

    /// Selects TRT collision with the given antisymmetric relaxation rate.
    pub fn with_omega_minus(mut self, omega_minus: f64) -> Self {
        self.omega_minus = Some(omega_minus);
        self
    }

    /// Selects TRT collision with the magic parameter `Lambda = 1/4`.
    pub fn with_trt_magic(mut self) -> Self {
        self.omega_minus = Some(magic_omega_minus(self.tau, MAGIC_LAMBDA));
        self
    }

    /// Kinematic viscosity `nu = (tau - 1/2) / 3`.
    pub fn viscosity(&self) -> f64 {
        CS2 * (self.tau - 0.5)
    }

    /// Relaxation rate of the symmetric moments, `1 / tau`.
    pub fn omega_plus(&self) -> f64 {
        1.0 / self.tau
    }

    /// Relaxation rate of the antisymmetric moments (equal to `omega_plus` for BGK).
    pub fn effective_omega_minus(&self) -> f64 {
        self.omega_minus.unwrap_or_else(|| self.omega_plus())
    }

    /// Mach number of the steady Poiseuille velocity that the body force would
    /// drive across the longer lattice extent: `|F| L^2 / (8 nu) / cs`.
    pub fn force_mach_estimate(&self) -> f64 {
        let force = self.body_force[0].hypot(self.body_force[1]);
        let length = self.nx.max(self.ny) as f64;
        let u_est = force * length * length / (8.0 * self.viscosity());
        u_est / CS2.sqrt()
    }

    /// Checks every parameter and fails closed on the first problem.
    pub fn validate(&self) -> Result<(), LbmError> {
        if self.nx < 3 || self.ny < 3 {
            return Err(LbmError::InvalidDimensions {
                nx: self.nx,
                ny: self.ny,
            });
        }
        match self.nx.checked_mul(self.ny) {
            Some(cells) if cells <= MAX_CELLS => {}
            _ => {
                return Err(LbmError::TooLarge {
                    nx: self.nx,
                    ny: self.ny,
                });
            }
        }
        if !self.tau.is_finite() {
            return Err(LbmError::NonFinite("tau"));
        }
        if self.tau <= 0.5 {
            return Err(LbmError::InvalidTau(self.tau));
        }
        if let Some(w) = self.omega_minus {
            if !w.is_finite() {
                return Err(LbmError::NonFinite("omega_minus"));
            }
            if w <= 0.0 || w >= 2.0 {
                return Err(LbmError::InvalidOmegaMinus(w));
            }
        }
        if !self.body_force.iter().all(|v| v.is_finite()) {
            return Err(LbmError::NonFinite("body_force"));
        }
        let mach = self.force_mach_estimate();
        if !mach.is_finite() {
            return Err(LbmError::NonFinite("force Mach estimate"));
        }
        if mach > MAX_MACH {
            return Err(LbmError::MachTooHigh { mach });
        }
        Ok(())
    }
}

/// TRT antisymmetric rate giving `Lambda = (tau+ - 1/2)(tau- - 1/2)`.
pub fn magic_omega_minus(tau: f64, lambda: f64) -> f64 {
    1.0 / (0.5 + lambda / (tau - 0.5))
}

/// Macroscopic fields of one cell.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Macro {
    pub rho: f64,
    pub ux: f64,
    pub uy: f64,
}

/// Second-order D2Q9 equilibrium populations.
#[inline]
pub fn equilibrium(rho: f64, u: [f64; 2]) -> [f64; Q] {
    let ux = u[0];
    let uy = u[1];
    let usq = 1.5 * (ux * ux + uy * uy);
    let base = 1.0 - usq;
    let r0 = (4.0 / 9.0) * rho;
    let r1 = (1.0 / 9.0) * rho;
    let r5 = (1.0 / 36.0) * rho;

    let cu5 = ux + uy;
    let cu6 = uy - ux;

    let e1_p = base + 4.5 * ux * ux;
    let e1_m = 3.0 * ux;
    let e2_p = base + 4.5 * uy * uy;
    let e2_m = 3.0 * uy;
    let e5_p = base + 4.5 * cu5 * cu5;
    let e5_m = 3.0 * cu5;
    let e6_p = base + 4.5 * cu6 * cu6;
    let e6_m = 3.0 * cu6;

    [
        r0 * base,
        r1 * (e1_p + e1_m),
        r1 * (e2_p + e2_m),
        r1 * (e1_p - e1_m),
        r1 * (e2_p - e2_m),
        r5 * (e5_p + e5_m),
        r5 * (e6_p + e6_m),
        r5 * (e5_p - e5_m),
        r5 * (e6_p - e6_m),
    ]
}

/// Density and Guo-corrected velocity `u = (sum f c + F/2) / rho`.
///
/// Returns `None` if the density is not strictly positive or anything is
/// non-finite.
#[inline]
pub fn moments(f: &[f64; Q], force: [f64; 2]) -> Option<Macro> {
    let s13 = f[1] + f[3];
    let s24 = f[2] + f[4];
    let s57 = f[5] + f[7];
    let s68 = f[6] + f[8];
    let rho = f[0] + s13 + s24 + s57 + s68;
    if !(rho.is_finite() && rho > 0.0) {
        return None;
    }
    let d13 = f[1] - f[3];
    let d24 = f[2] - f[4];
    let d57 = f[5] - f[7];
    let d68 = f[6] - f[8];
    let inv_rho = 1.0 / rho;
    let ux = (d13 + d57 - d68 + 0.5 * force[0]) * inv_rho;
    let uy = (d24 + d57 + d68 + 0.5 * force[1]) * inv_rho;
    if !(ux.is_finite() && uy.is_finite()) {
        return None;
    }
    Some(Macro { rho, ux, uy })
}

/// One TRT collision (BGK when `omega_plus == omega_minus`) with Guo forcing.
///
/// Returns `None` if the cell density is not strictly positive or a value is
/// non-finite.
#[inline]
pub fn collide(
    f: &[f64; Q],
    omega_plus: f64,
    omega_minus: f64,
    force: [f64; 2],
) -> Option<[f64; Q]> {
    let s13 = f[1] + f[3];
    let s24 = f[2] + f[4];
    let s57 = f[5] + f[7];
    let s68 = f[6] + f[8];
    let rho = f[0] + s13 + s24 + s57 + s68;
    if !(rho.is_finite() && rho > 0.0) {
        return None;
    }
    let d13 = f[1] - f[3];
    let d24 = f[2] - f[4];
    let d57 = f[5] - f[7];
    let d68 = f[6] - f[8];
    let inv_rho = 1.0 / rho;
    let fx = force[0];
    let fy = force[1];
    let ux = (d13 + d57 - d68 + 0.5 * fx) * inv_rho;
    let uy = (d24 + d57 + d68 + 0.5 * fy) * inv_rho;
    if !(ux.is_finite() && uy.is_finite()) {
        return None;
    }

    let base = 1.0 - 1.5 * (ux * ux + uy * uy);
    let r0 = (4.0 / 9.0) * rho;
    let r1 = (1.0 / 9.0) * rho;
    let r5 = (1.0 / 36.0) * rho;

    let cu5 = ux + uy;
    let cu6 = uy - ux;

    let eq0 = r0 * base;
    let eq1_p = r1 * (base + 4.5 * ux * ux);
    let eq1_m = r1 * (3.0 * ux);
    let eq2_p = r1 * (base + 4.5 * uy * uy);
    let eq2_m = r1 * (3.0 * uy);
    let eq5_p = r5 * (base + 4.5 * cu5 * cu5);
    let eq5_m = r5 * (3.0 * cu5);
    let eq6_p = r5 * (base + 4.5 * cu6 * cu6);
    let eq6_m = r5 * (3.0 * cu6);

    let f1_p = 0.5 * s13;
    let f1_m = 0.5 * d13;
    let f2_p = 0.5 * s24;
    let f2_m = 0.5 * d24;
    let f5_p = 0.5 * s57;
    let f5_m = 0.5 * d57;
    let f6_p = 0.5 * s68;
    let f6_m = 0.5 * d68;

    let out = if fx == 0.0 && fy == 0.0 {
        let p1 = omega_plus * (f1_p - eq1_p);
        let m1 = omega_minus * (f1_m - eq1_m);
        let p2 = omega_plus * (f2_p - eq2_p);
        let m2 = omega_minus * (f2_m - eq2_m);
        let p5 = omega_plus * (f5_p - eq5_p);
        let m5 = omega_minus * (f5_m - eq5_m);
        let p6 = omega_plus * (f6_p - eq6_p);
        let m6 = omega_minus * (f6_m - eq6_m);
        [
            f[0] - omega_plus * (f[0] - eq0),
            f[1] - p1 - m1,
            f[2] - p2 - m2,
            f[3] - p1 + m1,
            f[4] - p2 + m2,
            f[5] - p5 - m5,
            f[6] - p6 - m6,
            f[7] - p5 + m5,
            f[8] - p6 + m6,
        ]
    } else {
        let sp = 1.0 - 0.5 * omega_plus;
        let sm = 1.0 - 0.5 * omega_minus;
        let u_dot_f = -3.0 * (ux * fx + uy * fy);
        let f5 = fx + fy;
        let f6 = fy - fx;

        let sp0 = sp * ((4.0 / 9.0) * u_dot_f);
        let sp1 = sp * ((1.0 / 9.0) * (u_dot_f + 9.0 * ux * fx));
        let sm1 = sm * ((1.0 / 9.0) * (3.0 * fx));
        let sp2 = sp * ((1.0 / 9.0) * (u_dot_f + 9.0 * uy * fy));
        let sm2 = sm * ((1.0 / 9.0) * (3.0 * fy));
        let sp5 = sp * ((1.0 / 36.0) * (u_dot_f + 9.0 * cu5 * f5));
        let sm5 = sm * ((1.0 / 36.0) * (3.0 * f5));
        let sp6 = sp * ((1.0 / 36.0) * (u_dot_f + 9.0 * cu6 * f6));
        let sm6 = sm * ((1.0 / 36.0) * (3.0 * f6));

        let p1 = omega_plus * (f1_p - eq1_p) - sp1;
        let m1 = omega_minus * (f1_m - eq1_m) - sm1;
        let p2 = omega_plus * (f2_p - eq2_p) - sp2;
        let m2 = omega_minus * (f2_m - eq2_m) - sm2;
        let p5 = omega_plus * (f5_p - eq5_p) - sp5;
        let m5 = omega_minus * (f5_m - eq5_m) - sm5;
        let p6 = omega_plus * (f6_p - eq6_p) - sp6;
        let m6 = omega_minus * (f6_m - eq6_m) - sm6;

        [
            f[0] - omega_plus * (f[0] - eq0) + sp0,
            f[1] - p1 - m1,
            f[2] - p2 - m2,
            f[3] - p1 + m1,
            f[4] - p2 + m2,
            f[5] - p5 - m5,
            f[6] - p6 - m6,
            f[7] - p5 + m5,
            f[8] - p6 + m6,
        ]
    };

    // `v * 0.0` is 0.0 for every finite f64 (never overflows) and NaN for ±Inf/NaN.
    let finite_check = out[0] * 0.0
        + out[1] * 0.0
        + out[2] * 0.0
        + out[3] * 0.0
        + out[4] * 0.0
        + out[5] * 0.0
        + out[6] * 0.0
        + out[7] * 0.0
        + out[8] * 0.0;
    if finite_check == 0.0 {
        Some(out)
    } else {
        None
    }
}

fn check_density(rho: f64) -> Result<(), LbmError> {
    if !rho.is_finite() {
        return Err(LbmError::NonFinite("density"));
    }
    if rho <= 0.0 {
        return Err(LbmError::InvalidDensity(rho));
    }
    Ok(())
}

fn check_velocity(u: [f64; 2]) -> Result<(), LbmError> {
    if !(u[0].is_finite() && u[1].is_finite()) {
        return Err(LbmError::NonFinite("velocity"));
    }
    let mach = u[0].hypot(u[1]) / CS2.sqrt();
    if mach > MAX_MACH {
        return Err(LbmError::MachTooHigh { mach });
    }
    Ok(())
}

/// Periodic neighbour coordinate along one axis.
fn wrap(coord: usize, delta: i32, len: usize) -> usize {
    match delta {
        1 => {
            if coord + 1 == len {
                0
            } else {
                coord + 1
            }
        }
        -1 => {
            if coord == 0 {
                len - 1
            } else {
                coord - 1
            }
        }
        _ => coord,
    }
}

/// D2Q9 lattice state.
///
/// Equality compares the configuration, populations, solid mask and step
/// counter; the internal streaming buffer is not part of the state.
#[derive(Debug, Clone)]
pub struct Lattice {
    cfg: LbmConfig,
    f: Vec<[f64; Q]>,
    solid: Vec<bool>,
    /// True for interior fluid cells (`0 < x < nx-1`, `0 < y < ny-1`) whose 8
    /// neighbours are all fluid, allowing branchless direct-offset streaming.
    fast_stream: Vec<bool>,
    scratch: Vec<[f64; Q]>,
    steps: u64,
}

impl PartialEq for Lattice {
    fn eq(&self, other: &Self) -> bool {
        self.cfg == other.cfg
            && self.f == other.f
            && self.solid == other.solid
            && self.steps == other.steps
    }
}

impl Lattice {
    /// Creates an all-fluid lattice at rest with unit density.
    pub fn new(cfg: LbmConfig) -> Result<Self, LbmError> {
        cfg.validate()?;
        let cells = cfg.nx * cfg.ny;
        let mut fast_stream = vec![false; cells];
        for y in 1..cfg.ny - 1 {
            let row = y * cfg.nx;
            for x in 1..cfg.nx - 1 {
                fast_stream[row + x] = true;
            }
        }
        let mut lattice = Self {
            cfg,
            f: vec![[0.0; Q]; cells],
            solid: vec![false; cells],
            fast_stream,
            scratch: vec![[0.0; Q]; cells],
            steps: 0,
        };
        lattice.init_equilibrium(1.0, [0.0, 0.0])?;
        Ok(lattice)
    }

    /// The validated configuration.
    pub fn config(&self) -> &LbmConfig {
        &self.cfg
    }

    /// Cells along x.
    pub fn nx(&self) -> usize {
        self.cfg.nx
    }

    /// Cells along y.
    pub fn ny(&self) -> usize {
        self.cfg.ny
    }

    /// Number of completed steps since the last full initialisation.
    pub fn steps(&self) -> u64 {
        self.steps
    }

    fn index(&self, x: usize, y: usize) -> Result<usize, LbmError> {
        if x >= self.cfg.nx || y >= self.cfg.ny {
            return Err(LbmError::OutOfBounds { x, y });
        }
        Ok(y * self.cfg.nx + x)
    }

    fn fluid_index(&self, x: usize, y: usize) -> Result<usize, LbmError> {
        let idx = self.index(x, y)?;
        if self.solid[idx] {
            return Err(LbmError::SolidCell { x, y });
        }
        Ok(idx)
    }

    /// Equilibrium populations whose Guo-corrected velocity equals `u`.
    ///
    /// Validates `rho`, `u`, the force-shifted equilibrium velocity and the
    /// resulting populations; a small `rho` with a body force can push the
    /// shifted velocity past [`MAX_MACH`] or overflow it.
    fn forced_equilibrium(&self, rho: f64, u: [f64; 2]) -> Result<[f64; Q], LbmError> {
        check_density(rho)?;
        check_velocity(u)?;
        let shift = [
            u[0] - 0.5 * self.cfg.body_force[0] / rho,
            u[1] - 0.5 * self.cfg.body_force[1] / rho,
        ];
        check_velocity(shift)?;
        let feq = equilibrium(rho, shift);
        if !feq.iter().all(|v| v.is_finite()) {
            return Err(LbmError::NonFinite("equilibrium populations"));
        }
        Ok(feq)
    }

    /// Marks a cell as a solid bounce-back obstacle; its populations are cleared.
    pub fn set_solid(&mut self, x: usize, y: usize) -> Result<(), LbmError> {
        let idx = self.index(x, y)?;
        self.solid[idx] = true;
        self.f[idx] = [0.0; Q];
        self.scratch[idx] = [0.0; Q];
        let nx = self.cfg.nx;
        let ny = self.cfg.ny;
        for dy in -1..=1 {
            for dx in -1..=1 {
                let xn = wrap(x, dx, nx);
                let yn = wrap(y, dy, ny);
                self.fast_stream[yn * nx + xn] = false;
            }
        }
        Ok(())
    }

    /// Whether a cell is solid.
    pub fn is_solid(&self, x: usize, y: usize) -> Result<bool, LbmError> {
        Ok(self.solid[self.index(x, y)?])
    }

    /// Number of fluid cells.
    pub fn fluid_cells(&self) -> usize {
        self.solid.iter().filter(|s| !**s).count()
    }

    /// Sets every fluid cell to the equilibrium with density `rho` and velocity
    /// `u`, and resets the step counter.
    pub fn init_equilibrium(&mut self, rho: f64, u: [f64; 2]) -> Result<(), LbmError> {
        let feq = self.forced_equilibrium(rho, u)?;
        for (cell, &solid) in self.f.iter_mut().zip(&self.solid) {
            *cell = if solid { [0.0; Q] } else { feq };
        }
        self.steps = 0;
        Ok(())
    }

    /// Sets one fluid cell to the equilibrium with density `rho` and velocity `u`.
    pub fn set_equilibrium(
        &mut self,
        x: usize,
        y: usize,
        rho: f64,
        u: [f64; 2],
    ) -> Result<(), LbmError> {
        let idx = self.fluid_index(x, y)?;
        self.f[idx] = self.forced_equilibrium(rho, u)?;
        Ok(())
    }

    /// Overwrites the populations of one fluid cell (e.g. restoring a checkpoint).
    pub fn set_populations(&mut self, x: usize, y: usize, f: [f64; Q]) -> Result<(), LbmError> {
        let idx = self.fluid_index(x, y)?;
        if !f.iter().all(|v| v.is_finite()) {
            return Err(LbmError::NonFinite("populations"));
        }
        self.f[idx] = f;
        Ok(())
    }

    /// Populations of one cell (all zero for solid cells).
    pub fn populations(&self, x: usize, y: usize) -> Result<[f64; Q], LbmError> {
        Ok(self.f[self.index(x, y)?])
    }

    /// Advances one fused collide-and-stream step.
    ///
    /// On failure the lattice is left exactly as it was before the call.
    pub fn step(&mut self) -> Result<(), LbmError> {
        let nx = self.cfg.nx;
        let ny = self.cfg.ny;
        let omega_plus = self.cfg.omega_plus();
        let omega_minus = self.cfg.effective_omega_minus();
        let force = self.cfg.body_force;
        let next_step = self.steps + 1;
        let diverged = |x, y| LbmError::Diverged {
            step: next_step,
            x,
            y,
        };

        let f = &self.f;
        let solid = &self.solid;
        let fast_stream = &self.fast_stream;
        let scratch = &mut self.scratch;

        for y in 0..ny {
            let row = y * nx;
            for x in 0..nx {
                let idx = row + x;
                if solid[idx] {
                    continue;
                }
                let post = collide(&f[idx], omega_plus, omega_minus, force)
                    .ok_or_else(|| diverged(x, y))?;
                if fast_stream[idx] {
                    scratch[idx][0] = post[0];
                    scratch[idx + 1][1] = post[1];
                    scratch[idx + nx][2] = post[2];
                    scratch[idx - 1][3] = post[3];
                    scratch[idx - nx][4] = post[4];
                    scratch[idx + nx + 1][5] = post[5];
                    scratch[idx + nx - 1][6] = post[6];
                    scratch[idx - nx - 1][7] = post[7];
                    scratch[idx - nx + 1][8] = post[8];
                } else {
                    scratch[idx][0] = post[0];
                    let xp = if x + 1 == nx { 0 } else { x + 1 };
                    let xm = if x == 0 { nx - 1 } else { x - 1 };
                    let yp = if y + 1 == ny { 0 } else { y + 1 } * nx;
                    let ym = if y == 0 { ny - 1 } else { y - 1 } * nx;
                    let nbs = [
                        (row + xp, 1, 3),
                        (yp + x, 2, 4),
                        (row + xm, 3, 1),
                        (ym + x, 4, 2),
                        (yp + xp, 5, 7),
                        (yp + xm, 6, 8),
                        (ym + xm, 7, 5),
                        (ym + xp, 8, 6),
                    ];
                    for (n, dir, opp) in nbs {
                        let val = post[dir];
                        if solid[n] {
                            scratch[idx][opp] = val;
                        } else {
                            scratch[n][dir] = val;
                        }
                    }
                }
            }
        }

        for y in 0..ny {
            let row = y * nx;
            for x in 0..nx {
                let idx = row + x;
                if solid[idx] {
                    continue;
                }
                let cell = &scratch[idx];
                let rho = cell[0]
                    + cell[1]
                    + cell[2]
                    + cell[3]
                    + cell[4]
                    + cell[5]
                    + cell[6]
                    + cell[7]
                    + cell[8];
                // Any NaN or ±Inf entry makes `rho` non-finite.
                if !(rho.is_finite() && rho > 0.0) {
                    return Err(diverged(x, y));
                }
            }
        }

        std::mem::swap(&mut self.f, &mut self.scratch);
        self.steps += 1;
        Ok(())
    }

    /// Advances `n` steps, stopping at the first failure.
    pub fn run(&mut self, n: u64) -> Result<(), LbmError> {
        for _ in 0..n {
            self.step()?;
        }
        Ok(())
    }

    /// Imposes a Zou-He velocity inlet `u` on the fluid cells of column `x = 0`.
    ///
    /// Call after [`Lattice::step`]; it replaces the populations that streamed
    /// in across the periodic seam. The forcing term is not included in the
    /// boundary closure. Fails closed without modifying the lattice.
    pub fn apply_zou_he_velocity_inlet(&mut self, u: [f64; 2]) -> Result<(), LbmError> {
        check_velocity(u)?;
        let nx = self.cfg.nx;
        let mut updates = Vec::with_capacity(self.cfg.ny);
        for y in 0..self.cfg.ny {
            let idx = y * nx;
            if self.solid[idx] {
                continue;
            }
            let mut f = self.f[idx];
            let rho = (f[0] + f[2] + f[4] + 2.0 * (f[3] + f[6] + f[7])) / (1.0 - u[0]);
            if !(rho.is_finite() && rho > 0.0) {
                return Err(LbmError::Diverged {
                    step: self.steps,
                    x: 0,
                    y,
                });
            }
            let half_diff = 0.5 * (f[2] - f[4]);
            f[1] = f[3] + 2.0 / 3.0 * rho * u[0];
            f[5] = f[7] - half_diff + rho * u[0] / 6.0 + 0.5 * rho * u[1];
            f[8] = f[6] + half_diff + rho * u[0] / 6.0 - 0.5 * rho * u[1];
            if !f.iter().all(|v| v.is_finite()) {
                return Err(LbmError::Diverged {
                    step: self.steps,
                    x: 0,
                    y,
                });
            }
            updates.push((idx, f));
        }
        for (idx, f) in updates {
            self.f[idx] = f;
        }
        Ok(())
    }

    /// Imposes a Zou-He pressure (density) outlet `rho` with zero transverse
    /// velocity on the fluid cells of column `x = nx - 1`.
    ///
    /// Call after [`Lattice::step`]. Fails closed without modifying the lattice.
    pub fn apply_zou_he_pressure_outlet(&mut self, rho: f64) -> Result<(), LbmError> {
        check_density(rho)?;
        let nx = self.cfg.nx;
        let x = nx - 1;
        let mut updates = Vec::with_capacity(self.cfg.ny);
        for y in 0..self.cfg.ny {
            let idx = y * nx + x;
            if self.solid[idx] {
                continue;
            }
            let mut f = self.f[idx];
            let ux = -1.0 + (f[0] + f[2] + f[4] + 2.0 * (f[1] + f[5] + f[8])) / rho;
            if !ux.is_finite() {
                return Err(LbmError::Diverged {
                    step: self.steps,
                    x,
                    y,
                });
            }
            let half_diff = 0.5 * (f[2] - f[4]);
            f[3] = f[1] - 2.0 / 3.0 * rho * ux;
            f[7] = f[5] + half_diff - rho * ux / 6.0;
            f[6] = f[8] - half_diff - rho * ux / 6.0;
            if !f.iter().all(|v| v.is_finite()) {
                return Err(LbmError::Diverged {
                    step: self.steps,
                    x,
                    y,
                });
            }
            updates.push((idx, f));
        }
        for (idx, f) in updates {
            self.f[idx] = f;
        }
        Ok(())
    }

    /// Macroscopic density and velocity of a cell; solid cells report zeros.
    pub fn macroscopic(&self, x: usize, y: usize) -> Result<Macro, LbmError> {
        let idx = self.index(x, y)?;
        if self.solid[idx] {
            return Ok(Macro {
                rho: 0.0,
                ux: 0.0,
                uy: 0.0,
            });
        }
        moments(&self.f[idx], self.cfg.body_force).ok_or(LbmError::Diverged {
            step: self.steps,
            x,
            y,
        })
    }

    /// Sum of the densities of all fluid cells.
    pub fn total_mass(&self) -> f64 {
        let mut mass = 0.0;
        for (cell, &solid) in self.f.iter().zip(&self.solid) {
            if !solid {
                mass += cell.iter().sum::<f64>();
            }
        }
        mass
    }

    /// Sum of the Guo-corrected momentum `rho u = sum f c + F/2` over fluid cells.
    pub fn total_momentum(&self) -> [f64; 2] {
        let mut p = [0.0, 0.0];
        for (cell, &solid) in self.f.iter().zip(&self.solid) {
            if solid {
                continue;
            }
            for (i, &fi) in cell.iter().enumerate() {
                p[0] += fi * f64::from(VELOCITIES[i][0]);
                p[1] += fi * f64::from(VELOCITIES[i][1]);
            }
            p[0] += 0.5 * self.cfg.body_force[0];
            p[1] += 0.5 * self.cfg.body_force[1];
        }
        p
    }

    /// Row-major velocity field (`index = y * nx + x`); solid cells and cells
    /// without a valid density report zero velocity.
    pub fn velocity_field(&self) -> Vec<[f64; 2]> {
        self.f
            .iter()
            .zip(&self.solid)
            .map(|(cell, &solid)| {
                if solid {
                    return [0.0, 0.0];
                }
                moments(cell, self.cfg.body_force).map_or([0.0, 0.0], |m| [m.ux, m.uy])
            })
            .collect()
    }

    /// Total kinetic energy `sum rho |u|^2 / 2` over fluid cells.
    pub fn kinetic_energy(&self) -> f64 {
        let mut energy = 0.0;
        for (cell, &solid) in self.f.iter().zip(&self.solid) {
            if solid {
                continue;
            }
            if let Some(m) = moments(cell, self.cfg.body_force) {
                energy += 0.5 * m.rho * (m.ux * m.ux + m.uy * m.uy);
            }
        }
        energy
    }

    /// FNV-1a hash of the solid mask and the bit patterns of all populations.
    pub fn state_hash(&self) -> u64 {
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut feed = |bytes: &[u8]| {
            for &b in bytes {
                hash ^= u64::from(b);
                hash = hash.wrapping_mul(PRIME);
            }
        };
        for (cell, &solid) in self.f.iter().zip(&self.solid) {
            feed(&[u8::from(solid)]);
            for v in cell {
                feed(&v.to_bits().to_le_bytes());
            }
        }
        hash
    }
}
