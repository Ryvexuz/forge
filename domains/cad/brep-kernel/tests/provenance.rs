use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use brep_kernel::config::BrepConfig;
use brep_kernel::error::CadError;
use brep_kernel::fixtures::{
    compare_against_reference_interval, fnv1a_64, parse_expected_tsv, parse_provenance_txt,
    read_fixture_utf8, verify_fixture_inventory,
};
use brep_kernel::nurbs::NurbsSurface;
use brep_kernel::step::{import_step_nurbs_surface, import_step_solid};

#[test]
fn fixture_inventory_and_reference_intervals() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = BrepConfig::load_from_crate_dir(&crate_dir).expect("load brep-kernel broadsword.toml");
    let fixture_dir = config
        .resolve_fixture_dir(&crate_dir)
        .expect("resolve fixture_dir");

    let inventory = verify_fixture_inventory(&fixture_dir, &config)
        .expect("verify_fixture_inventory must pass on committed fixtures");

    let expected_cases = [
        "box-mm",
        "box-m",
        "quarter-cylinder",
        "curved-solid",
        "open-shell",
        "malformed",
    ];
    assert_eq!(
        inventory.provenance.len(),
        expected_cases.len(),
        "provenance entry count mismatch"
    );
    for id in expected_cases {
        let entry = inventory
            .provenance
            .iter()
            .find(|p| p.case_id == id)
            .unwrap_or_else(|| panic!("missing provenance entry `{id}`"));
        assert!(!entry.source.is_empty(), "empty source for {id}");
        assert!(!entry.licence.is_empty(), "empty licence for {id}");
        assert!(!entry.tool_version.is_empty(), "empty tool_version for {id}");
        assert!(entry.bytes > 0, "zero bytes for {id}");
        assert_ne!(entry.fnv1a_64, 0, "zero hash for {id}");
        println!(
            "provenance[{id}]: file={} bytes={} fnv1a_64={:#018x}",
            entry.file, entry.bytes, entry.fnv1a_64
        );
    }

    assert_eq!(inventory.expected.len(), 7);
    for exp in &inventory.expected {
        assert!(
            exp.units == "mm" || exp.units == "m",
            "unexpected unit `{}` for {}",
            exp.units,
            exp.case_id
        );
        match exp.kind.as_str() {
            "solid" | "fillet_solid" | "nurbs_solid" => {
                assert_eq!(exp.solid_count, 1);
                assert!(exp.closed_manifold);
                compare_against_reference_interval(
                    &exp.case_id,
                    "volume_mm3",
                    exp.volume_mm3,
                    exp.volume_mm3,
                    exp.volume_uncertainty_mm3,
                    config.volume_abs_tol_mm3,
                    config.volume_rel_tol,
                )
                .expect("volume reference interval must be strictly within budget");
                compare_against_reference_interval(
                    &exp.case_id,
                    "surface_area_mm2",
                    exp.surface_area_mm2,
                    exp.surface_area_mm2,
                    exp.area_uncertainty_mm2,
                    config.area_abs_tol_mm2,
                    config.area_rel_tol,
                )
                .expect("area reference interval must be strictly within budget");
            }
            "open_surface" => {
                assert_eq!(exp.solid_count, 0);
                assert!(!exp.closed_manifold);
                compare_against_reference_interval(
                    &exp.case_id,
                    "surface_area_mm2",
                    exp.surface_area_mm2,
                    exp.surface_area_mm2,
                    exp.area_uncertainty_mm2,
                    config.area_abs_tol_mm2,
                    config.area_rel_tol,
                )
                .expect("open surface area interval must be within budget");
            }
            "reject_open_shell" | "reject_malformed" => {
                assert_eq!(exp.solid_count, 0);
                assert!(!exp.closed_manifold);
            }
            other => panic!("unexpected fixture kind `{other}`"),
        }
    }

    // Verify each fixture file against its expected row
    for file_case in ["box-mm", "box-m", "curved-solid"] {
        let prov = inventory
            .provenance
            .iter()
            .find(|p| p.case_id == file_case)
            .unwrap();
        let exp = inventory
            .expected
            .iter()
            .find(|e| e.case_id == file_case)
            .unwrap();
        let text = read_fixture_utf8(&fixture_dir, &prov.file, config.max_input_bytes).unwrap();
        let rep = import_step_solid(&text, &config).unwrap();
        assert_eq!(rep.root_count, exp.solid_count);
        assert_eq!(rep.unit_name, exp.units);
        let mp = rep.solid.mass_properties().unwrap();
        compare_against_reference_interval(
            file_case,
            "volume_mm3",
            mp.volume_mm3,
            exp.volume_mm3,
            exp.volume_uncertainty_mm3,
            config.volume_abs_tol_mm3,
            config.volume_rel_tol,
        )
        .unwrap();
        compare_against_reference_interval(
            file_case,
            "surface_area_mm2",
            mp.surface_area_mm2,
            exp.surface_area_mm2,
            exp.area_uncertainty_mm2,
            config.area_abs_tol_mm2,
            config.area_rel_tol,
        )
        .unwrap();
        println!(
            "verified[{file_case}]: vol_mm3={:.9} area_mm2={:.9}",
            mp.volume_mm3, mp.surface_area_mm2
        );
    }

    // Verify quarter-cylinder open surface is recognized as NURBS surface, not a solid
    let qc_text = read_fixture_utf8(&fixture_dir, "quarter-cylinder.step", config.max_input_bytes).unwrap();
    let qc_surf = import_step_nurbs_surface(&qc_text, &config).unwrap();
    let ref_surf = NurbsSurface::quarter_cylinder_patch(10.0, 20.0, &config).unwrap();
    assert_eq!(qc_surf.surface.degree_u, ref_surf.degree_u);
    assert_eq!(qc_surf.surface.degree_v, ref_surf.degree_v);
    assert!(import_step_solid(&qc_text, &config).is_err());

    // Negative controls:
    // 1. Out-of-budget reference interval must be rejected
    let out_of_budget = compare_against_reference_interval(
        "box-mm",
        "volume_mm3",
        24000.0,
        24000.0,
        config.volume_abs_tol_mm3 + 1.0,
        config.volume_abs_tol_mm3,
        config.volume_rel_tol,
    );
    assert!(
        matches!(out_of_budget, Err(CadError::OutOfBand { .. })),
        "out-of-budget uncertainty must fail"
    );

    // 2. Wrong measured value outside budget must be rejected
    let bad_measured = compare_against_reference_interval(
        "box-mm",
        "volume_mm3",
        24000.5,
        24000.0,
        0.0,
        config.volume_abs_tol_mm3,
        config.volume_rel_tol,
    );
    assert!(
        matches!(bad_measured, Err(CadError::OutOfBand { .. })),
        "wrong measured value must fail"
    );

    // 3. Deleted entry in provenance.txt (missing required field) and empty provenance must fail
    let prov_raw = read_fixture_utf8(&fixture_dir, "provenance.txt", config.max_config_bytes).unwrap();
    let deleted_field = prov_raw
        .lines()
        .filter(|l| !l.starts_with("case.box-mm.fnv1a_64"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        matches!(
            parse_provenance_txt(&deleted_field),
            Err(CadError::IncompleteArtifact { .. })
        ),
        "deleted provenance field must fail"
    );
    assert!(matches!(
        parse_provenance_txt(""),
        Err(CadError::IncompleteArtifact { .. })
    ));

    // 4. CRLF in provenance.txt or expected.tsv must fail
    let prov_crlf = prov_raw.replace('\n', "\r\n");
    assert!(matches!(
        parse_provenance_txt(&prov_crlf),
        Err(CadError::InvalidSettings { .. })
    ));
    let exp_raw = read_fixture_utf8(&fixture_dir, "expected.tsv", config.max_config_bytes).unwrap();
    let exp_crlf = exp_raw.replace('\n', "\r\n");
    assert!(matches!(
        parse_expected_tsv(&exp_crlf),
        Err(CadError::InvalidSettings { .. })
    ));

    // 5. Checksum mismatch or deleted fixture file on disk must fail verify_fixture_inventory
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!(
        "broadsword_prov_neg_{}_{}",
        std::process::id(),
        unique
    ));
    fs::create_dir(&tmp_dir).unwrap();
    let box_bytes = fs::read(fixture_dir.join("box-mm.step")).unwrap();
    fs::write(tmp_dir.join("box-mm.step"), &box_bytes).unwrap();
    fs::write(tmp_dir.join("expected.tsv"), &exp_raw).unwrap();
    let bad_prov = format!(
        "schema = 1\n\
        case.box-mm.file = \"box-mm.step\"\n\
        case.box-mm.source = \"test\"\n\
        case.box-mm.licence = \"MIT\"\n\
        case.box-mm.tool_version = \"1\"\n\
        case.box-mm.bytes = {}\n\
        case.box-mm.fnv1a_64 = \"{:#018x}\"\n",
        box_bytes.len(),
        fnv1a_64(&box_bytes) ^ 0x1
    );
    fs::write(tmp_dir.join("provenance.txt"), bad_prov).unwrap();
    let mismatch_res = verify_fixture_inventory(&tmp_dir, &config);
    assert!(
        matches!(mismatch_res, Err(CadError::IncompleteArtifact { .. })),
        "checksum mismatch must fail verify_fixture_inventory"
    );
    fs::remove_file(tmp_dir.join("box-mm.step")).unwrap();
    let valid_single_prov = format!(
        "schema = 1\n\
        case.box-mm.file = \"box-mm.step\"\n\
        case.box-mm.source = \"test\"\n\
        case.box-mm.licence = \"MIT\"\n\
        case.box-mm.tool_version = \"1\"\n\
        case.box-mm.bytes = {}\n\
        case.box-mm.fnv1a_64 = \"{:#018x}\"\n",
        box_bytes.len(),
        fnv1a_64(&box_bytes)
    );
    fs::write(tmp_dir.join("provenance.txt"), valid_single_prov).unwrap();
    let missing_file_res = verify_fixture_inventory(&tmp_dir, &config);
    assert!(
        matches!(missing_file_res, Err(CadError::Io { .. })),
        "deleted fixture file must fail verify_fixture_inventory"
    );
    let _ = fs::remove_dir_all(&tmp_dir);
}
