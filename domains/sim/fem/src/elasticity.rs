//! Euler-Bernoulli cantilever beam and 3D linear tetrahedral elasticity solvers.

use crate::config::FemConfig;
use crate::mesh::{tet_det6, TetMesh, Vec3};
use crate::solver::{CsrBuilder, SolverError};

/// Solves cantilever beam with `n_elems` equal segments, clamped at `x = 0`, tip load `tip_force_y`.
pub fn solve_cantilever_beam(
    length: f64,
    e_modulus: f64,
    inertia_z: f64,
    tip_force_y: f64,
    n_elems: usize,
    cfg: &FemConfig,
) -> Result<Vec<f64>, SolverError> {
    if !length.is_finite() || length <= 0.0 || !e_modulus.is_finite() || e_modulus <= 0.0
        || !inertia_z.is_finite() || inertia_z <= 0.0 || !tip_force_y.is_finite() || n_elems == 0
    {
        return Err(SolverError::InvalidInput("invalid beam parameters"));
    }
    let n_dofs = 2 * (n_elems + 1);
    let mut builder = CsrBuilder::new(n_dofs, cfg.max_dofs)?;
    let le = length / n_elems as f64;
    let c = e_modulus * inertia_z / (le * le * le);
    let le2 = le * le;
    let k_loc = [
        12.0 * c, 6.0 * le * c, -12.0 * c, 6.0 * le * c,
        6.0 * le * c, 4.0 * le2 * c, -6.0 * le * c, 2.0 * le2 * c,
        -12.0 * c, -6.0 * le * c, 12.0 * c, -6.0 * le * c,
        6.0 * le * c, 2.0 * le2 * c, -6.0 * le * c, 4.0 * le2 * c,
    ];
    for e in 0..n_elems {
        let d = [2 * e, 2 * e + 1, 2 * e + 2, 2 * e + 3];
        builder.add_local_matrix(&d, &k_loc);
    }
    let mut rhs = vec![0.0_f64; n_dofs];
    rhs[2 * n_elems] = tip_force_y;
    builder.apply_dirichlet(&mut rhs, &[(0, 0.0), (1, 0.0)])?;
    let mat = builder.finish();
    mat.solve_direct(&rhs)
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
    if !youngs.is_finite() || youngs <= 0.0 || !poisson.is_finite() || !(-0.9..0.499).contains(&poisson) {
        return Err(SolverError::InvalidInput("invalid E or nu"));
    }
    if mesh.nodes.is_empty() || mesh.tets.is_empty() {
        return Err(SolverError::InvalidInput("empty tet mesh"));
    }
    let n_dofs = mesh.nodes.len() * 3;
    let mut builder = CsrBuilder::new(n_dofs, cfg.max_dofs)?;

    let lam = youngs * poisson / ((1.0 + poisson) * (1.0 - 2.0 * poisson));
    let mu = youngs / (2.0 * (1.0 + poisson));
    let d11 = lam + 2.0 * mu;
    let dmat = [
        [d11, lam, lam, 0.0, 0.0, 0.0],
        [lam, d11, lam, 0.0, 0.0, 0.0],
        [lam, lam, d11, 0.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, mu, 0.0, 0.0],
        [0.0, 0.0, 0.0, 0.0, mu, 0.0],
        [0.0, 0.0, 0.0, 0.0, 0.0, mu],
    ];

    for &tet in &mesh.tets {
        let det6 = tet_det6(&mesh.nodes, tet);
        if !det6.is_finite() || det6 <= 1e-18 {
            return Err(SolverError::InvalidInput("degenerate or inverted tetrahedron"));
        }
        let inv6 = 1.0 / det6;
        let vol = det6 / 6.0;
        let p0 = mesh.nodes[tet[0]];
        let e1 = mesh.nodes[tet[1]] - p0;
        let e2 = mesh.nodes[tet[2]] - p0;
        let e3 = mesh.nodes[tet[3]] - p0;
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
        let g0 = Vec3::new(-(g1.x + g2.x + g3.x), -(g1.y + g2.y + g3.y), -(g1.z + g2.z + g3.z));
        let grads = [g0, g1, g2, g3];

        // B matrix: 6 x 12
        let mut b = [[0.0_f64; 12]; 6];
        for (a, &g) in grads.iter().enumerate() {
            let col = a * 3;
            b[0][col] = g.x;
            b[1][col + 1] = g.y;
            b[2][col + 2] = g.z;
            b[3][col] = g.y;
            b[3][col + 1] = g.x;
            b[4][col + 1] = g.z;
            b[4][col + 2] = g.y;
            b[5][col] = g.z;
            b[5][col + 2] = g.x;
        }
        // Ke = V * B^T * D * B (12 x 12)
        let mut db = [[0.0_f64; 12]; 6];
        for r in 0..6 {
            for c in 0..12 {
                let mut sum = 0.0;
                for m in 0..6 {
                    sum += dmat[r][m] * b[m][c];
                }
                db[r][c] = sum;
            }
        }
        let mut ke = [0.0_f64; 144];
        // D is symmetric. Compute each stiffness pair once so both global
        // entries receive the same rounded contribution from this element.
        for r in 0..12 {
            for c in 0..=r {
                let mut sum = 0.0;
                for m in 0..6 {
                    sum += b[m][r] * db[m][c];
                }
                ke[r * 12 + c] = sum * vol;
                ke[c * 12 + r] = ke[r * 12 + c];
            }
        }
        let dofs = [
            tet[0] * 3, tet[0] * 3 + 1, tet[0] * 3 + 2,
            tet[1] * 3, tet[1] * 3 + 1, tet[1] * 3 + 2,
            tet[2] * 3, tet[2] * 3 + 1, tet[2] * 3 + 2,
            tet[3] * 3, tet[3] * 3 + 1, tet[3] * 3 + 2,
        ];
        builder.add_local_matrix(&dofs, &ke);
    }

    let mut rhs = vec![0.0_f64; n_dofs];
    for &(nid, f) in nodal_forces {
        if nid >= mesh.nodes.len() || !f.x.is_finite() || !f.y.is_finite() || !f.z.is_finite() {
            return Err(SolverError::InvalidInput("invalid or non-finite nodal force"));
        }
        rhs[nid * 3] += f.x;
        rhs[nid * 3 + 1] += f.y;
        rhs[nid * 3 + 2] += f.z;
    }

    builder.apply_dirichlet(&mut rhs, dirichlet)?;
    let mat = builder.finish();
    mat.solve_direct(&rhs)
}
