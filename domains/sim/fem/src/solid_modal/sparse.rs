//! Shifted sparse Lanczos modal analysis for 3D Tet10 solids, including free-free bodies.
//!
//! The same exact Tet10 stiffness and consistent mass as
//! [`modal_3d_lowest_modes`](super::modal_3d_lowest_modes) are assembled, converted to
//! [`numerics::sparse::CsrMatrix`], and handed to
//! [`numerics::sparse_eigen::sparse_generalized_eigen_smallest`], which runs restarted
//! shift-invert Lanczos on `(K - sigma M)^-1 M`.
//!
//! A clamped solid has `K` positive definite, so `sigma = 0` works. An unconstrained
//! (free-free) solid has six rigid-body modes with `lambda = 0`, so `K` is singular and the
//! shift must be negative: `K - sigma M` is then positive definite and the rigid-body modes
//! come back as the six smallest eigenvalues (`|lambda|` at roundoff level), followed by
//! the lowest elastic modes.
//!
//! Choosing the free-free shift: `K - sigma M` is factorized once, and its conditioning
//! bounds how exactly the rigid-body vectors are locked. Every elastic mode is kept
//! M-orthogonal to them, so their roundoff error limits the attainable elastic residual.
//! A shift between about `-1e-4 omega_1^2` and `-0.1 omega_1^2` (with `omega_1` the
//! expected first elastic frequency) works well; a shift much closer to zero leaves
//! `K - sigma M` nearly singular and the solve may not reach `tol`. For the same reason
//! [`SolidModalOptions::free_free`] uses `tol = 1e-8` rather than the clamped `1e-10`.

use super::{SolidMaterial, SolidMode, enrich_tet10, tet10_stiffness, tet10_unit_mass};
use crate::FemConfig;
use crate::mesh::{TetMesh, Vec3};
use crate::solver::{CsrBuilder, CsrMatrix, SolverError};
use numerics::NumericsError;
use numerics::sparse::CsrMatrix as NumericsCsr;
use numerics::sparse_eigen::{SparseEigenConfig, sparse_generalized_eigen_smallest};

/// Options for [`modal_3d_lowest_modes_sparse`].
#[derive(Debug, Clone, PartialEq)]
pub struct SolidModalOptions {
    /// Shift `sigma` in `omega^2` units (rad^2/s^2). `K - sigma M` must be positive
    /// definite, so `sigma` must lie below the lowest eigenvalue; free-free solids need
    /// `sigma < 0`.
    pub shift: f64,
    /// Relative residual tolerance `|K x - lambda M x| / (|K x| + |lambda| |M x|)`.
    pub tol: f64,
    /// Maximum number of Lanczos restarts after the first cycle.
    pub max_restarts: usize,
    /// Krylov basis size per cycle (the solver uses at least `2 n_modes + 2`).
    pub subspace_size: usize,
    /// Allow a solid with no clamped node. Requires `shift < 0`.
    pub allow_free_free: bool,
}

impl Default for SolidModalOptions {
    fn default() -> Self {
        Self {
            shift: 0.0,
            tol: 1e-10,
            max_restarts: 100,
            subspace_size: 20,
            allow_free_free: false,
        }
    }
}

impl SolidModalOptions {
    /// Options for a free-free solve with the given negative shift and `tol = 1e-8` (see
    /// the module docs for why free-free solves use a looser tolerance).
    #[must_use]
    pub fn free_free(shift: f64) -> Self {
        Self {
            shift,
            tol: 1e-8,
            allow_free_free: true,
            ..Self::default()
        }
    }
}

/// Assembled Tet10 generalized eigenproblem `K x = omega^2 M x` on the free DOFs.
#[derive(Debug, Clone)]
pub struct SolidModalSystem {
    /// Tet10 node positions. The first `vertex_count` are the input mesh nodes (same
    /// order), the rest are edge midpoints.
    pub nodes: Vec<Vec3>,
    /// Number of input mesh nodes.
    pub vertex_count: usize,
    /// Free DOF index of global DOF `3 * node + axis`, or `None` when clamped.
    pub free_index: Vec<Option<usize>>,
    /// Stiffness on the free DOFs.
    pub stiffness: CsrMatrix,
    /// Consistent mass on the free DOFs.
    pub mass: CsrMatrix,
}

impl SolidModalSystem {
    /// Number of free DOFs.
    #[must_use]
    pub fn n_free(&self) -> usize {
        self.stiffness.n
    }

    /// Displacement of every input mesh node for a free-DOF vector (zero where clamped).
    #[must_use]
    pub fn vertex_shape(&self, x: &[f64]) -> Vec<Vec3> {
        (0..self.vertex_count)
            .map(|i| {
                let comp = |d: usize| self.free_index[3 * i + d].map_or(0.0, |f| x[f]);
                Vec3::new(comp(0), comp(1), comp(2))
            })
            .collect()
    }
}

/// Result of [`modal_3d_lowest_modes_sparse`], in ascending eigenvalue order.
#[derive(Debug, Clone, PartialEq)]
pub struct SolidModalResult {
    /// Modes; `omega_rad_s = sqrt(max(lambda, 0))`, so rigid-body modes read about zero.
    pub modes: Vec<SolidMode>,
    /// Signed eigenvalues `lambda = omega^2` (rad^2/s^2). Rigid-body modes have
    /// `|lambda|` at roundoff level and may be slightly negative.
    pub eigenvalues: Vec<f64>,
    /// M-orthonormal eigenvectors on the free DOFs of [`SolidModalSystem`].
    pub vectors: Vec<Vec<f64>>,
    /// Relative residuals `|K x - lambda M x| / (|K x| + |lambda| |M x|)`. A rigid-body
    /// mode is accepted at roundoff level and its ratio reads about 1.
    pub residuals: Vec<f64>,
    /// Lanczos cycles run (first cycle plus restarts).
    pub iterations: usize,
}

/// Converts the FEM CSR matrix to the `core/numerics` CSR layout.
#[must_use]
pub fn to_numerics_csr(m: &CsrMatrix) -> NumericsCsr {
    NumericsCsr {
        rows: m.n,
        cols: m.n,
        row_ptr: m.row_ptr.clone(),
        col_idx: m.col_idx.clone(),
        values: m.values.clone(),
    }
}

/// Assembles the Tet10 stiffness and consistent mass of a solid on its free DOFs.
///
/// `fixed` is evaluated at every Tet10 node (including edge midpoints) and clamps all
/// three translations of the selected nodes. No clamp at all is allowed here.
pub fn assemble_solid_tet10(
    mesh: &TetMesh,
    material: SolidMaterial,
    fixed: impl Fn(Vec3) -> bool,
    cfg: &FemConfig,
) -> Result<SolidModalSystem, SolverError> {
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
    {
        return Err(SolverError::InvalidInput("invalid solid material"));
    }
    mesh.validate()
        .map_err(|_| SolverError::InvalidInput("invalid tet mesh"))?;
    let (nodes, elements) = enrich_tet10(mesh, cfg.max_dofs / 3)?;

    let mut free_index = vec![None; 3 * nodes.len()];
    let mut n_free = 0;
    for (i, &p) in nodes.iter().enumerate() {
        if !fixed(p) {
            for d in 0..3 {
                free_index[3 * i + d] = Some(n_free);
                n_free += 1;
            }
        }
    }
    if n_free == 0 {
        return Err(SolverError::InvalidInput("every DOF is clamped"));
    }

    let mu = youngs / (2.0 * (1.0 + nu));
    let lambda = 2.0 * mu * nu / (1.0 - 2.0 * nu);
    let unit_mass = tet10_unit_mass();
    let mut k_builder = CsrBuilder::new(n_free, cfg.max_dofs)?;
    let mut m_builder = CsrBuilder::new(n_free, cfg.max_dofs)?;
    for ids in &elements {
        let (volume, stiffness) = tet10_stiffness(&nodes, ids, lambda, mu);
        let dofs: [Option<usize>; 30] = std::array::from_fn(|i| free_index[3 * ids[i / 3] + i % 3]);
        for (r, dr) in dofs.iter().enumerate() {
            let Some(dr) = *dr else { continue };
            for (c, dc) in dofs.iter().enumerate() {
                let Some(dc) = *dc else { continue };
                k_builder.add_entry(dr, dc, stiffness[30 * r + c]);
                if r % 3 == c % 3 {
                    m_builder.add_entry(dr, dc, density * volume * unit_mass[r / 3][c / 3]);
                }
            }
        }
    }
    let stiffness = k_builder.finish();
    let mass = m_builder.finish();
    if stiffness
        .values
        .iter()
        .chain(&mass.values)
        .any(|v| !v.is_finite())
    {
        return Err(SolverError::InvalidInput("non-finite stiffness or mass"));
    }
    Ok(SolidModalSystem {
        nodes,
        vertex_count: mesh.nodes.len(),
        free_index,
        stiffness,
        mass,
    })
}

/// Lowest `n_modes` modes of a clamped or free-free Tet10 solid by shifted sparse Lanczos.
///
/// Errors:
/// - [`SolverError::InvalidInput`] for invalid material, mesh, `n_modes` (zero or not
///   below the free DOF count) or options (non-finite shift, non-positive tolerance,
///   zero subspace size), for a solid with no clamped node unless
///   `opts.allow_free_free`, and for a free-free solve with `opts.shift >= 0`.
/// - [`SolverError::SingularSystem`] when `K - shift M` is not positive definite, i.e.
///   the shift is not below the lowest eigenvalue (for instance a partially clamped
///   mechanism solved with `shift >= 0`).
/// - [`SolverError::DidNotConverge`] when Lanczos runs out of restarts.
pub fn modal_3d_lowest_modes_sparse(
    mesh: &TetMesh,
    material: SolidMaterial,
    fixed: impl Fn(Vec3) -> bool,
    n_modes: usize,
    cfg: &FemConfig,
    opts: &SolidModalOptions,
) -> Result<SolidModalResult, SolverError> {
    let system = assemble_solid_tet10(mesh, material, fixed, cfg)?;
    solve_solid_modal_system(&system, n_modes, opts)
}

/// Solves an assembled [`SolidModalSystem`] for its lowest `n_modes` modes.
///
/// See [`modal_3d_lowest_modes_sparse`] for the error contract.
pub fn solve_solid_modal_system(
    system: &SolidModalSystem,
    n_modes: usize,
    opts: &SolidModalOptions,
) -> Result<SolidModalResult, SolverError> {
    validate_options(opts)?;
    let n_free = system.n_free();
    if n_modes == 0 || n_modes >= n_free {
        return Err(SolverError::InvalidInput(
            "n_modes must satisfy 1 <= n_modes < free DOF count",
        ));
    }
    let free_free = system.free_index.iter().all(Option::is_some);
    if free_free {
        if !opts.allow_free_free {
            return Err(SolverError::InvalidInput(
                "no clamped node; set allow_free_free for a free-free solve",
            ));
        }
        if opts.shift >= 0.0 {
            return Err(SolverError::InvalidInput(
                "free-free solve needs a negative shift (rigid-body modes have lambda = 0)",
            ));
        }
    }

    let k = to_numerics_csr(&system.stiffness);
    let m = to_numerics_csr(&system.mass);
    let eig_cfg = SparseEigenConfig {
        shift: opts.shift,
        max_restarts: opts.max_restarts,
        subspace_size: opts.subspace_size,
        tol: opts.tol,
    };
    let result = sparse_generalized_eigen_smallest(&k, &m, n_modes, &eig_cfg).map_err(map_err)?;
    if result.values.len() != n_modes
        || result.values.iter().any(|v| !v.is_finite())
        || result.vectors.iter().any(|v| v.data.len() != n_free)
    {
        return Err(SolverError::DidNotConverge);
    }

    let vectors: Vec<Vec<f64>> = result.vectors.into_iter().map(|v| v.data).collect();
    let modes = result
        .values
        .iter()
        .zip(&vectors)
        .map(|(&lambda, x)| {
            let omega = lambda.max(0.0).sqrt();
            SolidMode {
                omega_rad_s: omega,
                frequency_hz: omega / (2.0 * std::f64::consts::PI),
                shape: system.vertex_shape(x),
            }
        })
        .collect();
    Ok(SolidModalResult {
        modes,
        eigenvalues: result.values,
        vectors,
        residuals: result.residual_norms,
        iterations: result.iterations,
    })
}

fn validate_options(opts: &SolidModalOptions) -> Result<(), SolverError> {
    if !opts.shift.is_finite() {
        return Err(SolverError::InvalidInput("modal shift must be finite"));
    }
    if !opts.tol.is_finite() || opts.tol <= 0.0 || opts.tol >= 1.0 {
        return Err(SolverError::InvalidInput("modal tol must be in (0, 1)"));
    }
    if opts.subspace_size == 0 {
        return Err(SolverError::InvalidInput(
            "modal subspace_size must be positive",
        ));
    }
    Ok(())
}

fn map_err(err: NumericsError) -> SolverError {
    match err {
        NumericsError::NotPositiveDefinite | NumericsError::SingularMatrix => {
            SolverError::SingularSystem
        }
        NumericsError::DidNotConverge { .. } => SolverError::DidNotConverge,
        NumericsError::DimensionMismatch { .. } | NumericsError::NotSquare => {
            SolverError::DimensionMismatch
        }
        NumericsError::InvalidInput(msg) => SolverError::InvalidInput(msg),
    }
}
