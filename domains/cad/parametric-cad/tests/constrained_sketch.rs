//! GAP3-05 / C02: `constraint-sketch` driven feature tree regeneration on live OCCT.
//!
//! A 12-constraint flanged L-bracket profile is solved by the `constraint-sketch` crate,
//! extruded, and cut by a second constrained sketch. A single driving-dimension edit must
//! regenerate the downstream extrude and cut (faces, bounds, exact volume); over- and
//! under-constrained edits must fail with DOF diagnostics while preserving the prior solid.

use parametric_cad::codec::{decode_history_log, encode_history_log};
use parametric_cad::constrained_sketch::{
    ConstraintStatus, analyse_constrained_sketch, solve_constrained_sketch_points,
};
use parametric_cad::history::{Command, CommandHistory};
use parametric_cad::model::{
    ConstrainedSketchSpec, ExtrudeCutSpec, ExtrudeSpec, FeatureId, FeatureKind, FeatureNode,
    GeometricConstraint, PartDocument, SketchPlane, SketchPoint, SketchSegment,
};
use parametric_cad::occt::OcctPartSession;
use parametric_cad::settings::{ParametricConfig, ParametricError};

const BRACKET_SKETCH: FeatureId = FeatureId(1);
const BRACKET_EXTRUDE: FeatureId = FeatureId(2);
const SLOT_SKETCH: FeatureId = FeatureId(3);
const SLOT_CUT: FeatureId = FeatureId(4);

/// Driving dimensions of the bracket (mm).
#[derive(Clone, Copy, Debug)]
struct Bracket {
    flange_w: f64,
    flange_t: f64,
    web_t: f64,
    height: f64,
    depth: f64,
    slot_x: f64,
    slot_z: f64,
    slot_w: f64,
    slot_h: f64,
}

impl Bracket {
    fn new() -> Self {
        Self {
            flange_w: 80.0,
            flange_t: 10.0,
            web_t: 12.0,
            height: 60.0,
            depth: 40.0,
            slot_x: 50.0,
            slot_z: 15.0,
            slot_w: 20.0,
            slot_h: 10.0,
        }
    }

    /// L-profile area x extrude depth, minus the rectangular slot through the flange.
    fn volume(&self) -> f64 {
        let profile = self.flange_w * self.flange_t + (self.height - self.flange_t) * self.web_t;
        profile * self.depth - self.slot_w * self.slot_h * self.flange_t
    }
}

fn pt(id: u32, x: f64, y: f64) -> SketchPoint {
    SketchPoint { id, x, y }
}

fn closed_loop(ids: &[u32]) -> Vec<SketchSegment> {
    (0..ids.len())
        .map(|i| SketchSegment {
            id: i as u32,
            start: ids[i],
            end: ids[(i + 1) % ids.len()],
        })
        .collect()
}

fn dist(p1: u32, p2: u32, value_mm: f64, name: &str) -> GeometricConstraint {
    GeometricConstraint::Distance {
        p1,
        p2,
        value_mm,
        dim_name: Some(name.to_string()),
    }
}

/// The L-bracket cross-section on XY. Starting guesses are deliberately perturbed off the
/// solution so the solver has real work to do.
///
/// ```text
///  P5 ____ P4
///    |    |
///    |    |P3_____________ P2
///    |                    |
///  P0|____________________|P1     (O is a construction point coincident with P0)
/// ```
fn bracket_sketch(b: &Bracket) -> ConstrainedSketchSpec {
    use GeometricConstraint::*;
    ConstrainedSketchSpec {
        plane: SketchPlane::XY,
        points: vec![
            pt(0, 0.7, -0.4),
            pt(1, 77.0, 1.5),
            pt(2, 78.5, 11.2),
            pt(3, 13.1, 9.4),
            pt(4, 11.0, 58.7),
            pt(5, -0.9, 61.3),
            pt(100, 0.3, 0.2),
        ],
        segments: closed_loop(&[0, 1, 2, 3, 4, 5]),
        constraints: vec![
            Fix {
                point: 100,
                x: 0.0,
                y: 0.0,
            },
            Coincident { p1: 0, p2: 100 },
            Horizontal { segment: 0 },
            Vertical { segment: 1 },
            Parallel {
                segment_a: 2,
                segment_b: 0,
            },
            Vertical { segment: 3 },
            Horizontal { segment: 4 },
            Perpendicular {
                segment_a: 5,
                segment_b: 0,
            },
            dist(0, 1, b.flange_w, "flange_w"),
            dist(1, 2, b.flange_t, "flange_t"),
            dist(4, 5, b.web_t, "web_t"),
            dist(5, 0, b.height, "height"),
        ],
    }
}

/// Rectangular slot on the XZ plane (u = X, v = Z), cut through the flange along Y.
fn slot_sketch(b: &Bracket) -> ConstrainedSketchSpec {
    use GeometricConstraint::*;
    ConstrainedSketchSpec {
        plane: SketchPlane::XZ,
        points: vec![
            pt(0, b.slot_x + 0.5, b.slot_z - 0.3),
            pt(1, b.slot_x + b.slot_w - 1.0, b.slot_z + 0.4),
            pt(2, b.slot_x + b.slot_w + 0.6, b.slot_z + b.slot_h - 0.2),
            pt(3, b.slot_x - 0.4, b.slot_z + b.slot_h + 0.7),
        ],
        segments: closed_loop(&[0, 1, 2, 3]),
        constraints: vec![
            Fix {
                point: 0,
                x: b.slot_x,
                y: b.slot_z,
            },
            Horizontal { segment: 0 },
            Vertical { segment: 1 },
            Parallel {
                segment_a: 2,
                segment_b: 0,
            },
            Perpendicular {
                segment_a: 3,
                segment_b: 0,
            },
            dist(0, 1, b.slot_w, "slot_w"),
            dist(1, 2, b.slot_h, "slot_h"),
        ],
    }
}

fn bracket_commands(b: &Bracket) -> Vec<Command> {
    vec![
        Command::AddFeature(FeatureNode {
            id: BRACKET_SKETCH,
            kind: FeatureKind::ConstrainedSketch(bracket_sketch(b)),
        }),
        Command::AddFeature(FeatureNode {
            id: BRACKET_EXTRUDE,
            kind: FeatureKind::Extrude(ExtrudeSpec {
                sketch: BRACKET_SKETCH,
                base_solid: None,
                attach_face: None,
                height_mm: b.depth,
                height_dim_name: Some("depth".into()),
                direction_sign: 1,
            }),
        }),
        Command::AddFeature(FeatureNode {
            id: SLOT_SKETCH,
            kind: FeatureKind::ConstrainedSketch(slot_sketch(b)),
        }),
        Command::AddFeature(FeatureNode {
            id: SLOT_CUT,
            kind: FeatureKind::ExtrudeCut(ExtrudeCutSpec {
                sketch: SLOT_SKETCH,
                target_solid: BRACKET_EXTRUDE,
                depth_mm: 1.0,
                depth_dim_name: None,
                direction_sign: 1,
                through_all: true,
            }),
        }),
    ]
}

fn config() -> ParametricConfig {
    ParametricConfig::default_config().expect("load default parametric config")
}

fn build_session(b: &Bracket) -> OcctPartSession {
    let mut session = OcctPartSession::new(config()).expect("new OCCT session");
    for cmd in bracket_commands(b) {
        session.apply_command(cmd).expect("apply bracket command");
    }
    session
}

fn assert_close(actual: f64, expected: f64, tol: f64, what: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{what}: got {actual}, expected {expected} (tol {tol})"
    );
}

fn assert_bracket_solid(session: &OcctPartSession, b: &Bracket, stage: &str) {
    let shape = session.final_shape().expect("final shape");
    assert!(shape.is_valid().unwrap(), "{stage}: OCCT shape invalid");
    let counts = session.counts().expect("counts");
    assert!(counts.is_closed_solid, "{stage}: not a closed solid");
    assert_eq!(counts.solids, 1, "{stage}: solid count");
    // 6 L-prism side faces + 2 caps + 4 slot walls.
    assert_eq!(counts.faces, 12, "{stage}: face count");
    let mp = session.mass_properties().expect("mass props");
    assert_close(mp.volume_mm3, b.volume(), 1e-3, &format!("{stage}: volume"));
    assert_close(mp.bbox_min[0], 0.0, 1e-6, &format!("{stage}: bbox min x"));
    assert_close(mp.bbox_min[1], 0.0, 1e-6, &format!("{stage}: bbox min y"));
    assert_close(
        mp.bbox_max[0],
        b.flange_w,
        1e-6,
        &format!("{stage}: bbox max x"),
    );
    assert_close(
        mp.bbox_max[1],
        b.height,
        1e-6,
        &format!("{stage}: bbox max y"),
    );
    assert_close(
        mp.bbox_max[2],
        b.depth,
        1e-6,
        &format!("{stage}: bbox max z"),
    );
}

#[test]
fn bracket_sketch_is_fully_constrained_and_solves_to_exact_geometry() {
    let cfg = config();
    let b = Bracket::new();
    let spec = bracket_sketch(&b);
    assert!(
        spec.constraints.len() >= 10,
        "acceptance needs 10+ constraints"
    );

    let diag = analyse_constrained_sketch(&spec, &cfg).expect("analyse");
    assert_eq!(diag.status, ConstraintStatus::FullyConstrained);
    assert_eq!(diag.unknowns, 14);
    assert_eq!(diag.equations, 14);
    assert_eq!(diag.rank, 14);
    assert_eq!(diag.dof, 0);
    assert!(diag.redundant_constraints.is_empty());
    assert!(diag.residual_inf > 0.1, "starting guess must be perturbed");

    let solved = solve_constrained_sketch_points(&spec, &cfg).expect("solve bracket");
    let expected = [
        (0, [0.0, 0.0]),
        (1, [b.flange_w, 0.0]),
        (2, [b.flange_w, b.flange_t]),
        (3, [b.web_t, b.flange_t]),
        (4, [b.web_t, b.height]),
        (5, [0.0, b.height]),
        (100, [0.0, 0.0]),
    ];
    for (id, [x, y]) in expected {
        let p = solved[&id];
        assert_close(p[0], x, 1e-8, &format!("P{id}.x"));
        assert_close(p[1], y, 1e-8, &format!("P{id}.y"));
    }
}

#[test]
fn dof_diagnostics_reject_under_and_over_constrained_sketches() {
    let cfg = config();
    let b = Bracket::new();

    // Under-constrained: drop the web thickness dimension -> exactly one DOF remains.
    let mut under = bracket_sketch(&b);
    under.constraints.remove(10);
    let diag = analyse_constrained_sketch(&under, &cfg).expect("analyse under");
    assert_eq!(diag.status, ConstraintStatus::Underconstrained);
    assert_eq!(diag.dof, 1);
    assert_eq!(diag.rank, 13);
    let err = solve_constrained_sketch_points(&under, &cfg).unwrap_err();
    let msg = err.to_string();
    assert!(
        matches!(err, ParametricError::SketchSolveFailed { .. }) && msg.contains("dof=1"),
        "unexpected under-constrained error: {msg}"
    );

    // Over-constrained (redundant): Vertical on the web's outer edge is implied by
    // Perpendicular(seg5, seg0) + Horizontal(seg0).
    let mut redundant = bracket_sketch(&b);
    redundant
        .constraints
        .push(GeometricConstraint::Vertical { segment: 5 });
    let diag = analyse_constrained_sketch(&redundant, &cfg).expect("analyse redundant");
    assert_eq!(diag.status, ConstraintStatus::Overconstrained);
    assert_eq!(diag.redundant_constraints, vec![12]);
    let msg = solve_constrained_sketch_points(&redundant, &cfg)
        .unwrap_err()
        .to_string();
    assert!(
        msg.contains("over-constrained") && msg.contains("[12]"),
        "{msg}"
    );

    // Over-constrained (conflicting): a diagonal that contradicts the driving dimensions.
    let mut conflicting = bracket_sketch(&b);
    conflicting.constraints.push(dist(0, 2, 5.0, "diag"));
    let diag = analyse_constrained_sketch(&conflicting, &cfg).expect("analyse conflicting");
    assert_eq!(diag.status, ConstraintStatus::Overconstrained);
    assert_eq!(diag.redundant_constraints, vec![12]);
    assert!(solve_constrained_sketch_points(&conflicting, &cfg).is_err());

    // Structural validation: unknown segment, duplicate dimension name, self-parallel.
    let mut bad = bracket_sketch(&b);
    bad.constraints
        .push(GeometricConstraint::Horizontal { segment: 42 });
    assert!(matches!(
        analyse_constrained_sketch(&bad, &cfg),
        Err(ParametricError::InvalidInput { .. })
    ));
    let mut dup = bracket_sketch(&b);
    dup.constraints.push(dist(2, 3, 68.0, "flange_w"));
    assert!(matches!(
        analyse_constrained_sketch(&dup, &cfg),
        Err(ParametricError::DuplicateId { .. })
    ));
    let mut self_par = bracket_sketch(&b);
    self_par.constraints.push(GeometricConstraint::Parallel {
        segment_a: 1,
        segment_b: 1,
    });
    assert!(analyse_constrained_sketch(&self_par, &cfg).is_err());
}

#[test]
fn constrained_bracket_extrude_cut_regenerates_on_driving_dimension_edit() {
    let mut b = Bracket::new();
    let mut session = build_session(&b);
    assert_bracket_solid(&session, &b, "baseline");
    // The slot genuinely removed material from the extruded bracket.
    let extrude_vol = session
        .eval()
        .shape(BRACKET_EXTRUDE)
        .unwrap()
        .mass_properties()
        .unwrap()
        .volume_mm3;
    assert_close(
        extrude_vol - b.volume(),
        b.slot_w * b.slot_h * b.flange_t,
        1e-3,
        "slot volume",
    );
    let base_area = session.mass_properties().unwrap().surface_area_mm2;
    let base_rev = session.revision();

    // One driving dimension edit: flange_w 80 -> 100.
    b.flange_w = 100.0;
    session
        .edit_dimension(BRACKET_SKETCH, "flange_w", b.flange_w)
        .expect("edit flange_w");
    let edit_rev = session.revision();
    assert_eq!(edit_rev, base_rev + 1);
    assert_bracket_solid(&session, &b, "flange_w edit");
    let revs = session.feature_revisions();
    for downstream in [BRACKET_SKETCH, BRACKET_EXTRUDE, SLOT_CUT] {
        assert_eq!(
            revs[&downstream], edit_rev,
            "feature {} not regenerated",
            downstream.0
        );
    }
    assert!(
        revs[&SLOT_SKETCH] < edit_rev,
        "independent slot sketch must not be dirtied"
    );
    // Flange top/bottom faces grew by 20 x depth each and both caps by 20 x flange_t; the
    // flange end face and slot walls are unchanged.
    let area = session.mass_properties().unwrap().surface_area_mm2;
    assert_close(
        area - base_area,
        2.0 * 20.0 * (b.depth + b.flange_t),
        1e-3,
        "surface area delta",
    );

    // Edit the cut's own driving dimension: slot_w 20 -> 30.
    b.slot_w = 30.0;
    session
        .edit_dimension(SLOT_SKETCH, "slot_w", b.slot_w)
        .expect("edit slot_w");
    assert_bracket_solid(&session, &b, "slot_w edit");

    // Clean rebuild and PCAD_V1 round-trip reproduce the same solid.
    let encoded = session.save_to_string().expect("encode");
    assert!(encoded.contains("kind=CONSTRAINED_SKETCH"));
    assert!(encoded.contains("GCON kind=PERPENDICULAR seg_a=5 seg_b=0"));
    let reopened = OcctPartSession::load_from_str(&encoded, config()).expect("reopen");
    // Malformed constraint records fail closed.
    for (from, to) in [
        ("GCON kind=PERPENDICULAR", "GCON kind=SKEW"),
        ("dim=\"slot_w\"", "dim=\"slot_w\" extra=1"),
        ("constraints=12", "constraints=13"),
        ("GCON kind=HORIZONTAL seg=0", "GCON kind=HORIZONTAL seg=99"),
    ] {
        assert!(encoded.contains(from), "{from}");
        let bad = encoded.replacen(from, to, 1);
        assert!(
            OcctPartSession::load_from_str(&bad, config()).is_err(),
            "corrupted `{to}` must be rejected"
        );
    }
    assert_eq!(reopened.save_to_string().unwrap(), encoded);
    assert_bracket_solid(&reopened, &b, "reopened");

    // Undo both edits restores the baseline geometry exactly.
    session.undo().expect("undo slot_w");
    session.undo().expect("undo flange_w");
    assert_bracket_solid(&session, &Bracket::new(), "undo");
    session.redo().expect("redo flange_w");
    b.slot_w = 20.0;
    assert_bracket_solid(&session, &b, "redo");
}

#[test]
fn over_constrained_edit_fails_and_preserves_prior_solid() {
    let b = Bracket::new();
    let mut session = build_session(&b);
    let snapshot = session.save_to_string().unwrap();
    let rev = session.revision();
    let revs = session.feature_revisions().clone();
    let mp = session.mass_properties().unwrap();

    let assert_unchanged = |s: &OcctPartSession, stage: &str| {
        assert_eq!(s.save_to_string().unwrap(), snapshot, "{stage}: document");
        assert_eq!(s.revision(), rev, "{stage}: revision");
        assert_eq!(s.feature_revisions(), &revs, "{stage}: feature revisions");
        assert_eq!(s.mass_properties().unwrap(), mp, "{stage}: prior solid");
        assert_bracket_solid(s, &b, stage);
    };

    // Redundant constraint edit.
    let err = session
        .apply_command(Command::AddSketchConstraint {
            feature_id: BRACKET_SKETCH,
            constraint: GeometricConstraint::Vertical { segment: 5 },
        })
        .unwrap_err();
    assert!(err.to_string().contains("over-constrained"), "{err}");
    assert_unchanged(&session, "redundant edit");
    let failed = session.last_failed_proposal().expect("failure recorded");
    assert_eq!(failed.first_failing_feature, Some(BRACKET_SKETCH));
    assert_eq!(failed.attempted_revision, rev + 1);

    // Conflicting dimension edit.
    let err = session
        .apply_command(Command::AddSketchConstraint {
            feature_id: BRACKET_SKETCH,
            constraint: dist(0, 2, 5.0, "diag"),
        })
        .unwrap_err();
    assert!(err.to_string().contains("over-constrained"), "{err}");
    assert_unchanged(&session, "conflicting edit");

    // Constraint aimed at a non-constrained-sketch feature is rejected before evaluation.
    assert!(
        session
            .apply_command(Command::AddSketchConstraint {
                feature_id: BRACKET_EXTRUDE,
                constraint: GeometricConstraint::Horizontal { segment: 0 },
            })
            .is_err()
    );
    assert_unchanged(&session, "wrong feature kind");

    // Unknown driving dimension.
    assert!(
        session
            .edit_dimension(BRACKET_SKETCH, "no_such_dim", 5.0)
            .is_err()
    );
    assert_unchanged(&session, "unknown dimension");

    // The session is still live: a valid edit succeeds after the failures.
    let mut wider = b;
    wider.flange_w = 90.0;
    session
        .edit_dimension(BRACKET_SKETCH, "flange_w", wider.flange_w)
        .expect("valid edit after failures");
    assert_bracket_solid(&session, &wider, "post-failure edit");
}

#[test]
fn grouped_add_constraint_completes_sketch_and_round_trips_history() {
    let cfg = config();
    let b = Bracket::new();
    // Author the sketch one dimension short, then complete it in the same group: the
    // group is evaluated atomically, so the intermediate under-constrained state is legal.
    let mut partial = bracket_sketch(&b);
    let web = partial.constraints.remove(10);
    let mut cmds = bracket_commands(&b);
    cmds[0] = Command::Group {
        label: "author_bracket".into(),
        commands: vec![
            Command::AddFeature(FeatureNode {
                id: BRACKET_SKETCH,
                kind: FeatureKind::ConstrainedSketch(partial.clone()),
            }),
            Command::AddSketchConstraint {
                feature_id: BRACKET_SKETCH,
                constraint: web.clone(),
            },
        ],
    };

    // Adding the under-constrained sketch on its own fails with a DOF diagnostic.
    let mut lone = OcctPartSession::new(cfg.clone()).unwrap();
    let err = lone
        .apply_command(Command::AddFeature(FeatureNode {
            id: BRACKET_SKETCH,
            kind: FeatureKind::ConstrainedSketch(partial),
        }))
        .unwrap_err();
    assert!(err.to_string().contains("under-constrained"), "{err}");
    assert!(lone.document().features.is_empty());

    let mut session = OcctPartSession::new(cfg.clone()).unwrap();
    for cmd in cmds.clone() {
        session.apply_command(cmd).expect("apply grouped bracket");
    }
    assert_bracket_solid(&session, &b, "grouped");

    // Undo then redo of the group regenerates identically.
    let features = session.document().features.clone();
    let history = session.history().clone();
    let rev = session.revision();
    for _ in 0..4 {
        session.undo().expect("undo");
    }
    assert!(session.document().features.is_empty());
    for _ in 0..4 {
        session.redo().expect("redo");
    }
    assert_eq!(session.document().features, features);
    assert_eq!(session.history(), &history);
    assert_eq!(session.revision(), rev + 8);
    assert_bracket_solid(&session, &b, "group redo");

    // History log codec round-trip for both ADD_SKETCH_CONSTRAINT encodings.
    let mut hist = CommandHistory::new();
    let mut doc = PartDocument::new();
    for cmd in cmds {
        hist.apply_and_record(&mut doc, cmd, &cfg).unwrap();
    }
    let standalone = Command::AddSketchConstraint {
        feature_id: SLOT_SKETCH,
        constraint: GeometricConstraint::Coincident { p1: 0, p2: 3 },
    };
    hist.apply_and_record(&mut doc, standalone.clone(), &cfg)
        .unwrap();
    let log = encode_history_log(&hist, &cfg).unwrap();
    assert!(log.contains("op=ADD_SKETCH_CONSTRAINT feature_id=3"));
    assert!(log.contains("GROUP_SUB idx=1 op=ADD_SKETCH_CONSTRAINT feature_id=1"));
    let decoded = decode_history_log(&log, &cfg).unwrap();
    assert_eq!(decoded, hist);

    // Undo of the standalone constraint removes exactly that constraint again.
    match &doc.feature(SLOT_SKETCH).unwrap().kind {
        FeatureKind::ConstrainedSketch(s) => {
            assert_eq!(
                s.constraints.last(),
                Some(&GeometricConstraint::Coincident { p1: 0, p2: 3 })
            )
        }
        other => panic!("unexpected kind {other:?}"),
    }
    hist.undo_document(&mut doc, &cfg).unwrap();
    match &doc.feature(SLOT_SKETCH).unwrap().kind {
        FeatureKind::ConstrainedSketch(s) => assert_eq!(s.constraints, slot_sketch(&b).constraints),
        other => panic!("unexpected kind {other:?}"),
    }
}
