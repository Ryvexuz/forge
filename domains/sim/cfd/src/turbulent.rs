//! Coupled 2D incompressible eddy-viscosity Navier-Stokes solver on the staggered MAC grid.
//!
//! The layout matches [`crate::MacCavity`]. `u` lives on vertical faces `(nx + 1) x ny`,
//! `v` on horizontal faces `nx x (ny + 1)`, and pressure, `k`, `epsilon` and `nu_t` at the
//! `nx x ny` cell centers. One explicit step:
//!
//! 1. Momentum predictor. Advection uses the same shared-face flux with 20% donor-cell
//!    dissipation as `MacCavity`. Diffusion is the divergence of the deviatoric stress
//!    `2 (nu + nu_t) S_ij`, so a spatially varying eddy viscosity enters in conservative
//!    form. Normal stresses use the cell-center viscosity and shear stresses use the mean
//!    viscosity of the fluid cells around each cell corner. With uniform viscosity and a
//!    discretely divergence-free field the operator equals the MAC Laplacian.
//! 2. Projection. The pressure Poisson equation is assembled over the fluid cells as a
//!    sparse symmetric positive definite [`CsrMatrix`] and solved with a sparse Cholesky
//!    factor, computed once per geometry. Fluid regions without an outflow boundary have a
//!    pure Neumann problem; one cell per such region is fixed at zero pressure. The
//!    projected cell divergence is therefore at round-off level.
//! 3. Standard k-epsilon transport (`C_mu = 0.09`, `C_1 = 1.44`, `C_2 = 1.92`,
//!    `sigma_k = 1.0`, `sigma_eps = 1.3`) with first-order upwind advection, explicit
//!    diffusion with `nu + nu_t / sigma`, explicit production `P_k = nu_t S^2` and implicit
//!    sinks (`eps / k` and `C_2 eps / k` divide the explicit update). Under the time-step
//!    bound checked by [`TurbulentFlow::step`] the explicit part is a convex combination of
//!    non-negative values, so `k` and `epsilon` stay positive; the floors only guard
//!    against underflow.
//!
//! Wall treatment: no-slip by reflected ghost velocities (as in `MacCavity`), zero normal
//! gradient of `k` and `epsilon` at walls and obstacle faces, and in every fluid cell next
//! to a wall `epsilon` is set to its local-equilibrium value
//! `C_mu^(3/4) k^(3/2) / (kappa y_p)`, where `y_p` is the half-cell distance to the wall.
//! By default no log-law velocity wall function is applied.
//!
//! Opt-in wall function: [`TurbulentFlow::with_wall_treatment`] with
//! [`WallTreatment::LaunderSpalding`] replaces the reflected-ghost shear stress at every
//! wall corner of a tangential velocity face (bottom and top walls, closed side walls and
//! obstacle faces; never the open inflow/outflow boundaries) by the log-law stress of
//! [`crate::wall`], adds the effective wall viscosity to the time-step bound and uses the
//! log-law equilibrium production of `k` in wall-adjacent cells.
//!
//! Obstacles are a boolean cell mask. Every face touching a solid cell has zero normal
//! velocity and is never updated.

use std::fmt;

use numerics::dense::DVector;
use numerics::sparse::{CsrMatrix, SparseCholeskyFactor};

use crate::solver::{CfdError, DEFAULT_UPWIND, KEpsilonState, blended_flux};
use crate::wall::{WallDiagnostics, WallFunctionParams, WallPointInput, WallSample, WallTreatment};

/// Left/right (x-direction) boundary treatment. Bottom and top are always no-slip walls.
#[derive(Debug, Clone, PartialEq)]
pub enum XBoundary {
    /// Stationary no-slip, impermeable walls.
    Walls,
    /// Periodic in x.
    Periodic,
    /// Prescribed inflow `u` at `x = 0` (one value per cell row, `v = 0`) and a zero-gradient
    /// outflow at `x = lx` with pressure fixed to zero on the outflow face.
    InflowOutflow { inflow_u: Vec<f64> },
}

/// Domain boundary set.
#[derive(Debug, Clone, PartialEq)]
pub struct FlowBoundary {
    pub x: XBoundary,
    /// Tangential speed of the top wall (`y = ly`). The bottom wall is stationary.
    pub lid_speed: f64,
}

impl FlowBoundary {
    /// Lid-driven cavity: walls everywhere, the top wall moves at `lid_speed`.
    #[must_use]
    pub fn cavity(lid_speed: f64) -> Self {
        Self {
            x: XBoundary::Walls,
            lid_speed,
        }
    }

    /// Plane channel, periodic in x, with stationary top and bottom walls.
    #[must_use]
    pub fn periodic_channel() -> Self {
        Self {
            x: XBoundary::Periodic,
            lid_speed: 0.0,
        }
    }

    /// Plane channel with prescribed inflow and zero-gradient outflow.
    #[must_use]
    pub fn inflow_outflow(inflow_u: Vec<f64>) -> Self {
        Self {
            x: XBoundary::InflowOutflow { inflow_u },
            lid_speed: 0.0,
        }
    }
}

/// Field k-epsilon model parameters.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KEpsilonParams {
    pub c_mu: f64,
    pub c_1: f64,
    pub c_2: f64,
    pub sigma_k: f64,
    pub sigma_eps: f64,
    /// Von Karman constant used by the near-wall `epsilon` value.
    pub kappa: f64,
    /// Initial `k` in every fluid cell; also the Dirichlet inflow value.
    pub initial_k: f64,
    /// Initial `epsilon` in every fluid cell; also the Dirichlet inflow value.
    pub initial_eps: f64,
    /// Underflow guard for `k`.
    pub k_floor: f64,
    /// Underflow guard for `epsilon`.
    pub eps_floor: f64,
    /// Upper bound `nu_t <= max_viscosity_ratio * nu`.
    pub max_viscosity_ratio: f64,
}

impl Default for KEpsilonParams {
    fn default() -> Self {
        Self::from_intensity(1.0, 0.05, 0.07)
    }
}

impl KEpsilonParams {
    /// Standard constants with `k = 1.5 (I u_ref)^2` and
    /// `epsilon = C_mu^(3/4) k^(3/2) / length_scale`.
    #[must_use]
    pub fn from_intensity(u_ref: f64, intensity: f64, length_scale: f64) -> Self {
        let c_mu = KEpsilonState::C_MU;
        let k = 1.5 * (intensity * u_ref).powi(2);
        Self {
            c_mu,
            c_1: KEpsilonState::C_1,
            c_2: KEpsilonState::C_2,
            sigma_k: 1.0,
            sigma_eps: 1.3,
            kappa: 0.41,
            initial_k: k,
            initial_eps: c_mu.powf(0.75) * k.powf(1.5) / length_scale,
            k_floor: 1e-14,
            eps_floor: 1e-14,
            max_viscosity_ratio: 1e5,
        }
    }

    fn validate(&self) -> Result<(), CfdError> {
        let all = [
            self.c_mu,
            self.c_1,
            self.c_2,
            self.sigma_k,
            self.sigma_eps,
            self.kappa,
            self.initial_k,
            self.initial_eps,
            self.k_floor,
            self.eps_floor,
            self.max_viscosity_ratio,
        ];
        if all.iter().any(|x| !x.is_finite() || *x <= 0.0)
            || self.initial_k < self.k_floor
            || self.initial_eps < self.eps_floor
        {
            return Err(CfdError::InvalidPhysics(
                "k-epsilon parameters must be positive finite and above their floors",
            ));
        }
        Ok(())
    }

    fn eddy_viscosity(&self, k: f64, eps: f64, nu: f64) -> f64 {
        (self.c_mu * k * k / eps).min(self.max_viscosity_ratio * nu)
    }
}

/// Turbulence closure. `Laminar` forces `nu_t = 0` everywhere.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TurbulenceModel {
    Laminar,
    KEpsilon(KEpsilonParams),
}

/// Problem definition for [`TurbulentFlow::new`].
#[derive(Debug, Clone, PartialEq)]
pub struct TurbulentFlowConfig {
    pub nx: usize,
    pub ny: usize,
    pub lx: f64,
    pub ly: f64,
    /// Molecular kinematic viscosity.
    pub nu: f64,
    pub boundary: FlowBoundary,
    pub turbulence: TurbulenceModel,
    /// Uniform body force per unit mass `(f_x, f_y)`, e.g. a mean pressure gradient.
    pub body_force: [f64; 2],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Face {
    Active,
    Blocked,
    Inflow,
    Outflow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum XMode {
    Walls,
    Periodic,
    Open,
}

#[derive(Debug, Clone, Copy)]
enum Ghost {
    Reflect,
    Copy,
}

/// Grid topology: mask, face kinds and ghost rules.
#[derive(Debug, Clone)]
struct Grid {
    nx: usize,
    ny: usize,
    dx: f64,
    dy: f64,
    mode: XMode,
    lid: f64,
    solid: Vec<bool>,
    u_face: Vec<Face>,
    v_face: Vec<Face>,
}

impl Grid {
    fn ni(&self) -> isize {
        self.nx as isize
    }

    fn nj(&self) -> isize {
        self.ny as isize
    }

    /// Walls and the mask count as solid. Open inflow/outflow boundaries do not.
    fn cell_solid(&self, i: isize, j: isize) -> bool {
        if j < 0 || j >= self.nj() {
            return true;
        }
        let i = match self.mode {
            XMode::Periodic => i.rem_euclid(self.ni()),
            XMode::Walls if i < 0 || i >= self.ni() => return true,
            XMode::Open if i < 0 || i >= self.ni() => return false,
            _ => i,
        };
        self.solid[j as usize * self.nx + i as usize]
    }

    /// Index of an in-domain fluid cell (periodic wrap applied).
    fn fluid(&self, i: isize, j: isize) -> Option<usize> {
        if j < 0 || j >= self.nj() {
            return None;
        }
        let i = if self.mode == XMode::Periodic {
            i.rem_euclid(self.ni())
        } else if i < 0 || i >= self.ni() {
            return None;
        } else {
            i
        };
        let idx = j as usize * self.nx + i as usize;
        (!self.solid[idx]).then_some(idx)
    }

    fn u_idx(&self, i: isize, j: isize) -> usize {
        let col = if self.mode == XMode::Periodic {
            i.rem_euclid(self.ni()) as usize
        } else {
            i as usize
        };
        j as usize * (self.nx + 1) + col
    }

    fn v_idx(&self, i: isize, j: isize) -> usize {
        let col = if self.mode == XMode::Periodic {
            i.rem_euclid(self.ni()) as usize
        } else {
            i as usize
        };
        j as usize * self.nx + col
    }

    fn u_kind(&self, i: isize, j: isize) -> Face {
        self.u_face[self.u_idx(i, j)]
    }

    /// A `u` row outside the domain or fully inside solid acts as a reflected ghost.
    fn u_ghost(&self, i: isize, j: isize) -> bool {
        j < 0 || j >= self.nj() || (self.cell_solid(i - 1, j) && self.cell_solid(i, j))
    }

    fn wall_speed(&self, j: isize) -> f64 {
        if j >= self.nj() { self.lid } else { 0.0 }
    }

    fn v_ghost(&self, i: isize, j: isize) -> Option<Ghost> {
        if self.mode != XMode::Periodic && (i < 0 || i >= self.ni()) {
            return Some(if self.mode == XMode::Open && i >= self.ni() {
                Ghost::Copy
            } else {
                Ghost::Reflect
            });
        }
        (self.cell_solid(i, j - 1) && self.cell_solid(i, j)).then_some(Ghost::Reflect)
    }

    fn u_at(&self, u: &[f64], i: isize, j: isize) -> f64 {
        u[self.u_idx(i, j)]
    }

    fn v_at(&self, v: &[f64], i: isize, j: isize) -> f64 {
        v[self.v_idx(i, j)]
    }

    /// `u` neighbor in y, replaced by a no-slip ghost reflected about `mirror`.
    fn u_nb(&self, u: &[f64], i: isize, j: isize, mirror: f64) -> f64 {
        if self.u_ghost(i, j) {
            2.0 * self.wall_speed(j) - mirror
        } else {
            self.u_at(u, i, j)
        }
    }

    /// `v` neighbor in x, replaced by a no-slip (or zero-gradient outflow) ghost.
    fn v_nb(&self, v: &[f64], i: isize, j: isize, mirror: f64) -> f64 {
        match self.v_ghost(i, j) {
            Some(Ghost::Reflect) => -mirror,
            Some(Ghost::Copy) => mirror,
            None => self.v_at(v, i, j),
        }
    }

    /// `du/dy` at cell corner `(ci, cj)` (node at `x = ci dx`, `y = cj dy`).
    fn dudy(&self, u: &[f64], ci: isize, cj: isize) -> f64 {
        let (lo, hi) = (cj - 1, cj);
        match (self.u_ghost(ci, lo), self.u_ghost(ci, hi)) {
            (false, false) => (self.u_at(u, ci, hi) - self.u_at(u, ci, lo)) / self.dy,
            (true, false) => {
                let uh = self.u_at(u, ci, hi);
                (uh - self.u_nb(u, ci, lo, uh)) / self.dy
            }
            (false, true) => {
                let ul = self.u_at(u, ci, lo);
                (self.u_nb(u, ci, hi, ul) - ul) / self.dy
            }
            (true, true) => 0.0,
        }
    }

    /// `dv/dx` at cell corner `(ci, cj)`.
    fn dvdx(&self, v: &[f64], ci: isize, cj: isize) -> f64 {
        let (lo, hi) = (ci - 1, ci);
        match (
            self.v_ghost(lo, cj).is_some(),
            self.v_ghost(hi, cj).is_some(),
        ) {
            (false, false) => (self.v_at(v, hi, cj) - self.v_at(v, lo, cj)) / self.dx,
            (true, false) => {
                let vh = self.v_at(v, hi, cj);
                (vh - self.v_nb(v, lo, cj, vh)) / self.dx
            }
            (false, true) => {
                let vl = self.v_at(v, lo, cj);
                (self.v_nb(v, hi, cj, vl) - vl) / self.dx
            }
            (true, true) => 0.0,
        }
    }

    /// Engineering shear rate `du/dy + dv/dx` at a corner.
    fn shear(&self, u: &[f64], v: &[f64], ci: isize, cj: isize) -> f64 {
        self.dudy(u, ci, cj) + self.dvdx(v, ci, cj)
    }

    /// Mean `nu_t` of the fluid cells sharing a corner (zero if none).
    fn corner_nu_t(&self, nu_t: &[f64], ci: isize, cj: isize) -> f64 {
        let mut sum = 0.0;
        let mut n = 0.0;
        for (i, j) in [(ci - 1, cj - 1), (ci, cj - 1), (ci - 1, cj), (ci, cj)] {
            if let Some(c) = self.fluid(i, j) {
                sum += nu_t[c];
                n += 1.0;
            }
        }
        if n > 0.0 { sum / n } else { 0.0 }
    }

    fn divergence(&self, u: &[f64], v: &[f64], i: isize, j: isize) -> f64 {
        (self.u_at(u, i + 1, j) - self.u_at(u, i, j)) / self.dx
            + (self.v_at(v, i, j + 1) - self.v_at(v, i, j)) / self.dy
    }

    /// `S^2 = 2 S_ij S_ij` at a cell center; corner shear squared is averaged.
    fn strain_sq(&self, u: &[f64], v: &[f64], i: isize, j: isize) -> f64 {
        let dudx = (self.u_at(u, i + 1, j) - self.u_at(u, i, j)) / self.dx;
        let dvdy = (self.v_at(v, i, j + 1) - self.v_at(v, i, j)) / self.dy;
        let shear_sq: f64 = [(i, j), (i + 1, j), (i, j + 1), (i + 1, j + 1)]
            .iter()
            .map(|&(ci, cj)| self.shear(u, v, ci, cj).powi(2))
            .sum();
        2.0 * (dudx * dudx + dvdy * dvdy) + 0.25 * shear_sq
    }

    /// Pressure-coupling faces of a fluid cell: `(face kind, neighbor cell, 1/h^2)`.
    fn pressure_faces(&self, i: isize, j: isize) -> [(Face, Option<usize>, f64); 4] {
        let (ax, ay) = (self.dx.powi(-2), self.dy.powi(-2));
        let v_kind = |vj: isize| self.v_face[self.v_idx(i, vj)];
        [
            (self.u_kind(i + 1, j), self.fluid(i + 1, j), ax),
            (self.u_kind(i, j), self.fluid(i - 1, j), ax),
            (v_kind(j + 1), self.fluid(i, j + 1), ay),
            (v_kind(j), self.fluid(i, j - 1), ay),
        ]
    }

    /// Wall corner of the `u` equation: `Some((face row, sign))` when exactly one of the
    /// rows `cj - 1` and `cj` is a reflected ghost row. `sign` is `+1` for a wall below
    /// the face and `-1` for a wall above it.
    fn u_wall_corner(&self, ci: isize, cj: isize) -> Option<(isize, f64)> {
        match (self.u_ghost(ci, cj - 1), self.u_ghost(ci, cj)) {
            (true, false) => Some((cj, 1.0)),
            (false, true) => Some((cj - 1, -1.0)),
            _ => None,
        }
    }

    /// Wall corner of the `v` equation: `Some((face column, sign))` when exactly one of the
    /// columns `ci - 1` and `ci` is solid next to the corner. `sign` is `+1` for a wall to
    /// the left. Uses [`Self::cell_solid`], so open inflow/outflow boundaries (which
    /// [`Self::v_ghost`] reflects or copies) are never walls.
    fn v_wall_corner(&self, ci: isize, cj: isize) -> Option<(isize, f64)> {
        let solid_col = |i: isize| self.cell_solid(i, cj - 1) && self.cell_solid(i, cj);
        match (solid_col(ci - 1), solid_col(ci)) {
            (true, false) => Some((ci, 1.0)),
            (false, true) => Some((ci - 1, -1.0)),
            _ => None,
        }
    }

    /// Distance from a fluid cell center to the nearest adjacent wall or solid face.
    fn wall_distance(&self, i: isize, j: isize) -> Option<f64> {
        let mut d: Option<f64> = None;
        for (di, dj, h) in [
            (1, 0, 0.5 * self.dx),
            (-1, 0, 0.5 * self.dx),
            (0, 1, 0.5 * self.dy),
            (0, -1, 0.5 * self.dy),
        ] {
            if self.cell_solid(i + di, j + dj) {
                d = Some(d.map_or(h, |x| x.min(h)));
            }
        }
        d
    }
}

/// Sparse pressure system over fluid cells, factorized once per geometry.
struct Pressure {
    /// Fluid cell -> unknown. `None` for solid cells and the zero-pressure reference cells.
    unknown: Vec<Option<usize>>,
    factor: SparseCholeskyFactor,
}

impl Pressure {
    fn new(g: &Grid) -> Result<Self, CfdError> {
        let cells = g.nx * g.ny;
        // Label connected fluid regions and fix one reference cell in each region
        // without a Dirichlet (outflow) face.
        let mut region = vec![usize::MAX; cells];
        let mut pinned = vec![false; cells];
        let mut stack = Vec::new();
        let mut members = Vec::new();
        for seed in 0..cells {
            if g.solid[seed] || region[seed] != usize::MAX {
                continue;
            }
            region[seed] = seed;
            stack.push(seed);
            members.clear();
            let (mut outflow, mut inflow) = (false, false);
            while let Some(c) = stack.pop() {
                members.push(c);
                let (i, j) = ((c % g.nx) as isize, (c / g.nx) as isize);
                for (face, nb, _) in g.pressure_faces(i, j) {
                    match (face, nb) {
                        (Face::Active, Some(n)) if region[n] == usize::MAX => {
                            region[n] = seed;
                            stack.push(n);
                        }
                        (Face::Outflow, _) => outflow = true,
                        (Face::Inflow, _) => inflow = true,
                        _ => {}
                    }
                }
            }
            if !outflow {
                if inflow {
                    return Err(CfdError::InvalidPhysics(
                        "fluid region with inflow has no outflow",
                    ));
                }
                pinned[members.iter().copied().min().unwrap_or(seed)] = true;
            }
        }
        let mut unknown = vec![None; cells];
        let mut n = 0;
        for c in 0..cells {
            if !g.solid[c] && !pinned[c] {
                unknown[c] = Some(n);
                n += 1;
            }
        }
        let mut triplets = Vec::with_capacity(5 * n);
        for c in 0..cells {
            let Some(row) = unknown[c] else { continue };
            let (i, j) = ((c % g.nx) as isize, (c / g.nx) as isize);
            let mut diag = 0.0;
            for (face, nb, a) in g.pressure_faces(i, j) {
                match (face, nb) {
                    (Face::Active, Some(nb)) => {
                        diag += a;
                        if let Some(col) = unknown[nb] {
                            triplets.push((row, col, -a));
                        }
                    }
                    // p = 0 on the outflow face, half a cell from the center.
                    (Face::Outflow, _) => diag += 2.0 * a,
                    _ => {}
                }
            }
            triplets.push((row, row, diag));
        }
        let matrix = CsrMatrix::from_triplets(n, n, &triplets)
            .map_err(|_| CfdError::InvalidPhysics("pressure matrix assembly failed"))?;
        let factor = SparseCholeskyFactor::factorize(&matrix)
            .map_err(|_| CfdError::InvalidPhysics("pressure matrix factorization failed"))?;
        Ok(Self { unknown, factor })
    }
}

/// `(k, epsilon, nu_t)` cell fields.
type KEpsFields = (Vec<f64>, Vec<f64>, Vec<f64>);

/// Candidate mutable fields produced by a single explicit flow step (or the displaced
/// previous fields retained for atomic rollback if a coupled stage fails).
pub(crate) struct FlowStepFields {
    u: Vec<f64>,
    v: Vec<f64>,
    p: Vec<f64>,
    turbulence: Option<KEpsFields>,
}

/// A wall corner where the momentum predictor sets the tangential shear stress.
#[derive(Debug, Clone, Copy)]
struct WallSite {
    /// `tau_xy` at the corner equals `sign * tau_w(u_rel)`.
    sign: f64,
    /// Corner indices.
    ci: isize,
    cj: isize,
    /// `true` for a horizontal wall (`u` equation), `false` for a vertical wall.
    horizontal: bool,
    length: f64,
    input: WallPointInput,
}

/// Coupled eddy-viscosity Navier-Stokes state.
pub struct TurbulentFlow {
    grid: Grid,
    lx: f64,
    ly: f64,
    nu: f64,
    turbulence: TurbulenceModel,
    body_force: [f64; 2],
    u: Vec<f64>,
    v: Vec<f64>,
    p: Vec<f64>,
    k: Vec<f64>,
    eps: Vec<f64>,
    nu_t: Vec<f64>,
    pressure: Pressure,
    wall: WallTreatment,
    /// `y+_crit` of the active wall function (unused for `NoSlip`).
    wall_crit: f64,
    /// Share of donor-cell dissipation in the momentum flux.
    upwind: f64,
}

impl fmt::Debug for TurbulentFlow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurbulentFlow")
            .field("nx", &self.grid.nx)
            .field("ny", &self.grid.ny)
            .field("lx", &self.lx)
            .field("ly", &self.ly)
            .field("nu", &self.nu)
            .field("turbulence", &self.turbulence)
            .field("wall", &self.wall)
            .finish_non_exhaustive()
    }
}

/// Cells whose centers lie in `[x0, x1] x [y0, y1]`, row-major `nx x ny`.
#[must_use]
pub fn rectangle_mask(
    nx: usize,
    ny: usize,
    lx: f64,
    ly: f64,
    x: [f64; 2],
    y: [f64; 2],
) -> Vec<bool> {
    let (dx, dy) = (lx / nx as f64, ly / ny as f64);
    (0..nx * ny)
        .map(|c| {
            let xc = ((c % nx) as f64 + 0.5) * dx;
            let yc = ((c / nx) as f64 + 0.5) * dy;
            (x[0]..=x[1]).contains(&xc) && (y[0]..=y[1]).contains(&yc)
        })
        .collect()
}

impl TurbulentFlow {
    /// Build the solver. `solid` is a row-major `nx x ny` obstacle mask (`true` = solid).
    pub fn new(config: TurbulentFlowConfig, solid: Vec<bool>) -> Result<Self, CfdError> {
        let TurbulentFlowConfig {
            nx,
            ny,
            lx,
            ly,
            nu,
            boundary,
            turbulence,
            body_force,
        } = config;
        let cells = nx.checked_mul(ny).ok_or(CfdError::InvalidGrid)?;
        let u_len = cells.checked_add(ny).ok_or(CfdError::InvalidGrid)?;
        let v_len = cells.checked_add(nx).ok_or(CfdError::InvalidGrid)?;
        if nx < 4 || ny < 4 || u_len.max(v_len) > isize::MAX as usize / size_of::<f64>() {
            return Err(CfdError::InvalidGrid);
        }
        if [lx, ly, nu].iter().any(|x| !x.is_finite() || *x <= 0.0)
            || !boundary.lid_speed.is_finite()
            || body_force.iter().any(|x| !x.is_finite())
        {
            return Err(CfdError::InvalidPhysics(
                "domain and viscosity must be positive finite; lid speed and body force finite",
            ));
        }
        if solid.len() != cells || solid.iter().all(|&s| s) {
            return Err(CfdError::InvalidPhysics(
                "obstacle mask must have nx * ny cells and at least one fluid cell",
            ));
        }
        if let TurbulenceModel::KEpsilon(params) = &turbulence {
            params.validate()?;
        }
        let (mode, inflow_u) = match boundary.x {
            XBoundary::Walls => (XMode::Walls, Vec::new()),
            XBoundary::Periodic => (XMode::Periodic, Vec::new()),
            XBoundary::InflowOutflow { inflow_u } => {
                if inflow_u.len() != ny || inflow_u.iter().any(|x| !x.is_finite()) {
                    return Err(CfdError::InvalidPhysics(
                        "inflow profile must have ny finite values",
                    ));
                }
                (XMode::Open, inflow_u)
            }
        };
        let mut grid = Grid {
            nx,
            ny,
            dx: lx / nx as f64,
            dy: ly / ny as f64,
            mode,
            lid: boundary.lid_speed,
            solid,
            u_face: Vec::new(),
            v_face: Vec::new(),
        };
        let (ni, nj) = (grid.ni(), grid.nj());
        let blocked = |a: bool, b: bool| if a || b { Face::Blocked } else { Face::Active };
        let mut u_face = Vec::with_capacity(u_len);
        for j in 0..nj {
            for i in 0..=ni {
                let around = (grid.cell_solid(i - 1, j), grid.cell_solid(i, j));
                u_face.push(match mode {
                    XMode::Walls if i == 0 || i == ni => Face::Blocked,
                    XMode::Open if i == 0 && !around.1 => Face::Inflow,
                    XMode::Open if i == ni && !around.0 => Face::Outflow,
                    XMode::Open if i == 0 || i == ni => Face::Blocked,
                    _ => blocked(around.0, around.1),
                });
            }
        }
        let mut v_face = Vec::with_capacity(v_len);
        for j in 0..=nj {
            for i in 0..ni {
                v_face.push(if j == 0 || j == nj {
                    Face::Blocked
                } else {
                    blocked(grid.cell_solid(i, j - 1), grid.cell_solid(i, j))
                });
            }
        }
        grid.u_face = u_face;
        grid.v_face = v_face;
        let pressure = Pressure::new(&grid)?;

        let mut u = vec![0.0; u_len];
        for (j, &value) in inflow_u.iter().enumerate() {
            let idx = j * (nx + 1);
            if grid.u_face[idx] == Face::Inflow {
                u[idx] = value;
            }
        }
        let (mut k, mut eps, mut nu_t) = (vec![0.0; cells], vec![0.0; cells], vec![0.0; cells]);
        if let TurbulenceModel::KEpsilon(params) = &turbulence {
            for c in (0..cells).filter(|&c| !grid.solid[c]) {
                k[c] = params.initial_k;
                eps[c] = params.initial_eps;
                nu_t[c] = params.eddy_viscosity(k[c], eps[c], nu);
            }
        }
        Ok(Self {
            grid,
            lx,
            ly,
            nu,
            turbulence,
            body_force,
            u,
            v: vec![0.0; v_len],
            p: vec![0.0; cells],
            k,
            eps,
            nu_t,
            pressure,
            wall: WallTreatment::NoSlip,
            wall_crit: 0.0,
            upwind: DEFAULT_UPWIND,
        })
    }

    /// Set the share of donor-cell (upwind) dissipation in the momentum flux,
    /// from 0 for central differences to 1 for pure upwind.
    ///
    /// The default is [`DEFAULT_UPWIND`]. Upwinding damps wiggles on coarse
    /// grids but acts like extra viscosity and makes the scheme first order.
    /// Central differences are second order and need a grid that resolves the
    /// boundary layers, and a time step below `2 nu / |u|^2`.
    pub fn with_upwind(mut self, upwind: f64) -> Result<Self, CfdError> {
        if !(0.0..=1.0).contains(&upwind) {
            return Err(CfdError::InvalidPhysics("upwind share must be 0 to 1"));
        }
        self.upwind = upwind;
        Ok(self)
    }

    /// Select the tangential wall treatment. `NoSlip` is the default.
    pub fn with_wall_treatment(mut self, wall: WallTreatment) -> Result<Self, CfdError> {
        self.wall_crit = match &wall {
            WallTreatment::NoSlip => 0.0,
            WallTreatment::LaunderSpalding(params) => params.y_plus_crit()?,
        };
        self.wall = wall;
        Ok(self)
    }

    #[must_use]
    pub fn wall_treatment(&self) -> &WallTreatment {
        &self.wall
    }

    fn wall_params(&self) -> Option<&WallFunctionParams> {
        match &self.wall {
            WallTreatment::NoSlip => None,
            WallTreatment::LaunderSpalding(p) => Some(p),
        }
    }

    /// Mean `k` of the fluid cells among `a` and `b`.
    fn face_k(&self, a: (isize, isize), b: (isize, isize)) -> f64 {
        let g = &self.grid;
        let (mut sum, mut n) = (0.0, 0.0);
        for (i, j) in [a, b] {
            if let Some(c) = g.fluid(i, j) {
                sum += self.k[c];
                n += 1.0;
            }
        }
        if n > 0.0 { sum / n } else { 0.0 }
    }

    /// Wall site of the `u` equation at corner `(ci, cj)`, for an active `u` face.
    fn u_wall_site(&self, u: &[f64], ci: isize, cj: isize) -> Option<WallSite> {
        let g = &self.grid;
        let (fj, sign) = g.u_wall_corner(ci, cj)?;
        if g.u_kind(ci, fj) != Face::Active {
            return None;
        }
        let ghost_row = if sign > 0.0 { cj - 1 } else { cj };
        Some(WallSite {
            sign,
            ci,
            cj,
            horizontal: true,
            length: g.dx,
            input: WallPointInput {
                u_rel: g.u_at(u, ci, fj) - g.wall_speed(ghost_row),
                y_p: 0.5 * g.dy,
                k: self.face_k((ci - 1, fj), (ci, fj)),
                nu: self.nu,
            },
        })
    }

    /// Wall site of the `v` equation at corner `(ci, cj)`, for an active `v` face.
    fn v_wall_site(&self, v: &[f64], ci: isize, cj: isize) -> Option<WallSite> {
        let g = &self.grid;
        let (fi, sign) = g.v_wall_corner(ci, cj)?;
        if g.mode != XMode::Periodic && (fi < 0 || fi >= g.ni()) {
            return None;
        }
        if g.v_face[g.v_idx(fi, cj)] != Face::Active {
            return None;
        }
        Some(WallSite {
            sign,
            ci,
            cj,
            horizontal: false,
            length: g.dy,
            input: WallPointInput {
                u_rel: g.v_at(v, fi, cj),
                y_p: 0.5 * g.dx,
                k: self.face_k((fi, cj - 1), (fi, cj)),
                nu: self.nu,
            },
        })
    }

    /// Every wall site of the current velocity field, each counted once.
    fn wall_sites(&self) -> Vec<WallSite> {
        let g = &self.grid;
        let (ni, nj) = (g.ni(), g.nj());
        let last_u = if g.mode == XMode::Periodic {
            ni - 1
        } else {
            ni
        };
        let mut sites = Vec::new();
        for j in 0..nj {
            for i in 0..=last_u {
                if g.u_kind(i, j) == Face::Active {
                    sites.extend(self.u_wall_site(&self.u, i, j));
                    sites.extend(self.u_wall_site(&self.u, i, j + 1));
                }
            }
        }
        for j in 1..nj {
            for i in 0..ni {
                if g.v_face[g.v_idx(i, j)] == Face::Active {
                    sites.extend(self.v_wall_site(&self.v, i, j));
                    sites.extend(self.v_wall_site(&self.v, i + 1, j));
                }
            }
        }
        sites
    }

    /// Largest effective wall viscosity of the active wall function (zero for `NoSlip`).
    fn max_nu_wall_eff(&self) -> f64 {
        let Some(params) = self.wall_params() else {
            return 0.0;
        };
        self.wall_sites()
            .iter()
            .map(|s| {
                params
                    .evaluate_with_crit(&s.input, self.wall_crit)
                    .nu_wall_eff
            })
            .fold(0.0, f64::max)
    }

    /// Wall shear stress and `y+` at every wall site of the momentum predictor.
    ///
    /// For `NoSlip` the samples report the reflected-ghost stress actually applied and
    /// classify `y+` with default [`WallFunctionParams`] for information only.
    #[must_use]
    pub fn wall_diagnostics(&self) -> WallDiagnostics {
        let g = &self.grid;
        let (params, crit) = match self.wall_params() {
            Some(p) => (*p, self.wall_crit),
            None => {
                let p = WallFunctionParams::default();
                (p, p.y_plus_crit().unwrap_or(f64::NAN))
            }
        };
        let samples = self
            .wall_sites()
            .into_iter()
            .map(|s| {
                let law = params.evaluate_with_crit(&s.input, crit);
                let (tau_w, nu_wall_eff) = match self.wall {
                    WallTreatment::LaunderSpalding(_) => (law.tau_w, law.nu_wall_eff),
                    WallTreatment::NoSlip => (
                        s.sign
                            * (self.nu + g.corner_nu_t(&self.nu_t, s.ci, s.cj))
                            * g.shear(&self.u, &self.v, s.ci, s.cj),
                        self.nu + g.corner_nu_t(&self.nu_t, s.ci, s.cj),
                    ),
                };
                let u_tau = tau_w.abs().sqrt();
                WallSample {
                    x: s.ci as f64 * g.dx,
                    y: s.cj as f64 * g.dy,
                    normal: if s.horizontal {
                        [0.0, s.sign]
                    } else {
                        [s.sign, 0.0]
                    },
                    length: s.length,
                    y_p: s.input.y_p,
                    u_rel: s.input.u_rel,
                    k: s.input.k,
                    tau_w,
                    nu_wall_eff,
                    u_tau,
                    y_plus_k: law.y_plus_k,
                    y_plus_tau: u_tau * s.input.y_p / self.nu,
                    u_plus: law.u_plus,
                    log_layer: law.log_layer,
                }
            })
            .collect();
        WallDiagnostics::from_samples(self.wall, crit, samples)
    }

    #[must_use]
    pub fn nx(&self) -> usize {
        self.grid.nx
    }

    #[must_use]
    pub fn ny(&self) -> usize {
        self.grid.ny
    }

    #[must_use]
    pub fn dx(&self) -> f64 {
        self.grid.dx
    }

    #[must_use]
    pub fn dy(&self) -> f64 {
        self.grid.dy
    }

    #[must_use]
    pub fn turbulence(&self) -> &TurbulenceModel {
        &self.turbulence
    }

    /// `u` on vertical faces, row-major `(nx + 1) x ny`.
    #[must_use]
    pub fn u(&self) -> &[f64] {
        &self.u
    }

    /// `v` on horizontal faces, row-major `nx x (ny + 1)`.
    #[must_use]
    pub fn v(&self) -> &[f64] {
        &self.v
    }

    /// Kinematic pressure at cell centers (zero in solid cells and reference cells).
    #[must_use]
    pub fn p(&self) -> &[f64] {
        &self.p
    }

    /// Turbulent kinetic energy at cell centers (zero in solid cells and when laminar).
    #[must_use]
    pub fn k(&self) -> &[f64] {
        &self.k
    }

    /// Dissipation rate at cell centers (zero in solid cells and when laminar).
    #[must_use]
    pub fn epsilon(&self) -> &[f64] {
        &self.eps
    }

    /// Eddy viscosity at cell centers (zero in solid cells and when laminar).
    #[must_use]
    pub fn nu_t(&self) -> &[f64] {
        &self.nu_t
    }

    /// Whether cell `(i, j)` is solid. Out-of-range indices return `true`.
    #[must_use]
    pub fn is_solid(&self, i: usize, j: usize) -> bool {
        i >= self.grid.nx || j >= self.grid.ny || self.grid.solid[j * self.grid.nx + i]
    }

    /// Whether `u` face `(i, j)` touches a solid cell or a stationary wall.
    #[must_use]
    pub fn u_face_blocked(&self, i: usize, j: usize) -> bool {
        self.grid.u_face[j * (self.grid.nx + 1) + i] == Face::Blocked
    }

    /// Whether `v` face `(i, j)` touches a solid cell or a wall.
    #[must_use]
    pub fn v_face_blocked(&self, i: usize, j: usize) -> bool {
        self.grid.v_face[j * self.grid.nx + i] == Face::Blocked
    }

    /// Maximum absolute divergence over fluid cells.
    #[must_use]
    pub fn max_divergence(&self) -> f64 {
        self.max_div_of(&self.u, &self.v)
    }

    fn max_div_of(&self, u: &[f64], v: &[f64]) -> f64 {
        let g = &self.grid;
        (0..g.nx * g.ny)
            .filter(|&c| !g.solid[c])
            .map(|c| {
                g.divergence(u, v, (c % g.nx) as isize, (c / g.nx) as isize)
                    .abs()
            })
            .fold(0.0, f64::max)
    }

    /// Largest diffusivity used by any explicit operator in the next step.
    fn max_diffusivity(&self) -> f64 {
        let nu_t = self.nu_t.iter().fold(0.0_f64, |m, x| m.max(*x));
        let scale = match &self.turbulence {
            TurbulenceModel::Laminar => 1.0,
            TurbulenceModel::KEpsilon(p) => 1.0_f64.max(p.sigma_k.recip()).max(p.sigma_eps.recip()),
        };
        (self.nu + nu_t * scale).max(self.max_nu_wall_eff())
    }

    /// `(advective rate, diffusive rate)` such that the step requires
    /// `dt * adv <= 0.8` and `dt * (adv + diff) <= 1`.
    fn rates(&self) -> (f64, f64) {
        let g = &self.grid;
        let speed = |field: &[f64]| field.iter().fold(0.0_f64, |m, x| m.max(x.abs()));
        let adv = speed(&self.u).max(g.lid.abs()) / g.dx + speed(&self.v) / g.dy;
        // Factor 4: the stress-divergence operator includes a grad-div part whose
        // spectral radius adds to the Laplacian's before projection.
        let diff = 4.0 * self.max_diffusivity() * (g.dx.powi(-2) + g.dy.powi(-2));
        (adv, diff)
    }

    /// Largest time step accepted by [`Self::step`] for the current state.
    #[must_use]
    pub fn max_stable_dt(&self) -> f64 {
        let (adv, diff) = self.rates();
        let a = if adv > 0.0 { 0.8 / adv } else { f64::INFINITY };
        a.min(1.0 / (adv + diff))
    }

    /// Advance one explicit step and return the maximum absolute fluid-cell divergence
    /// after projection. On error the state is unchanged.
    pub fn step(&mut self, dt: f64) -> Result<f64, CfdError> {
        let (mut next, max_div) = self.compute_step_with_v_body_force(dt, None)?;
        self.swap_step_fields(&mut next);
        Ok(max_div)
    }

    /// Compute one explicit step with an optional per-`v`-face vertical body-force
    /// acceleration (`m/s^2`, row-major `nx x (ny + 1)`) added to `body_force[1]`,
    /// without mutating `self`.
    pub(crate) fn compute_step_with_v_body_force(
        &self,
        dt: f64,
        v_force: Option<&[f64]>,
    ) -> Result<(FlowStepFields, f64), CfdError> {
        if let Some(vf) = v_force
            && (vf.len() != self.v.len() || vf.iter().any(|x| !x.is_finite()))
        {
            return Err(CfdError::InvalidPhysics(
                "vertical body force must have nx * (ny + 1) finite values",
            ));
        }
        let (adv, diff) = self.rates();
        if !dt.is_finite()
            || dt <= 0.0
            || !dt.recip().is_finite()
            || adv * dt > 0.8
            || (adv + diff) * dt > 1.0
        {
            return Err(CfdError::UnstableCfl);
        }
        let (mut u, mut v) = self.predict(dt, v_force);
        let p = self.project(&mut u, &mut v, dt)?;
        let turbulence = match self.turbulence {
            TurbulenceModel::Laminar => None,
            TurbulenceModel::KEpsilon(params) => Some(self.advance_k_epsilon(&params, dt)?),
        };
        let max_div = self.max_div_of(&u, &v);
        if !max_div.is_finite() || u.iter().chain(&v).any(|x| !x.is_finite()) {
            return Err(CfdError::InvalidPhysics("non-finite velocity"));
        }
        Ok((
            FlowStepFields {
                u,
                v,
                p,
                turbulence,
            },
            max_div,
        ))
    }

    /// Exchange all mutable field vectors of `self` with `fields` in O(1) without cloning.
    pub(crate) fn swap_step_fields(&mut self, fields: &mut FlowStepFields) {
        std::mem::swap(&mut self.u, &mut fields.u);
        std::mem::swap(&mut self.v, &mut fields.v);
        std::mem::swap(&mut self.p, &mut fields.p);
        if let Some((k, eps, nu_t)) = &mut fields.turbulence {
            std::mem::swap(&mut self.k, k);
            std::mem::swap(&mut self.eps, eps);
            std::mem::swap(&mut self.nu_t, nu_t);
        }
    }

    /// Explicit momentum predictor from the current fields.
    fn predict(&self, dt: f64, v_force: Option<&[f64]>) -> (Vec<f64>, Vec<f64>) {
        let flux = |speed, low, high| blended_flux(self.upwind, speed, low, high);
        let g = &self.grid;
        let (u, v, nu_t) = (&self.u, &self.v, &self.nu_t);
        let (ni, nj) = (g.ni(), g.nj());
        let nu_e = |i: isize, j: isize| self.nu + g.fluid(i, j).map_or(0.0, |c| nu_t[c]);
        let tau_xy =
            |ci: isize, cj: isize| (self.nu + g.corner_nu_t(nu_t, ci, cj)) * g.shear(u, v, ci, cj);
        let wall = self.wall_params().map(|p| (p, self.wall_crit));
        let wall_tau = |site: Option<WallSite>| {
            let ((p, crit), s) = (wall?, site?);
            Some(s.sign * p.evaluate_with_crit(&s.input, crit).tau_w)
        };
        let tau_xy_u = |ci: isize, cj: isize| {
            wall_tau(self.u_wall_site(u, ci, cj)).unwrap_or_else(|| tau_xy(ci, cj))
        };
        let tau_xy_v = |ci: isize, cj: isize| {
            wall_tau(self.v_wall_site(v, ci, cj)).unwrap_or_else(|| tau_xy(ci, cj))
        };
        let [fx, fy] = self.body_force;
        let mut u_star = u.clone();
        let mut v_star = v.clone();
        let last_u = if g.mode == XMode::Periodic {
            ni - 1
        } else {
            ni
        };
        for j in 0..nj {
            for i in 0..=last_u {
                let idx = g.u_idx(i, j);
                match g.u_face[idx] {
                    Face::Blocked => u_star[idx] = 0.0,
                    Face::Inflow | Face::Outflow => {}
                    Face::Active => {
                        let uc = u[idx];
                        let ue = g.u_at(u, i + 1, j);
                        let uw = g.u_at(u, i - 1, j);
                        let un = g.u_nb(u, i, j + 1, uc);
                        let us = g.u_nb(u, i, j - 1, uc);
                        let vn = 0.5 * (g.v_at(v, i - 1, j + 1) + g.v_at(v, i, j + 1));
                        let vs = 0.5 * (g.v_at(v, i - 1, j) + g.v_at(v, i, j));
                        let du2_dx =
                            (flux(0.5 * (uc + ue), uc, ue) - flux(0.5 * (uw + uc), uw, uc)) / g.dx;
                        let duv_dy = (flux(vn, uc, un) - flux(vs, us, uc)) / g.dy;
                        let tau_e = 2.0 * nu_e(i, j) * (ue - uc) / g.dx;
                        let tau_w = 2.0 * nu_e(i - 1, j) * (uc - uw) / g.dx;
                        let visc =
                            (tau_e - tau_w) / g.dx + (tau_xy_u(i, j + 1) - tau_xy_u(i, j)) / g.dy;
                        u_star[idx] = uc + dt * (visc - du2_dx - duv_dy + fx);
                    }
                }
            }
        }
        for j in 1..nj {
            for i in 0..ni {
                let idx = g.v_idx(i, j);
                if g.v_face[idx] != Face::Active {
                    v_star[idx] = 0.0;
                    continue;
                }
                let vc = v[idx];
                let vn = g.v_at(v, i, j + 1);
                let vs = g.v_at(v, i, j - 1);
                let ve = g.v_nb(v, i + 1, j, vc);
                let vw = g.v_nb(v, i - 1, j, vc);
                let ue = 0.5 * (g.u_at(u, i + 1, j - 1) + g.u_at(u, i + 1, j));
                let uw = 0.5 * (g.u_at(u, i, j - 1) + g.u_at(u, i, j));
                let dv2_dy = (flux(0.5 * (vc + vn), vc, vn) - flux(0.5 * (vs + vc), vs, vc)) / g.dy;
                let duv_dx = (flux(ue, vc, ve) - flux(uw, vw, vc)) / g.dx;
                let tau_n = 2.0 * nu_e(i, j) * (vn - vc) / g.dy;
                let tau_s = 2.0 * nu_e(i, j - 1) * (vc - vs) / g.dy;
                let visc = (tau_n - tau_s) / g.dy + (tau_xy_v(i + 1, j) - tau_xy_v(i, j)) / g.dx;
                let total_fy = match v_force {
                    Some(vf) => fy + vf[idx],
                    None => fy,
                };
                v_star[idx] = vc + dt * (visc - duv_dx - dv2_dy + total_fy);
            }
        }
        self.sync_u_boundaries(&mut u_star);
        (u_star, v_star)
    }

    /// Zero-gradient outflow faces and periodic mirror column.
    fn sync_u_boundaries(&self, u: &mut [f64]) {
        let g = &self.grid;
        let stride = g.nx + 1;
        for j in 0..g.ny {
            let row = j * stride;
            match g.mode {
                XMode::Periodic => u[row + g.nx] = u[row],
                XMode::Open if g.u_face[row + g.nx] == Face::Outflow => {
                    u[row + g.nx] = u[row + g.nx - 1];
                }
                XMode::Open | XMode::Walls => {}
            }
        }
    }

    /// Solve the sparse pressure Poisson equation and project `(u, v)` in place.
    fn project(&self, u: &mut [f64], v: &mut [f64], dt: f64) -> Result<Vec<f64>, CfdError> {
        let g = &self.grid;
        let cells = g.nx * g.ny;
        let n = self.pressure.unknown.iter().flatten().count();
        let mut rhs = vec![0.0; n];
        for (c, slot) in self.pressure.unknown.iter().enumerate() {
            if let Some(r) = *slot {
                let (i, j) = ((c % g.nx) as isize, (c / g.nx) as isize);
                rhs[r] = -g.divergence(u, v, i, j) / dt;
            }
        }
        let sol = self
            .pressure
            .factor
            .solve(&DVector::from_vec(rhs))
            .map_err(|_| CfdError::InvalidPhysics("pressure solve failed"))?;
        let mut p = vec![0.0; cells];
        for (c, slot) in self.pressure.unknown.iter().enumerate() {
            if let Some(r) = slot {
                p[c] = sol.data[*r];
            }
        }
        let (ni, nj) = (g.ni(), g.nj());
        let cell_p = |i: isize, j: isize| g.fluid(i, j).map_or(0.0, |c| p[c]);
        for j in 0..nj {
            for i in 0..=ni {
                let idx = j as usize * (g.nx + 1) + i as usize;
                match g.u_face[idx] {
                    Face::Active => u[idx] -= dt * (cell_p(i, j) - cell_p(i - 1, j)) / g.dx,
                    Face::Outflow => u[idx] += dt * 2.0 * cell_p(i - 1, j) / g.dx,
                    Face::Blocked | Face::Inflow => {}
                }
            }
        }
        for j in 1..nj {
            for i in 0..ni {
                let idx = g.v_idx(i, j);
                if g.v_face[idx] == Face::Active {
                    v[idx] -= dt * (cell_p(i, j) - cell_p(i, j - 1)) / g.dy;
                }
            }
        }
        Ok(p)
    }

    /// Explicit k-epsilon transport with implicit sinks, from the current fields.
    fn advance_k_epsilon(&self, pr: &KEpsilonParams, dt: f64) -> Result<KEpsFields, CfdError> {
        let g = &self.grid;
        let cells = g.nx * g.ny;
        let (u, v) = (&self.u, &self.v);
        let mut k_new = vec![0.0; cells];
        let mut eps_new = vec![0.0; cells];
        let mut nu_t_new = vec![0.0; cells];
        let wall_coeff = pr.c_mu.powf(0.75) / pr.kappa;
        for c in (0..cells).filter(|&c| !g.solid[c]) {
            let (i, j) = ((c % g.nx) as isize, (c / g.nx) as isize);
            let (kc, ec, tc) = (self.k[c], self.eps[c], self.nu_t[c]);
            let uc = 0.5 * (g.u_at(u, i, j) + g.u_at(u, i + 1, j));
            let vc = 0.5 * (g.v_at(v, i, j) + g.v_at(v, i, j + 1));
            // Transport rate of one scalar: upwind advection plus diffusion.
            let transport = |phi: &[f64], inflow: f64, sigma: f64| {
                let center = phi[c];
                let mut rate = 0.0;
                let mut nb_value = [center; 4];
                for (slot, (di, dj, h2)) in [
                    (1, 0, g.dx * g.dx),
                    (-1, 0, g.dx * g.dx),
                    (0, 1, g.dy * g.dy),
                    (0, -1, g.dy * g.dy),
                ]
                .into_iter()
                .enumerate()
                {
                    let (value, diffusivity) = if let Some(n) = g.fluid(i + di, j + dj) {
                        (phi[n], self.nu + 0.5 * (tc + self.nu_t[n]) / sigma)
                    } else if g.mode == XMode::Open && i + di < 0 {
                        (inflow, self.nu + tc / sigma)
                    } else {
                        (center, 0.0)
                    };
                    nb_value[slot] = value;
                    rate += diffusivity * (value - center) / h2;
                }
                rate -= if uc > 0.0 {
                    uc * (center - nb_value[1]) / g.dx
                } else {
                    uc * (nb_value[0] - center) / g.dx
                };
                rate -= if vc > 0.0 {
                    vc * (center - nb_value[3]) / g.dy
                } else {
                    vc * (nb_value[2] - center) / g.dy
                };
                rate
            };
            let production = self
                .wall_production(i, j, uc, vc, kc)
                .unwrap_or_else(|| tc * g.strain_sq(u, v, i, j));
            let k_explicit = kc + dt * (transport(&self.k, pr.initial_k, pr.sigma_k) + production);
            let k = (k_explicit / (1.0 + dt * ec / kc)).max(pr.k_floor);
            let eps_explicit = ec
                + dt * (transport(&self.eps, pr.initial_eps, pr.sigma_eps)
                    + pr.c_1 * ec / kc * production);
            let mut eps = (eps_explicit / (1.0 + dt * pr.c_2 * ec / kc)).max(pr.eps_floor);
            if let Some(y_p) = g.wall_distance(i, j) {
                eps = (wall_coeff * k.powf(1.5) / y_p).max(pr.eps_floor);
            }
            let nu_t = pr.eddy_viscosity(k, eps, self.nu);
            if !(k.is_finite() && eps.is_finite() && nu_t.is_finite()) {
                return Err(CfdError::InvalidPhysics("non-finite k-epsilon state"));
            }
            k_new[c] = k;
            eps_new[c] = eps;
            nu_t_new[c] = nu_t;
        }
        Ok((k_new, eps_new, nu_t_new))
    }

    /// Log-law equilibrium production of `k` in a wall-adjacent fluid cell under the
    /// wall function: the largest `p_k_wall` over the cell's wall faces, from the
    /// cell-center tangential velocity. `None` without a wall function or wall face.
    /// Open inflow/outflow boundaries are not walls.
    fn wall_production(&self, i: isize, j: isize, uc: f64, vc: f64, k: f64) -> Option<f64> {
        let params = self.wall_params()?;
        let g = &self.grid;
        let mut best: Option<f64> = None;
        for (di, dj) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
            if !g.cell_solid(i + di, j + dj) {
                continue;
            }
            let (u_rel, y_p) = if dj != 0 {
                (uc - g.wall_speed(j + dj), 0.5 * g.dy)
            } else {
                (vc, 0.5 * g.dx)
            };
            let input = WallPointInput {
                u_rel,
                y_p,
                k,
                nu: self.nu,
            };
            let p = params.evaluate_with_crit(&input, self.wall_crit).p_k_wall;
            best = Some(best.map_or(p, |b: f64| b.max(p)));
        }
        best
    }
}

/// Crate-internal read access for the passive-scalar / thermal solver (GAP15-01).
impl TurbulentFlow {
    /// Molecular kinematic viscosity.
    pub(crate) fn molecular_nu(&self) -> f64 {
        self.nu
    }

    /// Whether the x direction is periodic.
    pub(crate) fn x_periodic(&self) -> bool {
        self.grid.mode == XMode::Periodic
    }

    /// Whether the x boundaries are an open inflow (`x = 0`) / outflow (`x = lx`) pair.
    pub(crate) fn x_open(&self) -> bool {
        self.grid.mode == XMode::Open
    }

    /// Constants of the active Launder–Spalding wall function, if any.
    pub(crate) fn wall_function_params(&self) -> Option<WallFunctionParams> {
        self.wall_params().copied()
    }

    /// Tangential speed of the top wall (`y = ly`).
    pub(crate) fn lid_speed(&self) -> f64 {
        self.grid.lid
    }
}
