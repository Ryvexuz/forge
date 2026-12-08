mod support;

use brep_kernel::brep::TopoRole;
use parametric_cad::history::Command;
use parametric_cad::model::{FeatureId, FeatureKind, FeatureNode, FilletSpec, SemanticRef};
use parametric_cad::settings::ParametricError;
use parametric_cad::transaction::PartSession;
use support::{build_mixed_commands, load_config, rect_sketch_node};

#[test]
fn failed_regeneration_is_atomic() {
    let (_crate_dir, config) = load_config();
    let mut session = PartSession::new(config.clone()).unwrap();
    for cmd in build_mixed_commands(20.0) {
        session.apply_command(cmd).unwrap();
    }

    let snapshot_bytes = session.save_to_string().unwrap();
    let snapshot_rev = session.revision();
    let snapshot_revs = session.feature_revisions().clone();
    let snapshot_cursor = session.history().cursor();
    let snapshot_final = session.final_solid().unwrap().clone();
    let snapshot_inter = session.intermediate_solids().clone();

    let assert_unchanged = |s: &PartSession, expected_fail_feat: Option<FeatureId>| {
        assert_eq!(s.save_to_string().unwrap(), snapshot_bytes);
        assert_eq!(s.revision(), snapshot_rev);
        assert_eq!(s.feature_revisions(), &snapshot_revs);
        assert_eq!(s.history().cursor(), snapshot_cursor);
        assert_eq!(s.final_solid().unwrap(), &snapshot_final);
        assert_eq!(s.intermediate_solids(), &snapshot_inter);
        let prop = s
            .last_failed_proposal()
            .expect("failed proposal recorded");
        assert_eq!(prop.attempted_revision, snapshot_rev + 1);
        assert_eq!(prop.first_failing_feature, expected_fail_feat);
    };

    // 1. Invalid dimensions (out-of-band, NaN, subnormal)
    for bad in [0.01, f64::NAN, 1e-320] {
        assert!(session.edit_dimension(FeatureId(1), "R2", bad).is_err());
        assert_unchanged(&session, None);
    }

    // 2. Boss footprint overflow when R2 shrinks to 5.0 -> feature 4 fails
    assert!(session.edit_dimension(FeatureId(1), "R2", 5.0).is_err());
    assert_unchanged(&session, Some(FeatureId(4)));

    // 3. Impossible fillet radius exceeding boss width -> feature 5 fails
    assert!(
        session
            .edit_feature_param(FeatureId(5), "radius_mm", 25.0)
            .is_err()
    );
    assert_unchanged(&session, Some(FeatureId(5)));

    // 4. Missing semantic selection -> MissingReference
    let missing_fillet = FeatureNode {
        id: FeatureId(7),
        kind: FeatureKind::Fillet(FilletSpec {
            target_solid: FeatureId(6),
            edge: SemanticRef::EdgeByProvenance {
                owner_feature: FeatureId(4),
                role: TopoRole::BossWall(9),
                local_id: 9,
            },
            radius_mm: 1.0,
        }),
    };
    let err = session
        .apply_command(Command::AddFeature(missing_fillet))
        .unwrap_err();
    assert!(matches!(
        err,
        ParametricError::MissingReference { feature_id: 7, .. }
    ));
    assert_unchanged(&session, Some(FeatureId(7)));

    // 5. Malformed codec input fails cleanly
    assert!(PartSession::load_from_str("CORRUPT_PAYLOAD", config.clone()).is_err());

    // 6. Resource exhaustion (max_features) leaves session unchanged
    let mut cap_cfg = config.clone();
    cap_cfg.max_features = 6;
    let mut capped = PartSession::from_document(
        session.document().clone(),
        session.history().clone(),
        cap_cfg,
    )
    .unwrap();
    let capped_bytes = capped.save_to_string().unwrap();
    assert!(matches!(
        capped.apply_command(Command::AddFeature(rect_sketch_node(99, 5.0, 5.0))),
        Err(ParametricError::ResourceLimit { .. })
    ));
    assert_eq!(capped.save_to_string().unwrap(), capped_bytes);

    // 7. Grouped rollback failure (valid 1st edit + failing 2nd edit) rolls back atomically
    let bad_group = Command::Group {
        label: "fail_grp".into(),
        commands: vec![
            Command::EditDimension {
                feature_id: FeatureId(1),
                dim_name: "R2".into(),
                old_value_mm: 20.0,
                new_value_mm: 24.0,
            },
            Command::EditFeatureParam {
                feature_id: FeatureId(5),
                param_name: "radius_mm".into(),
                old_value_mm: 2.0,
                new_value_mm: 50.0,
            },
        ],
    };
    assert!(session.apply_command(bad_group).is_err());
    assert_unchanged(&session, Some(FeatureId(5)));

    println!("failure: all invalid/impossible/missing-ref/limit/group failures preserved byte-identical state");
}
