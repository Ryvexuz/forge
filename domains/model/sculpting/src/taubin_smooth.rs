//! Taubin λ|μ volume-preserving smoothing on a standalone indexed triangle mesh.
//!
//! Each iteration applies a shrinking uniform-umbrella Laplacian pass with factor `λ`
//! followed by an inflating pass with factor `μ` (`μ < -λ < 0`). Low-frequency shape is
//! kept, while high-frequency noise is damped, so the mesh does not shrink the way plain
//! Laplacian smoothing does.
//!
//! The module is self-contained: positions are `[f64; 3]` and triangles are `[u32; 3]`
//! indices. Every input is validated before any position is written, so on error the
//! caller's positions are left unchanged. Neighbour lists are sorted, so the result does
//! not depend on triangle order.

/// Hard upper bound on [`SmoothParams::iterations`].
pub const MAX_ITERATIONS: u32 = 10_000;

/// Parameters for [`smooth`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmoothParams {
    /// Shrink factor, in the open interval `(0, 1)`.
    pub lambda: f64,
    /// Inflate factor, in `[-1, 0)`, with `|mu| > lambda`.
    pub mu: f64,
    /// Number of λ|μ pass pairs, at most [`MAX_ITERATIONS`].
    pub iterations: u32,
    /// Keep boundary vertices (on edges used by exactly one triangle) fixed.
    pub pin_boundary: bool,
}

impl Default for SmoothParams {
    fn default() -> Self {
        Self {
            lambda: 0.5,
            mu: -0.53,
            iterations: 10,
            pin_boundary: true,
        }
    }
}

/// Errors reported by the smoothing functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SmoothError {
    /// A position is NaN or infinite, or smoothing would produce one.
    NonFinite { vertex: usize },
    /// Triangle `tri` references a vertex index outside the position array.
    IndexOutOfRange { tri: usize },
    /// Triangle `tri` repeats a vertex index.
    DegenerateIndex { tri: usize },
    /// `lambda` or `mu` is outside its allowed range, or not finite.
    BadParams,
    /// `iterations` exceeds [`MAX_ITERATIONS`].
    TooManyIterations,
}

impl std::fmt::Display for SmoothError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NonFinite { vertex } => write!(f, "non-finite position at vertex {vertex}"),
            Self::IndexOutOfRange { tri } => write!(f, "triangle {tri} has an out-of-range index"),
            Self::DegenerateIndex { tri } => write!(f, "triangle {tri} repeats a vertex index"),
            Self::BadParams => write!(f, "lambda/mu outside the allowed range"),
            Self::TooManyIterations => {
                write!(f, "iterations exceeds the limit of {MAX_ITERATIONS}")
            }
        }
    }
}

impl std::error::Error for SmoothError {}

fn validate_tris(n_verts: usize, tris: &[[u32; 3]]) -> Result<(), SmoothError> {
    for (t, tri) in tris.iter().enumerate() {
        if tri.iter().any(|&i| i as usize >= n_verts) {
            return Err(SmoothError::IndexOutOfRange { tri: t });
        }
        if tri[0] == tri[1] || tri[1] == tri[2] || tri[0] == tri[2] {
            return Err(SmoothError::DegenerateIndex { tri: t });
        }
    }
    Ok(())
}

fn validate_params(p: &SmoothParams) -> Result<(), SmoothError> {
    let lambda_ok = p.lambda.is_finite() && p.lambda > 0.0 && p.lambda < 1.0;
    let mu_ok = p.mu.is_finite() && p.mu >= -1.0 && p.mu < 0.0;
    if !lambda_ok || !mu_ok || -p.mu <= p.lambda {
        return Err(SmoothError::BadParams);
    }
    if p.iterations > MAX_ITERATIONS {
        return Err(SmoothError::TooManyIterations);
    }
    Ok(())
}

fn sorted_undirected_edges(tris: &[[u32; 3]]) -> Vec<u64> {
    let mut edges = Vec::with_capacity(tris.len() * 3);
    for &[a, b, c] in tris {
        for (u, v) in [(a, b), (b, c), (c, a)] {
            let (lo, hi) = if u < v { (u, v) } else { (v, u) };
            edges.push(((lo as u64) << 32) | (hi as u64));
        }
    }
    edges.sort_unstable();
    edges
}

/// Builds a flat CSR sorted-deduplicated adjacency table and optional boundary flags in a single
/// sorted edge pass, avoiding `BTreeMap` and per-vertex heap allocations.
fn build_csr_and_boundary(
    n_verts: usize,
    tris: &[[u32; 3]],
    pin_boundary: bool,
) -> (Vec<u32>, Vec<u32>, Vec<bool>) {
    let edges = sorted_undirected_edges(tris);
    let mut deg = vec![0u32; n_verts];
    let mut fixed = vec![false; n_verts];
    let mut unique_edges: Vec<(u32, u32)> = Vec::with_capacity(edges.len() / 2 + 16);

    let mut i = 0_usize;
    let len = edges.len();
    while i < len {
        let e = edges[i];
        let mut j = i + 1;
        while j < len && edges[j] == e {
            j += 1;
        }
        let lo = (e >> 32) as u32;
        let hi = (e & 0xffff_ffff) as u32;
        deg[lo as usize] += 1;
        deg[hi as usize] += 1;
        if pin_boundary && j - i == 1 {
            fixed[lo as usize] = true;
            fixed[hi as usize] = true;
        }
        unique_edges.push((lo, hi));
        i = j;
    }

    let mut offsets = Vec::with_capacity(n_verts + 1);
    let mut acc = 0u32;
    for &d in &deg {
        offsets.push(acc);
        acc += d;
    }
    offsets.push(acc);

    let mut cursor = offsets[..n_verts].to_vec();
    let mut nbrs = vec![0u32; acc as usize];
    for &(lo, hi) in &unique_edges {
        let pos_lo = cursor[lo as usize] as usize;
        nbrs[pos_lo] = hi;
        cursor[lo as usize] += 1;
        let pos_hi = cursor[hi as usize] as usize;
        nbrs[pos_hi] = lo;
        cursor[hi as usize] += 1;
    }
    // `unique_edges` is sorted by `(lo, hi)`, so `hi` entries pushed into `lo` are already
    // ascending, and `lo` entries pushed into `hi` are also ascending (and all `< lo` entries
    // come before `> hi`? Wait: `lo < hi`, so for any vertex `v`, all smaller neighbors are added
    // as `lo` in ascending order, and all larger neighbors are added as `hi` in ascending order,
    // interleaved! So sort each row once to guarantee ascending neighbor order).
    for v in 0..n_verts {
        let s = offsets[v] as usize;
        let e = offsets[v + 1] as usize;
        if e - s > 1 {
            nbrs[s..e].sort_unstable();
        }
    }
    (offsets, nbrs, fixed)
}

/// Sorted, deduplicated vertex adjacency built from triangle edges.
///
/// Vertices that no triangle uses get an empty list.
pub fn vertex_neighbors(n_verts: usize, tris: &[[u32; 3]]) -> Result<Vec<Vec<u32>>, SmoothError> {
    validate_tris(n_verts, tris)?;
    let (offsets, nbrs, _) = build_csr_and_boundary(n_verts, tris, false);
    let mut adj = Vec::with_capacity(n_verts);
    for v in 0..n_verts {
        let s = offsets[v] as usize;
        let e = offsets[v + 1] as usize;
        adj.push(nbrs[s..e].to_vec());
    }
    Ok(adj)
}

/// Marks vertices that lie on an edge used by exactly one triangle.
pub fn boundary_vertices(n_verts: usize, tris: &[[u32; 3]]) -> Result<Vec<bool>, SmoothError> {
    validate_tris(n_verts, tris)?;
    let edges = sorted_undirected_edges(tris);
    let mut boundary = vec![false; n_verts];
    let mut i = 0_usize;
    let len = edges.len();
    while i < len {
        let e = edges[i];
        let mut j = i + 1;
        while j < len && edges[j] == e {
            j += 1;
        }
        if j - i == 1 {
            boundary[(e >> 32) as usize] = true;
            boundary[(e & 0xffff_ffff) as usize] = true;
        }
        i = j;
    }
    Ok(boundary)
}

/// One Jacobi umbrella pass: `dst[i] = src[i] + factor * (mean(neighbors) - src[i])`.
fn umbrella_pass(
    src: &[[f64; 3]],
    dst: &mut [[f64; 3]],
    offsets: &[u32],
    nbrs: &[u32],
    fixed: &[bool],
    factor: f64,
) {
    for (i, out) in dst.iter_mut().enumerate() {
        let p = src[i];
        let start = offsets[i] as usize;
        let end = offsets[i + 1] as usize;
        if fixed[i] || start == end {
            *out = p;
            continue;
        }
        let mut sum0 = 0.0f64;
        let mut sum1 = 0.0f64;
        let mut sum2 = 0.0f64;
        for &j in &nbrs[start..end] {
            let q = src[j as usize];
            sum0 += q[0];
            sum1 += q[1];
            sum2 += q[2];
        }
        let inv = 1.0 / (end - start) as f64;
        *out = [
            p[0] + factor * (sum0 * inv - p[0]),
            p[1] + factor * (sum1 * inv - p[1]),
            p[2] + factor * (sum2 * inv - p[2]),
        ];
    }
}

/// Taubin λ|μ smoothing of `positions` in place.
///
/// Every iteration runs a λ pass and then a μ pass, each a Jacobi update read from one
/// buffer and written to the other. Vertices with no neighbours, and boundary vertices
/// when [`SmoothParams::pin_boundary`] is set, stay fixed.
///
/// All inputs are validated first. If anything is invalid, or the result would contain a
/// non-finite value, an error is returned and `positions` is left unchanged.
pub fn smooth(
    positions: &mut [[f64; 3]],
    tris: &[[u32; 3]],
    p: &SmoothParams,
) -> Result<(), SmoothError> {
    validate_params(p)?;
    let n = positions.len();
    validate_tris(n, tris)?;
    if let Some(v) = positions
        .iter()
        .position(|q| q.iter().any(|c| !c.is_finite()))
    {
        return Err(SmoothError::NonFinite { vertex: v });
    }
    if p.iterations == 0 || tris.is_empty() {
        return Ok(());
    }

    let (offsets, nbrs, fixed) = build_csr_and_boundary(n, tris, p.pin_boundary);

    let mut a: Vec<[f64; 3]> = positions.to_vec();
    let mut b: Vec<[f64; 3]> = vec![[0.0; 3]; n];
    for _ in 0..p.iterations {
        umbrella_pass(&a, &mut b, &offsets, &nbrs, &fixed, p.lambda);
        umbrella_pass(&b, &mut a, &offsets, &nbrs, &fixed, p.mu);
    }

    if let Some(v) = a.iter().position(|q| q.iter().any(|c| !c.is_finite())) {
        return Err(SmoothError::NonFinite { vertex: v });
    }
    positions.copy_from_slice(&a);
    Ok(())
}
