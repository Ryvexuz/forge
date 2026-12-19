//! Incremental dependency-DAG cache reuse in `OcctPartSession`.
//!
//! Every committed regeneration must (a) rebuild only the dirty closure of the edit,
//! (b) reuse every other active feature from the cache, and (c) produce exactly the
//! geometry a clean from-scratch `evaluate_document_occt` rebuild produces.

use std::collections::BTreeSet;

use brep_kernel::occt_native::OcctMassProps;
use parametric_cad::history::Command;
use parametric_cad::model::{
    BooleanOpKind, BooleanSpec, CircleSketchSpec, ExtrudeSpec, FeatureId, FeatureKind, FeatureNode,
    SketchPlane,
};
use parametric_cad::occt::{
    BORE_CUT_ID, BORE_SKETCH_ID, BOSS_EXTRUDE_ID, BOSS_FILLET_ID, BOSS_SKETCH_ID,
    FLANGE_EXTRUDE_ID, FLANGE_SKETCH_ID, FlangedBracketParams, MOUNT_HOLES_ID, OcctPartSession,
    OcctRegenStats, evaluate_document_occt,
};
use parametric_cad::settings::ParametricConfig;

const REL_TOL: f64 = 1e-9;
const ABS_TOL: f64 = 1e-6;

fn ids(raw: &[u64]) -> Vec<FeatureId> {
    raw.iter().copied().map(FeatureId).collect()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= ABS_TOL.max(REL_TOL * a.abs().max(b.abs()))
}

fn assert_mass_props_match(label: &str, got: OcctMassProps, want: OcctMassProps) {
    assert!(
        close(got.volume_mm3, want.volume_mm3),
        "{label}: volume {} vs clean {}",
        got.volume_mm3,
        want.volume_mm3
    );
    assert!(
        close(got.surface_area_mm2, want.surface_area_mm2),
        "{label}: area {} vs clean {}",
        got.surface_area_mm2,
        want.surface_area_mm2
    );
    for axis in 0..3 {
        assert!(
            close(got.bbox_min[axis], want.bbox_min[axis]),
            "{label}: bbox_min[{axis}] {} vs clean {}",
            got.bbox_min[axis],
            want.bbox_min[axis]
        );
        assert!(
            close(got.bbox_max[axis], want.bbox_max[axis]),
            "{label}: bbox_max[{axis}] {} vs clean {}",
            got.bbox_max[axis],
            want.bbox_max[axis]
        );
    }
}

fn active_ids(session: &OcctPartSession) -> BTreeSet<FeatureId> {
    let inactive: BTreeSet<FeatureId> = session
        .last_regen_stats()
        .expect("stats")
        .inactive_features
        .iter()
        .copied()
        .collect();
    session
        .document()
        .features
        .iter()
        .map(|n| n.id)
        .filter(|id| !inactive.contains(id))
        .collect()
}

/// Checks the partition invariants and full parity with a clean rebuild.
fn assert_consistent(label: &str, session: &OcctPartSession, cfg: &ParametricConfig) {
    let stats = session.last_regen_stats().expect("stats after commit");
    let evaluated: BTreeSet<FeatureId> = stats.evaluated_features.iter().copied().collect();
    let reused: BTreeSet<FeatureId> = stats.reused_features.iter().copied().collect();
    assert_eq!(
        evaluated.len(),
        stats.evaluated_features.len(),
        "{label}: duplicate evaluated ids"
    );
    assert_eq!(
        reused.len(),
        stats.reused_features.len(),
        "{label}: duplicate reused ids"
    );
    assert!(
        evaluated.is_disjoint(&reused),
        "{label}: evaluated and reused overlap: {stats:?}"
    );
    let union: BTreeSet<FeatureId> = evaluated.union(&reused).copied().collect();
    assert_eq!(
        union,
        active_ids(session),
        "{label}: evaluated ∪ reused != active"
    );
    for id in &stats.inactive_features {
        assert!(
            session.document().feature(*id).is_some(),
            "{label}: inactive feature {id:?} not in document"
        );
    }
    for id in &stats.removed_features {
        assert!(
            session.document().feature(*id).is_none(),
            "{label}: removed feature {id:?} still in document"
        );
    }

    let clean = evaluate_document_occt(session.document(), cfg).expect("clean rebuild");
    let inc = session.eval();
    assert_eq!(
        inc.intermediate_shapes.keys().collect::<Vec<_>>(),
        clean.intermediate_shapes.keys().collect::<Vec<_>>(),
        "{label}: intermediate shape ids differ"
    );
    assert_eq!(
        inc.solved_sketches.keys().collect::<Vec<_>>(),
        clean.solved_sketches.keys().collect::<Vec<_>>(),
        "{label}: solved sketch ids differ"
    );
    for (id, shape) in &inc.intermediate_shapes {
        let got = shape.mass_properties().expect("incremental mass props");
        let want = clean.intermediate_shapes[id]
            .mass_properties()
            .expect("clean mass props");
        assert_mass_props_match(&format!("{label}: feature {}", id.0), got, want);
    }
    match (session.mass_properties(), clean.mass_properties()) {
        (Some(got), Some(want)) => assert_mass_props_match(&format!("{label}: final"), got, want),
        (None, None) => {}
        other => panic!("{label}: final mass props presence differs: {other:?}"),
    }
    assert_eq!(session.counts(), clean.counts(), "{label}: topology counts");

    // Every active feature has a revision; evaluated ones carry the current revision.
    for id in &stats.evaluated_features {
        assert_eq!(
            session.feature_revisions().get(id),
            Some(&session.revision()),
            "{label}: evaluated feature {id:?} revision not bumped"
        );
    }
}

fn circle_sketch(id: u64, center: [f64; 2], radius: f64, dim: &str) -> FeatureNode {
    FeatureNode {
        id: FeatureId(id),
        kind: FeatureKind::CircleSketch(CircleSketchSpec {
            plane: SketchPlane::XY,
            center_u_mm: center[0],
            center_v_mm: center[1],
            radius_mm: radius,
            radius_dim_name: Some(dim.into()),
        }),
    }
}

fn extrude(id: u64, sketch: u64, height: f64, dim: &str) -> FeatureNode {
    FeatureNode {
        id: FeatureId(id),
        kind: FeatureKind::Extrude(ExtrudeSpec {
            sketch: FeatureId(sketch),
            base_solid: None,
            attach_face: None,
            height_mm: height,
            height_dim_name: Some(dim.into()),
            direction_sign: 1,
        }),
    }
}

/// Two independent cylinder branches (1→2 and 3→4) joined by a fuse (5).
fn branching_session(cfg: &ParametricConfig) -> OcctPartSession {
    let mut s = OcctPartSession::new(cfg.clone()).unwrap();
    assert!(s.last_regen_stats().is_none());
    for node in [
        circle_sketch(1, [0.0, 0.0], 10.0, "r_a"),
        extrude(2, 1, 20.0, "h_a"),
        circle_sketch(3, [15.0, 0.0], 8.0, "r_b"),
        extrude(4, 3, 15.0, "h_b"),
        FeatureNode {
            id: FeatureId(5),
            kind: FeatureKind::Boolean(BooleanSpec {
                op: BooleanOpKind::Fuse,
                target_solid: FeatureId(2),
                tool_solid: FeatureId(4),
            }),
        },
    ] {
        s.apply_command(Command::AddFeature(node)).unwrap();
    }
    s
}

#[test]
fn branching_dag_edit_reuses_unrelated_branch_and_matches_clean_rebuild() {
    let cfg = ParametricConfig::default_config().unwrap();
    let mut s = branching_session(&cfg);

    // Appending the fuse only evaluates the fuse itself.
    let stats = s.last_regen_stats().unwrap();
    assert_eq!(stats.evaluated_features, ids(&[5]));
    assert_eq!(stats.reused_features, ids(&[1, 2, 3, 4]));
    assert_consistent("add fuse", &s, &cfg);

    let revs_before = s.feature_revisions().clone();

    // Branch B height edit: branch A untouched.
    s.edit_dimension(FeatureId(4), "h_b", 25.0).unwrap();
    let stats = s.last_regen_stats().unwrap().clone();
    assert_eq!(stats.evaluated_features, ids(&[4, 5]));
    assert_eq!(stats.reused_features, ids(&[1, 2, 3]));
    assert!(stats.removed_features.is_empty());
    assert!(stats.inactive_features.is_empty());
    assert_consistent("edit h_b", &s, &cfg);
    for id in ids(&[1, 2, 3]) {
        assert_eq!(s.feature_revisions()[&id], revs_before[&id]);
    }
    assert_eq!(s.mass_properties().unwrap().bbox_max[2], 25.0);

    // Branch A radius edit: branch B (now at the new height) is reused.
    s.edit_dimension(FeatureId(1), "r_a", 12.0).unwrap();
    let stats = s.last_regen_stats().unwrap().clone();
    assert_eq!(stats.evaluated_features, ids(&[1, 2, 5]));
    assert_eq!(stats.reused_features, ids(&[3, 4]));
    assert_consistent("edit r_a", &s, &cfg);
    assert!((s.mass_properties().unwrap().bbox_min[0] + 12.0).abs() < 1e-6);

    // Undo/redo walk the same incremental path.
    s.undo().unwrap();
    assert_eq!(
        s.last_regen_stats().unwrap().evaluated_features,
        ids(&[1, 2, 5])
    );
    assert_consistent("undo r_a", &s, &cfg);
    s.redo().unwrap();
    assert_consistent("redo r_a", &s, &cfg);

    // Full regeneration reuses nothing and still matches.
    s.regenerate_all().unwrap();
    let stats = s.last_regen_stats().unwrap();
    assert!(stats.reused_features.is_empty());
    assert_eq!(stats.evaluated_features.len(), 5);
    assert_consistent("regenerate_all", &s, &cfg);

    // Reopening a saved session is a from-scratch build.
    let reopened = s.save_and_reopen().unwrap();
    let stats = reopened.last_regen_stats().unwrap();
    assert_eq!(stats.evaluated_features, ids(&[1, 2, 3, 4, 5]));
    assert!(stats.reused_features.is_empty());
    assert_consistent("reopen", &reopened, &cfg);
}

#[test]
fn flanged_bracket_downstream_edit_reuses_upstream_solids() {
    let cfg = ParametricConfig::default_config().unwrap();
    let mut params = FlangedBracketParams::default();
    let mut s = OcctPartSession::flanged_bracket_preset(params, cfg.clone()).unwrap();
    assert_consistent("preset", &s, &cfg);
    let revs_before = s.feature_revisions().clone();

    params.fillet_radius_mm = 3.5;
    s.edit_dimension(BOSS_FILLET_ID, "fillet_r", params.fillet_radius_mm)
        .unwrap();
    let stats = s.last_regen_stats().unwrap().clone();
    assert_eq!(stats.evaluated_features, vec![BOSS_FILLET_ID]);
    assert_eq!(
        stats.reused_features,
        vec![
            FLANGE_SKETCH_ID,
            FLANGE_EXTRUDE_ID,
            BOSS_SKETCH_ID,
            BOSS_EXTRUDE_ID,
            BORE_SKETCH_ID,
            BORE_CUT_ID,
            MOUNT_HOLES_ID,
        ]
    );
    assert_consistent("edit fillet_r", &s, &cfg);
    for id in &stats.reused_features {
        assert_eq!(s.feature_revisions()[id], revs_before[id]);
    }
    assert_eq!(s.feature_revisions()[&BOSS_FILLET_ID], s.revision());
    let vol = s.mass_properties().unwrap().volume_mm3;
    assert!(
        (vol - params.analytic_volume_mm3()).abs() < 1e-2,
        "fillet edit volume {vol} vs analytic {}",
        params.analytic_volume_mm3()
    );

    // A mid-tree edit rebuilds exactly its downstream closure.
    params.bore_radius_mm = 12.0;
    s.edit_dimension(BORE_SKETCH_ID, "bore_r", params.bore_radius_mm)
        .unwrap();
    let stats = s.last_regen_stats().unwrap().clone();
    assert_eq!(
        stats.evaluated_features,
        vec![BORE_SKETCH_ID, BORE_CUT_ID, MOUNT_HOLES_ID, BOSS_FILLET_ID]
    );
    assert_eq!(
        stats.reused_features,
        vec![
            FLANGE_SKETCH_ID,
            FLANGE_EXTRUDE_ID,
            BOSS_SKETCH_ID,
            BOSS_EXTRUDE_ID
        ]
    );
    assert_consistent("edit bore_r", &s, &cfg);
    assert!((s.mass_properties().unwrap().volume_mm3 - params.analytic_volume_mm3()).abs() < 1e-2);
}

#[test]
fn suppress_restore_and_undo_update_cache_cleanly() {
    let cfg = ParametricConfig::default_config().unwrap();
    let mut s =
        OcctPartSession::flanged_bracket_preset(FlangedBracketParams::default(), cfg.clone())
            .unwrap();
    let upstream = vec![
        FLANGE_SKETCH_ID,
        FLANGE_EXTRUDE_ID,
        BOSS_SKETCH_ID,
        BOSS_EXTRUDE_ID,
        BORE_SKETCH_ID,
        BORE_CUT_ID,
    ];

    // Suppress the mounting holes: holes and the dependent fillet go inactive.
    s.set_suppressed(MOUNT_HOLES_ID, true).unwrap();
    let stats = s.last_regen_stats().unwrap().clone();
    assert!(stats.evaluated_features.is_empty());
    assert_eq!(stats.reused_features, upstream);
    assert_eq!(
        stats.inactive_features,
        vec![MOUNT_HOLES_ID, BOSS_FILLET_ID]
    );
    assert!(s.shape(MOUNT_HOLES_ID).is_none());
    assert!(s.shape(BOSS_FILLET_ID).is_none());
    assert_consistent("suppress holes", &s, &cfg);

    // Restore: the purged entries are rebuilt, upstream is reused.
    s.set_suppressed(MOUNT_HOLES_ID, false).unwrap();
    let stats = s.last_regen_stats().unwrap().clone();
    assert_eq!(
        stats.evaluated_features,
        vec![MOUNT_HOLES_ID, BOSS_FILLET_ID]
    );
    assert_eq!(stats.reused_features, upstream);
    assert!(stats.inactive_features.is_empty());
    assert_consistent("restore holes", &s, &cfg);

    // Undo the restore -> suppressed again.
    s.undo().unwrap();
    let stats = s.last_regen_stats().unwrap().clone();
    assert_eq!(
        stats.inactive_features,
        vec![MOUNT_HOLES_ID, BOSS_FILLET_ID]
    );
    assert!(stats.evaluated_features.is_empty());
    assert_consistent("undo restore", &s, &cfg);

    // Undo the suppression -> active again, rebuilt from upstream cache.
    s.undo().unwrap();
    let stats = s.last_regen_stats().unwrap().clone();
    assert_eq!(
        stats.evaluated_features,
        vec![MOUNT_HOLES_ID, BOSS_FILLET_ID]
    );
    assert_eq!(stats.reused_features, upstream);
    assert_consistent("undo suppress", &s, &cfg);

    // Undo the fillet's AddFeature -> it is removed and purged from the cache.
    s.undo().unwrap();
    let stats = s.last_regen_stats().unwrap().clone();
    assert_eq!(stats.removed_features, vec![BOSS_FILLET_ID]);
    assert!(stats.evaluated_features.is_empty());
    assert_eq!(stats.reused_features.len(), 7);
    assert!(s.shape(BOSS_FILLET_ID).is_none());
    assert!(!s.feature_revisions().contains_key(&BOSS_FILLET_ID));
    assert_consistent("undo add fillet", &s, &cfg);

    // Redo re-adds it; only the fillet is evaluated.
    s.redo().unwrap();
    let stats = s.last_regen_stats().unwrap().clone();
    assert_eq!(stats.evaluated_features, vec![BOSS_FILLET_ID]);
    assert!(stats.removed_features.is_empty());
    assert_consistent("redo add fillet", &s, &cfg);
}

#[test]
fn failed_incremental_edit_preserves_cache_and_stats() {
    let cfg = ParametricConfig::default_config().unwrap();
    let mut params = FlangedBracketParams::default();
    let mut s = OcctPartSession::flanged_bracket_preset(params, cfg.clone()).unwrap();

    params.mount_hole_radius_mm = 5.5;
    s.edit_dimension(MOUNT_HOLES_ID, "hole_r", params.mount_hole_radius_mm)
        .unwrap();
    assert_consistent("edit hole_r", &s, &cfg);

    let rev = s.revision();
    let revs = s.feature_revisions().clone();
    let stats: OcctRegenStats = s.last_regen_stats().unwrap().clone();
    let wire = s.save_to_string().unwrap();
    let mp = s.mass_properties().unwrap();
    let counts = s.counts();
    let shape_ids: Vec<FeatureId> = s.eval().intermediate_shapes.keys().copied().collect();

    // Impossible fillet radius fails inside the incremental evaluation.
    assert!(s.edit_dimension(BOSS_FILLET_ID, "fillet_r", 50.0).is_err());
    assert_eq!(
        s.last_failed_proposal().unwrap().first_failing_feature,
        Some(BOSS_FILLET_ID)
    );
    assert_eq!(s.revision(), rev);
    assert_eq!(s.feature_revisions(), &revs);
    assert_eq!(s.last_regen_stats(), Some(&stats));
    assert_eq!(s.save_to_string().unwrap(), wire);
    assert_eq!(s.mass_properties().unwrap(), mp);
    assert_eq!(s.counts(), counts);
    assert_eq!(
        s.eval()
            .intermediate_shapes
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        shape_ids
    );
    assert_consistent("after failed edit", &s, &cfg);

    // The preserved cache still drives a correct follow-up incremental edit.
    params.fillet_radius_mm = 3.0;
    s.edit_dimension(BOSS_FILLET_ID, "fillet_r", params.fillet_radius_mm)
        .unwrap();
    let stats = s.last_regen_stats().unwrap();
    assert_eq!(stats.evaluated_features, vec![BOSS_FILLET_ID]);
    assert_eq!(stats.reused_features.len(), 7);
    assert_eq!(s.revision(), rev + 1);
    assert_consistent("follow-up edit", &s, &cfg);
    let vol = s.mass_properties().unwrap().volume_mm3;
    assert!(
        (vol - params.analytic_volume_mm3()).abs() < 1e-2,
        "follow-up volume {vol} vs analytic {}",
        params.analytic_volume_mm3()
    );
}
