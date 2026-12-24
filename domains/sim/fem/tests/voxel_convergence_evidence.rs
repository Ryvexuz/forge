//! Two small-strain elasticity problems with exact three-dimensional solutions.
//! Units throughout are m, N and Pa. No stress extremum is a convergence target.

use std::path::Path;

use fem::voxel_mesh::SURFACE_STRESS_NOTE;
use fem::{
    ElasticMaterial, FemConfig, TetElasticProblem, TetElasticSolution, TetMesh, TractionFace, Vec3,
    VoxelResolution, VoxelTetMesh, solve_tet3d_elasticity_general, voxel_tet_mesh,
};

const E: f64 = 200e9;

/// Prism along x with a linear roof from z = side to z = right_height.
fn prism(length: f64, side: f64, right_height: f64, n: usize) -> VoxelTetMesh {
    let vertices: Vec<_> = [0.0, length]
        .into_iter()
        .flat_map(|x| {
            [
                Vec3::new(x, 0.0, 0.0),
                Vec3::new(x, side, 0.0),
                Vec3::new(x, side, right_height),
                Vec3::new(x, 0.0, side),
            ]
        })
        .collect();
    let triangles: Vec<_> = [
        [0, 3, 2, 1],
        [4, 5, 6, 7],
        [0, 1, 5, 4],
        [1, 2, 6, 5],
        [2, 3, 7, 6],
        [3, 0, 4, 7],
    ]
    .into_iter()
    .flat_map(|[a, b, c, d]| [[a, b, c], [a, c, d]])
    .collect();
    let voxel = voxel_tet_mesh(
        &vertices,
        &triangles,
        VoxelResolution::CellSize(side / n as f64),
    )
    .unwrap();
    let r = &voxel.report;
    assert_eq!(r.grid, [(length / side).round() as usize * n, n, n]);
    assert_eq!(r.connected_components, 1);
    assert_eq!(r.repaired_voxels, 0);
    assert!(r.surface_stress_approximate);
    assert_eq!(r.note, SURFACE_STRESS_NOTE);
    let exact = length * side * (side + right_height) / 2.0;
    assert!((r.surface_volume - exact).abs() < 1e-12 * exact);
    assert!((voxel.mesh.volume() - r.voxel_volume).abs() < 1e-12 * exact);
    assert!((r.relative_volume_error - (r.voxel_volume / exact - 1.0).abs()).abs() < 1e-12);
    voxel
}

/// Three vertices on the extreme plane identify one exterior triangle.
fn end_faces(mesh: &TetMesh, length: f64) -> Vec<([usize; 3], f64)> {
    mesh.tets
        .iter()
        .filter_map(|tet| {
            let mut on_plane = tet
                .iter()
                .copied()
                .filter(|&n| (mesh.nodes[n].x - length).abs() < 1e-12 * length);
            let face = [on_plane.next()?, on_plane.next()?, on_plane.next()?];
            let [a, b, c] = face.map(|n| mesh.nodes[n]);
            Some((face, (b - a).cross(c - a).length() * 0.5))
        })
        .collect()
}

fn mean_tip(solution: &TetElasticSolution, faces: &[([usize; 3], f64)], area: f64) -> Vec3 {
    faces.iter().fold(Vec3::ZERO, |sum, &(face, a)| {
        let [u, v, w] = face.map(|n| solution.displacement(n));
        sum + (u + v + w) * (a / (3.0 * area))
    })
}

fn solve(
    mesh: &TetMesh,
    poisson: f64,
    held: &[(usize, f64)],
    forces: &[(usize, Vec3)],
    tractions: &[TractionFace],
) -> TetElasticSolution {
    let cfg = FemConfig::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap();
    let solution = solve_tet3d_elasticity_general(
        &TetElasticProblem {
            mesh,
            materials: &[ElasticMaterial {
                youngs_pa: E,
                poisson,
                alpha_per_k: 0.0,
            }],
            element_material: &vec![0; mesh.tets.len()],
            dirichlet: held,
            nodal_forces: forces,
            tractions,
            thermal: None,
        },
        &cfg,
    )
    .unwrap();
    assert!(solution.relative_force_residual < 1e-9);
    assert!(solution.relative_moment_residual < 1e-9);
    solution
}

#[test]
fn sloped_prism_separates_volume_aliasing_from_axial_solver_error() {
    let (length, side, right_height) = (0.040, 0.020, 0.0072);
    let (force, nu) = (136.0, 0.3);
    let exact_area = side * (side + right_height) / 2.0;
    let exact_tip = force * length / (E * exact_area);

    // At y = (i + 1/2) cells the roof is n - 0.64(i + 1/2) cells high.
    // Counting the centres below this line gives these occupied end squares.
    // Five across has the exact area by cancellation. Six undershoots again.
    for (n, squares) in [(2, 3), (3, 6), (4, 11), (5, 17), (6, 24)] {
        let VoxelTetMesh { mesh, report } = prism(length, side, right_height, n);
        assert_eq!(report.voxel_count, 2 * n * squares);
        let faces = end_faces(&mesh, length);
        assert_eq!(faces.len(), 2 * squares);
        let area = (side / n as f64).powi(2) * squares as f64;
        assert!((faces.iter().map(|(_, a)| a).sum::<f64>() - area).abs() < 1e-12 * area);
        assert!((report.voxel_volume - length * area).abs() < 1e-12 * length * area);

        // Flat roller and three transverse pins remove rigid motion without
        // suppressing the exact Poisson contraction on either cross-section.
        let mut held = Vec::new();
        for (i, p) in mesh.nodes.iter().enumerate().filter(|(_, p)| p.x == 0.0) {
            held.push((3 * i, 0.0));
            if p.y == 0.0 && (p.z == 0.0 || (p.z - side).abs() < 1e-12 * side) {
                held.push((3 * i + 1, 0.0));
                if p.z == 0.0 {
                    held.push((3 * i + 2, 0.0));
                }
            }
        }
        let tractions: Vec<_> = faces
            .iter()
            .map(|&(nodes, _)| TractionFace {
                nodes,
                traction_pa: Vec3::X * (force / area),
            })
            .collect();
        let solution = solve(&mesh, nu, &held, &[], &tractions);
        assert!((solution.applied_force - Vec3::X * force).length() < 1e-12 * force);
        assert!((solution.reaction_force + Vec3::X * force).length() < 1e-9 * force);

        // Uniform axial stress solves each extruded cross-section exactly.
        // P1 reproduces this affine field, including the transverse components.
        let strain = force / (E * area);
        for (i, p) in mesh.nodes.iter().enumerate() {
            let expected = Vec3::new(p.x, -nu * p.y, -nu * p.z) * strain;
            assert!((solution.displacement(i) - expected).length() < 1e-9 * exact_tip);
        }
        let tip = mean_tip(&solution, &faces, area).x;
        assert!((tip / exact_tip - exact_area / area).abs() < 1e-9);
        eprintln!(
            "sloped axial h={:.6} m V={:.9e}/{:.9e} m³ area={area:.9e} m² Fx/Rx={:.6}/{:.6} N ux={tip:.9e}/{exact_tip:.9e} m",
            report.cell_size.x,
            report.voxel_volume,
            report.surface_volume,
            solution.applied_force.x,
            solution.reaction_force.x,
        );
    }
}

#[test]
fn slender_cantilever_refinement_recovers_pure_bending_at_fixed_volume() {
    let (length, side, moment): (f64, f64, f64) = (0.120, 0.010, 0.8);
    let inertia = side.powi(4) / 12.0;
    // At nu=0, ux = -k*x*(y-side/2), uy = k*x²/2, uz = 0 solves
    // 3D elasticity exactly with the whole x=0 plane clamped and k=M/(EI).
    let curvature = moment / (E * inertia);
    let exact_tip = curvature * length * length / 2.0;
    let exact_compliance = moment * curvature * length;
    let mut previous_tip_error = exact_tip;
    let mut previous_compliance = 0.0;
    for n in [1, 2, 4] {
        let VoxelTetMesh { mesh, report } = prism(length, side, side, n);
        assert_eq!(report.voxel_count, 12 * n * n * n);
        assert!(report.relative_volume_error < 1e-12);
        let held: Vec<_> = mesh
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, p)| p.x == 0.0)
            .flat_map(|(i, _)| (0..3).map(move |axis| (3 * i + axis, 0.0)))
            .collect();
        assert_eq!(held.len(), 3 * (n + 1) * (n + 1));
        let faces = end_faces(&mesh, length);
        assert_eq!(faces.len(), 2 * n * n);
        let area = faces.iter().map(|(_, a)| a).sum::<f64>();
        assert!((area - side * side).abs() < 1e-12 * side * side);
        let mut nodal = vec![0.0; mesh.nodes.len()];
        // Consistent load for linear normal traction on the end face.
        // Integral of N_i*N_j is A/6 on the diagonal, A/12 elsewhere.
        for &(face, a) in &faces {
            let t = face.map(|i| -moment * (mesh.nodes[i].y - side / 2.0) / inertia);
            for (i, ti) in face.into_iter().zip(t) {
                nodal[i] += a * (ti + t.iter().sum::<f64>()) / 12.0;
            }
        }
        let forces: Vec<_> = nodal
            .into_iter()
            .enumerate()
            .filter(|(_, f)| *f != 0.0)
            .map(|(i, f)| (i, Vec3::X * f))
            .collect();
        let torque = forces
            .iter()
            .fold(Vec3::ZERO, |sum, &(i, f)| sum + mesh.nodes[i].cross(f));
        assert!((torque - Vec3::Z * moment).length() < 1e-12 * moment);
        let solution = solve(&mesh, 0.0, &held, &forces, &[]);
        assert!(solution.applied_force.length() < 1e-12 * moment / side);
        assert!(solution.reaction_force.length() < 1e-8 * moment / side);
        let mut reaction_moment = Vec3::ZERO;
        for (&(dof, _), &r) in held.iter().zip(&solution.reactions) {
            reaction_moment += mesh.nodes[dof / 3].cross([Vec3::X, Vec3::Y, Vec3::Z][dof % 3] * r);
        }
        assert!((reaction_moment + torque).length() < 1e-8 * moment);

        let tip = mean_tip(&solution, &faces, area).y;
        let compliance = forces
            .iter()
            .map(|&(i, f)| f.dot(solution.displacement(i)))
            .sum::<f64>();
        eprintln!(
            "pure bending h={:.6} m V={:.9e} m³ F/R={:?}/{:?} N Mz/Rz={:.6}/{:.6} N m uy={tip:.9e}/{exact_tip:.9e} m F·u={compliance:.9e}/{exact_compliance:.9e} J",
            report.cell_size.x,
            report.voxel_volume,
            solution.applied_force,
            solution.reaction_force,
            torque.z,
            reaction_moment.z,
        );
        // Conforming P1 gives a lower bound on load work. The additional
        // refinement trends below are observations for these grids only.
        assert!(compliance < exact_compliance);
        assert!(compliance > previous_compliance);
        assert!((tip - exact_tip).abs() < previous_tip_error);
        previous_compliance = compliance;
        previous_tip_error = (tip - exact_tip).abs();
    }
}
