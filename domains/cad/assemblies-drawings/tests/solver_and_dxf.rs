use std::collections::BTreeMap;
use std::f64::consts::{FRAC_PI_2, PI};
use std::fs;
use std::path::PathBuf;

use assemblies_drawings::{
    AsmConfig, AsmError, Assembly, CoincidentAlignment, Dimension2D, DistanceMode, DxfEntity,
    EdgeVisibility, LocalDatum, Mate, MateId, MateKind, PartId, PartShape, RigidPart, Se3,
    SolverOptions, ViewKind, discover_broadsword_scratch_dir, evaluate_mate_residuals,
    export_dxf_r12, generate_orthographic_drawing, parse_dxf_r12, read_scratch_artifact,
    solve_assembly, verify_dxf_round_trip, write_scratch_artifact,
};

fn grounded_box(id: u64, min: [f64; 3], max: [f64; 3]) -> RigidPart {
    RigidPart {
        id: PartId(id),
        name: format!("Ground{id}"),
        grounded: true,
        initial_pose: Se3::identity(),
        shape: PartShape::Box { min, max },
    }
}

fn moving_box(id: u64, pose: Se3, min: [f64; 3], max: [f64; 3]) -> RigidPart {
    RigidPart {
        id: PartId(id),
        name: format!("Part{id}"),
        grounded: false,
        initial_pose: pose,
        shape: PartShape::Box { min, max },
    }
}

#[test]
fn se3_exp_compose_inverse_and_orthogonality() {
    let twist = [0.25, -0.4, 0.7, 12.0, -5.5, 3.25];
    let t = Se3::exp(twist).expect("exp should succeed");
    t.validate().expect("exp pose should be valid SO(3)");
    let inv = t.inverse();
    let id = t.compose(&inv);
    for (i, row) in id.rotation.iter().enumerate() {
        assert!((id.translation[i]).abs() < 1e-12);
        for (j, &val) in row.iter().enumerate() {
            let expected = if i == j { 1.0 } else { 0.0 };
            assert!((val - expected).abs() < 1e-12);
        }
    }

    // Small twist near Taylor crossover
    let tiny = Se3::exp([1e-7, -2e-7, 1.5e-7, 0.001, -0.002, 0.003]).unwrap();
    tiny.validate().unwrap();
    let back = tiny.inverse().transform_point(tiny.transform_point([3.0, -4.0, 5.0]));
    assert!((back[0] - 3.0).abs() < 1e-12);
    assert!((back[1] + 4.0).abs() < 1e-12);
    assert!((back[2] - 5.0).abs() < 1e-12);
}

#[test]
fn anti_flip_180_degree_escape_on_coincident_and_revolute() {
    // Part 2 starts 180 degrees flipped relative to Aligned Coincident & Revolute target
    let mut asm = Assembly::new();
    asm.add_part(grounded_box(1, [0.0, 0.0, 0.0], [50.0, 50.0, 10.0]))
        .unwrap();
    let flipped = Se3::from_axis_angle([1.0, 0.0, 0.0], PI, [5.0, 5.0, 15.0]).unwrap();
    asm.add_part(moving_box(2, flipped, [0.0, 0.0, 0.0], [20.0, 20.0, 10.0]))
        .unwrap();

    asm.add_mate(Mate {
        id: MateId(1),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Revolute {
            datum_a: LocalDatum::with_ref([25.0, 25.0, 10.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([10.0, 10.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            angle_rad: Some(FRAC_PI_2),
        },
    })
    .unwrap();

    let solved = solve_assembly(&asm, &SolverOptions::default()).unwrap();
    assert!(solved.residual_inf <= 1e-6);

    let p2 = solved.poses[&PartId(2)];
    let n_b = p2.transform_dir([0.0, 0.0, 1.0]);
    let ref_b = p2.transform_dir([1.0, 0.0, 0.0]);
    assert!(n_b[2] > 0.999, "axis must not stay 180-deg flipped: {n_b:?}");
    assert!(
        ref_b[1] > 0.999,
        "revolute angle must converge to +90 deg (+Y), got {ref_b:?}"
    );
}

#[test]
fn anti_flip_180_degree_escape_around_axis_for_revolute_near_pi() {
    // Part 2 starts with aligned Z axis, but ref_dir is rotated by 180 deg from target angle
    let mut asm = Assembly::new();
    asm.add_part(grounded_box(1, [0.0, 0.0, 0.0], [40.0, 40.0, 10.0]))
        .unwrap();
    let pose_180_spin = Se3::from_axis_angle([0.0, 0.0, 1.0], PI, [20.0, 20.0, 10.0]).unwrap();
    asm.add_part(moving_box(
        2,
        pose_180_spin,
        [0.0, 0.0, 0.0],
        [15.0, 15.0, 10.0],
    ))
    .unwrap();

    asm.add_mate(Mate {
        id: MateId(1),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Revolute {
            datum_a: LocalDatum::with_ref([20.0, 20.0, 10.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            angle_rad: Some(0.0),
        },
    })
    .unwrap();

    let solved = solve_assembly(&asm, &SolverOptions::default()).unwrap();
    assert!(solved.residual_inf <= 1e-6);
    let ref_b = solved.poses[&PartId(2)].transform_dir([1.0, 0.0, 0.0]);
    assert!(ref_b[0] > 0.999, "expected ref_b aligned with +X, got {ref_b:?}");
}

#[test]
fn slider_with_canonical_basis_and_with_explicit_refs() {
    let mut asm = Assembly::new();
    asm.add_part(grounded_box(1, [0.0, 0.0, 0.0], [100.0, 40.0, 10.0]))
        .unwrap();
    asm.add_part(moving_box(
        2,
        Se3::from_axis_angle([0.2, 0.3, 0.5], 0.3, [10.0, 15.0, 12.0]).unwrap(),
        [0.0, 0.0, 0.0],
        [20.0, 20.0, 10.0],
    ))
    .unwrap();
    asm.add_part(moving_box(
        3,
        Se3::from_axis_angle([0.0, 0.0, 1.0], 0.2, [5.0, 5.0, 22.0]).unwrap(),
        [0.0, 0.0, 0.0],
        [15.0, 15.0, 10.0],
    ))
    .unwrap();

    // Canonical tangent basis (ref_dir = None)
    asm.add_mate(Mate {
        id: MateId(1),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Slider {
            datum_a: LocalDatum::new([0.0, 10.0, 10.0], [1.0, 0.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
            offset_mm: Some(25.0),
        },
    })
    .unwrap();

    // Explicit ref_dir on both datums
    asm.add_mate(Mate {
        id: MateId(2),
        part_a: PartId(2),
        part_b: PartId(3),
        kind: MateKind::Slider {
            datum_a: LocalDatum::with_ref([0.0, 0.0, 10.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0])
                .unwrap(),
            offset_mm: Some(12.0),
        },
    })
    .unwrap();

    let solved = solve_assembly(&asm, &SolverOptions::default()).unwrap();
    assert!(solved.residual_inf <= 1e-6);
    assert_eq!(solved.moving_dof_count, 12);
    assert_eq!(solved.equation_count, 12);
    let residuals = evaluate_mate_residuals(&asm, &solved.poses).unwrap();
    assert!(residuals.iter().all(|r| r.abs() <= 1e-6));
}

#[test]
fn add_mate_rejects_invalid_inputs() {
    let mut asm = Assembly::new();
    asm.add_part(grounded_box(1, [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]))
        .unwrap();
    asm.add_part(moving_box(
        2,
        Se3::identity(),
        [0.0, 0.0, 0.0],
        [10.0, 10.0, 10.0],
    ))
    .unwrap();

    // Self-mate
    assert!(matches!(
        asm.add_mate(Mate {
            id: MateId(1),
            part_a: PartId(1),
            part_b: PartId(1),
            kind: MateKind::Concentric {
                datum_a: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
            },
        }),
        Err(AsmError::InvalidInput { .. })
    ));

    // PointToPoint <= 0.0
    assert!(matches!(
        asm.add_mate(Mate {
            id: MateId(2),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Distance {
                datum_a: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                distance_mm: 0.0,
                mode: DistanceMode::PointToPoint,
            },
        }),
        Err(AsmError::InvalidInput { .. })
    ));

    // Revolute with angle_rad: Some(_) missing ref_dir
    assert!(matches!(
        asm.add_mate(Mate {
            id: MateId(3),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Revolute {
                datum_a: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
                angle_rad: Some(0.5),
            },
        }),
        Err(AsmError::InvalidInput { .. })
    ));

    // Non-orthogonal ref_dir
    assert!(matches!(
        LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [0.0, 0.0, 1.0]),
        Err(AsmError::InvalidInput { .. })
    ));
}

#[test]
fn negative_controls_underconstrained_overconstrained_and_unsolvable() {
    // 1. Disconnected moving component -> UnderConstrainedComponent
    let mut asm_under = Assembly::new();
    asm_under
        .add_part(grounded_box(1, [0.0, 0.0, 0.0], [10.0, 10.0, 10.0]))
        .unwrap();
    asm_under
        .add_part(moving_box(
            2,
            Se3::identity(),
            [0.0, 0.0, 0.0],
            [10.0, 10.0, 10.0],
        ))
        .unwrap();
    asm_under
        .add_part(moving_box(
            3,
            Se3::identity(),
            [0.0, 0.0, 0.0],
            [10.0, 10.0, 10.0],
        ))
        .unwrap();
    asm_under
        .add_mate(Mate {
            id: MateId(1),
            part_a: PartId(2),
            part_b: PartId(3),
            kind: MateKind::Slider {
                datum_a: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                offset_mm: Some(5.0),
            },
        })
        .unwrap();
    assert!(matches!(
        solve_assembly(&asm_under, &SolverOptions::default()),
        Err(AsmError::UnderConstrainedComponent { .. })
    ));

    // 2. Redundant consistent mates (m = 6 <= 6, rank < 6) -> OverConstrained
    let mut asm_red = Assembly::new();
    asm_red
        .add_part(grounded_box(1, [0.0, 0.0, 0.0], [20.0, 20.0, 10.0]))
        .unwrap();
    asm_red
        .add_part(moving_box(
            2,
            Se3::from_translation([0.0, 0.0, 12.0]),
            [0.0, 0.0, 0.0],
            [10.0, 10.0, 10.0],
        ))
        .unwrap();
    asm_red
        .add_mate(Mate {
            id: MateId(1),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Coincident {
                datum_a: LocalDatum::new([0.0, 0.0, 10.0], [0.0, 0.0, 1.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
                alignment: CoincidentAlignment::Aligned,
            },
        })
        .unwrap();
    asm_red
        .add_mate(Mate {
            id: MateId(2),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Coincident {
                datum_a: LocalDatum::new([5.0, 5.0, 10.0], [0.0, 0.0, 1.0]).unwrap(),
                datum_b: LocalDatum::new([5.0, 5.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
                alignment: CoincidentAlignment::Aligned,
            },
        })
        .unwrap();
    assert!(matches!(
        solve_assembly(&asm_red, &SolverOptions::default()),
        Err(AsmError::OverConstrained { .. })
    ));

    // 3. Conflicting distances (m = 2 <= 6) -> Unsolvable
    let mut asm_conf = Assembly::new();
    asm_conf
        .add_part(grounded_box(1, [0.0, 0.0, 0.0], [20.0, 20.0, 10.0]))
        .unwrap();
    asm_conf
        .add_part(moving_box(
            2,
            Se3::from_translation([10.0, 0.0, 0.0]),
            [0.0, 0.0, 0.0],
            [10.0, 10.0, 10.0],
        ))
        .unwrap();
    asm_conf
        .add_mate(Mate {
            id: MateId(1),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Distance {
                datum_a: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                distance_mm: 5.0,
                mode: DistanceMode::PointToPoint,
            },
        })
        .unwrap();
    asm_conf
        .add_mate(Mate {
            id: MateId(2),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Distance {
                datum_a: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                distance_mm: 25.0,
                mode: DistanceMode::PointToPoint,
            },
        })
        .unwrap();
    assert!(matches!(
        solve_assembly(&asm_conf, &SolverOptions::default()),
        Err(AsmError::Unsolvable { .. })
    ));
}

#[test]
fn drawing_4_views_occlusion_dimensions_and_dxf_roundtrip() {
    // Large front box occluding a smaller cylinder behind it in Front view
    let mut asm = Assembly::new();
    asm.add_part(grounded_box(1, [0.0, 0.0, 0.0], [80.0, 10.0, 50.0]))
        .unwrap();
    asm.add_part(RigidPart {
        id: PartId(2),
        name: "HiddenPin".to_string(),
        grounded: false,
        initial_pose: Se3::from_translation([40.0, 20.0, 25.0]),
        shape: PartShape::Cylinder {
            origin: [0.0, 0.0, 0.0],
            axis: [0.0, 1.0, 0.0],
            radius: 8.0,
            length: 20.0,
        },
    })
    .unwrap();
    asm.add_mate(Mate {
        id: MateId(1),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Slider {
            datum_a: LocalDatum::with_ref([40.0, 10.0, 25.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0])
                .unwrap(),
            offset_mm: Some(10.0),
        },
    })
    .unwrap();

    let solved = solve_assembly(&asm, &SolverOptions::default()).unwrap();
    let sheet = generate_orthographic_drawing(
        &solved,
        &[ViewKind::Front, ViewKind::Top, ViewKind::Right, ViewKind::Iso],
        "Occlusion Test",
    )
    .unwrap();
    assert_eq!(sheet.views.len(), 4);

    // Front view should have hidden circles for the pin behind the box
    let front = &sheet.views[0];
    assert!(
        front
            .circles
            .iter()
            .any(|c| c.visibility == EdgeVisibility::Hidden),
        "expected hidden circle behind front plate"
    );
    assert!(
        front
            .dimensions
            .iter()
            .any(|d| matches!(d, Dimension2D::Diameter { .. }))
    );

    // Non-overlapping view bounding boxes
    for i in 0..sheet.views.len() {
        for j in (i + 1)..sheet.views.len() {
            let a = &sheet.views[i];
            let b = &sheet.views[j];
            let overlap_x = a.bounds_min[0] < b.bounds_max[0] && a.bounds_max[0] > b.bounds_min[0];
            let overlap_y = a.bounds_min[1] < b.bounds_max[1] && a.bounds_max[1] > b.bounds_min[1];
            assert!(!(overlap_x && overlap_y), "views {i} and {j} overlap");
        }
    }

    let dxf = export_dxf_r12(&sheet).unwrap();
    assert!(!dxf.contains('\r'), "DXF must use LF line endings only");
    let doc = parse_dxf_r12(&dxf).unwrap();
    assert_eq!(doc.acad_version, "AC1009");
    assert!(
        doc.entities
            .iter()
            .any(|e| matches!(e, DxfEntity::Dimension { dim_type: 3, .. }))
    );
    let rt = verify_dxf_round_trip(&sheet, &dxf, 1e-5).unwrap();
    assert!(rt.max_coord_error_mm <= 1e-5);
}

#[test]
fn dxf_negative_controls_and_scratch_roundtrip_cleanup() {
    let mut asm = Assembly::new();
    asm.add_part(grounded_box(1, [0.0, 0.0, 0.0], [30.0, 20.0, 10.0]))
        .unwrap();
    let solved = solve_assembly(&asm, &SolverOptions::default()).unwrap();
    let sheet = generate_orthographic_drawing(&solved, &[ViewKind::Front], "Single").unwrap();
    let dxf = export_dxf_r12(&sheet).unwrap();

    // Missing EOF
    let no_eof = dxf.trim_end_matches("  0\nEOF\n");
    assert!(matches!(
        parse_dxf_r12(no_eof),
        Err(AsmError::DxfFormat { .. })
    ));

    // Wrong ACAD version
    let bad_ver = dxf.replace("AC1009", "AC1015");
    assert!(matches!(
        parse_dxf_r12(&bad_ver),
        Err(AsmError::DxfFormat { .. })
    ));

    // Safe scratch write/read with unique per-test filename and cleanup
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let cfg = AsmConfig::load_from_crate_dir(&crate_dir).unwrap();
    let scratch_root =
        discover_broadsword_scratch_dir(&crate_dir, cfg.max_root_search_levels).unwrap();
    let unique_name = format!("unit_test_{}.dxf", std::process::id());
    let written = write_scratch_artifact(
        &scratch_root,
        &cfg.artifact_subdir,
        &unique_name,
        dxf.as_bytes(),
        cfg.max_output_bytes,
    )
    .unwrap();
    let read_back = read_scratch_artifact(
        &scratch_root,
        &cfg.artifact_subdir,
        &unique_name,
        cfg.max_input_bytes,
    )
    .unwrap();
    let rt = verify_dxf_round_trip(&sheet, &read_back, cfg.length_tol_mm).unwrap();
    assert!(rt.max_coord_error_mm <= cfg.length_tol_mm);
    let _ = fs::remove_file(&written);

    // Unsafe path rejection
    assert!(matches!(
        write_scratch_artifact(&scratch_root, &cfg.artifact_subdir, "../escape.dxf", b"x", 1024),
        Err(AsmError::UnsafePath { .. })
    ));
    let _empty: BTreeMap<PartId, Se3> = BTreeMap::new();
}

#[test]
fn round_trip_requires_the_exported_millimetre_scale() {
    let mut asm = Assembly::new();
    asm.add_part(grounded_box(1, [0.0; 3], [25.4, 12.7, 6.35]))
        .unwrap();
    let solved = solve_assembly(&asm, &SolverOptions::default()).unwrap();
    let sheet = generate_orthographic_drawing(&solved, &[ViewKind::Front], "Scale").unwrap();
    let dxf = export_dxf_r12(&sheet).unwrap();
    let marker = "  9\n$INSUNITS\n 70\n4\n";
    assert_eq!(dxf.matches(marker).count(), 1);
    let report = verify_dxf_round_trip(&sheet, &dxf, 1e-9).unwrap();
    assert!(report.dimension_count >= 2);
    for replacement in [
        "  9\n$INSUNITS\n 70\n1\n",
        "  9\n$INSUNITS\n 70\n0\n",
        "  9\n$INSUNITS\n 70\n4\n 70\n1\n",
        "  9\n$INSUNITS\n 70\n1\n  9\n$INSUNITS\n 70\n4\n",
        "  9\n$INSUNITS\n  1\n4\n",
        "",
    ] {
        let changed = dxf.replace(marker, replacement);
        let err = verify_dxf_round_trip(&sheet, &changed, 1e-9).expect_err(replacement);
        assert!(err.to_string().contains("INSUNITS"), "{err}");
    }
}

#[test]
fn dimension_fields_cannot_be_silently_overwritten() {
    let mut asm = Assembly::new();
    asm.add_part(grounded_box(1, [0.0; 3], [20.0, 30.0, 40.0]))
        .unwrap();
    let solved = solve_assembly(&asm, &SolverOptions::default()).unwrap();
    let sheet = generate_orthographic_drawing(&solved, &[ViewKind::Front], "Datum").unwrap();
    let dxf = export_dxf_r12(&sheet).unwrap();
    verify_dxf_round_trip(&sheet, &dxf, 1e-9).unwrap();
    for code in [13, 23, 14, 24, 42] {
        let changed = dxf.replacen(
            "  0\nDIMENSION\n",
            &format!("  0\nDIMENSION\n{code:>3}\n9999\n"),
            1,
        );
        let err = verify_dxf_round_trip(&sheet, &changed, 1e-9).unwrap_err();
        assert!(err.to_string().contains("duplicate DIMENSION"), "{err}");
    }
}
