//! Matched static L-bracket studies on independent meshes with a shared P1
//! elasticity solver. The imported mesh provides a displacement and volume
//! comparison only. Peak stress and safety remain unverified.

#[path = "../../src/live_adapters/cad_solid.rs"]
#[allow(dead_code)]
mod cad_solid;

use std::path::Path;

use assemblies_drawings::BrepMeshData;
use brep_kernel::{
    brep::{SketchPlaneFrame, Solid},
    config::BrepConfig,
};
use cad_solid::{BoxSide, CadSolidFemSolution, CadSolidFemSpec, CadSurface, Load, Region, Support};
use desktop_studio::msh_study as msh;
use fem::voxel_mesh::{SURFACE_STRESS_NOTE, VoxelResolution};
use fem::{TetElasticSolution, TetMesh, Vec3, tet_det6};

const E: f64 = 200e9;
const NU: f64 = 0.30;
const CAD_VOLUME_MM3: f64 = (100.0 * 20.0 + 20.0 * 60.0) * 40.0;

// Numerical identities only. There is no acceptance tolerance for agreement
// between different meshes.
fn same(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-9 * expected.abs(),
        "{actual:e} vs {expected:e}"
    );
}

fn bracket() -> CadSurface {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../domains/cad/brep-kernel");
    let config = BrepConfig::load_from_crate_dir(&root).unwrap();
    let profile = [
        [0., 0.],
        [100., 0.],
        [100., 20.],
        [20., 20.],
        [20., 80.],
        [0., 80.],
    ];
    let solid =
        Solid::extrude_profile_on_plane(SketchPlaneFrame::xy(), &profile, 40.0, 1, 1, &config)
            .unwrap();
    let volume = solid.mass_properties().unwrap().volume_mm3;
    same(volume, CAD_VOLUME_MM3);
    let surface = BrepMeshData::from_brep_solid(&solid).unwrap();
    CadSurface {
        part_id: "bracket".into(),
        vertices_mm: surface
            .vertices
            .iter()
            .map(|p| Vec3::new(p[0], p[1], p[2]))
            .collect(),
        triangles: surface
            .triangles
            .iter()
            .map(|t| t.map(|i| i as usize))
            .collect(),
        cad_volume_mm3: Some(volume),
        part_revision: None,
    }
}

#[derive(Clone, Copy, Debug)]
struct Case {
    downward_n: f64,
    wall_height_mm: f64,
    load_depth_mm: f64,
}

const FULL: Case = Case {
    downward_n: 250.,
    wall_height_mm: 80.,
    load_depth_mm: 40.,
};

/// Integrate the linear displacement field directly on the extreme plane.
/// An unweighted mean of nodes would bias the nonuniform imported mesh.
fn tip(mesh: &TetMesh, elastic: &TetElasticSolution, depth_mm: f64) -> (usize, f64, f64) {
    let (mut count, mut area, mut integral) = (0, 0.0, 0.0);
    for tet in &mesh.tets {
        let mut loaded = tet.iter().copied().filter(|&n| {
            let p = mesh.nodes[n];
            (p.x - 0.1).abs() < 1e-12 && p.z <= depth_mm * 1e-3 + 1e-12
        });
        if let (Some(i), Some(j), Some(k)) = (loaded.next(), loaded.next(), loaded.next()) {
            let [a, b, c] = [i, j, k].map(|n| mesh.nodes[n]);
            let da = (b - a).cross(c - a).length() / 2.0;
            let [u, v, w] = [i, j, k].map(|n| elastic.displacement(n).y);
            integral += da * (u + v + w) / 3.0;
            area += da;
            count += 1;
        }
    }
    assert!(area > 0.0);
    (count, area, integral / area)
}

fn check_balance(mesh: &TetMesh, elastic: &TetElasticSolution, case: Case, reaction: [f64; 3]) {
    let f = case.downward_n;
    let force = Vec3::Y * f;
    assert!((elastic.applied_force + force).length() < 1e-12 * f);
    assert!((elastic.reaction_force - force).length() < 1e-9 * f);
    let [x, y, z] = reaction;
    assert!((Vec3::new(x, y, z) - force).length() < 1e-9 * f);
    assert!(elastic.relative_force_residual < 1e-9);
    assert!(elastic.relative_moment_residual < 1e-9);

    // Both adapters hold all three axes in ascending DOF order. Recover
    // the actual wall torque to check the line of action as well as force.
    let held: Vec<_> = mesh
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, p)| p.x.abs() < 1e-12 && p.y <= case.wall_height_mm * 1e-3 + 1e-12)
        .collect();
    assert_eq!(3 * held.len(), elastic.reactions.len());
    let reactions = elastic.reactions.as_chunks::<3>().0;
    let mut torque = Vec3::ZERO;
    for ((node, p), &[rx, ry, rz]) in held.into_iter().zip(reactions) {
        assert_eq!(elastic.displacement(node), Vec3::ZERO);
        torque += p.cross(Vec3::new(rx, ry, rz));
    }
    let arm = Vec3::new(0.1, 0.0, case.load_depth_mm * 0.0005);
    assert!(
        (torque - arm.cross(force)).length() < 1e-9 * f * arm.length(),
        "{torque:?}"
    );
    eprintln!(
        "{case:?} n_tets={} V={:.9e} m³ Fy/Ry={:.6}/{:.6} N wall torque={torque:?} N m",
        mesh.tets.len(),
        mesh.volume(),
        elastic.applied_force.y,
        y,
    );
}

/// Independent displacement check from twice the integrated strain energy.
/// Homogeneous isotropic material, zero prescribed displacement, no other load.
fn check_work(mesh: &TetMesh, elastic: &TetElasticSolution, force_n: f64, uy_m: f64) {
    assert!(uy_m < 0.0);
    assert_eq!(mesh.tets.len(), elastic.element_stress_pa.len());
    let mut work = 0.0;
    for (&tet, &[x, y, z, xy, yz, zx]) in mesh.tets.iter().zip(&elastic.element_stress_pa) {
        let volume = tet_det6(&mesh.nodes, tet) / 6.0;
        assert!(volume > 0.0);
        let norm_sq = x * x + y * y + z * z + 2.0 * (xy * xy + yz * yz + zx * zx);
        work += volume * ((1.0 + NU) * norm_sq - NU * (x + y + z).powi(2)) / E;
    }
    same(-work / force_n, uy_m);
}

fn imported_bracket() -> f64 {
    // See fem/tests/fixtures/README.md. The ASCII MSH fixture uses nonuniform
    // spacings, jittered interior coordinates and six tets per retained hex.
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../domains/sim/fem/tests/fixtures/l_bracket.msh");
    let s = msh::solve_msh_file(
        &path,
        &msh::MshStudySpec {
            name: "imported".into(),
            length_unit: msh::LengthUnit::Meters,
            reorient_inverted: false,
            material_name: "steel".into(),
            youngs_pa: E,
            poisson: NU,
            supports: vec![msh::Support::clamp(
                "wall",
                msh::Region::Side(msh::BoxSide::XMin),
            )],
            loads: vec![msh::Load {
                name: "end".into(),
                region: msh::Region::Side(msh::BoxSide::XMax),
                force_n: [0., -FULL.downward_n, 0.],
            }],
        },
    )
    .unwrap();
    assert_eq!(s.input_length_unit, msh::LengthUnit::Meters);
    assert_eq!((s.mesh.nodes.len(), s.mesh.tets.len()), (144, 396));
    same(s.volume_m3, CAD_VOLUME_MM3 * 1e-9);
    assert_eq!(s.supports[0].node_count, 28);
    check_balance(&s.mesh, &s.elastic, FULL, s.supports[0].reaction_n);
    let (faces, area, uy) = tip(&s.mesh, &s.elastic, FULL.load_depth_mm);
    assert_eq!(faces, 12);
    assert_eq!(s.loads[0].face_count, faces);
    same(s.loads[0].area_m2, area);
    same(area, 800e-6);
    check_work(&s.mesh, &s.elastic, FULL.downward_n, uy);
    eprintln!("imported MSH area={area:.9e} m² mean uy={uy:.9e} m");
    uy
}

fn voxel(bracket: &CadSurface, h_mm: f64, case: Case) -> (CadSolidFemSolution, f64) {
    let mut spec = CadSolidFemSpec {
        name: "voxel".into(),
        resolution: VoxelResolution::CellSize(h_mm),
        material_name: "steel".into(),
        youngs_pa: E,
        poisson: NU,
        supports: vec![Support::clamp("wall", Region::Side(BoxSide::XMin))],
        loads: vec![Load {
            name: "end".into(),
            region: Region::Side(BoxSide::XMax),
            force_n: [0., -case.downward_n, 0.],
        }],
    };
    if case.wall_height_mm < FULL.wall_height_mm {
        spec.supports[0].region = Region::Box {
            min_mm: [0.; 3],
            max_mm: [0., case.wall_height_mm, 40.],
        };
    }
    if case.load_depth_mm < FULL.load_depth_mm {
        spec.loads[0].region = Region::Box {
            min_mm: [100., 0., 0.],
            max_mm: [100., 80., case.load_depth_mm],
        };
    }
    let s = cad_solid::solve_cad_surface(bracket, &spec).unwrap();
    let r = &s.voxel;
    assert_eq!(s.mesh.tets.len(), 5 * r.voxel_count);
    assert_eq!(r.repaired_voxels, 0);
    assert!(r.surface_stress_approximate);
    assert_eq!(r.note, SURFACE_STRESS_NOTE);
    same(r.surface_volume, CAD_VOLUME_MM3);
    same(s.mesh.volume(), r.voxel_volume * 1e-9);
    let error = (r.voxel_volume / CAD_VOLUME_MM3 - 1.0).abs();
    assert!((r.relative_volume_error - error).abs() < 1e-12);
    assert!((s.relative_volume_error_vs_cad.unwrap() - error).abs() < 1e-12);
    check_balance(&s.mesh, &s.elastic, case, s.supports[0].reaction_n);
    let (faces, area, uy) = tip(&s.mesh, &s.elastic, case.load_depth_mm);
    assert_eq!(s.loads[0].face_count, faces);
    same(s.loads[0].area_mm2, area * 1e6);
    check_work(&s.mesh, &s.elastic, case.downward_n, uy);
    eprintln!(
        "{} held={} area={area:.9e} m² mean uy={uy:.9e} m",
        s.approximation_statement(),
        s.supports[0].node_count
    );
    (s, uy)
}

#[test]
fn bracket_matches_units_and_loads_across_independent_discretizations() {
    let bracket = bracket();
    let imported = imported_bracket();
    let mut previous = 0.0;
    for (h, grid, cells, held, faces) in [
        (20., [5, 4, 2], 16, 15, 4),
        (10., [10, 8, 4], 128, 45, 16),
        (5., [20, 16, 8], 1024, 153, 64),
    ] {
        let (s, uy) = voxel(&bracket, h, FULL);
        assert_eq!(s.voxel.grid, grid);
        assert_eq!(s.voxel.voxel_count, cells);
        assert_eq!(s.supports[0].node_count, held);
        assert_eq!(s.loads[0].face_count, faces);
        same(s.loads[0].area_mm2, 800.);
        same(s.voxel.voxel_volume, CAD_VOLUME_MM3);
        eprintln!(
            "aligned h={h} mm signed displacement difference vs MSH={:.9e} m ratio={:.6}",
            uy - imported,
            uy / imported
        );
        // Compliance increases for this aligned sequence. A coarse independent
        // mesh cannot establish whether the finest voxel result is accurate.
        assert!(uy < previous);
        previous = uy;
    }

    // A 12.5 mm request fits 8x7x4 cells. Centre sampling makes the legs
    // 25 and 160/7 mm thick, changing BOTH volume and the loaded area.
    let (s, uy) = voxel(&bracket, 12.5, FULL);
    assert_eq!(s.voxel.grid, [8, 7, 4]);
    assert_eq!(s.voxel.voxel_count, (8 * 2 + 5 * 2) * 4);
    same(s.voxel.voxel_volume, 104.0 * 12.5 * (80.0 / 7.0) * 10.0);
    same(s.loads[0].area_mm2, (160.0 / 7.0) * 40.0);
    assert_eq!(s.supports[0].node_count, 40);
    eprintln!(
        "changed geometry h=12.5 mm signed displacement difference vs MSH={:.9e} m",
        uy - imported
    );
}

#[test]
fn fixed_grid_separates_force_clamp_and_load_footprint_effects() {
    let bracket = bracket();
    let (base, uy) = voxel(&bracket, 10., FULL);
    let (double, twice) = voxel(
        &bracket,
        10.,
        Case {
            downward_n: 500.,
            ..FULL
        },
    );
    assert_eq!(base.mesh, double.mesh);
    same(twice, 2.0 * uy);
    let (short, relaxed) = voxel(
        &bracket,
        10.,
        Case {
            wall_height_mm: 40.,
            ..FULL
        },
    );
    assert_eq!(base.mesh, short.mesh);
    assert_eq!(
        (base.supports[0].node_count, short.supports[0].node_count),
        (45, 25)
    );
    assert_eq!(base.loads, short.loads);
    assert!(relaxed < uy); // Removing constraints increases compliance.

    let half = Case {
        load_depth_mm: 20.,
        ..FULL
    };
    let (eccentric, offset) = voxel(&bracket, 10., half);
    assert_eq!(base.mesh, eccentric.mesh);
    same(eccentric.loads[0].area_mm2, 400.);
    // Reciprocal work on the same constrained mesh. Each displacement is
    // integrated against the other solve's traction patch.
    let (_, _, a) = tip(&base.mesh, &base.elastic, half.load_depth_mm);
    let (_, _, b) = tip(&eccentric.mesh, &eccentric.elastic, FULL.load_depth_mm);
    same(a, b);
    assert!(offset < uy);
    eprintln!(
        "fixed 10 mm grid mean uy ratios double={:.6} shorter clamp={:.6} eccentric patch={:.6}",
        twice / uy,
        relaxed / uy,
        offset / uy
    );
}
