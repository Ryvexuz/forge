use std::fs;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use brep_kernel::brep::{
    Axis, CurveGeom, EdgeHandle, EdgeId, EdgePredicate, SketchPlaneFrame, Solid, SolidId,
    SurfaceGeom,
};
use brep_kernel::config::{
    BrepConfig, create_exclusive_run_dir, discover_broadsword_root, parse_strict_f64,
    validate_relative_path,
};
use brep_kernel::error::CadError;
use brep_kernel::fillet::fillet_edge;
use brep_kernel::fixtures::read_fixture_utf8;
use brep_kernel::math::{check_bounded_f64, check_finite_f64, check_non_subnormal_f64};
use brep_kernel::nurbs::{NurbsCurve, NurbsSurface};
use brep_kernel::step::{export_step_solid, import_step_solid};

#[test]
fn kernel_boundary_rejects_invalid_and_limit_inputs() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = BrepConfig::load_from_crate_dir(&crate_dir).expect("load brep-kernel config");
    let discovered = discover_broadsword_root(&crate_dir, config.max_root_search_levels)
        .expect("discover broadsword root");

    // 1. Math & primitive guard boundary checks
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(
            check_finite_f64(bad, "x"),
            Err(CadError::NonFinite { .. })
        ));
        assert!(Solid::box_mm(bad, 10.0, 10.0, &config).is_err());
    }
    let subnormal = 5e-324_f64;
    assert!(matches!(
        check_non_subnormal_f64(subnormal, "sub"),
        Err(CadError::OutOfBand { .. })
    ));
    assert!(matches!(
        check_bounded_f64(1e9, -1e6, 1e6, "coord"),
        Err(CadError::OutOfBand { .. })
    ));
    assert!(matches!(
        Solid::box_mm(0.0, 10.0, 10.0, &config),
        Err(CadError::OutOfBand { .. })
    ));
    assert!(matches!(
        Solid::box_mm(-5.0, 10.0, 10.0, &config),
        Err(CadError::OutOfBand { .. })
    ));
    assert!(matches!(
        Solid::box_mm(config.length_max_mm * 2.0, 10.0, 10.0, &config),
        Err(CadError::OutOfBand { .. })
    ));

    // CurveGeom & SurfaceGeom direct constructors/validators
    assert!(CurveGeom::Line {
        origin: [0.0, 0.0, 0.0],
        dir: [0.0, 0.0, 0.0],
    }
    .validate(&config)
    .is_err());
    assert!(CurveGeom::Circle {
        center: [0.0, 0.0, 0.0],
        axis: [0.0, 0.0, 1.0],
        ref_dir: [1.0, 0.0, 0.0],
        radius: 0.0,
    }
    .validate(&config)
    .is_err());
    assert!(SurfaceGeom::Plane {
        origin: [f64::NAN, 0.0, 0.0],
        normal: [0.0, 0.0, 1.0],
        ref_dir: [1.0, 0.0, 0.0],
    }
    .validate(&config)
    .is_err());

    // 2. NURBS curve & surface validation and evaluation bounds
    assert!(matches!(
        NurbsCurve::new(
            0,
            vec![0.0, 1.0, 2.0],
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
            vec![1.0, 1.0],
            &config
        ),
        Err(CadError::OutOfBand { .. })
    ));
    assert!(matches!(
        NurbsCurve::new(
            config.max_nurbs_degree + 1,
            vec![0.0; config.max_nurbs_degree * 2 + 4],
            vec![[0.0, 0.0, 0.0]; config.max_nurbs_degree + 2],
            vec![1.0; config.max_nurbs_degree + 2],
            &config
        ),
        Err(CadError::OutOfBand { .. })
    ));
    // Non-monotonic knots
    assert!(NurbsCurve::new(
        1,
        vec![0.0, 0.0, 1.0, 0.5],
        vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
        vec![1.0, 1.0],
        &config
    )
    .is_err());
    // Out-of-band weight (0.0 and negative and > weight_max)
    for bad_w in [0.0, -1.0, config.weight_max * 10.0, subnormal, f64::NAN] {
        assert!(NurbsCurve::new(
            1,
            vec![0.0, 0.0, 1.0, 1.0],
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]],
            vec![1.0, bad_w],
            &config
        )
        .is_err());
    }
    // Excessive interior knot multiplicity (> degree)
    assert!(NurbsSurface::new(
        2,
        1,
        vec![0.0, 0.0, 0.0, 0.5, 0.5, 0.5, 1.0, 1.0, 1.0],
        vec![0.0, 0.0, 1.0, 1.0],
        vec![vec![[0.0, 0.0, 0.0]; 2]; 6],
        vec![vec![1.0; 2]; 6],
        &config
    )
    .is_err());
    // Too many poles (> max_nurbs_poles)
    let too_many = config.max_nurbs_poles + 1;
    assert!(matches!(
        NurbsCurve::new(
            1,
            vec![0.0; too_many + 2],
            vec![[0.0, 0.0, 0.0]; too_many],
            vec![1.0; too_many],
            &config
        ),
        Err(CadError::ResourceLimit { .. })
    ));

    let valid_patch = NurbsSurface::quarter_cylinder_patch(10.0, 20.0, &config).unwrap();
    for bad_u in [-1e-6, 1.0 + 1e-6, f64::NAN, f64::INFINITY, subnormal] {
        assert!(valid_patch.evaluate(bad_u, 0.5).is_err());
        assert!(valid_patch.derivatives(bad_u, 0.5).is_err());
    }

    // 3. Solid & fillet boundary checks + retained state immutability on failure
    let box_solid = Solid::box_mm(20.0, 30.0, 40.0, &config).unwrap();
    let retained_snapshot = box_solid.clone();
    let edge_h = box_solid
        .select_edge(&EdgePredicate::AxisAlignedThrough {
            axis: Axis::Z,
            coord_a: 20.0,
            coord_b: 30.0,
            tol: config.length_tol_mm,
        })
        .unwrap();

    for bad_r in [
        0.0,
        -1.0,
        f64::NAN,
        f64::INFINITY,
        subnormal,
        config.radius_min_mm * 0.5,
        config.radius_max_mm * 2.0,
        25.0,
    ] {
        assert!(fillet_edge(&box_solid, edge_h, bad_r, &config).is_err());
    }
    assert!(matches!(
        fillet_edge(
            &box_solid,
            EdgeHandle {
                solid_id: SolidId(box_solid.id().0 + 1000),
                generation: 1,
                edge_id: EdgeId(1),
            },
            2.0,
            &config
        ),
        Err(CadError::SelectionError { .. })
    ));
    // Open / incomplete solid faces rejected by Solid::from_parts
    assert!(matches!(
        Solid::from_parts(
            SolidId(999),
            1,
            box_solid.vertices().to_vec(),
            box_solid.edges().to_vec(),
            box_solid.faces()[..5].to_vec(),
            &config,
        ),
        Err(CadError::TopologyError { .. })
    ));
    // Concave edge rejected
    let l_solid = Solid::extrude_profile_on_plane(
        SketchPlaneFrame::xy(),
        &[
            [0.0, 0.0],
            [20.0, 0.0],
            [20.0, 10.0],
            [10.0, 10.0],
            [10.0, 20.0],
            [0.0, 20.0],
        ],
        10.0,
        1,
        1,
        &config,
    )
    .unwrap();
    let concave_h = l_solid
        .select_edge(&EdgePredicate::AxisAlignedThrough {
            axis: Axis::Z,
            coord_a: 10.0,
            coord_b: 10.0,
            tol: config.length_tol_mm,
        })
        .unwrap();
    assert!(matches!(
        fillet_edge(&l_solid, concave_h, 1.0, &config),
        Err(CadError::FilletError { .. })
    ));
    assert_eq!(box_solid, retained_snapshot);

    // 4. STEP parser security, limits & malformed inputs
    let base_step = export_step_solid(&box_solid, &config).unwrap();

    // Oversized input (> max_input_bytes)
    let mut small_cfg = config.clone();
    small_cfg.max_input_bytes = 64;
    assert!(matches!(
        import_step_solid(&base_step, &small_cfg),
        Err(CadError::ResourceLimit { .. })
    ));

    // Entity count limit (> max_entities)
    let mut tiny_ent_cfg = config.clone();
    tiny_ent_cfg.max_entities = 5;
    assert!(matches!(
        import_step_solid(&base_step, &tiny_ent_cfg),
        Err(CadError::ResourceLimit { .. })
    ));

    // Duplicate ID, #0 ID, dangling ref, cyclic ref
    let dup_id = base_step.replace("#2=", "#1=");
    assert!(import_step_solid(&dup_id, &config).is_err());

    let zero_id = base_step.replace("#1=", "#0=");
    assert!(import_step_solid(&zero_id, &config).is_err());

    let dangling_ref = base_step.replace(
        "ENDSEC;\nEND-ISO-10303-21;",
        "#99999=VERTEX_POINT('',#88888);\nENDSEC;\nEND-ISO-10303-21;",
    );
    assert!(import_step_solid(&dangling_ref, &config).is_err());

    let cyclic_ref = base_step.replace(
        "ENDSEC;\nEND-ISO-10303-21;",
        "#99991=VERTEX_POINT('',#99992);\n#99992=VERTEX_POINT('',#99991);\nENDSEC;\nEND-ISO-10303-21;",
    );
    assert!(import_step_solid(&cyclic_ref, &config).is_err());

    // Malformed comments, strings, control chars, trailing tokens, truncated records, unknown entity
    let unclosed_comment = format!("{base_step}\n/* unclosed");
    assert!(import_step_solid(&unclosed_comment, &config).is_err());

    let unclosed_str = base_step.replace("'automotive design'", "'unclosed");
    assert!(import_step_solid(&unclosed_str, &config).is_err());

    let ctrl_in_str = base_step.replace("'automotive design'", "'bad\x07str'");
    assert!(import_step_solid(&ctrl_in_str, &config).is_err());

    let trailing_junk = format!("{base_step}\nEXTRA_TOKEN;");
    assert!(import_step_solid(&trailing_junk, &config).is_err());

    let truncated = &base_step[..base_step.len() / 2];
    assert!(import_step_solid(truncated, &config).is_err());

    let unapproved = base_step.replace("CARTESIAN_POINT", "EXTERNAL_FILE_REF");
    assert!(matches!(
        import_step_solid(&unapproved, &config),
        Err(CadError::UnsupportedFormat { .. })
    ));

    // Flipping same_sense on z = 40 ADVANCED_FACE while keeping its EDGE_LOOP unchanged must fail TopologyError
    let fixture_dir = config.resolve_fixture_dir(&crate_dir).unwrap();
    let box_mm_step =
        read_fixture_utf8(&fixture_dir, "box-mm.step", config.max_input_bytes).unwrap();
    let flipped_face = box_mm_step.replace(
        "#86=ADVANCED_FACE('',(#85),#79,.T.);",
        "#86=ADVANCED_FACE('',(#85),#79,.F.);",
    );
    assert_ne!(flipped_face, box_mm_step);
    assert!(matches!(
        import_step_solid(&flipped_face, &config),
        Err(CadError::TopologyError { .. })
    ));

    // 5. Config & path confinement rejections
    for bad_rel in [
        "",
        "a\0b",
        "/abs",
        "a\\b",
        "C:foo",
        "\\\\server\\share",
        "./a",
        "../escape",
        "a//b",
        "a/",
    ] {
        assert!(
            matches!(
                validate_relative_path(bad_rel),
                Err(CadError::UnsafePath { .. })
            ),
            "path `{bad_rel}` must be rejected"
        );
    }

    let raw_toml = fs::read_to_string(crate_dir.join("broadsword.toml")).unwrap();
    for sep in ["\r\n", "\x0b", "\x0c", "\u{0085}", "\u{2028}", "\u{2029}"] {
        let bad_toml = raw_toml.replace('\n', sep);
        assert!(matches!(
            BrepConfig::parse_strict_toml(&bad_toml),
            Err(CadError::InvalidSettings { .. })
        ));
    }
    assert!(BrepConfig::parse_strict_toml(&format!("{raw_toml}\n[table]\n")).is_err());
    assert!(BrepConfig::parse_strict_toml(&format!("{raw_toml}\nextra = 1\n")).is_err());
    assert!(BrepConfig::parse_strict_toml(&raw_toml.replace("seed = 20261206", "")).is_err());
    assert!(BrepConfig::parse_strict_toml(&raw_toml.replace("\"mm\"", "'mm'")).is_err());
    assert!(BrepConfig::parse_strict_toml(&raw_toml.replace("\"mm\"", "\"mm")).is_err());
    assert!(parse_strict_f64("NaN", "x").is_err());
    assert!(parse_strict_f64("inf", "x").is_err());
    assert!(parse_strict_f64("1e-320", "x").is_err());
    assert!(parse_strict_f64("1e-400", "x").is_err());

    // Exclusive run_dir collision fail-closed check
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let run_id = format!("test_collide_{}_{}", std::process::id(), unique);
    let w1 = create_exclusive_run_dir(
        &discovered.scratch_dir,
        &config.artifact_subdir,
        &run_id,
        config.max_output_bytes,
    )
    .expect("first create_exclusive_run_dir succeeds");
    let run_dir = w1.run_dir().to_path_buf();
    let w2 = create_exclusive_run_dir(
        &discovered.scratch_dir,
        &config.artifact_subdir,
        &run_id,
        config.max_output_bytes,
    );
    assert!(
        w2.is_err(),
        "duplicate run_id must fail closed without overwriting"
    );
    let _ = fs::remove_dir_all(&run_dir);

    println!("boundary: all negative/limit/confinement checks passed");
}
