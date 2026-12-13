mod support;

use brep_kernel::brep::Solid;
use parametric_cad::model::FeatureId;
use parametric_cad::transaction::PartSession;
use support::{load_case_fixture, load_config};

fn mixed() -> PartSession {
    let (root, cfg) = load_config();
    let dir = cfg.resolve_fixture_dir(&root).unwrap();
    let fixture = load_case_fixture(&dir, "mixed.case", &cfg).unwrap();
    PartSession::load_from_str(&fixture.pcad_doc, cfg).unwrap()
}

fn assert_rebuilt(actual: &Solid, previous: &Solid) {
    // A fresh solid must reject handles from the prior allocation.
    assert_ne!(actual.id(), previous.id());
    let handle = previous.face_handle(previous.faces()[0].id);
    assert!(previous.face(handle).is_ok());
    assert!(actual.face(handle).is_err());
    assert_eq!(actual.generation(), previous.generation());
    assert_eq!(actual.vertices(), previous.vertices());
    assert_eq!(actual.edges(), previous.edges());
    assert_eq!(actual.faces(), previous.faces());
}

fn assert_rebuilt_solids(actual: &PartSession, expected: &PartSession) {
    assert_eq!(
        actual.intermediate_solids().len(),
        expected.intermediate_solids().len()
    );
    for (&id, solid) in expected.intermediate_solids() {
        assert_rebuilt(actual.solid(id).unwrap(), solid);
    }
}

fn base_volume(radius: f64) -> f64 {
    std::f64::consts::PI * (30.0 * 30.0 * 10.0 + radius * radius * 12.0)
}

#[test]
fn stored_suppression_removes_downstream_geometry_even_without_history() {
    let original = mixed();
    let wire = original.save_to_string().unwrap();
    assert!(!wire.contains("suppressed="));
    let dormant = wire.replace("history_count=0", "history_count=0 suppressed=3");
    let session = PartSession::load_from_str(&dormant, original.config().clone()).unwrap();
    assert_eq!(session.save_to_string().unwrap(), dormant);
    assert_rebuilt(
        session.final_solid().unwrap(),
        original.solid(FeatureId(2)).unwrap(),
    );
    let reduced = session.final_solid().unwrap();
    assert!((reduced.mass_properties().unwrap().volume_mm3 - base_volume(20.0)).abs() < 1e-8);
    for n in 3..=6 {
        assert!(!session.feature_revisions().contains_key(&FeatureId(n)));
        assert!(!session.solved_sketches().contains_key(&FeatureId(n)));
        assert!(session.solid(FeatureId(n)).is_none());
    }
    for bad in ["0", "3,3", "7", "3,", "x", "3,7"] {
        let malformed = dormant.replace("suppressed=3", &format!("suppressed={bad}"));
        assert!(
            PartSession::load_from_str(&malformed, original.config().clone()).is_err(),
            "bad suppression {bad}"
        );
    }
}

#[test]
fn exhausted_revision_cannot_wrap_on_edit() {
    let original = mixed();
    let wire = original
        .save_to_string()
        .unwrap()
        .replace("revision=0", &format!("revision={}", u64::MAX));
    let mut session = PartSession::load_from_str(&wire, original.config().clone()).unwrap();
    let before = session.final_solid().unwrap().clone();
    assert_eq!(session.revision(), u64::MAX);
    assert!(session.edit_dimension(FeatureId(1), "R2", 24.0).is_err());
    assert_eq!(session.save_to_string().unwrap(), wire);
    assert_eq!(session.final_solid(), Some(&before));
}

#[test]
fn suppression_resolves_edited_parent_faces_and_rebuilds_the_boss() {
    let mut session = mixed();
    let original = session.final_solid().unwrap().clone();
    let rev = session.revision();
    session.set_suppressed(FeatureId(3), true).unwrap();
    assert_eq!(session.revision(), rev + 1);
    assert_eq!(session.feature_revisions()[&FeatureId(2)], rev);
    session.edit_dimension(FeatureId(1), "R2", 24.0).unwrap();
    let base = session.final_solid().unwrap().clone();
    assert!((base.mass_properties().unwrap().volume_mm3 - base_volume(24.0)).abs() < 1e-8);
    assert_eq!(session.feature_revisions().len(), 2);
    assert_eq!(session.intermediate_solids().len(), 1);
    assert!(!session.solved_sketches().contains_key(&FeatureId(3)));
    session.regenerate_all().unwrap();
    let mut session = session.save_and_reopen().unwrap();
    assert_rebuilt(session.final_solid().unwrap(), &base);

    let upstream_rev = session.feature_revisions()[&FeatureId(2)];
    session.set_suppressed(FeatureId(3), false).unwrap();
    let active_rev = session.revision();
    assert_eq!(session.feature_revisions()[&FeatureId(2)], upstream_rev);
    for id in 3..=6 {
        assert_eq!(session.feature_revisions()[&FeatureId(id)], active_rev);
    }
    let boss = session
        .solid(FeatureId(4))
        .unwrap()
        .mass_properties()
        .unwrap();
    assert!((boss.volume_mm3 - (base_volume(24.0) + 14.0 * 12.0 * 10.0)).abs() < 1e-8);
    let complete = session.final_solid().unwrap().clone();
    let delta = complete.mass_properties().unwrap().volume_mm3
        - original.mass_properties().unwrap().volume_mm3;
    assert!((delta - (base_volume(24.0) - base_volume(20.0))).abs() < 1e-8);
    let mut fresh = mixed();
    fresh.edit_dimension(FeatureId(1), "R2", 24.0).unwrap();
    assert_rebuilt_solids(&session, &fresh);
    assert_eq!(session.solved_sketches(), fresh.solved_sketches());

    session.undo().unwrap();
    assert_rebuilt(session.final_solid().unwrap(), &base);
    let mut session = session.save_and_reopen().unwrap();
    session.redo().unwrap();
    assert_eq!(session.revision(), active_rev + 2);
    assert_rebuilt(session.final_solid().unwrap(), &complete);
    println!(
        "restored mixed R2=24 base_mm3={:.9} boss_mm3={:.9} final_mm3={:.9} delta_mm3={delta:.9} faces={}",
        base.mass_properties().unwrap().volume_mm3,
        boss.volume_mm3,
        complete.mass_properties().unwrap().volume_mm3,
        complete.faces().len()
    );
}

#[test]
fn failed_restore_preserves_prior_solid_history_and_cached_revisions() {
    let mut session = mixed();
    session.set_suppressed(FeatureId(3), true).unwrap();
    session.edit_dimension(FeatureId(1), "R2", 5.0).unwrap();
    let mut session = session.save_and_reopen().unwrap();
    let before = session.save_to_string().unwrap();
    let solid = session.final_solid().unwrap().clone();
    assert!((solid.mass_properties().unwrap().volume_mm3 - base_volume(5.0)).abs() < 1e-8);
    let revisions = session.feature_revisions().clone();
    let snapshots = session.solved_sketches().clone();
    assert!(session.set_suppressed(FeatureId(3), false).is_err());
    let failure = session.last_failed_proposal().unwrap();
    assert_eq!(failure.first_failing_feature, Some(FeatureId(4)));
    assert_eq!(failure.attempted_revision, session.revision() + 1);
    for id in [3, 91] {
        assert!(session.set_suppressed(FeatureId(id), true).is_err());
    }
    assert_eq!(session.save_to_string().unwrap(), before);
    assert_eq!(session.final_solid(), Some(&solid));
    assert_eq!(session.feature_revisions(), &revisions);
    assert_eq!(session.solved_sketches(), &snapshots);
    session.undo().unwrap();
    session.undo().unwrap();
    assert_rebuilt_solids(&session, &mixed());
}

#[test]
fn grouped_suppression_retains_explicit_child_and_roundtrips_history() {
    use parametric_cad::codec::{decode_history_log, encode_history_log};
    use parametric_cad::history::Command;
    let mut session = mixed();
    let original = session.final_solid().unwrap().clone();
    let boss = session.solid(FeatureId(4)).unwrap().clone();
    let group = Command::Group {
        label: "suppress".into(),
        commands: [3, 5]
            .map(|id| Command::SetSuppressed {
                feature_id: FeatureId(id),
                suppressed: true,
            })
            .to_vec(),
    };
    session.apply_command(group).unwrap();
    assert_eq!(session.history().cursor(), 1);
    let encoded = session.save_to_string().unwrap();
    assert!(encoded.contains("suppressed=3,5"));
    let log = encode_history_log(session.history(), session.config()).unwrap();
    assert_eq!(
        &decode_history_log(&log, session.config()).unwrap(),
        session.history()
    );
    let mut session = session.save_and_reopen().unwrap();
    session.undo().unwrap();
    assert_rebuilt(session.final_solid().unwrap(), &original);
    session.redo().unwrap();
    session.set_suppressed(FeatureId(3), false).unwrap();
    assert_rebuilt(session.final_solid().unwrap(), &boss);
    assert!(session.solid(FeatureId(5)).is_none());
    assert!(session.solid(FeatureId(6)).is_none());
    session.set_suppressed(FeatureId(5), false).unwrap();
    assert_rebuilt(session.final_solid().unwrap(), &original);
    session.set_suppressed(FeatureId(1), true).unwrap();
    assert!(session.final_solid().is_none());
    assert!(session.intermediate_solids().is_empty());
    assert!(session.solved_sketches().is_empty());
    assert!(session.feature_revisions().is_empty());
}

#[test]
fn stale_face_on_restore_fails_without_publishing_partial_solids() {
    use parametric_cad::settings::ParametricError;
    let mut session = mixed();
    session.set_suppressed(FeatureId(5), true).unwrap();
    let actual = session.save_to_string().unwrap();
    assert!(actual.contains("role=BOSS_WALL:0,local=0"));
    let stale = actual.replace("role=BOSS_WALL:0,local=0", "role=BOSS_WALL:9,local=9");
    let mut session = PartSession::load_from_str(&stale, session.config().clone()).unwrap();
    let before = session.intermediate_solids().clone();
    for attempt in 0..2 {
        let result = if attempt == 0 {
            session.undo()
        } else {
            session.set_suppressed(FeatureId(5), false)
        };
        assert!(
            matches!(
                result,
                Err(ParametricError::MissingReference { feature_id: 5, .. })
            ),
            "{result:?}"
        );
        assert_eq!(session.save_to_string().unwrap(), stale);
        assert_eq!(session.intermediate_solids(), &before);
        assert_eq!(session.final_solid(), before.get(&FeatureId(4)));
    }
}

#[test]
fn suppressing_one_branch_keeps_independent_solid_and_revision() {
    use parametric_cad::history::Command;
    use parametric_cad::model::FeatureKind;
    let mut session = mixed();
    let mut sketch = session.document().feature(FeatureId(1)).unwrap().clone();
    let mut body = session.document().feature(FeatureId(2)).unwrap().clone();
    sketch.id = FeatureId(11);
    body.id = FeatureId(12);
    let FeatureKind::Revolve(spec) = &mut body.kind else {
        panic!("expected revolve")
    };
    spec.sketch = sketch.id;
    session.apply_command(Command::AddFeature(sketch)).unwrap();
    session.apply_command(Command::AddFeature(body)).unwrap();
    let before = session.solid(FeatureId(12)).unwrap().clone();
    let revision = session.feature_revisions()[&FeatureId(12)];
    session.set_suppressed(FeatureId(1), true).unwrap();
    assert_eq!(session.final_solid(), Some(&before));
    assert_eq!(session.intermediate_solids().len(), 1);
    session.edit_dimension(FeatureId(1), "R2", 24.0).unwrap();
    session.set_suppressed(FeatureId(1), false).unwrap();
    assert_eq!(session.feature_revisions()[&FeatureId(12)], revision);
    assert_eq!(session.solid(FeatureId(12)), Some(&before));
    assert!(
        (session
            .solid(FeatureId(2))
            .unwrap()
            .mass_properties()
            .unwrap()
            .volume_mm3
            - base_volume(24.0))
        .abs()
            < 1e-8
    );
}
