use std::f64::consts::PI;
use std::path::PathBuf;

use brep_kernel::brep::{
    Axis, EdgeHandle, EdgeId, EdgePredicate, FacePredicate, SketchPlaneFrame, Solid, SolidId,
    SurfaceGeom, TopoRole,
};
use brep_kernel::config::BrepConfig;
use brep_kernel::error::CadError;
use brep_kernel::fillet::fillet_edge;
use brep_kernel::fixtures::{
    compare_against_reference_interval, read_fixture_utf8, verify_fixture_inventory,
};
use brep_kernel::math::dist3;
use brep_kernel::step::import_step_solid;

#[test]
fn imported_edge_fillet_changes_geometry() {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let config = BrepConfig::load_from_crate_dir(&crate_dir).expect("load brep-kernel config");
    let fixture_dir = config
        .resolve_fixture_dir(&crate_dir)
        .expect("resolve fixture_dir");
    let _inv = verify_fixture_inventory(&fixture_dir, &config).expect("verify fixtures");

    let box_step =
        read_fixture_utf8(&fixture_dir, "box-mm.step", config.max_input_bytes).unwrap();
    let imported = import_step_solid(&box_step, &config).expect("import box-mm.step");
    let pre_solid = imported.solid;
    let pre_snapshot = pre_solid.clone();
    let pre_mp = pre_solid.mass_properties().unwrap();

    let a = config.primary_box_a_mm;
    let b = config.primary_box_b_mm;
    let l = config.primary_box_l_mm;
    let r = config.primary_fillet_radius_mm;

    // Select convex edge at (a, b, z) uniquely via geometric predicate
    let target_edge = pre_solid
        .select_edge(&EdgePredicate::AxisAlignedThrough {
            axis: Axis::Z,
            coord_a: a,
            coord_b: b,
            tol: config.length_tol_mm,
        })
        .expect("unique edge at (20, 30, z)");

    // Verify EndpointsMatch and MidpointNear also identify the exact same edge uniquely
    let by_endpoints = pre_solid
        .select_edge(&EdgePredicate::EndpointsMatch {
            a: [a, b, 0.0],
            b: [a, b, l],
            tol: config.length_tol_mm,
        })
        .unwrap();
    let by_mid = pre_solid
        .select_edge(&EdgePredicate::MidpointNear {
            target: [a, b, 0.5 * l],
            tol: config.length_tol_mm,
        })
        .unwrap();
    assert_eq!(target_edge, by_endpoints);
    assert_eq!(target_edge, by_mid);

    // Negative selection controls: ambiguous, zero-match, stale, foreign, over-radius
    let ambig = pre_solid.select_edge(&EdgePredicate::MidpointNear {
        target: [0.5 * a, 0.5 * b, 0.5 * l],
        tol: 100.0,
    });
    assert!(
        matches!(ambig, Err(CadError::SelectionError { .. })),
        "ambiguous edge predicate must fail SelectionError"
    );

    let empty = pre_solid.select_edge(&EdgePredicate::MidpointNear {
        target: [999.0, 999.0, 999.0],
        tol: config.length_tol_mm,
    });
    assert!(
        matches!(empty, Err(CadError::SelectionError { .. })),
        "zero-match edge predicate must fail SelectionError"
    );

    let stale_handle = EdgeHandle {
        solid_id: target_edge.solid_id,
        generation: target_edge.generation + 99,
        edge_id: target_edge.edge_id,
    };
    assert!(matches!(
        fillet_edge(&pre_solid, stale_handle, r, &config),
        Err(CadError::SelectionError { .. })
    ));

    let foreign_handle = EdgeHandle {
        solid_id: SolidId(target_edge.solid_id.0 + 99999),
        generation: target_edge.generation,
        edge_id: EdgeId(1),
    };
    assert!(matches!(
        fillet_edge(&pre_solid, foreign_handle, r, &config),
        Err(CadError::SelectionError { .. })
    ));

    let too_large = fillet_edge(&pre_solid, target_edge, a + 1.0, &config);
    assert!(
        matches!(too_large, Err(CadError::FilletError { .. })),
        "radius larger than adjacent face span must fail FilletError"
    );

    // Verify source solid remained completely immutable after all rejected calls
    assert_eq!(pre_solid, pre_snapshot);

    // Apply convex edge fillet at r = 2.0 mm
    let filleted = fillet_edge(&pre_solid, target_edge, r, &config)
        .expect("fillet convex edge (20,30,z) at r=2.0 mm");
    assert_eq!(pre_solid, pre_snapshot, "source solid must stay immutable");
    assert_eq!(filleted.generation(), pre_solid.generation() + 1);
    filleted.validate(&config).expect("filleted solid valid");

    let counts = filleted.surface_type_counts();
    assert_eq!(counts.planar, 6);
    assert_eq!(counts.cylindrical, 1);
    assert_eq!(counts.nurbs, 0);

    let fillet_face_handle = filleted
        .select_face(&FacePredicate::SemanticTagMatch {
            feature_id: 0,
            role: TopoRole::FilletCyl(0),
            local_id: 0,
        })
        .expect("unique FilletCyl(0) face");
    let fillet_face = filleted.face(fillet_face_handle).unwrap();
    match &fillet_face.surface {
        SurfaceGeom::Cylinder { radius, .. } => {
            assert!((*radius - r).abs() <= config.length_tol_mm);
        }
        other => panic!("expected Cylinder fillet face, got {other:?}"),
    }

    let witnesses = filleted
        .tangency_witnesses_for_face(fillet_face_handle)
        .expect("tangency witnesses");
    assert_eq!(witnesses.len(), 6);
    let max_normal_diff = witnesses
        .iter()
        .map(|w| w.normal_diff)
        .fold(0.0_f64, f64::max);
    assert!(
        max_normal_diff <= config.normal_tol,
        "max_normal_diff={max_normal_diff} > normal_tol={}",
        config.normal_tol
    );

    let post_bounds = filleted.bounds().unwrap();
    assert!(dist3(post_bounds.min, [0.0, 0.0, 0.0]) <= config.length_tol_mm);
    assert!(dist3(post_bounds.max, [a, b, l]) <= config.length_tol_mm);

    let post_mp = filleted.mass_properties().unwrap();
    let expected_vol = a * b * l - (1.0 - PI / 4.0) * r * r * l;
    let expected_area =
        2.0 * (a * b + a * l + b * l) + (PI / 2.0 - 2.0) * r * l - 2.0 * (1.0 - PI / 4.0) * r * r;
    compare_against_reference_interval(
        "box-mm-fillet",
        "volume_mm3",
        post_mp.volume_mm3,
        expected_vol,
        0.0,
        config.volume_abs_tol_mm3,
        config.volume_rel_tol,
    )
    .unwrap();
    compare_against_reference_interval(
        "box-mm-fillet",
        "surface_area_mm2",
        post_mp.surface_area_mm2,
        expected_area,
        0.0,
        config.area_abs_tol_mm2,
        config.area_rel_tol,
    )
    .unwrap();

    // Verify stale pre-fillet handle cannot be applied to the post-fillet solid
    assert!(matches!(
        fillet_edge(&filleted, target_edge, r, &config),
        Err(CadError::SelectionError { .. })
    ));

    // Verify concave L-bracket edge fillet is rejected without mutating the L-bracket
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
    let l_snapshot = l_solid.clone();
    let concave_edge = l_solid
        .select_edge(&EdgePredicate::AxisAlignedThrough {
            axis: Axis::Z,
            coord_a: 10.0,
            coord_b: 10.0,
            tol: config.length_tol_mm,
        })
        .unwrap();
    assert!(matches!(
        fillet_edge(&l_solid, concave_edge, 1.0, &config),
        Err(CadError::FilletError { .. })
    ));
    assert_eq!(l_solid, l_snapshot);

    println!(
        "fillet: pre_vol={:.9} post_vol={:.9} ref_vol={:.9} delta_vol={:.9} max_normal_diff={:.6e}",
        pre_mp.volume_mm3,
        post_mp.volume_mm3,
        expected_vol,
        pre_mp.volume_mm3 - post_mp.volume_mm3,
        max_normal_diff
    );
}
