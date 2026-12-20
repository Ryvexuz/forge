//! Topological mirror symmetry mapping for sculpt meshes.
//!
//! Builds a deterministic mirror correspondence across an axis-aligned symmetry plane using a
//! uniform spatial hash grid backed by `BTreeMap`, with mutual-pair involution enforcement,
//! exact center-plane snapping, mesh symmetrization, and brush displacement mirroring.

use std::collections::BTreeMap;
use std::fmt;

/// Maximum magnitude for quantized spatial-grid cell coordinates (`2^61`),
/// exact in both `i64` and `f64`, with ample headroom for `+-1` neighbor queries.
const CELL_CLAMP: i64 = 1_i64 << 61;
const CELL_CLAMP_F64: f64 = CELL_CLAMP as f64;

/// Cardinal mirror plane axis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymmetryAxis {
    /// Mirror across the YZ plane (`x = origin[0]`).
    X,
    /// Mirror across the XZ plane (`y = origin[1]`).
    Y,
    /// Mirror across the XY plane (`z = origin[2]`).
    Z,
}

impl SymmetryAxis {
    /// Returns the coordinate index corresponding to this axis (`0`, `1`, or `2`).
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::X => 0,
            Self::Y => 1,
            Self::Z => 2,
        }
    }

    /// Returns the signed distance of `point` from the symmetry plane passing through `origin`.
    #[must_use]
    pub fn signed_distance(self, point: [f64; 3], origin: [f64; 3]) -> f64 {
        let idx = self.index();
        point[idx] - origin[idx]
    }

    /// Reflects `point` across the symmetry plane passing through `origin`.
    #[must_use]
    pub fn reflect_point(self, point: [f64; 3], origin: [f64; 3]) -> [f64; 3] {
        let idx = self.index();
        let mut reflected = point;
        let mirrored = origin[idx] - (point[idx] - origin[idx]);
        reflected[idx] = normalize_zero(mirrored);
        reflected
    }

    /// Reflects a displacement or direction vector across the symmetry plane.
    #[must_use]
    pub fn reflect_vector(self, vector: [f64; 3]) -> [f64; 3] {
        let idx = self.index();
        let mut reflected = vector;
        reflected[idx] = normalize_zero(-vector[idx]);
        reflected
    }

    /// Projects `point` orthogonally onto the symmetry plane passing through `origin`.
    #[must_use]
    pub fn project_onto_plane(self, point: [f64; 3], origin: [f64; 3]) -> [f64; 3] {
        let idx = self.index();
        let mut projected = point;
        projected[idx] = normalize_zero(origin[idx]);
        projected
    }
}

/// Authoritative half-space used as the source side when symmetrizing vertex positions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SymmetrySide {
    /// Copy positions from the positive half-space (`coord > origin`) to the negative half-space.
    Positive,
    /// Copy positions from the negative half-space (`coord < origin`) to the positive half-space.
    Negative,
}

/// Configuration for building a [`SymmetryMap`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SymmetryOptions {
    /// Axis normal to the symmetry plane.
    pub axis: SymmetryAxis,
    /// Euclidean matching and center-plane snap tolerance (must be finite and strictly positive).
    pub tolerance: f64,
    /// Point on the symmetry plane.
    pub origin: [f64; 3],
}

impl SymmetryOptions {
    /// Constructs a new [`SymmetryOptions`] with the given axis, tolerance, and origin.
    #[must_use]
    pub const fn new(axis: SymmetryAxis, tolerance: f64, origin: [f64; 3]) -> Self {
        Self {
            axis,
            tolerance,
            origin,
        }
    }
}

impl Default for SymmetryOptions {
    fn default() -> Self {
        Self {
            axis: SymmetryAxis::X,
            tolerance: 1e-4,
            origin: [0.0, 0.0, 0.0],
        }
    }
}

/// Validation errors returned by [`SymmetryMap::build`].
#[derive(Debug, Clone, PartialEq)]
pub enum SymmetryError {
    /// Input vertex position slice was empty.
    EmptyPositions,
    /// Input vertex count exceeds `u32::MAX`.
    TooManyVertices(usize),
    /// Tolerance was non-finite, zero, negative, or overflowed spatial grid cell size.
    InvalidTolerance(f64),
    /// Origin contained a non-finite coordinate (`NaN` or infinity).
    NonFiniteOrigin,
    /// A vertex position contained a non-finite coordinate or overflowed plane-relative arithmetic.
    NonFiniteCoordinate { vertex: usize },
}

impl fmt::Display for SymmetryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPositions => write!(f, "vertex positions must not be empty"),
            Self::TooManyVertices(n) => {
                write!(f, "vertex count {n} exceeds u32::MAX")
            }
            Self::InvalidTolerance(t) => {
                write!(f, "symmetry tolerance must be finite and positive, got {t}")
            }
            Self::NonFiniteOrigin => write!(f, "symmetry origin contains non-finite coordinates"),
            Self::NonFiniteCoordinate { vertex } => {
                write!(
                    f,
                    "vertex {vertex} has non-finite or overflowing coordinates"
                )
            }
        }
    }
}

impl std::error::Error for SymmetryError {}

/// Topological mirror correspondence across a symmetry plane.
///
/// Invariants guaranteed for every map constructed via [`SymmetryMap::build`]:
/// - **Involution**: whenever `mirror_of[i] == Some(j)`, `mirror_of[j] == Some(i)`.
/// - **Center self-mapping**: `i` is in `center_verts` if and only if `mirror_of[i] == Some(i)`.
/// - **Deterministic ordering**: `center_verts` and [`Self::asymmetric_vertices`] are strictly
///   sorted ascending and never depend on hash iteration order.
#[derive(Debug, Clone, PartialEq)]
pub struct SymmetryMap {
    /// Mirror partner index for each vertex, `Some(i)` for center vertices, or `None` if unmapped.
    pub mirror_of: Vec<Option<u32>>,
    /// Sorted list of vertex indices lying on the symmetry plane (`|d| <= tolerance`).
    pub center_verts: Vec<u32>,
    axis: SymmetryAxis,
    origin: [f64; 3],
    tolerance: f64,
}

impl SymmetryMap {
    /// Builds a deterministic mirror symmetry map over `positions`.
    ///
    /// Uses a uniform spatial hash grid (`cell_size = tolerance * 2.0`) stored in a `BTreeMap`.
    /// Vertices with `|d| <= tolerance` map to themselves as center vertices. Off-plane vertices
    /// query their reflected position in the 3x3x3 cell neighborhood and select the nearest
    /// off-plane candidate within Euclidean distance `<= tolerance` (ties broken by lowest index),
    /// followed by a mutual-pair consistency pass enforcing the involution property.
    pub fn build(positions: &[[f64; 3]], opts: SymmetryOptions) -> Result<Self, SymmetryError> {
        if positions.is_empty() {
            return Err(SymmetryError::EmptyPositions);
        }
        if positions.len() > u32::MAX as usize {
            return Err(SymmetryError::TooManyVertices(positions.len()));
        }
        let tol = opts.tolerance;
        let cell_size = tol * 2.0;
        if !tol.is_finite() || tol <= 0.0 || !cell_size.is_finite() || cell_size <= 0.0 {
            return Err(SymmetryError::InvalidTolerance(tol));
        }
        if !is_finite_vec3(opts.origin) {
            return Err(SymmetryError::NonFiniteOrigin);
        }

        let n = positions.len();
        let axis = opts.axis;
        let axis_idx = axis.index();
        let origin = opts.origin;

        // Validate coordinates and precompute origin-relative coordinates.
        let mut rel_positions = Vec::with_capacity(n);
        for (i, &p) in positions.iter().enumerate() {
            if !is_finite_vec3(p) {
                return Err(SymmetryError::NonFiniteCoordinate { vertex: i });
            }
            let rel = [p[0] - origin[0], p[1] - origin[1], p[2] - origin[2]];
            let reflected_axis = origin[axis_idx] - rel[axis_idx];
            if !is_finite_vec3(rel) || !reflected_axis.is_finite() {
                return Err(SymmetryError::NonFiniteCoordinate { vertex: i });
            }
            rel_positions.push(rel);
        }

        let mut is_center = vec![false; n];
        let mut center_verts = Vec::new();
        let mut grid: BTreeMap<(i64, i64, i64), Vec<u32>> = BTreeMap::new();

        for (i, &rel) in rel_positions.iter().enumerate() {
            let d = rel[axis_idx];
            if d.abs() <= tol {
                is_center[i] = true;
                center_verts.push(i as u32);
            } else {
                let key = cell_key(rel, cell_size);
                grid.entry(key).or_default().push(i as u32);
            }
        }

        // First pass: find nearest mirror candidate for every vertex.
        let mut nearest: Vec<Option<u32>> = vec![None; n];
        for i in 0..n {
            if is_center[i] {
                nearest[i] = Some(i as u32);
                continue;
            }

            let rel_i = rel_positions[i];
            let mut query_rel = rel_i;
            query_rel[axis_idx] = -rel_i[axis_idx];
            let (cx, cy, cz) = cell_key(query_rel, cell_size);

            let pi = positions[i];
            let di = rel_i[axis_idx];
            let mut best: Option<(f64, u32)> = None;

            for dx in -1_i64..=1_i64 {
                for dy in -1_i64..=1_i64 {
                    for dz in -1_i64..=1_i64 {
                        let Some(bucket) = grid.get(&(cx + dx, cy + dy, cz + dz)) else {
                            continue;
                        };
                        for &cand_u32 in bucket {
                            let j = cand_u32 as usize;
                            if j == i {
                                continue;
                            }
                            let pj = positions[j];
                            let dj = rel_positions[j][axis_idx];

                            // Compute symmetric component distances so dist(reflect(p_i), p_j)
                            // is bit-for-bit identical to dist(reflect(p_j), p_i).
                            let delta = symmetric_mirror_delta(pi, pj, di, dj, axis_idx);
                            if !is_finite_vec3(delta) {
                                continue;
                            }
                            let ax = delta[0].abs();
                            let ay = delta[1].abs();
                            let az = delta[2].abs();
                            if ax > tol || ay > tol || az > tol {
                                continue;
                            }

                            // Normalize by tolerance to prevent overflow/underflow of tol^2.
                            let nx = ax / tol;
                            let ny = ay / tol;
                            let nz = az / tol;
                            let norm_sq = nx * nx + ny * ny + nz * nz;
                            if norm_sq <= 1.0 {
                                let is_better = match best {
                                    None => true,
                                    Some((best_dist, best_idx)) => {
                                        norm_sq < best_dist
                                            || (norm_sq == best_dist && cand_u32 < best_idx)
                                    }
                                };
                                if is_better {
                                    best = Some((norm_sq, cand_u32));
                                }
                            }
                        }
                    }
                }
            }

            nearest[i] = best.map(|(_, idx)| idx);
        }

        // Second pass: mutual-pair consistency check enforces the involution invariant.
        let mut mirror_of = vec![None; n];
        for i in 0..n {
            if let Some(j) = nearest[i]
                && nearest[j as usize] == Some(i as u32)
            {
                mirror_of[i] = Some(j);
            }
        }

        Ok(Self {
            mirror_of,
            center_verts,
            axis,
            origin,
            tolerance: tol,
        })
    }

    /// Returns the symmetry axis this map was built for.
    #[must_use]
    pub const fn axis(&self) -> SymmetryAxis {
        self.axis
    }

    /// Returns the symmetry plane origin this map was built for.
    #[must_use]
    pub const fn origin(&self) -> [f64; 3] {
        self.origin
    }

    /// Returns the matching tolerance this map was built with.
    #[must_use]
    pub const fn tolerance(&self) -> f64 {
        self.tolerance
    }

    /// Returns the number of vertices tracked by this map.
    #[must_use]
    pub fn len(&self) -> usize {
        self.mirror_of.len()
    }

    /// Returns `true` if the map tracks zero vertices.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.mirror_of.is_empty()
    }

    /// Returns `true` if `vertex` is a mapped center vertex (`mirror_of[vertex] == Some(vertex)`).
    #[must_use]
    pub fn is_center(&self, vertex: u32) -> bool {
        self.mirror_of
            .get(vertex as usize)
            .is_some_and(|&m| m == Some(vertex))
    }

    /// Produces a symmetrized copy of `positions` by mirroring paired vertices from `side` onto
    /// the opposite half-space and snapping center vertices onto the symmetry plane.
    ///
    /// Unmapped (asymmetric) vertices are preserved unchanged. Never panics even if `positions`
    /// length differs from the map length or contains non-finite coordinates.
    #[must_use]
    pub fn symmetrize(&self, positions: &[[f64; 3]], side: SymmetrySide) -> Vec<[f64; 3]> {
        let mut out = positions.to_vec();
        let axis_idx = self.axis.index();
        let limit = self.mirror_of.len().min(out.len());

        for i in 0..limit {
            let Some(j_u32) = self.mirror_of[i] else {
                continue;
            };
            let j = j_u32 as usize;
            if j >= out.len() {
                continue;
            }
            if j == i {
                if is_finite_vec3(out[i]) {
                    out[i] = self.axis.project_onto_plane(out[i], self.origin);
                }
                continue;
            }
            if i > j {
                continue;
            }

            let pi = positions[i];
            let pj = positions[j];
            if !is_finite_vec3(pi) || !is_finite_vec3(pj) {
                continue;
            }
            let di = pi[axis_idx] - self.origin[axis_idx];
            let dj = pj[axis_idx] - self.origin[axis_idx];
            if !di.is_finite() || !dj.is_finite() {
                continue;
            }

            let (src, dst) = match side {
                SymmetrySide::Positive => {
                    if di >= dj {
                        (i, j)
                    } else {
                        (j, i)
                    }
                }
                SymmetrySide::Negative => {
                    if di <= dj {
                        (i, j)
                    } else {
                        (j, i)
                    }
                }
            };

            let src_pos = positions[src];
            let reflected = self.axis.reflect_point(src_pos, self.origin);
            if is_finite_vec3(reflected) {
                out[src] = src_pos;
                out[dst] = reflected;
            }
        }

        out
    }

    /// Computes the mirrored displacement for `vertex` given displacement `delta`.
    ///
    /// - For a paired off-plane vertex, returns `Some((mirror_vertex, reflected_delta))` with the
    ///   symmetry axis component negated.
    /// - For a center vertex (`mirror_of[vertex] == Some(vertex)`), returns
    ///   `Some((vertex, projected_delta))` with the symmetry axis component zeroed to keep the
    ///   vertex constrained to the symmetry plane.
    /// - Returns `None` if `vertex` is unmapped, out of bounds, or `delta` contains non-finite
    ///   values.
    #[must_use]
    pub fn mirror_displacement(&self, vertex: u32, delta: [f64; 3]) -> Option<(u32, [f64; 3])> {
        if !is_finite_vec3(delta) {
            return None;
        }
        let mirror = (*self.mirror_of.get(vertex as usize)?)?;
        if mirror == vertex {
            let mut projected = delta;
            projected[self.axis.index()] = 0.0;
            Some((vertex, projected))
        } else {
            Some((mirror, self.axis.reflect_vector(delta)))
        }
    }

    /// Returns the fraction of vertices with a valid symmetry mapping in `[0.0, 1.0]`.
    #[must_use]
    pub fn coverage(&self) -> f64 {
        if self.mirror_of.is_empty() {
            return 0.0;
        }
        let mapped = self.mirror_of.iter().filter(|m| m.is_some()).count();
        mapped as f64 / self.mirror_of.len() as f64
    }

    /// Returns all unmapped (asymmetric) vertex indices in ascending order.
    #[must_use]
    pub fn asymmetric_vertices(&self) -> Vec<u32> {
        self.mirror_of
            .iter()
            .enumerate()
            .filter_map(|(i, m)| if m.is_none() { Some(i as u32) } else { None })
            .collect()
    }
}

#[inline]
fn is_finite_vec3(v: [f64; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

#[inline]
fn normalize_zero(v: f64) -> f64 {
    if v == 0.0 { 0.0 } else { v }
}

#[inline]
fn quantize_coord(val: f64, cell_size: f64) -> i64 {
    let scaled = (val / cell_size).floor();
    if scaled >= CELL_CLAMP_F64 {
        CELL_CLAMP
    } else if scaled <= -CELL_CLAMP_F64 {
        -CELL_CLAMP
    } else {
        scaled as i64
    }
}

#[inline]
fn cell_key(rel: [f64; 3], cell_size: f64) -> (i64, i64, i64) {
    (
        quantize_coord(rel[0], cell_size),
        quantize_coord(rel[1], cell_size),
        quantize_coord(rel[2], cell_size),
    )
}

#[inline]
fn symmetric_mirror_delta(
    pi: [f64; 3],
    pj: [f64; 3],
    di: f64,
    dj: f64,
    axis_idx: usize,
) -> [f64; 3] {
    let mut delta = [pi[0] - pj[0], pi[1] - pj[1], pi[2] - pj[2]];
    delta[axis_idx] = di + dj;
    delta
}
