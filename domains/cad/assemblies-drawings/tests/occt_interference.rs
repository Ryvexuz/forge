use std::collections::BTreeMap;
use std::f64::consts::{FRAC_PI_2, PI};

use assemblies_drawings::{
    AsmError, Assembly, InterferenceOptions, LocalDatum, Mate, MateId, MateKind, PartId, PartShape,
    RigidPart, Se3, SolvedAssembly, SolverOptions, Vec3, check_occt_assembly_interference,
    solve_assembly,
};
use brep_kernel::occt_native::{OcctShape, StepWriteSchema, StepWriteUnit, occt_version};

const X: Vec3 = [1.0, 0.0, 0.0];
const Y: Vec3 = [0.0, 1.0, 0.0];
const Z: Vec3 = [0.0, 0.0, 1.0];

#[test]
fn native_occt_8_0_is_loaded() {
    let version = occt_version().expect("load the staged OCCT bridge");
    assert_eq!((version.major, version.minor), (8, 0), "{version:?}");
}

fn assert_bounds(actual: Vec3, expected: Vec3) {
    for (a, b) in actual.into_iter().zip(expected) {
        assert!(
            (a - b).abs() < 1e-7,
            "got {actual:?}, expected {expected:?}"
        );
    }
}

fn assert_volume(actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() < 1e-3,
        "got {actual}, expected {expected} mm³"
    );
}

const DEPTH: f64 = 10.0;
const WIDTH: f64 = 12.0;
const HEIGHT: f64 = 8.0;

fn box_part(id: u64, x: f64) -> RigidPart {
    RigidPart {
        id: PartId(id),
        name: format!("Box {id}"),
        grounded: true,
        initial_pose: Se3::from_translation([x, 0.0, 0.0]),
        shape: PartShape::Box {
            min: [0.0; 3],
            max: [DEPTH, WIDTH, HEIGHT],
        },
    }
}

fn mated_boxes(penetration: f64) -> SolvedAssembly {
    let mut assembly = Assembly::new();
    assembly.add_part(box_part(2, 0.0)).unwrap();
    let mut moving = box_part(1, 5.0);
    moving.grounded = false;
    assembly.add_part(moving).unwrap();
    // Lock the moving box's left datum to the specified plane in the fixed box.
    let target = [DEPTH - penetration, 0.0, 0.0];
    assembly
        .add_mate(Mate {
            id: MateId(1),
            part_a: PartId(2),
            part_b: PartId(1),
            kind: MateKind::Revolute {
                datum_a: LocalDatum::with_ref(target, X, Y).unwrap(),
                datum_b: LocalDatum::with_ref([0.0; 3], X, Y).unwrap(),
                angle_rad: Some(0.0),
            },
        })
        .unwrap();
    let solved = solve_assembly(&assembly, &SolverOptions::default()).unwrap();
    assert!(solved.iterations > 0);
    assert_bounds(solved.poses[&PartId(1)].translation, target);
    solved
}

#[test]
fn flush_mated_boxes_touch_without_solid_overlap() {
    let solid = OcctShape::box_mm(DEPTH, WIDTH, HEIGHT).unwrap();
    let shapes = BTreeMap::from([(PartId(1), &solid), (PartId(2), &solid)]);
    let report = check_occt_assembly_interference(
        &mated_boxes(0.0),
        &shapes,
        &InterferenceOptions::default(),
    )
    .unwrap();
    assert_eq!(report.candidate_pairs, 1);
    assert!(report.clashes.is_empty());
}

#[test]
fn fully_contained_box_reports_its_entire_volume() {
    let outer = OcctShape::box_mm(DEPTH, WIDTH, HEIGHT).unwrap();
    let inner = OcctShape::box_at_mm([1.0; 3], [2.0, 3.0, 4.0]).unwrap();
    let shapes = BTreeMap::from([(PartId(1), &inner), (PartId(2), &outer)]);
    let report =
        check_occt_assembly_interference(&mated_boxes(6.0), &shapes, &Default::default()).unwrap();
    assert_eq!(report.clashes.len(), 1);
    let clash = &report.clashes[0];
    assert_volume(clash.overlap_volume_mm3, 24.0);
    assert_bounds(clash.bbox_min, [5.0, 1.0, 1.0]);
    assert_bounds(clash.bbox_max, [7.0, 4.0, 5.0]);
}

#[test]
fn non_solid_geometry_is_an_error_naming_the_part() {
    let solid = OcctShape::box_mm(DEPTH, WIDTH, HEIGHT).unwrap();
    let solved = mated_boxes(2.5);
    let reject = |shape: &OcctShape| {
        let shapes = BTreeMap::from([(PartId(1), shape), (PartId(2), &solid)]);
        let err = check_occt_assembly_interference(&solved, &shapes, &Default::default())
            .expect_err("invalid part geometry must not produce a clash report");
        assert!(matches!(err, AsmError::DegenerateGeometry { .. }), "{err}");
        assert!(err.to_string().contains("PartId(1)"), "{err}");
        assert!(err.to_string().contains("closed solid"), "{err}");
    };

    // Reuse the STEP box's faces and points. Expose five faces as a surface
    // model so the reader preserves the open shell, even alongside a solid.
    let step = include_str!("../../brep-kernel/tests/fixtures/box-mm.step");
    for (items, solids, faces, edges) in [
        ("#77", 0, 1, 4),         // single face
        ("#128", 0, 5, 12),       // open shell
        ("#130", 0, 0, 1),        // polyline
        ("#124,#128", 1, 11, 24), // solid plus open shell
    ] {
        let input = step.replace(
            "ADVANCED_BREP_SHAPE_REPRESENTATION('',(#124,#17),#13);",
            &format!(
                "SHAPE_REPRESENTATION('',({items},#17),#13);
                 #127=OPEN_SHELL('',(#77,#86,#95,#104,#113));
                 #128=SHELL_BASED_SURFACE_MODEL('',(#127));
                 #129=POLYLINE('',(#18,#20,#22));
                 #130=GEOMETRIC_CURVE_SET('',(#129));"
            ),
        );
        let shape = OcctShape::from_step_bytes(input.as_bytes(), false)
            .unwrap()
            .shape;
        let counts = shape.counts().unwrap();
        assert_eq!(
            (counts.solids, counts.faces, counts.edges),
            (solids, faces, edges)
        );
        assert!(!counts.is_closed_solid);
        reject(&shape);
    }
    let empty = solid.cut(&solid, false).unwrap();
    assert_eq!(empty.counts().unwrap().solids, 0);
    reject(&empty);
}

#[test]
fn penetrating_boxes_have_exact_world_bounds_and_strict_volume_cutoff() {
    let solid = OcctShape::box_mm(DEPTH, WIDTH, HEIGHT).unwrap();
    let shapes = BTreeMap::from([(PartId(1), &solid), (PartId(2), &solid)]);
    let solved = mated_boxes(2.5);
    let mut options = InterferenceOptions {
        aabb_pad_mm: 0.5,
        ..Default::default()
    };
    let report = check_occt_assembly_interference(&solved, &shapes, &options).unwrap();
    assert_eq!(report.clashes.len(), 1);
    let clash = &report.clashes[0];
    assert_eq!((clash.part_a, clash.part_b), (PartId(1), PartId(2)));
    assert_volume(clash.overlap_volume_mm3, WIDTH * HEIGHT * 2.5);
    assert_bounds(clash.bbox_min, [DEPTH - 2.5, 0.0, 0.0]);
    assert_bounds(clash.bbox_max, [DEPTH, WIDTH, HEIGHT]);
    assert!(clash.overlap_shape.is_none());

    options.min_overlap_volume_mm3 = clash.overlap_volume_mm3;
    let filtered = check_occt_assembly_interference(&solved, &shapes, &options).unwrap();
    assert!(filtered.clashes.is_empty());
}

#[test]
fn rotated_pins_in_a_blind_bore_check_clearance_and_export_exact_clashes() {
    let blank = OcctShape::box_at_mm([0.0, -8.0, -8.0], [10.0, 16.0, 16.0]).unwrap();
    let bore_radius = 3.0;
    let bore_depth = 6.0;
    let drill = OcctShape::cylinder_mm([-1.0, 0.0, 0.0], X, bore_radius, bore_depth + 1.0).unwrap();
    let block = blank.cut(&drill, false).unwrap();
    let origin = [8.0, 11.0, 13.0];
    let fixed = RigidPart {
        id: PartId(1),
        name: "Bored block".into(),
        grounded: true,
        initial_pose: Se3::from_translation(origin),
        shape: PartShape::from_occt_shape(&block, &Default::default()).unwrap(),
    };
    let options = InterferenceOptions {
        retain_overlap_shapes: true,
        run_parallel: true,
        ..Default::default()
    };
    // Each rotation takes the pin's local +Z into world +X.
    for (axis, angle) in [
        (Y, FRAC_PI_2),
        ([-1.0, 1.0, -1.0], 2.0 * PI / 3.0),
        ([1.0, 0.0, 1.0], PI),
    ] {
        let pose = Se3::from_axis_angle(axis, angle, origin).unwrap();
        for (radius, length) in [(2.0, 5.0), (2.0, 8.5), (5.0, 5.0)] {
            let pin = OcctShape::cylinder_mm([0.0; 3], Z, radius, length).unwrap();
            let mut assembly = Assembly::new();
            assembly.add_part(fixed.clone()).unwrap();
            assembly
                .add_part(RigidPart {
                    id: PartId(2),
                    name: "Pin".into(),
                    grounded: true,
                    initial_pose: pose,
                    shape: PartShape::Cylinder {
                        origin: [0.0; 3],
                        axis: Z,
                        radius,
                        length,
                    },
                })
                .unwrap();
            let solved = solve_assembly(&assembly, &SolverOptions::default()).unwrap();
            let shapes = BTreeMap::from([(PartId(1), &block), (PartId(2), &pin)]);
            let report = check_occt_assembly_interference(&solved, &shapes, &options).unwrap();
            assert_eq!(report.candidate_pairs, 1);
            if radius < bore_radius && length < bore_depth {
                assert!(report.clashes.is_empty());
                continue;
            }
            // An overlong pin bottoms out in a full cylinder. A wider pin
            // interferes in an annulus along its entire inserted length.
            let (start, volume) = if length > bore_depth {
                (bore_depth, PI * radius * radius * (length - bore_depth))
            } else {
                (
                    0.0,
                    PI * (radius * radius - bore_radius * bore_radius) * length,
                )
            };
            assert_eq!(report.clashes.len(), 1);
            let clash = &report.clashes[0];
            assert_volume(clash.overlap_volume_mm3, volume);
            let [x, y, z] = origin;
            assert_bounds(clash.bbox_min, [x + start, y - radius, z - radius]);
            assert_bounds(clash.bbox_max, [x + length, y + radius, z + radius]);
            let overlap = clash
                .overlap_shape
                .as_ref()
                .expect("retained OCCT intersection");
            let step = overlap
                .to_step_bytes(StepWriteSchema::Ap242Dis, StepWriteUnit::Mm)
                .unwrap();
            let restored = OcctShape::from_step_bytes(&step, true).unwrap().shape;
            assert_eq!(restored.counts().unwrap().solids, 1);
            let props = restored.mass_properties().unwrap();
            assert_volume(props.volume_mm3, volume);
            assert_bounds(props.bbox_min, clash.bbox_min);
            assert_bounds(props.bbox_max, clash.bbox_max);
        }
    }
}

#[test]
fn broadphase_padding_only_changes_candidates_and_pairs_are_sorted() {
    let solid = OcctShape::box_mm(DEPTH, WIDTH, HEIGHT).unwrap();
    let mut assembly = Assembly::new();
    let mut shapes = BTreeMap::new();
    for (id, x) in [(4, 16.0), (3, 3.0), (1, 0.0), (2, 5.0)] {
        assembly.add_part(box_part(id, x)).unwrap();
        shapes.insert(PartId(id), &solid);
    }
    let solved = solve_assembly(&assembly, &SolverOptions::default()).unwrap();
    for (pad, candidates) in [(0.0, 3), (0.5, 4)] {
        let options = InterferenceOptions {
            aabb_pad_mm: pad,
            ..Default::default()
        };
        let report = check_occt_assembly_interference(&solved, &shapes, &options).unwrap();
        assert_eq!(report.candidate_pairs, candidates);
        let pairs: Vec<_> = report
            .clashes
            .iter()
            .map(|c| (c.part_a.0, c.part_b.0))
            .collect();
        assert_eq!(pairs, [(1, 2), (1, 3), (2, 3)]);
    }
}

#[test]
fn invalid_thresholds_missing_geometry_and_invalid_poses_are_errors() {
    let mut solved = mated_boxes(0.0);
    let solid = OcctShape::box_mm(DEPTH, WIDTH, HEIGHT).unwrap();
    let mut shapes = BTreeMap::from([(PartId(1), &solid), (PartId(2), &solid)]);
    let options = InterferenceOptions::default();
    for value in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        for invalid in [
            InterferenceOptions {
                min_overlap_volume_mm3: value,
                ..options
            },
            InterferenceOptions {
                aabb_pad_mm: value,
                ..options
            },
        ] {
            assert!(matches!(
                check_occt_assembly_interference(&solved, &shapes, &invalid),
                Err(AsmError::InvalidInput { .. } | AsmError::NonFinite { .. })
            ));
        }
    }
    shapes.remove(&PartId(2));
    assert!(matches!(
        check_occt_assembly_interference(&solved, &shapes, &options),
        Err(AsmError::InvalidInput { .. })
    ));
    shapes.insert(PartId(2), &solid);
    solved
        .poses
        .insert(PartId(2), Se3::from_translation([f64::INFINITY; 3]));
    assert!(matches!(
        check_occt_assembly_interference(&solved, &shapes, &options),
        Err(AsmError::NonFinite { .. })
    ));
    solved.poses.insert(PartId(2), Se3::identity());
    for rotation in [
        [[-1.0, 0.0, 0.0], Y, Z],
        [[1.0, 0.1, 0.0], Y, Z],
        [[f64::NAN, 0.0, 0.0], Y, Z],
    ] {
        solved.poses.get_mut(&PartId(2)).unwrap().rotation = rotation;
        assert!(matches!(
            check_occt_assembly_interference(&solved, &shapes, &options),
            Err(AsmError::DegenerateGeometry { .. } | AsmError::NonFinite { .. })
        ));
    }
}
