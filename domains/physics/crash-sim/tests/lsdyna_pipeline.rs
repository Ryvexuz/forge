//! Integration tests for the LS-DYNA `.k` keyword importer, path-containment guard,
//! unit/axis normalization, mesh quality metrics, and multi-resolution extraction.

use crash_sim::lsdyna::{
    load_k_deck, parse_k_str, AxisConvention, FidelityLevel, LsDynaError, LsMaterial, UnitSystem,
};
use std::fs;
use std::path::PathBuf;

fn temp_test_dir(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!("crash_sim_lsdyna_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn synthetic_multipart_vehicle_deck_mm_ms_kg_and_include() {
    let dir = temp_test_dir("multipart");
    let sub = dir.join("parts");
    fs::create_dir_all(&sub).unwrap();

    // Included material & curve library in mm-ms-kg units (210 GPa = 210.0, 365 MPa = 0.365, rho = 7.85e-6)
    let mat_k = "\
*KEYWORD
*DEFINE_CURVE
100, 0, 1.0, 1.0, 0.0, 0.0
0.0, 0.365
0.05, 0.480
0.15, 0.620
0.30, 0.650
*MAT_PIECEWISE_LINEAR_PLASTICITY
1, 7.85e-6, 210.0, 0.30, 0.365, 1.5, 0.25, 0.0
6.844, 3.91, 100, 0.0, 0.0
*MAT_ELASTIC
2, 7.85e-6, 210.0, 0.30
*SECTION_SHELL
1, 2, 0.833333, 5, 0.0, 0.0, 0, 1
1.5, 1.5, 1.5, 1.5, 0.0
*SECTION_SHELL
2, 2, 0.833333, 5, 0.0, 0.0, 0, 1
1.8, , , , -0.5
*END
";
    fs::write(sub.join("materials.k"), mat_k).unwrap();

    // Main vehicle front-end subassembly: crash box (part 1, 4-node quads), firewall (part 2, 3-node tris + beam + solid),
    // spotweld between them, lumped engine mass, initial velocity (-15.6 mm/ms along +X_dyna rearward -> +15.6 m/s +X_sim forward).
    let main_k = "\
*KEYWORD
*TITLE
Synthetic Front Rail + Firewall Subassembly
*INCLUDE
parts/materials.k
*PART
Front Crash Box DP590
1, 1, 1
*PART
Firewall Elastic Bulkhead
2, 2, 2
*NODE
$ NID, X, Y, Z, TC, RC (automotive: +X rear, +Y right, +Z up)
1,   0.0,   -300.0, 400.0, 0, 0
2, -200.0,  -300.0, 400.0, 0, 0
3, -200.0,  -240.0, 400.0, 0, 0
4,   0.0,   -240.0, 400.0, 0, 0
5, -400.0,  -300.0, 400.0, 0, 0
6, -400.0,  -240.0, 400.0, 0, 0
7, -400.0,  -300.0, 450.0, 0, 0
8, -400.0,  -240.0, 450.0, 0, 0
9, -200.0,  -300.0, 450.0, 0, 0
10, -200.0, -240.0, 450.0, 0, 0
11, 0.0,    -300.0, 450.0, 0, 0
12, 0.0,    -240.0, 450.0, 0, 0
13, -405.0, -310.0, 390.0, 0, 0
14, -405.0, -230.0, 390.0, 0, 0
15, -405.0, -230.0, 460.0, 0, 0
16, -405.0, -310.0, 460.0, 0, 0
17, -450.0, -270.0, 425.0, 0, 0
18, -300.0,    0.0, 425.0, 0, 0
*ELEMENT_SHELL
1, 1, 1, 2, 3, 4
2, 1, 2, 5, 6, 3
3, 1, 4, 3, 10, 12
4, 1, 3, 6, 8, 10
5, 2, 13, 14, 15, 0
6, 2, 13, 15, 16, 16
*ELEMENT_BEAM
101, 2, 5, 13, 17
*ELEMENT_SOLID
201, 2, 1, 2, 3, 4, 11, 9, 10, 12
*CONSTRAINED_SPOTWELD_ID
5001, Weld_Box_To_Firewall
5, 13, 12.0, 8.5, 2.0, 2.0, 1.0, 0.2
*ELEMENT_MASS
9001, 18, 172.0
*INITIAL_VELOCITY
0, -15.6, 0.0, 0.0, 0.0, 0.0, 0.0
*END
";
    let main_path = dir.join("vehicle.k");
    fs::write(&main_path, main_k).unwrap();

    let deck = load_k_deck(&main_path).expect("load_k_deck");
    assert_eq!(deck.title, "Synthetic Front Rail + Firewall Subassembly");
    assert_eq!(deck.source_files, vec!["vehicle.k", "parts/materials.k"]);
    assert_eq!(deck.sha256_hex.len(), 64);
    assert_eq!(deck.nodes.len(), 18);
    assert_eq!(deck.shells.len(), 6);
    assert_eq!(deck.beams.len(), 1);
    assert_eq!(deck.solids.len(), 1);
    assert_eq!(deck.parts.len(), 2);
    assert_eq!(deck.spotwelds.len(), 1);
    assert_eq!(deck.mass_elements.len(), 1);

    let si = deck
        .normalize_to_si(UnitSystem::MmMsKg, AxisConvention::LsDynaAutomotiveRearXUpZ)
        .expect("normalize_to_si");

    assert_eq!(si.quality.shell_count, 6);
    assert_eq!(si.quality.quad_count, 4);
    assert_eq!(si.quality.tri_count, 2);
    assert!(si.quality.degenerate_elements.is_empty());
    assert!(si.quality.min_jacobian > 0.5, "min_jac={}", si.quality.min_jacobian);
    assert!(si.quality.critical_cfl_dt_s > 1.0e-6 && si.quality.critical_cfl_dt_s < 1.0e-4);

    // Axis conversion: (-15.6 mm/ms, 0, 0) in rear+X -> (+15.6 m/s, 0, 0) forward+X
    assert!((si.initial_velocities[0].v[0] - 15.6).abs() < 1e-12);

    // Part 1 material checks (GPa -> Pa, kg/mm^3 -> kg/m^3, 1/ms -> 1/s)
    let p1 = &si.part_properties[0];
    assert!((p1.thickness_m - 0.0015).abs() < 1e-9);
    assert_eq!(p1.nip, 5);
    assert!((p1.youngs_modulus_pa - 210.0e9).abs() < 1.0);
    assert!((p1.density_kg_m3 - 7850.0).abs() < 1e-6);
    assert!((p1.yield_stress_pa - 365.0e6).abs() < 1.0);
    assert!((p1.cowper_symonds_c - 6844.0).abs() < 1e-6);
    assert_eq!(p1.hardening_curve_pa.len(), 4);
    assert!((p1.hardening_curve_pa[2][1] - 620.0e6).abs() < 1.0);

    // Part 2 NLOC and default thicknesses T2..T4 = T1
    let p2 = &si.part_properties[1];
    assert!((p2.thickness_m - 0.0018).abs() < 1e-9);
    assert!((p2.nloc - (-0.5)).abs() < 1e-9);

    // Spotweld force conversion (kN -> N) and resolved part IDs
    assert_eq!(si.weld_connections.len(), 1);
    assert!((si.weld_connections[0].sn_n - 12_000.0).abs() < 1e-6);
    assert!((si.weld_connections[0].ss_n - 8_500.0).abs() < 1e-6);
    assert_eq!(si.weld_connections[0].part1, Some(1));
    assert_eq!(si.weld_connections[0].part2, Some(2));

    // Lumped mass
    assert!((si.provenance.total_lumped_mass_kg - 172.0).abs() < 1e-9);
    assert!(si.provenance.total_structural_mass_kg > 0.0);

    // Fidelity extraction preserves spotwelds and materials while reducing/keeping valid mesh
    let med = si.extract_fidelity(FidelityLevel::Medium).expect("medium");
    assert_eq!(med.spotwelds.len(), 1);
    assert!((med.provenance.total_lumped_mass_kg - 172.0).abs() < 1e-9);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mm_sec_tonne_unit_conversion_matches_si() {
    let k = "\
*KEYWORD
*PART
Rail
1, 1, 1
*SECTION_SHELL
1, 2, 0.833, 5
2.0, 2.0, 2.0, 2.0
*MAT_PIECEWISE_LINEAR_PLASTICITY
1, 7.85e-9, 210000.0, 0.30, 365.0, 1500.0, 0.22
6844.0, 3.91, 0, 0.0, 0.0
*NODE
1, 0.0, 0.0, 0.0
2, 100.0, 0.0, 0.0
3, 100.0, 100.0, 0.0
4, 0.0, 100.0, 0.0
*ELEMENT_SHELL
1, 1, 1, 2, 3, 4
*CONSTRAINED_SPOTWELD
1, 2, 10000.0, 8000.0, 2.0, 2.0, 1.0, 0.2
*ELEMENT_MASS
1, 1, 0.250
*INITIAL_VELOCITY
0, 15600.0, 0.0, 0.0
*END
";
    let deck = parse_k_str(k).expect("parse mm-s-tonne");
    let si = deck
        .normalize_to_si(UnitSystem::MmSecTonne, AxisConvention::CrashSimForwardXUpY)
        .expect("normalize");
    assert!((si.part_properties[0].thickness_m - 0.002).abs() < 1e-9);
    assert!((si.part_properties[0].youngs_modulus_pa - 210.0e9).abs() < 1.0);
    assert!((si.part_properties[0].density_kg_m3 - 7850.0).abs() < 1e-6);
    assert!((si.part_properties[0].yield_stress_pa - 365.0e6).abs() < 1.0);
    assert!((si.part_properties[0].cowper_symonds_c - 6844.0).abs() < 1e-6);
    assert!((si.weld_connections[0].sn_n - 10_000.0).abs() < 1e-6);
    assert!((si.provenance.total_lumped_mass_kg - 250.0).abs() < 1e-6);
    assert!((si.initial_velocities[0].v[0] - 15.6).abs() < 1e-9);
    assert!((si.part_properties[0].area_m2 - 0.01).abs() < 1e-9);
}

#[test]
fn include_path_containment_rejects_traversal_and_absolute_paths() {
    let dir = temp_test_dir("traversal");
    let sub = dir.join("sub");
    fs::create_dir_all(&sub).unwrap();
    fs::write(dir.join("outside_marker.k"), "*KEYWORD\n*END\n").unwrap();

    for bad_inc in [
        "../outside.k",
        "sub/../../outside.k",
        "/etc/passwd",
        "\\Windows\\System32\\drivers\\etc\\hosts",
        "C:\\temp\\bad.k",
    ] {
        let deck_text = format!("*KEYWORD\n*INCLUDE\n{bad_inc}\n*END\n");
        let p = sub.join("main.k");
        fs::write(&p, &deck_text).unwrap();
        let err = load_k_deck(&p).expect_err(&format!("must reject {bad_inc}"));
        assert!(
            matches!(err, LsDynaError::IncludeTraversal { .. }),
            "expected IncludeTraversal for {bad_inc}, got {err:?}"
        );
    }

    // Also test cycle rejection
    fs::write(dir.join("a.k"), "*KEYWORD\n*INCLUDE\nb.k\n*END\n").unwrap();
    fs::write(dir.join("b.k"), "*KEYWORD\n*INCLUDE\na.k\n*END\n").unwrap();
    let err = load_k_deck(dir.join("a.k")).expect_err("must reject cyclic include");
    assert!(matches!(err, LsDynaError::IncludeCycle { .. }));

    // Mesh quality catches degenerate zero-area / inverted shell
    let bad_mesh = "\
*KEYWORD
*PART
P
1, 1, 1
*SECTION_SHELL
1, 2, 0.833, 5
1.5, 1.5, 1.5, 1.5
*MAT_ELASTIC
1, 7850.0, 2.1e11, 0.3
*NODE
1, 0.0, 0.0, 0.0
2, 0.1, 0.0, 0.0
3, 0.05, 0.0, 0.0
4, 0.0, 0.1, 0.0
*ELEMENT_SHELL
10, 1, 1, 2, 3, 4
11, 1, 1, 2, 2, 4
*END
";
    let d = parse_k_str(bad_mesh).unwrap();
    let si = d
        .normalize_to_si(UnitSystem::SiMetersKgSec, AxisConvention::CrashSimForwardXUpY)
        .unwrap();
    assert!(!si.quality.degenerate_elements.is_empty());
    assert!(matches!(
        si.materials[0],
        LsMaterial::Elastic { .. }
    ));

    let _ = fs::remove_dir_all(&dir);
}
