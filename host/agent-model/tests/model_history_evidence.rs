//! Exercise changes that can leave all geometry handles untouched.
mod common;

use agent_api::JsonValue;
use agent_model::{
    BrepBackend, EvalOptions, InspectRequest, KernelTag, ModelSession, SessionConfig, TxOp,
    eval::Value,
    inspect::inspect,
    session::{LengthUnit, MAX_LOG_ENTRIES},
};
use common::{get, s, session};

fn history(model: &ModelSession) -> Vec<JsonValue> {
    let result = inspect(
        model,
        &InspectRequest {
            what: Some("history".into()),
            ..Default::default()
        },
    )
    .unwrap();
    get(&result, &["log"]).as_array().unwrap().to_vec()
}

fn check_label(diff: &JsonValue, label: Option<&str>) {
    assert_eq!(get(diff, &["changed"]).as_array().unwrap(), &[s("plate")]);
    let part = get(diff, &["plate"]);
    assert_eq!(get(part, &["label"]), &label.map_or(JsonValue::Null, s));
    assert!(part.get("d_volume_mm3").is_none());
    assert!(part.get("features_added").is_none());
}

#[test]
fn label_only_eval_and_history_transitions_report_the_new_label_or_its_removal() {
    let mut model = session(BrepBackend::Faceted);
    model
        .eval("plate=box(4, 5, 6)", &EvalOptions::default())
        .unwrap();
    let uid = model.part("plate").unwrap().uid;
    let features = model.part("plate").unwrap().features.clone();
    model
        .tx(TxOp::Checkpoint, Some("unlabelled"), Some(1))
        .unwrap();
    let change = model
        .eval(
            "name(plate, \"housing\")",
            &EvalOptions {
                expected_rev: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
    check_label(&change, Some("housing"));
    assert_eq!(model.part("plate").unwrap().uid, uid);
    let undo = model.tx(TxOp::Undo, None, Some(2)).unwrap();
    check_label(&undo, None);
    assert_eq!(model.state().log.len(), 1);
    let stale = model.tx(TxOp::Redo, None, Some(2)).unwrap_err();
    assert_eq!(stale.stale.as_deref(), Some(&(2, 3)));
    assert_eq!(model.redo_depth(), 1);
    let redo = model.tx(TxOp::Redo, None, Some(3)).unwrap();
    check_label(&redo, Some("housing"));
    let restored = model
        .tx(TxOp::Rollback, Some("unlabelled"), Some(4))
        .unwrap();
    check_label(&restored, None);
    assert_eq!(model.part("plate").unwrap().label, None);
    let undo_restore = model.tx(TxOp::Undo, None, Some(5)).unwrap();
    check_label(&undo_restore, Some("housing"));
    assert_eq!(model.part("plate").unwrap().features, features);
    assert_eq!(model.part("plate").unwrap().uid, uid);
    let no_change = model
        .eval(
            "name(plate, \"temporary\"); name(plate, \"housing\")",
            &EvalOptions::default(),
        )
        .unwrap();
    assert!(get(&no_change, &["changed"]).as_array().unwrap().is_empty());
    assert_eq!(model.rev(), 7);
}

#[test]
fn units_and_kernel_are_visible_on_eval_undo_redo_reset_and_checkpoint_restore() {
    let mut model = session(BrepBackend::Faceted);
    let first = model
        .eval("units cm; kernel mesh; width=3", &EvalOptions::default())
        .unwrap();
    let state = |diff: &JsonValue, units: &str, kernel: &str| {
        assert_eq!(get(diff, &["units"]).as_str(), Some(units));
        assert_eq!(get(diff, &["kernel"]).as_str(), Some(kernel));
        assert!(get(diff, &["changed"]).as_array().unwrap().is_empty());
    };
    state(&first, "cm", "mesh");
    model.tx(TxOp::Checkpoint, Some("metric"), Some(1)).unwrap();
    state(&model.tx(TxOp::Undo, None, Some(1)).unwrap(), "mm", "brep");
    assert!(model.state().vars.is_empty());
    state(&model.tx(TxOp::Redo, None, Some(2)).unwrap(), "cm", "mesh");
    state(&model.tx(TxOp::Reset, None, Some(3)).unwrap(), "mm", "brep");
    state(
        &model.tx(TxOp::Rollback, Some("metric"), Some(4)).unwrap(),
        "cm",
        "mesh",
    );
    assert_eq!(model.state().units, LengthUnit::Cm);
    assert_eq!(model.state().kernel, KernelTag::Mesh);
    let unchanged = model
        .eval(
            "units cm; kernel mesh; block=box(width,1,2)",
            &EvalOptions::default(),
        )
        .unwrap();
    assert!(unchanged.get("units").is_none() && unchanged.get("kernel").is_none());
    let block = model.part("block").unwrap();
    assert_eq!(block.body.kernel(), KernelTag::Mesh);
    assert!((block.summary.volume_mm3 - 6000.0).abs() < 1e-6);
}

const PREFIX: &str = "# dimensions Ø\r\nunits cm;\tplate=box(2,\r\n 3,4)\r\n | move(1,0,0); name(plate,\"case\"); note=\"géométrie; Δ\";\t";
const FAILURE: &str = "bad=missing | move(1,2,3); units in; name(plate,\"skipped\")";

#[test]
fn strict_errors_leave_history_intact_and_partial_eval_preserves_submitted_text() {
    let mut model = session(BrepBackend::Faceted);
    let source = format!("{PREFIX}{FAILURE}");
    let error = model.eval(&source, &EvalOptions::default()).unwrap_err();
    assert_eq!(error.stmt, Some(5));
    assert_eq!(model.rev(), 0);
    assert_eq!(model.undo_depth(), 0);
    assert!(model.state().log.is_empty());
    assert!(model.part_names().is_empty() && model.state().vars.is_empty());
    let partial = EvalOptions {
        strict: false,
        expected_rev: Some(0),
        ..Default::default()
    };
    let diff = model.eval(&source, &partial).unwrap();
    assert_eq!(get(&diff, &["plate", "label"]).as_str(), Some("case"));
    assert_eq!(get(&diff, &["units"]).as_str(), Some("cm"));
    assert!(
        get(&diff, &["warn"]).as_array().unwrap()[0]
            .as_str()
            .unwrap()
            .contains("statement 5")
    );
    assert_eq!(model.state().log[0].source, source);
    assert_eq!(
        get(&history(&model)[0], &["code"]).as_str(),
        Some(source.as_str())
    );
    assert!(matches!(model.state().vars.get("note"),Some(Value::Str(v)) if v=="géométrie; Δ"));
    assert_eq!(
        model.part("plate").unwrap().summary.bbox_min,
        [10.0, 0.0, 0.0]
    );
    let stale = model.eval("units m", &partial).unwrap_err();
    assert_eq!(stale.stale.as_deref(), Some(&(0, 1)));
    assert_eq!(model.state().units, LengthUnit::Cm);
    assert_eq!(model.state().log.len(), 1);
}

#[test]
fn changing_a_part_into_a_value_then_a_solid_forgets_discarded_features() {
    let mut model = session(BrepBackend::Faceted);
    let result = model
        .eval(
            "temporary=box(4,5,6); temporary=7; temporary=cylinder(d=5,h=9)",
            &EvalOptions::default(),
        )
        .unwrap();
    assert_eq!(model.part("temporary").unwrap().features, vec!["cylinder"]);
    assert_eq!(
        get(&result, &["temporary", "features_added"])
            .as_array()
            .unwrap(),
        &[s("cylinder")]
    );
    assert!(!model.state().vars.contains_key("temporary"));
}

#[test]
fn bounded_submitted_log_and_existing_history_window_survive_undo_and_reset() {
    let mut model = ModelSession::new(SessionConfig {
        max_undo: 2,
        max_checkpoints: 1,
        brep_backend: BrepBackend::Faceted,
    });
    for i in 0..=MAX_LOG_ENTRIES {
        model
            .eval(&format!("width={i}"), &EvalOptions::default())
            .unwrap();
    }
    assert_eq!(model.state().log.len(), MAX_LOG_ENTRIES);
    assert_eq!(model.state().log[0].rev, 2);
    assert_eq!(history(&model).len(), 32);
    assert_eq!(model.undo_depth(), 2);
    model.tx(TxOp::Checkpoint, Some("old"), None).unwrap();
    model.tx(TxOp::Checkpoint, Some("new"), None).unwrap();
    let prior = model.state().log.clone();
    model.tx(TxOp::Reset, None, None).unwrap();
    assert!(model.tx(TxOp::Rollback, Some("old"), None).is_err());
    assert!(model.state().log.is_empty());
    model.tx(TxOp::Rollback, Some("new"), None).unwrap();
    assert_eq!(model.state().log, prior);
    model.tx(TxOp::Undo, None, None).unwrap();
    assert!(model.state().log.is_empty());
    model.tx(TxOp::Redo, None, None).unwrap();
    assert_eq!(model.state().log, prior);
}

#[test]
fn committed_source_is_the_exact_utf8_prefix_and_follows_the_restored_state() {
    let mut model = session(BrepBackend::Faceted);
    let source = format!("{PREFIX}{FAILURE}");
    let partial = EvalOptions {
        strict: false,
        ..Default::default()
    };
    model.eval(&source, &partial).unwrap();
    let entry = model.state().log[0].clone();
    assert_eq!(entry.source, source);
    assert_eq!(entry.committed_statements(), 4);
    assert_eq!(entry.committed_source(), PREFIX);
    assert_eq!(entry.changed_variables(), ["note"]);

    // Compare the pure model state with an independent execution of the
    // accepted statements. Neither evaluation invokes any export or provider.
    let mut reference = session(BrepBackend::Faceted);
    reference.eval(PREFIX, &EvalOptions::default()).unwrap();
    let expected = reference.part("plate").unwrap();
    model
        .tx(TxOp::Checkpoint, Some("partial"), Some(1))
        .unwrap();
    model
        .eval(
            "units m; note=3; name(plate, \"changed\")",
            &EvalOptions::default(),
        )
        .unwrap();
    model.tx(TxOp::Undo, None, Some(2)).unwrap();
    assert_eq!(model.state().log, std::slice::from_ref(&entry));
    model.tx(TxOp::Redo, None, Some(3)).unwrap();
    assert_eq!(
        model.state().log[1].committed_source(),
        "units m; note=3; name(plate, \"changed\")"
    );
    model.tx(TxOp::Rollback, Some("partial"), Some(4)).unwrap();
    let actual = model.part("plate").unwrap();
    assert_eq!(actual.summary, expected.summary);
    assert_eq!(actual.features, expected.features);
    assert_eq!(actual.prov, expected.prov);
    assert_eq!(actual.label, expected.label);
    assert_eq!(model.state().units, reference.state().units);
    assert_eq!(model.state().kernel, reference.state().kernel);
    assert!(matches!(model.state().vars.get("note"),Some(Value::Str(v)) if v=="géométrie; Δ"));
    assert_eq!(model.state().log, [entry]);

    let rejected = "# nothing executed\n  units invalid; later=1";
    model.eval(rejected, &partial).unwrap();
    let failed_first = model.state().log.last().unwrap();
    assert_eq!(failed_first.committed_source(), "");
    assert_eq!(failed_first.committed_statements(), 0);
    assert_eq!(failed_first.source, rejected);
    assert!(failed_first.changed_variables().is_empty());
    assert_eq!(model.state().units, LengthUnit::Cm);
    assert!(!model.state().vars.contains_key("later"));
    let log = model.state().log.clone();
    assert!(model.eval("units in; malformed=(", &partial).is_err());
    assert_eq!(model.state().log, log);
}

#[test]
fn variable_evidence_distinguishes_real_changes_from_equal_nested_values_and_part_names() {
    let mut model = session(BrepBackend::Faceted);
    let values = "arr=[1,2,(3mm,4mm)]; outline=rect(2,3); note=\"draft\"";
    model.eval(values, &EvalOptions::default()).unwrap();
    assert_eq!(
        model.state().log[0].changed_variables(),
        ["arr", "note", "outline"]
    );
    model.eval(values, &EvalOptions::default()).unwrap();
    assert!(model.state().log[1].changed_variables().is_empty());
    let diff=model.eval(
        "arr=[1,2,(3mm,4)]; note=box(1,2,3); vars=note; preview_path=note; preview_sha256=note; preview_error=note",
        &EvalOptions{full:true,..Default::default()}
    ).unwrap();
    assert_eq!(model.state().log[2].changed_variables(), ["arr", "note"]);
    for name in [
        "note",
        "vars",
        "preview_path",
        "preview_sha256",
        "preview_error",
    ] {
        assert_eq!(get(&diff, &[name, "volume_mm3"]).as_f64(), Some(6.0));
    }
    let restore = model.tx(TxOp::Undo, None, Some(3)).unwrap();
    assert_eq!(get(&restore, &["removed"]).as_array().unwrap().len(), 5);
    assert!(matches!(model.state().vars.get("note"),Some(Value::Str(v)) if v=="draft"));
    model.tx(TxOp::Redo, None, Some(4)).unwrap();
    assert!(model.part("note").is_some());
    assert!(!model.state().vars.contains_key("note"));
    assert_eq!(model.state().log[2].changed_variables(), ["arr", "note"]);
}

#[test]
fn gate_warnings_commit_all_statements_but_relabelling_never_creates_geometry() {
    let mut model = session(BrepBackend::Faceted);
    let overlap = "plate=box(10,10,10); adjacent=box(8,8,8,at=(4,4,4))";
    let strict = EvalOptions {
        check_interference: true,
        ..Default::default()
    };
    assert!(model.eval(overlap, &strict).is_err());
    assert!(model.state().log.is_empty());
    let diff = model
        .eval(
            overlap,
            &EvalOptions {
                strict: false,
                ..strict
            },
        )
        .unwrap();
    assert!(diff.get("warn").is_some());
    assert_eq!(model.state().log[0].committed_source(), overlap);
    assert_eq!(model.state().log[0].committed_statements(), 2);
    let rename = model.eval("name(plate, \"cover\")", &strict).unwrap();
    check_label(&rename, Some("cover"));
    let before = model.state().log.clone();
    let error = model
        .eval(
            "name(plate, \"wrong\"); adjacent=adjacent | move(1,0,0)",
            &strict,
        )
        .unwrap_err();
    assert_eq!(error.stmt, Some(2));
    assert_eq!(model.state().log, before);
    assert_eq!(model.part("plate").unwrap().label.as_deref(), Some("cover"));
}
