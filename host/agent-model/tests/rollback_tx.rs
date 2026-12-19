//! Strict rollback leaves the session untouched; non-strict commits with warnings; tx ops.

mod common;

use agent_api::JsonValue;
use agent_model::{BrepBackend, ErrorCode, EvalOptions, ModelSession, TxOp};
use brep_kernel::occt_native::StepWriteSchema;
use common::{FLANGED_PLATE, backends, get, session, text};

/// Everything observable about a session: status, every part summary and its STL bytes.
fn fingerprint(s: &ModelSession) -> (String, Vec<(String, String, Vec<u8>)>) {
    let parts = s
        .part_names()
        .into_iter()
        .map(|n| {
            let p = s.part(&n).unwrap();
            let summary = text(&agent_model::diff::part_entry(p, None, None, true));
            (n, summary, p.body.stl_bytes().unwrap())
        })
        .collect();
    (text(&s.status_json()), parts)
}

#[test]
fn bad_edits_roll_back_with_structured_errors() {
    for backend in backends() {
        let mut s = session(backend);
        s.eval(FLANGED_PLATE, &EvalOptions::default())
            .expect("baseline builds");
        let before = fingerprint(&s);
        let step_before = s
            .part("part")
            .unwrap()
            .body
            .step_bytes(StepWriteSchema::Ap214Is)
            .unwrap();

        // (code, expected error code, line, col (0: any), stmt)
        let cases: &[(&str, ErrorCode, usize, usize, Option<usize>)] = &[
            (
                "part = part | holes(d=3, at=[(5,5)])\npart = box(1, 2",
                ErrorCode::ParseError,
                2,
                16,
                None,
            ),
            (
                "part = part | holes(d=3, at=[(5,5)])\nx = prat | move(1, 0, 0)",
                ErrorCode::UnknownName,
                2,
                5,
                Some(2),
            ),
            (
                "part = part | fillett(r=1)",
                ErrorCode::UnknownFunction,
                1,
                15,
                Some(1),
            ),
            (
                "part = part | holes(d=3, at=[(5,5)], dpeth=2)",
                ErrorCode::UnknownKey,
                1,
                38,
                Some(1),
            ),
            (
                "part = part | move(0, 0, 0)\nq = box(10, 0, 5)",
                ErrorCode::BadArgument,
                2,
                13,
                Some(2),
            ),
            (
                "part = part | holes(d=3, at=[(500, 5)])",
                ErrorCode::BadArgument,
                1,
                29,
                Some(1),
            ),
            (
                "part = part | rotate(z, 5mm)",
                ErrorCode::UnitError,
                1,
                25,
                Some(1),
            ),
            (
                "kernel mesh\nm = box(5, 5, 5)\npart = part | union(m)",
                ErrorCode::KernelMismatch,
                3,
                15,
                Some(3),
            ),
            (
                "kernel mesh\nm = extrude(rect(5, 5), 3)",
                ErrorCode::RequiresBrep,
                2,
                5,
                Some(2),
            ),
            (
                "far = box(5, 5, 5, at=(500, 0, 0))\npart = part | intersect(far)",
                ErrorCode::KernelError,
                2,
                0,
                Some(2),
            ),
            ("units furlong", ErrorCode::UnitError, 1, 7, Some(1)),
            ("box = box(1, 1, 1)", ErrorCode::BadArgument, 1, 1, Some(1)),
        ];
        for (code, want, line, col, stmt) in cases {
            let err = s
                .eval(code, &EvalOptions::default())
                .expect_err(&format!("`{code}` must fail"));
            // Intersecting disjoint solids fails in the kernel (faceted) or at the gate (OCCT).
            let code_ok = err.code == *want
                || (*want == ErrorCode::KernelError && err.code == ErrorCode::GateFailed);
            assert!(code_ok, "`{code}`: got {err}");
            let pos = err
                .pos
                .unwrap_or_else(|| panic!("`{code}`: no position in {err}"));
            assert_eq!(pos.line, *line, "`{code}`: {err}");
            if *col != 0 {
                assert_eq!(pos.col, *col, "`{code}`: {err}");
            }
            assert_eq!(err.stmt, *stmt, "`{code}`: {err}");
            assert!(
                err.hint.as_deref().is_some_and(|h| !h.is_empty()),
                "`{code}` has a hint"
            );
            let j = err.to_json(true);
            assert_eq!(get(&j, &["ok"]), &JsonValue::Bool(false));
            assert_eq!(get(&j, &["rolled_back"]), &JsonValue::Bool(true));
            assert_eq!(get(&j, &["code"]).as_str(), Some(err.code.as_str()));
            // Session untouched: same rev, parts, summaries, geometry.
            assert_eq!(fingerprint(&s), before, "`{code}` leaked state");
        }
        let step_after = s
            .part("part")
            .unwrap()
            .body
            .step_bytes(StepWriteSchema::Ap214Is)
            .unwrap();
        if backend == BrepBackend::Faceted {
            assert_eq!(
                step_before, step_after,
                "faceted STEP is byte-identical after rollbacks"
            );
        }
        assert_eq!(s.rev(), 1);
        assert_eq!(s.undo_depth(), 1);
    }
}

#[test]
fn gate_failure_reports_findings_and_stale_rev_is_refused() {
    let mut s = session(BrepBackend::Faceted);
    s.eval("a = box(10, 10, 10)", &EvalOptions::default())
        .unwrap();
    let e = s
        .eval(
            "a = a | move(1, 0, 0)",
            &EvalOptions {
                expected_rev: Some(0),
                ..EvalOptions::default()
            },
        )
        .unwrap_err();
    assert_eq!(e.code, ErrorCode::TxError);
    assert!(e.message.contains("stale"));
    // Touching only along an edge gives a non-manifold result, which is refused.
    let e = s
        .eval(
            "b = box(10, 10, 10, at=(10, 10, 0))\nc = a | union(b)",
            &EvalOptions::default(),
        )
        .unwrap_err();
    assert!(
        matches!(e.code, ErrorCode::KernelError | ErrorCode::GateFailed),
        "{e}"
    );
    assert_eq!(e.stmt, Some(2));
    assert_eq!(s.part_names(), ["a"]);
}

#[test]
fn non_strict_commits_prefix_and_warns() {
    let mut s = session(BrepBackend::Faceted);
    let opts = EvalOptions {
        strict: false,
        ..EvalOptions::default()
    };
    let d = s
        .eval(
            "a = box(10, 10, 10)\nb = nope | move(1, 0, 0)\nc = box(1, 1, 1)",
            &opts,
        )
        .unwrap();
    assert_eq!(get(&d, &["changed"]).as_array().unwrap().len(), 1);
    let warn = get(&d, &["warn"]).as_array().unwrap();
    assert!(
        warn[0].as_str().unwrap().contains("statement 2"),
        "{}",
        text(&d)
    );
    assert_eq!(s.part_names(), ["a"]);
    assert_eq!(s.rev(), 1);
}

#[test]
fn tx_checkpoint_rollback_undo_redo_reset_status() {
    for backend in backends() {
        let mut s = session(backend);
        s.eval("a = box(10, 10, 10)", &EvalOptions::default())
            .unwrap();
        let cp = s.tx(TxOp::Checkpoint, Some("base"), None).unwrap();
        assert_eq!(get(&cp, &["checkpoints"]).as_array().unwrap().len(), 1);
        s.eval("a = a | holes(d=4, at=[(5, 5)])", &EvalOptions::default())
            .unwrap();
        s.eval("b = cylinder(d=4, h=4)", &EvalOptions::default())
            .unwrap();
        let st = s.tx(TxOp::Status, None, None).unwrap();
        assert_eq!(get(&st, &["rev"]).as_i64(), Some(3));
        assert_eq!(get(&st, &["undo"]).as_i64(), Some(3));
        assert_eq!(get(&st, &["parts"]).as_array().unwrap().len(), 2);

        // undo removes b
        let u = s.tx(TxOp::Undo, None, None).unwrap();
        assert_eq!(get(&u, &["op"]).as_str(), Some("undo"));
        assert_eq!(
            get(&u, &["removed"]).as_array().unwrap()[0].as_str(),
            Some("b")
        );
        assert_eq!(
            (get(&u, &["undo"]).as_i64(), get(&u, &["redo"]).as_i64()),
            (Some(2), Some(1))
        );
        assert_eq!(s.part_names(), ["a"]);
        // redo restores it
        let r = s.tx(TxOp::Redo, None, None).unwrap();
        assert_eq!(
            get(&r, &["changed"]).as_array().unwrap()[0].as_str(),
            Some("b")
        );
        assert_eq!(s.part_names(), ["a", "b"]);
        let vol_with_hole = s.part("a").unwrap().summary.volume_mm3;

        // rollback to the checkpoint: a loses its hole, b disappears; diff shows the delta
        let rb = s.tx(TxOp::Rollback, Some("base"), None).unwrap();
        assert_eq!(
            get(&rb, &["changed"]).as_array().unwrap()[0].as_str(),
            Some("a")
        );
        let dv = get(&rb, &["a", "d_volume_mm3"]).as_f64().unwrap();
        assert!(dv > 0.0);
        assert!((s.part("a").unwrap().summary.volume_mm3 - 1000.0).abs() < 1e-6);
        assert!(vol_with_hole < 1000.0);
        assert_eq!(s.part_names(), ["a"]);
        // rollback itself is undoable
        s.tx(TxOp::Undo, None, None).unwrap();
        assert_eq!(s.part_names(), ["a", "b"]);

        // reset clears everything (undoable too); checkpoints survive
        let rs = s.tx(TxOp::Reset, None, None).unwrap();
        assert_eq!(get(&rs, &["removed"]).as_array().unwrap().len(), 2);
        assert!(s.part_names().is_empty());
        s.tx(TxOp::Undo, None, None).unwrap();
        assert_eq!(s.part_names(), ["a", "b"]);
        s.tx(TxOp::Rollback, None, None).unwrap();
        assert_eq!(s.part_names(), ["a"]);

        // redo is cleared by a new commit; undo past the start fails cleanly
        s.eval("z = box(1, 1, 1)", &EvalOptions::default()).unwrap();
        assert_eq!(
            s.tx(TxOp::Redo, None, None).unwrap_err().code,
            ErrorCode::TxError
        );
        let mut fresh = session(backend);
        assert_eq!(
            fresh.tx(TxOp::Undo, None, None).unwrap_err().code,
            ErrorCode::TxError
        );
        assert_eq!(
            fresh.tx(TxOp::Rollback, None, None).unwrap_err().code,
            ErrorCode::TxError
        );
        assert_eq!(
            fresh
                .tx(TxOp::Rollback, Some("nope"), None)
                .unwrap_err()
                .code,
            ErrorCode::TxError
        );
        assert_eq!(
            fresh
                .tx(TxOp::Checkpoint, Some("../x"), None)
                .unwrap_err()
                .code,
            ErrorCode::BadArgument
        );
    }
}
