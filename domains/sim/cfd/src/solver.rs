//! Staggered 2D MAC grid Navier-Stokes projection solver + k-epsilon turbulence.

use std::fmt;
use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier, mpsc};
use std::thread;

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

/// Default share of donor-cell (upwind) dissipation in the advection flux.
pub const DEFAULT_UPWIND: f64 = 0.20;

// Interpolate the advecting velocity once at the shared control-volume
// face. Blend central transport with donor-cell dissipation.
pub(crate) fn flux(speed: f64, low: f64, high: f64) -> f64 {
    blended_flux(DEFAULT_UPWIND, speed, low, high)
}

pub(crate) fn blended_flux(upwind: f64, speed: f64, low: f64, high: f64) -> f64 {
    0.5 * (speed * (low + high) + upwind * speed.abs() * (low - high))
}

fn dimensions(nx: usize, ny: usize) -> Result<(usize, usize, usize), CfdError> {
    let cells = nx.checked_mul(ny).ok_or(CfdError::InvalidGrid)?;
    let u = cells.checked_add(ny).ok_or(CfdError::InvalidGrid)?;
    let v = cells.checked_add(nx).ok_or(CfdError::InvalidGrid)?;
    if nx < 4 || ny < 4 || u.max(v) > isize::MAX as usize / size_of::<f64>() {
        return Err(CfdError::InvalidGrid);
    }
    Ok((u, v, cells))
}

impl MacCavity {
    pub fn new(
        nx: usize,
        ny: usize,
        lx: f64,
        ly: f64,
        re: f64,
        u_lid: f64,
        max_grid: usize,
    ) -> Result<Self, CfdError> {
        if nx > max_grid || ny > max_grid {
            return Err(CfdError::InvalidGrid);
        }
        if !lx.is_finite()
            || lx <= 0.0
            || !ly.is_finite()
            || ly <= 0.0
            || !re.is_finite()
            || re <= 0.0
            || !u_lid.is_finite()
            || u_lid <= 0.0
        {
            return Err(CfdError::InvalidPhysics(
                "Re, domain, and u_lid must be positive finite",
            ));
        }
        let (u, v, cells) = dimensions(nx, ny)?;
        Ok(Self {
            nx,
            ny,
            lx,
            ly,
            dx: lx / nx as f64,
            dy: ly / ny as f64,
            re,
            u_lid,
            u: vec![0.0; u],
            v: vec![0.0; v],
            p: vec![0.0; cells],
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

    /// Advance one explicit step, returning the maximum absolute cell
    /// divergence after projection. The caller checks its convergence tolerance.
    /// Re uses lid speed and cavity width as reference scales.
    pub fn step(&mut self, dt: f64, sor_iters: usize, sor_omega: f64) -> Result<f64, CfdError> {
        self.step_with(dt, sor_iters, sor_omega, None)
    }

    /// Opt-in variant of [`Self::step`] that solves the pressure equation with
    /// [`Self::solve_pressure_red_black`] on up to `workers` threads.
    ///
    /// The result is bit-identical for every nonzero `workers`. It differs from
    /// `step` only by the iteration error left in the two pressure solves, as
    /// both sweeps converge to the same discrete solution. An error leaves the
    /// state unchanged.
    pub fn step_red_black(
        &mut self,
        dt: f64,
        sor_iters: usize,
        sor_omega: f64,
        workers: usize,
    ) -> Result<f64, CfdError> {
        self.step_with(dt, sor_iters, sor_omega, Some(workers))
    }

    /// Solve `-laplacian(p) = rhs` at the cell centres with homogeneous Neumann
    /// walls by red-black SOR, warm-started from `self.p` and gauge-pinned to
    /// `p[0] == 0`.
    ///
    /// Cells with even `i + j` are relaxed first, then the odd ones. A cell reads
    /// only neighbours of the other colour, so the update order within a colour,
    /// and hence the number of threads, cannot affect any bit of the result.
    /// `workers` counts the calling thread and is capped at `ny`. Threads are
    /// started once per call, so small grids are usually faster with one worker.
    ///
    /// The Neumann problem is solvable only when `rhs` sums to zero, which holds
    /// up to rounding for the projection step. The sum is not checked here.
    pub fn solve_pressure_red_black(
        &self,
        rhs: &[f64],
        sor_iters: usize,
        sor_omega: f64,
        workers: usize,
    ) -> Result<Vec<f64>, CfdError> {
        let (_, _, cells) = dimensions(self.nx, self.ny)?;
        if self.p.len() != cells || rhs.len() != cells {
            return Err(CfdError::InvalidGrid);
        }
        if sor_iters == 0 || !(0.0 < sor_omega && sor_omega < 2.0) || workers == 0 {
            return Err(CfdError::InvalidPhysics(
                "invalid pressure projection settings",
            ));
        }
        if self.p.iter().chain(rhs).any(|x| !x.is_finite()) {
            return Err(CfdError::InvalidPhysics("non-finite pressure input"));
        }

        let (nx, ny) = (self.nx, self.ny);
        let inv_dx = 1.0 / self.dx;
        let inv_dy = 1.0 / self.dy;
        let inv_dx2 = inv_dx * inv_dx;
        let inv_dy2 = inv_dy * inv_dy;
        let inv_interior = 1.0 / (2.0 * inv_dx2 + 2.0 * inv_dy2);
        let inv_horiz_wall = 1.0 / (2.0 * inv_dx2 + inv_dy2);
        let inv_vert_wall = 1.0 / (inv_dx2 + 2.0 * inv_dy2);
        let inv_corner = 1.0 / (inv_dx2 + inv_dy2);

        // Exact same per-cell arithmetic in both single-worker and multi-worker paths so
        // results are bit-identical for every nonzero `workers`.
        let mut pressure = if workers == 1 || ny <= 1 {
            let mut p = self.p.clone();
            for _ in 0..sor_iters {
                for colour in 0..2 {
                    for j in 0..ny {
                        let row = j * nx;
                        let start = (j + colour) & 1;
                        let interior_j = j > 0 && j + 1 < ny;
                        if interior_j {
                            let mut i = start;
                            if i == 0 {
                                let sum_nb = p[row + 1] * inv_dx2
                                    + (p[row - nx] + p[row + nx]) * inv_dy2;
                                let p_gs = (sum_nb + rhs[row]) * inv_vert_wall;
                                p[row] += sor_omega * (p_gs - p[row]);
                                i = 2;
                            }
                            let last = nx - 1;
                            while i < last {
                                let idx = row + i;
                                let sum_nb = (p[idx - 1] + p[idx + 1]) * inv_dx2
                                    + (p[idx - nx] + p[idx + nx]) * inv_dy2;
                                let p_gs = (sum_nb + rhs[idx]) * inv_interior;
                                p[idx] += sor_omega * (p_gs - p[idx]);
                                i += 2;
                            }
                            if i == last {
                                let idx = row + last;
                                let sum_nb = p[idx - 1] * inv_dx2
                                    + (p[idx - nx] + p[idx + nx]) * inv_dy2;
                                let p_gs = (sum_nb + rhs[idx]) * inv_vert_wall;
                                p[idx] += sor_omega * (p_gs - p[idx]);
                            }
                        } else {
                            let y_nb_off = if j == 0 { row + nx } else { row - nx };
                            let mut i = start;
                            if i == 0 {
                                let sum_nb = p[row + 1] * inv_dx2 + p[y_nb_off] * inv_dy2;
                                let p_gs = (sum_nb + rhs[row]) * inv_corner;
                                p[row] += sor_omega * (p_gs - p[row]);
                                i = 2;
                            }
                            let last = nx - 1;
                            while i < last {
                                let idx = row + i;
                                let sum_nb = (p[idx - 1] + p[idx + 1]) * inv_dx2
                                    + p[y_nb_off + i] * inv_dy2;
                                let p_gs = (sum_nb + rhs[idx]) * inv_horiz_wall;
                                p[idx] += sor_omega * (p_gs - p[idx]);
                                i += 2;
                            }
                            if i == last {
                                let idx = row + last;
                                let sum_nb =
                                    p[idx - 1] * inv_dx2 + p[y_nb_off + last] * inv_dy2;
                                let p_gs = (sum_nb + rhs[idx]) * inv_corner;
                                p[idx] += sor_omega * (p_gs - p[idx]);
                            }
                        }
                    }
                }
            }
            p
        } else {
            // Relaxed atomics let the bands share one field in safe code. The
            // barrier after each colour orders every cross-band read.
            let field: Vec<AtomicU64> =
                self.p.iter().map(|p| AtomicU64::new(p.to_bits())).collect();
            let load = |idx: usize| f64::from_bits(field[idx].load(Ordering::Relaxed));

            let relax_rows = |rows: Range<usize>, barrier: &Barrier| {
                for _ in 0..sor_iters {
                    for colour in 0..2 {
                        for j in rows.clone() {
                            let row = j * nx;
                            let start = (j + colour) & 1;
                            let last = nx - 1;
                            if j > 0 && j + 1 < ny {
                                let mut i = start;
                                if i == 0 {
                                    let sum_nb = load(row + 1) * inv_dx2
                                        + (load(row - nx) + load(row + nx)) * inv_dy2;
                                    let p_gs = (sum_nb + rhs[row]) * inv_vert_wall;
                                    let old = load(row);
                                    let new = old + sor_omega * (p_gs - old);
                                    field[row].store(new.to_bits(), Ordering::Relaxed);
                                    i = 2;
                                }
                                while i < last {
                                    let idx = row + i;
                                    let sum_nb = (load(idx - 1) + load(idx + 1)) * inv_dx2
                                        + (load(idx - nx) + load(idx + nx)) * inv_dy2;
                                    let p_gs = (sum_nb + rhs[idx]) * inv_interior;
                                    let old = load(idx);
                                    let new = old + sor_omega * (p_gs - old);
                                    field[idx].store(new.to_bits(), Ordering::Relaxed);
                                    i += 2;
                                }
                                if i == last {
                                    let idx = row + last;
                                    let sum_nb = load(idx - 1) * inv_dx2
                                        + (load(idx - nx) + load(idx + nx)) * inv_dy2;
                                    let p_gs = (sum_nb + rhs[idx]) * inv_vert_wall;
                                    let old = load(idx);
                                    let new = old + sor_omega * (p_gs - old);
                                    field[idx].store(new.to_bits(), Ordering::Relaxed);
                                }
                            } else {
                                let y_nb_off = if j == 0 { row + nx } else { row - nx };
                                let mut i = start;
                                if i == 0 {
                                    let sum_nb =
                                        load(row + 1) * inv_dx2 + load(y_nb_off) * inv_dy2;
                                    let p_gs = (sum_nb + rhs[row]) * inv_corner;
                                    let old = load(row);
                                    let new = old + sor_omega * (p_gs - old);
                                    field[row].store(new.to_bits(), Ordering::Relaxed);
                                    i = 2;
                                }
                                while i < last {
                                    let idx = row + i;
                                    let sum_nb = (load(idx - 1) + load(idx + 1)) * inv_dx2
                                        + load(y_nb_off + i) * inv_dy2;
                                    let p_gs = (sum_nb + rhs[idx]) * inv_horiz_wall;
                                    let old = load(idx);
                                    let new = old + sor_omega * (p_gs - old);
                                    field[idx].store(new.to_bits(), Ordering::Relaxed);
                                    i += 2;
                                }
                                if i == last {
                                    let idx = row + last;
                                    let sum_nb = load(idx - 1) * inv_dx2
                                        + load(y_nb_off + last) * inv_dy2;
                                    let p_gs = (sum_nb + rhs[idx]) * inv_corner;
                                    let old = load(idx);
                                    let new = old + sor_omega * (p_gs - old);
                                    field[idx].store(new.to_bits(), Ordering::Relaxed);
                                }
                            }
                        }
                        barrier.wait();
                    }
                }
            };

            thread::scope(|scope| {
                // Bands are handed out only once the team size is known. If the OS
                // refuses a thread, a smaller team computes the same result.
                let relax_rows = &relax_rows;
                let mut team = Vec::new();
                for _ in 1..workers.min(ny) {
                    let (sender, receiver) = mpsc::channel::<(Range<usize>, Arc<Barrier>)>();
                    let spawned = thread::Builder::new().spawn_scoped(scope, move || {
                        if let Ok((rows, barrier)) = receiver.recv() {
                            relax_rows(rows, &barrier);
                        }
                    });
                    if spawned.is_err() {
                        break;
                    }
                    team.push(sender);
                }
                let size = team.len() + 1;
                let barrier = Arc::new(Barrier::new(size));
                // Spread the remainder over the first bands.
                let start = |k: usize| k * (ny / size) + k.min(ny % size);
                for (k, sender) in (1..size).zip(&team) {
                    sender
                        .send((start(k)..start(k + 1), Arc::clone(&barrier)))
                        .expect("a pressure worker waits for its band");
                }
                relax_rows(0..start(1), &barrier);
            });

            field
                .into_iter()
                .map(|p| f64::from_bits(p.into_inner()))
                .collect()
        };
        let p0 = pressure[0];
        for pv in &mut pressure {
            *pv -= p0;
            if !pv.is_finite() {
                return Err(CfdError::InvalidPhysics("non-finite pressure"));
            }
        }
        Ok(pressure)
    }

    /// Shared projection step. `red_black_workers` selects the pressure solver:
    /// `None` runs the default lexicographic SOR sweep.
    fn step_with(
        &mut self,
        dt: f64,
        sor_iters: usize,
        sor_omega: f64,
        red_black_workers: Option<usize>,
    ) -> Result<f64, CfdError> {
        let dims = dimensions(self.nx, self.ny)?;
        if dims != (self.u.len(), self.v.len(), self.p.len())
            || self.dx != self.lx / self.nx as f64
            || self.dy != self.ly / self.ny as f64
        {
            return Err(CfdError::InvalidGrid);
        }
        if sor_iters == 0 || !(0.0 < sor_omega && sor_omega < 2.0) {
            return Err(CfdError::InvalidPhysics(
                "invalid pressure projection settings",
            ));
        }
        let nu = self.u_lid * self.lx / self.re;
        if [self.dx, self.dy, self.u_lid, self.re, nu]
            .iter()
            .any(|&x| !x.is_finite() || x <= 0.0)
            || self
                .u
                .iter()
                .chain(&self.v)
                .chain(&self.p)
                .any(|x| !x.is_finite())
        {
            return Err(CfdError::InvalidPhysics("invalid field or physical scale"));
        }
        if self
            .u
            .chunks_exact(self.nx + 1)
            .any(|row| row[0] != 0.0 || row[self.nx] != 0.0)
            || self.v[..self.nx]
                .iter()
                .chain(&self.v[self.nx * self.ny..])
                .any(|&v| v != 0.0)
        {
            return Err(CfdError::InvalidPhysics("nonzero wall-normal velocity"));
        }
        let speed = |field: &[f64]| field.iter().fold(0.0_f64, |m, v| m.max(v.abs()));
        let adv = dt * (speed(&self.u).max(self.u_lid) / self.dx + speed(&self.v) / self.dy);
        let diffusion = 2.0 * dt * nu * (self.dx.recip().powi(2) + self.dy.recip().powi(2));
        if !dt.is_finite()
            || dt <= 0.0
            || !dt.recip().is_finite()
            || adv > 0.8
            || !diffusion.is_finite()
            || adv + diffusion > 1.0
        {
            return Err(CfdError::UnstableCfl);
        }

        let mut u_star = self.u.clone();
        let mut v_star = self.v.clone();
        let nx = self.nx;
        let ny = self.ny;
        let u_stride = nx + 1;
        let inv_dx = 1.0 / self.dx;
        let inv_dy = 1.0 / self.dy;
        let inv_dx2 = inv_dx * inv_dx;
        let inv_dy2 = inv_dy * inv_dy;

        // 1. Intermediate u* (interior vertical faces i in 1..nx, j in 0..ny)
        let u_src = &self.u;
        let v_src = &self.v;
        let two_u_lid = 2.0 * self.u_lid;
        for j in 0..ny {
            let u_row = j * u_stride;
            let v_row_s = j * nx;
            let v_row_n = (j + 1) * nx;
            let interior_j = j > 0 && j + 1 < ny;
            for i in 1..nx {
                let uc = u_src[u_row + i];
                let uw = u_src[u_row + i - 1];
                let ue = u_src[u_row + i + 1];
                let (us, un) = if interior_j {
                    (u_src[u_row - u_stride + i], u_src[u_row + u_stride + i])
                } else {
                    let us = if j == 0 {
                        -uc
                    } else {
                        u_src[u_row - u_stride + i]
                    };
                    let un = if j + 1 == ny {
                        two_u_lid - uc
                    } else {
                        u_src[u_row + u_stride + i]
                    };
                    (us, un)
                };
                let vn = 0.5 * (v_src[v_row_n + i - 1] + v_src[v_row_n + i]);
                let vs = 0.5 * (v_src[v_row_s + i - 1] + v_src[v_row_s + i]);
                let du2_dx =
                    (flux(0.5 * (uc + ue), uc, ue) - flux(0.5 * (uw + uc), uw, uc)) * inv_dx;
                let duv_dy = (flux(vn, uc, un) - flux(vs, us, uc)) * inv_dy;

                let lap = (ue - 2.0 * uc + uw) * inv_dx2 + (un - 2.0 * uc + us) * inv_dy2;
                u_star[u_row + i] = uc + dt * (nu * lap - du2_dx - duv_dy);
            }
        }

        // 2. Intermediate v* (interior horizontal faces i in 0..nx, j in 1..ny)
        for j in 1..ny {
            let v_row = j * nx;
            let u_row_s = (j - 1) * u_stride;
            let u_row_n = j * u_stride;
            for i in 0..nx {
                let vc = v_src[v_row + i];
                let vw = if i == 0 { -vc } else { v_src[v_row + i - 1] };
                let ve = if i + 1 == nx {
                    -vc
                } else {
                    v_src[v_row + i + 1]
                };
                let vs = v_src[v_row - nx + i];
                let vn = v_src[v_row + nx + i];
                let ue = 0.5 * (u_src[u_row_s + i + 1] + u_src[u_row_n + i + 1]);
                let uw = 0.5 * (u_src[u_row_s + i] + u_src[u_row_n + i]);
                let dv2_dy =
                    (flux(0.5 * (vc + vn), vc, vn) - flux(0.5 * (vs + vc), vs, vc)) * inv_dy;
                let duv_dx = (flux(ue, vc, ve) - flux(uw, vw, vc)) * inv_dx;

                let lap = (ve - 2.0 * vc + vw) * inv_dx2 + (vn - 2.0 * vc + vs) * inv_dy2;
                v_star[v_row + i] = vc + dt * (nu * lap - duv_dx - dv2_dy);
            }
        }

        // 3. Pressure Poisson SOR solve with Neumann boundary conditions
        let mut rhs = vec![0.0_f64; nx * ny];
        let inv_dt = 1.0 / dt;
        for j in 0..ny {
            let u_row = j * u_stride;
            let p_row = j * nx;
            let v_row_n = (j + 1) * nx;
            for i in 0..nx {
                let div = (u_star[u_row + i + 1] - u_star[u_row + i]) * inv_dx
                    + (v_star[v_row_n + i] - v_star[p_row + i]) * inv_dy;
                rhs[p_row + i] = -div * inv_dt;
            }
        }

        let mut pressure = if let Some(workers) = red_black_workers {
            self.solve_pressure_red_black(&rhs, sor_iters, sor_omega, workers)?
        } else {
            let mut pressure = self.p.clone();
            let inv_interior = 1.0 / (2.0 * inv_dx2 + 2.0 * inv_dy2);
            let inv_horiz_wall = 1.0 / (2.0 * inv_dx2 + inv_dy2);
            let inv_vert_wall = 1.0 / (inv_dx2 + 2.0 * inv_dy2);
            let inv_corner = 1.0 / (inv_dx2 + inv_dy2);
            let last_x = nx - 1;
            let last_y = ny - 1;
            for _ in 0..sor_iters {
                // Bottom row (j = 0)
                {
                    let sum_nb = pressure[1] * inv_dx2 + pressure[nx] * inv_dy2;
                    let p_gs = (sum_nb + rhs[0]) * inv_corner;
                    pressure[0] += sor_omega * (p_gs - pressure[0]);
                    for i in 1..last_x {
                        let sum_nb = (pressure[i - 1] + pressure[i + 1]) * inv_dx2
                            + pressure[nx + i] * inv_dy2;
                        let p_gs = (sum_nb + rhs[i]) * inv_horiz_wall;
                        pressure[i] += sor_omega * (p_gs - pressure[i]);
                    }
                    let sum_nb = pressure[last_x - 1] * inv_dx2 + pressure[nx + last_x] * inv_dy2;
                    let p_gs = (sum_nb + rhs[last_x]) * inv_corner;
                    pressure[last_x] += sor_omega * (p_gs - pressure[last_x]);
                }
                // Interior rows (1..ny-1): branchless interior loop
                for j in 1..last_y {
                    let row = j * nx;
                    let prev_row = row - nx;
                    let next_row = row + nx;
                    {
                        let sum_nb = pressure[row + 1] * inv_dx2
                            + (pressure[prev_row] + pressure[next_row]) * inv_dy2;
                        let p_gs = (sum_nb + rhs[row]) * inv_vert_wall;
                        pressure[row] += sor_omega * (p_gs - pressure[row]);
                    }
                    let mut left = pressure[row];
                    for i in 1..last_x {
                        let idx = row + i;
                        let sum_nb = (left + pressure[idx + 1]) * inv_dx2
                            + (pressure[prev_row + i] + pressure[next_row + i]) * inv_dy2;
                        let p_gs = (sum_nb + rhs[idx]) * inv_interior;
                        left = pressure[idx] + sor_omega * (p_gs - pressure[idx]);
                        pressure[idx] = left;
                    }
                    {
                        let idx = row + last_x;
                        let sum_nb = left * inv_dx2
                            + (pressure[prev_row + last_x] + pressure[next_row + last_x]) * inv_dy2;
                        let p_gs = (sum_nb + rhs[idx]) * inv_vert_wall;
                        pressure[idx] += sor_omega * (p_gs - pressure[idx]);
                    }
                }
                // Top row (j = ny - 1)
                {
                    let row = last_y * nx;
                    let prev_row = row - nx;
                    let sum_nb = pressure[row + 1] * inv_dx2 + pressure[prev_row] * inv_dy2;
                    let p_gs = (sum_nb + rhs[row]) * inv_corner;
                    pressure[row] += sor_omega * (p_gs - pressure[row]);
                    for i in 1..last_x {
                        let idx = row + i;
                        let sum_nb = (pressure[idx - 1] + pressure[idx + 1]) * inv_dx2
                            + pressure[prev_row + i] * inv_dy2;
                        let p_gs = (sum_nb + rhs[idx]) * inv_horiz_wall;
                        pressure[idx] += sor_omega * (p_gs - pressure[idx]);
                    }
                    let idx = row + last_x;
                    let sum_nb =
                        pressure[idx - 1] * inv_dx2 + pressure[prev_row + last_x] * inv_dy2;
                    let p_gs = (sum_nb + rhs[idx]) * inv_corner;
                    pressure[idx] += sor_omega * (p_gs - pressure[idx]);
                }
            }
            pressure
        };
        // Gauge pin to avoid mean pressure drift
        let p0 = pressure[0];
        for pv in &mut pressure {
            *pv -= p0;
            if !pv.is_finite() {
                return Err(CfdError::InvalidPhysics("non-finite pressure"));
            }
        }

        // 4. Velocity projection
        for j in 0..self.ny {
            for i in 1..self.nx {
                let dp_dx = (pressure[j * self.nx + i] - pressure[j * self.nx + i - 1]) * inv_dx;
                u_star[j * (self.nx + 1) + i] -= dt * dp_dx;
            }
        }
        for j in 1..self.ny {
            for i in 0..self.nx {
                let dp_dy = (pressure[j * self.nx + i] - pressure[(j - 1) * self.nx + i]) * inv_dy;
                v_star[j * self.nx + i] -= dt * dp_dy;
            }
        }

        // Measure max cell divergence
        let mut max_div = 0.0_f64;
        for j in 0..self.ny {
            for i in 0..self.nx {
                let div = (u_star[j * (self.nx + 1) + i + 1] - u_star[j * (self.nx + 1) + i])
                    * inv_dx
                    + (v_star[(j + 1) * self.nx + i] - v_star[j * self.nx + i]) * inv_dy;
                if !div.is_finite() {
                    return Err(CfdError::InvalidPhysics("non-finite divergence"));
                }
                max_div = max_div.max(div.abs());
            }
        }
        self.u = u_star;
        self.v = v_star;
        self.p = pressure;
        Ok(max_div)
    }

    /// Interpolates horizontal velocity `u(lx/2, y)` along the vertical centerline.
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
        let row = |j| {
            let left = self.u_at(i_mid as isize, j);
            if self.nx.is_multiple_of(2) {
                left
            } else {
                0.5 * (left + self.u_at(i_mid as isize + 1, j))
            }
        };
        let u0 = row(j0);
        let u1 = row(j0 + 1);
        u0 * (1.0 - a) + u1 * a
    }

    /// Interpolates vertical velocity `v(x, ly/2)` along the horizontal centerline.
    #[must_use]
    pub fn sample_v_horizontal_centerline(&self, x: f64) -> f64 {
        let j_mid = self.ny / 2;
        if x <= 0.0 || x >= self.lx {
            return 0.0;
        }
        let f = x / self.dx - 0.5;
        let i0 = f.floor() as isize;
        let a = f - i0 as f64;
        let column = |i| {
            let bottom = self.v_at(i, j_mid as isize);
            if self.ny.is_multiple_of(2) {
                bottom
            } else {
                0.5 * (bottom + self.v_at(i, j_mid as isize + 1))
            }
        };
        let v0 = column(i0);
        let v1 = column(i0 + 1);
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
    if ny < 4
        || !height.is_finite()
        || height <= 0.0
        || !mu.is_finite()
        || mu <= 0.0
        || !neg_dp_dx.is_finite()
    {
        return Err(CfdError::InvalidPhysics("invalid Poiseuille parameters"));
    }
    let dy = height / ny as f64;
    let inv_dy2 = 1.0 / (dy * dy);
    let dt = 0.25 * dy * dy / mu;
    let mut u = vec![0.0_f64; ny + 1];
    let mut next = vec![0.0_f64; ny + 1];
    for _ in 0..steps {
        for j in 1..ny {
            let lap = (u[j + 1] - 2.0 * u[j] + u[j - 1]) * inv_dy2;
            next[j] = u[j] + dt * (mu * lap + neg_dp_dx);
        }
        std::mem::swap(&mut u, &mut next);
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
