use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::{FRAC_PI_6, PI};

use assemblies_drawings::{
    AsmError, Assembly, BOM_CSV_HEADERS, BillOfMaterials, BomGrouping, BomPartMetadata,
    BrepMeshData, Dimension2D, DrawingSheet, DxfEntity, EdgeVisibility, LocalDatum, Mate, MateId,
    MateKind, PartId, PartShape, ProjectedArc2D, ProjectionStandard, RigidPart, Se3,
    SheetFrameOptions, SheetStandard, SolvedAssembly, SolverOptions, TitleBlockMetadata, Vec2,
    Vec3, ViewKind, compose_framed_drawing, export_dxf_r12, export_framed_dxf_r12,
    generate_orthographic_drawing, parse_dxf_r12, part_shape_envelope_mm,
    part_shape_geometry_metrics, part_shape_kind, part_shape_volume_mm3, solve_assembly,
    verify_dxf_round_trip, verify_framed_dxf_round_trip,
};

fn assert_approx(actual: f64, expected: f64, tol: f64, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: expected {expected:.12}, got {actual:.12} (diff = {:.3e} > tol {tol:.3e})",
        (actual - expected).abs()
    );
}

/// Build a closed triangulated right triangular prism translated by `origin`:
/// base right triangle in XY with legs `dx`, `dy`, extruded along +Z by `dz`.
/// Exact volume = 0.5 * dx * dy * dz; exact AABB envelope = [dx, dy, dz].
fn make_prism_mesh(origin: Vec3, dx: f64, dy: f64, dz: f64, invert_winding: bool) -> BrepMeshData {
    let [ox, oy, oz] = origin;
    let vertices = vec![
        [ox, oy, oz],           // 0: bottom-origin
        [ox + dx, oy, oz],      // 1: bottom-x
        [ox, oy + dy, oz],      // 2: bottom-y
        [ox, oy, oz + dz],      // 3: top-origin
        [ox + dx, oy, oz + dz], // 4: top-x
        [ox, oy + dy, oz + dz], // 5: top-y
    ];
    let mut triangles = vec![
        // Bottom cap (normal -Z)
        [0, 2, 1],
        // Top cap (normal +Z)
        [3, 4, 5],
        // XZ face (y = oy, normal -Y)
        [0, 1, 4],
        [0, 4, 3],
        // YZ face (x = ox, normal -X)
        [0, 3, 5],
        [0, 5, 2],
        // Hypotenuse face (normal +X,+Y)
        [1, 2, 5],
        [1, 5, 4],
    ];
    if invert_winding {
        for tri in &mut triangles {
            tri.swap(1, 2);
        }
    }
    BrepMeshData::from_mesh(vertices, triangles).expect("valid prism mesh")
}

/// Build a closed triangulated tetrahedron with orthogonal edges `(a, b, c)` at `origin`.
/// Exact volume = (a * b * c) / 6.0; exact AABB envelope = [a, b, c].
fn make_tetrahedron_mesh(origin: Vec3, a: f64, b: f64, c: f64) -> BrepMeshData {
    let [ox, oy, oz] = origin;
    let vertices = vec![
        [ox, oy, oz],
        [ox + a, oy, oz],
        [ox, oy + b, oz],
        [ox, oy, oz + c],
    ];
    let triangles = vec![[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]];
    BrepMeshData::from_mesh(vertices, triangles).expect("valid tetrahedron mesh")
}

/// Build a solved 10-part assembly with boxes, cylinders, and a BrepMesh wedge, including
/// repeated identical parts (2 rails, 2 identical collars, 2 identical mounting blocks where
/// one is grounded and one is moving) to thoroughly exercise `ByInstance` vs `ByPartKey`
/// grouping, `grounded_count`, and mass/volume aggregation.
fn build_and_solve_10_part_assembly() -> SolvedAssembly {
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
    let cyl_part = |id: u64, name: &str, pose: Se3, radius: f64, length: f64| RigidPart {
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

    // 1. BasePlate (grounded, Box 200x120x20)
    asm.add_part(box_part(
        1,
        "BasePlate",
        true,
        Se3::identity(),
        [200.0, 120.0, 20.0],
    ))
    .unwrap();

    // 2. LeftRail (identical geometry & PN to RightRail: Box 160x20x15)
    asm.add_part(box_part(
        2,
        "GuideRail_L",
        false,
        Se3::from_axis_angle([0.0, 0.0, 1.0], 0.25, [10.0, 5.0, 30.0]).unwrap(),
        [160.0, 20.0, 15.0],
    ))
    .unwrap();

    // 3. RightRail (identical geometry & PN to LeftRail: Box 160x20x15)
    asm.add_part(box_part(
        3,
        "GuideRail_R",
        false,
        Se3::from_axis_angle([0.0, 0.0, 1.0], -0.2, [28.0, 78.0, 24.0]).unwrap(),
        [160.0, 20.0, 15.0],
    ))
    .unwrap();

    // 4. Carriage (Box 40x90x18)
    asm.add_part(box_part(
        4,
        "Carriage",
        false,
        Se3::from_axis_angle([0.0, 1.0, 0.0], 0.15, [62.0, 20.0, 32.0]).unwrap(),
        [40.0, 90.0, 18.0],
    ))
    .unwrap();

    // 5. PivotPin (Cylinder r=8, L=40)
    asm.add_part(cyl_part(
        5,
        "PivotPin",
        Se3::from_axis_angle([1.0, 0.0, 0.0], 0.2, [85.0, 55.0, 58.0]).unwrap(),
        8.0,
        40.0,
    ))
    .unwrap();

    // 6. SwingArm (Box 70x20x12)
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

    // 7. DriveShaft (Cylinder r=5, L=35)
    asm.add_part(cyl_part(
        7,
        "DriveShaft",
        Se3::from_axis_angle([0.0, 0.0, 1.0], 0.3, [135.0, 85.0, 80.0]).unwrap(),
        5.0,
        35.0,
    ))
    .unwrap();

    // 8. CollarA (identical Cylinder r=10, L=12 to CollarB)
    asm.add_part(cyl_part(
        8,
        "Collar_A",
        Se3::from_axis_angle([0.0, 1.0, 0.0], 0.15, [130.0, 85.0, 95.0]).unwrap(),
        10.0,
        12.0,
    ))
    .unwrap();

    // 9. CollarB (identical Cylinder r=10, L=12 to CollarA)
    asm.add_part(cyl_part(
        9,
        "Collar_B",
        Se3::from_axis_angle([0.0, 0.0, 1.0], -0.25, [85.0, 55.0, 62.0]).unwrap(),
        10.0,
        12.0,
    ))
    .unwrap();

    // 10. AnchorWedge (grounded BrepMesh right triangular prism 20x30x15)
    asm.add_part(RigidPart {
        id: PartId(10),
        name: "AnchorWedge".to_string(),
        grounded: true,
        initial_pose: Se3::from_translation([175.0, 10.0, 20.0]),
        shape: PartShape::BrepMesh(make_prism_mesh([0.0, 0.0, 0.0], 20.0, 30.0, 15.0, false)),
    })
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

    // Part 2 (LeftRail) fixed onto BasePlate via Slider(offset=20)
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

    // Part 3 (RightRail) fixed onto BasePlate via Slider(offset=20)
    push_mate(
        1,
        3,
        MateKind::Slider {
            datum_a: LocalDatum::with_ref([0.0, 85.0, 20.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                .unwrap(),
            offset_mm: Some(20.0),
        },
    );

    // Part 4 (Carriage) slides along LeftRail with offset=40
    push_mate(
        2,
        4,
        MateKind::Slider {
            datum_a: LocalDatum::with_ref([0.0, 0.0, 15.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
                .unwrap(),
            offset_mm: Some(40.0),
        },
    );

    // Part 5 (PivotPin) revolute on Carriage top center
    push_mate(
        4,
        5,
        MateKind::Revolute {
            datum_a: LocalDatum::with_ref([20.0, 45.0, 18.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            angle_rad: Some(0.0),
        },
    );

    // Part 6 (SwingArm) revolute on PivotPin at z=20, angle=30 deg
    push_mate(
        5,
        6,
        MateKind::Revolute {
            datum_a: LocalDatum::with_ref([0.0, 0.0, 20.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([10.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            angle_rad: Some(FRAC_PI_6),
        },
    );

    // Part 7 (DriveShaft) revolute at end of SwingArm
    push_mate(
        6,
        7,
        MateKind::Revolute {
            datum_a: LocalDatum::with_ref([60.0, 0.0, 12.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            angle_rad: Some(0.0),
        },
    );

    // Part 8 (CollarA) on DriveShaft
    push_mate(
        7,
        8,
        MateKind::Revolute {
            datum_a: LocalDatum::with_ref([0.0, 0.0, 15.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            angle_rad: Some(0.0),
        },
    );

    // Part 9 (CollarB) on PivotPin
    push_mate(
        5,
        9,
        MateKind::Revolute {
            datum_a: LocalDatum::with_ref([0.0, 0.0, 2.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 0.0, 1.0], [1.0, 0.0, 0.0])
                .unwrap(),
            angle_rad: Some(0.0),
        },
    );

    let solved = solve_assembly(&asm, &SolverOptions::default()).expect("10-part solve succeeds");
    assert!(
        solved.residual_inf <= 1e-6,
        "10-part residual_inf = {}",
        solved.residual_inf
    );
    assert_eq!(solved.parts.len(), 10);
    solved
}

fn build_10_part_metadata() -> BTreeMap<PartId, BomPartMetadata> {
    let mut meta = BTreeMap::new();
    // Density-derived parts (Al 6061 = 2.70 g/cm^3, Steel 4140 = 7.85 g/cm^3, Bronze = 8.80 g/cm^3)
    meta.insert(
        PartId(1),
        BomPartMetadata {
            part_number: "PN-1001".to_string(),
            material: "Al 6061-T6".to_string(),
            description: "Main Base Plate".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(2.70),
        },
    );
    // Identical guide rails (PartId 2 and PartId 3 share exact part key)
    for pid in [PartId(2), PartId(3)] {
        meta.insert(
            pid,
            BomPartMetadata {
                part_number: "PN-1002".to_string(),
                material: "Steel 4140".to_string(),
                description: "Linear Guide Rail".to_string(),
                unit_mass_g: None,
                density_g_cm3: Some(7.85),
            },
        );
    }
    meta.insert(
        PartId(4),
        BomPartMetadata {
            part_number: "PN-1003".to_string(),
            material: "Al 6061-T6".to_string(),
            description: "Slide Carriage".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(2.70),
        },
    );
    meta.insert(
        PartId(5),
        BomPartMetadata {
            part_number: "PN-1004".to_string(),
            material: "Steel 4140".to_string(),
            description: "Pivot Pin".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(7.85),
        },
    );
    meta.insert(
        PartId(6),
        BomPartMetadata {
            part_number: "PN-1005".to_string(),
            material: "Al 7075-T6".to_string(),
            description: "Swing Arm".to_string(),
            unit_mass_g: Some(47.2), // explicit mass override
            density_g_cm3: Some(2.81),
        },
    );
    meta.insert(
        PartId(7),
        BomPartMetadata {
            part_number: "PN-1006".to_string(),
            material: "Steel 4140".to_string(),
            description: "Drive Shaft".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(7.85),
        },
    );
    // Identical collars (PartId 8 and PartId 9 share exact part key with explicit mass)
    for pid in [PartId(8), PartId(9)] {
        meta.insert(
            pid,
            BomPartMetadata {
                part_number: "PN-1007".to_string(),
                material: "Bronze C932".to_string(),
                description: "Thrust Collar".to_string(),
                unit_mass_g: Some(33.175),
                density_g_cm3: None,
            },
        );
    }
    // BrepMesh AnchorWedge
    meta.insert(
        PartId(10),
        BomPartMetadata {
            part_number: "PN-1008".to_string(),
            material: "Steel 4140".to_string(),
            description: "Anchor Wedge".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(7.85),
        },
    );
    meta
}

fn default_title_block(projection: ProjectionStandard) -> TitleBlockMetadata {
    TitleBlockMetadata {
        drawing_title: "ACTUATOR SLIDE ASSEMBLY".to_string(),
        drawing_number: "DWG-G1804-001".to_string(),
        revision: "B".to_string(),
        author: "A. ENGINEER".to_string(),
        date: "2026-12-19".to_string(),
        material: "MULTI-MATERIAL".to_string(),
        scale_label: String::new(),
        units: "MM".to_string(),
        projection,
        sheet_index: 1,
        sheet_total: 2,
    }
}

/// Build an assembly with a front plate occluding a cylinder behind it so that
/// `generate_orthographic_drawing` produces VISIBLE edges, HIDDEN circles/edges, DIMS, and TEXT.
fn build_drawing_assembly_with_hidden_features() -> SolvedAssembly {
    let mut asm = Assembly::new();
    asm.add_part(RigidPart {
        id: PartId(1),
        name: "FrontPlate".to_string(),
        grounded: true,
        initial_pose: Se3::identity(),
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [80.0, 10.0, 50.0],
        },
    })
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
    asm.add_part(RigidPart {
        id: PartId(3),
        name: "StopBlock".to_string(),
        grounded: false,
        initial_pose: Se3::from_translation([60.0, 10.0, 0.0]),
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [20.0, 15.0, 20.0],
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

    asm.add_mate(Mate {
        id: MateId(2),
        part_a: PartId(1),
        part_b: PartId(3),
        kind: MateKind::Slider {
            datum_a: LocalDatum::with_ref([60.0, 10.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0])
                .unwrap(),
            datum_b: LocalDatum::with_ref([0.0, 0.0, 0.0], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0])
                .unwrap(),
            offset_mm: Some(0.0),
        },
    })
    .unwrap();

    let solved = solve_assembly(&asm, &SolverOptions::default()).unwrap();
    assert!(solved.residual_inf <= 1e-6);
    solved
}

fn rect_strictly_inside(inner_min: Vec2, inner_max: Vec2, a_min: Vec2, a_max: Vec2) -> bool {
    let eps = 1e-6;
    a_min[0] > inner_min[0] + eps
        && a_min[1] > inner_min[1] + eps
        && a_max[0] < inner_max[0] - eps
        && a_max[1] < inner_max[1] - eps
}

fn rect_strictly_disjoint(a_min: Vec2, a_max: Vec2, b_min: Vec2, b_max: Vec2) -> bool {
    let eps = 1e-6;
    a_max[0] < b_min[0] - eps
        || a_min[0] > b_max[0] + eps
        || a_max[1] < b_min[1] - eps
        || a_min[1] > b_max[1] + eps
}

fn arc_bbox(arc: &ProjectedArc2D) -> (Vec2, Vec2) {
    let mut bmin = [f64::INFINITY; 2];
    let mut bmax = [f64::NEG_INFINITY; 2];
    let mut add = |p: Vec2| {
        bmin[0] = bmin[0].min(p[0]);
        bmin[1] = bmin[1].min(p[1]);
        bmax[0] = bmax[0].max(p[0]);
        bmax[1] = bmax[1].max(p[1]);
    };
    let s = arc.start_angle_deg.to_radians();
    let e = arc.end_angle_deg.to_radians();
    add([
        arc.center[0] + arc.radius * s.cos(),
        arc.center[1] + arc.radius * s.sin(),
    ]);
    add([
        arc.center[0] + arc.radius * e.cos(),
        arc.center[1] + arc.radius * e.sin(),
    ]);
    let norm = |a: f64| {
        let mut x = a % 360.0;
        if x < 0.0 {
            x += 360.0;
        }
        x
    };
    let sn = norm(arc.start_angle_deg);
    let en = norm(arc.end_angle_deg);
    let sweep = if en > sn {
        en - sn
    } else {
        360.0 - (sn - en)
    };
    for (deg, dir) in [
        (0.0, [1.0, 0.0]),
        (90.0, [0.0, 1.0]),
        (180.0, [-1.0, 0.0]),
        (270.0, [0.0, -1.0]),
    ] {
        let rel = if deg >= sn {
            deg - sn
        } else {
            360.0 - (sn - deg)
        };
        if rel <= sweep + 1e-9 {
            add([
                arc.center[0] + arc.radius * dir[0],
                arc.center[1] + arc.radius * dir[1],
            ]);
        }
    }
    (bmin, bmax)
}

/// Assert EVERY individual view entity (edges, circles, arcs, dimensions, labels) in `sheet`
/// is strictly inside `inner_border` and strictly disjoint from every forbidden rectangle
/// (e.g. title block and BOM table).
fn assert_all_view_entities_non_overlapping(
    sheet: &DrawingSheet,
    inner_min: Vec2,
    inner_max: Vec2,
    forbidden_rects: &[(&str, Vec2, Vec2)],
) {
    assert!(!sheet.views.is_empty(), "framed sheet must contain views");

    let check_box = |what: &str, emin: Vec2, emax: Vec2| {
        assert!(
            rect_strictly_inside(inner_min, inner_max, emin, emax),
            "{what} [{emin:?}..{emax:?}] is not strictly inside inner border [{inner_min:?}..{inner_max:?}]"
        );
        for &(name, fmin, fmax) in forbidden_rects {
            assert!(
                rect_strictly_disjoint(emin, emax, fmin, fmax),
                "{what} [{emin:?}..{emax:?}] overlaps {name} [{fmin:?}..{fmax:?}]"
            );
        }
    };

    for (vi, view) in sheet.views.iter().enumerate() {
        check_box(
            &format!("view[{vi}] bounds"),
            view.bounds_min,
            view.bounds_max,
        );
        for (ei, edge) in view.edges.iter().enumerate() {
            let emin = [edge.start[0].min(edge.end[0]), edge.start[1].min(edge.end[1])];
            let emax = [edge.start[0].max(edge.end[0]), edge.start[1].max(edge.end[1])];
            check_box(&format!("view[{vi}].edge[{ei}]"), emin, emax);
        }
        for (ci, circle) in view.circles.iter().enumerate() {
            let emin = [
                circle.center[0] - circle.radius,
                circle.center[1] - circle.radius,
            ];
            let emax = [
                circle.center[0] + circle.radius,
                circle.center[1] + circle.radius,
            ];
            check_box(&format!("view[{vi}].circle[{ci}]"), emin, emax);
        }
        for (ai, arc) in view.arcs.iter().enumerate() {
            let (emin, emax) = arc_bbox(arc);
            check_box(&format!("view[{vi}].arc[{ai}]"), emin, emax);
        }
        for (di, dim) in view.dimensions.iter().enumerate() {
            match dim {
                Dimension2D::Linear {
                    p1,
                    p2,
                    dim_line_pos,
                    ..
                } => {
                    let emin = [
                        p1[0].min(p2[0]).min(dim_line_pos[0]),
                        p1[1].min(p2[1]).min(dim_line_pos[1]),
                    ];
                    let emax = [
                        p1[0].max(p2[0]).max(dim_line_pos[0]),
                        p1[1].max(p2[1]).max(dim_line_pos[1]),
                    ];
                    check_box(&format!("view[{vi}].linear_dim[{di}]"), emin, emax);
                }
                Dimension2D::Diameter {
                    center,
                    radius_mm,
                    leader_pos,
                    ..
                } => {
                    let emin = [
                        (center[0] - radius_mm).min(leader_pos[0]),
                        (center[1] - radius_mm).min(leader_pos[1]),
                    ];
                    let emax = [
                        (center[0] + radius_mm).max(leader_pos[0]),
                        (center[1] + radius_mm).max(leader_pos[1]),
                    ];
                    check_box(&format!("view[{vi}].diameter_dim[{di}]"), emin, emax);
                }
            }
        }
        for (li, lbl) in view.labels.iter().enumerate() {
            let emin = lbl.position;
            let emax = [
                lbl.position[0] + (lbl.content.len() as f64) * lbl.height_mm * 0.6,
                lbl.position[1] + lbl.height_mm,
            ];
            check_box(&format!("view[{vi}].label[{li}]"), emin, emax);
        }
    }
}

// ============================================================================
// 1. 10-part solved assembly BOM (ByInstance vs ByPartKey)
// ============================================================================

#[test]
fn bom_10_part_assembly_by_instance_and_by_part_key() {
    let solved = build_and_solve_10_part_assembly();
    let metadata = build_10_part_metadata();

    // Analytical expected volumes (mm^3)
    let v1 = 200.0 * 120.0 * 20.0; // BasePlate
    let v2 = 160.0 * 20.0 * 15.0; // LeftRail
    let v3 = 160.0 * 20.0 * 15.0; // RightRail
    let v4 = 40.0 * 90.0 * 18.0; // Carriage
    let v5 = PI * 8.0 * 8.0 * 40.0; // PivotPin
    let v6 = 70.0 * 20.0 * 12.0; // SwingArm
    let v7 = PI * 5.0 * 5.0 * 35.0; // DriveShaft
    let v8 = PI * 10.0 * 10.0 * 12.0; // CollarA
    let v9 = PI * 10.0 * 10.0 * 12.0; // CollarB
    let v10 = 0.5 * 20.0 * 30.0 * 15.0; // AnchorWedge (prism)
    let expected_total_vol = v1 + v2 + v3 + v4 + v5 + v6 + v7 + v8 + v9 + v10;

    // Analytical expected masses (g)
    let m1 = v1 * 1e-3 * 2.70;
    let m2 = v2 * 1e-3 * 7.85;
    let m3 = v3 * 1e-3 * 7.85;
    let m4 = v4 * 1e-3 * 2.70;
    let m5 = v5 * 1e-3 * 7.85;
    let m6 = 47.2; // explicit unit_mass_g takes precedence over density
    let m7 = v7 * 1e-3 * 7.85;
    let m8 = 33.175;
    let m9 = 33.175;
    let m10 = v10 * 1e-3 * 7.85;
    let expected_total_mass = m1 + m2 + m3 + m4 + m5 + m6 + m7 + m8 + m9 + m10;

    // --- ByInstance ---
    let bom_inst = BillOfMaterials::from_solved_assembly(
        &solved,
        "10-Part Actuator",
        &metadata,
        BomGrouping::ByInstance,
    )
    .expect("ByInstance BOM succeeds");

    assert_eq!(bom_inst.assembly_title, "10-Part Actuator");
    assert_eq!(bom_inst.total_instances, 10);
    assert_eq!(bom_inst.unique_items, 10);
    assert_eq!(bom_inst.rows.len(), 10);
    assert_approx(
        bom_inst.total_volume_mm3,
        expected_total_vol,
        1e-6,
        "ByInstance total_volume_mm3",
    );
    assert_approx(
        bom_inst.total_mass_g.expect("all parts have mass"),
        expected_total_mass,
        1e-6,
        "ByInstance total_mass_g",
    );

    for (idx, row) in bom_inst.rows.iter().enumerate() {
        assert_eq!(row.item_no, idx + 1);
        assert_eq!(row.part_ids, vec![PartId((idx + 1) as u64)]);
        assert_eq!(row.quantity, 1);
        let expected_grounded = usize::from(idx == 0 || idx == 9);
        assert_eq!(row.grounded_count, expected_grounded);
        assert_approx(
            row.total_volume_mm3,
            row.unit_volume_mm3,
            1e-12,
            "ByInstance unit==total volume",
        );
        assert_approx(
            row.total_mass_g.unwrap(),
            row.unit_mass_g.unwrap(),
            1e-12,
            "ByInstance unit==total mass",
        );
    }

    // --- ByPartKey ---
    let bom_key = BillOfMaterials::from_solved_assembly(
        &solved,
        "10-Part Actuator",
        &metadata,
        BomGrouping::ByPartKey,
    )
    .expect("ByPartKey BOM succeeds");

    // 10 instances -> 8 unique items (PN-1002 merges PartId 2+3; PN-1007 merges PartId 8+9)
    assert_eq!(bom_key.total_instances, 10);
    assert_eq!(bom_key.unique_items, 8);
    assert_eq!(bom_key.rows.len(), 8);
    assert_approx(
        bom_key.total_volume_mm3,
        expected_total_vol,
        1e-6,
        "ByPartKey total_volume_mm3",
    );
    assert_approx(
        bom_key.total_mass_g.expect("all parts have mass"),
        expected_total_mass,
        1e-6,
        "ByPartKey total_mass_g",
    );

    // Sequential 1-based item_no
    for (idx, row) in bom_key.rows.iter().enumerate() {
        assert_eq!(row.item_no, idx + 1);
    }

    let rails = bom_key
        .rows
        .iter()
        .find(|r| r.part_number == "PN-1002")
        .expect("PN-1002 row");
    assert_eq!(rails.quantity, 2);
    assert_eq!(rails.grounded_count, 0);
    assert_eq!(rails.part_ids, vec![PartId(2), PartId(3)]);
    assert_approx(rails.unit_volume_mm3, v2, 1e-9, "rail unit volume");
    assert_approx(rails.total_volume_mm3, 2.0 * v2, 1e-9, "rail total volume");
    assert_approx(
        rails.total_mass_g.unwrap(),
        2.0 * m2,
        1e-9,
        "rail total mass",
    );

    let collars = bom_key
        .rows
        .iter()
        .find(|r| r.part_number == "PN-1007")
        .expect("PN-1007 row");
    assert_eq!(collars.quantity, 2);
    assert_eq!(collars.grounded_count, 0);
    assert_eq!(collars.part_ids, vec![PartId(8), PartId(9)]);
    assert_eq!(collars.shape_kind, "Cylinder");
    assert_approx(collars.total_volume_mm3, v8 + v9, 1e-9, "collar total vol");
    assert_approx(
        collars.total_mass_g.unwrap(),
        m8 + m9,
        1e-9,
        "collar total mass",
    );

    let wedge = bom_key
        .rows
        .iter()
        .find(|r| r.part_number == "PN-1008")
        .expect("PN-1008 wedge row");
    assert_eq!(wedge.shape_kind, "BrepMesh");
    assert_eq!(wedge.grounded_count, 1);
    assert_eq!(wedge.quantity, 1);
    assert_approx(wedge.unit_volume_mm3, v10, 1e-9, "wedge volume");

    // Verify grounded_count sums accurately when a grounded and a non-grounded part share a key
    let mut mixed_asm = Assembly::new();
    mixed_asm
        .add_part(RigidPart {
            id: PartId(1),
            name: "MountBlock_Fixed".to_string(),
            grounded: true,
            initial_pose: Se3::identity(),
            shape: PartShape::Box {
                min: [0.0, 0.0, 0.0],
                max: [20.0, 20.0, 10.0],
            },
        })
        .unwrap();
    mixed_asm
        .add_part(RigidPart {
            id: PartId(2),
            name: "MountBlock_Moving".to_string(),
            grounded: false,
            initial_pose: Se3::from_translation([0.0, 0.0, 10.0]),
            shape: PartShape::Box {
                min: [0.0, 0.0, 0.0],
                max: [20.0, 20.0, 10.0],
            },
        })
        .unwrap();
    mixed_asm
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
    let mixed_solved = solve_assembly(&mixed_asm, &SolverOptions::default()).unwrap();
    let mut mixed_meta = BTreeMap::new();
    for pid in [PartId(1), PartId(2)] {
        mixed_meta.insert(
            pid,
            BomPartMetadata {
                part_number: "BLK-01".to_string(),
                material: "Steel".to_string(),
                description: "Mounting Block".to_string(),
                unit_mass_g: None,
                density_g_cm3: None, // also test unknown mass -> total_mass_g = None
            },
        );
    }
    let mixed_bom = BillOfMaterials::from_solved_assembly(
        &mixed_solved,
        "Mixed Grounded",
        &mixed_meta,
        BomGrouping::ByPartKey,
    )
    .unwrap();
    assert_eq!(mixed_bom.unique_items, 1);
    assert_eq!(mixed_bom.total_instances, 2);
    assert_eq!(mixed_bom.rows[0].quantity, 2);
    assert_eq!(mixed_bom.rows[0].grounded_count, 1);
    assert_eq!(mixed_bom.rows[0].part_ids, vec![PartId(1), PartId(2)]);
    assert_eq!(mixed_bom.rows[0].unit_mass_g, None);
    assert_eq!(mixed_bom.rows[0].total_mass_g, None);
    assert_eq!(mixed_bom.total_mass_g, None);
}

// ============================================================================
// 2. Analytic Box, Cylinder, BrepMesh exact volume, AABB envelope, & mass parity
// ============================================================================

#[test]
fn shape_metrics_box_cylinder_brep_mesh_and_mass_parity() {
    // 1) Box with non-zero min/max
    let box_shape = PartShape::Box {
        min: [-12.5, 4.0, -3.0],
        max: [27.5, 24.0, 17.0],
    };
    let (b_kind, b_env, b_vol) = part_shape_geometry_metrics(&box_shape).unwrap();
    assert_eq!(b_kind, "Box");
    assert_eq!(part_shape_kind(&box_shape), "Box");
    assert_approx(b_env[0], 40.0, 1e-12, "box env.x");
    assert_approx(b_env[1], 20.0, 1e-12, "box env.y");
    assert_approx(b_env[2], 20.0, 1e-12, "box env.z");
    assert_approx(b_vol, 16_000.0, 1e-12, "box volume");
    assert_eq!(part_shape_envelope_mm(&box_shape).unwrap(), b_env);
    assert_approx(
        part_shape_volume_mm3(&box_shape).unwrap(),
        b_vol,
        1e-12,
        "box vol fn",
    );

    // 2) Axis-aligned Cylinder (Z-axis)
    let cyl_z = PartShape::Cylinder {
        origin: [5.0, -5.0, 10.0],
        axis: [0.0, 0.0, 2.0], // non-unit axis must be normalized
        radius: 12.5,
        length: 40.0,
    };
    let (cz_kind, cz_env, cz_vol) = part_shape_geometry_metrics(&cyl_z).unwrap();
    assert_eq!(cz_kind, "Cylinder");
    assert_approx(cz_env[0], 25.0, 1e-12, "cyl_z env.x");
    assert_approx(cz_env[1], 25.0, 1e-12, "cyl_z env.y");
    assert_approx(cz_env[2], 40.0, 1e-12, "cyl_z env.z");
    assert_approx(cz_vol, PI * 12.5 * 12.5 * 40.0, 1e-9, "cyl_z volume");

    // 3) Tilted Cylinder (45 deg in XY plane) -> oriented AABB & identical volume
    let cyl_tilted = PartShape::Cylinder {
        origin: [0.0, 0.0, 0.0],
        axis: [1.0, 1.0, 0.0],
        radius: 10.0,
        length: 30.0,
    };
    let (_, ct_env, ct_vol) = part_shape_geometry_metrics(&cyl_tilted).unwrap();
    let inv_sqrt2 = std::f64::consts::FRAC_1_SQRT_2;
    let expected_xy = 30.0 * inv_sqrt2 + 2.0 * 10.0 * inv_sqrt2;
    assert_approx(ct_env[0], expected_xy, 1e-9, "tilted cyl env.x");
    assert_approx(ct_env[1], expected_xy, 1e-9, "tilted cyl env.y");
    assert_approx(ct_env[2], 20.0, 1e-9, "tilted cyl env.z");
    assert_approx(ct_vol, PI * 100.0 * 30.0, 1e-9, "tilted cyl volume");

    // 4) BrepMesh closed right triangular prism translated far from origin (normal & inverted winding)
    let prism_shape =
        PartShape::BrepMesh(make_prism_mesh([123.4, -56.7, 89.1], 30.0, 40.0, 25.0, false));
    let prism_inv =
        PartShape::BrepMesh(make_prism_mesh([123.4, -56.7, 89.1], 30.0, 40.0, 25.0, true));
    let (p_kind, p_env, p_vol) = part_shape_geometry_metrics(&prism_shape).unwrap();
    assert_eq!(p_kind, "BrepMesh");
    assert_approx(p_env[0], 30.0, 1e-12, "prism env.x");
    assert_approx(p_env[1], 40.0, 1e-12, "prism env.y");
    assert_approx(p_env[2], 25.0, 1e-12, "prism env.z");
    assert_approx(p_vol, 0.5 * 30.0 * 40.0 * 25.0, 1e-9, "prism volume");
    assert_approx(
        part_shape_volume_mm3(&prism_inv).unwrap(),
        p_vol,
        1e-9,
        "inverted winding prism volume",
    );

    // 5) BrepMesh closed tetrahedron
    let tet_shape = PartShape::BrepMesh(make_tetrahedron_mesh([-10.0, 20.0, 5.0], 12.0, 18.0, 9.0));
    let (_, t_env, t_vol) = part_shape_geometry_metrics(&tet_shape).unwrap();
    assert_approx(t_env[0], 12.0, 1e-12, "tet env.x");
    assert_approx(t_env[1], 18.0, 1e-12, "tet env.y");
    assert_approx(t_env[2], 9.0, 1e-12, "tet env.z");
    assert_approx(t_vol, (12.0 * 18.0 * 9.0) / 6.0, 1e-9, "tet volume");

    // 6) Density-derived vs explicit unit_mass_g parity across all 3 shape variants in a SolvedAssembly
    let mut asm = Assembly::new();
    asm.add_part(RigidPart {
        id: PartId(1),
        name: "BoxPart".to_string(),
        grounded: true,
        initial_pose: Se3::identity(),
        shape: box_shape,
    })
    .unwrap();
    asm.add_part(RigidPart {
        id: PartId(2),
        name: "CylPart".to_string(),
        grounded: true,
        initial_pose: Se3::from_translation([60.0, 0.0, 0.0]),
        shape: cyl_z,
    })
    .unwrap();
    asm.add_part(RigidPart {
        id: PartId(3),
        name: "PrismPart".to_string(),
        grounded: true,
        initial_pose: Se3::from_translation([120.0, 0.0, 0.0]),
        shape: prism_shape,
    })
    .unwrap();
    let solved = solve_assembly(&asm, &SolverOptions::default()).unwrap();

    let density_al = 2.70_f64;
    let density_steel = 7.85_f64;
    let density_ti = 4.43_f64;

    let mut meta_density = BTreeMap::new();
    meta_density.insert(
        PartId(1),
        BomPartMetadata {
            part_number: "S-BOX".to_string(),
            material: "Al 6061".to_string(),
            description: "Box".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(density_al),
        },
    );
    meta_density.insert(
        PartId(2),
        BomPartMetadata {
            part_number: "S-CYL".to_string(),
            material: "Steel".to_string(),
            description: "Cylinder".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(density_steel),
        },
    );
    meta_density.insert(
        PartId(3),
        BomPartMetadata {
            part_number: "S-MESH".to_string(),
            material: "Ti-6Al-4V".to_string(),
            description: "Prism".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(density_ti),
        },
    );

    let mut meta_explicit = BTreeMap::new();
    meta_explicit.insert(
        PartId(1),
        BomPartMetadata {
            part_number: "S-BOX".to_string(),
            material: "Al 6061".to_string(),
            description: "Box".to_string(),
            unit_mass_g: Some(b_vol * 1e-3 * density_al),
            density_g_cm3: None,
        },
    );
    meta_explicit.insert(
        PartId(2),
        BomPartMetadata {
            part_number: "S-CYL".to_string(),
            material: "Steel".to_string(),
            description: "Cylinder".to_string(),
            unit_mass_g: Some(cz_vol * 1e-3 * density_steel),
            density_g_cm3: None,
        },
    );
    meta_explicit.insert(
        PartId(3),
        BomPartMetadata {
            part_number: "S-MESH".to_string(),
            material: "Ti-6Al-4V".to_string(),
            description: "Prism".to_string(),
            unit_mass_g: Some(p_vol * 1e-3 * density_ti),
            density_g_cm3: None,
        },
    );

    let bom_density = BillOfMaterials::from_solved_assembly(
        &solved,
        "Density",
        &meta_density,
        BomGrouping::ByInstance,
    )
    .unwrap();
    let bom_explicit = BillOfMaterials::from_solved_assembly(
        &solved,
        "Explicit",
        &meta_explicit,
        BomGrouping::ByInstance,
    )
    .unwrap();

    assert_approx(
        bom_density.total_mass_g.unwrap(),
        bom_explicit.total_mass_g.unwrap(),
        1e-9,
        "density vs explicit total_mass_g parity",
    );
    for (rd, re) in bom_density.rows.iter().zip(bom_explicit.rows.iter()) {
        assert_approx(
            rd.unit_mass_g.unwrap(),
            re.unit_mass_g.unwrap(),
            1e-9,
            "row unit_mass_g parity",
        );
        assert_approx(
            rd.total_mass_g.unwrap(),
            re.total_mass_g.unwrap(),
            1e-9,
            "row total_mass_g parity",
        );
    }

    // Explicit unit_mass_g overrides density_g_cm3 when both are present
    let override_meta = BomPartMetadata {
        part_number: "OVR".to_string(),
        material: "Steel".to_string(),
        description: "Override".to_string(),
        unit_mass_g: Some(123.45),
        density_g_cm3: Some(7.85),
    };
    assert_approx(
        override_meta
            .effective_unit_mass_g(1000.0)
            .unwrap()
            .unwrap(),
        123.45,
        1e-12,
        "explicit unit_mass_g precedence",
    );
}

// ============================================================================
// 3. RFC 4180 CSV round-trip and malformed CSV rejection
// ============================================================================

#[test]
fn bom_csv_rfc4180_roundtrip_and_malformed_rejection() {
    let mut asm = Assembly::new();
    asm.add_part(RigidPart {
        id: PartId(1),
        name: "Bracket, \"Heavy\" Left".to_string(),
        grounded: true,
        initial_pose: Se3::identity(),
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [50.0, 25.0, 10.0],
        },
    })
    .unwrap();
    asm.add_part(RigidPart {
        id: PartId(2),
        name: "Bracket, \"Heavy\" Right".to_string(),
        grounded: false,
        initial_pose: Se3::from_translation([0.0, 0.0, 10.0]),
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [50.0, 25.0, 10.0],
        },
    })
    .unwrap();
    asm.add_part(RigidPart {
        id: PartId(3),
        name: "  Precision Spacer  ".to_string(),
        grounded: true,
        initial_pose: Se3::from_translation([60.0, 0.0, 0.0]),
        shape: PartShape::Cylinder {
            origin: [0.0, 0.0, 0.0],
            axis: [0.0, 0.0, 1.0],
            radius: 6.0,
            length: 15.0,
        },
    })
    .unwrap();

    asm.add_mate(Mate {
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

    let solved = solve_assembly(&asm, &SolverOptions::default()).unwrap();

    let mut meta = BTreeMap::new();
    for pid in [PartId(1), PartId(2)] {
        meta.insert(
            pid,
            BomPartMetadata {
                part_number: "PN-\"BRK\",01".to_string(),
                material: "Steel, 4140 \"HT\"".to_string(),
                description: "6\" x 4\" Bracket, Anodized, Grade \"A\"".to_string(),
                unit_mass_g: None,
                density_g_cm3: Some(7.85),
            },
        );
    }
    meta.insert(
        PartId(3),
        BomPartMetadata {
            part_number: "PN-SPC 02".to_string(),
            material: "Brass C360".to_string(),
            description: "  Spacer with leading, trailing spaces  ".to_string(),
            unit_mass_g: None,
            density_g_cm3: None, // empty mass columns in CSV
        },
    );

    let bom = BillOfMaterials::from_solved_assembly(
        &solved,
        "CSV Quoting Test",
        &meta,
        BomGrouping::ByPartKey,
    )
    .unwrap();
    assert_eq!(bom.rows.len(), 2);

    let csv = bom.to_csv();
    assert!(!csv.contains('\r'), "to_csv must emit LF-only line endings");
    assert!(
        csv.starts_with(&format!("{}\n", BOM_CSV_HEADERS.join(","))),
        "CSV must start with canonical header line"
    );
    // Double quotes inside fields must be escaped as ""
    assert!(csv.contains("\"PN-\"\"BRK\"\",01\""));
    assert!(csv.contains("\"6\"\" x 4\"\" Bracket, Anodized, Grade \"\"A\"\"\""));

    // LF round-trip
    let parsed_lf = BillOfMaterials::parse_csv(&csv).expect("LF CSV round-trip succeeds");
    assert_eq!(parsed_lf.len(), bom.rows.len());
    for (got, expected) in parsed_lf.iter().zip(bom.rows.iter()) {
        assert_eq!(got.item_no, expected.item_no);
        assert_eq!(got.part_ids, expected.part_ids);
        assert_eq!(got.part_number, expected.part_number);
        assert_eq!(got.name, expected.name);
        assert_eq!(got.description, expected.description);
        assert_eq!(got.material, expected.material);
        assert_eq!(got.shape_kind, expected.shape_kind);
        assert_eq!(got.quantity, expected.quantity);
        assert_eq!(got.grounded_count, expected.grounded_count);
        for axis in 0..3 {
            assert_approx(
                got.envelope_mm[axis],
                expected.envelope_mm[axis],
                1e-9,
                "csv envelope_mm",
            );
        }
        assert_approx(
            got.unit_volume_mm3,
            expected.unit_volume_mm3,
            1e-9,
            "csv unit_volume_mm3",
        );
        assert_approx(
            got.total_volume_mm3,
            expected.total_volume_mm3,
            1e-9,
            "csv total_volume_mm3",
        );
        assert_eq!(got.unit_mass_g.is_some(), expected.unit_mass_g.is_some());
        if let (Some(g), Some(e)) = (got.unit_mass_g, expected.unit_mass_g) {
            assert_approx(g, e, 1e-9, "csv unit_mass_g");
        }
        if let (Some(g), Some(e)) = (got.total_mass_g, expected.total_mass_g) {
            assert_approx(g, e, 1e-9, "csv total_mass_g");
        }
    }

    // CRLF input tolerance round-trip
    let csv_crlf = csv.replace('\n', "\r\n");
    let parsed_crlf = BillOfMaterials::parse_csv(&csv_crlf).expect("CRLF CSV round-trip succeeds");
    assert_eq!(parsed_crlf, parsed_lf);

    // --- Malformed CSV rejection ---
    let header = BOM_CSV_HEADERS.join(",");
    let valid_row = "1,1,PN-1,Part1,Desc,Al,Box,1,1,10,10,10,1000,1000,2.7,2.7";
    assert!(BillOfMaterials::parse_csv(&format!("{header}\n{valid_row}\n")).is_ok());

    let malformed_cases: [(&str, String); 15] = [
        ("empty input", String::new()),
        (
            "bad header name",
            format!("{}\n{valid_row}\n", header.replace("material", "mat")),
        ),
        (
            "unclosed quote",
            format!("{header}\n1,1,PN-1,\"Unclosed,Desc,Al,Box,1,1,10,10,10,1000,1000,2.7,2.7\n"),
        ),
        (
            "stray chars after closing quote",
            format!("{header}\n1,1,\"PN-1\"extra,Part1,Desc,Al,Box,1,1,10,10,10,1000,1000,2.7,2.7\n"),
        ),
        (
            "unescaped quote in unquoted field",
            format!("{header}\n1,1,PN\"1,Part1,Desc,Al,Box,1,1,10,10,10,1000,1000,2.7,2.7\n"),
        ),
        (
            "too few columns",
            format!("{header}\n1,1,PN-1,Part1,Desc,Al,Box,1,1,10,10,10,1000\n"),
        ),
        (
            "too many columns",
            format!("{header}\n{valid_row},extra\n"),
        ),
        (
            "non-numeric volume",
            format!("{header}\n1,1,PN-1,Part1,Desc,Al,Box,1,1,10,10,10,not_a_number,1000,2.7,2.7\n"),
        ),
        (
            "negative volume",
            format!("{header}\n1,1,PN-1,Part1,Desc,Al,Box,1,1,10,10,10,-1000,1000,2.7,2.7\n"),
        ),
        (
            "NaN volume",
            format!("{header}\n1,1,PN-1,Part1,Desc,Al,Box,1,1,10,10,10,NaN,1000,2.7,2.7\n"),
        ),
        (
            "Inf mass",
            format!("{header}\n1,1,PN-1,Part1,Desc,Al,Box,1,1,10,10,10,1000,1000,inf,inf\n"),
        ),
        (
            "negative mass",
            format!("{header}\n1,1,PN-1,Part1,Desc,Al,Box,1,1,10,10,10,1000,1000,-1.0,-1.0\n"),
        ),
        (
            "mismatched optional mass",
            format!("{header}\n1,1,PN-1,Part1,Desc,Al,Box,1,1,10,10,10,1000,1000,2.7,\n"),
        ),
        (
            "grounded_count > quantity",
            format!("{header}\n1,1,PN-1,Part1,Desc,Al,Box,1,2,10,10,10,1000,1000,2.7,2.7\n"),
        ),
        (
            "quantity != part_ids count",
            format!("{header}\n1,1;2,PN-1,Part1,Desc,Al,Box,1,0,10,10,10,1000,1000,2.7,2.7\n"),
        ),
    ];

    for (label, bad_csv) in malformed_cases {
        let res = BillOfMaterials::parse_csv(&bad_csv);
        assert!(
            res.is_err(),
            "expected Err for malformed CSV case `{label}`, got {res:?}"
        );
    }
}

// ============================================================================
// 4. ISO A3 & A4 landscape framed drawing composition & non-overlap invariants
// ============================================================================

#[test]
fn framed_drawing_iso_a3_and_a4_composition_and_non_overlap() {
    // Check all ISO standard dimensions
    assert_eq!(SheetStandard::IsoA4Landscape.size_mm().unwrap(), [297.0, 210.0]);
    assert_eq!(SheetStandard::IsoA3Landscape.size_mm().unwrap(), [420.0, 297.0]);
    assert_eq!(SheetStandard::IsoA2Landscape.size_mm().unwrap(), [594.0, 420.0]);
    assert_eq!(SheetStandard::IsoA1Landscape.size_mm().unwrap(), [841.0, 594.0]);
    assert_eq!(
        SheetStandard::Custom {
            width_mm: 350.0,
            height_mm: 240.0
        }
        .size_mm()
        .unwrap(),
        [350.0, 240.0]
    );

    let solved = build_drawing_assembly_with_hidden_features();
    let mut sheet = generate_orthographic_drawing(
        &solved,
        &[ViewKind::Front, ViewKind::Top, ViewKind::Right, ViewKind::Iso],
        "Assembly Frame Test",
    )
    .unwrap();
    // Inject a ProjectedArc2D on the first view so arc transformation and non-overlap are also verified
    let arc_center = [
        0.5 * (sheet.views[0].bounds_min[0] + sheet.views[0].bounds_max[0]),
        0.5 * (sheet.views[0].bounds_min[1] + sheet.views[0].bounds_max[1]),
    ];
    sheet.views[0].arcs.push(ProjectedArc2D {
        center: arc_center,
        radius: 6.0,
        start_angle_deg: 15.0,
        end_angle_deg: 195.0,
        visibility: EdgeVisibility::Visible,
        part_id: PartId(1),
    });

    let mut meta = BTreeMap::new();
    meta.insert(
        PartId(1),
        BomPartMetadata {
            part_number: "PLT-01".to_string(),
            material: "Al 6061".to_string(),
            description: "Front Plate".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(2.70),
        },
    );
    meta.insert(
        PartId(2),
        BomPartMetadata {
            part_number: "PIN-02".to_string(),
            material: "Steel".to_string(),
            description: "Hidden Pin".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(7.85),
        },
    );
    meta.insert(
        PartId(3),
        BomPartMetadata {
            part_number: "BLK-03".to_string(),
            material: "Brass".to_string(),
            description: "Stop Block".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(8.50),
        },
    );
    let bom = BillOfMaterials::from_solved_assembly(
        &solved,
        "Assembly Frame Test",
        &meta,
        BomGrouping::ByPartKey,
    )
    .unwrap();

    for (standard, expected_size, tb_w, tb_h, row_h) in [
        (SheetStandard::IsoA3Landscape, [420.0, 297.0], 140.0, 42.0, 6.0),
        (SheetStandard::IsoA4Landscape, [297.0, 210.0], 110.0, 36.0, 5.5),
    ] {
        let margin = 10.0;
        let opts = SheetFrameOptions {
            standard,
            margin_mm: margin,
            title_block_width_mm: tb_w,
            title_block_height_mm: tb_h,
            bom_row_height_mm: row_h,
            include_bom_table: true,
            include_projection_symbol: true,
            auto_scale_views: true,
        };
        let tb_meta = default_title_block(ProjectionStandard::ThirdAngle);

        let framed =
            compose_framed_drawing(&sheet, tb_meta.clone(), Some(bom.clone()), &opts).unwrap();

        assert_eq!(framed.standard, standard);
        assert_eq!(framed.sheet_size_mm, expected_size);
        assert!(framed.view_scale > 0.0 && framed.view_scale <= 1.0);

        let w = expected_size[0];
        let h = expected_size[1];
        let inner_min = [margin, margin];
        let inner_max = [w - margin, h - margin];
        let tb_min = [inner_max[0] - tb_w, inner_min[1]];
        let tb_max = [inner_max[0], inner_min[1] + tb_h];
        let bom_h = ((1 + bom.rows.len()) as f64) * row_h;
        let bom_min = [tb_min[0], tb_max[1]];
        let bom_max = [tb_max[0], tb_max[1] + bom_h];

        // Count entities per frame layer
        let border_lines: Vec<_> = framed
            .frame_entities
            .iter()
            .filter(|e| matches!(e, DxfEntity::Line { layer, .. } if layer == "BORDER"))
            .collect();
        assert_eq!(
            border_lines.len(),
            8,
            "BORDER must have 4 outer + 4 inner border lines"
        );

        // Verify exact outer & inner border extents on BORDER layer
        let mut bx_min = f64::INFINITY;
        let mut by_min = f64::INFINITY;
        let mut bx_max = f64::NEG_INFINITY;
        let mut by_max = f64::NEG_INFINITY;
        let mut has_inner_corner = false;
        for e in &border_lines {
            if let DxfEntity::Line { x1, y1, x2, y2, .. } = e {
                bx_min = bx_min.min(*x1).min(*x2);
                by_min = by_min.min(*y1).min(*y2);
                bx_max = bx_max.max(*x1).max(*x2);
                by_max = by_max.max(*y1).max(*y2);
                if (*x1 - margin).abs() < 1e-9 && (*y1 - margin).abs() < 1e-9 {
                    has_inner_corner = true;
                }
            }
        }
        assert_approx(bx_min, 0.0, 1e-9, "outer border min x");
        assert_approx(by_min, 0.0, 1e-9, "outer border min y");
        assert_approx(bx_max, w, 1e-9, "outer border max x");
        assert_approx(by_max, h, 1e-9, "outer border max y");
        assert!(has_inner_corner, "inner border must start at (margin, margin)");

        // Verify TITLEBLOCK entities exist and contain key metadata texts
        let tb_texts: Vec<&str> = framed
            .frame_entities
            .iter()
            .filter_map(|e| match e {
                DxfEntity::Text { layer, text, .. } if layer == "TITLEBLOCK" => Some(text.as_str()),
                _ => None,
            })
            .collect();
        for expected_text in [
            tb_meta.drawing_title.as_str(),
            tb_meta.drawing_number.as_str(),
            tb_meta.author.as_str(),
            tb_meta.date.as_str(),
            tb_meta.material.as_str(),
            tb_meta.revision.as_str(),
            tb_meta.units.as_str(),
            "1 / 2",
        ] {
            assert!(
                tb_texts.contains(&expected_text),
                "TITLEBLOCK missing expected text `{expected_text}`; got {tb_texts:?}"
            );
        }

        // Verify BOM entities exist and contain header + part numbers
        let bom_texts: Vec<&str> = framed
            .frame_entities
            .iter()
            .filter_map(|e| match e {
                DxfEntity::Text { layer, text, .. } if layer == "BOM" => Some(text.as_str()),
                _ => None,
            })
            .collect();
        for expected_bom_text in ["ITEM", "PART NO", "NAME", "QTY", "PLT-01", "PIN-02", "BLK-03"] {
            assert!(
                bom_texts.contains(&expected_bom_text),
                "BOM layer missing `{expected_bom_text}`; got {bom_texts:?}"
            );
        }

        // Strict geometric non-overlap invariants across EVERY view entity
        assert_all_view_entities_non_overlapping(
            &framed.sheet,
            inner_min,
            inner_max,
            &[
                ("TITLEBLOCK", tb_min, tb_max),
                ("BOM", bom_min, bom_max),
            ],
        );
    }

    // Verify include_bom_table: false emits 0 BOM entities
    let opts_no_bom = SheetFrameOptions {
        include_bom_table: false,
        ..SheetFrameOptions::default()
    };
    let framed_no_bom = compose_framed_drawing(
        &sheet,
        default_title_block(ProjectionStandard::FirstAngle),
        Some(bom),
        &opts_no_bom,
    )
    .unwrap();
    assert!(
        !framed_no_bom.frame_entities.iter().any(|e| matches!(
            e,
            DxfEntity::Line { layer, .. }
                | DxfEntity::Circle { layer, .. }
                | DxfEntity::Arc { layer, .. }
                | DxfEntity::Text { layer, .. }
                | DxfEntity::Dimension { layer, .. }
                if layer == "BOM"
        )),
        "include_bom_table=false must emit no BOM frame entities"
    );
}

// ============================================================================
// 5. ISO 128-30 FirstAngle vs ThirdAngle projection symbol verification
// ============================================================================

#[test]
fn iso_128_30_projection_symbol_first_angle_third_angle_and_omitted() {
    let solved = build_drawing_assembly_with_hidden_features();
    let sheet = generate_orthographic_drawing(&solved, &[ViewKind::Front], "Proj Test").unwrap();

    let opts_with_sym = SheetFrameOptions {
        standard: SheetStandard::IsoA3Landscape,
        include_bom_table: false,
        include_projection_symbol: true,
        auto_scale_views: true,
        ..SheetFrameOptions::default()
    };

    let framed_first = compose_framed_drawing(
        &sheet,
        default_title_block(ProjectionStandard::FirstAngle),
        None,
        &opts_with_sym,
    )
    .unwrap();
    let framed_third = compose_framed_drawing(
        &sheet,
        default_title_block(ProjectionStandard::ThirdAngle),
        None,
        &opts_with_sym,
    )
    .unwrap();

    let opts_no_sym = SheetFrameOptions {
        include_projection_symbol: false,
        ..opts_with_sym
    };
    let framed_none = compose_framed_drawing(
        &sheet,
        default_title_block(ProjectionStandard::ThirdAngle),
        None,
        &opts_no_sym,
    )
    .unwrap();

    // Helper to inspect concentric circles, centerlines, and trapezoid vertical edges on TITLEBLOCK
    let extract_symbol = |entities: &[DxfEntity]| {
        let mut circles: Vec<(f64, f64, f64)> = Vec::new();
        let mut dashed_lines = 0_usize;
        let mut tb_texts: Vec<String> = Vec::new();
        for e in entities {
            match e {
                DxfEntity::Circle {
                    layer,
                    cx,
                    cy,
                    radius,
                    ..
                } if layer == "TITLEBLOCK" => {
                    circles.push((*cx, *cy, *radius));
                }
                DxfEntity::Line {
                    layer, linetype, ..
                } if layer == "TITLEBLOCK" && linetype == "DASHED" => {
                    dashed_lines += 1;
                }
                DxfEntity::Text { layer, text, .. } if layer == "TITLEBLOCK" => {
                    tb_texts.push(text.clone());
                }
                _ => {}
            }
        }
        assert_eq!(circles.len(), 2, "projection symbol must have 2 concentric circles");
        assert_eq!(dashed_lines, 2, "projection symbol must have 2 dashed centerlines");
        circles.sort_by(|a, b| a.2.total_cmp(&b.2));
        let (cx_s, cy_s, r_small) = circles[0];
        let (cx_b, cy_b, r_big) = circles[1];
        assert_approx(cx_s, cx_b, 1e-9, "concentric circle cx");
        assert_approx(cy_s, cy_b, 1e-9, "concentric circle cy");
        assert!(r_small > 0.0 && r_big > r_small);
        assert_approx(r_big, 2.0 * r_small, 1e-9, "big circle = 2x small circle");

        // Find the two vertical trapezoid edges centered on cy_b with lengths 2*r_small and 2*r_big
        let mut x_small_edge: Option<f64> = None;
        let mut x_large_edge: Option<f64> = None;
        for e in entities {
            if let DxfEntity::Line {
                layer,
                linetype,
                x1,
                y1,
                x2,
                y2,
            } = e
                && layer == "TITLEBLOCK"
                && linetype == "CONTINUOUS"
                && (x1 - x2).abs() < 1e-9
            {
                let y_mid = 0.5 * (y1 + y2);
                let len = (y2 - y1).abs();
                if (y_mid - cy_b).abs() < 1e-6 {
                    if (len - 2.0 * r_small).abs() < 1e-6 {
                        x_small_edge = Some(*x1);
                    } else if (len - 2.0 * r_big).abs() < 1e-6 {
                        x_large_edge = Some(*x1);
                    }
                }
            }
        }
        let x_small = x_small_edge.expect("small vertical trapezoid edge must exist");
        let x_large = x_large_edge.expect("large vertical trapezoid edge must exist");
        (cx_b, x_small, x_large, tb_texts)
    };

    // First Angle: trapezoid on LEFT, circles on RIGHT, LARGE end facing circles
    let (cx_first, x_small_first, x_large_first, texts_first) =
        extract_symbol(&framed_first.frame_entities);
    assert!(
        x_small_first < x_large_first && x_large_first < cx_first,
        "FirstAngle requires x_small ({x_small_first}) < x_large ({x_large_first}) < cx ({cx_first})"
    );
    assert!(texts_first.iter().any(|t| t == "1ST ANGLE"));

    // Third Angle: circles on LEFT, trapezoid on RIGHT, SMALL end facing circles
    let (cx_third, x_small_third, x_large_third, texts_third) =
        extract_symbol(&framed_third.frame_entities);
    assert!(
        cx_third < x_small_third && x_small_third < x_large_third,
        "ThirdAngle requires cx ({cx_third}) < x_small ({x_small_third}) < x_large ({x_large_third})"
    );
    assert!(texts_third.iter().any(|t| t == "3RD ANGLE"));

    // Distinct horizontal placement of concentric circles between FirstAngle and ThirdAngle
    assert!(
        cx_third < cx_first - 1.0,
        "ThirdAngle circles ({cx_third}) must be distinctly left of FirstAngle circles ({cx_first})"
    );

    // Omission when include_projection_symbol: false
    let none_circles = framed_none
        .frame_entities
        .iter()
        .filter(|e| matches!(e, DxfEntity::Circle { layer, .. } if layer == "TITLEBLOCK"))
        .count();
    let none_dashed = framed_none
        .frame_entities
        .iter()
        .filter(|e| {
            matches!(
                e,
                DxfEntity::Line {
                    layer,
                    linetype,
                    ..
                } if layer == "TITLEBLOCK" && linetype == "DASHED"
            )
        })
        .count();
    let has_angle_label = framed_none.frame_entities.iter().any(|e| {
        matches!(
            e,
            DxfEntity::Text { layer, text, .. }
                if layer == "TITLEBLOCK" && (text == "1ST ANGLE" || text == "3RD ANGLE")
        )
    });
    assert_eq!(none_circles, 0, "no projection circles when omitted");
    assert_eq!(none_dashed, 0, "no projection centerlines when omitted");
    assert!(!has_angle_label, "no angle text when omitted");
}

// ============================================================================
// 6. Framed DXF R12 round-trip & bare export_dxf_r12 backwards compatibility
// ============================================================================

#[test]
fn framed_dxf_r12_roundtrip_all_7_layers_and_bare_dxf_compatibility() {
    let solved = build_drawing_assembly_with_hidden_features();
    let bare_sheet = generate_orthographic_drawing(
        &solved,
        &[ViewKind::Front, ViewKind::Top, ViewKind::Right, ViewKind::Iso],
        "Framed DXF Roundtrip",
    )
    .unwrap();

    // Verify bare export_dxf_r12 remains intact on original 4 layers
    let bare_dxf = export_dxf_r12(&bare_sheet).unwrap();
    assert!(!bare_dxf.contains('\r'));
    assert_eq!(bare_dxf.matches("  9\n$INSUNITS\n 70\n4\n").count(), 1);
    let bare_doc = parse_dxf_r12(&bare_dxf).unwrap();
    assert_eq!(bare_doc.acad_version, "AC1009");
    let bare_layer_set: BTreeSet<&str> = bare_doc.layers.iter().map(String::as_str).collect();
    for expected in ["VISIBLE", "HIDDEN", "DIMS", "TEXT"] {
        assert!(bare_layer_set.contains(expected), "bare DXF missing {expected}");
    }
    for frame_only in ["BORDER", "TITLEBLOCK", "BOM"] {
        assert!(
            !bare_layer_set.contains(frame_only),
            "bare export_dxf_r12 must not declare frame layer {frame_only}"
        );
    }
    let bare_rt = verify_dxf_round_trip(&bare_sheet, &bare_dxf, 1e-6).unwrap();
    assert!(bare_rt.max_coord_error_mm <= 1e-6);

    // Build BOM & FramedDrawingSheet
    let mut meta = BTreeMap::new();
    meta.insert(
        PartId(1),
        BomPartMetadata {
            part_number: "FP-100".to_string(),
            material: "Al 6061".to_string(),
            description: "Front Plate".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(2.70),
        },
    );
    meta.insert(
        PartId(2),
        BomPartMetadata {
            part_number: "HP-200".to_string(),
            material: "Steel 4140".to_string(),
            description: "Hidden Pin".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(7.85),
        },
    );
    meta.insert(
        PartId(3),
        BomPartMetadata {
            part_number: "SB-300".to_string(),
            material: "Brass".to_string(),
            description: "Stop Block".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(8.50),
        },
    );
    let bom = BillOfMaterials::from_solved_assembly(
        &solved,
        "Framed DXF Roundtrip",
        &meta,
        BomGrouping::ByPartKey,
    )
    .unwrap();

    let framed = compose_framed_drawing(
        &bare_sheet,
        default_title_block(ProjectionStandard::FirstAngle),
        Some(bom),
        &SheetFrameOptions::default(),
    )
    .unwrap();

    let framed_dxf = export_framed_dxf_r12(&framed).unwrap();
    assert!(!framed_dxf.contains('\r'), "framed DXF must use LF only");
    assert_eq!(
        framed_dxf.matches("  9\n$INSUNITS\n 70\n4\n").count(),
        1,
        "framed DXF must declare $INSUNITS = 4 (mm) once"
    );

    let parsed = parse_dxf_r12(&framed_dxf).unwrap();
    assert_eq!(parsed.acad_version, "AC1009");
    assert_eq!(parsed.ext_min, [0.0, 0.0]);
    assert_eq!(parsed.ext_max, framed.sheet_size_mm);

    let declared_layers: BTreeSet<&str> = parsed.layers.iter().map(String::as_str).collect();
    let entity_layers: BTreeSet<&str> = parsed
        .entities
        .iter()
        .map(|e| match e {
            DxfEntity::Line { layer, .. }
            | DxfEntity::Circle { layer, .. }
            | DxfEntity::Arc { layer, .. }
            | DxfEntity::Text { layer, .. }
            | DxfEntity::Dimension { layer, .. } => layer.as_str(),
        })
        .collect();

    for required in [
        "VISIBLE",
        "HIDDEN",
        "DIMS",
        "TEXT",
        "BORDER",
        "TITLEBLOCK",
        "BOM",
    ] {
        assert!(
            declared_layers.contains(required),
            "framed DXF LAYER table missing `{required}`"
        );
        assert!(
            entity_layers.contains(required),
            "framed DXF ENTITIES has no entity on layer `{required}`"
        );
    }

    let report = verify_framed_dxf_round_trip(&framed, &framed_dxf, 1e-6).unwrap();
    assert!(
        report.max_coord_error_mm <= 1e-6,
        "max_coord_error_mm = {} > 1e-6",
        report.max_coord_error_mm
    );
    assert_eq!(report.entity_count, parsed.entities.len());
    assert!(report.line_count > 0);
    assert!(report.circle_count > 0);
    assert!(report.text_count > 0);
    assert!(report.dimension_count > 0);
    assert_eq!(report.ext_min, [0.0, 0.0]);
    assert_eq!(report.ext_max, [420.0, 297.0]);
}

// ============================================================================
// 7. Negative controls (all must return Err)
// ============================================================================

#[test]
fn negative_controls_bom_metadata_validation() {
    let mut asm = Assembly::new();
    asm.add_part(RigidPart {
        id: PartId(1),
        name: "UnitBox".to_string(),
        grounded: true,
        initial_pose: Se3::identity(),
        shape: PartShape::Box {
            min: [0.0, 0.0, 0.0],
            max: [10.0, 10.0, 10.0],
        },
    })
    .unwrap();
    let solved = solve_assembly(&asm, &SolverOptions::default()).unwrap();

    for bad_val in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.001, -10.0] {
        // Bad density_g_cm3
        let bad_density = BomPartMetadata {
            part_number: "BAD-D".to_string(),
            material: "X".to_string(),
            description: "Bad density".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(bad_val),
        };
        assert!(bad_density.validate().is_err());
        assert!(bad_density.effective_unit_mass_g(1000.0).is_err());
        let mut map = BTreeMap::new();
        map.insert(PartId(1), bad_density);
        assert!(
            BillOfMaterials::from_solved_assembly(&solved, "Bad", &map, BomGrouping::ByInstance)
                .is_err()
        );

        // Bad unit_mass_g
        let bad_mass = BomPartMetadata {
            part_number: "BAD-M".to_string(),
            material: "X".to_string(),
            description: "Bad mass".to_string(),
            unit_mass_g: Some(bad_val),
            density_g_cm3: None,
        };
        assert!(bad_mass.validate().is_err());
        assert!(bad_mass.effective_unit_mass_g(1000.0).is_err());
        let mut map2 = BTreeMap::new();
        map2.insert(PartId(1), bad_mass);
        assert!(
            BillOfMaterials::from_solved_assembly(&solved, "Bad", &map2, BomGrouping::ByPartKey)
                .is_err()
        );

        // Even with valid unit_mass_g, invalid density_g_cm3 must be rejected
        let mixed_bad = BomPartMetadata {
            part_number: "BAD-MIX".to_string(),
            material: "X".to_string(),
            description: "Valid mass + bad density".to_string(),
            unit_mass_g: Some(5.0),
            density_g_cm3: Some(bad_val),
        };
        assert!(mixed_bad.validate().is_err());
        assert!(mixed_bad.effective_unit_mass_g(1000.0).is_err());
    }
}

#[test]
fn negative_controls_title_block_validation_and_custom_sheet_size() {
    let solved = build_drawing_assembly_with_hidden_features();
    let sheet = generate_orthographic_drawing(&solved, &[ViewKind::Front], "Neg").unwrap();
    let opts = SheetFrameOptions::default();

    // Newline (\n) and carriage return (\r) injection in ALL 8 string fields
    for bad_seq in ["\n", "\r", "\r\n"] {
        let mut cases = Vec::new();
        let base = default_title_block(ProjectionStandard::ThirdAngle);

        let mut c = base.clone();
        c.drawing_title = format!("LINE1{bad_seq}LINE2");
        cases.push(("drawing_title", c));

        let mut c = base.clone();
        c.drawing_number = format!("DWG{bad_seq}001");
        cases.push(("drawing_number", c));

        let mut c = base.clone();
        c.revision = format!("A{bad_seq}B");
        cases.push(("revision", c));

        let mut c = base.clone();
        c.author = format!("BOB{bad_seq}SMITH");
        cases.push(("author", c));

        let mut c = base.clone();
        c.date = format!("2026{bad_seq}12");
        cases.push(("date", c));

        let mut c = base.clone();
        c.material = format!("AL{bad_seq}6061");
        cases.push(("material", c));

        let mut c = base.clone();
        c.scale_label = format!("1:1{bad_seq}2");
        cases.push(("scale_label", c));

        let mut c = base;
        c.units = format!("M{bad_seq}M");
        cases.push(("units", c));

        for (field, tb) in cases {
            assert!(
                tb.validate().is_err(),
                "expected validate Err for `{field}` with {bad_seq:?}"
            );
            assert!(
                compose_framed_drawing(&sheet, tb, None, &opts).is_err(),
                "expected compose_framed_drawing Err for `{field}` with {bad_seq:?}"
            );
        }
    }

    // Empty / whitespace-only drawing_title or drawing_number
    for empty in ["", "   ", "\t"] {
        let mut tb_title = default_title_block(ProjectionStandard::ThirdAngle);
        tb_title.drawing_title = empty.to_string();
        assert!(tb_title.validate().is_err());
        assert!(compose_framed_drawing(&sheet, tb_title, None, &opts).is_err());

        let mut tb_num = default_title_block(ProjectionStandard::ThirdAngle);
        tb_num.drawing_number = empty.to_string();
        assert!(tb_num.validate().is_err());
        assert!(compose_framed_drawing(&sheet, tb_num, None, &opts).is_err());
    }

    // Invalid sheet_index (0, > sheet_total, sheet_total == 0)
    for (sheet_index, sheet_total) in [(0, 1), (0, 0), (2, 1), (5, 3)] {
        let mut tb = default_title_block(ProjectionStandard::ThirdAngle);
        tb.sheet_index = sheet_index;
        tb.sheet_total = sheet_total;
        assert!(
            tb.validate().is_err(),
            "expected Err for sheet {sheet_index}/{sheet_total}"
        );
        assert!(compose_framed_drawing(&sheet, tb, None, &opts).is_err());
    }

    // Invalid Custom SheetStandard dimensions
    for (w, h) in [
        (0.0, 210.0),
        (297.0, 0.0),
        (-297.0, 210.0),
        (f64::NAN, 210.0),
        (297.0, f64::INFINITY),
    ] {
        let std = SheetStandard::Custom {
            width_mm: w,
            height_mm: h,
        };
        assert!(std.size_mm().is_err());
    }
}

#[test]
fn negative_control_viewport_overflow_with_auto_scale_false() {
    // Large 400x260x100 box -> 4 views easily exceed A4 landscape open viewport at 1:1 scale
    let mut big_asm = Assembly::new();
    big_asm
        .add_part(RigidPart {
            id: PartId(1),
            name: "HugeFrame".to_string(),
            grounded: true,
            initial_pose: Se3::identity(),
            shape: PartShape::Box {
                min: [0.0, 0.0, 0.0],
                max: [400.0, 260.0, 100.0],
            },
        })
        .unwrap();
    let big_solved = solve_assembly(&big_asm, &SolverOptions::default()).unwrap();
    let big_sheet = generate_orthographic_drawing(
        &big_solved,
        &[ViewKind::Front, ViewKind::Top],
        "Oversized",
    )
    .unwrap();

    let opts_no_scale = SheetFrameOptions {
        standard: SheetStandard::IsoA4Landscape,
        margin_mm: 10.0,
        title_block_width_mm: 110.0,
        title_block_height_mm: 36.0,
        bom_row_height_mm: 6.0,
        include_bom_table: false,
        include_projection_symbol: true,
        auto_scale_views: false,
    };

    let err = compose_framed_drawing(
        &big_sheet,
        default_title_block(ProjectionStandard::ThirdAngle),
        None,
        &opts_no_scale,
    )
    .expect_err("oversized views with auto_scale_views=false must fail closed");
    assert!(
        matches!(err, AsmError::InvalidInput { .. }),
        "expected AsmError::InvalidInput, got {err:?}"
    );

    // Positive control: a small 30x20x15 part fits at 1:1 on A4 with auto_scale_views=false
    let mut small_asm = Assembly::new();
    small_asm
        .add_part(RigidPart {
            id: PartId(1),
            name: "SmallBlock".to_string(),
            grounded: true,
            initial_pose: Se3::identity(),
            shape: PartShape::Box {
                min: [0.0, 0.0, 0.0],
                max: [30.0, 20.0, 15.0],
            },
        })
        .unwrap();
    let small_solved = solve_assembly(&small_asm, &SolverOptions::default()).unwrap();
    let small_sheet =
        generate_orthographic_drawing(&small_solved, &[ViewKind::Front], "Small").unwrap();
    let ok = compose_framed_drawing(
        &small_sheet,
        default_title_block(ProjectionStandard::ThirdAngle),
        None,
        &opts_no_scale,
    )
    .expect("small view fits inside A4 at 1:1");
    assert_approx(ok.view_scale, 1.0, 1e-12, "auto_scale_views=false scale");
}

#[test]
fn negative_control_tampered_framed_dxf_rejected() {
    let solved = build_drawing_assembly_with_hidden_features();
    let sheet = generate_orthographic_drawing(
        &solved,
        &[ViewKind::Front, ViewKind::Top],
        "Tamper Check",
    )
    .unwrap();
    let mut meta = BTreeMap::new();
    meta.insert(
        PartId(1),
        BomPartMetadata {
            part_number: "TP-01".to_string(),
            material: "Al 6061".to_string(),
            description: "Plate".to_string(),
            unit_mass_g: None,
            density_g_cm3: Some(2.70),
        },
    );
    let bom = BillOfMaterials::from_solved_assembly(
        &solved,
        "Tamper Check",
        &meta,
        BomGrouping::ByPartKey,
    )
    .unwrap();
    let framed = compose_framed_drawing(
        &sheet,
        default_title_block(ProjectionStandard::ThirdAngle),
        Some(bom),
        &SheetFrameOptions::default(),
    )
    .unwrap();
    let dxf = export_framed_dxf_r12(&framed).unwrap();

    // Baseline passes
    verify_framed_dxf_round_trip(&framed, &dxf, 1e-6).expect("untampered DXF passes");

    // 1) Perturbed coordinate on a BORDER line (420 -> 420.05 in ENTITIES section)
    let entities_pos = dxf
        .find("  2\nENTITIES\n")
        .expect("DXF contains ENTITIES section");
    let (head, tail) = dxf.split_at(entities_pos);
    let perturbed_tail = tail.replacen(" 11\n420\n", " 11\n420.05\n", 1);
    assert_ne!(
        tail, perturbed_tail,
        "must locate a BORDER x2=420 coordinate in ENTITIES"
    );
    let tampered_coord = format!("{head}{perturbed_tail}");
    assert!(
        verify_framed_dxf_round_trip(&framed, &tampered_coord, 1e-6).is_err(),
        "perturbed coordinate must be rejected"
    );

    // 2) Missing entity (delete the last TEXT entity right before ENDSEC)
    let last_text_pos = dxf.rfind("  0\nTEXT\n").expect("DXF contains TEXT entity");
    let endsec_after_text = dxf[last_text_pos..]
        .find("  0\nENDSEC\n")
        .map(|rel| last_text_pos + rel)
        .expect("ENDSEC after last TEXT");
    let tampered_missing = format!("{}{}", &dxf[..last_text_pos], &dxf[endsec_after_text..]);
    assert!(
        verify_framed_dxf_round_trip(&framed, &tampered_missing, 1e-6).is_err(),
        "missing entity must be rejected"
    );

    // 3) Altered text content (change drawing title in TITLEBLOCK)
    let tampered_text = dxf.replacen("ACTUATOR SLIDE ASSEMBLY", "TAMPERED TITLE ASSEMBLY", 1);
    assert_ne!(dxf, tampered_text);
    assert!(
        verify_framed_dxf_round_trip(&framed, &tampered_text, 1e-6).is_err(),
        "altered text content must be rejected"
    );

    // 4) Altered layer on an entity (move a BOM entity onto BORDER layer)
    let altered_layer_tail = tail.replacen("  8\nBOM\n", "  8\nBORDER\n", 1);
    assert_ne!(tail, altered_layer_tail);
    let tampered_layer = format!("{head}{altered_layer_tail}");
    assert!(
        verify_framed_dxf_round_trip(&framed, &tampered_layer, 1e-6).is_err(),
        "altered entity layer must be rejected"
    );

    // 5) Altered $INSUNITS (mm 4 -> inches 1)
    let tampered_units = dxf.replacen(
        "  9\n$INSUNITS\n 70\n4\n",
        "  9\n$INSUNITS\n 70\n1\n",
        1,
    );
    assert_ne!(dxf, tampered_units);
    assert!(
        verify_framed_dxf_round_trip(&framed, &tampered_units, 1e-6).is_err(),
        "altered $INSUNITS must be rejected"
    );
}
