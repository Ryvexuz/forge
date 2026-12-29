//! 3D solid modal analysis on tetrahedral meshes.
//!
//! The linear [`TetMesh`] is enriched to straight-sided ten-node tetrahedra (shared edge
//! midpoints), because linear tets lock in shear and overestimate bending frequencies.
//! Element stiffness and consistent mass are integrated exactly. The generalized problem
//! `K x = omega^2 M x` is reduced by removing the clamped DOFs and solved for the lowest
//! modes by shift-invert (shift 0) subspace iteration with Rayleigh-Ritz projection: each
//! step solves `K Y = M X` with one reusable sparse Cholesky factor and M-orthonormalizes
//! the Ritz vectors, so the returned modes are mutually M-orthogonal.

use crate::FemConfig;
use crate::mesh::{TetMesh, Vec3};
use crate::solver::{CsrMatrix, SolverError};
use numerics::dense::DMatrix;
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use threads::Pool;

pub mod sparse;

pub use sparse::{
    SolidModalOptions, SolidModalResult, SolidModalSystem, assemble_solid_tet10,
    modal_3d_lowest_modes_sparse, solve_solid_modal_system, to_numerics_csr,
};

const EDGES: [(usize, usize); 6] = [(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)];
const MAX_ITERS: usize = 500;
/// Converged when `|K x - lambda M x| <= RESIDUAL_TOL * |K x|` for every requested mode.
const RESIDUAL_TOL: f64 = 1e-8;

/// One natural mode of a clamped solid.
#[derive(Debug, Clone, PartialEq)]
pub struct SolidMode {
    /// Natural circular frequency (rad/s).
    pub omega_rad_s: f64,
    /// Natural frequency (Hz).
    pub frequency_hz: f64,
    /// Mass-normalized displacement at each node of the input mesh (zero on clamped nodes).
    pub shape: Vec<Vec3>,
}

/// Isotropic linear-elastic solid material.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SolidMaterial {
    /// Young's modulus (Pa).
    pub youngs: f64,
    /// Poisson ratio, in `(-0.9, 0.499)`.
    pub nu: f64,
    /// Density (kg/m^3).
    pub density: f64,
}

/// Lowest `n_modes` natural modes of a solid, in ascending frequency order.
///
/// `fixed` is evaluated at every node of the quadratic (Tet10) discretization, including
/// edge midpoints; all three translations of the selected nodes are clamped. The clamp must
/// remove all rigid-body motion, otherwise the stiffness factorization fails with
/// [`SolverError::SingularSystem`]. `cfg.max_dofs` bounds the quadratic DOF count.
pub fn modal_3d_lowest_modes(
    mesh: &TetMesh,
    material: SolidMaterial,
    fixed: impl Fn(Vec3) -> bool,
    n_modes: usize,
    cfg: &FemConfig,
) -> Result<Vec<SolidMode>, SolverError> {
    let SolidMaterial {
        youngs,
        nu,
        density,
    } = material;
    if !youngs.is_finite()
        || youngs <= 0.0
        || !(-0.9..0.499).contains(&nu)
        || !density.is_finite()
        || density <= 0.0
        || n_modes == 0
    {
        return Err(SolverError::InvalidInput("invalid solid modal parameters"));
    }
    mesh.validate()
        .map_err(|_| SolverError::InvalidInput("invalid tet mesh"))?;
    let (nodes, elements) = enrich_tet10(mesh, cfg.max_dofs / 3)?;

    let mut free_index = vec![usize::MAX; 3 * nodes.len()];
    let mut free_node = vec![usize::MAX; nodes.len()];
    let mut n_free_nodes = 0;
    for (i, &p) in nodes.iter().enumerate() {
        if !fixed(p) {
            free_node[i] = n_free_nodes;
            for d in 0..3 {
                free_index[3 * i + d] = 3 * n_free_nodes + d;
            }
            n_free_nodes += 1;
        }
    }
    let n_free = 3 * n_free_nodes;
    if n_free == 0 {
        return Err(SolverError::InvalidInput("every DOF is clamped"));
    }
    if n_modes > n_free {
        return Err(SolverError::InvalidInput(
            "more modes requested than free DOFs",
        ));
    }

    let mu = youngs / (2.0 * (1.0 + nu));
    let lambda = 2.0 * mu * nu / (1.0 - 2.0 * nu);
    let (k, m) = assemble_tet10_km_free(
        &nodes,
        &elements,
        &free_node,
        n_free_nodes,
        lambda,
        mu,
        density,
        cfg.max_dofs,
    )?;

    let (eigenvalues, vectors) = subspace_iteration(&k, &m, n_modes)?;
    let mut modes = Vec::with_capacity(n_modes);
    for (lambda_i, x) in eigenvalues.into_iter().zip(vectors) {
        let omega = lambda_i.sqrt();
        let shape = (0..mesh.nodes.len())
            .map(|i| {
                let comp = |d: usize| match free_index[3 * i + d] {
                    usize::MAX => 0.0,
                    f => x[f],
                };
                Vec3::new(comp(0), comp(1), comp(2))
            })
            .collect();
        modes.push(SolidMode {
            omega_rad_s: omega,
            frequency_hz: omega / (2.0 * std::f64::consts::PI),
            shape,
        });
    }
    Ok(modes)
}

/// Inserts one shared midpoint node per edge. Vertices keep their indices.
fn enrich_tet10(
    mesh: &TetMesh,
    max_nodes: usize,
) -> Result<(Vec<Vec3>, Vec<[usize; 10]>), SolverError> {
    if mesh.nodes.len() > max_nodes {
        return Err(SolverError::DofLimitExceeded);
    }
    let mut nodes = mesh.nodes.clone();
    let mut midpoints = HashMap::new();
    let mut elements = Vec::with_capacity(mesh.tets.len());
    for &tet in &mesh.tets {
        let mut ids = [0; 10];
        ids[..4].copy_from_slice(&tet);
        for (k, &(i, j)) in EDGES.iter().enumerate() {
            let (a, b) = (tet[i].min(tet[j]), tet[i].max(tet[j]));
            ids[4 + k] = match midpoints.get(&(a, b)) {
                Some(&id) => id,
                None => {
                    if nodes.len() >= max_nodes {
                        return Err(SolverError::DofLimitExceeded);
                    }
                    nodes.push((nodes[a] + nodes[b]) * 0.5);
                    midpoints.insert((a, b), nodes.len() - 1);
                    nodes.len() - 1
                }
            };
        }
        elements.push(ids);
    }
    Ok((nodes, elements))
}

/// Tet10 shape functions as homogeneous quadratics in barycentric coordinates:
/// `N = sum_ab C[a][b] L_a L_b`. Vertex `N_i = L_i (2 L_i - 1)`, edge `N_ij = 4 L_i L_j`.
fn tet10_quadratic_forms() -> [[[f64; 4]; 4]; 10] {
    let mut forms = [[[0.0; 4]; 4]; 10];
    for (i, form) in forms.iter_mut().take(4).enumerate() {
        // L_i (2 L_i - sum_k L_k) = L_i^2 - sum_{k != i} L_i L_k
        for k in 0..4 {
            if k == i {
                form[i][i] = 1.0;
            } else {
                form[i][k] = -0.5;
                form[k][i] = -0.5;
            }
        }
    }
    for (e, &(i, j)) in EDGES.iter().enumerate() {
        forms[4 + e][i][j] = 2.0;
        forms[4 + e][j][i] = 2.0;
    }
    forms
}

/// Consistent mass integrals `int N_p N_q dV` for a unit-volume tetrahedron, exact via
/// `int L1^a L2^b L3^c L4^d dV = 6 V a! b! c! d! / (a + b + c + d + 3)!`.
fn tet10_unit_mass() -> [[f64; 10]; 10] {
    const FACT: [f64; 5] = [1.0, 1.0, 2.0, 6.0, 24.0];
    // Nonzero terms (a, b, coefficient) of each shape function.
    let terms = tet10_quadratic_forms().map(|form| {
        let mut list = Vec::new();
        for (a, row) in form.iter().enumerate() {
            for (b, &coef) in row.iter().enumerate() {
                if coef != 0.0 {
                    list.push((a, b, coef));
                }
            }
        }
        list
    });
    let mut mass = [[0.0; 10]; 10];
    for (p, row) in mass.iter_mut().enumerate() {
        for (q, entry) in row.iter_mut().enumerate() {
            for &(a, b, cp) in &terms[p] {
                for &(c, d, cq) in &terms[q] {
                    let mut exp = [0usize; 4];
                    for idx in [a, b, c, d] {
                        exp[idx] += 1;
                    }
                    let monomial = 6.0 * exp.iter().map(|&e| FACT[e]).product::<f64>() / 5040.0;
                    *entry += cp * cq * monomial;
                }
            }
        }
    }
    mass
}

/// Exact Tet10 stiffness (30 x 30, row-major, interleaved xyz) and element volume,
/// computed without heap allocation via the symmetric 10x10 integrated gradient outer-product tensor.
pub(crate) fn tet10_stiffness(
    nodes: &[Vec3],
    ids: &[usize; 10],
    lambda: f64,
    mu: f64,
) -> (f64, [f64; 900]) {
    let [a, b, c, d] = [ids[0], ids[1], ids[2], ids[3]].map(|i| nodes[i]);
    let (e, f, g) = (b - a, c - a, d - a);
    let det = e.dot(f.cross(g));
    let inv_det = 1.0 / det;
    let (p, q, r) = (f.cross(g) * inv_det, g.cross(e) * inv_det, e.cross(f) * inv_det);
    let dl = [-(p + q + r), p, q, r];
    // Shape gradients are affine; tabulate them at the four vertices.
    let mut grad = [[[0.0_f64; 3]; 10]; 5];
    for (v, row) in grad.iter_mut().enumerate().take(4) {
        for i in 0..4 {
            let s = if i == v { 3.0 } else { -1.0 };
            row[i] = (dl[i] * s).to_array();
        }
        for (k, &(i, j)) in EDGES.iter().enumerate() {
            if i == v {
                row[k + 4] = (dl[j] * 4.0).to_array();
            }
            if j == v {
                row[k + 4] = (dl[i] * 4.0).to_array();
            }
        }
    }
    // For affine f, g: int f g dV = V/20 * (sum_v f_v g_v + (sum_v f_v)(sum_v g_v)).
    for i in 0..10 {
        for d_ax in 0..3 {
            grad[4][i][d_ax] =
                grad[0][i][d_ax] + grad[1][i][d_ax] + grad[2][i][d_ax] + grad[3][i][d_ax];
        }
    }
    let volume = det / 6.0;
    let scale = volume / 20.0;
    let s_lam = scale * lambda;
    let s_mu = scale * mu;

    let mut k = [0.0_f64; 900];
    for na in 0..10 {
        let ra = na * 3;
        for nb in 0..=na {
            let rb = nb * 3;
            let mut h = [[0.0_f64; 3]; 3];
            for gv in &grad {
                let ga = gv[na];
                let gb = gv[nb];
                h[0][0] += ga[0] * gb[0];
                h[0][1] += ga[0] * gb[1];
                h[0][2] += ga[0] * gb[2];
                h[1][0] += ga[1] * gb[0];
                h[1][1] += ga[1] * gb[1];
                h[1][2] += ga[1] * gb[2];
                h[2][0] += ga[2] * gb[0];
                h[2][1] += ga[2] * gb[1];
                h[2][2] += ga[2] * gb[2];
            }
            let tr = s_mu * (h[0][0] + h[1][1] + h[2][2]);
            for i in 0..3 {
                let row = ra + i;
                let j_end = if na == nb { i + 1 } else { 3 };
                for j in 0..j_end {
                    let col = rb + j;
                    let mut v = s_lam * h[i][j] + s_mu * h[j][i];
                    if i == j {
                        v += tr;
                    }
                    k[30 * row + col] = v;
                    k[30 * col + row] = v;
                }
            }
        }
    }
    (volume, k)
}

type Tet10StiffnessChunk = Mutex<Vec<(f64, [f64; 900])>>;

/// Computes Tet10 element stiffness matrices in parallel chunks while preserving strict
/// element order for deterministic global assembly.
pub(crate) fn compute_tet10_stiffnesses_parallel(
    nodes: &[Vec3],
    elements: &[[usize; 10]],
    lambda: f64,
    mu: f64,
) -> Result<Vec<(f64, [f64; 900])>, SolverError> {
    let n_elems = elements.len();
    let workers = Pool::shared().size().max(1);
    if workers <= 1 || n_elems < 64 {
        return Ok(elements
            .iter()
            .map(|ids| tet10_stiffness(nodes, ids, lambda, mu))
            .collect());
    }
    let chunk_size = n_elems.div_ceil(workers * 2).max(16);
    let num_chunks = n_elems.div_ceil(chunk_size);
    let slots: Vec<Tet10StiffnessChunk> =
        (0..num_chunks).map(|_| Mutex::new(Vec::new())).collect();
    let run_res = Pool::shared().parallel_for(num_chunks, |ci| {
        let start = ci * chunk_size;
        let end = (start + chunk_size).min(n_elems);
        let mut local = Vec::with_capacity(end - start);
        for ids in &elements[start..end] {
            local.push(tet10_stiffness(nodes, ids, lambda, mu));
        }
        *slots[ci].lock().unwrap_or_else(PoisonError::into_inner) = local;
    });
    if run_res.is_err() {
        return Err(SolverError::InvalidInput("tet10 stiffness worker panicked"));
    }
    let mut out = Vec::with_capacity(n_elems);
    for slot in slots {
        out.extend(slot.into_inner().unwrap_or_else(PoisonError::into_inner));
    }
    Ok(out)
}

/// Symbolic node-graph assembly of Tet10 stiffness `K` (3x3 DOF blocks) and consistent
/// mass `M` (same-axis 1x1 blocks) on the free nodes, in strict element index order.
#[allow(clippy::too_many_arguments)]
pub(crate) fn assemble_tet10_km_free(
    nodes: &[Vec3],
    elements: &[[usize; 10]],
    free_node: &[usize],
    n_free_nodes: usize,
    lambda: f64,
    mu: f64,
    density: f64,
    max_dofs: usize,
) -> Result<(CsrMatrix, CsrMatrix), SolverError> {
    let n_free = n_free_nodes * 3;
    if n_free > max_dofs {
        return Err(SolverError::DofLimitExceeded);
    }

    // 1. Build sorted unique free-node adjacency CSR.
    let mut counts = vec![0usize; n_free_nodes];
    for ids in elements {
        let mut nf = 0usize;
        for &id in ids {
            if free_node[id] != usize::MAX {
                nf += 1;
            }
        }
        if nf == 0 {
            continue;
        }
        for &id in ids {
            let fa = free_node[id];
            if fa != usize::MAX {
                counts[fa] += nf;
            }
        }
    }
    let mut raw_ptr = vec![0usize; n_free_nodes + 1];
    for r in 0..n_free_nodes {
        raw_ptr[r + 1] = raw_ptr[r] + counts[r];
    }
    let mut raw_cols = vec![0usize; raw_ptr[n_free_nodes]];
    let mut offsets = raw_ptr[..n_free_nodes].to_vec();
    for ids in elements {
        let mut fbuf = [0usize; 10];
        let mut nf = 0usize;
        for &id in ids {
            let f = free_node[id];
            if f != usize::MAX {
                fbuf[nf] = f;
                nf += 1;
            }
        }
        let fslice = &fbuf[..nf];
        for &fa in fslice {
            let pos = offsets[fa];
            raw_cols[pos..pos + nf].copy_from_slice(fslice);
            offsets[fa] = pos + nf;
        }
    }

    let mut node_row_ptr = Vec::with_capacity(n_free_nodes + 1);
    let mut node_col_idx = Vec::with_capacity(raw_cols.len() / 2);
    node_row_ptr.push(0);
    for r in 0..n_free_nodes {
        let slice = &mut raw_cols[raw_ptr[r]..raw_ptr[r + 1]];
        slice.sort_unstable();
        let mut prev = usize::MAX;
        for &c in slice.iter() {
            if c != prev {
                node_col_idx.push(c);
                prev = c;
            }
        }
        node_row_ptr.push(node_col_idx.len());
    }

    // 2. Expand free-node graph to K (3x3 blocks) and M (same-axis blocks).
    let k_nnz = node_col_idx.len() * 9;
    let m_nnz = node_col_idx.len() * 3;
    let mut k_row_ptr = Vec::with_capacity(n_free + 1);
    let mut k_col_idx = Vec::with_capacity(k_nnz);
    let mut m_row_ptr = Vec::with_capacity(n_free + 1);
    let mut m_col_idx = Vec::with_capacity(m_nnz);
    k_row_ptr.push(0);
    m_row_ptr.push(0);
    for na in 0..n_free_nodes {
        let nbs = &node_col_idx[node_row_ptr[na]..node_row_ptr[na + 1]];
        for axis in 0..3 {
            for &nb in nbs {
                let b3 = nb * 3;
                k_col_idx.push(b3);
                k_col_idx.push(b3 + 1);
                k_col_idx.push(b3 + 2);
                m_col_idx.push(b3 + axis);
            }
            k_row_ptr.push(k_col_idx.len());
            m_row_ptr.push(m_col_idx.len());
        }
    }
    let mut k_vals = vec![0.0_f64; k_nnz];
    let mut m_vals = vec![0.0_f64; m_nnz];

    // 3. Parallel element stiffness + deterministic sequential scatter.
    let unit_mass = tet10_unit_mass();
    let elem_stiffnesses = compute_tet10_stiffnesses_parallel(nodes, elements, lambda, mu)?;
    for (ids, (volume, stiffness)) in elements.iter().zip(elem_stiffnesses) {
        let mut active = [(0usize, 0usize); 10]; // (local_node, free_node)
        let mut na_cnt = 0usize;
        for (loc, &id) in ids.iter().enumerate() {
            let f = free_node[id];
            if f != usize::MAX {
                active[na_cnt] = (loc, f);
                na_cnt += 1;
            }
        }
        let act = &active[..na_cnt];
        let mass_scale = density * volume;
        let mut nb_pos = [0usize; 10];
        for &(loc_a, fa) in act {
            let adj = &node_col_idx[node_row_ptr[fa]..node_row_ptr[fa + 1]];
            for (idx_b, &(_, fb)) in act.iter().enumerate() {
                nb_pos[idx_b] = adj
                    .binary_search(&fb)
                    .expect("free node pair must exist in symbolic graph");
            }
            let ra = loc_a * 3;
            for axis in 0..3 {
                let k_dst_row = k_row_ptr[fa * 3 + axis];
                let m_dst_row = m_row_ptr[fa * 3 + axis];
                let src_row = (ra + axis) * 30;
                for (idx_b, &(loc_b, _)) in act.iter().enumerate() {
                    let pos = nb_pos[idx_b];
                    let k_dst = k_dst_row + pos * 3;
                    let src = src_row + loc_b * 3;
                    k_vals[k_dst] += stiffness[src];
                    k_vals[k_dst + 1] += stiffness[src + 1];
                    k_vals[k_dst + 2] += stiffness[src + 2];
                    m_vals[m_dst_row + pos] += mass_scale * unit_mass[loc_a][loc_b];
                }
            }
        }
    }

    if k_vals.iter().chain(&m_vals).any(|v| !v.is_finite()) {
        return Err(SolverError::InvalidInput("non-finite stiffness or mass"));
    }

    Ok((
        prune_zeros_csr(CsrMatrix {
            n: n_free,
            row_ptr: k_row_ptr,
            col_idx: k_col_idx,
            values: k_vals,
        }),
        prune_zeros_csr(CsrMatrix {
            n: n_free,
            row_ptr: m_row_ptr,
            col_idx: m_col_idx,
            values: m_vals,
        }),
    ))
}

fn prune_zeros_csr(mut csr: CsrMatrix) -> CsrMatrix {
    if !csr.values.contains(&0.0) {
        return csr;
    }
    let n = csr.n;
    let mut new_row_ptr = Vec::with_capacity(n + 1);
    let mut write = 0usize;
    new_row_ptr.push(0);
    for r in 0..n {
        for idx in csr.row_ptr[r]..csr.row_ptr[r + 1] {
            let v = csr.values[idx];
            if v != 0.0 {
                csr.col_idx[write] = csr.col_idx[idx];
                csr.values[write] = v;
                write += 1;
            }
        }
        new_row_ptr.push(write);
    }
    csr.col_idx.truncate(write);
    csr.values.truncate(write);
    csr.row_ptr = new_row_ptr;
    csr
}

/// Lowest `n_modes` eigenpairs of `K x = lambda M x` (K, M symmetric positive definite).
/// Returns ascending eigenvalues and M-orthonormal eigenvectors.
fn subspace_iteration(
    k: &CsrMatrix,
    m: &CsrMatrix,
    n_modes: usize,
) -> Result<(Vec<f64>, Vec<Vec<f64>>), SolverError> {
    let n = k.n;
    let p = n.min((2 * n_modes).max(n_modes + 8));
    let factor = k.factorize_direct()?;

    // Deterministic start: a uniform vector plus xorshift pseudo-random vectors.
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut x: Vec<Vec<f64>> = (0..p)
        .map(|j| {
            (0..n)
                .map(|_| {
                    if j == 0 {
                        return 1.0;
                    }
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    (state >> 11) as f64 / (1u64 << 53) as f64 - 0.5
                })
                .collect()
        })
        .collect();

    for _ in 0..MAX_ITERS {
        let mx: Vec<Vec<f64>> = x.iter().map(|v| m.mul_vec(v)).collect();
        let y = mx
            .iter()
            .map(|b| factor.solve(b))
            .collect::<Result<Vec<_>, _>>()?;
        // Since K Y = M X, the projected stiffness is Y^T M X.
        let my: Vec<Vec<f64>> = y.iter().map(|v| m.mul_vec(v)).collect();
        let mut kr = vec![0.0; p * p];
        let mut mr = vec![0.0; p * p];
        for i in 0..p {
            for j in 0..=i {
                let kij = 0.5 * (dot(&y[i], &mx[j]) + dot(&y[j], &mx[i]));
                let mij = dot(&y[i], &my[j]);
                kr[i * p + j] = kij;
                kr[j * p + i] = kij;
                mr[i * p + j] = mij;
                mr[j * p + i] = mij;
            }
        }
        let (values, phi) = reduced_generalized_eigen(p, &kr, &mr)?;
        for (j, xj) in x.iter_mut().enumerate() {
            xj.iter_mut().for_each(|v| *v = 0.0);
            for (i, yi) in y.iter().enumerate() {
                let coef = phi[i * p + j];
                for (xv, yv) in xj.iter_mut().zip(yi) {
                    *xv += coef * yv;
                }
            }
        }
        if values.iter().any(|v| !v.is_finite()) || values[0] <= 0.0 {
            return Err(SolverError::SingularSystem);
        }
        let converged = (0..n_modes).all(|i| {
            let kx = k.mul_vec(&x[i]);
            let mx = m.mul_vec(&x[i]);
            let res = kx
                .iter()
                .zip(&mx)
                .map(|(a, b)| (a - values[i] * b).powi(2))
                .sum::<f64>()
                .sqrt();
            res <= RESIDUAL_TOL * dot(&kx, &kx).sqrt()
        });
        if converged {
            x.truncate(n_modes);
            return Ok((values[..n_modes].to_vec(), x));
        }
    }
    Err(SolverError::DidNotConverge)
}

/// Solves the dense `p x p` problem `Kr phi = lambda Mr phi` via `Mr = L L^T`.
/// Returns ascending eigenvalues and Mr-orthonormal eigenvectors (row-major, columns).
fn reduced_generalized_eigen(
    p: usize,
    kr: &[f64],
    mr: &[f64],
) -> Result<(Vec<f64>, Vec<f64>), SolverError> {
    let mut l = vec![0.0; p * p];
    for i in 0..p {
        for j in 0..=i {
            let s = mr[i * p + j] - (0..j).map(|k| l[i * p + k] * l[j * p + k]).sum::<f64>();
            if i == j {
                if !s.is_finite() || s <= 0.0 {
                    return Err(SolverError::SingularSystem);
                }
                l[i * p + i] = s.sqrt();
            } else {
                l[i * p + j] = s / l[j * p + j];
            }
        }
    }
    // A = L^-1 Kr L^-T: forward-substitute the columns of Kr, then the rows.
    let lower_solve = |b: &mut [f64]| {
        for i in 0..p {
            let s = b[i] - (0..i).map(|k| l[i * p + k] * b[k]).sum::<f64>();
            b[i] = s / l[i * p + i];
        }
    };
    let mut w = vec![0.0; p * p]; // w = L^-1 Kr (column by column)
    for col in 0..p {
        let mut b: Vec<f64> = (0..p).map(|r| kr[r * p + col]).collect();
        lower_solve(&mut b);
        for r in 0..p {
            w[r * p + col] = b[r];
        }
    }
    let mut a = vec![0.0; p * p]; // a = w L^-T = (L^-1 w^T)^T
    for row in 0..p {
        let mut b = w[row * p..(row + 1) * p].to_vec();
        lower_solve(&mut b);
        a[row * p..(row + 1) * p].copy_from_slice(&b);
    }
    for i in 0..p {
        for j in 0..i {
            let s = 0.5 * (a[i * p + j] + a[j * p + i]);
            a[i * p + j] = s;
            a[j * p + i] = s;
        }
    }
    let a = DMatrix::from_row_major(p, p, a).map_err(|_| SolverError::DimensionMismatch)?;
    let (values, q) = a
        .symmetric_eigen_faer()
        .map_err(|_| SolverError::DidNotConverge)?;
    // phi = L^-T q: back-substitution on each eigenvector column.
    let mut phi = vec![0.0; p * p];
    for col in 0..p {
        let mut b: Vec<f64> = (0..p).map(|r| q.data[r * p + col]).collect();
        for i in (0..p).rev() {
            let s = b[i] - (i + 1..p).map(|k| l[k * p + i] * b[k]).sum::<f64>();
            b[i] = s / l[i * p + i];
        }
        for r in 0..p {
            phi[r * p + col] = b[r];
        }
    }
    Ok((values.data, phi))
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tet10_consistent_mass_matches_the_closed_form() {
        // Classic result, in units of rho V / 420.
        let mass = tet10_unit_mass();
        for (p, row) in mass.iter().enumerate() {
            for (q, &value) in row.iter().enumerate() {
                let expected = match (p < 4, q < 4) {
                    (true, true) => {
                        if p == q {
                            6.0
                        } else {
                            1.0
                        }
                    }
                    (true, false) | (false, true) => {
                        let (v, e) = if p < 4 { (p, q - 4) } else { (q, p - 4) };
                        let (i, j) = EDGES[e];
                        if v == i || v == j { -4.0 } else { -6.0 }
                    }
                    (false, false) => {
                        let (a, b) = (EDGES[p - 4], EDGES[q - 4]);
                        let shared = [a.0, a.1].iter().filter(|&&x| x == b.0 || x == b.1).count();
                        [8.0, 16.0, 32.0][shared]
                    }
                };
                assert!(
                    (value * 420.0 - expected).abs() < 1e-12,
                    "M[{p}][{q}] = {} expected {expected}",
                    value * 420.0
                );
            }
        }
        let total: f64 = mass.iter().flatten().sum();
        assert!((total - 1.0).abs() < 1e-14);
    }

    #[test]
    fn reduced_eigen_solves_a_known_generalized_problem() {
        // K = diag(2, 12), M = diag(1, 3) -> lambda = 2, 4.
        let (vals, phi) =
            reduced_generalized_eigen(2, &[2.0, 0.0, 0.0, 12.0], &[1.0, 0.0, 0.0, 3.0]).unwrap();
        assert!((vals[0] - 2.0).abs() < 1e-12 && (vals[1] - 4.0).abs() < 1e-12);
        // M-normalized: phi_1 = (1, 0), phi_2 = (0, 1/sqrt 3) up to sign.
        assert!((phi[0].abs() - 1.0).abs() < 1e-12 && phi[2].abs() < 1e-12);
        assert!((phi[3].abs() - 1.0 / 3f64.sqrt()).abs() < 1e-12 && phi[1].abs() < 1e-12);
    }
}
