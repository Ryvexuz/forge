use std::collections::BTreeMap;
use std::f64::consts::{FRAC_PI_6, PI};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use assemblies_drawings::assembly::{
    Assembly, CoincidentAlignment, DistanceMode, LocalDatum, Mate, MateId, MateKind, PartId,
    PartShape, RigidPart,
};
use assemblies_drawings::config::{
    AsmConfig, discover_broadsword_scratch_dir, read_scratch_artifact, write_scratch_artifact,
};
use assemblies_drawings::drawing::{
    Dimension2D, EdgeVisibility, ViewKind, generate_orthographic_drawing,
};
use assemblies_drawings::dxf::{
    DxfEntity, export_dxf_r12, parse_dxf_r12, verify_dxf_round_trip,
};
use assemblies_drawings::error::AsmError;
use assemblies_drawings::math::{Mat3, Se3, Vec3};
use assemblies_drawings::solver::{SolverOptions, evaluate_mate_residuals, solve_assembly};

static FILE_SEQ: AtomicUsize = AtomicUsize::new(0);

struct ScratchFileGuard {
    path: PathBuf,
}

impl Drop for ScratchFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn unique_scratch_name(tag: &str, ext: &str) -> String {
    let seq = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("e2e_{tag}_{}_{seq}.{ext}", std::process::id())
}

fn assert_se3_orthonormal(pose: &Se3, label: &str) {
    pose.validate()
        .unwrap_or_else(|err| panic!("{label}: Se3::validate failed: {err}"));
    let r: &Mat3 = &pose.rotation;
    let mut max_orth_err = 0.0_f64;
    for i in 0..3 {
        for j in 0..3 {
            let dot = r[0][i] * r[0][j] + r[1][i] * r[1][j] + r[2][i] * r[2][j];
            let target = if i == j { 1.0 } else { 0.0 };
            max_orth_err = max_orth_err.max((dot - target).abs());
        }
    }
    assert!(
        max_orth_err < 1e-12,
        "{label}: R^T R - I inf-norm = {max_orth_err} >= 1e-12"
    );
    let det = r[0][0] * (r[1][1] * r[2][2] - r[1][2] * r[2][1])
        - r[0][1] * (r[1][0] * r[2][2] - r[1][2] * r[2][0])
        + r[0][2] * (r[1][0] * r[2][1] - r[1][1] * r[2][0]);
    assert!(
        (det - 1.0).abs() < 1e-12,
        "{label}: det(R) = {det} != 1.0"
    );
}

fn build_10_part_assembly() -> Assembly {
    let mut asm = Assembly::new();

    let box_part = |id: u64, name: &str, grounded: bool, pose: Se3, max: Vec3| RigidPart {
        id: PartId(id),
        name: name.to_string(),
        grounded,
        initial_pose: pose,
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max,
        },
    };
    let cyl_part =
        |id: u64, name: &str, pose: Se3, radius: f64, length: f64| RigidPart {
            id: PartId(id),
            name: name.to_string(),
            grounded: false,
            initial_pose: pose,
            shape: PartShape::Cylinder {
                origin: [0.0, 0.0, 0.0],
                axis: [0.0, 0.0, 1.0],
                radius,
                length,
            },
        };

    // 1. BasePlate (grounded)
    asm.add_part(box_part(
        1,
        "BasePlate",
        true,
        Se3::identity(),
        [200.0, 120.0, 20.0],
    ))
    .unwrap();

    // 2. LeftRail
    asm.add_part(box_part(
        2,
        "LeftRail",
        false,
        Se3::from_axis_angle([0.0, 0.0, 1.0], 0.25, [10.0, 5.0, 30.0]).unwrap(),
        [160.0, 20.0, 15.0],
    ))
    .unwrap();

    // 3. RightRail
    asm.add_part(box_part(
        3,
        "RightRail",
        false,
        Se3::from_axis_angle([0.0, 0.0, 1.0], -0.2, [28.0, 78.0, 24.0]).unwrap(),
        [160.0, 20.0, 15.0],
    ))
    .unwrap();

    // 4. Carriage
    asm.add_part(box_part(
        4,
        "Carriage",
        false,
        Se3::from_axis_angle([0.0, 1.0, 0.0], 0.15, [62.0, 20.0, 32.0]).unwrap(),
        [40.0, 90.0, 18.0],
    ))
    .unwrap();

    // 5. PivotPin
    asm.add_part(cyl_part(
        5,
        "PivotPin",
        Se3::from_axis_angle([1.0, 0.0, 0.0], 0.2, [85.0, 55.0, 58.0]).unwrap(),
        8.0,
        40.0,
    ))
    .unwrap();

    // 6. SwingArm
    asm.add_part(RigidPart {
        id: PartId(6),
        name: "SwingArm".to_string(),
        grounded: false,
        initial_pose: Se3::from_axis_angle([0.0, 0.0, 1.0], 0.1, [88.0, 58.0, 70.0]).unwrap(),
        shape: PartShape::Box {
            min: [0.0, -10.0, 0.0],
            max: [70.0, 10.0, 12.0],
        },
    })
    .unwrap();

    // 7. DriveShaft
    asm.add_part(cyl_part(
        7,
        "DriveShaft",
        Se3::from_axis_angle([0.0, 0.0, 1.0], 0.3, [135.0, 85.0, 80.0]).unwrap(),
        5.0,
        35.0,
    ))
    .unwrap();

    // 8. CollarA
    asm.add_part(cyl_part(
        8,
        "CollarA",
        Se3::from_axis_angle([0.0, 1.0, 0.0], 0.15, [130.0, 85.0, 95.0]).unwrap(),
        10.0,
        12.0,
    ))
    .unwrap();

    // 9. CollarB
    asm.add_part(cyl_part(
        9,
        "CollarB",
        Se3::from_axis_angle([0.0, 0.0, 1.0], -0.25, [85.0, 55.0, 62.0]).unwrap(),
        10.0,
        10.0,
    ))
    .unwrap();

    // 10. EndBracket
    asm.add_part(box_part(
        10,
        "EndBracket",
        false,
        Se3::from_axis_angle([0.0, 0.0, 1.0], 0.2, [172.0, 22.0, 25.0]).unwrap(),
        [20.0, 90.0, 30.0],
    ))
    .unwrap();

    let mut next_id = 1_u64;
    let mut push_mate = |a: u64, b: u64, kind: MateKind| {
        asm.add_mate(Mate {
            id: MateId(next_id),
            part_a: PartId(a),
            part_b: PartId(b),
            kind,
        })
        .unwrap();
        next_id += 1;
    };

    // Part 2 (LeftRail) -> BasePlate via Slider(Some(20.0)) [6 eqs]
    push_mate(
        1,
        2,
        MateKind::Slider {
            datum_a: LocalDatum::with_ref([0.0, 15.0, 20.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                .unwrap(),
            offset_mm: Some(20.0),
        },
    );

    // Part 3 (RightRail) -> BasePlate via Coincident(Opposed) + 3x Distance(PointToPoint) [6 eqs]
    push_mate(
        1,
        3,
        MateKind::Coincident {
            datum_a: LocalDatum::new([20.0, 85.0, 20.0], [0.0, 0.0, 1.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, -1.0]).unwrap(),
            alignment: CoincidentAlignment::Opposed,
        },
    );
    push_mate(
        1,
        3,
        MateKind::Distance {
            datum_a: LocalDatum::new([10.0, 85.0, 20.0], [1.0, 0.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    );
    push_mate(
        1,
        3,
        MateKind::Distance {
            datum_a: LocalDatum::new([20.0, 75.0, 20.0], [0.0, 1.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap(),
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    );
    push_mate(
        1,
        3,
        MateKind::Distance {
            datum_a: LocalDatum::new([120.0, 75.0, 20.0], [0.0, 1.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([100.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap(),
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    );

    // Part 4 (Carriage) -> LeftRail via Slider(None) + Distance(PointToPoint) [6 eqs]
    push_mate(
        2,
        4,
        MateKind::Slider {
            datum_a: LocalDatum::with_ref([0.0, 0.0, 15.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                .unwrap(),
            offset_mm: None,
        },
    );
    push_mate(
        2,
        4,
        MateKind::Distance {
            datum_a: LocalDatum::new([0.0, 0.0, 15.0], [1.0, 0.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
            distance_mm: 50.0,
            mode: DistanceMode::PointToPoint,
        },
    );

    // Part 5 (PivotPin) -> Carriage via Concentric + 2x Distance(PointToPoint) [6 eqs]
    push_mate(
        4,
        5,
        MateKind::Concentric {
            datum_a: LocalDatum::new([20.0, 45.0, 18.0], [0.0, 0.0, 1.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
        },
    );
    push_mate(
        4,
        5,
        MateKind::Distance {
            datum_a: LocalDatum::new([20.0, 45.0, 8.0], [0.0, 0.0, 1.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    );
    push_mate(
        4,
        5,
        MateKind::Distance {
            datum_a: LocalDatum::new([28.0, 35.0, 18.0], [0.0, 1.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([8.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap(),
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    );

    // Part 6 (SwingArm) -> PivotPin via Revolute(Some(30 deg)) [6 eqs]
    push_mate(
        5,
        6,
        MateKind::Revolute {
            datum_a: LocalDatum::with_ref([0.0, 0.0, 20.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            angle_rad: Some(FRAC_PI_6),
        },
    );

    // Part 7 (DriveShaft) -> SwingArm via Revolute(None) + Distance(PointToPoint) [6 eqs]
    push_mate(
        6,
        7,
        MateKind::Revolute {
            datum_a: LocalDatum::new([60.0, 0.0, 12.0], [0.0, 0.0, 1.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
            angle_rad: None,
        },
    );
    push_mate(
        6,
        7,
        MateKind::Distance {
            datum_a: LocalDatum::new([65.0, -10.0, 12.0], [0.0, 1.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([5.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap(),
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    );

    // Part 8 (CollarA) -> DriveShaft via Distance(PlaneOffset) + 3x Distance(PointToPoint) [6 eqs]
    push_mate(
        7,
        8,
        MateKind::Distance {
            datum_a: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
            distance_mm: 15.0,
            mode: DistanceMode::PlaneOffset,
        },
    );
    push_mate(
        7,
        8,
        MateKind::Distance {
            datum_a: LocalDatum::new([-10.0, 0.0, 15.0], [1.0, 0.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    );
    push_mate(
        7,
        8,
        MateKind::Distance {
            datum_a: LocalDatum::new([0.0, -10.0, 15.0], [0.0, 1.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap(),
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    );
    push_mate(
        7,
        8,
        MateKind::Distance {
            datum_a: LocalDatum::new([10.0, -10.0, 15.0], [0.0, 1.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([10.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap(),
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    );

    // Part 9 (CollarB) -> PivotPin via Concentric + 2x Distance(PointToPoint) [6 eqs]
    push_mate(
        5,
        9,
        MateKind::Concentric {
            datum_a: LocalDatum::new([0.0, 0.0, 5.0], [0.0, 0.0, 1.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
        },
    );
    push_mate(
        5,
        9,
        MateKind::Distance {
            datum_a: LocalDatum::new([0.0, 0.0, -3.0], [0.0, 0.0, 1.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
            distance_mm: 8.0,
            mode: DistanceMode::PointToPoint,
        },
    );
    push_mate(
        5,
        9,
        MateKind::Distance {
            datum_a: LocalDatum::new([10.0, -10.0, 5.0], [0.0, 1.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([10.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap(),
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    );

    // Part 10 (EndBracket) -> BasePlate via Coincident(Aligned) + 3x Distance(PointToPoint) [6 eqs]
    push_mate(
        1,
        10,
        MateKind::Coincident {
            datum_a: LocalDatum::new([180.0, 15.0, 20.0], [0.0, 0.0, 1.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
            alignment: CoincidentAlignment::Aligned,
        },
    );
    push_mate(
        1,
        10,
        MateKind::Distance {
            datum_a: LocalDatum::new([170.0, 15.0, 20.0], [1.0, 0.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    );
    push_mate(
        1,
        10,
        MateKind::Distance {
            datum_a: LocalDatum::new([180.0, 5.0, 20.0], [0.0, 1.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 1.0, 0.0]).unwrap(),
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    );
    push_mate(
        1,
        10,
        MateKind::Distance {
            datum_a: LocalDatum::new([170.0, 65.0, 20.0], [1.0, 0.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 50.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
            distance_mm: 10.0,
            mode: DistanceMode::PointToPoint,
        },
    );

    asm
}

#[test]
fn e2e_10_part_assembly_drawing_and_dxf_roundtrip() {
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cfg = AsmConfig::load_from_crate_dir(crate_dir).expect("broadsword.toml should load");
    cfg.validate().expect("config should validate");

    let asm = build_10_part_assembly();
    let opts = SolverOptions::default();
    let solved = solve_assembly(&asm, &opts).expect("10-part assembly should solve");

    assert_eq!(solved.parts.len(), 10);
    assert_eq!(solved.moving_dof_count, 54);
    assert_eq!(solved.equation_count, 54);
    assert!(
        solved.residual_inf <= 1e-6,
        "residual_inf={} exceeded 1e-6",
        solved.residual_inf
    );

    for (part_id, pose) in &solved.poses {
        assert_se3_orthonormal(pose, &format!("part {:?}", part_id));
    }

    // Independent mate residual verification
    let residuals = evaluate_mate_residuals(&asm, &solved.poses)
        .expect("residual evaluation should succeed");
    assert_eq!(residuals.len(), 54);
    let max_res = residuals
        .iter()
        .copied()
        .map(f64::abs)
        .fold(0.0_f64, f64::max);
    assert!(
        max_res <= 1e-6,
        "independent max residual {max_res} > 1e-6"
    );

    // Check SwingArm pose reflects exact 30-degree Revolute target
    let swing_pose = solved.poses.get(&PartId(6)).expect("SwingArm pose present");
    let swing_x_dir = swing_pose.transform_dir([1.0, 0.0, 0.0]);
    assert!((swing_x_dir[0] - FRAC_PI_6.cos()).abs() < 1e-5);
    assert!((swing_x_dir[1] - FRAC_PI_6.sin()).abs() < 1e-5);

    // Check BasePlate remained at identity
    let base_pose = solved.poses.get(&PartId(1)).expect("BasePlate pose present");
    assert_eq!(*base_pose, Se3::identity());

    // 3-view orthographic projection
    let sheet = generate_orthographic_drawing(
        &solved,
        &[ViewKind::Front, ViewKind::Top, ViewKind::Right],
        "10-Part Assembly E2E",
    )
    .expect("drawing generation should succeed");

    assert_eq!(sheet.views.len(), 3);
    assert!(sheet.views.iter().any(|v| v.kind == ViewKind::Front));
    assert!(sheet.views.iter().any(|v| v.kind == ViewKind::Top));
    assert!(sheet.views.iter().any(|v| v.kind == ViewKind::Right));

    let total_edges: usize = sheet.views.iter().map(|v| v.edges.len()).sum();
    let total_circles: usize = sheet.views.iter().map(|v| v.circles.len()).sum();
    let total_dims: usize = sheet.views.iter().map(|v| v.dimensions.len()).sum();
    assert!(total_edges > 0, "expected projected edges");
    assert!(total_circles > 0, "expected projected circles in Top view");
    assert!(total_dims >= 3, "expected linear and diameter dimensions");

    let has_visible = sheet
        .views
        .iter()
        .flat_map(|v| v.edges.iter())
        .any(|e| e.visibility == EdgeVisibility::Visible);
    let has_hidden = sheet
        .views
        .iter()
        .flat_map(|v| v.edges.iter())
        .any(|e| e.visibility == EdgeVisibility::Hidden);
    assert!(has_visible, "expected visible edges");
    assert!(has_hidden, "expected hidden occluded edges");

    let has_linear = sheet
        .views
        .iter()
        .flat_map(|v| v.dimensions.iter())
        .any(|d| matches!(d, Dimension2D::Linear { .. }));
    let has_diameter = sheet
        .views
        .iter()
        .flat_map(|v| v.dimensions.iter())
        .any(|d| matches!(d, Dimension2D::Diameter { .. }));
    assert!(has_linear && has_diameter, "expected both Linear and Diameter dimensions");

    // Verify non-overlapping view AABBs
    for i in 0..sheet.views.len() {
        for j in (i + 1)..sheet.views.len() {
            let a = &sheet.views[i];
            let b = &sheet.views[j];
            let sep_x = a.bounds_max[0] < b.bounds_min[0] || b.bounds_max[0] < a.bounds_min[0];
            let sep_y = a.bounds_max[1] < b.bounds_min[1] || b.bounds_max[1] < a.bounds_min[1];
            assert!(
                sep_x || sep_y,
                "views {:?} and {:?} AABBs overlap",
                a.kind,
                b.kind
            );
        }
    }

    // Export ASCII DXF R12 and round-trip through unique scratch file
    let dxf_text = export_dxf_r12(&sheet).expect("DXF R12 export should succeed");
    assert!(!dxf_text.contains('\r'), "DXF must use LF line endings");
    assert!(dxf_text.contains("AC1009"), "DXF must declare AC1009 (R12)");
    assert!(dxf_text.contains("EOF"), "DXF must terminate with EOF");

    let scratch_root = discover_broadsword_scratch_dir(crate_dir, 12)
        .expect("should discover broadsword scratch dir");
    let filename = unique_scratch_name("asm_roundtrip", "dxf");
    let written_path = write_scratch_artifact(
        &scratch_root,
        "node312-assemblies",
        &filename,
        dxf_text.as_bytes(),
        16 * 1024 * 1024,
    )
    .expect("scratch DXF write should succeed");
    let _guard = ScratchFileGuard { path: written_path };

    let disk_dxf = read_scratch_artifact(
        &scratch_root,
        "node312-assemblies",
        &filename,
        16 * 1024 * 1024,
    )
    .expect("scratch DXF read should succeed");

    let parsed = parse_dxf_r12(&disk_dxf).expect("independent DXF parser should succeed");
    assert_eq!(parsed.acad_version, "AC1009");
    assert!(!parsed.entities.is_empty());
    assert!(
        parsed
            .entities
            .iter()
            .any(|e| matches!(e, DxfEntity::Dimension { .. }))
    );

    let report = verify_dxf_round_trip(&sheet, &disk_dxf, 1e-5)
        .expect("DXF round-trip verification should succeed");
    assert!(
        report.max_coord_error_mm <= 1e-5,
        "max_coord_error_mm={} > 1e-5",
        report.max_coord_error_mm
    );
    assert_eq!(report.line_count, total_edges);
    assert_eq!(report.circle_count, total_circles);
    assert_eq!(report.dimension_count, total_dims);
}

/// Drive the rail, the carriage and the swing arm to one position.
fn drive(asm: &mut Assembly, rail_mm: f64, carriage_mm: f64, swing_rad: f64) {
    let mut driven = 0;
    for mate in &mut asm.mates {
        match (&mut mate.kind, mate.part_a.0, mate.part_b.0) {
            (MateKind::Slider { offset_mm, .. }, 1, 2) => *offset_mm = Some(rail_mm),
            (MateKind::Distance { distance_mm, .. }, 2, 4) => *distance_mm = carriage_mm,
            (MateKind::Revolute { angle_rad, .. }, 5, 6) => *angle_rad = Some(swing_rad),
            _ => continue,
        }
        driven += 1;
    }
    assert_eq!(driven, 3);
}

/// Every part's origin and turn about Z, worked out by hand from the mate
/// dimensions instead of the solver.
fn expected_poses(rail_mm: f64, carriage_mm: f64, swing_rad: f64) -> [(Vec3, f64); 10] {
    let rail = [rail_mm, 15.0, 20.0];
    let carriage = [rail[0] + carriage_mm, rail[1], rail[2] + 15.0];
    let pin = [carriage[0] + 20.0, carriage[1] + 45.0, carriage[2] + 18.0];
    let arm = [pin[0], pin[1], pin[2] + 20.0];
    let shaft = [
        arm[0] + 60.0 * swing_rad.cos(),
        arm[1] + 60.0 * swing_rad.sin(),
        arm[2] + 12.0,
    ];
    [
        ([0.0; 3], 0.0),
        (rail, 0.0),
        ([20.0, 85.0, 20.0], 0.0),
        (carriage, 0.0),
        (pin, 0.0),
        (arm, swing_rad),
        (shaft, swing_rad),
        ([shaft[0], shaft[1], shaft[2] + 15.0], swing_rad),
        ([pin[0], pin[1], pin[2] + 5.0], 0.0),
        ([180.0, 15.0, 20.0], 0.0),
    ]
}

/// Move the mechanism as a user drags it: each solve starts from the last
/// pose. Every part must follow its mates all the way out and back, and the
/// DXF drawn at a stop must show the parts where they are at that stop.
#[test]
fn ten_parts_follow_their_mates_through_a_full_stroke_and_redraw() {
    const STEPS: usize = 48;
    let opts = SolverOptions::default();
    let mut asm = build_10_part_assembly();
    // Point-to-point distances also hold for a mirrored part, 11 degrees away
    // on the right rail. The solver keeps the side a part starts on, so place
    // every part roughly where it belongs, as a user would.
    for (part, (origin, turn)) in asm
        .parts
        .iter_mut()
        .zip(expected_poses(20.0, 50.0, FRAC_PI_6))
        .skip(1)
    {
        let placed = Se3::from_axis_angle([0.0, 0.0, 1.0], turn, origin).unwrap();
        let off = Se3::from_axis_angle([1.0, -2.0, 2.0], 0.03, [1.0, -1.5, 0.8]).unwrap();
        part.initial_pose = placed.compose(&off);
    }
    let mut drawings = Vec::new();
    let mut worst = 0.0_f64;
    let mut most_iterations = 0;
    // Out over the first half and back to the start over the second.
    for step in 0..=2 * STEPS {
        let t = (step as f64 / STEPS as f64 * PI).cos().mul_add(-0.5, 0.5);
        let (rail, carriage) = (20.0 - 15.0 * t, 50.0 + 65.0 * t);
        let swing = FRAC_PI_6 - 200.0_f64.to_radians() * t;
        drive(&mut asm, rail, carriage, swing);
        let solved = solve_assembly(&asm, &opts)
            .unwrap_or_else(|e| panic!("step {step} of the stroke: {e:?}"));
        most_iterations = most_iterations.max(solved.iterations);
        assert_eq!(solved.poses.len(), 10);
        for (i, (origin, turn)) in expected_poses(rail, carriage, swing).into_iter().enumerate() {
            let pose = &solved.poses[&PartId(i as u64 + 1)];
            assert_se3_orthonormal(pose, &format!("step {step} part {}", i + 1));
            // Compare a full frame, so a flipped or twisted part also fails.
            for (local, turned) in [
                ([0.0; 3], [0.0; 3]),
                ([1.0, 0.0, 0.0], [turn.cos(), turn.sin(), 0.0]),
                ([0.0, 0.0, 1.0], [0.0, 0.0, 1.0]),
            ] {
                let actual = pose.transform_point(local);
                for axis in 0..3 {
                    let error = (actual[axis] - origin[axis] - turned[axis]).abs();
                    worst = worst.max(error);
                    assert!(
                        error < 1e-4,
                        "step {step} part {} is {error} mm away on axis {axis}: {actual:?}",
                        i + 1
                    );
                }
            }
        }
        if step % (STEPS / 4) == 0 {
            let sheet = generate_orthographic_drawing(
                &solved,
                &[ViewKind::Front, ViewKind::Top, ViewKind::Right],
                "Stroke",
            )
            .unwrap();
            let text = export_dxf_r12(&sheet).unwrap();
            verify_dxf_round_trip(&sheet, &text, 1e-5).unwrap();
            check_drawn_position(&sheet, &text, rail, carriage, swing);
            drawings.push(text);
        }
        for part in &mut asm.parts {
            part.initial_pose = solved.poses[&part.id];
        }
    }
    println!("stroke worst error {worst:.3e} mm, at most {most_iterations} iterations");
    assert_eq!(drawings.len(), 9);
    for pair in drawings.windows(2) {
        assert_ne!(pair[0], pair[1], "the drawing did not follow the motion");
    }
}

/// The plan view, read from the DXF text alone, has the shaft collar where
/// the arm carries it, measured from the fixed base plate.
fn check_drawn_position(
    sheet: &assemblies_drawings::drawing::DrawingSheet,
    dxf: &str,
    rail: f64,
    carriage: f64,
    swing: f64,
) {
    let entities = parse_dxf_r12(dxf).unwrap().entities;
    let expected = expected_poses(rail, carriage, swing);
    // The sheet can only shift a view. The base plate starts at the origin,
    // so the shift is where the plan puts its corner.
    let plan = sheet.views.iter().find(|v| v.kind == ViewKind::Top).unwrap();
    let corner = plan
        .edges
        .iter()
        .filter(|e| e.part_id == PartId(1))
        .flat_map(|e| [e.start, e.end])
        .fold([f64::INFINITY; 2], |m, p| [m[0].min(p[0]), m[1].min(p[1])]);
    let drawn = |x: f64, y: f64, r: f64| {
        entities.iter().any(|e| {
            matches!(e, DxfEntity::Circle { cx, cy, radius, .. }
                if (cx - corner[0] - x).abs() < 1e-4
                    && (cy - corner[1] - y).abs() < 1e-4
                    && (radius - r).abs() < 1e-6)
        })
    };
    let collar = expected[7].0;
    assert!(
        drawn(collar[0], collar[1], 10.0),
        "no collar at {collar:?} in the plan for rail {rail}, carriage {carriage}, swing {swing}"
    );
    assert!(!drawn(collar[0] + 1.0, collar[1], 10.0));
    // The rail's long edge moves with its slider.
    let edge = expected[1].0;
    assert!(
        entities.iter().any(|e| {
            matches!(e, DxfEntity::Line { x1, y1, x2, y2, .. }
                if [(x1, y1), (x2, y2)].iter().any(|(x, y)| {
                    (*x - corner[0] - edge[0]).abs() < 1e-4
                        && (*y - corner[1] - edge[1]).abs() < 1e-4
                }))
        }),
        "no rail corner at {edge:?} in the plan"
    );
}

#[test]
fn negative_control_rejects_over_constrained_structural_and_redundant_mates() {
    let opts = SolverOptions::default();

    // Case A: m > moving_dof_count (7 > 6)
    let mut asm_excess = Assembly::new();
    asm_excess
        .add_part(RigidPart {
            id: PartId(1),
            name: "Ground".to_string(),
            grounded: true,
            initial_pose: Se3::identity(),
            shape: PartShape::Box {
                min: [0.0, 0.0, 0.0],
                max: [50.0, 50.0, 10.0],
            },
        })
        .unwrap();
    asm_excess
        .add_part(RigidPart {
            id: PartId(2),
            name: "Mover".to_string(),
            grounded: false,
            initial_pose: Se3::identity(),
            shape: PartShape::Box {
                min: [0.0, 0.0, 0.0],
                max: [20.0, 20.0, 10.0],
            },
        })
        .unwrap();
    asm_excess
        .add_mate(Mate {
            id: MateId(1),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Slider {
                datum_a: LocalDatum::with_ref([0.0, 0.0, 10.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                    .unwrap(),
                datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                    .unwrap(),
                offset_mm: Some(5.0),
            },
        })
        .unwrap();
    asm_excess
        .add_mate(Mate {
            id: MateId(2),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Distance {
                datum_a: LocalDatum::new([0.0, 0.0, 10.0], [1.0, 0.0, 0.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
                distance_mm: 5.0,
                mode: DistanceMode::PointToPoint,
            },
        })
        .unwrap();
    let err = solve_assembly(&asm_excess, &opts).expect_err("7 eqs on 6 DOFs must fail");
    assert!(
        matches!(err, AsmError::OverConstrained { .. }),
        "expected OverConstrained, got {err:?}"
    );

    // Case B: m == moving_dof_count (6 == 6) but rank-deficient redundant mates
    let mut asm_redundant = Assembly::new();
    asm_redundant.add_part(asm_excess.parts[0].clone()).unwrap();
    asm_redundant.add_part(asm_excess.parts[1].clone()).unwrap();
    asm_redundant
        .add_mate(Mate {
            id: MateId(10),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Coincident {
                datum_a: LocalDatum::new([0.0, 0.0, 10.0], [0.0, 0.0, 1.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
                alignment: CoincidentAlignment::Aligned,
            },
        })
        .unwrap();
    asm_redundant
        .add_mate(Mate {
            id: MateId(11),
            part_a: PartId(1),
            part_b: PartId(2),
            kind: MateKind::Distance {
                datum_a: LocalDatum::new([0.0, 0.0, 10.0], [0.0, 0.0, 1.0]).unwrap(),
                datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
                distance_mm: 0.0,
                mode: DistanceMode::PlaneOffset,
            },
        })
        .unwrap();
    let err2 = solve_assembly(&asm_redundant, &opts)
        .expect_err("rank-deficient redundant mates must fail");
    assert!(
        matches!(err2, AsmError::OverConstrained { .. }),
        "expected OverConstrained, got {err2:?}"
    );
}

#[test]
fn negative_control_rejects_unsolvable_conflicting_mates() {
    let mut asm = Assembly::new();
    asm.add_part(RigidPart {
        id: PartId(1),
        name: "Ground".to_string(),
        grounded: true,
        initial_pose: Se3::identity(),
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [50.0, 50.0, 10.0],
        },
    })
    .unwrap();
    asm.add_part(RigidPart {
        id: PartId(2),
        name: "Mover".to_string(),
        grounded: false,
        initial_pose: Se3::from_translation([0.0, 0.0, 10.0]),
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [20.0, 20.0, 10.0],
        },
    })
    .unwrap();

    // Revolute fixes mover origin at [0, 0, 10] and Z axis = [0, 0, 1],
    // while PointToPoint demands point [10, 0, 0] on mover be 50 mm from [10, 0, 10] on ground
    // (max geometrically possible distance is 20 mm -> unsolvable conflict!).
    asm.add_mate(Mate {
        id: MateId(1),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Revolute {
            datum_a: LocalDatum::new([0.0, 0.0, 10.0], [0.0, 0.0, 1.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
            angle_rad: None,
        },
    })
    .unwrap();
    asm.add_mate(Mate {
        id: MateId(2),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([10.0, 0.0, 10.0], [1.0, 0.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([10.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
            distance_mm: 50.0,
            mode: DistanceMode::PointToPoint,
        },
    })
    .unwrap();

    let err = solve_assembly(&asm, &SolverOptions::default())
        .expect_err("conflicting mates must fail");
    assert!(
        matches!(err, AsmError::Unsolvable { .. }),
        "expected Unsolvable, got {err:?}"
    );
}

#[test]
fn negative_control_rejects_under_constrained_component_and_invalid_inputs() {
    let mut asm = Assembly::new();
    asm.add_part(RigidPart {
        id: PartId(1),
        name: "FloatingA".to_string(),
        grounded: false,
        initial_pose: Se3::identity(),
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [10.0, 10.0, 10.0],
        },
    })
    .unwrap();
    asm.add_part(RigidPart {
        id: PartId(2),
        name: "FloatingB".to_string(),
        grounded: false,
        initial_pose: Se3::identity(),
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [10.0, 10.0, 10.0],
        },
    })
    .unwrap();

    // Self-mate must be rejected
    let self_mate_err = asm.add_mate(Mate {
        id: MateId(1),
        part_a: PartId(1),
        part_b: PartId(1),
        kind: MateKind::Concentric {
            datum_a: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
        },
    });
    assert!(matches!(self_mate_err, Err(AsmError::InvalidInput { .. })));

    // Zero distance PointToPoint must be rejected
    let zero_dist_err = asm.add_mate(Mate {
        id: MateId(2),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Distance {
            datum_a: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap(),
            distance_mm: 0.0,
            mode: DistanceMode::PointToPoint,
        },
    });
    assert!(matches!(zero_dist_err, Err(AsmError::InvalidInput { .. })));

    // Revolute with angle_rad: Some(_) missing ref_dir must be rejected
    let missing_ref_err = asm.add_mate(Mate {
        id: MateId(3),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Revolute {
            datum_a: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
            datum_b: LocalDatum::new([0.0, 0.0, 0.0], [0.0, 0.0, 1.0]).unwrap(),
            angle_rad: Some(0.5),
        },
    });
    assert!(matches!(missing_ref_err, Err(AsmError::InvalidInput { .. })));

    // Valid mate between two ungrounded parts -> UnderConstrainedComponent
    asm.add_mate(Mate {
        id: MateId(4),
        part_a: PartId(1),
        part_b: PartId(2),
        kind: MateKind::Revolute {
            datum_a: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            angle_rad: Some(0.0),
        },
    })
    .unwrap();

    let err = solve_assembly(&asm, &SolverOptions::default())
        .expect_err("component with zero grounded parts must fail");
    assert!(
        matches!(err, AsmError::UnderConstrainedComponent { .. }),
        "expected UnderConstrainedComponent, got {err:?}"
    );
}

#[test]
fn negative_control_rejects_corrupt_dxf_and_roundtrip_mismatch() {
    let mut asm = Assembly::new();
    asm.add_part(RigidPart {
        id: PartId(1),
        name: "Block".to_string(),
        grounded: true,
        initial_pose: Se3::identity(),
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [40.0, 30.0, 20.0],
        },
    })
    .unwrap();
    let solved = solve_assembly(&asm, &SolverOptions::default()).unwrap();
    assert!(evaluate_mate_residuals(&asm, &solved.poses).unwrap().is_empty());
    let sheet = generate_orthographic_drawing(&solved, &[ViewKind::Front], "Block").unwrap();
    let dxf_text = export_dxf_r12(&sheet).unwrap();

    // Truncated DXF must fail parser
    let half = dxf_text.len() / 2;
    let truncated = &dxf_text[..half];
    let parse_err = parse_dxf_r12(truncated).expect_err("truncated DXF must fail");
    assert!(
        matches!(parse_err, AsmError::DxfFormat { .. }),
        "expected DxfFormat, got {parse_err:?}"
    );

    // Corrupted coordinate inside valid DXF structure must fail round-trip
    let doc = parse_dxf_r12(&dxf_text).unwrap();
    let first_line_x1 = doc
        .entities
        .iter()
        .find_map(|e| match e {
            DxfEntity::Line { x1, .. } => Some(*x1),
            _ => None,
        })
        .expect("at least one LINE entity");
    let needle = format!(" 10\n{first_line_x1}");
    let mut tampered = dxf_text.clone();
    if let Some(pos) = tampered.find(&needle) {
        let replacement = format!(" 10\n{}", first_line_x1 + 2.5);
        tampered.replace_range(pos..pos + needle.len(), &replacement);
    } else {
        // Fallback: tamper with first group code 10 line value
        let mut lines: Vec<String> = tampered.lines().map(ToString::to_string).collect();
        let mut replaced = false;
        for idx in 0..lines.len().saturating_sub(1) {
            if lines[idx].trim() == "10"
                && let Ok(v) = lines[idx + 1].trim().parse::<f64>()
            {
                lines[idx + 1] = format!("{:.6}", v + 2.5);
                replaced = true;
                break;
            }
        }
        assert!(replaced, "should locate a coordinate to tamper");
        tampered = lines.join("\n") + "\n";
    }

    let rt_err = verify_dxf_round_trip(&sheet, &tampered, 1e-5)
        .expect_err("tampered DXF must fail round-trip");
    assert!(
        matches!(rt_err, AsmError::RoundTripMismatch { .. }),
        "expected RoundTripMismatch, got {rt_err:?}"
    );

    // Unused BTreeMap sanity check for config strict TOML rejection
    let crate_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let raw_toml = fs::read_to_string(crate_dir.join("broadsword.toml")).unwrap();
    let crlf_toml = raw_toml.replace('\n', "\r\n");
    assert!(matches!(
        AsmConfig::parse_strict_toml(&crlf_toml),
        Err(AsmError::InvalidSettings { .. })
    ));
    let _empty_poses: BTreeMap<PartId, Se3> = BTreeMap::new();
}
