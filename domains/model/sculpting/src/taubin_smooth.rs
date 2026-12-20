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

use std::collections::BTreeMap;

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

/// Sorted, deduplicated vertex adjacency built from triangle edges.
///
/// Vertices that no triangle uses get an empty list.
pub fn vertex_neighbors(n_verts: usize, tris: &[[u32; 3]]) -> Result<Vec<Vec<u32>>, SmoothError> {
    validate_tris(n_verts, tris)?;
    let mut adj: Vec<Vec<u32>> = vec![Vec::new(); n_verts];
    for tri in tris {
        for k in 0..3 {
            let a = tri[k];
            let b = tri[(k + 1) % 3];
            adj[a as usize].push(b);
            adj[b as usize].push(a);
        }
    }
    for list in &mut adj {
        list.sort_unstable();
        list.dedup();
    }
    Ok(adj)
}

/// Marks vertices that lie on an edge used by exactly one triangle.
pub fn boundary_vertices(n_verts: usize, tris: &[[u32; 3]]) -> Result<Vec<bool>, SmoothError> {
    validate_tris(n_verts, tris)?;
    let mut edge_use: BTreeMap<(u32, u32), usize> = BTreeMap::new();
    for tri in tris {
        for k in 0..3 {
            let a = tri[k];
            let b = tri[(k + 1) % 3];
            *edge_use.entry((a.min(b), a.max(b))).or_insert(0) += 1;
        }
    }
    let mut boundary = vec![false; n_verts];
    for (&(a, b), &count) in &edge_use {
        if count == 1 {
            boundary[a as usize] = true;
            boundary[b as usize] = true;
        }
    }
    Ok(boundary)
}

/// One Jacobi umbrella pass: `dst[i] = src[i] + factor * (mean(neighbors) - src[i])`.
fn umbrella_pass(
    src: &[[f64; 3]],
    dst: &mut [[f64; 3]],
    adj: &[Vec<u32>],
    fixed: &[bool],
    factor: f64,
) {
    for (i, out) in dst.iter_mut().enumerate() {
        let p = src[i];
        let nbrs = &adj[i];
        if fixed[i] || nbrs.is_empty() {
            *out = p;
            continue;
        }
        let mut sum = [0.0f64; 3];
        for &j in nbrs {
            let q = src[j as usize];
            sum[0] += q[0];
            sum[1] += q[1];
            sum[2] += q[2];
        }
        let inv = 1.0 / nbrs.len() as f64;
        for c in 0..3 {
            out[c] = p[c] + factor * (sum[c] * inv - p[c]);
        }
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

    let adj = vertex_neighbors(n, tris)?;
    let fixed = if p.pin_boundary {
        boundary_vertices(n, tris)?
    } else {
        vec![false; n]
    };

    let mut a: Vec<[f64; 3]> = positions.to_vec();
    let mut b: Vec<[f64; 3]> = vec![[0.0; 3]; n];
    for _ in 0..p.iterations {
        umbrella_pass(&a, &mut b, &adj, &fixed, p.lambda);
        umbrella_pass(&b, &mut a, &adj, &fixed, p.mu);
    }

    if let Some(v) = a.iter().position(|q| q.iter().any(|c| !c.is_finite())) {
        return Err(SmoothError::NonFinite { vertex: v });
    }
    positions.copy_from_slice(&a);
    Ok(())
}
