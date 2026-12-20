//! Level-set grid with fast-sweeping redistancing.
//!
//! [`LevelSet3`] stores a signed scalar field `phi` on the nodes of a uniform
//! grid, x-fastest (`index = i + nx * (j + ny * k)`). Negative values are
//! inside, non-negative values are outside.
//!
//! Every operation is deterministic and single-threaded. Only IEEE-exact
//! arithmetic (`+ - * /` and `sqrt`) is used for stored results; the smeared
//! Heaviside uses a local polynomial sine so volumes are bit-identical across
//! platforms instead of depending on the platform `libm`.
//!
//! The grid keeps its fields private so that `phi.len() == nx * ny * nz` and
//! "every value is finite" hold for every instance.

use std::fmt;

/// Errors reported by [`LevelSet3`] constructors and queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LevelSetError {
    /// One of `nx`, `ny`, `nz` is zero.
    ZeroDim,
    /// The spacing `dx` is NaN, infinite, zero or negative.
    NonFiniteSpacing,
    /// Value count or grid layout does not match (including `nx*ny*nz` overflow
    /// and boolean operations on grids with different dims, spacing or origin).
    SizeMismatch,
    /// An input (coordinate, value, velocity, time step, ...) is NaN or infinite,
    /// or a computed back-trace left the finite range.
    NonFinite,
    /// A node index is outside the grid.
    OutOfBounds,
    /// A geometric parameter is degenerate (zero plane normal, negative radius).
    Degenerate,
}

impl fmt::Display for LevelSetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = match self {
            Self::ZeroDim => "level-set grid dimension is zero",
            Self::NonFiniteSpacing => "level-set spacing must be finite and positive",
            Self::SizeMismatch => "level-set size or grid layout mismatch",
            Self::NonFinite => "level-set input is not finite",
            Self::OutOfBounds => "level-set node index out of bounds",
            Self::Degenerate => "level-set geometric parameter is degenerate",
        };
        f.write_str(msg)
    }
}

impl std::error::Error for LevelSetError {}

/// Signed distance-like field on a uniform node grid, stored x-fastest.
#[derive(Debug, Clone, PartialEq)]
pub struct LevelSet3 {
    nx: usize,
    ny: usize,
    nz: usize,
    dx: f64,
    origin: [f64; 3],
    phi: Vec<f64>,
}

fn check_finite3(p: [f64; 3]) -> Result<(), LevelSetError> {
    if p.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(LevelSetError::NonFinite)
    }
}

fn check_layout(
    nx: usize,
    ny: usize,
    nz: usize,
    dx: f64,
    origin: [f64; 3],
) -> Result<usize, LevelSetError> {
    if nx == 0 || ny == 0 || nz == 0 {
        return Err(LevelSetError::ZeroDim);
    }
    if !(dx.is_finite() && dx > 0.0) {
        return Err(LevelSetError::NonFiniteSpacing);
    }
    check_finite3(origin)?;
    let len = nx
        .checked_mul(ny)
        .and_then(|v| v.checked_mul(nz))
        .ok_or(LevelSetError::SizeMismatch)?;
    // `redistance` clamps unreached nodes to `max_extent`, so it must be
    // finite for the "every value is finite" invariant to hold.
    if !grid_extent(nx, ny, nz, dx).is_finite() {
        return Err(LevelSetError::NonFiniteSpacing);
    }
    Ok(len)
}

/// `dx * sqrt(nx^2 + ny^2 + nz^2)`; see [`LevelSet3::max_extent`].
fn grid_extent(nx: usize, ny: usize, nz: usize, dx: f64) -> f64 {
    let (x, y, z) = (nx as f64, ny as f64, nz as f64);
    dx * (x * x + y * y + z * z).sqrt()
}

/// `true` when `phi` counts as inside (strictly negative).
fn inside(v: f64) -> bool {
    v < 0.0
}

/// Deterministic `sin(x)` for `x` in `[-pi, pi]` using only `+ - * /`.
fn det_sin(x: f64) -> f64 {
    use std::f64::consts::PI;
    // Reflect into [-pi/2, pi/2] where the Taylor series converges quickly.
    let y = if x > PI / 2.0 {
        PI - x
    } else if x < -PI / 2.0 {
        -PI - x
    } else {
        x
    };
    let y2 = y * y;
    // Horner form of the Taylor series up to y^19 (error < 1e-16 on [-pi/2, pi/2]).
    let mut acc = 1.0;
    let mut n = 19.0;
    while n > 1.0 {
        acc = 1.0 - acc * y2 / (n * (n - 1.0));
        n -= 2.0;
    }
    y * acc
}

impl LevelSet3 {
    /// Grid filled with the constant `fill`.
    pub fn new(
        nx: usize,
        ny: usize,
        nz: usize,
        dx: f64,
        origin: [f64; 3],
        fill: f64,
    ) -> Result<Self, LevelSetError> {
        let len = check_layout(nx, ny, nz, dx, origin)?;
        if !fill.is_finite() {
            return Err(LevelSetError::NonFinite);
        }
        Ok(Self {
            nx,
            ny,
            nz,
            dx,
            origin,
            phi: vec![fill; len],
        })
    }

    /// Grid built from explicit x-fastest values.
    pub fn from_values(
        nx: usize,
        ny: usize,
        nz: usize,
        dx: f64,
        origin: [f64; 3],
        phi: Vec<f64>,
    ) -> Result<Self, LevelSetError> {
        let len = check_layout(nx, ny, nz, dx, origin)?;
        if phi.len() != len {
            return Err(LevelSetError::SizeMismatch);
        }
        if !phi.iter().all(|v| v.is_finite()) {
            return Err(LevelSetError::NonFinite);
        }
        Ok(Self {
            nx,
            ny,
            nz,
            dx,
            origin,
            phi,
        })
    }

    /// Grid sampled from `f` at every node position (x-fastest evaluation order).
    pub fn from_fn<F: FnMut([f64; 3]) -> f64>(
        nx: usize,
        ny: usize,
        nz: usize,
        dx: f64,
        origin: [f64; 3],
        mut f: F,
    ) -> Result<Self, LevelSetError> {
        let len = check_layout(nx, ny, nz, dx, origin)?;
        let mut phi = Vec::with_capacity(len);
        for k in 0..nz {
            for j in 0..ny {
                for i in 0..nx {
                    let p = [
                        origin[0] + i as f64 * dx,
                        origin[1] + j as f64 * dx,
                        origin[2] + k as f64 * dx,
                    ];
                    let v = f(p);
                    if !v.is_finite() {
                        return Err(LevelSetError::NonFinite);
                    }
                    phi.push(v);
                }
            }
        }
        Ok(Self {
            nx,
            ny,
            nz,
            dx,
            origin,
            phi,
        })
    }

    /// Exact signed distance to a sphere: `|p - center| - r`.
    pub fn sphere(
        nx: usize,
        ny: usize,
        nz: usize,
        dx: f64,
        origin: [f64; 3],
        center: [f64; 3],
        r: f64,
    ) -> Result<Self, LevelSetError> {
        check_finite3(center)?;
        if !r.is_finite() {
            return Err(LevelSetError::NonFinite);
        }
        if r < 0.0 {
            return Err(LevelSetError::Degenerate);
        }
        Self::from_fn(nx, ny, nz, dx, origin, |p| {
            let d = [p[0] - center[0], p[1] - center[1], p[2] - center[2]];
            (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() - r
        })
    }

    /// Exact signed distance to the plane `n_hat . p = d` (`n` is normalized
    /// first; the inside is where `n_hat . p < d`).
    pub fn plane(
        nx: usize,
        ny: usize,
        nz: usize,
        dx: f64,
        origin: [f64; 3],
        n: [f64; 3],
        d: f64,
    ) -> Result<Self, LevelSetError> {
        check_finite3(n)?;
        if !d.is_finite() {
            return Err(LevelSetError::NonFinite);
        }
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if !(len.is_finite() && len > 0.0) {
            return Err(LevelSetError::Degenerate);
        }
        let nh = [n[0] / len, n[1] / len, n[2] / len];
        Self::from_fn(nx, ny, nz, dx, origin, |p| {
            nh[0] * p[0] + nh[1] * p[1] + nh[2] * p[2] - d
        })
    }

    /// Node count along x.
    pub fn nx(&self) -> usize {
        self.nx
    }

    /// Node count along y.
    pub fn ny(&self) -> usize {
        self.ny
    }

    /// Node count along z.
    pub fn nz(&self) -> usize {
        self.nz
    }

    /// Node spacing.
    pub fn dx(&self) -> f64 {
        self.dx
    }

    /// Position of node `(0, 0, 0)`.
    pub fn origin(&self) -> [f64; 3] {
        self.origin
    }

    /// All values, x-fastest.
    pub fn phi(&self) -> &[f64] {
        &self.phi
    }

    /// Total node count.
    pub fn len(&self) -> usize {
        self.phi.len()
    }

    /// Always `false`: a grid has at least one node.
    pub fn is_empty(&self) -> bool {
        self.phi.is_empty()
    }

    /// Clamp value used for cells no interface distance reaches:
    /// `dx * sqrt(nx^2 + ny^2 + nz^2)`, which exceeds every in-grid distance.
    pub fn max_extent(&self) -> f64 {
        grid_extent(self.nx, self.ny, self.nz, self.dx)
    }

    /// Linear index of node `(i, j, k)`, or `None` when out of bounds.
    pub fn index(&self, i: usize, j: usize, k: usize) -> Option<usize> {
        if i < self.nx && j < self.ny && k < self.nz {
            Some(i + self.nx * (j + self.ny * k))
        } else {
            None
        }
    }

    /// World position of node `(i, j, k)`.
    pub fn node_position(&self, i: usize, j: usize, k: usize) -> Result<[f64; 3], LevelSetError> {
        self.index(i, j, k).ok_or(LevelSetError::OutOfBounds)?;
        Ok(self.pos(i, j, k))
    }

    fn pos(&self, i: usize, j: usize, k: usize) -> [f64; 3] {
        [
            self.origin[0] + i as f64 * self.dx,
            self.origin[1] + j as f64 * self.dx,
            self.origin[2] + k as f64 * self.dx,
        ]
    }

    /// Value at node `(i, j, k)`.
    pub fn get(&self, i: usize, j: usize, k: usize) -> Result<f64, LevelSetError> {
        self.index(i, j, k)
            .map(|idx| self.phi[idx])
            .ok_or(LevelSetError::OutOfBounds)
    }

    /// Store `v` at node `(i, j, k)`.
    pub fn set(&mut self, i: usize, j: usize, k: usize, v: f64) -> Result<(), LevelSetError> {
        if !v.is_finite() {
            return Err(LevelSetError::NonFinite);
        }
        let idx = self.index(i, j, k).ok_or(LevelSetError::OutOfBounds)?;
        self.phi[idx] = v;
        Ok(())
    }

    /// Per-axis base node and weight for a clamped trilinear lookup.
    fn axis_coord(&self, p: f64, origin: f64, n: usize) -> (usize, usize, f64) {
        let max = (n - 1) as f64;
        let mut f = (p - origin) / self.dx;
        // Snap round-off so samples at node positions are exact.
        let r = f.round();
        if (f - r).abs() <= 1e-9 {
            f = r;
        }
        let f = f.clamp(0.0, max);
        if n == 1 {
            return (0, 0, 0.0);
        }
        let i0 = (f.floor() as usize).min(n - 2);
        (i0, i0 + 1, f - i0 as f64)
    }

    fn trilinear<F: Fn(usize, usize, usize) -> f64>(&self, p: [f64; 3], val: F) -> f64 {
        let (i0, i1, tx) = self.axis_coord(p[0], self.origin[0], self.nx);
        let (j0, j1, ty) = self.axis_coord(p[1], self.origin[1], self.ny);
        let (k0, k1, tz) = self.axis_coord(p[2], self.origin[2], self.nz);
        let lerp = |a: f64, b: f64, t: f64| (1.0 - t) * a + t * b;
        let c00 = lerp(val(i0, j0, k0), val(i1, j0, k0), tx);
        let c10 = lerp(val(i0, j1, k0), val(i1, j1, k0), tx);
        let c01 = lerp(val(i0, j0, k1), val(i1, j0, k1), tx);
        let c11 = lerp(val(i0, j1, k1), val(i1, j1, k1), tx);
        lerp(lerp(c00, c10, ty), lerp(c01, c11, ty), tz)
    }

    fn at(&self, i: usize, j: usize, k: usize) -> f64 {
        self.phi[i + self.nx * (j + self.ny * k)]
    }

    /// Clamped trilinear interpolation of `phi` at `p`.
    pub fn sample(&self, p: [f64; 3]) -> Result<f64, LevelSetError> {
        check_finite3(p)?;
        Ok(self.trilinear(p, |i, j, k| self.at(i, j, k)))
    }

    /// Finite-difference derivative along one axis at a node: central inside,
    /// one-sided at the borders, zero for a single-node axis.
    fn node_derivative(&self, i: usize, j: usize, k: usize, axis: usize) -> f64 {
        let n = [self.nx, self.ny, self.nz][axis];
        if n < 2 {
            return 0.0;
        }
        let c = [i, j, k][axis];
        let shifted = |m: usize| match axis {
            0 => self.at(m, j, k),
            1 => self.at(i, m, k),
            _ => self.at(i, j, m),
        };
        if c == 0 {
            (shifted(1) - shifted(0)) / self.dx
        } else if c == n - 1 {
            (shifted(c) - shifted(c - 1)) / self.dx
        } else {
            (shifted(c + 1) - shifted(c - 1)) / (2.0 * self.dx)
        }
    }

    /// Gradient of `phi` at `p`: node finite differences (central inside,
    /// one-sided at borders) interpolated trilinearly with clamping.
    pub fn gradient(&self, p: [f64; 3]) -> Result<[f64; 3], LevelSetError> {
        check_finite3(p)?;
        let mut g = [0.0; 3];
        for (axis, out) in g.iter_mut().enumerate() {
            *out = self.trilinear(p, |i, j, k| self.node_derivative(i, j, k, axis));
        }
        Ok(g)
    }

    /// Normalized gradient at `p`; the zero vector when the gradient is degenerate.
    pub fn normal(&self, p: [f64; 3]) -> Result<[f64; 3], LevelSetError> {
        let g = self.gradient(p)?;
        let len = (g[0] * g[0] + g[1] * g[1] + g[2] * g[2]).sqrt();
        if !(len.is_finite() && len > 1e-12) {
            return Ok([0.0; 3]);
        }
        Ok([g[0] / len, g[1] / len, g[2] / len])
    }

    /// `true` when the sampled `phi` at `p` is negative.
    pub fn is_inside(&self, p: [f64; 3]) -> Result<bool, LevelSetError> {
        Ok(inside(self.sample(p)?))
    }

    /// Neighbor indices along `axis` (lower, upper) for node `(i, j, k)`.
    fn axis_neighbors(&self, i: usize, j: usize, k: usize, axis: usize) -> [Option<usize>; 2] {
        let (c, n, stride) = match axis {
            0 => (i, self.nx, 1),
            1 => (j, self.ny, self.nx),
            _ => (k, self.nz, self.nx * self.ny),
        };
        let idx = i + self.nx * (j + self.ny * k);
        [
            (c > 0).then(|| idx - stride),
            (c + 1 < n).then(|| idx + stride),
        ]
    }

    /// Distance from the node to the interface estimated by linear
    /// interpolation along each axis with a sign change, combined as
    /// `1 / sqrt(sum 1 / d_a^2)` (exact for planar interfaces). `None` when
    /// the node has no 6-neighbor across the interface.
    ///
    /// Both steps are evaluated in scaled form so that no intermediate
    /// overflows or underflows for any finite `phi` and `dx`: the straddle
    /// ratio `|v| / (|v| + |w|)` is computed relative to `max(|v|, |w|)`, and
    /// the axis distances are combined relative to their minimum `d_min` as
    /// `d_min / sqrt(sum (d_min / d_a)^2)`, where every ratio lies in `(0, 1]`.
    fn interface_distance(&self, i: usize, j: usize, k: usize) -> Option<f64> {
        let idx = i + self.nx * (j + self.ny * k);
        let v = self.phi[idx];
        let av = v.abs();
        let mut dists = [0.0; 3];
        let mut m = 0;
        for axis in 0..3 {
            let mut best = f64::INFINITY;
            for nb in self.axis_neighbors(i, j, k, axis).into_iter().flatten() {
                let w = self.phi[nb];
                if inside(v) != inside(w) {
                    // v and w straddle zero with v != w, so scale > 0 and the
                    // scaled sum lies in [1, 2].
                    let aw = w.abs();
                    let scale = av.max(aw);
                    let (sv, sw) = (av / scale, aw / scale);
                    let theta = sv / (sv + sw);
                    best = best.min(theta * self.dx);
                }
            }
            if best.is_finite() {
                if best <= 0.0 {
                    return Some(0.0);
                }
                dists[m] = best;
                m += 1;
            }
        }
        if m == 0 {
            return None;
        }
        let dists = &dists[..m];
        let d_min = dists.iter().copied().fold(f64::INFINITY, f64::min);
        let sum: f64 = dists
            .iter()
            .map(|&d| {
                let r = d_min / d;
                r * r
            })
            .sum();
        Some(d_min / sum.sqrt())
    }

    /// Sorted node indices that have a sign change with a 6-neighbor; these
    /// are the cells frozen by [`redistance`](Self::redistance).
    pub fn interface_cells(&self) -> Vec<usize> {
        let mut out = Vec::new();
        for k in 0..self.nz {
            for j in 0..self.ny {
                for i in 0..self.nx {
                    let idx = i + self.nx * (j + self.ny * k);
                    let v = inside(self.phi[idx]);
                    let crosses = (0..3).any(|axis| {
                        self.axis_neighbors(i, j, k, axis)
                            .into_iter()
                            .flatten()
                            .any(|nb| inside(self.phi[nb]) != v)
                    });
                    if crosses {
                        out.push(idx);
                    }
                }
            }
        }
        out
    }

    /// Godunov upwind solve of `sum ((u - a_m) / h)^2 = 1` over the sorted
    /// finite upwind values `a`.
    ///
    /// Solved in the normalized unknown `x = (u - a[0]) / h` with offsets
    /// `d_m = (a[m] - a[0]) / h`, so no intermediate squares `h * h` or
    /// `a_m * a_m` can overflow or underflow at extreme spacing. Every term
    /// that is squared is bounded by the accepted root (`x <= sqrt(3)`).
    fn godunov(a: &[f64], h: f64) -> f64 {
        let mut x = 1.0;
        if a.len() >= 2 {
            let d1 = (a[1] - a[0]) / h;
            if d1 < x {
                x = 0.5 * (d1 + (2.0 - d1 * d1).max(0.0).sqrt());
                if a.len() == 3 {
                    let d2 = (a[2] - a[0]) / h;
                    if d2 < x {
                        let s = d1 + d2;
                        let q = d1 * d1 + d2 * d2;
                        let disc = (s * s - 3.0 * (q - 1.0)).max(0.0);
                        x = (s + disc.sqrt()) / 3.0;
                    }
                }
            }
        }
        a[0] + h * x
    }

    /// Reinitialize `phi` to a signed distance with Zhao's fast sweeping
    /// method on `|grad phi| = 1`.
    ///
    /// Nodes with a sign change to a 6-neighbor are frozen at their
    /// interpolated interface distance. All other nodes start at infinity and
    /// are relaxed by `sweeps` passes of the 8 Gauss-Seidel sweep orderings
    /// (x innermost, z outermost). Signs are preserved; nodes the sweeps never
    /// reach (no interface, or `sweeps == 0`) become `sign * max_extent()`.
    pub fn redistance(&mut self, sweeps: usize) {
        let len = self.phi.len();
        let mut dist = vec![f64::INFINITY; len];
        let mut frozen = vec![false; len];
        for k in 0..self.nz {
            for j in 0..self.ny {
                for i in 0..self.nx {
                    if let Some(d) = self.interface_distance(i, j, k) {
                        let idx = i + self.nx * (j + self.ny * k);
                        dist[idx] = d;
                        frozen[idx] = true;
                    }
                }
            }
        }

        let ordered = |n: usize, rev: bool, t: usize| if rev { n - 1 - t } else { t };
        for _ in 0..sweeps {
            for order in 0..8u8 {
                let (rx, ry, rz) = (order & 1 != 0, order & 2 != 0, order & 4 != 0);
                for tk in 0..self.nz {
                    let k = ordered(self.nz, rz, tk);
                    for tj in 0..self.ny {
                        let j = ordered(self.ny, ry, tj);
                        for ti in 0..self.nx {
                            let i = ordered(self.nx, rx, ti);
                            let idx = i + self.nx * (j + self.ny * k);
                            if frozen[idx] {
                                continue;
                            }
                            let mut a = [0.0; 3];
                            let mut m = 0;
                            for axis in 0..3 {
                                let best = self
                                    .axis_neighbors(i, j, k, axis)
                                    .into_iter()
                                    .flatten()
                                    .map(|nb| dist[nb])
                                    .fold(f64::INFINITY, f64::min);
                                if best.is_finite() {
                                    a[m] = best;
                                    m += 1;
                                }
                            }
                            if m == 0 {
                                continue;
                            }
                            let a = &mut a[..m];
                            a.sort_by(f64::total_cmp);
                            let u = Self::godunov(a, self.dx);
                            if u < dist[idx] {
                                dist[idx] = u;
                            }
                        }
                    }
                }
            }
        }

        let cap = self.max_extent();
        for (v, d) in self.phi.iter_mut().zip(dist) {
            let d = d.min(cap);
            if inside(*v) {
                // A zero distance would flip an inside node to outside; keep
                // the original (tiny) negative value in that degenerate case.
                if d > 0.0 {
                    *v = -d;
                }
            } else {
                *v = d;
            }
        }
    }

    fn check_same_grid(&self, other: &Self) -> Result<(), LevelSetError> {
        let same = self.nx == other.nx
            && self.ny == other.ny
            && self.nz == other.nz
            && self.dx.to_bits() == other.dx.to_bits()
            && self
                .origin
                .iter()
                .zip(other.origin)
                .all(|(a, b)| a.to_bits() == b.to_bits());
        if same {
            Ok(())
        } else {
            Err(LevelSetError::SizeMismatch)
        }
    }

    fn combine(&self, other: &Self, op: impl Fn(f64, f64) -> f64) -> Result<Self, LevelSetError> {
        self.check_same_grid(other)?;
        let phi = self
            .phi
            .iter()
            .zip(&other.phi)
            .map(|(&a, &b)| op(a, b))
            .collect();
        Ok(Self {
            phi,
            ..self.clone_layout()
        })
    }

    fn clone_layout(&self) -> Self {
        Self {
            nx: self.nx,
            ny: self.ny,
            nz: self.nz,
            dx: self.dx,
            origin: self.origin,
            phi: Vec::new(),
        }
    }

    /// Union (`min(a, b)`) of two grids with identical layout.
    pub fn union(&self, other: &Self) -> Result<Self, LevelSetError> {
        self.combine(other, f64::min)
    }

    /// Intersection (`max(a, b)`) of two grids with identical layout.
    pub fn intersect(&self, other: &Self) -> Result<Self, LevelSetError> {
        self.combine(other, f64::max)
    }

    /// Difference `self \ other` (`max(a, -b)`) of two grids with identical layout.
    pub fn subtract(&self, other: &Self) -> Result<Self, LevelSetError> {
        self.combine(other, |a, b| a.max(-b))
    }

    /// Semi-Lagrangian advection by `vel` over `dt`: each node is traced
    /// backward with an RK2 midpoint step and `phi` is resampled there with
    /// clamped trilinear interpolation. On error `self` is left unchanged.
    pub fn advect_semi_lagrangian(
        &mut self,
        vel: impl Fn([f64; 3]) -> [f64; 3],
        dt: f64,
    ) -> Result<(), LevelSetError> {
        if !dt.is_finite() {
            return Err(LevelSetError::NonFinite);
        }
        let mut next = Vec::with_capacity(self.phi.len());
        for k in 0..self.nz {
            for j in 0..self.ny {
                for i in 0..self.nx {
                    let p = self.pos(i, j, k);
                    let v1 = vel(p);
                    check_finite3(v1)?;
                    let mid = [
                        p[0] - 0.5 * dt * v1[0],
                        p[1] - 0.5 * dt * v1[1],
                        p[2] - 0.5 * dt * v1[2],
                    ];
                    check_finite3(mid)?;
                    let v2 = vel(mid);
                    check_finite3(v2)?;
                    let back = [p[0] - dt * v2[0], p[1] - dt * v2[1], p[2] - dt * v2[2]];
                    next.push(self.sample(back)?);
                }
            }
        }
        self.phi = next;
        Ok(())
    }

    /// Inside volume `sum (1 - H_eps(phi)) * dx^3` with the smeared Heaviside
    /// `H_eps`, `eps = 1.5 dx`.
    pub fn volume_inside(&self) -> f64 {
        use std::f64::consts::PI;
        let eps = 1.5 * self.dx;
        let cell = self.dx * self.dx * self.dx;
        let mut sum = 0.0;
        for &v in &self.phi {
            let h = if v < -eps {
                0.0
            } else if v > eps {
                1.0
            } else {
                0.5 * (1.0 + v / eps + det_sin(PI * v / eps) / PI)
            };
            sum += 1.0 - h;
        }
        sum * cell
    }
}

#[cfg(test)]
mod tests {
    use super::det_sin;

    #[test]
    fn det_sin_matches_std_within_round_off() {
        let mut x = -std::f64::consts::PI;
        while x <= std::f64::consts::PI {
            assert!((det_sin(x) - x.sin()).abs() < 1e-14, "x = {x}");
            x += 0.01;
        }
    }
}
