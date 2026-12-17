//! Multi-material conduction with Robin convection and a fluid wall-flux
//! handoff, checked against closed-form 1D series-resistance solutions and
//! global energy conservation.
use fem::TetMesh;
use multiphysics::{
    BoundaryFace, CoupledThermalProblem, MultiPhysicsConfig, MultiPhysicsError, ThermalGeometry,
    ThermalMaterial, WallHeatFlux,
};
use std::path::Path;

/// Wall: layer 1 is brick-like, layer 2 is insulation.
const L1: f64 = 0.2;
const L2: f64 = 0.05;
const K1: f64 = 1.4;
const K2: f64 = 0.04;
const H: f64 = 12.0;
const T0: f64 = 350.0;
const T_INF: f64 = 280.0;

fn limits() -> MultiPhysicsConfig {
    MultiPhysicsConfig::load_from_crate_dir(Path::new(env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn rel(a: f64, b: f64) -> f64 {
    (a - b).abs() / b.abs()
}

/// Exact steady solution of a two-layer wall: T(0) = T0, Robin to T_INF at
/// x = L1 + L2 with an extra inward flux `q_wall` there, and uniform
/// sources `s1`, `s2` in the layers. Returns `(q0, T(x))`, where `q0` is the
/// conductive flux in +x at x = 0.
fn analytic_wall(s1: f64, s2: f64, q_wall: f64) -> (f64, impl Fn(f64) -> f64) {
    let a = T0 - s1 * L1 * L1 / (2.0 * K1) - (s1 * L1 * L2 + s2 * L2 * L2 / 2.0) / K2;
    let b = L1 / K1 + L2 / K2;
    let q0 = (H * (a - T_INF) - q_wall - s1 * L1 - s2 * L2) / (1.0 + H * b);
    let t = move |x: f64| {
        if x <= L1 {
            T0 - (q0 * x + s1 * x * x / 2.0) / K1
        } else {
            let q1 = q0 + s1 * L1;
            let d = x - L1;
            T0 - (q0 * L1 + s1 * L1 * L1 / 2.0) / K1 - (q1 * d + s2 * d * d / 2.0) / K2
        }
    };
    (q0, t)
}

/// Bar through both layers with unequal element sizes per layer.
fn bar(area: f64, n1: usize, n2: usize, materials: Vec<ThermalMaterial>) -> CoupledThermalProblem {
    let mut x = (0..=n1)
        .map(|i| L1 * i as f64 / n1 as f64)
        .collect::<Vec<_>>();
    x.extend((1..=n2).map(|i| L1 + L2 * i as f64 / n2 as f64));
    let ids = (0..n1 + n2).map(|e| usize::from(e >= n1)).collect();
    CoupledThermalProblem::new(
        ThermalGeometry::Bar {
            x_m: x,
            area_m2: area,
        },
        materials,
        ids,
    )
}

fn wall_materials() -> Vec<ThermalMaterial> {
    vec![
        ThermalMaterial::conductive(K1),
        ThermalMaterial::conductive(K2),
    ]
}

#[test]
fn two_material_wall_with_robin_matches_series_resistance() {
    let area = 2.5;
    let (n1, n2) = (8, 5);
    let mut p = bar(area, n1, n2, wall_materials());
    let last = n1 + n2;
    p.fix_temperature(0, T0)
        .add_convection(BoundaryFace::BarEnd(last), H, T_INF);
    let s = p.solve_steady(&limits()).unwrap();

    let r = L1 / K1 + L2 / K2 + 1.0 / H;
    let q = (T0 - T_INF) / r;
    let t_interface = T0 - q * L1 / K1;
    let t_surface = T_INF + q / H;

    let errs = [
        rel(s.temperatures_k[n1], t_interface),
        rel(s.temperatures_k[last], t_surface),
        rel(s.dirichlet_heat_in_w[0], q * area),
        rel(-s.convection_heat_in_w[0], q * area),
        rel(s.element_heat_flux_w_m2[0].x, q),
        rel(s.element_heat_flux_w_m2[last - 1].x, q),
    ];
    eprintln!("series wall q = {q} W/m^2, relative errors {errs:?}");
    assert!(errs.iter().all(|&e| e < 1e-4), "{errs:?}");
    // Linear elements reproduce a piecewise-linear solution at every node.
    let (_, exact) = analytic_wall(0.0, 0.0, 0.0);
    for (i, &t) in s.temperatures_k.iter().enumerate() {
        let x = p.node_position(i).unwrap().x;
        assert!(
            (t - exact(x)).abs() < 1e-9 * (T0 - T_INF),
            "node {i}: {t} vs {}",
            exact(x)
        );
    }
    assert!(s.energy.relative_residual < 1e-12, "{:?}", s.energy);
}

#[test]
fn wall_with_sources_robin_and_fluid_flux_conserves_energy() {
    let (s1, s2, q_wall) = (4.0e3, -1.5e3, 150.0);
    let area = 0.3;
    let (n1, n2) = (10, 7);
    let mut p = bar(area, n1, n2, wall_materials());
    let last = n1 + n2;
    for e in 0..n1 + n2 {
        p.add_volumetric_source(e, if e < n1 { s1 } else { s2 });
    }
    let end = BoundaryFace::BarEnd(last);
    p.fix_temperature(0, T0)
        .add_convection(end, H, T_INF)
        .add_wall_heat_flux(WallHeatFlux {
            faces: vec![end],
            q_into_solid_w_m2: vec![q_wall],
        });
    let s = p.solve_steady(&limits()).unwrap();

    let (q0, exact) = analytic_wall(s1, s2, q_wall);
    for (i, &t) in s.temperatures_k.iter().enumerate() {
        let x = p.node_position(i).unwrap().x;
        assert!(
            (t - exact(x)).abs() < 1e-9 * T0,
            "node {i}: {t} vs {}",
            exact(x)
        );
    }
    assert!(rel(s.dirichlet_heat_in_w[0], q0 * area) < 1e-9);
    let wall = &s.walls[0];
    assert_eq!(wall.wall_temperature_k, vec![s.temperatures_k[last]]);
    assert!(rel(wall.heat_in_w[0], q_wall * area) < 1e-15);

    let e = s.energy;
    eprintln!("1D balance {e:?}");
    assert!(rel(e.source_w, (s1 * L1 + s2 * L2) * area) < 1e-12);
    assert!(e.convection_w < 0.0 && e.wall_flux_w > 0.0 && e.source_w > 0.0);
    assert!(e.relative_residual < 1e-9, "{e:?}");
}

/// Box `[0, L1 + L2] x [0, W] x [0, D]` with the layer boundary on a grid plane.
fn box_problem(ny: usize, nz: usize) -> (CoupledThermalProblem, f64, f64) {
    let (w, d) = (0.1, 0.08);
    let mesh = TetMesh::structured_box(L1 + L2, w, d, 5, ny, nz);
    let ids = mesh
        .tets
        .iter()
        .map(|t| {
            let cx = t.iter().map(|&n| mesh.nodes[n].x).sum::<f64>() / 4.0;
            usize::from(cx > L1)
        })
        .collect();
    let p = CoupledThermalProblem::new(ThermalGeometry::Tet(mesh), wall_materials(), ids);
    (p, w, d)
}

fn fix_cold_face(p: &mut CoupledThermalProblem) {
    for i in 0..p.node_count() {
        if p.node_position(i).unwrap().x == 0.0 {
            p.fix_temperature(i, T0);
        }
    }
}

#[test]
fn tet_box_reproduces_two_material_robin_wall() {
    let (mut p, w, d) = box_problem(2, 2);
    // 50 mm cells put the layer boundary on the plane x = 4 * 0.05.
    let robin = p.boundary_faces_where(|c| (c.x - (L1 + L2)).abs() < 1e-12);
    assert!(!robin.is_empty());
    fix_cold_face(&mut p);
    for &f in &robin {
        p.add_convection(f, H, T_INF);
    }
    let s = p.solve_steady(&limits()).unwrap();

    let (q0, exact) = analytic_wall(0.0, 0.0, 0.0);
    let mut worst = 0.0_f64;
    for (i, &t) in s.temperatures_k.iter().enumerate() {
        let x = p.node_position(i).unwrap().x;
        worst = worst.max((t - exact(x)).abs() / (T0 - T_INF));
    }
    let area: f64 = robin.iter().map(|&f| p.face_area(f).unwrap()).sum();
    assert!(rel(area, w * d) < 1e-12);
    let heat_in = s.dirichlet_heat_in_w.iter().sum::<f64>();
    eprintln!(
        "3D wall worst nodal error {worst:e}, heat {heat_in} vs {}",
        q0 * w * d
    );
    assert!(worst < 1e-9, "{worst}");
    assert!(rel(heat_in, q0 * w * d) < 1e-9);
    assert!(rel(-s.energy.convection_w, q0 * w * d) < 1e-9);
    for f in &s.element_heat_flux_w_m2 {
        assert!(
            rel(f.x, q0) < 1e-8 && f.y.abs() < 1e-8 * q0 && f.z.abs() < 1e-8 * q0,
            "{f:?}"
        );
    }
    assert!(s.energy.relative_residual < 1e-9, "{:?}", s.energy);
}

#[test]
fn tet_box_with_sources_robin_flux_and_fluid_wall_balances_energy() {
    let (mut p, w, d) = box_problem(3, 2);
    fix_cold_face(&mut p);
    for e in 0..p.element_count() {
        p.add_volumetric_source(e, 2.0e4);
    }
    for f in p.boundary_faces_where(|c| (c.x - (L1 + L2)).abs() < 1e-12) {
        p.add_convection(f, H, T_INF);
    }
    // A prescribed loss through the top and a spatially varying fluid flux
    // into the y = 0 side, as a CFD wall-flux output would provide.
    for f in p.boundary_faces_where(|c| (c.z - d).abs() < 1e-12) {
        p.add_heat_flux(f, -40.0);
    }
    let faces = p.boundary_faces_where(|c| c.y.abs() < 1e-12);
    let q: Vec<f64> = faces
        .iter()
        .map(|&f| {
            let BoundaryFace::Triangle(t) = f else {
                unreachable!()
            };
            let x = t
                .iter()
                .map(|&n| p.node_position(n).unwrap().x)
                .sum::<f64>()
                / 3.0;
            300.0 * (0.5 + x / (L1 + L2))
        })
        .collect();
    p.add_wall_heat_flux(WallHeatFlux {
        faces: faces.clone(),
        q_into_solid_w_m2: q.clone(),
    });
    let s = p.solve_steady(&limits()).unwrap();

    let e = s.energy;
    eprintln!("3D balance {e:?}");
    assert!(rel(e.source_w, 2.0e4 * (L1 + L2) * w * d) < 1e-12);
    assert!(rel(e.prescribed_flux_w, -40.0 * (L1 + L2) * w) < 1e-12);
    let expected_wall: f64 = faces
        .iter()
        .zip(&q)
        .map(|(&f, q)| q * p.face_area(f).unwrap())
        .sum();
    assert!(rel(e.wall_flux_w, expected_wall) < 1e-12);
    assert!(e.convection_w < 0.0 && e.dirichlet_w < 0.0 && e.wall_flux_w > 0.0);
    assert!(e.relative_residual < 1e-9, "{e:?}");

    // The returned wall temperatures are face means of the solved field.
    let wall = &s.walls[0];
    assert_eq!(wall.wall_temperature_k.len(), faces.len());
    for (&f, &t) in faces.iter().zip(&wall.wall_temperature_k) {
        let BoundaryFace::Triangle(tri) = f else {
            unreachable!()
        };
        let m = tri.iter().map(|&n| s.temperatures_k[n]).sum::<f64>() / 3.0;
        assert!((t - m).abs() < 1e-12 * m);
    }
}

#[test]
fn transient_bar_conserves_energy_and_reaches_steady_state() {
    let steel = ThermalMaterial {
        conductivity_w_m_k: 50.0,
        density_kg_m3: 7800.0,
        specific_heat_j_kg_k: 500.0,
    };
    let copper = ThermalMaterial {
        conductivity_w_m_k: 390.0,
        density_kg_m3: 8900.0,
        specific_heat_j_kg_k: 385.0,
    };
    let n = 20;
    let x = (0..=n).map(|i| 0.1 * i as f64 / n as f64).collect();
    let ids = (0..n).map(|e| usize::from(e >= n / 2)).collect();
    let mut p = CoupledThermalProblem::new(
        ThermalGeometry::Bar {
            x_m: x,
            area_m2: 1e-3,
        },
        vec![steel, copper],
        ids,
    );
    for e in 0..n / 2 {
        p.add_volumetric_source(e, 1.0e5);
    }
    p.fix_temperature(0, 300.0)
        .add_convection(BoundaryFace::BarEnd(n), 100.0, 290.0)
        .add_wall_heat_flux(WallHeatFlux {
            faces: vec![BoundaryFace::BarEnd(n)],
            q_into_solid_w_m2: vec![500.0],
        });
    let lim = limits();
    let initial = vec![300.0; n + 1];
    let dt = 50.0;
    let history = p.solve_transient(&lim, &initial, dt, 400).unwrap();

    // Net heat in, and the gross heat moved through all terms, which is the
    // scale for round-off in a conservation check.
    let (mut inflow_j, mut gross_j) = (0.0, 0.0);
    for s in &history {
        assert!(s.energy.relative_residual < 1e-9, "{:?}", s.energy);
        let e = s.energy;
        let terms = [
            e.source_w,
            e.dirichlet_w,
            e.convection_w,
            e.prescribed_flux_w,
            e.wall_flux_w,
        ];
        inflow_j += dt * terms.iter().sum::<f64>();
        gross_j += dt * terms.iter().map(|t| t.abs()).sum::<f64>();
    }
    let last = history.last().unwrap();
    let stored =
        p.stored_energy_j(&last.temperatures_k).unwrap() - p.stored_energy_j(&initial).unwrap();
    let err = (stored - inflow_j).abs() / gross_j;
    eprintln!(
        "transient stored {stored} J, net inflow {inflow_j} J, gross {gross_j} J, error {err:e}"
    );
    assert!(stored > 0.0 && err < 1e-9);

    let steady = p.solve_steady(&lim).unwrap();
    for (a, b) in last.temperatures_k.iter().zip(&steady.temperatures_k) {
        assert!((a - b).abs() < 1e-6, "{a} vs {b}");
    }
    assert!(last.energy.storage_rate_w.abs() < 1e-6);
}

#[test]
fn rejects_bad_faces_meshes_and_unanchored_problems() {
    let lim = limits();
    let (mut p, _, _) = box_problem(1, 1);
    let interior = {
        let ThermalGeometry::Tet(mesh) = p.geometry() else {
            unreachable!()
        };
        // The fifth tet of each cell is interior, so all its faces are shared.
        let t = mesh.tets[4];
        BoundaryFace::Triangle([t[0], t[1], t[2]])
    };
    assert!(p.face_area(interior).is_err());
    assert_eq!(
        p.face_area(BoundaryFace::BarEnd(0)),
        Err(MultiPhysicsError::InvalidParams(
            "face kind does not match geometry"
        ))
    );

    // Insulated everywhere with no fixed temperature has no unique solution.
    assert_eq!(p.solve_steady(&lim), Err(MultiPhysicsError::SingularSystem));
    fix_cold_face(&mut p);
    let ok = p.clone();
    p.add_convection(interior, H, T_INF);
    assert!(matches!(
        p.solve_steady(&lim),
        Err(MultiPhysicsError::InvalidParams(_))
    ));

    let mut q = ok.clone();
    let face = q.boundary_faces()[0];
    q.add_wall_heat_flux(WallHeatFlux {
        faces: vec![face, face],
        q_into_solid_w_m2: vec![1.0],
    });
    assert!(matches!(
        q.solve_steady(&lim),
        Err(MultiPhysicsError::InvalidParams(_))
    ));

    let ThermalGeometry::Tet(mut mesh) = ok.geometry().clone() else {
        unreachable!()
    };
    mesh.tets[0].swap(2, 3);
    let n = mesh.tets.len();
    let mut inverted =
        CoupledThermalProblem::new(ThermalGeometry::Tet(mesh), wall_materials(), vec![0; n]);
    inverted.fix_temperature(0, T0);
    assert_eq!(
        inverted.solve_steady(&lim),
        Err(MultiPhysicsError::InvalidParams(
            "tet is inverted or degenerate"
        ))
    );

    // A steady-only material cannot run a transient solve.
    let start = vec![T0; ok.node_count()];
    assert!(ok.solve_transient(&lim, &start, 1.0, 1).is_err());
}
