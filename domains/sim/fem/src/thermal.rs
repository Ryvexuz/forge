//! 3D steady-state thermal conduction solver on tetrahedral meshes.

use crate::config::FemConfig;
use crate::mesh::{tet_det6, TetMesh, Vec3};
use crate::solver::{CsrBuilder, SolverError};

pub fn solve_tet3d_thermal(
    mesh: &TetMesh,
    conductivity: f64,
    vol_heat_source: f64,
    fixed_temps: &[(usize, f64)],
    cfg: &FemConfig,
) -> Result<Vec<f64>, SolverError> {
    solve_tet3d_thermal_with_reactions(mesh, conductivity, vol_heat_source, fixed_temps, cfg)
        .map(|(temperatures, _)| temperatures)
}

/// Also return heat supplied by each prescribed-temperature node, in the
/// same order as fixed_temps. K T - q is positive for heat entering the body.
pub fn solve_tet3d_thermal_with_reactions(
    mesh: &TetMesh,
    conductivity: f64,
    vol_heat_source: f64,
    fixed_temps: &[(usize, f64)],
    cfg: &FemConfig,
) -> Result<(Vec<f64>, Vec<f64>), SolverError> {
    if !conductivity.is_finite() || conductivity <= 0.0 || !vol_heat_source.is_finite() {
        return Err(SolverError::InvalidInput("invalid thermal conductivity or source"));
    }
    if fixed_temps.is_empty() {
        return Err(SolverError::SingularSystem);
    }
    let n = mesh.nodes.len();
    let mut builder = CsrBuilder::new(n, cfg.max_dofs)?;
    let mut rhs = vec![0.0_f64; n];

    for &tet in &mesh.tets {
        if tet.iter().any(|&node| node >= n) {
            return Err(SolverError::InvalidInput("tet node index out of range"));
        }
        let det6 = tet_det6(&mesh.nodes, tet);
        if !det6.is_finite() || det6 <= 1e-18 {
            return Err(SolverError::InvalidInput("degenerate tet"));
        }
        let inv6 = 1.0 / det6;
        let vol = det6 / 6.0;
        let p0 = mesh.nodes[tet[0]];
        let e1 = mesh.nodes[tet[1]] - p0;
        let e2 = mesh.nodes[tet[2]] - p0;
        let e3 = mesh.nodes[tet[3]] - p0;
        let g1 = e2.cross(e3);
        let g2 = e3.cross(e1);
        let g3 = e1.cross(e2);
        let grads = [
            Vec3::new(-(g1.x + g2.x + g3.x) * inv6, -(g1.y + g2.y + g3.y) * inv6, -(g1.z + g2.z + g3.z) * inv6),
            Vec3::new(g1.x * inv6, g1.y * inv6, g1.z * inv6),
            Vec3::new(g2.x * inv6, g2.y * inv6, g2.z * inv6),
            Vec3::new(g3.x * inv6, g3.y * inv6, g3.z * inv6),
        ];
        let mut ke = [0.0_f64; 16];
        for i in 0..4 {
            for j in 0..4 {
                ke[i * 4 + j] = conductivity * vol * grads[i].dot(grads[j]);
            }
            rhs[tet[i]] += vol_heat_source * vol * 0.25;
        }
        builder.add_local_matrix(&tet, &ke);
    }

    builder.solve_with_reactions(rhs, fixed_temps)
}
