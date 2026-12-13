mod support;

use brep_kernel::brep::TopoRole;
use parametric_cad::codec::{
    decode_document, decode_history_log, encode_document, encode_history_log,
};
use parametric_cad::history::{Command, CommandHistory};
use parametric_cad::model::{
    ExtrudeSpec, FeatureId, FeatureKind, FeatureNode, FilletSpec, PartDocument, SemanticRef,
    SketchConstraint, SketchPlane, SketchPoint, SketchSegment, SketchSpec,
};
use parametric_cad::settings::{ParametricConfig, ParametricError, validate_relative_path};
use parametric_cad::transaction::PartSession;
use support::oracle::load_and_verify_inventory;
use support::{load_case_fixture, load_config, rect_sketch_node, session_from_case_with_history};

#[test]
fn contracts_and_rejections() {
    let (crate_dir, config) = load_config();
    let fixture_dir = config
        .resolve_fixture_dir(&crate_dir)
        .expect("resolve fixture_dir");
    let inventory =
        load_and_verify_inventory(&fixture_dir, &config).expect("verify fixture inventory");
    assert_eq!(inventory.provenance.len(), 3);
    assert_eq!(inventory.expected.len(), 12);

    // 1. Load all 3 fixtures and verify all 5 operator kinds (Sketch, Extrude, Revolve, Fillet, Chamfer)
    for fname in ["prism.case", "cylinder.case", "mixed.case"] {
        let cf = load_case_fixture(&fixture_dir, fname, &config).expect("load case");
        let session = session_from_case_with_history(&cf, &config).expect("build case session");
        let encoded = session.save_to_string().expect("encode session");
        let (re_doc, re_hist) = decode_document(&encoded, &config).expect("decode round-trip");
        assert_eq!(re_doc.features, session.document().features);
        assert_eq!(re_hist.cursor(), session.history().cursor());
        assert!(session.final_solid().is_some());
    }

    // 2. History log codec round-trip & rejections
    let mut hist = CommandHistory::new();
    hist.push_committed(Command::AddFeature(rect_sketch_node(1, 10.0, 20.0)), &config)
        .unwrap();
    let hist_wire = encode_history_log(&hist, &config).unwrap();
    let dec_hist = decode_history_log(&hist_wire, &config).unwrap();
    assert_eq!(dec_hist, hist);
    assert!(decode_history_log("", &config).is_err());
    assert!(decode_history_log(&hist_wire.replace("PCAD_HIST_V1", "BAD_HIST"), &config).is_err());
    assert!(decode_history_log(&format!("{hist_wire}EXTRA\n"), &config).is_err());

    // 3. PCAD_V1 codec rejections
    let prism_case = load_case_fixture(&fixture_dir, "prism.case", &config).unwrap();
    let valid_wire = prism_case.pcad_doc;

    assert!(decode_document("", &config).is_err());
    assert!(decode_document("PCAD_V1\n", &config).is_err());
    assert!(decode_document(&valid_wire.replace("PCAD_V1\n", "WRONG_MAGIC\n"), &config).is_err());
    assert!(decode_document(&valid_wire.replace("version=1", "version=99"), &config).is_err());
    assert!(decode_document(&valid_wire.replace("unit=mm", "unit=m"), &config).is_err());
    assert!(decode_document(&valid_wire.replace("kind=EXTRUDE", "kind=SWEEP"), &config).is_err());
    assert!(
        decode_document(
            &valid_wire.replace("kind=HORIZONTAL", "kind=TANGENT"),
            &config
        )
        .is_err()
    );
    assert!(decode_document(&valid_wire.replace("END_PCAD_V1", ""), &config).is_err());
    assert!(decode_document(&format!("{valid_wire}TRAILING_JUNK\n"), &config).is_err());
    assert!(decode_document(&valid_wire.replace('\n', "\r\n"), &config).is_err());
    assert!(decode_document(&valid_wire.replace("id=2", "id=1"), &config).is_err());
    assert!(decode_document(&valid_wire.replace("sketch=1", "sketch=999"), &config).is_err());
    assert!(
        decode_document(
            &valid_wire.replace("height_mm=40", "height_mm=40 height_mm=50"),
            &config
        )
        .is_err()
    );
    assert!(
        decode_document(
            &valid_wire.replace("name=\"d\"", "name=\"w\""),
            &config
        )
        .is_err()
    );

    let mut small_bytes_cfg = config.clone();
    small_bytes_cfg.max_input_bytes = 32;
    assert!(matches!(
        decode_document(&valid_wire, &small_bytes_cfg),
        Err(ParametricError::ResourceLimit { .. })
    ));

    let mut small_feat_cfg = config.clone();
    small_feat_cfg.max_features = 1;
    assert!(matches!(
        decode_document(&valid_wire, &small_feat_cfg),
        Err(ParametricError::ResourceLimit { .. })
    ));

    let mut small_ent_cfg = config.clone();
    small_ent_cfg.max_sketch_entities = 4;
    assert!(matches!(
        decode_document(&valid_wire, &small_ent_cfg),
        Err(ParametricError::ResourceLimit { .. })
    ));

    // Cycle rejection in codec / DAG
    let cyclic_doc = PartDocument {
        unit: "mm".into(),
        suppressed: Default::default(),
        revision: 0,
        features: vec![
            FeatureNode {
                id: FeatureId(1),
                kind: FeatureKind::Fillet(FilletSpec {
                    target_solid: FeatureId(2),
                    edge: SemanticRef::EdgeByProvenance {
                        owner_feature: FeatureId(2),
                        role: TopoRole::SideWall(0),
                        local_id: 0,
                    },
                    radius_mm: 1.0,
                }),
            },
            FeatureNode {
                id: FeatureId(2),
                kind: FeatureKind::Fillet(FilletSpec {
                    target_solid: FeatureId(1),
                    edge: SemanticRef::EdgeByProvenance {
                        owner_feature: FeatureId(1),
                        role: TopoRole::SideWall(0),
                        local_id: 0,
                    },
                    radius_mm: 1.0,
                }),
            },
        ],
    };
    assert!(matches!(
        encode_document(&cyclic_doc, &CommandHistory::new(), &config),
        Err(ParametricError::CycleDetected { .. })
    ));

    // 4. Direct constructor, numeric guard, sketch solver, and settings rejections
    for bad in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        1e-320,
        0.01,
        1e6,
    ] {
        assert!(config.validate_dim(bad, "test_dim").is_err());
    }

    // p1 == p2 in NamedDimension rejected
    let bad_dim_sketch = FeatureNode {
        id: FeatureId(1),
        kind: FeatureKind::Sketch(SketchSpec {
            plane: SketchPlane::XY,
            points: vec![
                SketchPoint { id: 0, x: 0.0, y: 0.0 },
                SketchPoint { id: 1, x: 10.0, y: 0.0 },
                SketchPoint { id: 2, x: 0.0, y: 10.0 },
            ],
            segments: vec![
                SketchSegment { id: 0, start: 0, end: 1 },
                SketchSegment { id: 1, start: 1, end: 2 },
                SketchSegment { id: 2, start: 2, end: 0 },
            ],
            constraints: vec![SketchConstraint::NamedDimension {
                name: "bad".into(),
                p1: 0,
                p2: 0,
                axis: parametric_cad::model::DimensionAxis::X,
                value_mm: 5.0,
            }],
        }),
    };
    assert!(bad_dim_sketch.validate(&config).is_err());

    // Under-constrained sketch must fail SketchSolveFailed
    let under_sketch = FeatureNode {
        id: FeatureId(1),
        kind: FeatureKind::Sketch(SketchSpec {
            plane: SketchPlane::XY,
            points: vec![
                SketchPoint { id: 0, x: 0.0, y: 0.0 },
                SketchPoint { id: 1, x: 10.0, y: 0.0 },
                SketchPoint { id: 2, x: 0.0, y: 10.0 },
            ],
            segments: vec![
                SketchSegment { id: 0, start: 0, end: 1 },
                SketchSegment { id: 1, start: 1, end: 2 },
                SketchSegment { id: 2, start: 2, end: 0 },
            ],
            constraints: vec![SketchConstraint::FixedPoint {
                point: 0,
                x: 0.0,
                y: 0.0,
            }],
        }),
    };
    let mut s_under = PartSession::new(config.clone()).unwrap();
    assert!(matches!(
        s_under.apply_command(Command::AddFeature(under_sketch)),
        Err(ParametricError::SketchSolveFailed { .. })
    ));

    // Self-referential extrude rejected
    let self_ext = FeatureNode {
        id: FeatureId(1),
        kind: FeatureKind::Extrude(ExtrudeSpec {
            sketch: FeatureId(1),
            base_solid: None,
            attach_face: None,
            height_mm: 10.0,
            height_dim_name: None,
            direction_sign: 1,
        }),
    };
    let mut s_self = PartSession::new(config.clone()).unwrap();
    assert!(s_self
        .apply_command(Command::AddFeature(self_ext))
        .is_err());

    // Settings & relative path rejections
    let raw_toml = std::fs::read_to_string(crate_dir.join("broadsword.toml")).unwrap();
    assert!(matches!(
        ParametricConfig::parse_strict_toml(&raw_toml.replace('\n', "\r\n")),
        Err(ParametricError::InvalidSettings { .. })
    ));
    assert!(ParametricConfig::parse_strict_toml(&format!("{raw_toml}\nunknown = 1\n")).is_err());
    for bad_path in ["../escape", "C:foo", "a\\b", "/abs", ""] {
        assert!(matches!(
            validate_relative_path(bad_path),
            Err(ParametricError::UnsafePath { .. })
        ));
    }

    println!("contracts: all 3 case fixtures + 5 feature kinds + boundary rejections verified");
}
