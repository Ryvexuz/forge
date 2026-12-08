mod support;

use parametric_cad::history::Command;
use parametric_cad::model::FeatureId;
use parametric_cad::transaction::PartSession;
use support::oracle::{load_and_verify_inventory, verify_session_against_oracle};
use support::{build_mixed_commands, load_config};

#[test]
fn history_roundtrip_undo_redo() {
    let (crate_dir, config) = load_config();
    let fixture_dir = config
        .resolve_fixture_dir(&crate_dir)
        .expect("resolve fixture_dir");
    let inventory = load_and_verify_inventory(&fixture_dir, &config).expect("load inventory");

    // 1. Record all 6 mixed construction commands + master dimension edit R2: 20 -> 24
    let mut session = PartSession::new(config.clone()).unwrap();
    for cmd in build_mixed_commands(20.0) {
        session.apply_command(cmd).unwrap();
    }
    let baseline_features = session.document().features.clone();
    verify_session_against_oracle(&session, "mixed", "baseline", &inventory)
        .expect("baseline oracle");

    session
        .edit_dimension(FeatureId(1), "R2", 24.0)
        .expect("edit R2 = 24");
    let edited_features = session.document().features.clone();
    verify_session_against_oracle(&session, "mixed", "edited", &inventory)
        .expect("edited oracle");

    // 2. Undo edit -> exact baseline document + reopen check
    session.undo().expect("undo edit");
    assert_eq!(session.document().features, baseline_features);
    verify_session_against_oracle(&session, "mixed", "baseline", &inventory)
        .expect("undo to baseline passes oracle");
    let reopened_base = session.save_and_reopen().expect("reopen at baseline");
    assert_eq!(reopened_base.save_to_string().unwrap(), session.save_to_string().unwrap());
    verify_session_against_oracle(&reopened_base, "mixed", "baseline", &inventory)
        .expect("reopened baseline passes oracle");

    // 3. Undo all 6 construction commands -> empty start
    for _ in 0..6 {
        session.undo().expect("undo construction feature");
    }
    assert!(session.document().features.is_empty());
    assert!(session.final_solid().is_none());
    assert!(!session.history().can_undo());
    assert_eq!(session.history().cursor(), 0);

    // 4. Redo all 7 commands -> exact edited document + reopen check
    for _ in 0..7 {
        session.redo().expect("redo command");
    }
    assert_eq!(session.document().features, edited_features);
    assert!(!session.history().can_redo());
    verify_session_against_oracle(&session, "mixed", "edited", &inventory)
        .expect("redo to edited passes oracle");

    let reopened_edit = session.save_and_reopen().expect("reopen at edited");
    assert_eq!(reopened_edit.save_to_string().unwrap(), session.save_to_string().unwrap());
    verify_session_against_oracle(&reopened_edit, "mixed", "edited", &inventory)
        .expect("reopened edited passes oracle");

    // 5. Redo invalidation after new edit
    session.undo().unwrap();
    assert!(session.history().can_redo());
    session
        .edit_feature_param(FeatureId(6), "distance_mm", 1.0)
        .unwrap();
    assert!(!session.history().can_redo());

    // 6. Grouped rollback atomicity
    let pre_grp_bytes = session.save_to_string().unwrap();
    let pre_grp_cursor = session.history().cursor();
    let bad_group = Command::Group {
        label: "atomic_group".into(),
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
                new_value_mm: 99.0,
            },
        ],
    };
    assert!(session.apply_command(bad_group).is_err());
    assert_eq!(session.save_to_string().unwrap(), pre_grp_bytes);
    assert_eq!(session.history().cursor(), pre_grp_cursor);

    // 7. History cap eviction + save/reopen persistence past eviction
    let mut cap_cfg = config.clone();
    cap_cfg.max_history_entries = 4;
    let mut capped = PartSession::new(cap_cfg).unwrap();
    for cmd in build_mixed_commands(20.0) {
        capped.apply_command(cmd).unwrap();
    }
    capped.edit_dimension(FeatureId(1), "R2", 24.0).unwrap();
    assert_eq!(capped.history().entries().len(), 4);
    assert_eq!(capped.history().cursor(), 4);
    let capped_reopened = capped.save_and_reopen().expect("reopen after cap eviction");
    assert_eq!(
        capped_reopened.save_to_string().unwrap(),
        capped.save_to_string().unwrap()
    );
    verify_session_against_oracle(&capped_reopened, "mixed", "edited", &inventory)
        .expect("reopened post-eviction session passes oracle");

    println!(
        "history: undo/redo/reopen/invalidation/group/eviction verified (post-eviction entries={})",
        capped_reopened.history().entries().len()
    );
}
