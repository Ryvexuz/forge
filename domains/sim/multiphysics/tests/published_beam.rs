//! The "Thermally Loaded Beam" verification model from the COMSOL
//! Structural Mechanics Application Library (version 6.4):
//! <https://doc.comsol.com/6.4/doc/com.comsol.help.models.sme.thermally_loaded_beam/thermally_loaded_beam.html>
//!
//! A 3 m simply supported steel beam, 0.04 m square, carries a 50 K difference
//! across its depth and another across its width. COMSOL uses beam elements
//! and types the gradients in. Here a solid model gets them from heat flowing
//! through the side faces, then expands under the solved temperatures.
use fem::{FemConfig, Tet10Mesh, TetMesh, Vec3};
use multiphysics::{CoupledThermalProblem, MultiPhysicsConfig, ThermalGeometry, ThermalMaterial};
use std::path::Path;

const LENGTH: f64 = 3.0;
const SIDE: f64 = 0.04;
const YOUNG: f64 = 210e9;
const POISSON: f64 = 0.3;
const ALPHA: f64 = 11e-6;
const GRADIENT: f64 = 50.0 / SIDE;
/// The model's axis is 200 degrees above the stress-free temperature.
const REFERENCE: f64 = 293.15;
const AXIS: f64 = REFERENCE + 200.0;
/// Any value works: only the ratio of flux to conductivity sets the gradient.
const CONDUCTIVITY: f64 = 44.5;

/// Values printed in the COMSOL documentation, in mm to one decimal place.
const PUBLISHED_Z_MM: f64 = 15.5;
const PUBLISHED_TOTAL_MM: f64 = 21.9;

fn beam(cells: usize) -> (f64, f64, f64) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let limits = MultiPhysicsConfig::load_from_crate_dir(dir).unwrap();
    let fem = FemConfig::load_from_crate_dir(&dir.join("../fem")).unwrap();
    let mesh = TetMesh::structured_box(LENGTH, SIDE, SIDE, cells, 2, 2);
    let centre = |x: f64| {
        let axis = Vec3::new(x, SIDE / 2., SIDE / 2.);
        mesh.nodes
            .iter()
            .position(|&p| (p - axis).length() < 1e-9)
            .expect("the 2x2 section has a node on its axis")
    };

    let mut thermal = CoupledThermalProblem::new(
        ThermalGeometry::Tet(mesh.clone()),
        vec![ThermalMaterial::conductive(CONDUCTIVITY)],
        vec![0; mesh.tets.len()],
    );
    // Hotter toward +y and toward -z, as in the published model.
    let q = CONDUCTIVITY * GRADIENT;
    let sides: [(fn(Vec3) -> f64, f64, f64); 4] = [
        (|p| p.y, SIDE, q),
        (|p| p.y, 0., -q),
        (|p| p.z, 0., q),
        (|p| p.z, SIDE, -q),
    ];
    for (coordinate, at, flux) in sides {
        let faces = thermal.boundary_faces_where(|p| (coordinate(p) - at).abs() < 1e-12);
        assert_eq!(faces.len(), cells * 4);
        for face in faces {
            thermal.add_heat_flux(face, flux);
        }
    }
    thermal.fix_temperature(centre(0.), AXIS);
    let heat = thermal.solve_steady(&limits).unwrap();
    // The side heating balances itself, so the pinned node supplies nothing.
    let through = q * LENGTH * SIDE;
    assert!(heat.dirichlet_heat_in_w[0].abs() < 1e-7 * through);
    for (p, t) in mesh.nodes.iter().zip(&heat.temperatures_k) {
        let expected = AXIS + GRADIENT * ((p.y - SIDE / 2.) - (p.z - SIDE / 2.));
        assert!(
            (t - expected).abs() < 1e-5,
            "{t} K at {p:?}, expected {expected}"
        );
    }

    let solid = Tet10Mesh::from_linear(&mesh, &fem).unwrap();
    let loads = solid
        .thermal_loads(YOUNG, POISSON, ALPHA, REFERENCE, &heat.temperatures_k)
        .unwrap();
    // Simple supports on the axis, plus one restraint against spinning about it.
    let (left, right) = (centre(0.), centre(LENGTH));
    let spin = mesh
        .nodes
        .iter()
        .position(|p| p.x == 0. && p.y == 0. && (p.z - SIDE / 2.).abs() < 1e-12)
        .unwrap();
    let supports = [
        3 * left,
        3 * left + 1,
        3 * left + 2,
        3 * right + 1,
        3 * right + 2,
        3 * spin + 2,
    ]
    .map(|dof| (dof, 0.));
    let result = solid
        .solve(YOUNG, POISSON, &supports, &loads, &fem)
        .unwrap();
    // These supports cannot resist expansion, so nothing should push back.
    let thermal_force = YOUNG * ALPHA * 200. * SIDE * SIDE;
    for r in &result.reactions_n {
        assert!(r.abs() < 1e-5 * thermal_force, "support force {r} N");
    }

    let at = |node: usize| &result.displacements[3 * node..3 * node + 3];
    let middle = at(centre(LENGTH / 2.));
    (
        middle[2].abs() * 1e3,
        middle[1].hypot(middle[2]) * 1e3,
        at(right)[0] * 1e3,
    )
}

#[test]
fn comsol_thermally_loaded_beam_matches_the_published_deflections() {
    let (z, total, axial) = beam(30);
    eprintln!("z {z:.4} mm, total {total:.4} mm, axial {axial:.4} mm");
    // Both published figures, at the precision they are printed.
    assert_eq!((z * 10.).round() / 10., PUBLISHED_Z_MM);
    assert_eq!((total * 10.).round() / 10., PUBLISHED_TOTAL_MM);
    // Roark's simply supported beam, alpha * gradient * L^2 / 8 per direction.
    let exact = ALPHA * GRADIENT * LENGTH * LENGTH / 8. * 1e3;
    assert!((z / exact - 1.).abs() < 1e-3, "{z} vs {exact}");
    assert!((total / (exact * 2f64.sqrt()) - 1.).abs() < 1e-3);
    // The axis grows by alpha * 200 K * L.
    assert!((axial / (ALPHA * 200. * LENGTH * 1e3) - 1.).abs() < 1e-3);

    let coarse = beam(10);
    assert!((coarse.0 / z - 1.).abs() < 1e-3, "{} vs {z}", coarse.0);
}
