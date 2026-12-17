use std::f64::consts::PI;

use brep_kernel::brep::TopoRole;
use parametric_cad::history::Command;
use parametric_cad::model::{
    BooleanOpKind, BooleanSpec, DimensionAxis, EdgeSelector, ExtrudeCutSpec, ExtrudeSpec,
    FeatureId, FeatureKind, FeatureNode, FilletSetSpec, ProfileSegment2D, ProfileSketchSpec,
    RevolveSpec, SemanticRef, SketchConstraint, SketchPlane, SketchPoint, SketchSegment,
    SketchSpec,
};
use parametric_cad::occt::{
    BORE_SKETCH_ID, BOSS_EXTRUDE_ID, BOSS_FILLET_ID, BOSS_SKETCH_ID, FLANGE_EXTRUDE_ID,
    FLANGE_SKETCH_ID, FlangedBracketParams, MOUNT_HOLES_ID, OcctPartSession,
};
use parametric_cad::settings::ParametricConfig;
use parametric_cad::transaction::PartSession;

mod support;

fn rect_sketch(
    id: u64,
    plane: SketchPlane,
    origin: [f64; 2],
    size: [f64; 2],
    dims: [&str; 2],
) -> FeatureNode {
    let [x0, y0] = origin;
    let [w, d] = size;
    let [w_dim, d_dim] = dims;
    FeatureNode {
        id: FeatureId(id),
        kind: FeatureKind::Sketch(SketchSpec {
            plane,
            points: vec![
                SketchPoint {
                    id: 0,
                    x: x0,
                    y: y0,
                },
                SketchPoint {
                    id: 1,
                    x: x0 + w,
                    y: y0,
                },
                SketchPoint {
                    id: 2,
                    x: x0 + w,
                    y: y0 + d,
                },
                SketchPoint {
                    id: 3,
                    x: x0,
                    y: y0 + d,
                },
            ],
            segments: vec![
                SketchSegment {
                    id: 0,
                    start: 0,
                    end: 1,
                },
                SketchSegment {
                    id: 1,
                    start: 1,
                    end: 2,
                },
                SketchSegment {
                    id: 2,
                    start: 2,
                    end: 3,
                },
                SketchSegment {
                    id: 3,
                    start: 3,
                    end: 0,
                },
            ],
            constraints: vec![
                SketchConstraint::FixedPoint {
                    point: 0,
                    x: x0,
                    y: y0,
                },
                SketchConstraint::Horizontal { p1: 0, p2: 1 },
                SketchConstraint::NamedDimension {
                    name: w_dim.into(),
                    p1: 0,
                    p2: 1,
                    axis: DimensionAxis::X,
                    value_mm: w,
                },
                SketchConstraint::Vertical { p1: 1, p2: 2 },
                SketchConstraint::NamedDimension {
                    name: d_dim.into(),
                    p1: 1,
                    p2: 2,
                    axis: DimensionAxis::Y,
                    value_mm: d,
                },
                SketchConstraint::Horizontal { p1: 3, p2: 2 },
                SketchConstraint::Vertical { p1: 0, p2: 3 },
            ],
        }),
    }
}

#[test]
fn flanged_bracket_occt_regeneration_driving_edits_undo_and_round_trip() {
    let cfg = ParametricConfig::default_config().expect("load default parametric config");
    let mut params = FlangedBracketParams::default();
    let mut session = OcctPartSession::flanged_bracket_preset(params, cfg.clone())
        .expect("build flanged bracket");

    // 1. Initial OCCT validity, exact analytic volume, bounding box, and tessellation
    let shape0 = session.final_shape().expect("final shape");
    assert!(shape0.is_valid().unwrap());
    let counts0 = session.counts().expect("counts");
    assert!(counts0.is_closed_solid);
    assert_eq!(counts0.solids, 1);

    let mp0 = session.mass_properties().expect("mass props");
    let exp0 = params.analytic_volume_mm3();
    assert!(
        (mp0.volume_mm3 - exp0).abs() < 1e-2,
        "initial volume mismatch: occt={} analytic={exp0}",
        mp0.volume_mm3
    );
    assert!((mp0.bbox_min[0] - 0.0).abs() < 1e-4);
    assert!((mp0.bbox_min[1] - 0.0).abs() < 1e-4);
    assert!((mp0.bbox_min[2] - 0.0).abs() < 1e-4);
    assert!((mp0.bbox_max[0] - params.flange_width_mm).abs() < 1e-4);
    assert!((mp0.bbox_max[1] - params.flange_depth_mm).abs() < 1e-4);
    assert!((mp0.bbox_max[2] - (params.flange_thickness_mm + params.boss_height_mm)).abs() < 1e-4);

    let tess0 = session.tessellate(0.05, 0.15).expect("tessellate");
    assert!(!tess0.triangles.is_empty());
    let mesh_vol0 = tess0.signed_volume_mm3();
    assert!(
        ((mesh_vol0 - mp0.volume_mm3) / mp0.volume_mm3).abs() < 2e-3,
        "mesh signed volume {mesh_vol0} diverged from OCCT volume {}",
        mp0.volume_mm3
    );

    // 2. Canonical PCAD_V1 save/reopen round-trip
    let encoded = session.save_to_string().expect("encode PCAD_V1");
    let reopened = OcctPartSession::load_from_str(&encoded, cfg).expect("reopen PCAD_V1");
    assert_eq!(reopened.save_to_string().unwrap(), encoded);
    let mp_re = reopened.mass_properties().unwrap();
    assert!((mp_re.volume_mm3 - mp0.volume_mm3).abs() < 1e-6);

    // 3. Single-dimension driving edits across every major feature:
    // Edit flange_w: 100 -> 120
    params.flange_width_mm = 120.0;
    session
        .edit_dimension(FLANGE_SKETCH_ID, "flange_w", params.flange_width_mm)
        .expect("edit flange_w");
    let mp_w = session.mass_properties().unwrap();
    assert!(
        (mp_w.volume_mm3 - params.analytic_volume_mm3()).abs() < 1e-2,
        "after flange_w edit: occt={} analytic={}",
        mp_w.volume_mm3,
        params.analytic_volume_mm3()
    );
    assert!((mp_w.bbox_max[0] - 120.0).abs() < 1e-4);

    // Edit flange_t: 12 -> 16 (associatively shifts boss, junction fillet, bore, and holes!)
    params.flange_thickness_mm = 16.0;
    session
        .edit_dimension(FLANGE_EXTRUDE_ID, "flange_t", params.flange_thickness_mm)
        .expect("edit flange_t");
    let mp_t = session.mass_properties().unwrap();
    assert!(
        (mp_t.volume_mm3 - params.analytic_volume_mm3()).abs() < 1e-2,
        "after flange_t edit: occt={} analytic={}",
        mp_t.volume_mm3,
        params.analytic_volume_mm3()
    );
    assert!((mp_t.bbox_max[2] - 34.0).abs() < 1e-4);

    // Edit boss_r: 22 -> 25
    params.boss_radius_mm = 25.0;
    session
        .edit_dimension(BOSS_SKETCH_ID, "boss_r", params.boss_radius_mm)
        .expect("edit boss_r");
    let mp_br = session.mass_properties().unwrap();
    assert!(
        (mp_br.volume_mm3 - params.analytic_volume_mm3()).abs() < 1e-2,
        "after boss_r edit: occt={} analytic={}",
        mp_br.volume_mm3,
        params.analytic_volume_mm3()
    );

    // Edit boss_h: 18 -> 24
    params.boss_height_mm = 24.0;
    session
        .edit_dimension(BOSS_EXTRUDE_ID, "boss_h", params.boss_height_mm)
        .expect("edit boss_h");
    let mp_bh = session.mass_properties().unwrap();
    assert!(
        (mp_bh.volume_mm3 - params.analytic_volume_mm3()).abs() < 1e-2,
        "after boss_h edit: occt={} analytic={}",
        mp_bh.volume_mm3,
        params.analytic_volume_mm3()
    );
    assert!((mp_bh.bbox_max[2] - 40.0).abs() < 1e-4);

    // Edit bore_r: 10 -> 12
    params.bore_radius_mm = 12.0;
    session
        .edit_dimension(BORE_SKETCH_ID, "bore_r", params.bore_radius_mm)
        .expect("edit bore_r");
    let mp_bore = session.mass_properties().unwrap();
    assert!(
        (mp_bore.volume_mm3 - params.analytic_volume_mm3()).abs() < 1e-2,
        "after bore_r edit: occt={} analytic={}",
        mp_bore.volume_mm3,
        params.analytic_volume_mm3()
    );

    // Edit hole_r: 4.5 -> 5.5
    params.mount_hole_radius_mm = 5.5;
    session
        .edit_dimension(MOUNT_HOLES_ID, "hole_r", params.mount_hole_radius_mm)
        .expect("edit hole_r");
    let mp_hole = session.mass_properties().unwrap();
    assert!(
        (mp_hole.volume_mm3 - params.analytic_volume_mm3()).abs() < 1e-2,
        "after hole_r edit: occt={} analytic={}",
        mp_hole.volume_mm3,
        params.analytic_volume_mm3()
    );

    // Edit fillet_r: 2.5 -> 3.5
    params.fillet_radius_mm = 3.5;
    session
        .edit_dimension(BOSS_FILLET_ID, "fillet_r", params.fillet_radius_mm)
        .expect("edit fillet_r");
    let mp_fil = session.mass_properties().unwrap();
    assert!(
        (mp_fil.volume_mm3 - params.analytic_volume_mm3()).abs() < 1e-2,
        "after fillet_r edit: occt={} analytic={}",
        mp_fil.volume_mm3,
        params.analytic_volume_mm3()
    );

    // 4. Atomic rollback on impossible fillet radius (larger than boss height)
    let snapshot_wire = session.save_to_string().unwrap();
    let snapshot_vol = mp_fil.volume_mm3;
    assert!(
        session
            .edit_dimension(BOSS_FILLET_ID, "fillet_r", 50.0)
            .is_err()
    );
    assert_eq!(session.save_to_string().unwrap(), snapshot_wire);
    assert_eq!(session.mass_properties().unwrap().volume_mm3, snapshot_vol);
    assert_eq!(
        session
            .last_failed_proposal()
            .unwrap()
            .first_failing_feature,
        Some(BOSS_FILLET_ID)
    );

    // 5. Undo/redo restores exact geometry
    session.undo().expect("undo fillet_r");
    assert!((session.mass_properties().unwrap().volume_mm3 - mp_hole.volume_mm3).abs() < 1e-6);
    session.redo().expect("redo fillet_r");
    assert!((session.mass_properties().unwrap().volume_mm3 - mp_fil.volume_mm3).abs() < 1e-6);
}

#[test]
fn extrude_cut_blind_pocket_and_boolean_ops_in_occt() {
    let cfg = ParametricConfig::default_config().unwrap();

    // Part A: Blind rectangular pocket ExtrudeCut on top face of a 60x40x20 block
    let mut sess = OcctPartSession::new(cfg.clone()).unwrap();
    sess.apply_command(Command::AddFeature(rect_sketch(
        1,
        SketchPlane::XY,
        [0.0, 0.0],
        [60.0, 40.0],
        ["w", "d"],
    )))
    .unwrap();
    sess.apply_command(Command::AddFeature(FeatureNode {
        id: FeatureId(2),
        kind: FeatureKind::Extrude(ExtrudeSpec {
            sketch: FeatureId(1),
            base_solid: None,
            attach_face: None,
            height_mm: 20.0,
            height_dim_name: Some("h".into()),
            direction_sign: 1,
        }),
    }))
    .unwrap();
    let top_ref = SemanticRef::FaceByProvenance {
        owner_feature: FeatureId(2),
        role: TopoRole::CapEnd,
        local_id: 0,
    };
    sess.apply_command(Command::AddFeature(rect_sketch(
        3,
        SketchPlane::OnParentFace {
            parent: FeatureId(2),
            face: top_ref,
        },
        [20.0, 13.0],
        [20.0, 14.0],
        ["pw", "pd"],
    )))
    .unwrap();
    sess.apply_command(Command::AddFeature(FeatureNode {
        id: FeatureId(4),
        kind: FeatureKind::ExtrudeCut(ExtrudeCutSpec {
            sketch: FeatureId(3),
            target_solid: FeatureId(2),
            depth_mm: 8.0,
            depth_dim_name: Some("pocket_depth".into()),
            direction_sign: -1,
            through_all: false,
        }),
    }))
    .unwrap();

    let vol_8 = sess.mass_properties().unwrap().volume_mm3;
    assert!((vol_8 - (60.0 * 40.0 * 20.0 - 20.0 * 14.0 * 8.0)).abs() < 1e-4);

    // Edit pocket_depth 8 -> 12 and verify regeneration
    sess.edit_dimension(FeatureId(4), "pocket_depth", 12.0)
        .unwrap();
    let vol_12 = sess.mass_properties().unwrap().volume_mm3;
    assert!((vol_12 - (60.0 * 40.0 * 20.0 - 20.0 * 14.0 * 12.0)).abs() < 1e-4);

    // Part B: Boolean Fuse, Cut, Common on two overlapping prisms
    for (op, expected_vol) in [
        (BooleanOpKind::Fuse, 30.0 * 20.0 * 10.0),
        (BooleanOpKind::Cut, 10.0 * 20.0 * 10.0),
        (BooleanOpKind::Common, 10.0 * 20.0 * 10.0),
    ] {
        let mut b_sess = OcctPartSession::new(cfg.clone()).unwrap();
        b_sess
            .apply_command(Command::AddFeature(rect_sketch(
                1,
                SketchPlane::XY,
                [0.0, 0.0],
                [20.0, 20.0],
                ["w1", "d1"],
            )))
            .unwrap();
        b_sess
            .apply_command(Command::AddFeature(FeatureNode {
                id: FeatureId(2),
                kind: FeatureKind::Extrude(ExtrudeSpec {
                    sketch: FeatureId(1),
                    base_solid: None,
                    attach_face: None,
                    height_mm: 10.0,
                    height_dim_name: None,
                    direction_sign: 1,
                }),
            }))
            .unwrap();
        b_sess
            .apply_command(Command::AddFeature(rect_sketch(
                3,
                SketchPlane::XY,
                [10.0, 0.0],
                [20.0, 20.0],
                ["w2", "d2"],
            )))
            .unwrap();
        b_sess
            .apply_command(Command::AddFeature(FeatureNode {
                id: FeatureId(4),
                kind: FeatureKind::Extrude(ExtrudeSpec {
                    sketch: FeatureId(3),
                    base_solid: None,
                    attach_face: None,
                    height_mm: 10.0,
                    height_dim_name: None,
                    direction_sign: 1,
                }),
            }))
            .unwrap();
        b_sess
            .apply_command(Command::AddFeature(FeatureNode {
                id: FeatureId(5),
                kind: FeatureKind::Boolean(BooleanSpec {
                    op,
                    target_solid: FeatureId(2),
                    tool_solid: FeatureId(4),
                }),
            }))
            .unwrap();

        let vol = b_sess.mass_properties().unwrap().volume_mm3;
        assert!(
            (vol - expected_vol).abs() < 1e-4,
            "Boolean::{op:?} expected {expected_vol}, got {vol}"
        );
        let reopened = b_sess
            .save_and_reopen()
            .expect("boolean PCAD_V1 round-trip");
        assert!((reopened.mass_properties().unwrap().volume_mm3 - expected_vol).abs() < 1e-4);
    }
}

#[test]
fn part_session_evaluate_occt_matches_pure_rust_mixed_part_and_partial_revolve() {
    let cfg = ParametricConfig::default_config().unwrap();

    // 1. Existing pure-Rust mixed part (360° revolve + boss + fillet + chamfer) evaluated in OCCT
    let mut pure = PartSession::new(cfg.clone()).unwrap();
    for cmd in support::build_mixed_commands(20.0) {
        pure.apply_command(cmd).unwrap();
    }
    let pure_mp = pure.final_solid().unwrap().mass_properties().unwrap();
    let occt_eval = pure
        .evaluate_occt()
        .expect("evaluate_occt on mixed PartSession");
    let occt_mp = occt_eval.mass_properties().unwrap();
    assert!(
        (occt_mp.volume_mm3 - pure_mp.volume_mm3).abs() < 1e-2,
        "OCCT vs pure-Rust volume mismatch: occt={} pure={}",
        occt_mp.volume_mm3,
        pure_mp.volume_mm3
    );
    assert!(
        (occt_mp.surface_area_mm2 - pure_mp.surface_area_mm2).abs() < 1e-2,
        "OCCT vs pure-Rust area mismatch: occt={} pure={}",
        occt_mp.surface_area_mm2,
        pure_mp.surface_area_mm2
    );

    // 2. Partial 180° revolve of rectangular ring cross-section r in [10, 25], z in [0, 15]
    let mut rev_sess = OcctPartSession::new(cfg).unwrap();
    rev_sess
        .apply_command(Command::AddFeature(rect_sketch(
            1,
            SketchPlane::XY,
            [10.0, 0.0],
            [15.0, 15.0],
            ["dr", "h"],
        )))
        .unwrap();
    rev_sess
        .apply_command(Command::AddFeature(FeatureNode {
            id: FeatureId(2),
            kind: FeatureKind::Revolve(RevolveSpec {
                sketch: FeatureId(1),
                axis_origin: [0.0, 0.0],
                axis_dir: [0.0, 1.0],
                angle_deg: 180.0,
            }),
        }))
        .unwrap();

    let expected_vol = 0.5 * PI * (25.0_f64.powi(2) - 10.0_f64.powi(2)) * 15.0;
    let rev_vol = rev_sess.mass_properties().unwrap().volume_mm3;
    assert!(
        (rev_vol - expected_vol).abs() < 1e-2,
        "180° revolve volume mismatch: occt={rev_vol} expected={expected_vol}"
    );
}

#[test]
fn profile_sketch_with_arcs_holes_and_prism_side_edges_fillet() {
    let cfg = ParametricConfig::default_config().unwrap();

    // 1. Stadium / obround plate with Arc3Pt ends + inner circular hole
    let r = 15.0;
    let half_l = 25.0;
    let hole_r = 6.0;
    let t = 8.0;

    let mut prof_sess = OcctPartSession::new(cfg.clone()).unwrap();
    prof_sess
        .apply_command(Command::AddFeature(FeatureNode {
            id: FeatureId(1),
            kind: FeatureKind::ProfileSketch(ProfileSketchSpec {
                plane: SketchPlane::XY,
                outer: vec![
                    ProfileSegment2D::Line {
                        start: [-half_l, -r],
                        end: [half_l, -r],
                    },
                    ProfileSegment2D::Arc3Pt {
                        start: [half_l, -r],
                        mid: [half_l + r, 0.0],
                        end: [half_l, r],
                    },
                    ProfileSegment2D::Line {
                        start: [half_l, r],
                        end: [-half_l, r],
                    },
                    ProfileSegment2D::Arc3Pt {
                        start: [-half_l, r],
                        mid: [-half_l - r, 0.0],
                        end: [-half_l, -r],
                    },
                ],
                holes: vec![vec![ProfileSegment2D::Circle {
                    center: [0.0, 0.0],
                    radius_mm: hole_r,
                }]],
            }),
        }))
        .unwrap();
    prof_sess
        .apply_command(Command::AddFeature(FeatureNode {
            id: FeatureId(2),
            kind: FeatureKind::Extrude(ExtrudeSpec {
                sketch: FeatureId(1),
                base_solid: None,
                attach_face: None,
                height_mm: t,
                height_dim_name: Some("plate_t".into()),
                direction_sign: 1,
            }),
        }))
        .unwrap();

    let expected_area = (2.0 * half_l) * (2.0 * r) + PI * r * r - PI * hole_r * hole_r;
    let expected_vol = expected_area * t;
    let actual_vol = prof_sess.mass_properties().unwrap().volume_mm3;
    assert!(
        (actual_vol - expected_vol).abs() < 1e-2,
        "arc+hole profile plate volume mismatch: actual={actual_vol} expected={expected_vol}"
    );
    let prof_re = prof_sess
        .save_and_reopen()
        .expect("ProfileSketch PCAD_V1 round-trip");
    assert!((prof_re.mass_properties().unwrap().volume_mm3 - actual_vol).abs() < 1e-6);

    // 2. PrismSideEdges fillet on all 4 vertical corners of a 50x40x15 prism
    let mut corner_sess = OcctPartSession::new(cfg).unwrap();
    corner_sess
        .apply_command(Command::AddFeature(rect_sketch(
            1,
            SketchPlane::XY,
            [0.0, 0.0],
            [50.0, 40.0],
            ["w", "d"],
        )))
        .unwrap();
    corner_sess
        .apply_command(Command::AddFeature(FeatureNode {
            id: FeatureId(2),
            kind: FeatureKind::Extrude(ExtrudeSpec {
                sketch: FeatureId(1),
                base_solid: None,
                attach_face: None,
                height_mm: 15.0,
                height_dim_name: None,
                direction_sign: 1,
            }),
        }))
        .unwrap();
    corner_sess
        .apply_command(Command::AddFeature(FeatureNode {
            id: FeatureId(3),
            kind: FeatureKind::FilletSet(FilletSetSpec {
                target_solid: FeatureId(2),
                selector: EdgeSelector::PrismSideEdges {
                    prism_feature: FeatureId(2),
                },
                radius_mm: 4.0,
                radius_dim_name: Some("corner_r".into()),
            }),
        }))
        .unwrap();

    let expected_corner_vol = (50.0 * 40.0 - (4.0 - PI) * 4.0 * 4.0) * 15.0;
    let actual_corner_vol = corner_sess.mass_properties().unwrap().volume_mm3;
    assert!(
        (actual_corner_vol - expected_corner_vol).abs() < 1e-2,
        "4-corner filleted prism volume mismatch: actual={actual_corner_vol} expected={expected_corner_vol}"
    );
    let corner_re = corner_sess
        .save_and_reopen()
        .expect("PrismSideEdges PCAD_V1 round-trip");
    assert!((corner_re.mass_properties().unwrap().volume_mm3 - actual_corner_vol).abs() < 1e-6);
}
