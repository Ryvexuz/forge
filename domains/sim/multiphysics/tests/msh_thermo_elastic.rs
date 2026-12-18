//! Coupled 3D thermo-elastic studies driven by Gmsh 4.1 surface groups
//! (`fem::read_msh_str_with_boundary` / `fem::read_msh_file_with_boundary`) and
//! winding-independent inward pressure loads (`fem::pressure_traction_faces`),
//! verified against analytical 1D steady conduction, global energy/force/moment
//! conservation, linear superposition, triangle-winding invariance, the real
//! `l_bracket.msh` fixture, and fail-closed validation cases.

use fem::{
    ElasticMaterial, FemConfig, MshBoundaryImport, MshImportOptions, MshSurfaceGroup, TetMesh,
    Vec3, read_msh_file_with_boundary, read_msh_str_with_boundary,
};
use multiphysics::{
    GmshThermoElasticBuilder, MshStudyError, MshSurfaceMechanicalBc, MshSurfaceThermalBc,
    MultiPhysicsConfig, ThermalMaterial, ThermoElasticSolution,
};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

// Box dimensions [0, 2] x [0, 1] x [0, 0.5] m.
const LX: f64 = 2.0;
const LY: f64 = 1.0;
const LZ: f64 = 0.5;
const AREA_TOP: f64 = LX * LY;
const AREA_X: f64 = LY * LZ;

// Gmsh surface entity tags on the 2x1x0.5 m box.
const TAG_X_MIN: i64 = 11;
const TAG_X_MAX: i64 = 12;
const TAG_Y_MIN: i64 = 21;
const TAG_Y_MAX: i64 = 22;
const TAG_BOTTOM: i64 = 31;
const TAG_TOP: i64 = 32;

const K_STEEL: f64 = 45.0;
const T_REF: f64 = 293.15;
const PRESSURE_PA: f64 = 2.5e5;

const STEEL_THERMAL: ThermalMaterial = ThermalMaterial {
    conductivity_w_m_k: K_STEEL,
    density_kg_m3: 0.0,
    specific_heat_j_kg_k: 0.0,
};

const STEEL_ELASTIC: ElasticMaterial = ElasticMaterial {
    youngs_pa: 200e9,
    poisson: 0.3,
    alpha_per_k: 12e-6,
};

fn configs() -> (MultiPhysicsConfig, FemConfig) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    (
        MultiPhysicsConfig::load_from_crate_dir(dir).unwrap(),
        FemConfig::load_from_crate_dir(&dir.join("../fem")).unwrap(),
    )
}

fn l_bracket_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../fem/tests/fixtures/l_bracket.msh")
}

fn rel(a: f64, b: f64) -> f64 {
    (a - b).abs() / b.abs()
}

fn tri_area(mesh: &TetMesh, tri: [usize; 3]) -> f64 {
    let [p0, p1, p2] = tri.map(|n| mesh.nodes[n]);
    0.5 * (p1 - p0).cross(p2 - p0).length()
}

fn max_abs_diff(a: &[f64], b: &[f64]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f64::max)
}

fn max_abs(vals: &[f64]) -> f64 {
    vals.iter().fold(0.0_f64, |m, &v| m.max(v.abs()))
}

#[derive(Clone, Copy)]
enum TopWinding {
    /// Every top triangle wound outward (+Z cross product).
    Outward,
    /// Alternating half of top triangles reversed (-Z cross product).
    HalfReversed,
    /// Every top triangle wound inward (-Z cross product).
    AllReversed,
}

/// Builds a Gmsh ASCII 4.1 string for the 2x1x0.5 m box subdivided into
/// `4 x 2 x 4` hex cells (75 active nodes, 160 tets, 16 triangles on top/bottom
/// and x-faces), with sparse non-monotonic node tags, an unused node, skipped
/// 0D/1D blocks, mixed triangle windings on side/bottom tags, and configurable
/// winding on `TAG_TOP`.
fn box_msh_v41(top_winding: TopWinding) -> String {
    let mesh = TetMesh::structured_box(LX, LY, LZ, 4, 2, 4);
    let n_nodes = mesh.nodes.len();
    let eps = 1e-12;

    // Collect exterior boundary triangles (faces owned by exactly one tet).
    let mut face_owners: HashMap<[usize; 3], (usize, [usize; 3])> = HashMap::new();
    for &[a, b, c, d] in &mesh.tets {
        for raw in [[a, b, c], [a, b, d], [a, c, d], [b, c, d]] {
            let mut key = raw;
            key.sort_unstable();
            face_owners
                .entry(key)
                .and_modify(|e| e.0 += 1)
                .or_insert((1, raw));
        }
    }

    let mut groups: [(i64, Vec3, Vec<[usize; 3]>); 6] = [
        (TAG_X_MIN, Vec3::new(-1.0, 0.0, 0.0), Vec::new()),
        (TAG_X_MAX, Vec3::new(1.0, 0.0, 0.0), Vec::new()),
        (TAG_Y_MIN, Vec3::new(0.0, -1.0, 0.0), Vec::new()),
        (TAG_Y_MAX, Vec3::new(0.0, 1.0, 0.0), Vec::new()),
        (TAG_BOTTOM, Vec3::new(0.0, 0.0, -1.0), Vec::new()),
        (TAG_TOP, Vec3::new(0.0, 0.0, 1.0), Vec::new()),
    ];

    let mut exterior: Vec<[usize; 3]> = face_owners
        .into_iter()
        .filter_map(|(key, (count, _))| (count == 1).then_some(key))
        .collect();
    exterior.sort_unstable();

    for tri in exterior {
        let pts = tri.map(|i| mesh.nodes[i]);
        let group_idx = if pts.iter().all(|p| p.x.abs() < eps) {
            0
        } else if pts.iter().all(|p| (p.x - LX).abs() < eps) {
            1
        } else if pts.iter().all(|p| p.y.abs() < eps) {
            2
        } else if pts.iter().all(|p| (p.y - LY).abs() < eps) {
            3
        } else if pts.iter().all(|p| p.z.abs() < eps) {
            4
        } else if pts.iter().all(|p| (p.z - LZ).abs() < eps) {
            5
        } else {
            panic!("unexpected exterior triangle {tri:?}");
        };
        let outward = groups[group_idx].1;
        let mut oriented = tri;
        let n = (pts[1] - pts[0]).cross(pts[2] - pts[0]);
        if n.dot(outward) < 0.0 {
            oriented.swap(1, 2);
        }
        groups[group_idx].2.push(oriented);
    }

    // Apply mixed/reversed triangle windings to every surface group.
    for (tag, _, tris) in &mut groups {
        for (i, tri) in tris.iter_mut().enumerate() {
            let flip = if *tag == TAG_TOP {
                match top_winding {
                    TopWinding::Outward => false,
                    TopWinding::HalfReversed => i % 2 == 0,
                    TopWinding::AllReversed => true,
                }
            } else {
                // Non-top tags always carry mixed outward/inward windings.
                i % 2 == 1
            };
            if flip {
                tri.swap(0, 2);
            }
        }
    }

    // Sparse, non-monotonic node tags written in reversed order plus one unused node.
    let node_tag = |i: usize| -> u64 { 100 + 3 * (i as u64) };
    let unused_tag: u64 = 9999;

    let mut s = String::from("$MeshFormat\n4.1 0 8\n$EndMeshFormat\n");
    writeln!(
        s,
        "$Nodes\n1 {} {} {unused_tag}\n3 1 0 {}",
        n_nodes + 1,
        node_tag(0),
        n_nodes + 1
    )
    .unwrap();
    for i in (0..n_nodes).rev() {
        writeln!(s, "{}", node_tag(i)).unwrap();
    }
    writeln!(s, "{unused_tag}").unwrap();
    for i in (0..n_nodes).rev() {
        let p = mesh.nodes[i];
        writeln!(s, "{:?} {:?} {:?}", p.x, p.y, p.z).unwrap();
    }
    s.push_str("9.0 9.0 9.0\n$EndNodes\n");

    let mut blocks: Vec<(u32, i64, u32, Vec<String>)> = Vec::new();
    let mut elem_id: u64 = 1;
    // Lower-dimensional entities skipped by boundary import.
    blocks.push((0, 1, 15, vec![format!("{elem_id} {}", node_tag(0))]));
    elem_id += 1;
    blocks.push((
        1,
        1,
        1,
        vec![format!("{elem_id} {} {}", node_tag(0), node_tag(1))],
    ));
    elem_id += 1;

    for (tag, _, tris) in &groups {
        let mut lines = Vec::with_capacity(tris.len());
        for &[a, b, c] in tris {
            lines.push(format!(
                "{elem_id} {} {} {}",
                node_tag(a),
                node_tag(b),
                node_tag(c)
            ));
            elem_id += 1;
        }
        blocks.push((2, *tag, 2, lines));
    }

    let mut tet_lines = Vec::with_capacity(mesh.tets.len());
    for &[a, b, c, d] in &mesh.tets {
        tet_lines.push(format!(
            "{elem_id} {} {} {} {}",
            node_tag(a),
            node_tag(b),
            node_tag(c),
            node_tag(d)
        ));
        elem_id += 1;
    }
    blocks.push((3, 1, 4, tet_lines));

    let total_elems: usize = blocks.iter().map(|b| b.3.len()).sum();
    writeln!(
        s,
        "$Elements\n{} {total_elems} 1 {}",
        blocks.len(),
        elem_id - 1
    )
    .unwrap();
    for (dim, tag, ty, lines) in &blocks {
        writeln!(s, "{dim} {tag} {ty} {}", lines.len()).unwrap();
        for l in lines {
            writeln!(s, "{l}").unwrap();
        }
    }
    s.push_str("$EndElements\n");
    s
}

fn import_box(top_winding: TopWinding) -> MshBoundaryImport {
    read_msh_str_with_boundary(&box_msh_v41(top_winding), MshImportOptions::default()).unwrap()
}

fn assert_mixed_winding(mesh: &TetMesh, tris: &[[usize; 3]], outward: Vec3) {
    let mut pos = 0usize;
    let mut neg = 0usize;
    for &t in tris {
        let [p0, p1, p2] = t.map(|n| mesh.nodes[n]);
        let dot = (p1 - p0).cross(p2 - p0).dot(outward);
        if dot > 0.0 {
            pos += 1;
        } else if dot < 0.0 {
            neg += 1;
        }
    }
    assert!(
        pos > 0 && neg > 0,
        "expected mixed triangle windings, got pos={pos} neg={neg}"
    );
}

fn assert_mechanical_equilibrium(sol: &ThermoElasticSolution, expected_applied_force: Vec3) {
    let f_scale = expected_applied_force.length();
    if f_scale > 0.0 {
        assert!(
            (sol.elastic.applied_force - expected_applied_force).length() < 1e-12 * f_scale,
            "applied {:?} vs expected {:?}",
            sol.elastic.applied_force,
            expected_applied_force
        );
        assert!(
            (sol.elastic.reaction_force + expected_applied_force).length() < 1e-9 * f_scale,
            "reaction {:?} vs expected {:?}",
            sol.elastic.reaction_force,
            -expected_applied_force
        );
    } else {
        assert!(
            sol.elastic.applied_force.length() == 0.0,
            "expected zero applied force, got {:?}",
            sol.elastic.applied_force
        );
    }
    assert!(
        sol.elastic.relative_force_residual < 1e-9,
        "force residual {:e}",
        sol.elastic.relative_force_residual
    );
    assert!(
        sol.elastic.relative_moment_residual < 1e-9,
        "moment residual {:e}",
        sol.elastic.relative_moment_residual
    );
}

fn assert_equilibrium(sol: &ThermoElasticSolution, expected_applied_force: Vec3) {
    assert!(
        sol.thermal_energy.relative_residual < 1e-10,
        "thermal energy residual {:e}: {:?}",
        sol.thermal_energy.relative_residual,
        sol.thermal_energy
    );
    assert_mechanical_equilibrium(sol, expected_applied_force);
}

fn assert_superposition(
    combined: &ThermoElasticSolution,
    thermal_only: &ThermoElasticSolution,
    mechanical_only: &ThermoElasticSolution,
) {
    let u_comb = &combined.elastic.displacements;
    let u_th = &thermal_only.elastic.displacements;
    let u_me = &mechanical_only.elastic.displacements;
    let u_scale = max_abs(u_comb);
    assert!(u_scale > 0.0);
    assert!(max_abs(u_th) > 0.0, "thermal response must be non-zero");
    assert!(max_abs(u_me) > 0.0, "mechanical response must be non-zero");

    let mut worst_u = 0.0_f64;
    for ((&c, &t), &m) in u_comb.iter().zip(u_th).zip(u_me) {
        worst_u = worst_u.max((c - (t + m)).abs());
    }
    assert!(
        worst_u < 1e-11 * u_scale,
        "displacement superposition error {worst_u:e} vs scale {u_scale:e} (rel {:e})",
        worst_u / u_scale
    );

    let s_scale = combined
        .elastic
        .element_stress_pa
        .iter()
        .flatten()
        .fold(0.0_f64, |m, &s| m.max(s.abs()));
    let mut worst_s = 0.0_f64;
    for ((c, t), m) in combined
        .elastic
        .element_stress_pa
        .iter()
        .zip(&thermal_only.elastic.element_stress_pa)
        .zip(&mechanical_only.elastic.element_stress_pa)
    {
        for k in 0..6 {
            worst_s = worst_s.max((c[k] - (t[k] + m[k])).abs());
        }
    }
    assert!(
        worst_s < 1e-10 * s_scale,
        "stress superposition error {worst_s:e} vs scale {s_scale:e}",
    );
}

#[test]
fn box_fixed_temperatures_clamp_and_inward_pressure_with_superposition() {
    let (mp_cfg, fem_cfg) = configs();
    let imported = import_box(TopWinding::HalfReversed);

    // Sanity check imported mesh geometry and mixed triangle windings.
    assert_eq!(imported.mesh.nodes.len(), 75);
    assert_eq!(imported.mesh.tets.len(), 160);
    assert!(rel(imported.mesh.volume(), LX * LY * LZ) < 1e-12);
    let top = imported.surface(TAG_TOP).unwrap();
    let bottom = imported.surface(TAG_BOTTOM).unwrap();
    assert_eq!(top.triangles.len(), 16);
    assert_eq!(bottom.triangles.len(), 16);
    let top_area: f64 = top
        .triangles
        .iter()
        .map(|&t| tri_area(&imported.mesh, t))
        .sum();
    assert!(rel(top_area, AREA_TOP) < 1e-12);
    assert_mixed_winding(&imported.mesh, &top.triangles, Vec3::new(0.0, 0.0, 1.0));
    assert_mixed_winding(&imported.mesh, &bottom.triangles, Vec3::new(0.0, 0.0, -1.0));

    let t_bot = 300.0;
    let t_top = 380.0;

    // Combined study: fixed temperatures on opposite bottom/top tags, clamp bottom,
    // inward pressure on top.
    let mut combined_builder =
        GmshThermoElasticBuilder::new(imported.clone(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
    combined_builder
        .add_thermal_bc(
            TAG_BOTTOM,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: t_bot,
            },
        )
        .add_thermal_bc(
            TAG_TOP,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: t_top,
            },
        )
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp)
        .add_mechanical_bc(
            TAG_TOP,
            MshSurfaceMechanicalBc::InwardPressure {
                pressure_pa: PRESSURE_PA,
            },
        );
    let sol_combined = combined_builder.solve(&mp_cfg, &fem_cfg).unwrap();

    // Exact linear temperature profile T(z) across all 75 nodes (including 3 interior z-planes).
    let mut worst_t = 0.0_f64;
    let mut interior_checked = 0usize;
    for (n, p) in imported.mesh.nodes.iter().enumerate() {
        let expected_t = t_bot + (t_top - t_bot) * (p.z / LZ);
        worst_t = worst_t.max((sol_combined.temperatures_k[n] - expected_t).abs());
        if p.z > 1e-9 && p.z < LZ - 1e-9 {
            interior_checked += 1;
        }
    }
    assert_eq!(interior_checked, 45);
    assert!(
        worst_t < 1e-11 * (t_top - t_bot),
        "linear temperature profile error {worst_t:e}"
    );

    // Global energy, exact Z reaction +p*A, and mechanical force/moment equilibrium.
    let expected_force = Vec3::new(0.0, 0.0, -PRESSURE_PA * AREA_TOP);
    assert_equilibrium(&sol_combined, expected_force);
    assert!(
        rel(
            sol_combined.elastic.reaction_force.z,
            PRESSURE_PA * AREA_TOP
        ) < 1e-9,
        "Z reaction {} vs {}",
        sol_combined.elastic.reaction_force.z,
        PRESSURE_PA * AREA_TOP
    );
    for &n in &bottom.nodes {
        assert_eq!(sol_combined.elastic.displacement(n), Vec3::ZERO);
    }

    // Linear superposition: u_combined == u_thermal + u_pressure within 1e-11.
    let mut thermal_only_builder =
        GmshThermoElasticBuilder::new(imported.clone(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
    thermal_only_builder
        .add_thermal_bc(
            TAG_BOTTOM,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: t_bot,
            },
        )
        .add_thermal_bc(
            TAG_TOP,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: t_top,
            },
        )
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp);
    let sol_thermal = thermal_only_builder.solve(&mp_cfg, &fem_cfg).unwrap();
    assert_equilibrium(&sol_thermal, Vec3::ZERO);

    let mut pressure_only_builder =
        GmshThermoElasticBuilder::new(imported, STEEL_THERMAL, STEEL_ELASTIC, T_REF);
    pressure_only_builder
        .add_thermal_bc(
            TAG_BOTTOM,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: T_REF,
            },
        )
        .add_thermal_bc(
            TAG_TOP,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: T_REF,
            },
        )
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp)
        .add_mechanical_bc(
            TAG_TOP,
            MshSurfaceMechanicalBc::InwardPressure {
                pressure_pa: PRESSURE_PA,
            },
        );
    let sol_pressure = pressure_only_builder.solve(&mp_cfg, &fem_cfg).unwrap();
    // Isothermal T == T_REF everywhere has zero true heat flow (only FP round-off in W).
    assert!(
        sol_pressure.thermal_energy.residual_w.abs() < 1e-9,
        "isothermal residual_w {:e}",
        sol_pressure.thermal_energy.residual_w
    );
    assert_mechanical_equilibrium(&sol_pressure, expected_force);
    assert!(
        sol_pressure
            .temperatures_k
            .iter()
            .all(|&t| (t - T_REF).abs() < 1e-12)
    );

    assert_superposition(&sol_combined, &sol_thermal, &sol_pressure);
    eprintln!(
        "box fixed-T + pressure: energy_rel={:e}, force_rel={:e}, moment_rel={:e}, Rz={:.6} N",
        sol_combined.thermal_energy.relative_residual,
        sol_combined.elastic.relative_force_residual,
        sol_combined.elastic.relative_moment_residual,
        sol_combined.elastic.reaction_force.z
    );
}

#[test]
fn box_robin_convection_with_inward_pressure_matches_1d_analytic() {
    let (mp_cfg, fem_cfg) = configs();
    let imported = import_box(TopWinding::HalfReversed);

    let t0 = 360.0;
    let h = 25.0;
    let t_inf = 290.0;

    // 1D steady conduction along X with FixedTemperature at x=0 and Robin convection at x=LX.
    let r_total = LX / K_STEEL + 1.0 / h;
    let q_exact = (t0 - t_inf) / r_total;
    let t_exact = |x: f64| t0 - (q_exact / K_STEEL) * x;

    let mut builder =
        GmshThermoElasticBuilder::new(imported.clone(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
    builder
        .add_thermal_bc(
            TAG_X_MIN,
            MshSurfaceThermalBc::FixedTemperature { temperature_k: t0 },
        )
        .add_thermal_bc(
            TAG_X_MAX,
            MshSurfaceThermalBc::Convection {
                h_w_m2_k: h,
                ambient_k: t_inf,
            },
        )
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp)
        .add_mechanical_bc(
            TAG_TOP,
            MshSurfaceMechanicalBc::InwardPressure {
                pressure_pa: PRESSURE_PA,
            },
        );
    let sol = builder.solve(&mp_cfg, &fem_cfg).unwrap();

    let mut worst_t = 0.0_f64;
    for (n, p) in imported.mesh.nodes.iter().enumerate() {
        worst_t = worst_t.max((sol.temperatures_k[n] - t_exact(p.x)).abs());
    }
    assert!(
        worst_t < 1e-10 * (t0 - t_inf),
        "Robin linear profile error {worst_t:e}"
    );
    assert!(
        rel(-sol.thermal_energy.convection_w, q_exact * AREA_X) < 1e-10,
        "convection_w {} vs {}",
        sol.thermal_energy.convection_w,
        -q_exact * AREA_X
    );
    assert!(
        rel(sol.thermal_energy.dirichlet_w, q_exact * AREA_X) < 1e-10,
        "dirichlet_w {} vs {}",
        sol.thermal_energy.dirichlet_w,
        q_exact * AREA_X
    );

    let expected_force = Vec3::new(0.0, 0.0, -PRESSURE_PA * AREA_TOP);
    assert_equilibrium(&sol, expected_force);
    assert!(rel(sol.elastic.reaction_force.z, PRESSURE_PA * AREA_TOP) < 1e-9);

    // Superposition holds for the Robin convection case too.
    let mut thermal_only =
        GmshThermoElasticBuilder::new(imported.clone(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
    thermal_only
        .add_thermal_bc(
            TAG_X_MIN,
            MshSurfaceThermalBc::FixedTemperature { temperature_k: t0 },
        )
        .add_thermal_bc(
            TAG_X_MAX,
            MshSurfaceThermalBc::Convection {
                h_w_m2_k: h,
                ambient_k: t_inf,
            },
        )
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp);
    let sol_thermal = thermal_only.solve(&mp_cfg, &fem_cfg).unwrap();

    let mut pressure_only =
        GmshThermoElasticBuilder::new(imported, STEEL_THERMAL, STEEL_ELASTIC, T_REF);
    pressure_only
        .add_thermal_bc(
            TAG_X_MIN,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: T_REF,
            },
        )
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp)
        .add_mechanical_bc(
            TAG_TOP,
            MshSurfaceMechanicalBc::InwardPressure {
                pressure_pa: PRESSURE_PA,
            },
        );
    let sol_pressure = pressure_only.solve(&mp_cfg, &fem_cfg).unwrap();

    assert_superposition(&sol, &sol_thermal, &sol_pressure);
    eprintln!(
        "box Robin + pressure: energy_rel={:e}, force_rel={:e}, moment_rel={:e}, Rz={:.6} N",
        sol.thermal_energy.relative_residual,
        sol.elastic.relative_force_residual,
        sol.elastic.relative_moment_residual,
        sol.elastic.reaction_force.z
    );
}

#[test]
fn box_inward_pressure_is_invariant_to_reversing_half_top_triangles() {
    let (mp_cfg, fem_cfg) = configs();
    let baseline = import_box(TopWinding::Outward);
    let half_reversed = import_box(TopWinding::HalfReversed);
    let all_reversed = import_box(TopWinding::AllReversed);

    assert_eq!(half_reversed.mesh, baseline.mesh);
    assert_eq!(all_reversed.mesh, baseline.mesh);

    // Verify that exactly half (8 of 16) top triangles are reversed in `half_reversed`.
    let base_top = &baseline.surface(TAG_TOP).unwrap().triangles;
    let half_top = &half_reversed.surface(TAG_TOP).unwrap().triangles;
    let mut flipped_count = 0usize;
    for (&b, &h) in base_top.iter().zip(half_top) {
        let [bp0, bp1, bp2] = b.map(|n| baseline.mesh.nodes[n]);
        let bz = (bp1 - bp0).cross(bp2 - bp0).z;
        assert!(bz > 0.0, "baseline top triangle should point +Z");
        let [hp0, hp1, hp2] = h.map(|n| half_reversed.mesh.nodes[n]);
        let hz = (hp1 - hp0).cross(hp2 - hp0).z;
        if h == [b[2], b[1], b[0]] {
            assert!(hz < 0.0, "reversed triangle should point -Z");
            flipped_count += 1;
        } else {
            assert_eq!(h, b);
            assert!(hz > 0.0);
        }
    }
    assert_eq!(flipped_count, base_top.len() / 2);

    let solve_for = |imp: MshBoundaryImport| -> ThermoElasticSolution {
        let mut b = GmshThermoElasticBuilder::new(imp, STEEL_THERMAL, STEEL_ELASTIC, T_REF);
        b.add_thermal_bc(
            TAG_BOTTOM,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: 300.0,
            },
        )
        .add_thermal_bc(
            TAG_TOP,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: 380.0,
            },
        )
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp)
        .add_mechanical_bc(
            TAG_TOP,
            MshSurfaceMechanicalBc::InwardPressure {
                pressure_pa: PRESSURE_PA,
            },
        );
        b.solve(&mp_cfg, &fem_cfg).unwrap()
    };

    let ref_sol = solve_for(baseline);
    let u_scale = max_abs(&ref_sol.elastic.displacements);
    let s_scale = ref_sol
        .elastic
        .element_stress_pa
        .iter()
        .flatten()
        .fold(0.0_f64, |m, &s| m.max(s.abs()));
    let t_scale = max_abs(&ref_sol.temperatures_k);
    assert!(u_scale > 0.0 && s_scale > 0.0);

    for (label, variant) in [
        ("half-reversed", half_reversed),
        ("all-reversed", all_reversed),
    ] {
        let sol = solve_for(variant);
        let dt = max_abs_diff(&sol.temperatures_k, &ref_sol.temperatures_k);
        assert!(dt < 1e-12 * t_scale, "{label}: temp diff {dt:e}");
        let du = max_abs_diff(&sol.elastic.displacements, &ref_sol.elastic.displacements);
        assert!(du < 1e-12 * u_scale, "{label}: displacement diff {du:e}");
        for (s, r) in sol
            .elastic
            .element_stress_pa
            .iter()
            .zip(&ref_sol.elastic.element_stress_pa)
        {
            let ds = max_abs_diff(s, r);
            assert!(ds < 1e-12 * s_scale, "{label}: stress diff {ds:e}");
        }
        assert!(
            (sol.elastic.reaction_force - ref_sol.elastic.reaction_force).length()
                < 1e-12 * PRESSURE_PA * AREA_TOP,
            "{label}: reaction diff"
        );
        assert_equilibrium(&sol, Vec3::new(0.0, 0.0, -PRESSURE_PA * AREA_TOP));
    }
}

#[test]
fn box_heat_flux_and_uniform_traction_match_analytical_balance() {
    let (mp_cfg, fem_cfg) = configs();
    let imported = import_box(TopWinding::HalfReversed);

    let t0 = 310.0;
    let q_in = 1800.0;
    let traction = Vec3::new(1.2e5, -0.8e5, -2.0e5);

    let mut builder =
        GmshThermoElasticBuilder::new(imported.clone(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
    builder
        .add_thermal_bc(
            TAG_X_MIN,
            MshSurfaceThermalBc::FixedTemperature { temperature_k: t0 },
        )
        .add_thermal_bc(TAG_X_MAX, MshSurfaceThermalBc::HeatFlux { q_in_w_m2: q_in })
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp)
        .add_mechanical_bc(
            TAG_TOP,
            MshSurfaceMechanicalBc::UniformTraction {
                traction_pa: traction,
            },
        );
    let sol = builder.solve(&mp_cfg, &fem_cfg).unwrap();

    // Analytical 1D profile: T(x) = T0 + (q_in / k) * x.
    let mut worst_t = 0.0_f64;
    for (n, p) in imported.mesh.nodes.iter().enumerate() {
        let expected_t = t0 + (q_in / K_STEEL) * p.x;
        worst_t = worst_t.max((sol.temperatures_k[n] - expected_t).abs());
    }
    let dt_span = (q_in / K_STEEL) * LX;
    assert!(
        worst_t < 1e-10 * dt_span,
        "heat flux linear profile error {worst_t:e}"
    );
    assert!(
        rel(sol.thermal_energy.prescribed_flux_w, q_in * AREA_X) < 1e-12,
        "prescribed_flux_w {} vs {}",
        sol.thermal_energy.prescribed_flux_w,
        q_in * AREA_X
    );
    assert!(
        rel(sol.thermal_energy.dirichlet_w, -q_in * AREA_X) < 1e-10,
        "dirichlet_w {} vs {}",
        sol.thermal_energy.dirichlet_w,
        -q_in * AREA_X
    );

    let expected_force = traction * AREA_TOP;
    assert_equilibrium(&sol, expected_force);

    // Superposition against thermal-only + uniform-traction-only.
    let mut thermal_only =
        GmshThermoElasticBuilder::new(imported.clone(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
    thermal_only
        .add_thermal_bc(
            TAG_X_MIN,
            MshSurfaceThermalBc::FixedTemperature { temperature_k: t0 },
        )
        .add_thermal_bc(TAG_X_MAX, MshSurfaceThermalBc::HeatFlux { q_in_w_m2: q_in })
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp);
    let sol_thermal = thermal_only.solve(&mp_cfg, &fem_cfg).unwrap();

    let mut traction_only =
        GmshThermoElasticBuilder::new(imported, STEEL_THERMAL, STEEL_ELASTIC, T_REF);
    traction_only
        .add_thermal_bc(
            TAG_X_MIN,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: T_REF,
            },
        )
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp)
        .add_mechanical_bc(
            TAG_TOP,
            MshSurfaceMechanicalBc::UniformTraction {
                traction_pa: traction,
            },
        );
    let sol_traction = traction_only.solve(&mp_cfg, &fem_cfg).unwrap();

    assert_superposition(&sol, &sol_thermal, &sol_traction);
}

#[test]
fn l_bracket_fixture_volumetric_heat_source_clamped_thermo_elastic() {
    let (mp_cfg, fem_cfg) = configs();
    let imported =
        read_msh_file_with_boundary(&l_bracket_path(), MshImportOptions::default()).unwrap();

    // Verify exact l_bracket.msh clamp surface group (entity tag 1).
    let clamp = imported.surface(1).expect("entity tag 1 on l_bracket.msh");
    assert_eq!(clamp.entity_tag, 1);
    assert_eq!(clamp.triangles.len(), 36);
    assert_eq!(clamp.nodes.len(), 28);
    let clamp_area: f64 = clamp
        .triangles
        .iter()
        .map(|&t| tri_area(&imported.mesh, t))
        .sum();
    assert!(
        rel(clamp_area, 0.0032) < 1e-12,
        "clamp area {clamp_area} vs 0.0032 m^2"
    );

    let t_clamp = 300.0;
    let q_vol = 1.0e6; // W/m^3

    let mut builder = GmshThermoElasticBuilder::new(
        imported.clone(),
        ThermalMaterial::conductive(50.0),
        STEEL_ELASTIC,
        t_clamp,
    );
    builder
        .add_thermal_bc(
            1,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: t_clamp,
            },
        )
        .add_mechanical_bc(1, MshSurfaceMechanicalBc::Clamp)
        .add_uniform_volumetric_source(q_vol);

    let sol = builder.solve(&mp_cfg, &fem_cfg).unwrap();

    // Thermal energy conservation and physically hot interior/tip.
    assert!(
        sol.thermal_energy.relative_residual < 1e-10,
        "l_bracket energy residual {:e}: {:?}",
        sol.thermal_energy.relative_residual,
        sol.thermal_energy
    );
    let expected_source_w = q_vol * imported.mesh.volume();
    assert!(
        rel(sol.thermal_energy.source_w, expected_source_w) < 1e-12,
        "source_w {} vs {}",
        sol.thermal_energy.source_w,
        expected_source_w
    );
    assert!(
        rel(-sol.thermal_energy.dirichlet_w, expected_source_w) < 1e-10,
        "dirichlet_w {} vs {}",
        sol.thermal_energy.dirichlet_w,
        -expected_source_w
    );
    let t_max = sol
        .temperatures_k
        .iter()
        .fold(f64::NEG_INFINITY, |m, &t| m.max(t));
    assert!(
        t_max > t_clamp + 10.0,
        "expected heated bracket interior, got t_max={t_max}"
    );
    for &n in &clamp.nodes {
        assert!(
            (sol.temperatures_k[n] - t_clamp).abs() < 1e-12,
            "clamped node {n} temp {}",
            sol.temperatures_k[n]
        );
    }

    // Zero displacement on all 28 clamped nodes, non-zero free expansion elsewhere.
    for &n in &clamp.nodes {
        assert_eq!(
            sol.elastic.displacement(n),
            Vec3::ZERO,
            "clamped node {n} moved: {:?}",
            sol.elastic.displacement(n)
        );
    }
    let max_u = max_abs(&sol.elastic.displacements);
    assert!(max_u > 0.0, "expected non-zero thermal expansion");

    // Mechanical force and moment equilibrium residuals < 1e-9.
    assert_equilibrium(&sol, Vec3::ZERO);

    // Positive Von Mises stress throughout the restrained thermal expansion field.
    assert_eq!(
        sol.elastic.element_von_mises_pa.len(),
        imported.mesh.tets.len()
    );
    assert!(
        sol.elastic
            .element_von_mises_pa
            .iter()
            .all(|&s| s.is_finite() && s >= 0.0)
    );
    let max_vm = sol
        .elastic
        .element_von_mises_pa
        .iter()
        .fold(0.0_f64, |m, &s| m.max(s));
    let sig_scale = STEEL_ELASTIC.youngs_pa * STEEL_ELASTIC.alpha_per_k * (t_max - t_clamp);
    assert!(
        max_vm > 1e-3 * sig_scale,
        "expected significant positive Von Mises stress, got {max_vm:e} vs scale {sig_scale:e}"
    );
    eprintln!(
        "l_bracket: tris={}, nodes={}, area={:.6} m^2, T_max={:.3} K, max_vm={:.3e} Pa, energy_rel={:e}, force_rel={:e}, moment_rel={:e}",
        clamp.triangles.len(),
        clamp.nodes.len(),
        clamp_area,
        t_max,
        max_vm,
        sol.thermal_energy.relative_residual,
        sol.elastic.relative_force_residual,
        sol.elastic.relative_moment_residual
    );

    // Equivalent per-element volumetric source API reproduces the exact same solution.
    let mut per_elem = GmshThermoElasticBuilder::new(
        imported.clone(),
        ThermalMaterial::conductive(50.0),
        STEEL_ELASTIC,
        t_clamp,
    );
    per_elem
        .add_thermal_bc(
            1,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: t_clamp,
            },
        )
        .add_mechanical_bc(1, MshSurfaceMechanicalBc::Clamp);
    for e in 0..imported.mesh.tets.len() {
        per_elem.add_volumetric_source(e, q_vol);
    }
    let sol_per_elem = per_elem.solve(&mp_cfg, &fem_cfg).unwrap();
    assert!(max_abs_diff(&sol_per_elem.temperatures_k, &sol.temperatures_k) < 1e-12 * t_max);
    assert!(
        max_abs_diff(
            &sol_per_elem.elastic.displacements,
            &sol.elastic.displacements
        ) < 1e-12 * max_u
    );
}

#[test]
fn rejects_unknown_empty_duplicate_conflicting_and_non_finite_inputs() {
    let (mp_cfg, fem_cfg) = configs();
    let imported = import_box(TopWinding::HalfReversed);

    // Helper for a valid baseline builder we can perturb one defect at a time.
    let valid_builder = || {
        let mut b =
            GmshThermoElasticBuilder::new(imported.clone(), STEEL_THERMAL, STEEL_ELASTIC, T_REF);
        b.add_thermal_bc(
            TAG_BOTTOM,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: 300.0,
            },
        )
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp);
        b
    };
    assert!(valid_builder().validate().is_ok());

    // 1. Unknown surface tags (thermal and mechanical).
    let mut unknown_th = valid_builder();
    unknown_th.add_thermal_bc(999, MshSurfaceThermalBc::HeatFlux { q_in_w_m2: 100.0 });
    assert_eq!(
        unknown_th.validate(),
        Err(MshStudyError::UnknownSurfaceTag(999))
    );
    assert_eq!(
        unknown_th.solve(&mp_cfg, &fem_cfg),
        Err(MshStudyError::UnknownSurfaceTag(999))
    );

    let mut unknown_me = valid_builder();
    unknown_me.add_mechanical_bc(
        888,
        MshSurfaceMechanicalBc::InwardPressure {
            pressure_pa: PRESSURE_PA,
        },
    );
    assert_eq!(
        unknown_me.validate(),
        Err(MshStudyError::UnknownSurfaceTag(888))
    );

    // 2. Empty surface group.
    let mut empty_imp = imported.clone();
    empty_imp.surfaces.push(MshSurfaceGroup {
        entity_tag: 77,
        triangles: Vec::new(),
        nodes: Vec::new(),
    });
    let mut empty_builder =
        GmshThermoElasticBuilder::new(empty_imp, STEEL_THERMAL, STEEL_ELASTIC, T_REF);
    empty_builder
        .add_thermal_bc(
            TAG_BOTTOM,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: 300.0,
            },
        )
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp);
    assert_eq!(
        empty_builder.validate(),
        Err(MshStudyError::EmptySurfaceGroup(77))
    );

    // 3. Conflicting fixed temperatures on adjacent tags sharing edge nodes.
    let mut conflict_fixed = valid_builder();
    conflict_fixed.add_thermal_bc(
        TAG_X_MIN,
        MshSurfaceThermalBc::FixedTemperature {
            temperature_k: 350.0,
        },
    );
    assert!(matches!(
        conflict_fixed.validate(),
        Err(MshStudyError::ConflictingFixedTemperature { .. })
    ));
    assert!(matches!(
        conflict_fixed.solve(&mp_cfg, &fem_cfg),
        Err(MshStudyError::ConflictingFixedTemperature { .. })
    ));

    // Matching fixed temperatures on adjacent tags deduplicate cleanly and solve.
    let mut matching_fixed = valid_builder();
    matching_fixed.add_thermal_bc(
        TAG_X_MIN,
        MshSurfaceThermalBc::FixedTemperature {
            temperature_k: 300.0,
        },
    );
    let sol_match = matching_fixed.solve(&mp_cfg, &fem_cfg).unwrap();
    assert!(
        sol_match
            .temperatures_k
            .iter()
            .all(|&t| (t - 300.0).abs() < 1e-12)
    );

    // 4. Duplicate pressure tags and duplicate/conflicting mechanical BCs on the same tag.
    let mut dup_pressure = valid_builder();
    dup_pressure
        .add_mechanical_bc(
            TAG_TOP,
            MshSurfaceMechanicalBc::InwardPressure {
                pressure_pa: PRESSURE_PA,
            },
        )
        .add_mechanical_bc(
            TAG_TOP,
            MshSurfaceMechanicalBc::InwardPressure {
                pressure_pa: PRESSURE_PA,
            },
        );
    assert_eq!(
        dup_pressure.validate(),
        Err(MshStudyError::DuplicateMechanicalBc { tag: TAG_TOP })
    );

    let mut conflict_mech_clamp_pressure = valid_builder();
    conflict_mech_clamp_pressure.add_mechanical_bc(
        TAG_BOTTOM,
        MshSurfaceMechanicalBc::InwardPressure {
            pressure_pa: PRESSURE_PA,
        },
    );
    assert_eq!(
        conflict_mech_clamp_pressure.validate(),
        Err(MshStudyError::DuplicateMechanicalBc { tag: TAG_BOTTOM })
    );

    let mut conflict_mech_pressure_traction = valid_builder();
    conflict_mech_pressure_traction
        .add_mechanical_bc(
            TAG_TOP,
            MshSurfaceMechanicalBc::InwardPressure {
                pressure_pa: PRESSURE_PA,
            },
        )
        .add_mechanical_bc(
            TAG_TOP,
            MshSurfaceMechanicalBc::UniformTraction {
                traction_pa: Vec3::new(0.0, 0.0, -PRESSURE_PA),
            },
        );
    assert_eq!(
        conflict_mech_pressure_traction.validate(),
        Err(MshStudyError::DuplicateMechanicalBc { tag: TAG_TOP })
    );

    // 5. Duplicate/conflicting thermal BCs on the same tag.
    let mut dup_fixed = valid_builder();
    dup_fixed.add_thermal_bc(
        TAG_BOTTOM,
        MshSurfaceThermalBc::FixedTemperature {
            temperature_k: 320.0,
        },
    );
    assert_eq!(
        dup_fixed.validate(),
        Err(MshStudyError::DuplicateThermalBc { tag: TAG_BOTTOM })
    );

    let mut conflict_fixed_conv = valid_builder();
    conflict_fixed_conv.add_thermal_bc(
        TAG_BOTTOM,
        MshSurfaceThermalBc::Convection {
            h_w_m2_k: 20.0,
            ambient_k: 290.0,
        },
    );
    assert_eq!(
        conflict_fixed_conv.validate(),
        Err(MshStudyError::DuplicateThermalBc { tag: TAG_BOTTOM })
    );

    let mut conflict_conv_flux = valid_builder();
    conflict_conv_flux
        .add_thermal_bc(
            TAG_TOP,
            MshSurfaceThermalBc::Convection {
                h_w_m2_k: 20.0,
                ambient_k: 290.0,
            },
        )
        .add_thermal_bc(TAG_TOP, MshSurfaceThermalBc::HeatFlux { q_in_w_m2: 500.0 });
    assert_eq!(
        conflict_conv_flux.validate(),
        Err(MshStudyError::DuplicateThermalBc { tag: TAG_TOP })
    );

    // 6. Non-finite parameters across reference_k, materials, thermal BCs,
    // mechanical BCs, and volumetric sources.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut b =
            GmshThermoElasticBuilder::new(imported.clone(), STEEL_THERMAL, STEEL_ELASTIC, bad);
        b.add_thermal_bc(
            TAG_BOTTOM,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: 300.0,
            },
        )
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp);
        assert!(matches!(
            b.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));

        let mut b_k = GmshThermoElasticBuilder::new(
            imported.clone(),
            ThermalMaterial::conductive(bad),
            STEEL_ELASTIC,
            T_REF,
        );
        b_k.add_thermal_bc(
            TAG_BOTTOM,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: 300.0,
            },
        )
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp);
        assert!(matches!(
            b_k.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));

        let mut b_e = GmshThermoElasticBuilder::new(
            imported.clone(),
            STEEL_THERMAL,
            ElasticMaterial {
                youngs_pa: bad,
                ..STEEL_ELASTIC
            },
            T_REF,
        );
        b_e.add_thermal_bc(
            TAG_BOTTOM,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: 300.0,
            },
        )
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp);
        assert!(matches!(
            b_e.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));

        let mut b_alpha = GmshThermoElasticBuilder::new(
            imported.clone(),
            STEEL_THERMAL,
            ElasticMaterial {
                alpha_per_k: bad,
                ..STEEL_ELASTIC
            },
            T_REF,
        );
        b_alpha
            .add_thermal_bc(
                TAG_BOTTOM,
                MshSurfaceThermalBc::FixedTemperature {
                    temperature_k: 300.0,
                },
            )
            .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp);
        assert!(matches!(
            b_alpha.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));

        let mut b_t = valid_builder();
        b_t.add_thermal_bc(
            TAG_TOP,
            MshSurfaceThermalBc::FixedTemperature { temperature_k: bad },
        );
        assert!(matches!(
            b_t.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));

        let mut b_h = valid_builder();
        b_h.add_thermal_bc(
            TAG_TOP,
            MshSurfaceThermalBc::Convection {
                h_w_m2_k: bad,
                ambient_k: 300.0,
            },
        );
        assert!(matches!(
            b_h.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));

        let mut b_amb = valid_builder();
        b_amb.add_thermal_bc(
            TAG_TOP,
            MshSurfaceThermalBc::Convection {
                h_w_m2_k: 20.0,
                ambient_k: bad,
            },
        );
        assert!(matches!(
            b_amb.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));

        let mut b_q = valid_builder();
        b_q.add_thermal_bc(TAG_TOP, MshSurfaceThermalBc::HeatFlux { q_in_w_m2: bad });
        assert!(matches!(
            b_q.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));

        let mut b_p = valid_builder();
        b_p.add_mechanical_bc(
            TAG_TOP,
            MshSurfaceMechanicalBc::InwardPressure { pressure_pa: bad },
        );
        assert!(matches!(
            b_p.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));

        let mut b_tr = valid_builder();
        b_tr.add_mechanical_bc(
            TAG_TOP,
            MshSurfaceMechanicalBc::UniformTraction {
                traction_pa: Vec3::new(0.0, bad, 0.0),
            },
        );
        assert!(matches!(
            b_tr.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));

        let mut b_src = valid_builder();
        b_src.add_uniform_volumetric_source(bad);
        assert!(matches!(
            b_src.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));

        let mut b_esrc = valid_builder();
        b_esrc.add_volumetric_source(0, bad);
        assert!(matches!(
            b_esrc.validate(),
            Err(MshStudyError::NonFiniteInput(_))
        ));
    }

    // 7. Invalid finite parameters (non-positive Kelvin, negative h, out-of-range element).
    let mut bad_ref =
        GmshThermoElasticBuilder::new(imported.clone(), STEEL_THERMAL, STEEL_ELASTIC, 0.0);
    bad_ref
        .add_thermal_bc(
            TAG_BOTTOM,
            MshSurfaceThermalBc::FixedTemperature {
                temperature_k: 300.0,
            },
        )
        .add_mechanical_bc(TAG_BOTTOM, MshSurfaceMechanicalBc::Clamp);
    assert!(matches!(
        bad_ref.validate(),
        Err(MshStudyError::InvalidParameter(_))
    ));

    let mut bad_h = valid_builder();
    bad_h.add_thermal_bc(
        TAG_TOP,
        MshSurfaceThermalBc::Convection {
            h_w_m2_k: -1.0,
            ambient_k: 300.0,
        },
    );
    assert!(matches!(
        bad_h.validate(),
        Err(MshStudyError::InvalidParameter(_))
    ));

    let mut bad_elem = valid_builder();
    bad_elem.add_volumetric_source(imported.mesh.tets.len(), 1e5);
    assert!(matches!(
        bad_elem.validate(),
        Err(MshStudyError::InvalidParameter(_))
    ));
}
