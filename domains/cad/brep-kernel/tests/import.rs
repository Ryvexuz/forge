use std::f64::consts::PI;
use std::path::PathBuf;

use brep_kernel::config::BrepConfig;
use brep_kernel::error::CadError;
use brep_kernel::fixtures::{compare_against_reference_interval, read_fixture_utf8, verify_fixture_inventory};
use brep_kernel::math::dist3;
use brep_kernel::step::{export_step_solid, import_step_solid};

#[test]
fn step_import_preserves_solid_and_units() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = BrepConfig::load_from_crate_dir(&crate_dir).expect("load brep-kernel config");
    let fixture_dir = config
        .resolve_fixture_dir(&crate_dir)
        .expect("resolve fixture_dir");
    let _inv = verify_fixture_inventory(&fixture_dir, &config).expect("verify fixtures");

    // 1. Import box-mm.step (20 x 30 x 40 mm)
    let box_mm_step =
        read_fixture_utf8(&fixture_dir, "box-mm.step", config.max_input_bytes).unwrap();
    let mm_rep = import_step_solid(&box_mm_step, &config).expect("import box-mm.step");
    assert!(mm_rep
        .schema
        .to_ascii_uppercase()
        .starts_with(&config.approved_schema));
    assert_eq!(mm_rep.root_count, 1);
    assert_eq!(mm_rep.unit_name, "mm");
    assert!((mm_rep.unit_scale_to_mm - 1.0).abs() < 1e-12);
    mm_rep.solid.validate(&config).expect("box-mm solid valid");
    let mm_counts = mm_rep.solid.surface_type_counts();
    assert_eq!(mm_counts.planar, 6);
    assert_eq!(mm_counts.cylindrical, 0);
    assert_eq!(mm_counts.nurbs, 0);

    let a = config.primary_box_a_mm;
    let b = config.primary_box_b_mm;
    let l = config.primary_box_l_mm;
    let mm_bounds = mm_rep.solid.bounds().unwrap();
    assert!(dist3(mm_bounds.min, [0.0, 0.0, 0.0]) <= config.length_tol_mm);
    assert!(dist3(mm_bounds.max, [a, b, l]) <= config.length_tol_mm);
    let mm_mp = mm_rep.solid.mass_properties().unwrap();
    compare_against_reference_interval(
        "box-mm",
        "volume_mm3",
        mm_mp.volume_mm3,
        a * b * l,
        0.0,
        config.volume_abs_tol_mm3,
        config.volume_rel_tol,
    )
    .unwrap();
    compare_against_reference_interval(
        "box-mm",
        "surface_area_mm2",
        mm_mp.surface_area_mm2,
        2.0 * (a * b + a * l + b * l),
        0.0,
        config.area_abs_tol_mm2,
        config.area_rel_tol,
    )
    .unwrap();
    println!(
        "box-mm: unit={} scale={} root_count={} vol_mm3={:.9} area_mm2={:.9}",
        mm_rep.unit_name, mm_rep.unit_scale_to_mm, mm_rep.root_count, mm_mp.volume_mm3, mm_mp.surface_area_mm2
    );

    // 2. Import box-m.step (0.02 x 0.03 x 0.04 m -> 20 x 30 x 40 mm)
    let box_m_step =
        read_fixture_utf8(&fixture_dir, "box-m.step", config.max_input_bytes).unwrap();
    let m_rep = import_step_solid(&box_m_step, &config).expect("import box-m.step");
    assert_eq!(m_rep.root_count, 1);
    assert_eq!(m_rep.unit_name, "m");
    assert!((m_rep.unit_scale_to_mm - 1000.0).abs() < 1e-12);
    m_rep.solid.validate(&config).expect("box-m solid valid");
    let m_bounds = m_rep.solid.bounds().unwrap();
    assert!(dist3(m_bounds.min, [0.0, 0.0, 0.0]) <= config.length_tol_mm);
    assert!(dist3(m_bounds.max, [a, b, l]) <= config.length_tol_mm);
    let m_mp = m_rep.solid.mass_properties().unwrap();
    compare_against_reference_interval(
        "box-m",
        "volume_mm3",
        m_mp.volume_mm3,
        24000.0,
        0.0,
        config.volume_abs_tol_mm3,
        config.volume_rel_tol,
    )
    .unwrap();
    assert!((m_mp.volume_mm3 - mm_mp.volume_mm3).abs() <= config.volume_abs_tol_mm3);
    assert!((m_mp.surface_area_mm2 - mm_mp.surface_area_mm2).abs() <= config.area_abs_tol_mm2);
    println!(
        "box-m: unit={} scale={} root_count={} vol_mm3={:.9} area_mm2={:.9}",
        m_rep.unit_name, m_rep.unit_scale_to_mm, m_rep.root_count, m_mp.volume_mm3, m_mp.surface_area_mm2
    );

    // 3. Import curved-solid.step (R=10, H=20 -> 500*pi mm^3)
    let curved_step =
        read_fixture_utf8(&fixture_dir, "curved-solid.step", config.max_input_bytes).unwrap();
    let c_rep = import_step_solid(&curved_step, &config).expect("import curved-solid.step");
    assert_eq!(c_rep.root_count, 1);
    assert_eq!(c_rep.unit_name, "mm");
    c_rep.solid.validate(&config).expect("curved-solid valid");
    let c_counts = c_rep.solid.surface_type_counts();
    assert_eq!(c_counts.planar, 4);
    assert_eq!(c_counts.cylindrical, 0);
    assert_eq!(c_counts.nurbs, 1);
    let c_bounds = c_rep.solid.bounds().unwrap();
    assert!(dist3(c_bounds.min, [0.0, 0.0, 0.0]) <= config.length_tol_mm);
    assert!(dist3(c_bounds.max, [10.0, 10.0, 20.0]) <= config.length_tol_mm);
    let c_mp = c_rep.solid.mass_properties().unwrap();
    let ref_curved_vol = 500.0 * PI;
    let ref_curved_area = 400.0 + 150.0 * PI;
    compare_against_reference_interval(
        "curved-solid",
        "volume_mm3",
        c_mp.volume_mm3,
        ref_curved_vol,
        1e-9,
        config.volume_abs_tol_mm3,
        config.volume_rel_tol,
    )
    .unwrap();
    compare_against_reference_interval(
        "curved-solid",
        "surface_area_mm2",
        c_mp.surface_area_mm2,
        ref_curved_area,
        1e-9,
        config.area_abs_tol_mm2,
        config.area_rel_tol,
    )
    .unwrap();
    println!(
        "curved-solid: unit={} root_count={} vol_mm3={:.9} (ref={:.9}) area_mm2={:.9}",
        c_rep.unit_name, c_rep.root_count, c_mp.volume_mm3, ref_curved_vol, c_mp.surface_area_mm2
    );

    // 4. Rejections: open-shell.step, malformed.step, empty, no-root, unsupported schema/unit
    let open_shell_step =
        read_fixture_utf8(&fixture_dir, "open-shell.step", config.max_input_bytes).unwrap();
    assert!(
        matches!(
            import_step_solid(&open_shell_step, &config),
            Err(CadError::TopologyError { .. })
        ),
        "open-shell.step must fail with TopologyError"
    );

    let malformed_step =
        read_fixture_utf8(&fixture_dir, "malformed.step", config.max_input_bytes).unwrap();
    assert!(
        import_step_solid(&malformed_step, &config).is_err(),
        "malformed.step must be rejected"
    );

    assert!(
        matches!(
            import_step_solid("", &config),
            Err(CadError::IncompleteArtifact { .. })
        ),
        "empty input must fail"
    );

    let no_root = export_step_solid(&mm_rep.solid, &config)
        .unwrap()
        .replace("MANIFOLD_SOLID_BREP", "REPRESENTATION_ITEM");
    assert!(
        matches!(
            import_step_solid(&no_root, &config),
            Err(CadError::TopologyError { .. })
        ),
        "STEP without MANIFOLD_SOLID_BREP root must fail"
    );

    let bad_schema = box_mm_step.replace("AUTOMOTIVE_DESIGN", "IGES_UNAPPROVED");
    assert!(
        matches!(
            import_step_solid(&bad_schema, &config),
            Err(CadError::UnsupportedFormat { .. })
        ),
        "unapproved schema must fail"
    );

    let bad_unit = box_mm_step.replace("SI_UNIT(.MILLI.,.METRE.)", "SI_UNIT(.CENTI.,.METRE.)");
    assert!(
        matches!(
            import_step_solid(&bad_unit, &config),
            Err(CadError::UnsupportedFormat { .. })
        ),
        "unsupported length unit must fail"
    );
}
