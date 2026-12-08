use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::path::PathBuf;

use brep_kernel::brep::TopoRole;
use parametric_cad::features::{FeatureOutput, execute_feature};
use parametric_cad::history::Command;
use parametric_cad::model::{
    ChamferSpec, DimensionAxis, ExtrudeSpec, FeatureId, FeatureKind, FeatureNode, FilletSpec,
    SemanticRef, SketchConstraint, SketchPlane, SketchPoint, SketchSegment, SketchSpec,
};
use parametric_cad::settings::{ParametricConfig, ParametricError};
use parametric_cad::transaction::PartSession;

fn load_cfg() -> ParametricConfig {
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    ParametricConfig::load_from_crate_dir(&crate_dir).expect("load parametric-cad config")
}

fn rect_sketch(id: u64, w: f64, d: f64) -> FeatureNode {
    FeatureNode {
        id: FeatureId(id),
        kind: FeatureKind::Sketch(SketchSpec {
            plane: SketchPlane::XY,
            points: vec![
                SketchPoint { id: 0, x: 0.0, y: 0.0 },
                SketchPoint { id: 1, x: w, y: 0.0 },
                SketchPoint { id: 2, x: w, y: d },
                SketchPoint { id: 3, x: 0.0, y: d },
            ],
            segments: vec![
                SketchSegment { id: 0, start: 0, end: 1 },
                SketchSegment { id: 1, start: 1, end: 2 },
                SketchSegment { id: 2, start: 2, end: 3 },
                SketchSegment { id: 3, start: 3, end: 0 },
            ],
            constraints: vec![
                SketchConstraint::FixedPoint { point: 0, x: 0.0, y: 0.0 },
                SketchConstraint::Horizontal { p1: 0, p2: 1 },
                SketchConstraint::NamedDimension {
                    name: "w".into(),
                    p1: 0,
                    p2: 1,
                    axis: DimensionAxis::X,
                    value_mm: w,
                },
                SketchConstraint::Vertical { p1: 1, p2: 2 },
                SketchConstraint::NamedDimension {
                    name: "d".into(),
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

fn simple_extrude(id: u64, sketch: u64, height_mm: f64) -> FeatureNode {
    FeatureNode {
        id: FeatureId(id),
        kind: FeatureKind::Extrude(ExtrudeSpec {
            sketch: FeatureId(sketch),
            base_solid: None,
            attach_face: None,
            height_mm,
            height_dim_name: Some("h".into()),
            direction_sign: 1,
        }),
    }
}

#[test]
fn multi_branch_dag_and_permutation_and_group_and_eviction() {
    let cfg = load_cfg();
    let bcfg = cfg.to_brep_config().unwrap();

    // 1. Multi-branch DAG edit + undo: sibling branch revisions and solids remain unchanged
    let mut sess = PartSession::new(cfg.clone()).unwrap();
    sess.apply_command(Command::AddFeature(rect_sketch(1, 20.0, 30.0)))
        .unwrap();
    sess.apply_command(Command::AddFeature(simple_extrude(2, 1, 40.0)))
        .unwrap();
    sess.apply_command(Command::AddFeature(FeatureNode {
        id: FeatureId(3),
        kind: FeatureKind::Fillet(FilletSpec {
            target_solid: FeatureId(2),
            edge: SemanticRef::EdgeBySharedFaces {
                face_a: Box::new(SemanticRef::FaceByProvenance {
                    owner_feature: FeatureId(2),
                    role: TopoRole::SideWall(0),
                    local_id: 0,
                }),
                face_b: Box::new(SemanticRef::FaceByProvenance {
                    owner_feature: FeatureId(2),
                    role: TopoRole::SideWall(1),
                    local_id: 1,
                }),
                tag: None,
            },
            radius_mm: 2.0,
        }),
    }))
    .unwrap();
    sess.apply_command(Command::AddFeature(rect_sketch(10, 12.0, 14.0)))
        .unwrap();
    sess.apply_command(Command::AddFeature(simple_extrude(11, 10, 15.0)))
        .unwrap();

    let rev10 = sess.feature_revisions()[&FeatureId(10)];
    let rev11 = sess.feature_revisions()[&FeatureId(11)];
    let solid11 = sess.solid(FeatureId(11)).unwrap().clone();

    sess.edit_dimension(FeatureId(1), "w", 25.0).unwrap();
    let edit_rev = sess.revision();
    assert_eq!(sess.feature_revisions()[&FeatureId(1)], edit_rev);
    assert_eq!(sess.feature_revisions()[&FeatureId(2)], edit_rev);
    assert_eq!(sess.feature_revisions()[&FeatureId(3)], edit_rev);
    assert_eq!(sess.feature_revisions()[&FeatureId(10)], rev10);
    assert_eq!(sess.feature_revisions()[&FeatureId(11)], rev11);
    assert_eq!(sess.solid(FeatureId(11)).unwrap(), &solid11);

    sess.undo().unwrap();
    assert_eq!(sess.feature_revisions()[&FeatureId(10)], rev10);
    assert_eq!(sess.feature_revisions()[&FeatureId(11)], rev11);

    // 2. Enumeration-order permutation of Solid before Extrude boss, Fillet, and Chamfer
    let mut boss_parent = sess.solid(FeatureId(2)).unwrap().clone();
    boss_parent.permute_enumeration_for_test(777);
    let mut parent_map = BTreeMap::new();
    parent_map.insert(FeatureId(2), boss_parent);
    let mut sketch_map = BTreeMap::new();
    let boss_sk = FeatureNode {
        id: FeatureId(20),
        kind: FeatureKind::Sketch(SketchSpec {
            plane: SketchPlane::OnParentFace {
                parent: FeatureId(2),
                face: SemanticRef::FaceByProvenance {
                    owner_feature: FeatureId(2),
                    role: TopoRole::CapEnd,
                    local_id: 0,
                },
            },
            points: vec![
                SketchPoint { id: 0, x: 2.0, y: 2.0 },
                SketchPoint { id: 1, x: 10.0, y: 2.0 },
                SketchPoint { id: 2, x: 10.0, y: 10.0 },
                SketchPoint { id: 3, x: 2.0, y: 10.0 },
            ],
            segments: vec![
                SketchSegment { id: 0, start: 0, end: 1 },
                SketchSegment { id: 1, start: 1, end: 2 },
                SketchSegment { id: 2, start: 2, end: 3 },
                SketchSegment { id: 3, start: 3, end: 0 },
            ],
            constraints: vec![
                SketchConstraint::FixedPoint { point: 0, x: 2.0, y: 2.0 },
                SketchConstraint::Horizontal { p1: 0, p2: 1 },
                SketchConstraint::DistanceX { p1: 0, p2: 1, value_mm: 8.0 },
                SketchConstraint::Vertical { p1: 1, p2: 2 },
                SketchConstraint::DistanceY { p1: 1, p2: 2, value_mm: 8.0 },
                SketchConstraint::Horizontal { p1: 3, p2: 2 },
                SketchConstraint::Vertical { p1: 0, p2: 3 },
            ],
        }),
    };
    if let FeatureOutput::Sketch(sk_out) =
        execute_feature(&boss_sk, &sketch_map, &parent_map, &cfg, &bcfg).unwrap()
    {
        sketch_map.insert(FeatureId(20), sk_out);
    }
    let boss_ext = FeatureNode {
        id: FeatureId(21),
        kind: FeatureKind::Extrude(ExtrudeSpec {
            sketch: FeatureId(20),
            base_solid: Some(FeatureId(2)),
            attach_face: Some(SemanticRef::FaceByProvenance {
                owner_feature: FeatureId(2),
                role: TopoRole::CapEnd,
                local_id: 0,
            }),
            height_mm: 5.0,
            height_dim_name: None,
            direction_sign: 1,
        }),
    };
    if let FeatureOutput::Solid(mut bs) =
        execute_feature(&boss_ext, &sketch_map, &parent_map, &cfg, &bcfg).unwrap()
    {
        bs.permute_enumeration_for_test(999);
        parent_map.insert(FeatureId(21), bs);
        let fil_boss = FeatureNode {
            id: FeatureId(22),
            kind: FeatureKind::Fillet(FilletSpec {
                target_solid: FeatureId(21),
                edge: SemanticRef::EdgeBySharedFaces {
                    face_a: Box::new(SemanticRef::FaceByProvenance {
                        owner_feature: FeatureId(21),
                        role: TopoRole::BossWall(0),
                        local_id: 0,
                    }),
                    face_b: Box::new(SemanticRef::FaceByProvenance {
                        owner_feature: FeatureId(21),
                        role: TopoRole::BossWall(1),
                        local_id: 1,
                    }),
                    tag: None,
                },
                radius_mm: 1.0,
            }),
        };
        if let FeatureOutput::Solid(mut fs) =
            execute_feature(&fil_boss, &sketch_map, &parent_map, &cfg, &bcfg).unwrap()
        {
            fs.permute_enumeration_for_test(12345);
            parent_map.insert(FeatureId(22), fs);
            let ch_boss = FeatureNode {
                id: FeatureId(23),
                kind: FeatureKind::Chamfer(ChamferSpec {
                    target_solid: FeatureId(22),
                    edge: SemanticRef::EdgeBySharedFaces {
                        face_a: Box::new(SemanticRef::FaceByProvenance {
                            owner_feature: FeatureId(21),
                            role: TopoRole::BossWall(2),
                            local_id: 2,
                        }),
                        face_b: Box::new(SemanticRef::FaceByProvenance {
                            owner_feature: FeatureId(21),
                            role: TopoRole::BossWall(3),
                            local_id: 3,
                        }),
                        tag: None,
                    },
                    distance_mm: 1.0,
                }),
            };
            if let FeatureOutput::Solid(cs) =
                execute_feature(&ch_boss, &sketch_map, &parent_map, &cfg, &bcfg).unwrap()
            {
                let exp_v = 20.0 * 30.0 * 40.0
                    + 8.0 * 8.0 * 5.0
                    - (1.0 - PI / 4.0) * 1.0 * 5.0
                    - 0.5 * 1.0 * 5.0;
                assert!((cs.mass_properties().unwrap().volume_mm3 - exp_v).abs() < 1e-8);
            }
        }
    }

    // 3. Successful Command::Group + single undo + mid-way failing Group atomicity
    let snap_bytes = sess.save_to_string().unwrap();
    let snap_cursor = sess.history().cursor();
    let ok_grp = Command::Group {
        label: "dual_edit".into(),
        commands: vec![
            Command::EditDimension {
                feature_id: FeatureId(1),
                dim_name: "w".into(),
                old_value_mm: 20.0,
                new_value_mm: 22.0,
            },
            Command::EditDimension {
                feature_id: FeatureId(2),
                dim_name: "h".into(),
                old_value_mm: 40.0,
                new_value_mm: 50.0,
            },
        ],
    };
    sess.apply_command(ok_grp).unwrap();
    let exp_grp_vol = 22.0 * 30.0 * 50.0 - (1.0 - PI / 4.0) * 4.0 * 50.0;
    assert!(
        (sess.solid(FeatureId(3)).unwrap().mass_properties().unwrap().volume_mm3 - exp_grp_vol)
            .abs()
            < 1e-8
    );
    sess.undo().unwrap();
    assert_eq!(sess.history().cursor(), snap_cursor);

    let snap2 = sess.save_to_string().unwrap();
    let bad_grp = Command::Group {
        label: "fail_midway".into(),
        commands: vec![
            Command::EditDimension {
                feature_id: FeatureId(1),
                dim_name: "w".into(),
                old_value_mm: 20.0,
                new_value_mm: 25.0,
            },
            Command::EditFeatureParam {
                feature_id: FeatureId(3),
                param_name: "radius_mm".into(),
                old_value_mm: 2.0,
                new_value_mm: 100.0,
            },
        ],
    };
    assert!(sess.apply_command(bad_grp).is_err());
    assert_eq!(sess.save_to_string().unwrap(), snap2);
    assert_eq!(sess.history().cursor(), snap_cursor);

    // 4. Undo past eviction cap + save_and_reopen + undo remaining + redo
    let mut cap_cfg = cfg.clone();
    cap_cfg.max_history_entries = 2;
    let mut cap_s = PartSession::new(cap_cfg).unwrap();
    cap_s
        .apply_command(Command::AddFeature(rect_sketch(1, 10.0, 20.0)))
        .unwrap();
    cap_s
        .apply_command(Command::AddFeature(simple_extrude(2, 1, 30.0)))
        .unwrap();
    cap_s.edit_dimension(FeatureId(1), "w", 15.0).unwrap();
    cap_s.edit_dimension(FeatureId(1), "d", 25.0).unwrap();
    assert_eq!(cap_s.history().entries().len(), 2);
    assert_eq!(cap_s.history().cursor(), 2);

    let mut reopened = cap_s.save_and_reopen().unwrap();
    reopened.undo().unwrap();
    reopened.undo().unwrap();
    assert!(!reopened.history().can_undo());
    assert!(matches!(
        reopened.undo(),
        Err(ParametricError::HistoryError { .. })
    ));
    assert!(
        (reopened.final_solid().unwrap().mass_properties().unwrap().volume_mm3 - 6000.0).abs()
            < 1e-8
    );
    reopened.redo().unwrap();
    reopened.redo().unwrap();
    assert!(
        (reopened.final_solid().unwrap().mass_properties().unwrap().volume_mm3
            - 15.0 * 25.0 * 30.0)
            .abs()
            < 1e-8
    );
    let _ = snap_bytes;
}
