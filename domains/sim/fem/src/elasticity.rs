//! Euler-Bernoulli cantilever beam and 3D linear tetrahedral elasticity solvers.

use crate::config::FemConfig;
use crate::mesh::{TetMesh, Vec3, tet_det6};
use crate::solver::{
    Block3CsrAssembler, CsrBuilder, CsrMatrix, DirichletFactor, SolverError, apply_dirichlet_csr,
};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Mutex, PoisonError};
use threads::Pool;

mod pressure;
pub use pressure::{PressureLoadError, pressure_traction_faces};

/// Minimum number of tetrahedra required before element stiffness computation
/// fans out across worker threads. Meshes below this threshold run inline on
/// the calling thread to avoid thread scheduling overhead.
pub const PARALLEL_ELEMENT_THRESHOLD: usize = 256;

fn default_worker_count() -> usize {
    Pool::shared().size()
}

type ChunkSlot<T> = Mutex<Option<Result<Vec<T>, SolverError>>>;

/// Splits `0..n_elems` into ordered chunks of at least 16 elements, aiming at two per
/// worker. Saturates, so no `n_elems` or `workers` value can overflow.
fn element_chunk_ranges(n_elems: usize, workers: usize) -> Vec<Range<usize>> {
    let chunk_size = n_elems.div_ceil(workers.max(1).saturating_mul(2)).max(16);
    let mut ranges = Vec::with_capacity(n_elems.div_ceil(chunk_size));
    let mut start = 0;
    while start < n_elems {
        let end = start.saturating_add(chunk_size).min(n_elems);
        ranges.push(start..end);
        start = end;
    }
    ranges
}

fn compute_element_chunks<T, F>(
    n_elems: usize,
    workers: usize,
    compute_chunk: F,
) -> Result<Vec<Vec<T>>, SolverError>
where
    T: Send,
    F: Fn(Range<usize>) -> Result<Vec<T>, SolverError> + Sync,
{
    let workers = workers.max(1);
    if n_elems == 0 {
        return Ok(Vec::new());
    }
    if workers <= 1 || n_elems < PARALLEL_ELEMENT_THRESHOLD {
        return Ok(vec![compute_chunk(0..n_elems)?]);
    }

    let ranges = element_chunk_ranges(n_elems, workers);
    let num_chunks = ranges.len();
    let slots: Vec<ChunkSlot<T>> = (0..num_chunks).map(|_| Mutex::new(None)).collect();

    let run_res = Pool::shared().parallel_for(num_chunks, |chunk_idx| {
        let res = compute_chunk(ranges[chunk_idx].clone());
        *slots[chunk_idx]
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(res);
    });
    if run_res.is_err() {
        return Err(SolverError::InvalidInput(
            "element stiffness worker panicked",
        ));
    }

    let mut chunks = Vec::with_capacity(num_chunks);
    for slot in slots {
        let res = slot
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
            .ok_or(SolverError::InvalidInput(
                "missing element stiffness chunk result",
            ))?;
        chunks.push(res?);
    }
    Ok(chunks)
}

/// Solves cantilever beam with `n_elems` equal segments, clamped at `x = 0`, tip load `tip_force_y`.
pub fn solve_cantilever_beam(
    length: f64,
    e_modulus: f64,
    inertia_z: f64,
    tip_force_y: f64,
    n_elems: usize,
    cfg: &FemConfig,
) -> Result<Vec<f64>, SolverError> {
    if !length.is_finite()
        || length <= 0.0
        || !e_modulus.is_finite()
        || e_modulus <= 0.0
        || !inertia_z.is_finite()
        || inertia_z <= 0.0
        || !tip_force_y.is_finite()
        || n_elems == 0
    {
        return Err(SolverError::InvalidInput("invalid beam parameters"));
    }
    let n_dofs = 2 * (n_elems + 1);
    let mut builder = CsrBuilder::new(n_dofs, cfg.max_dofs)?;
    let le = length / n_elems as f64;
    let c = e_modulus * inertia_z / (le * le * le);
    let le2 = le * le;
    let k_loc = [
        12.0 * c,
        6.0 * le * c,
        -12.0 * c,
        6.0 * le * c,
        6.0 * le * c,
        4.0 * le2 * c,
        -6.0 * le * c,
        2.0 * le2 * c,
        -12.0 * c,
        -6.0 * le * c,
        12.0 * c,
        -6.0 * le * c,
        6.0 * le * c,
        2.0 * le2 * c,
        -6.0 * le * c,
        4.0 * le2 * c,
    ];
    for e in 0..n_elems {
        let d = [2 * e, 2 * e + 1, 2 * e + 2, 2 * e + 3];
        builder.add_local_matrix(&d, &k_loc);
    }
    let mut rhs = vec![0.0_f64; n_dofs];
    rhs[2 * n_elems] = tip_force_y;
    builder.apply_dirichlet(&mut rhs, &[(0, 0.0), (1, 0.0)])?;
    let mat = builder.finish();
    mat.into_factorize_direct()?.solve(&rhs)
}

#[inline]
fn fill_isotropic_tet_stiffness(grads: &[Vec3; 4], vol: f64, lam: f64, mu: f64) -> [f64; 144] {
    let v_lam = vol * lam;
    let v_mu = vol * mu;
    let mut ke = [0.0_f64; 144];
    for (a, ga_vec) in grads.iter().enumerate() {
        let ga = [ga_vec.x, ga_vec.y, ga_vec.z];
        let ra = a * 3;
        for (b, gb_vec) in grads.iter().enumerate().take(a + 1) {
            let gb = [gb_vec.x, gb_vec.y, gb_vec.z];
            let rb = b * 3;
            let dot = v_mu * (ga[0] * gb[0] + ga[1] * gb[1] + ga[2] * gb[2]);
            for i in 0..3 {
                let row = ra + i;
                let j_end = if a == b { i + 1 } else { 3 };
                for j in 0..j_end {
                    let col = rb + j;
                    let mut v = v_lam * ga[i] * gb[j] + v_mu * ga[j] * gb[i];
                    if i == j {
                        v += dot;
                    }
                    ke[row * 12 + col] = v;
                    ke[col * 12 + row] = v;
                }
            }
        }
    }
    ke
}

fn tet_element_stiffness(
    nodes: &[Vec3],
    tet: [usize; 4],
    lam: f64,
    mu: f64,
) -> Result<[f64; 144], SolverError> {
    let det6 = tet_det6(nodes, tet);
    if !det6.is_finite() || det6 <= 1e-18 {
        return Err(SolverError::InvalidInput(
            "degenerate or inverted tetrahedron",
        ));
    }
    let inv6 = 1.0 / det6;
    let vol = det6 / 6.0;
    let p0 = nodes[tet[0]];
    let e1 = nodes[tet[1]] - p0;
    let e2 = nodes[tet[2]] - p0;
    let e3 = nodes[tet[3]] - p0;
    let g1 = Vec3::new(
        (e2.y * e3.z - e2.z * e3.y) * inv6,
        (e2.z * e3.x - e2.x * e3.z) * inv6,
        (e2.x * e3.y - e2.y * e3.x) * inv6,
    );
    let g2 = Vec3::new(
        (e3.y * e1.z - e3.z * e1.y) * inv6,
        (e3.z * e1.x - e3.x * e1.z) * inv6,
        (e3.x * e1.y - e3.y * e1.x) * inv6,
    );
    let g3 = Vec3::new(
        (e1.y * e2.z - e1.z * e2.y) * inv6,
        (e1.z * e2.x - e1.x * e2.z) * inv6,
        (e1.x * e2.y - e1.y * e2.x) * inv6,
    );
    let g0 = Vec3::new(
        -(g1.x + g2.x + g3.x),
        -(g1.y + g2.y + g3.y),
        -(g1.z + g2.z + g3.z),
    );
    Ok(fill_isotropic_tet_stiffness(&[g0, g1, g2, g3], vol, lam, mu))
}

fn assemble_tet3d_stiffness_csr(
    mesh: &TetMesh,
    youngs: f64,
    poisson: f64,
    max_dofs: usize,
    workers: usize,
) -> Result<CsrMatrix, SolverError> {
    if !youngs.is_finite()
        || youngs <= 0.0
        || !poisson.is_finite()
        || !(-0.9..0.499).contains(&poisson)
    {
        return Err(SolverError::InvalidInput("invalid E or nu"));
    }
    if mesh.nodes.is_empty() || mesh.tets.is_empty() {
        return Err(SolverError::InvalidInput("empty tet mesh"));
    }
    if mesh.tets.iter().flatten().any(|&n| n >= mesh.nodes.len()) {
        return Err(SolverError::InvalidInput(
            "tet references out-of-range node",
        ));
    }
    let mut assembler =
        Block3CsrAssembler::from_elements(mesh.nodes.len(), &mesh.tets, max_dofs)?;

    let lam = youngs * poisson / ((1.0 + poisson) * (1.0 - 2.0 * poisson));
    let mu = youngs / (2.0 * (1.0 + poisson));

    let workers = workers.max(1);
    if workers <= 1 || mesh.tets.len() < PARALLEL_ELEMENT_THRESHOLD {
        for &tet in &mesh.tets {
            let ke = tet_element_stiffness(&mesh.nodes, tet, lam, mu)?;
            assembler.add_element_block(&tet, &ke);
        }
    } else {
        let chunks = compute_element_chunks(mesh.tets.len(), workers, |range| {
            let mut out = Vec::with_capacity(range.len());
            for &tet in &mesh.tets[range] {
                out.push(tet_element_stiffness(&mesh.nodes, tet, lam, mu)?);
            }
            Ok(out)
        })?;
        // Assemble in strict 0..mesh.tets.len() order so floating-point
        // summation is bit-identical regardless of worker count.
        let mut elem_idx = 0;
        for chunk in chunks {
            for ke in chunk {
                assembler.add_element_block(&mesh.tets[elem_idx], &ke);
                elem_idx += 1;
            }
        }
    }

    Ok(assembler.finish())
}

/// Assembles the unconstrained global 3D linear-elasticity stiffness matrix using `workers`
/// worker threads for element stiffness computation (`workers` is clamped to at least 1).
///
/// Element stiffness matrices are computed in parallel when `workers > 1` and
/// `mesh.tets.len() >= PARALLEL_ELEMENT_THRESHOLD`, then assembled in strict element index
/// order `0..mesh.tets.len()` so the resulting CSR matrix is bit-identical across worker counts.
pub fn assemble_tet3d_stiffness_with_workers(
    mesh: &TetMesh,
    youngs: f64,
    poisson: f64,
    max_dofs: usize,
    workers: usize,
) -> Result<CsrMatrix, SolverError> {
    assemble_tet3d_stiffness_csr(mesh, youngs, poisson, max_dofs, workers)
}

/// Solves 3D linear elasticity on a tetrahedral mesh with Dirichlet displacement BCs and nodal
/// loads, using `workers` worker threads for element stiffness computation (`workers` is clamped
/// to at least 1).
///
/// Global stiffness assembly runs in strict element index order `0..mesh.tets.len()`, so the
/// solution is bit-identical regardless of `workers`.
pub fn solve_tet3d_elasticity_with_workers(
    mesh: &TetMesh,
    youngs: f64,
    poisson: f64,
    dirichlet: &[(usize, f64)],
    nodal_forces: &[(usize, Vec3)],
    cfg: &FemConfig,
    workers: usize,
) -> Result<Vec<f64>, SolverError> {
    let mut mat =
        assemble_tet3d_stiffness_csr(mesh, youngs, poisson, cfg.max_dofs, workers)?;
    let n_dofs = mesh.nodes.len() * 3;
    let mut rhs = vec![0.0_f64; n_dofs];
    for &(nid, f) in nodal_forces {
        if nid >= mesh.nodes.len() || !f.x.is_finite() || !f.y.is_finite() || !f.z.is_finite() {
            return Err(SolverError::InvalidInput(
                "invalid or non-finite nodal force",
            ));
        }
        rhs[nid * 3] += f.x;
        rhs[nid * 3 + 1] += f.y;
        rhs[nid * 3 + 2] += f.z;
    }

    apply_dirichlet_csr(&mut mat, &mut rhs, dirichlet)?;
    mat.into_factorize_direct()?.solve(&rhs)
}

/// Solves 3D linear elasticity on a tetrahedral mesh with Dirichlet displacement BCs and nodal loads.
pub fn solve_tet3d_elasticity(
    mesh: &TetMesh,
    youngs: f64,
    poisson: f64,
    dirichlet: &[(usize, f64)],
    nodal_forces: &[(usize, Vec3)],
    cfg: &FemConfig,
) -> Result<Vec<f64>, SolverError> {
    solve_tet3d_elasticity_with_workers(
        mesh,
        youngs,
        poisson,
        dirichlet,
        nodal_forces,
        cfg,
        default_worker_count(),
    )
}

/// Isotropic linear-elastic material with a linear thermal expansion coefficient (SI units).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ElasticMaterial {
    /// Young's modulus, Pa. Finite and positive.
    pub youngs_pa: f64,
    /// Poisson's ratio, in `[-0.9, 0.499)` like [`solve_tet3d_elasticity`].
    pub poisson: f64,
    /// Secant coefficient of linear thermal expansion, 1/K. Finite (may be zero or negative).
    pub alpha_per_k: f64,
}

impl ElasticMaterial {
    fn validate(&self) -> Result<(), SolverError> {
        if !self.youngs_pa.is_finite()
            || self.youngs_pa <= 0.0
            || !self.poisson.is_finite()
            || !(-0.9..0.499).contains(&self.poisson)
        {
            return Err(SolverError::InvalidInput("invalid E or nu"));
        }
        if !self.alpha_per_k.is_finite() {
            return Err(SolverError::InvalidInput(
                "non-finite thermal expansion coefficient",
            ));
        }
        Ok(())
    }

    /// Lame constants `(lambda, mu)` for this isotropic material.
    #[inline]
    fn lame(&self) -> (f64, f64) {
        let (e, nu) = (self.youngs_pa, self.poisson);
        let lam = e * nu / ((1.0 + nu) * (1.0 - 2.0 * nu));
        let mu = e / (2.0 * (1.0 + nu));
        (lam, mu)
    }
}

/// Uniform traction (force per area, Pa) on one boundary triangle of the mesh.
///
/// The triangle must be a face owned by exactly one tet; node order is free. The
/// consistent load for a constant traction on a linear triangle is `area / 3 * t` per node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TractionFace {
    pub nodes: [usize; 3],
    pub traction_pa: Vec3,
}

/// Nodal temperature field driving the thermal strain `alpha * (T - reference) * [1, 1, 1, 0, 0, 0]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThermalStrainLoad<'a> {
    /// One absolute temperature (K, finite and positive) per mesh node.
    pub temperatures_k: &'a [f64],
    /// Stress-free reference temperature, K (finite and positive).
    pub reference_k: f64,
}

/// Inputs of [`solve_tet3d_elasticity_general`].
#[derive(Debug, Clone, Copy)]
pub struct TetElasticProblem<'a> {
    pub mesh: &'a TetMesh,
    pub materials: &'a [ElasticMaterial],
    /// `element_material[e]` indexes `materials` for tet `e`.
    pub element_material: &'a [usize],
    /// Prescribed displacements as `(dof, value_m)`, `dof = 3 * node + axis`. Each DOF at most once.
    pub dirichlet: &'a [(usize, f64)],
    /// Point forces, N.
    pub nodal_forces: &'a [(usize, Vec3)],
    pub tractions: &'a [TractionFace],
    pub thermal: Option<ThermalStrainLoad<'a>>,
}

/// Result of [`solve_tet3d_elasticity_general`]. Moments are about the origin, on the
/// undeformed geometry (small-displacement theory).
#[derive(Debug, Clone, PartialEq)]
pub struct TetElasticSolution {
    /// `3 * node + axis`, metres.
    pub displacements: Vec<f64>,
    /// Support reaction force on each Dirichlet DOF, N, in `dirichlet` order.
    pub reactions: Vec<f64>,
    /// Sum of point forces and consistent traction loads, N.
    pub applied_force: Vec3,
    /// Sum of support reactions, N.
    pub reaction_force: Vec3,
    /// `applied_force + reaction_force`: zero for a body in equilibrium.
    pub force_residual: Vec3,
    /// Net moment of applied loads and reactions about the origin, N m: zero in equilibrium.
    pub moment_residual: Vec3,
    /// `|force_residual|` over the sum of the magnitudes of all nodal external forces.
    pub relative_force_residual: f64,
    /// `|moment_residual|` over that force scale times the mesh bounding-box diagonal.
    pub relative_moment_residual: f64,
    /// Cauchy stress per tet, Pa, Voigt order `[xx, yy, zz, xy, yz, zx]`.
    pub element_stress_pa: Vec<[f64; 6]>,
    /// Von Mises equivalent stress per tet, Pa.
    pub element_von_mises_pa: Vec<f64>,
}

impl TetElasticSolution {
    /// Displacement of `node`.
    #[must_use]
    pub fn displacement(&self, node: usize) -> Vec3 {
        Vec3::new(
            self.displacements[3 * node],
            self.displacements[3 * node + 1],
            self.displacements[3 * node + 2],
        )
    }
}

/// Von Mises equivalent of a Voigt stress `[xx, yy, zz, xy, yz, zx]`.
#[must_use]
pub fn von_mises(s: &[f64; 6]) -> f64 {
    let [xx, yy, zz, xy, yz, zx] = *s;
    (0.5 * ((xx - yy).powi(2) + (yy - zz).powi(2) + (zz - xx).powi(2))
        + 3.0 * (xy * xy + yz * yz + zx * zx))
        .sqrt()
}

/// Shape-function gradients and volume of a positively oriented linear tet.
fn tet_grads_and_vol(nodes: &[Vec3], tet: [usize; 4]) -> Result<([Vec3; 4], f64), SolverError> {
    let det6 = tet_det6(nodes, tet);
    let mut longest = 0.0_f64;
    for i in 0..4 {
        for j in i + 1..4 {
            longest = longest.max((nodes[tet[i]] - nodes[tet[j]]).length_sq());
        }
    }
    if !det6.is_finite() || det6 < 0.0 {
        return Err(SolverError::InvalidInput(
            "inverted tetrahedron (negative Jacobian)",
        ));
    }
    if det6 <= 1e-12 * longest * longest.sqrt() {
        return Err(SolverError::InvalidInput(
            "degenerate tetrahedron (zero volume)",
        ));
    }
    let inv6 = 1.0 / det6;
    let p0 = nodes[tet[0]];
    let e1 = nodes[tet[1]] - p0;
    let e2 = nodes[tet[2]] - p0;
    let e3 = nodes[tet[3]] - p0;
    let g1 = e2.cross(e3) * inv6;
    let g2 = e3.cross(e1) * inv6;
    let g3 = e1.cross(e2) * inv6;
    let g0 = -(g1 + g2 + g3);
    Ok(([g0, g1, g2, g3], det6 / 6.0))
}

/// Checks that the Dirichlet DOFs remove all six rigid-body modes of the mesh.
fn check_restraint(nodes: &[Vec3], dirichlet: &[(usize, f64)], scale: f64, center: Vec3) -> bool {
    // Gram matrix of the rigid modes restricted to the constrained DOFs. Rotation
    // columns are divided by the mesh size so all six columns have unit scale.
    let mut gram = [[0.0_f64; 6]; 6];
    for &(dof, _) in dirichlet {
        let r = (nodes[dof / 3] - center) * (1.0 / scale);
        let row = match dof % 3 {
            0 => [1.0, 0.0, 0.0, 0.0, r.z, -r.y],
            1 => [0.0, 1.0, 0.0, -r.z, 0.0, r.x],
            _ => [0.0, 0.0, 1.0, r.y, -r.x, 0.0],
        };
        for i in 0..6 {
            for j in 0..6 {
                gram[i][j] += row[i] * row[j];
            }
        }
    }
    // Cholesky with a relative pivot floor: a rank-deficient Gram matrix leaves a free mode.
    let max_diag = (0..6).map(|i| gram[i][i]).fold(0.0_f64, f64::max);
    if max_diag <= 0.0 {
        return false;
    }
    let mut l = [[0.0_f64; 6]; 6];
    for j in 0..6 {
        let d = gram[j][j] - l[j][..j].iter().map(|v| v * v).sum::<f64>();
        if d <= 1e-10 * max_diag {
            return false;
        }
        l[j][j] = d.sqrt();
        for i in j + 1..6 {
            let mut s = gram[i][j];
            for k in 0..j {
                s -= l[i][k] * l[j][k];
            }
            l[i][j] = s / l[j][j];
        }
    }
    true
}

#[derive(Clone, Copy)]
struct TetElemGeom {
    grads: [Vec3; 4],
    vol: f64,
}

struct GeneralElementAssembly {
    ke: [f64; 144],
    geom: TetElemGeom,
}

fn compute_general_element_geom(
    nodes: &[Vec3],
    tet: [usize; 4],
    lam: f64,
    mu: f64,
) -> Result<GeneralElementAssembly, SolverError> {
    let (grads, vol) = tet_grads_and_vol(nodes, tet)?;
    let ke = fill_isotropic_tet_stiffness(&grads, vol, lam, mu);
    Ok(GeneralElementAssembly {
        ke,
        geom: TetElemGeom { grads, vol },
    })
}

#[inline]
fn recover_tet_stress(
    tet: [usize; 4],
    grads: &[Vec3; 4],
    displacements: &[f64],
    lam: f64,
    mu: f64,
    eps_th: f64,
) -> [f64; 6] {
    let mut exx = 0.0;
    let mut eyy = 0.0;
    let mut ezz = 0.0;
    let mut exy = 0.0;
    let mut eyz = 0.0;
    let mut ezx = 0.0;
    for a in 0..4 {
        let d = tet[a] * 3;
        let ux = displacements[d];
        let uy = displacements[d + 1];
        let uz = displacements[d + 2];
        let g = grads[a];
        exx += g.x * ux;
        eyy += g.y * uy;
        ezz += g.z * uz;
        exy += g.y * ux + g.x * uy;
        eyz += g.z * uy + g.y * uz;
        ezx += g.z * ux + g.x * uz;
    }
    exx -= eps_th;
    eyy -= eps_th;
    ezz -= eps_th;
    let tr = lam * (exx + eyy + ezz);
    let two_mu = 2.0 * mu;
    [
        tr + two_mu * exx,
        tr + two_mu * eyy,
        tr + two_mu * ezz,
        mu * exy,
        mu * eyz,
        mu * ezx,
    ]
}

/// Prepared 3D linear-elasticity problem with stiffness matrix, boundary supports,
/// mechanical loads, and sparse Cholesky factor precomputed once for reuse across
/// multiple temperature fields (e.g. transient thermo-elasticity).
pub struct PreparedTetElastic {
    mesh: TetMesh,
    materials: Vec<ElasticMaterial>,
    lame: Vec<(f64, f64)>,
    element_material: Vec<usize>,
    dirichlet: Vec<(usize, f64)>,
    elements: Vec<TetElemGeom>,
    external: Vec<f64>,
    applied_force: Vec3,
    external_moment: Vec3,
    external_scale: f64,
    diag: f64,
    factor: DirichletFactor,
}

impl PreparedTetElastic {
    /// Validates geometry, materials, supports, and tractions, assembles the global
    /// stiffness matrix, and computes the sparse Cholesky factor once.
    pub fn prepare(
        problem: &TetElasticProblem<'_>,
        cfg: &FemConfig,
    ) -> Result<Self, SolverError> {
        Self::prepare_with_workers(problem, cfg, default_worker_count())
    }

    /// Like [`Self::prepare`], with an explicit worker count for parallel element
    /// stiffness computation (`workers` is clamped to at least 1).
    pub fn prepare_with_workers(
        problem: &TetElasticProblem<'_>,
        cfg: &FemConfig,
        workers: usize,
    ) -> Result<Self, SolverError> {
        let mesh = problem.mesh;
        if mesh.nodes.is_empty() || mesh.tets.is_empty() {
            return Err(SolverError::InvalidInput("empty tet mesh"));
        }
        if mesh.nodes.iter().any(|p| !p.is_finite()) {
            return Err(SolverError::InvalidInput("non-finite node coordinate"));
        }
        let n_nodes = mesh.nodes.len();
        if mesh.tets.iter().flatten().any(|&n| n >= n_nodes) {
            return Err(SolverError::InvalidInput(
                "tet references out-of-range node",
            ));
        }
        if problem.materials.is_empty() {
            return Err(SolverError::InvalidInput("no elastic materials"));
        }
        for m in problem.materials {
            m.validate()?;
        }
        if problem.element_material.len() != mesh.tets.len()
            || problem
                .element_material
                .iter()
                .any(|&m| m >= problem.materials.len())
        {
            return Err(SolverError::InvalidInput(
                "element material map must index materials, one per tet",
            ));
        }
        if problem.dirichlet.is_empty() {
            return Err(SolverError::SingularSystem);
        }
        let n_dofs = n_nodes * 3;
        for &(dof, val) in problem.dirichlet {
            if dof >= n_dofs || !val.is_finite() {
                return Err(SolverError::InvalidInput("invalid Dirichlet BC"));
            }
        }

        let (mut lo, mut hi) = (mesh.nodes[0], mesh.nodes[0]);
        for &p in &mesh.nodes {
            lo = lo.min(p);
            hi = hi.max(p);
        }
        let diag = (hi - lo).length();
        if !check_restraint(&mesh.nodes, problem.dirichlet, diag, (lo + hi) * 0.5) {
            return Err(SolverError::SingularSystem);
        }

        let lame: Vec<(f64, f64)> = problem
            .materials
            .iter()
            .map(ElasticMaterial::lame)
            .collect();
        let mut assembler = Block3CsrAssembler::from_elements(n_nodes, &mesh.tets, cfg.max_dofs)?;
        let mut elements = Vec::with_capacity(mesh.tets.len());
        let workers = workers.max(1);
        if workers <= 1 || mesh.tets.len() < PARALLEL_ELEMENT_THRESHOLD {
            for (e, &tet) in mesh.tets.iter().enumerate() {
                let (lam, mu) = lame[problem.element_material[e]];
                let elem = compute_general_element_geom(&mesh.nodes, tet, lam, mu)?;
                assembler.add_element_block(&tet, &elem.ke);
                elements.push(elem.geom);
            }
        } else {
            let chunks = compute_element_chunks(mesh.tets.len(), workers, |range| {
                let mut out = Vec::with_capacity(range.len());
                for e in range {
                    let tet = mesh.tets[e];
                    let (lam, mu) = lame[problem.element_material[e]];
                    out.push(compute_general_element_geom(&mesh.nodes, tet, lam, mu)?);
                }
                Ok(out)
            })?;
            // Assemble in strict 0..mesh.tets.len() order so global matrix summation
            // is bit-identical regardless of worker count.
            let mut elem_idx = 0;
            for chunk in chunks {
                for elem in chunk {
                    assembler.add_element_block(&mesh.tets[elem_idx], &elem.ke);
                    elements.push(elem.geom);
                    elem_idx += 1;
                }
            }
        }

        // External loads, tracked per node for the equilibrium readout.
        let mut external = vec![0.0_f64; n_dofs];
        for &(nid, f) in problem.nodal_forces {
            if nid >= n_nodes || !f.is_finite() {
                return Err(SolverError::InvalidInput(
                    "invalid or non-finite nodal force",
                ));
            }
            external[nid * 3] += f.x;
            external[nid * 3 + 1] += f.y;
            external[nid * 3 + 2] += f.z;
        }
        if !problem.tractions.is_empty() {
            let mut face_count: HashMap<[usize; 3], u32> =
                HashMap::with_capacity(2 * mesh.tets.len());
            for &[a, b, c, d] in &mesh.tets {
                for mut f in [[a, b, c], [a, b, d], [a, c, d], [b, c, d]] {
                    f.sort_unstable();
                    *face_count.entry(f).or_insert(0) += 1;
                }
            }
            for tf in problem.tractions {
                let mut key = tf.nodes;
                key.sort_unstable();
                if !tf.traction_pa.is_finite() {
                    return Err(SolverError::InvalidInput("non-finite traction"));
                }
                if face_count.get(&key) != Some(&1) {
                    return Err(SolverError::InvalidInput(
                        "traction face is not a mesh boundary triangle",
                    ));
                }
                let [p0, p1, p2] = tf.nodes.map(|n| mesh.nodes[n]);
                let area = 0.5 * (p1 - p0).cross(p2 - p0).length();
                let f = tf.traction_pa * (area / 3.0);
                for &n in &tf.nodes {
                    external[n * 3] += f.x;
                    external[n * 3 + 1] += f.y;
                    external[n * 3 + 2] += f.z;
                }
            }
        }

        let mat = assembler.finish();
        let factor = DirichletFactor::from_csr(&mat, problem.dirichlet)?;

        let mut applied_force = Vec3::ZERO;
        let mut external_moment = Vec3::ZERO;
        let mut external_scale = 0.0_f64;
        for (n, p) in mesh.nodes.iter().enumerate() {
            let f = Vec3::new(external[3 * n], external[3 * n + 1], external[3 * n + 2]);
            applied_force += f;
            external_moment += p.cross(f);
            external_scale += f.length();
        }

        Ok(Self {
            mesh: mesh.clone(),
            materials: problem.materials.to_vec(),
            lame,
            element_material: problem.element_material.to_vec(),
            dirichlet: problem.dirichlet.to_vec(),
            elements,
            external,
            applied_force,
            external_moment,
            external_scale,
            diag,
            factor,
        })
    }

    /// Solves for displacements, reactions, equilibrium residuals, and element stresses
    /// under the optional thermal-strain load using the precomputed Cholesky factor.
    pub fn solve_with_thermal(
        &self,
        thermal: Option<ThermalStrainLoad<'_>>,
    ) -> Result<TetElasticSolution, SolverError> {
        let n_nodes = self.mesh.nodes.len();
        if let Some(th) = &thermal {
            if th.temperatures_k.len() != n_nodes {
                return Err(SolverError::InvalidInput(
                    "thermal load needs one temperature per node",
                ));
            }
            if th
                .temperatures_k
                .iter()
                .chain([&th.reference_k])
                .any(|t| !t.is_finite() || *t <= 0.0)
            {
                return Err(SolverError::InvalidInput(
                    "temperatures must be finite and positive kelvin",
                ));
            }
        }

        let mut rhs = self.external.clone();
        let mut elem_eps_th = if thermal.is_some() {
            Vec::with_capacity(self.mesh.tets.len())
        } else {
            Vec::new()
        };
        if let Some(th) = &thermal {
            for (e, (&tet, geom)) in self.mesh.tets.iter().zip(&self.elements).enumerate() {
                let mat_idx = self.element_material[e];
                let alpha = self.materials[mat_idx].alpha_per_k;
                let t_mean = (th.temperatures_k[tet[0]]
                    + th.temperatures_k[tet[1]]
                    + th.temperatures_k[tet[2]]
                    + th.temperatures_k[tet[3]])
                    * 0.25;
                let eps_th = alpha * (t_mean - th.reference_k);
                elem_eps_th.push(eps_th);
                if eps_th != 0.0 {
                    let (lam, mu) = self.lame[mat_idx];
                    // f_th = V B^T D eps_th = V (3 lam + 2 mu) eps_th * grad_a
                    let coeff = geom.vol * (3.0 * lam + 2.0 * mu) * eps_th;
                    for a in 0..4 {
                        let d = tet[a] * 3;
                        let g = geom.grads[a];
                        rhs[d] += coeff * g.x;
                        rhs[d + 1] += coeff * g.y;
                        rhs[d + 2] += coeff * g.z;
                    }
                }
            }
        }

        let (displacements, reactions) = self.factor.solve_with_reactions(&rhs)?;
        if displacements.iter().any(|u| !u.is_finite()) {
            return Err(SolverError::SingularSystem);
        }

        let mut reaction_force = Vec3::ZERO;
        let mut moment = self.external_moment;
        let mut scale = self.external_scale;
        for (&(dof, _), &r) in self.dirichlet.iter().zip(&reactions) {
            let mut f = Vec3::ZERO;
            match dof % 3 {
                0 => f.x = r,
                1 => f.y = r,
                _ => f.z = r,
            }
            reaction_force += f;
            moment += self.mesh.nodes[dof / 3].cross(f);
            scale += r.abs();
        }
        let force_residual = self.applied_force + reaction_force;
        let (relative_force_residual, relative_moment_residual) = if scale > 0.0 {
            (
                force_residual.length() / scale,
                moment.length() / (scale * self.diag),
            )
        } else {
            (0.0, 0.0)
        };

        let mut element_stress_pa = Vec::with_capacity(self.mesh.tets.len());
        let mut element_von_mises_pa = Vec::with_capacity(self.mesh.tets.len());
        for (e, (&tet, geom)) in self.mesh.tets.iter().zip(&self.elements).enumerate() {
            let (lam, mu) = self.lame[self.element_material[e]];
            let eps_th = elem_eps_th.get(e).copied().unwrap_or(0.0);
            let sigma = recover_tet_stress(tet, &geom.grads, &displacements, lam, mu, eps_th);
            element_von_mises_pa.push(von_mises(&sigma));
            element_stress_pa.push(sigma);
        }

        Ok(TetElasticSolution {
            displacements,
            reactions,
            applied_force: self.applied_force,
            reaction_force,
            force_residual,
            moment_residual: moment,
            relative_force_residual,
            relative_moment_residual,
            element_stress_pa,
            element_von_mises_pa,
        })
    }
}

/// Solves 3D linear elasticity on a linear tet mesh with per-element isotropic materials,
/// point forces, uniform boundary-triangle tractions and an optional thermal-strain field.
///
/// Fails closed on inverted or degenerate tets, invalid `(E, nu)`, out-of-range or
/// non-finite inputs, tractions on faces that are not on the mesh boundary, repeated
/// Dirichlet DOFs and supports that leave a rigid-body mode free
/// ([`SolverError::SingularSystem`]).
///
/// The thermal load integrates `-B^T D eps_th` with `eps_th = alpha * (T_mean - T_ref)`
/// per tet; for linear tets the element mean of nodal temperatures is the exact integral.
/// Reported stresses are `D (B u - eps_th)`.
pub fn solve_tet3d_elasticity_general(
    problem: &TetElasticProblem<'_>,
    cfg: &FemConfig,
) -> Result<TetElasticSolution, SolverError> {
    solve_tet3d_elasticity_general_with_workers(problem, cfg, default_worker_count())
}

/// Like [`solve_tet3d_elasticity_general`], with an explicit worker count for parallel
/// element stiffness computation (`workers` is clamped to at least 1).
///
/// Global stiffness and thermal RHS assembly run in strict element index order
/// `0..problem.mesh.tets.len()`, so the solution is bit-identical regardless of `workers`.
pub fn solve_tet3d_elasticity_general_with_workers(
    problem: &TetElasticProblem<'_>,
    cfg: &FemConfig,
    workers: usize,
) -> Result<TetElasticSolution, SolverError> {
    if let Some(th) = &problem.thermal {
        if th.temperatures_k.len() != problem.mesh.nodes.len() {
            return Err(SolverError::InvalidInput(
                "thermal load needs one temperature per node",
            ));
        }
        if th
            .temperatures_k
            .iter()
            .chain([&th.reference_k])
            .any(|t| !t.is_finite() || *t <= 0.0)
        {
            return Err(SolverError::InvalidInput(
                "temperatures must be finite and positive kelvin",
            ));
        }
    }
    let prepared = PreparedTetElastic::prepare_with_workers(problem, cfg, workers)?;
    prepared.solve_with_thermal(problem.thermal)
}

#[cfg(test)]
mod tests {
    use super::element_chunk_ranges;

    fn assert_covers(n_elems: usize, workers: usize) {
        let ranges = element_chunk_ranges(n_elems, workers);
        let mut next = 0;
        for r in &ranges {
            assert_eq!(r.start, next, "n={n_elems} w={workers}");
            assert!(r.end > r.start, "n={n_elems} w={workers}");
            next = r.end;
        }
        assert_eq!(next, n_elems, "n={n_elems} w={workers}");
    }

    #[test]
    fn element_chunks_cover_edge_and_huge_inputs_without_overflow() {
        for workers in [0, 1, 3, usize::MAX / 2 + 1, usize::MAX] {
            for n_elems in [0, 1, 16, 17, 256, 1000] {
                assert_covers(n_elems, workers);
            }
        }
        // Chunk ends near `usize::MAX`, where `start + chunk_size` would overflow.
        for workers in [1, 2, 7] {
            assert_covers(usize::MAX, workers);
            assert_covers(usize::MAX - 1, workers);
        }
    }
}
