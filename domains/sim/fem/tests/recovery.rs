//! Integration tests for stress recovery, Zienkiewicz-Zhu (ZZ) error estimation,
//! tetrahedral mesh quality metrics, and Dörfler adaptive marking.

use fem::{
    ElasticMaterial, FemConfig, MeshError, RecoveryError, TetElasticProblem, TetMesh, TetQuality,
    TractionFace, Vec3, dorfler_mark, quality_summary, recover_nodal_stress,
    solve_tet3d_elasticity_general, tet_det6, tet_quality, zz_error_estimate,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;

const STEEL: ElasticMaterial = ElasticMaterial {
    youngs_pa: 200e9,
    poisson: 0.3,
    alpha_per_k: 12e-6,
};

const ALUMINIUM: ElasticMaterial = ElasticMaterial {
    youngs_pa: 70e9,
    poisson: 0.33,
    alpha_per_k: 23e-6,
};

fn config() -> FemConfig {
    FemConfig::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn assert_close(actual: f64, expected: f64, tol: f64, ctx: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{ctx}: expected {expected:.16e}, got {actual:.16e} (diff={:.3e}, tol={tol:.3e})",
        (actual - expected).abs()
    );
}

/// Independent textbook isotropic stress-space energy density `sigma^T C^{-1} sigma`
/// in Voigt order `[xx, yy, zz, xy, yz, zx]` with engineering shear compliance `2(1+nu)/E`.
fn analytic_stress_energy_density(s: &[f64; 6], mat: ElasticMaterial) -> f64 {
    let [xx, yy, zz, xy, yz, zx] = *s;
    let e = mat.youngs_pa;
    let nu = mat.poisson;
    (xx * xx + yy * yy + zz * zz - 2.0 * nu * (xx * yy + yy * zz + zz * xx)
        + 2.0 * (1.0 + nu) * (xy * xy + yz * yz + zx * zx))
        / e
}

fn boundary_faces_where(mesh: &TetMesh, keep: impl Fn(Vec3) -> bool) -> Vec<[usize; 3]> {
    let mut faces: HashMap<[usize; 3], ([usize; 3], u32)> = HashMap::new();
    for &[a, b, c, d] in &mesh.tets {
        for f in [[a, c, b], [a, b, d], [a, d, c], [b, c, d]] {
            let mut key = f;
            key.sort_unstable();
            faces.entry(key).or_insert((f, 0)).1 += 1;
        }
    }
    let mut out: Vec<[usize; 3]> = faces
        .into_values()
        .filter(|&(f, n)| n == 1 && f.iter().all(|&i| keep(mesh.nodes[i])))
        .map(|(f, _)| f)
        .collect();
    out.sort_unstable();
    out
}

fn regular_tet_mesh(scale: f64, offset: Vec3) -> TetMesh {
    // Four alternating vertices of a cube, ordered for positive Jacobian (det6 = 2 * scale^3).
    let nodes = vec![
        offset + Vec3::new(0.0, 0.0, 0.0) * scale,
        offset + Vec3::new(1.0, 1.0, 0.0) * scale,
        offset + Vec3::new(0.0, 1.0, 1.0) * scale,
        offset + Vec3::new(1.0, 0.0, 1.0) * scale,
    ];
    let tets = vec![[0, 1, 2, 3]];
    assert!(tet_det6(&nodes, tets[0]) > 0.0);
    TetMesh::from_validated(nodes, tets).unwrap()
}

fn two_tet_mesh(h0: f64, h1: f64) -> TetMesh {
    // Base triangle in z = 0: (0,0,0), (1,0,0), (0,1,0).
    // Tet 0 has apex at (0,0,h0) -> volume = h0 / 6.
    // Tet 1 has apex at (0,0,-h1) with reversed base winding -> volume = h1 / 6.
    let nodes = vec![
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
        Vec3::new(0.0, 0.0, h0),
        Vec3::new(0.0, 0.0, -h1),
    ];
    let tets = vec![[0, 1, 2, 3], [0, 2, 1, 4]];
    assert!(tet_det6(&nodes, tets[0]) > 0.0);
    assert!(tet_det6(&nodes, tets[1]) > 0.0);
    TetMesh::from_validated(nodes, tets).unwrap()
}

#[test]
fn patch_test_uniform_stress_with_normal_and_shear_is_exact() {
    let mesh = TetMesh::structured_box(1.0, 0.5, 0.4, 3, 2, 2);
    let n_tets = mesh.tets.len();
    let element_material = vec![0; n_tets];

    // Non-zero normal and shear components at unit-scale magnitude (checks absolute 1e-9 directly).
    let sigma_unit = [12.5, -4.25, 3.75, 2.5, -1.75, 1.875];
    let stresses_unit = vec![sigma_unit; n_tets];
    let recovered_unit = recover_nodal_stress(&mesh, &stresses_unit).unwrap();
    assert_eq!(recovered_unit.len(), mesh.nodes.len());
    for (node, s) in recovered_unit.iter().enumerate() {
        for c in 0..6 {
            assert_close(
                s[c],
                sigma_unit[c],
                1e-9,
                &format!("unit patch node {node} comp {c}"),
            );
        }
    }

    let report_unit =
        zz_error_estimate(&mesh, &[STEEL], &element_material, &stresses_unit).unwrap();
    assert_eq!(report_unit.element_error_sq.len(), n_tets);
    for (e, &err_sq) in report_unit.element_error_sq.iter().enumerate() {
        assert!(err_sq >= 0.0, "tet {e} negative error_sq {err_sq}");
        assert!(
            err_sq <= 1e-12,
            "tet {e} expected zero error_sq, got {err_sq:e}"
        );
    }
    assert!(
        report_unit.global_relative_error <= 1e-12,
        "expected zero global_relative_error, got {:e}",
        report_unit.global_relative_error
    );
    let expected_energy_unit = mesh.volume() * analytic_stress_energy_density(&sigma_unit, STEEL);
    assert_close(
        report_unit.energy_norm_sq,
        expected_energy_unit,
        1e-12 * expected_energy_unit,
        "unit patch energy_norm_sq",
    );

    // Engineering-scale uniform stress (MPa range, all 6 components non-zero).
    let sigma_mpa = [120e6, -45e6, 30e6, 25e6, -15e6, 18e6];
    let stresses_mpa = vec![sigma_mpa; n_tets];
    let recovered_mpa = recover_nodal_stress(&mesh, &stresses_mpa).unwrap();
    assert_eq!(recovered_mpa.len(), mesh.nodes.len());
    for (node, s) in recovered_mpa.iter().enumerate() {
        for c in 0..6 {
            let rel_err = (s[c] - sigma_mpa[c]).abs() / sigma_mpa[c].abs();
            assert!(
                rel_err < 1e-12,
                "MPa patch node {node} comp {c}: got {}, expected {}, rel_err {rel_err:e}",
                s[c],
                sigma_mpa[c]
            );
        }
    }

    let report_mpa = zz_error_estimate(&mesh, &[STEEL], &element_material, &stresses_mpa).unwrap();
    for (e, &err_sq) in report_mpa.element_error_sq.iter().enumerate() {
        assert!((0.0..=1e-12).contains(&err_sq), "tet {e} err_sq {err_sq:e}");
    }
    assert!(
        report_mpa.global_relative_error <= 1e-12,
        "MPa patch global_relative_error {:e}",
        report_mpa.global_relative_error
    );
    let expected_energy_mpa = mesh.volume() * analytic_stress_energy_density(&sigma_mpa, STEEL);
    assert_close(
        report_mpa.energy_norm_sq,
        expected_energy_mpa,
        1e-12 * expected_energy_mpa,
        "MPa patch energy_norm_sq",
    );

    // Uniform zero stress: must return finite 0.0 (not NaN).
    let zero_stresses = vec![[0.0; 6]; n_tets];
    let recovered_zero = recover_nodal_stress(&mesh, &zero_stresses).unwrap();
    for s in &recovered_zero {
        assert_eq!(*s, [0.0; 6]);
    }
    let report_zero =
        zz_error_estimate(&mesh, &[STEEL], &element_material, &zero_stresses).unwrap();
    assert!(report_zero.element_error_sq.iter().all(|&e| e == 0.0));
    assert_eq!(report_zero.energy_norm_sq, 0.0);
    assert_eq!(report_zero.global_relative_error, 0.0);
}

#[test]
fn two_tet_volume_weighting_and_analytical_zz_error() {
    // Volumes V0 = 1/6, V1 = 3/6 = 1/2 (1:3 volume ratio).
    let mesh = two_tet_mesh(1.0, 3.0);
    let v0 = 1.0 / 6.0;
    let v1 = 3.0 / 6.0;

    let s0 = [100e6, -40e6, 20e6, 35e6, -10e6, 15e6];
    let s1 = [-20e6, 80e6, 60e6, -5e6, 30e6, -25e6];
    let stresses = vec![s0, s1];

    // Check exact volume-weighted nodal stress recovery.
    let nodal = recover_nodal_stress(&mesh, &stresses).unwrap();
    assert_eq!(nodal.len(), 5);
    let shared_expected: [f64; 6] = std::array::from_fn(|c| (v0 * s0[c] + v1 * s1[c]) / (v0 + v1));
    for (node, s_node) in nodal.iter().enumerate().take(3) {
        for c in 0..6 {
            assert_close(
                s_node[c],
                shared_expected[c],
                1e-12 * shared_expected[c].abs().max(1.0),
                &format!("shared node {node} comp {c}"),
            );
        }
    }
    for c in 0..6 {
        assert_close(nodal[3][c], s0[c], 1e-12 * s0[c].abs().max(1.0), "apex 0");
        assert_close(nodal[4][c], s1[c], 1e-12 * s1[c].abs().max(1.0), "apex 1");
    }

    // Analytical ZZ error on each tet with distinct materials (STEEL on tet 0, ALUMINIUM on tet 1):
    // On tet 0, sigma*(x) - s0 = (1 - lambda_3) * (shared_expected - s0).
    // Exact simplex integral: int_K (1 - lambda_3)^2 dV = (3 / 5) * V_K.
    let materials = [STEEL, ALUMINIUM];
    let element_material = [0, 1];
    let report = zz_error_estimate(&mesh, &materials, &element_material, &stresses).unwrap();

    let delta0: [f64; 6] = std::array::from_fn(|c| shared_expected[c] - s0[c]);
    let delta1: [f64; 6] = std::array::from_fn(|c| shared_expected[c] - s1[c]);
    let expected_err0 = 0.6 * v0 * analytic_stress_energy_density(&delta0, STEEL);
    let expected_err1 = 0.6 * v1 * analytic_stress_energy_density(&delta1, ALUMINIUM);
    let expected_h0 = v0 * analytic_stress_energy_density(&s0, STEEL);
    let expected_h1 = v1 * analytic_stress_energy_density(&s1, ALUMINIUM);
    let expected_total_err = expected_err0 + expected_err1;
    let expected_energy = expected_h0 + expected_h1 + expected_total_err;
    let expected_rel = (expected_total_err / expected_energy).sqrt();

    assert_close(
        report.element_error_sq[0],
        expected_err0,
        1e-12 * expected_err0,
        "tet 0 analytical ZZ error_sq",
    );
    assert_close(
        report.element_error_sq[1],
        expected_err1,
        1e-12 * expected_err1,
        "tet 1 analytical ZZ error_sq",
    );
    assert_close(
        report.energy_norm_sq,
        expected_energy,
        1e-12 * expected_energy,
        "two-tet energy_norm_sq",
    );
    assert_close(
        report.global_relative_error,
        expected_rel,
        1e-12,
        "two-tet global_relative_error",
    );

    // Pure shear check: isolates the 2*(1+nu)/E shear compliance factor.
    let shear0 = [0.0, 0.0, 0.0, 40e6, -20e6, 10e6];
    let shear1 = [0.0, 0.0, 0.0, 0.0, 0.0, 0.0];
    let shear_report = zz_error_estimate(&mesh, &[STEEL], &[0, 0], &[shear0, shear1]).unwrap();
    let d_shear0: [f64; 6] = std::array::from_fn(|c| (v1 / (v0 + v1)) * (shear1[c] - shear0[c]));
    let expected_shear_err0 = 0.6
        * v0
        * (2.0 * (1.0 + STEEL.poisson) / STEEL.youngs_pa)
        * (d_shear0[3].powi(2) + d_shear0[4].powi(2) + d_shear0[5].powi(2));
    assert_close(
        shear_report.element_error_sq[0],
        expected_shear_err0,
        1e-12 * expected_shear_err0,
        "pure shear compliance factor 2(1+nu)/E",
    );
}

#[test]
fn regular_tetrahedron_quality_metrics() {
    let expected_dihedral_deg = (1.0_f64 / 3.0).acos().to_degrees();

    for (scale, offset) in [
        (1.0, Vec3::ZERO),
        (1e-4, Vec3::new(3e-4, -2e-4, 5e-4)),
        (1e4, Vec3::new(-1e4, 2.5e4, -7.5e3)),
    ] {
        let mesh = regular_tet_mesh(scale, offset);
        let qualities = tet_quality(&mesh).unwrap();
        assert_eq!(qualities.len(), 1);
        let q = qualities[0];

        assert_close(q.radius_ratio, 1.0, 1e-12, "regular tet radius_ratio");
        assert_close(q.edge_ratio, 1.0, 1e-12, "regular tet edge_ratio");
        assert_close(
            q.min_dihedral_deg,
            expected_dihedral_deg,
            1e-4,
            "regular tet min_dihedral_deg",
        );
        assert_close(
            q.max_dihedral_deg,
            expected_dihedral_deg,
            1e-4,
            "regular tet max_dihedral_deg",
        );

        let summary = quality_summary(&qualities).unwrap();
        assert_eq!(summary.count, 1);
        assert_close(summary.min_radius_ratio, 1.0, 1e-12, "summary min");
        assert_close(summary.mean_radius_ratio, 1.0, 1e-12, "summary mean");
        assert_close(summary.max_edge_ratio, 1.0, 1e-12, "summary max edge");
        assert_close(summary.mean_edge_ratio, 1.0, 1e-12, "summary mean edge");
        assert_eq!(
            summary.radius_ratio_histogram,
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 1]
        );
    }
}

#[test]
fn sliver_tetrahedron_quality_and_summary() {
    // 4 nearly coplanar vertices on a unit square with tiny height h = 0.01.
    let square_sliver = TetMesh::from_validated(
        vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(1.0, 1.0, 0.0),
            Vec3::new(0.0, 1.0, 0.01),
        ],
        vec![[0, 1, 2, 3]],
    )
    .unwrap();

    // 4 nearly coplanar vertices on a unit circle with tiny height h = 0.01.
    let circle_sliver = TetMesh::from_validated(
        vec![
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(0.0, -1.0, 0.01),
        ],
        vec![[0, 1, 2, 3]],
    )
    .unwrap();

    for (name, mesh) in [
        ("square sliver", &square_sliver),
        ("circle sliver", &circle_sliver),
    ] {
        let qualities = tet_quality(mesh).unwrap();
        assert_eq!(qualities.len(), 1);
        let q = qualities[0];
        assert!(
            q.radius_ratio > 0.0 && q.radius_ratio < 0.05,
            "{name}: expected radius_ratio < 0.05, got {}",
            q.radius_ratio
        );
        assert!(
            q.min_dihedral_deg > 0.0 && q.min_dihedral_deg < 5.0,
            "{name}: expected tiny min_dihedral_deg, got {}",
            q.min_dihedral_deg
        );
        assert!(
            q.max_dihedral_deg > 170.0 && q.max_dihedral_deg < 180.0,
            "{name}: expected near-180 max_dihedral_deg, got {}",
            q.max_dihedral_deg
        );

        let summary = quality_summary(&qualities).unwrap();
        assert_eq!(summary.count, 1);
        assert_close(summary.min_radius_ratio, q.radius_ratio, 1e-15, name);
        assert_close(summary.mean_radius_ratio, q.radius_ratio, 1e-15, name);
        assert_eq!(summary.radius_ratio_histogram.iter().sum::<usize>(), 1);
        assert_eq!(summary.radius_ratio_histogram[0], 1);
    }

    // Multi-element mesh summary consistency check.
    let box_mesh = TetMesh::structured_box(1.0, 0.6, 0.4, 3, 2, 2);
    let box_q = tet_quality(&box_mesh).unwrap();
    assert_eq!(box_q.len(), box_mesh.tets.len());
    let box_summary = quality_summary(&box_q).unwrap();

    let expected_min_rr = box_q
        .iter()
        .map(|q| q.radius_ratio)
        .fold(f64::INFINITY, f64::min);
    let expected_mean_rr = box_q.iter().map(|q| q.radius_ratio).sum::<f64>() / box_q.len() as f64;
    let expected_max_er = box_q.iter().map(|q| q.edge_ratio).fold(0.0_f64, f64::max);
    let expected_mean_er = box_q.iter().map(|q| q.edge_ratio).sum::<f64>() / box_q.len() as f64;
    let expected_min_dih = box_q
        .iter()
        .map(|q| q.min_dihedral_deg)
        .fold(f64::INFINITY, f64::min);
    let expected_max_dih = box_q
        .iter()
        .map(|q| q.max_dihedral_deg)
        .fold(0.0_f64, f64::max);

    assert_eq!(box_summary.count, box_mesh.tets.len());
    assert_close(
        box_summary.min_radius_ratio,
        expected_min_rr,
        1e-12,
        "box min_radius_ratio",
    );
    assert_close(
        box_summary.mean_radius_ratio,
        expected_mean_rr,
        1e-12,
        "box mean_radius_ratio",
    );
    assert_close(
        box_summary.max_edge_ratio,
        expected_max_er,
        1e-12,
        "box max_edge_ratio",
    );
    assert_close(
        box_summary.mean_edge_ratio,
        expected_mean_er,
        1e-12,
        "box mean_edge_ratio",
    );
    assert_close(
        box_summary.min_dihedral_deg,
        expected_min_dih,
        1e-12,
        "box min_dihedral_deg",
    );
    assert_close(
        box_summary.max_dihedral_deg,
        expected_max_dih,
        1e-12,
        "box max_dihedral_deg",
    );
    assert_eq!(
        box_summary.radius_ratio_histogram.iter().sum::<usize>(),
        box_mesh.tets.len()
    );

    // Explicit histogram bin boundary check including 0.0 and 1.0.
    let synthetic = [
        TetQuality {
            radius_ratio: 0.0,
            edge_ratio: 10.0,
            min_dihedral_deg: 1.0,
            max_dihedral_deg: 178.0,
        },
        TetQuality {
            radius_ratio: 0.09,
            edge_ratio: 5.0,
            min_dihedral_deg: 10.0,
            max_dihedral_deg: 160.0,
        },
        TetQuality {
            radius_ratio: 0.25,
            edge_ratio: 2.0,
            min_dihedral_deg: 35.0,
            max_dihedral_deg: 120.0,
        },
        TetQuality {
            radius_ratio: 0.9,
            edge_ratio: 1.2,
            min_dihedral_deg: 65.0,
            max_dihedral_deg: 75.0,
        },
        TetQuality {
            radius_ratio: 1.0,
            edge_ratio: 1.0,
            min_dihedral_deg: 70.5,
            max_dihedral_deg: 70.5,
        },
    ];
    let syn_summary = quality_summary(&synthetic).unwrap();
    assert_eq!(syn_summary.count, 5);
    assert_eq!(
        syn_summary.radius_ratio_histogram,
        [2, 0, 1, 0, 0, 0, 0, 0, 0, 2]
    );
    assert_eq!(syn_summary.radius_ratio_histogram.iter().sum::<usize>(), 5);
    assert_close(syn_summary.min_radius_ratio, 0.0, 1e-15, "syn min");
    assert_close(syn_summary.mean_radius_ratio, 2.24 / 5.0, 1e-12, "syn mean");
}

#[test]
fn cantilever_zz_error_decreases_under_mesh_refinement() {
    let (lx, ly, lz) = (0.4, 0.08, 0.08);
    let end_shear_traction = Vec3::new(0.0, -2.5e6, 0.0);
    let cfg = config();

    let solve_cantilever = |nx: usize, ny: usize, nz: usize| {
        let mesh = TetMesh::structured_box(lx, ly, lz, nx, ny, nz);
        let element_material = vec![0; mesh.tets.len()];
        let mut dirichlet = Vec::new();
        for (i, p) in mesh.nodes.iter().enumerate() {
            if p.x.abs() < 1e-12 {
                dirichlet.push((3 * i, 0.0));
                dirichlet.push((3 * i + 1, 0.0));
                dirichlet.push((3 * i + 2, 0.0));
            }
        }
        let tractions: Vec<TractionFace> =
            boundary_faces_where(&mesh, |p| (p.x - lx).abs() < 1e-12)
                .into_iter()
                .map(|nodes| TractionFace {
                    nodes,
                    traction_pa: end_shear_traction,
                })
                .collect();
        assert!(!tractions.is_empty());

        let problem = TetElasticProblem {
            mesh: &mesh,
            materials: &[STEEL],
            element_material: &element_material,
            dirichlet: &dirichlet,
            nodal_forces: &[],
            tractions: &tractions,
            thermal: None,
        };
        let sol = solve_tet3d_elasticity_general(&problem, &cfg).unwrap();
        assert!(sol.relative_force_residual < 1e-9);
        assert!(sol.relative_moment_residual < 1e-9);

        let report =
            zz_error_estimate(&mesh, &[STEEL], &element_material, &sol.element_stress_pa).unwrap();
        (mesh, report)
    };

    let (coarse_mesh, coarse_report) = solve_cantilever(4, 2, 2);
    let (fine_mesh, fine_report) = solve_cantilever(8, 4, 4);

    assert_eq!(coarse_report.element_error_sq.len(), coarse_mesh.tets.len());
    assert_eq!(fine_report.element_error_sq.len(), fine_mesh.tets.len());

    for (label, report) in [("coarse", &coarse_report), ("fine", &fine_report)] {
        assert!(
            report.energy_norm_sq.is_finite() && report.energy_norm_sq > 0.0,
            "{label}: energy_norm_sq={}",
            report.energy_norm_sq
        );
        assert!(
            report.global_relative_error.is_finite()
                && report.global_relative_error > 0.0
                && report.global_relative_error < 1.0,
            "{label}: global_relative_error={}",
            report.global_relative_error
        );
        assert!(
            report
                .element_error_sq
                .iter()
                .all(|&e| e.is_finite() && e >= 0.0),
            "{label}: element_error_sq must be finite and non-negative"
        );
    }

    assert!(
        fine_report.global_relative_error < coarse_report.global_relative_error,
        "expected ZZ global_relative_error to decrease on finer grid: fine={} vs coarse={}",
        fine_report.global_relative_error,
        coarse_report.global_relative_error
    );

    // Dörfler marking integrates cleanly with the ZZ error output.
    let marked = dorfler_mark(&fine_report.element_error_sq, 0.5).unwrap();
    assert!(!marked.is_empty() && marked.len() < fine_mesh.tets.len());
    let unique: HashSet<usize> = marked.iter().copied().collect();
    assert_eq!(unique.len(), marked.len());
    let total_err: f64 = fine_report.element_error_sq.iter().sum();
    let marked_err: f64 = marked
        .iter()
        .map(|&i| fine_report.element_error_sq[i])
        .sum();
    assert!(marked_err >= 0.5 * total_err * (1.0 - 1e-12));
}

#[test]
fn dorfler_marking_behavior_and_tie_breaking() {
    // 1. theta = 1.0 marks all elements, even with non-power-of-two values and zero entries.
    let errors = [1.0, 5.0, 2.0, 0.0, 8.0, 3.0];
    let all_marked = dorfler_mark(&errors, 1.0).unwrap();
    assert_eq!(all_marked, vec![4, 1, 5, 2, 0, 3]);

    let thirds = vec![1.0 / 3.0; 17];
    let all_thirds = dorfler_mark(&thirds, 1.0).unwrap();
    assert_eq!(all_thirds, (0..17).collect::<Vec<_>>());

    let extreme_scales = [1e12, 1.0, 1e-6, 0.0];
    assert_eq!(
        dorfler_mark(&extreme_scales, 1.0).unwrap(),
        vec![0, 1, 2, 3]
    );

    // 2. theta -> 0 marks only the single argmax element.
    assert_eq!(dorfler_mark(&errors, 1e-12).unwrap(), vec![4]);
    assert_eq!(dorfler_mark(&[0.5, 9.5, 4.0, 9.0], 1e-12).unwrap(), vec![1]);

    // 3. Intermediate theta marks the minimal prefix with sum >= theta * total.
    // Sorted descending: idx 4 (8), idx 1 (5), idx 5 (3), idx 2 (2), idx 0 (1), idx 3 (0); total = 19.
    // theta = 0.5 -> target = 9.5: 8 < 9.5, 8 + 5 = 13 >= 9.5 -> [4, 1].
    let mid = dorfler_mark(&errors, 0.5).unwrap();
    assert_eq!(mid, vec![4, 1]);
    let total: f64 = errors.iter().sum();
    let sum_mid: f64 = mid.iter().map(|&i| errors[i]).sum();
    let sum_without_last: f64 = mid[..mid.len() - 1].iter().map(|&i| errors[i]).sum();
    assert!(sum_mid >= 0.5 * total);
    assert!(sum_without_last < 0.5 * total);

    // theta = 0.85 -> target = 16.15: 8 + 5 + 3 = 16 < 16.15, + 2 = 18 >= 16.15 -> [4, 1, 5, 2].
    assert_eq!(dorfler_mark(&errors, 0.85).unwrap(), vec![4, 1, 5, 2]);

    // Exact threshold hit: [1.0, 3.0, 6.0], total = 10.0, theta = 0.6 -> target = 6.0 -> [2].
    assert_eq!(dorfler_mark(&[1.0, 3.0, 6.0], 0.6).unwrap(), vec![2]);

    // 4. Deterministic tie-breaking: equal error values select lower indices first.
    let equal = [5.0, 5.0, 5.0, 5.0];
    assert_eq!(dorfler_mark(&equal, 1e-12).unwrap(), vec![0]);
    assert_eq!(dorfler_mark(&equal, 0.4).unwrap(), vec![0, 1]);
    assert_eq!(dorfler_mark(&equal, 0.75).unwrap(), vec![0, 1, 2]);
    assert_eq!(dorfler_mark(&equal, 1.0).unwrap(), vec![0, 1, 2, 3]);

    let partial_ties = [1.0, 4.0, 4.0, 2.0, 4.0]; // total = 15; ties at indices 1, 2, 4
    assert_eq!(dorfler_mark(&partial_ties, 1e-12).unwrap(), vec![1]);
    assert_eq!(dorfler_mark(&partial_ties, 0.5).unwrap(), vec![1, 2]); // 8 >= 7.5
    assert_eq!(dorfler_mark(&partial_ties, 0.7).unwrap(), vec![1, 2, 4]); // 12 >= 10.5

    // 5. Empty and all-zero slices.
    assert_eq!(dorfler_mark(&[], 0.5).unwrap(), Vec::<usize>::new());
    assert_eq!(dorfler_mark(&[], 1.0).unwrap(), Vec::<usize>::new());
    assert_eq!(
        dorfler_mark(&[0.0, 0.0, 0.0], 0.5).unwrap(),
        Vec::<usize>::new()
    );
    assert_eq!(dorfler_mark(&[0.0, 0.0, 0.0], 1.0).unwrap(), vec![0, 1, 2]);
}

#[test]
fn validation_and_error_cases() {
    let valid_mesh = regular_tet_mesh(1.0, Vec3::ZERO);
    let valid_stress = vec![[10.0, 0.0, 0.0, 0.0, 0.0, 0.0]];

    // Mismatched element_stress length.
    assert_eq!(
        recover_nodal_stress(&valid_mesh, &[]),
        Err(RecoveryError::ElementStressLengthMismatch {
            expected: 1,
            got: 0,
        })
    );
    assert_eq!(
        recover_nodal_stress(&valid_mesh, &[[0.0; 6]; 2]),
        Err(RecoveryError::ElementStressLengthMismatch {
            expected: 1,
            got: 2,
        })
    );
    assert_eq!(
        zz_error_estimate(&valid_mesh, &[STEEL], &[0], &[[0.0; 6]; 2]),
        Err(RecoveryError::ElementStressLengthMismatch {
            expected: 1,
            got: 2,
        })
    );

    // Mismatched element_material length.
    assert_eq!(
        zz_error_estimate(&valid_mesh, &[STEEL], &[], &valid_stress),
        Err(RecoveryError::ElementMaterialLengthMismatch {
            expected: 1,
            got: 0,
        })
    );
    assert_eq!(
        zz_error_estimate(&valid_mesh, &[STEEL], &[0, 0], &valid_stress),
        Err(RecoveryError::ElementMaterialLengthMismatch {
            expected: 1,
            got: 2,
        })
    );

    // Empty materials & out-of-bounds material index.
    assert_eq!(
        zz_error_estimate(&valid_mesh, &[], &[0], &valid_stress),
        Err(RecoveryError::EmptyMaterials)
    );
    assert_eq!(
        zz_error_estimate(&valid_mesh, &[STEEL], &[1], &valid_stress),
        Err(RecoveryError::MaterialIndexOutOfRange {
            element: 0,
            material: 1,
            num_materials: 1,
        })
    );

    // Invalid material parameters.
    for bad_mat in [
        ElasticMaterial {
            youngs_pa: 0.0,
            poisson: 0.3,
            alpha_per_k: 0.0,
        },
        ElasticMaterial {
            youngs_pa: -1e9,
            poisson: 0.3,
            alpha_per_k: 0.0,
        },
        ElasticMaterial {
            youngs_pa: f64::NAN,
            poisson: 0.3,
            alpha_per_k: 0.0,
        },
        ElasticMaterial {
            youngs_pa: 200e9,
            poisson: 0.5,
            alpha_per_k: 0.0,
        },
        ElasticMaterial {
            youngs_pa: 200e9,
            poisson: -1.0,
            alpha_per_k: 0.0,
        },
        ElasticMaterial {
            youngs_pa: 200e9,
            poisson: 0.3,
            alpha_per_k: f64::INFINITY,
        },
    ] {
        assert_eq!(
            zz_error_estimate(&valid_mesh, &[STEEL, bad_mat], &[0], &valid_stress),
            Err(RecoveryError::InvalidMaterial { material: 1 })
        );
    }

    // NaN / Inf in stress.
    for bad_val in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let bad_stress = vec![[1.0, 2.0, 3.0, bad_val, 0.0, 0.0]];
        assert_eq!(
            recover_nodal_stress(&valid_mesh, &bad_stress),
            Err(RecoveryError::NonFiniteStress { element: 0 })
        );
        assert_eq!(
            zz_error_estimate(&valid_mesh, &[STEEL], &[0], &bad_stress),
            Err(RecoveryError::NonFiniteStress { element: 0 })
        );
    }

    // Invalid theta in dorfler_mark.
    for bad_theta in [
        0.0,
        -0.1,
        1.0 + 1e-12,
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert!(
            matches!(
                dorfler_mark(&[1.0, 2.0], bad_theta),
                Err(RecoveryError::InvalidTheta { .. })
            ),
            "expected InvalidTheta for theta={bad_theta}"
        );
    }

    // Invalid element_error_sq in dorfler_mark (negative, NaN, Inf).
    for bad_err in [-1e-15, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(
            matches!(
                dorfler_mark(&[1.0, bad_err, 2.0], 0.5),
                Err(RecoveryError::InvalidElementError { element: 1, .. })
            ),
            "expected InvalidElementError at element 1 for value={bad_err}"
        );
    }

    // Invalid meshes failing TetMesh::validate().
    let empty_mesh = TetMesh {
        nodes: vec![],
        tets: vec![],
    };
    let inverted_mesh = TetMesh {
        nodes: valid_mesh.nodes.clone(),
        tets: vec![[0, 1, 3, 2]],
    };
    let mut unref_nodes = valid_mesh.nodes.clone();
    unref_nodes.push(Vec3::new(9.0, 9.0, 9.0));
    let unreferenced_mesh = TetMesh {
        nodes: unref_nodes,
        tets: valid_mesh.tets.clone(),
    };
    let mut nan_nodes = valid_mesh.nodes.clone();
    nan_nodes[2] = Vec3::new(f64::NAN, 1.0, 1.0);
    let nan_mesh = TetMesh {
        nodes: nan_nodes,
        tets: valid_mesh.tets.clone(),
    };

    assert_eq!(
        recover_nodal_stress(&empty_mesh, &[]),
        Err(RecoveryError::Mesh(MeshError::Empty))
    );
    assert_eq!(
        zz_error_estimate(&empty_mesh, &[STEEL], &[], &[]),
        Err(RecoveryError::Mesh(MeshError::Empty))
    );
    assert_eq!(
        tet_quality(&empty_mesh),
        Err(RecoveryError::Mesh(MeshError::Empty))
    );

    assert!(matches!(
        recover_nodal_stress(&inverted_mesh, &valid_stress),
        Err(RecoveryError::Mesh(MeshError::InvertedTet { tet: 0, .. }))
    ));
    assert!(matches!(
        zz_error_estimate(&inverted_mesh, &[STEEL], &[0], &valid_stress),
        Err(RecoveryError::Mesh(MeshError::InvertedTet { tet: 0, .. }))
    ));
    assert!(matches!(
        tet_quality(&inverted_mesh),
        Err(RecoveryError::Mesh(MeshError::InvertedTet { tet: 0, .. }))
    ));

    assert_eq!(
        recover_nodal_stress(&unreferenced_mesh, &valid_stress),
        Err(RecoveryError::Mesh(MeshError::UnreferencedNode { node: 4 }))
    );
    assert_eq!(
        zz_error_estimate(&unreferenced_mesh, &[STEEL], &[0], &valid_stress),
        Err(RecoveryError::Mesh(MeshError::UnreferencedNode { node: 4 }))
    );
    assert_eq!(
        tet_quality(&unreferenced_mesh),
        Err(RecoveryError::Mesh(MeshError::UnreferencedNode { node: 4 }))
    );

    assert_eq!(
        tet_quality(&nan_mesh),
        Err(RecoveryError::Mesh(MeshError::NonFiniteNode { node: 2 }))
    );

    // quality_summary validation.
    assert_eq!(quality_summary(&[]), Err(RecoveryError::EmptyQualityInput));
    let good_q = TetQuality {
        radius_ratio: 0.8,
        edge_ratio: 1.5,
        min_dihedral_deg: 50.0,
        max_dihedral_deg: 90.0,
    };
    for bad_q in [
        TetQuality {
            radius_ratio: 1.1,
            ..good_q
        },
        TetQuality {
            radius_ratio: f64::NAN,
            ..good_q
        },
        TetQuality {
            edge_ratio: 0.5,
            ..good_q
        },
        TetQuality {
            min_dihedral_deg: 100.0,
            max_dihedral_deg: 80.0,
            ..good_q
        },
    ] {
        assert_eq!(
            quality_summary(&[good_q, bad_q]),
            Err(RecoveryError::InvalidQualityMetric { element: 1 })
        );
    }
}
