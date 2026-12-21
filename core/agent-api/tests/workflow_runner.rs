//! Tests for the `forge.workflow-run.v1` step cache, resume journal and run-diff engine.

use std::collections::BTreeMap;

use agent_api::workflow_manifest::{StudioKind, WorkflowManifest, WorkflowStep};
use agent_api::workflow_runner::{
    FailurePolicy, MAX_RUN_JOURNAL_BYTES, MAX_STEP_ARTIFACTS, MAX_STEP_SUMMARY_BYTES, RunOutcome,
    StepExecutionOutput, StepStatus, UpstreamKey, WORKFLOW_RUN_SCHEMA, WorkflowRunError,
    WorkflowRunJournal, WorkflowRunner, diff_workflow_runs, step_cache_key,
};

fn step(id: &str, studio: StudioKind, verb: &str, args: &[&str], deps: &[&str]) -> WorkflowStep {
    WorkflowStep {
        id: id.to_owned(),
        studio,
        verb: verb.to_owned(),
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        depends_on: deps.iter().map(|s| (*s).to_owned()).collect(),
        produces: vec![format!("forge://{id}/out")],
    }
}

/// cad -> sim -> lookdev -> media, with audio -> media and an independent geo step.
fn pipeline() -> WorkflowManifest {
    let manifest = WorkflowManifest {
        schema: "forge.workflow.v1".to_owned(),
        name: "bracket pipeline".to_owned(),
        description: Some("CAD to media".to_owned()),
        steps: vec![
            step(
                "media",
                StudioKind::Media,
                "media_render",
                &["1080p"],
                &["lookdev", "audio"],
            ),
            step("cad", StudioKind::Cad, "cad_box", &["2.0", "1.0"], &[]),
            step(
                "sim",
                StudioKind::SimAnalysis,
                "sim_static",
                &["load=1200N"],
                &["cad"],
            ),
            step(
                "lookdev",
                StudioKind::Dcc,
                "dcc_material",
                &["steel"],
                &["sim"],
            ),
            step("audio", StudioKind::Audio, "audio_bounce", &["mix"], &[]),
            step("geo", StudioKind::Geo, "geo_terrain", &["seed=7"], &[]),
        ],
    };
    manifest.validate().expect("pipeline manifest is valid");
    manifest
}

/// Deterministic executor: the artifact content is derived from the step's verb and args.
fn ok_output(step: &WorkflowStep) -> StepExecutionOutput {
    let content = format!("{} {}", step.verb, step.args.join(" "));
    StepExecutionOutput::new(format!("ran {}", step.id))
        .with_artifact_bytes(format!("out/{}.bin", step.id), content.as_bytes())
        .with_duration_ms(10)
}

fn run(
    manifest: &WorkflowManifest,
    previous: Option<&WorkflowRunJournal>,
    fail: &[&str],
) -> (WorkflowRunJournal, Vec<String>) {
    run_with(WorkflowRunner::new(), manifest, previous, fail)
}

fn run_with(
    runner: WorkflowRunner,
    manifest: &WorkflowManifest,
    previous: Option<&WorkflowRunJournal>,
    fail: &[&str],
) -> (WorkflowRunJournal, Vec<String>) {
    let mut calls = Vec::new();
    let journal = runner
        .execute_with(manifest, previous, |s| {
            calls.push(s.id.clone());
            if fail.contains(&s.id.as_str()) {
                Err(format!("{} exploded", s.id))
            } else {
                Ok(ok_output(s))
            }
        })
        .expect("run produces a journal");
    (journal, calls)
}

fn status(j: &WorkflowRunJournal, id: &str) -> StepStatus {
    j.step(id).expect("step recorded").status
}

fn key(j: &WorkflowRunJournal, id: &str) -> Option<String> {
    j.step(id).expect("step recorded").cache_key.clone()
}

#[test]
fn fresh_run_executes_every_step_in_order() {
    let m = pipeline();
    let (j, calls) = run(&m, None, &[]);
    assert_eq!(calls, ["audio", "cad", "geo", "sim", "lookdev", "media"]);
    let ids: Vec<&str> = j.steps.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, calls);
    assert_eq!(j.schema, WORKFLOW_RUN_SCHEMA);
    assert_eq!(j.workflow_name, "bracket pipeline");
    assert_eq!(j.outcome(), RunOutcome::Succeeded);
    assert_eq!(j.count(StepStatus::Succeeded), 6);
    for r in &j.steps {
        assert_eq!(r.duration_ms, 10);
        assert_eq!(r.summary, format!("ran {}", r.id));
        assert_eq!(r.artifacts.len(), 1);
        let key = r
            .cache_key
            .as_deref()
            .expect("completed upstream gives a key");
        assert_eq!(key.len(), 64);
    }
    let keys: std::collections::BTreeSet<_> = j.steps.iter().map(|r| r.cache_key.clone()).collect();
    assert_eq!(keys.len(), 6, "cache keys are distinct per step");
}

#[test]
fn runs_are_deterministic_and_round_trip() {
    let m = pipeline();
    let (a, _) = run(&m, None, &[]);
    let (b, _) = run(&m, None, &[]);
    assert_eq!(a, b);
    let text = a.to_json().unwrap();
    assert_eq!(text, b.to_json().unwrap());
    assert!(text.contains("\"journal_sha256\":\""));
    let parsed = WorkflowRunJournal::from_json_str(&text).unwrap();
    assert_eq!(parsed, a);
    assert_eq!(parsed.to_json().unwrap(), text);
}

#[test]
fn cache_key_is_order_independent_and_sensitive_to_inputs() {
    let s = step("x", StudioKind::Cad, "cad_box", &["1"], &["a", "b"]);
    let ka = "a".repeat(64);
    let kb = "b".repeat(64);
    let d = "c".repeat(64);
    let up1 = [
        UpstreamKey {
            step_id: "a",
            cache_key: &ka,
            output_digest: &d,
        },
        UpstreamKey {
            step_id: "b",
            cache_key: &kb,
            output_digest: &d,
        },
    ];
    let up2 = [up1[1], up1[0]];
    let base = step_cache_key("forge.workflow.v1", &s, &up1);
    assert_eq!(base, step_cache_key("forge.workflow.v1", &s, &up2));
    assert_ne!(base, step_cache_key("forge.workflow.v2", &s, &up1));

    let mut changed = s.clone();
    changed.args = vec!["2".to_owned()];
    assert_ne!(base, step_cache_key("forge.workflow.v1", &changed, &up1));
    let mut changed = s.clone();
    changed.studio = StudioKind::Dcc;
    assert_ne!(base, step_cache_key("forge.workflow.v1", &changed, &up1));
    let mut changed = s.clone();
    changed.verb = "cad_cylinder".to_owned();
    assert_ne!(base, step_cache_key("forge.workflow.v1", &changed, &up1));
    // Length prefixes keep ["1"] and ["1", ""] apart.
    let mut split = s.clone();
    split.args = vec!["1".to_owned(), String::new()];
    assert_ne!(base, step_cache_key("forge.workflow.v1", &split, &up1));

    let d2 = "d".repeat(64);
    let up3 = [
        up1[0],
        UpstreamKey {
            step_id: "b",
            cache_key: &kb,
            output_digest: &d2,
        },
    ];
    assert_ne!(base, step_cache_key("forge.workflow.v1", &s, &up3));
}

#[test]
fn resume_with_unchanged_manifest_hits_cache_for_every_step() {
    let m = pipeline();
    let (first, _) = run(&m, None, &[]);
    let (second, calls) = run(&m, Some(&first), &[]);
    assert!(calls.is_empty(), "nothing re-executes: {calls:?}");
    assert_eq!(second.count(StepStatus::Cached), 6);
    assert_eq!(second.outcome(), RunOutcome::Succeeded);
    for (a, b) in first.steps.iter().zip(&second.steps) {
        assert_eq!(a.cache_key, b.cache_key);
        assert_eq!(a.artifacts, b.artifacts);
        assert_eq!(a.summary, b.summary);
        assert_eq!(b.duration_ms, 0);
    }
    // A cached journal is itself a valid resume source.
    let (third, calls) = run(&m, Some(&second), &[]);
    assert!(calls.is_empty());
    assert_eq!(third, second);
}

#[test]
fn upstream_change_invalidates_downstream_only() {
    let m = pipeline();
    let (first, _) = run(&m, None, &[]);
    let mut edited = m.clone();
    let sim = edited.steps.iter_mut().find(|s| s.id == "sim").unwrap();
    sim.args = vec!["load=2400N".to_owned()];
    let (second, calls) = run(&edited, Some(&first), &[]);
    assert_eq!(calls, ["sim", "lookdev", "media"]);
    for id in ["audio", "cad", "geo"] {
        assert_eq!(status(&second, id), StepStatus::Cached, "{id}");
        assert_eq!(key(&first, id), key(&second, id));
    }
    for id in ["sim", "lookdev", "media"] {
        assert_eq!(status(&second, id), StepStatus::Succeeded, "{id}");
        assert_ne!(key(&first, id), key(&second, id), "{id} key must change");
    }
}

#[test]
fn upstream_output_change_cascades_even_with_same_definition() {
    let m = pipeline();
    let (first, _) = run(&m, None, &[]);
    // Tamper-free previous journal, but cad's prior record is not reusable because its key
    // differs; the executor now produces different bytes for cad.
    let mut edited = m.clone();
    edited
        .steps
        .iter_mut()
        .find(|s| s.id == "cad")
        .unwrap()
        .args
        .push("0.5".to_owned());
    let mut calls = Vec::new();
    let second = WorkflowRunner::new()
        .execute_with(&edited, Some(&first), |s| {
            calls.push(s.id.clone());
            Ok(ok_output(s))
        })
        .unwrap();
    assert_eq!(calls, ["cad", "sim", "lookdev", "media"]);
    assert_ne!(
        first.step("cad").unwrap().output_digest(),
        second.step("cad").unwrap().output_digest()
    );
}

#[test]
fn mid_dag_failure_skips_dependents_and_continues_independent_steps() {
    let m = pipeline();
    let (j, calls) = run(&m, None, &["sim"]);
    assert_eq!(calls, ["audio", "cad", "geo", "sim"]);
    assert_eq!(j.outcome(), RunOutcome::Failed);
    assert_eq!(status(&j, "sim"), StepStatus::Failed);
    assert_eq!(j.step("sim").unwrap().summary, "sim exploded");
    assert!(j.step("sim").unwrap().artifacts.is_empty());
    assert!(key(&j, "sim").is_some());
    for id in ["lookdev", "media"] {
        let r = j.step(id).unwrap();
        assert_eq!(r.status, StepStatus::Skipped, "{id}");
        assert_eq!(r.cache_key, None);
        assert_eq!(r.duration_ms, 0);
    }
    assert!(j.step("lookdev").unwrap().summary.contains("sim"));
    assert!(j.step("media").unwrap().summary.contains("lookdev"));
    for id in ["audio", "cad", "geo"] {
        assert_eq!(status(&j, id), StepStatus::Succeeded);
    }
    // The failed journal round-trips.
    let back = WorkflowRunJournal::from_json_str(&j.to_json().unwrap()).unwrap();
    assert_eq!(back, j);
}

#[test]
fn stop_on_first_failure_leaves_unrelated_steps_pending() {
    let m = pipeline();
    let runner = WorkflowRunner::new().with_failure_policy(FailurePolicy::StopOnFirstFailure);
    assert_eq!(runner.failure_policy(), FailurePolicy::StopOnFirstFailure);
    let (j, calls) = run_with(runner, &m, None, &["cad"]);
    assert_eq!(calls, ["audio", "cad"]);
    assert_eq!(status(&j, "audio"), StepStatus::Succeeded);
    assert_eq!(status(&j, "cad"), StepStatus::Failed);
    assert_eq!(status(&j, "geo"), StepStatus::Pending);
    assert!(key(&j, "geo").is_some());
    assert_eq!(status(&j, "sim"), StepStatus::Skipped);
    assert_eq!(status(&j, "lookdev"), StepStatus::Skipped);
    assert_eq!(status(&j, "media"), StepStatus::Skipped);
    WorkflowRunJournal::from_json_str(&j.to_json().unwrap()).unwrap();
}

#[test]
fn resume_after_failure_reruns_only_failed_and_blocked_steps() {
    let m = pipeline();
    let (failed, _) = run(&m, None, &["sim"]);
    let (resumed, calls) = run(&m, Some(&failed), &[]);
    assert_eq!(calls, ["sim", "lookdev", "media"]);
    assert_eq!(resumed.outcome(), RunOutcome::Succeeded);
    assert_eq!(resumed.count(StepStatus::Cached), 3);
    let (fresh, _) = run(&m, None, &[]);
    for r in &fresh.steps {
        assert_eq!(
            Some(r.cache_key.clone()),
            resumed.step(&r.id).map(|x| x.cache_key.clone())
        );
    }
}

#[test]
fn invalid_executor_output_fails_the_step_closed() {
    let m = pipeline();
    let bad_cases: Vec<(&str, StepExecutionOutput)> = vec![
        (
            "parent",
            StepExecutionOutput::new("x").with_artifact_bytes("../escape.bin", b"x"),
        ),
        (
            "absolute",
            StepExecutionOutput::new("x").with_artifact_bytes("/etc/passwd", b"x"),
        ),
        (
            "drive",
            StepExecutionOutput::new("x").with_artifact_bytes("C:/x.bin", b"x"),
        ),
        (
            "backslash",
            StepExecutionOutput::new("x").with_artifact_bytes("a\\b.bin", b"x"),
        ),
        (
            "control",
            StepExecutionOutput::new("x").with_artifact_bytes("a\nb.bin", b"x"),
        ),
        (
            "empty comp",
            StepExecutionOutput::new("x").with_artifact_bytes("a//b.bin", b"x"),
        ),
        (
            "dot",
            StepExecutionOutput::new("x").with_artifact_bytes("./a.bin", b"x"),
        ),
        (
            "upper hex",
            StepExecutionOutput::new("x").with_artifact_digest("a.bin", "A".repeat(64)),
        ),
        (
            "short hex",
            StepExecutionOutput::new("x").with_artifact_digest("a.bin", "ab"),
        ),
    ];
    for (label, output) in bad_cases {
        let mut output = Some(output);
        let j = WorkflowRunner::new()
            .execute_with(&m, None, |s| {
                if s.id == "cad" {
                    Ok(output.take().unwrap())
                } else {
                    Ok(ok_output(s))
                }
            })
            .unwrap();
        let cad = j.step("cad").unwrap();
        assert_eq!(cad.status, StepStatus::Failed, "{label}");
        assert!(
            cad.summary.starts_with("invalid executor output"),
            "{label}: {}",
            cad.summary
        );
        assert!(cad.artifacts.is_empty());
        assert_eq!(status(&j, "sim"), StepStatus::Skipped, "{label}");
    }

    let mut too_many = StepExecutionOutput::new("x");
    for i in 0..=MAX_STEP_ARTIFACTS {
        too_many = too_many.with_artifact_bytes(format!("a/{i}.bin"), b"x");
    }
    let mut too_many = Some(too_many);
    let j = WorkflowRunner::new()
        .execute_with(&m, None, |s| {
            if s.id == "geo" {
                Ok(too_many.take().unwrap())
            } else {
                Ok(ok_output(s))
            }
        })
        .unwrap();
    assert_eq!(status(&j, "geo"), StepStatus::Failed);
}

#[test]
fn summaries_are_sanitized_and_truncated_on_char_boundaries() {
    let m = pipeline();
    let long = format!("é{}", "ü".repeat(MAX_STEP_SUMMARY_BYTES));
    let j = WorkflowRunner::new()
        .execute_with(&m, None, |s| match s.id.as_str() {
            "cad" => Ok(StepExecutionOutput::new(long.clone())),
            "geo" => Ok(StepExecutionOutput::new("line1\nline2\tok\u{0}\u{1b}[31m")),
            "audio" => Err("bad\u{7}".repeat(5000)),
            _ => Ok(ok_output(s)),
        })
        .unwrap();
    let cad = &j.step("cad").unwrap().summary;
    assert!(cad.len() <= MAX_STEP_SUMMARY_BYTES);
    assert!(cad.len() > MAX_STEP_SUMMARY_BYTES - 4);
    assert_eq!(
        j.step("geo").unwrap().summary,
        "line1\nline2\tok\u{FFFD}\u{FFFD}[31m"
    );
    let audio = &j.step("audio").unwrap().summary;
    assert!(audio.len() <= MAX_STEP_SUMMARY_BYTES);
    assert!(!audio.contains('\u{7}'));
    WorkflowRunJournal::from_json_str(&j.to_json().unwrap()).unwrap();
}

#[test]
fn measured_duration_is_used_when_executor_reports_none() {
    let m = pipeline();
    let j = WorkflowRunner::new()
        .execute_with(&m, None, |_| {
            Ok(StepExecutionOutput::new("ok").with_duration_ms(u64::MAX))
        })
        .unwrap();
    assert!(j.steps.iter().all(|r| r.duration_ms == i64::MAX as u64));
    WorkflowRunJournal::from_json_str(&j.to_json().unwrap()).unwrap();
    let j = WorkflowRunner::new()
        .execute_with(&m, None, |_| Ok(StepExecutionOutput::new("ok")))
        .unwrap();
    assert!(j.steps.iter().all(|r| r.duration_ms < 60_000));
}

#[test]
fn invalid_manifest_is_refused() {
    let mut m = pipeline();
    m.steps[0].depends_on.push("missing".to_owned());
    let err = WorkflowRunner::new()
        .execute_with(&m, None, |s| Ok(ok_output(s)))
        .unwrap_err();
    assert!(matches!(err, WorkflowRunError::Manifest(_)), "{err}");

    let mut m = pipeline();
    m.steps[1].depends_on.push("media".to_owned());
    let err = WorkflowRunner::new()
        .execute_with(&m, None, |_| -> Result<StepExecutionOutput, String> {
            panic!("executor must not run for a cyclic manifest")
        })
        .unwrap_err();
    assert!(matches!(err, WorkflowRunError::Manifest(_)), "{err}");
}

#[test]
fn invalid_previous_journal_is_refused_before_executing() {
    let m = pipeline();
    let (mut prev, _) = run(&m, None, &[]);
    prev.steps[0]
        .artifacts
        .insert("../x".to_owned(), "0".repeat(64));
    let err = WorkflowRunner::new()
        .execute_with(
            &m,
            Some(&prev),
            |_| -> Result<StepExecutionOutput, String> { panic!("executor must not run") },
        )
        .unwrap_err();
    assert!(matches!(err, WorkflowRunError::Invalid { .. }), "{err}");
}

#[test]
fn oversized_name_or_verb_is_refused_before_executing() {
    let long = "x".repeat(1025);

    let mut m = pipeline();
    m.name = format!("pipeline {long}");
    m.validate()
        .expect("manifest validation has no name length limit");
    let mut calls = 0usize;
    let err = WorkflowRunner::new()
        .execute_with(&m, None, |s| {
            calls += 1;
            Ok(ok_output(s))
        })
        .unwrap_err();
    assert_eq!(calls, 0, "executor ran for an oversized workflow name");
    assert!(
        matches!(&err, WorkflowRunError::Invalid { context, .. } if context == "workflow_name"),
        "{err}"
    );

    let mut m = pipeline();
    m.steps[2].verb = format!("sim_{long}");
    m.validate()
        .expect("manifest validation has no verb length limit");
    let mut calls = 0usize;
    let err = WorkflowRunner::new()
        .execute_with(&m, None, |s| {
            calls += 1;
            Ok(ok_output(s))
        })
        .unwrap_err();
    assert_eq!(calls, 0, "executor ran for an oversized verb");
    assert!(
        matches!(&err, WorkflowRunError::Invalid { context, .. } if context == "step 'sim'"),
        "{err}"
    );

    // Exactly at the limit is accepted and runs every step.
    let mut m = pipeline();
    m.name = "n".repeat(1024);
    m.steps[2].verb = "s".repeat(1024);
    let (journal, order) = run(&m, None, &[]);
    assert_eq!(order.len(), m.steps.len());
    journal
        .validate()
        .expect("journal at the text limits is valid");
}

#[test]
fn skipped_summary_with_many_long_upstream_ids_is_bounded() {
    // One failing root, 62 long-id steps skipped behind it, and a sink blocked by all 63.
    let long_id = |i: usize| format!("{i:0>128}");
    let mut steps = vec![step("root", StudioKind::Cad, "cad_box", &[], &[])];
    let mut sink_deps = vec!["root".to_owned()];
    for i in 0..62 {
        let id = long_id(i);
        steps.push(step(&id, StudioKind::Geo, "geo_terrain", &[], &["root"]));
        sink_deps.push(id);
    }
    let sink_dep_refs: Vec<&str> = sink_deps.iter().map(String::as_str).collect();
    steps.push(step(
        "sink",
        StudioKind::Media,
        "media_render",
        &[],
        &sink_dep_refs,
    ));
    let m = WorkflowManifest {
        schema: "forge.workflow.v1".to_owned(),
        name: "wide fan-in".to_owned(),
        description: None,
        steps,
    };
    m.validate().expect("wide fan-in manifest is valid");

    let (journal, order) = run(&m, None, &["root"]);
    assert_eq!(order, vec!["root".to_owned()]);
    assert_eq!(status(&journal, "root"), StepStatus::Failed);
    assert_eq!(status(&journal, &long_id(0)), StepStatus::Skipped);
    assert_eq!(status(&journal, "sink"), StepStatus::Skipped);
    let sink = journal.step("sink").expect("sink recorded");
    assert!(sink.summary.len() <= MAX_STEP_SUMMARY_BYTES);
    assert!(
        sink.summary
            .starts_with("upstream step(s) did not complete: ")
    );
    journal
        .validate()
        .expect("journal with a long skipped summary is valid");
    let text = journal.to_json().expect("journal serializes");
    assert_eq!(WorkflowRunJournal::from_json_str(&text).unwrap(), journal);
}

fn journal_text() -> String {
    run(&pipeline(), None, &["sim"]).0.to_json().unwrap()
}

#[test]
fn tampered_journal_is_rejected() {
    let text = journal_text();
    let edits = [
        ("\"status\":\"failed\"", "\"status\":\"succeeded\""),
        ("ran cad", "ran cad!"),
        ("\"duration_ms\":10", "\"duration_ms\":11"),
        ("bracket pipeline", "bracket pipelinE"),
    ];
    for (from, to) in edits {
        assert!(text.contains(from), "{from}");
        let bad = text.replacen(from, to, 1);
        let err = WorkflowRunJournal::from_json_str(&bad).unwrap_err();
        assert!(
            matches!(err, WorkflowRunError::Tampered { .. }),
            "{from}: {err}"
        );
    }
    // Flipping one hex digit of the recorded digest.
    let pos = text.find("\"journal_sha256\":\"").unwrap() + 18;
    let mut bytes = text.into_bytes();
    bytes[pos] = if bytes[pos] == b'0' { b'1' } else { b'0' };
    let bad = String::from_utf8(bytes).unwrap();
    assert!(matches!(
        WorkflowRunJournal::from_json_str(&bad),
        Err(WorkflowRunError::Tampered { .. })
    ));
}

#[test]
fn malformed_journals_are_rejected() {
    let text = journal_text();
    let cases: Vec<(&str, String)> = vec![
        ("empty", String::new()),
        ("not object", "[]".to_owned()),
        ("truncated", text[..text.len() / 2].to_owned()),
        (
            "wrong schema",
            text.replace(WORKFLOW_RUN_SCHEMA, "forge.workflow-run.v0"),
        ),
        ("unknown field", text.replacen('{', "{\"extra\":1,", 1)),
        ("duplicate key", text.replacen('{', "{\"schema\":\"x\",", 1)),
        ("bad digest format", {
            let pos = text.find("\"journal_sha256\":\"").unwrap() + 18;
            format!("{}XYZ{}", &text[..pos], &text[pos + 3..])
        }),
        (
            "missing digest",
            text.replacen("\"journal_sha256\"", "\"journal_sha25x\"", 1),
        ),
    ];
    for (label, input) in cases {
        let res = WorkflowRunJournal::from_json_str(&input);
        assert!(res.is_err(), "{label} must be rejected");
        assert!(
            !matches!(res, Err(WorkflowRunError::Tampered { .. })),
            "{label}: {res:?}"
        );
    }

    let huge = " ".repeat(MAX_RUN_JOURNAL_BYTES + 1);
    assert!(matches!(
        WorkflowRunJournal::from_json_str(&huge),
        Err(WorkflowRunError::TooLarge { .. })
    ));

    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
    assert!(WorkflowRunJournal::from_json_str(&deep).is_err());
}

/// Re-serializes a mutated journal with a freshly computed digest, so only structural
/// validation can reject it.
fn reseal(
    mutate: impl FnOnce(&mut agent_api::JsonValue),
) -> Result<WorkflowRunJournal, WorkflowRunError> {
    let text = journal_text();
    let mut value = agent_api::parse_json(&text).unwrap();
    mutate(&mut value);
    let agent_api::JsonValue::Object(obj) = &mut value else {
        unreachable!()
    };
    obj.remove("journal_sha256");
    let body = agent_api::to_json_canonical(&agent_api::JsonValue::Object(obj.clone())).unwrap();
    let digest = asset_db::sha256_hex(body.as_bytes());
    obj.insert(
        "journal_sha256".to_owned(),
        agent_api::JsonValue::String(digest),
    );
    let resealed = agent_api::to_json_canonical(&value).unwrap();
    WorkflowRunJournal::from_json_str(&resealed)
}

fn step_mut<'a>(
    v: &'a mut agent_api::JsonValue,
    id: &str,
) -> &'a mut BTreeMap<String, agent_api::JsonValue> {
    let agent_api::JsonValue::Object(root) = v else {
        unreachable!()
    };
    let Some(agent_api::JsonValue::Array(steps)) = root.get_mut("steps") else {
        unreachable!()
    };
    steps
        .iter_mut()
        .find_map(|s| match s {
            agent_api::JsonValue::Object(o)
                if o.get("id") == Some(&agent_api::JsonValue::String(id.to_owned())) =>
            {
                Some(o)
            }
            _ => None,
        })
        .unwrap()
}

type JournalMutation = Box<dyn FnOnce(&mut agent_api::JsonValue)>;

#[test]
fn resealed_but_inconsistent_journals_fail_validation() {
    use agent_api::JsonValue as J;
    // Sanity: resealing without changes is accepted.
    reseal(|_| {}).unwrap();

    let cases: Vec<(&str, JournalMutation)> = vec![
        (
            "skipped->succeeded with failed upstream",
            Box::new(|v| {
                step_mut(v, "lookdev").insert("status".into(), J::String("succeeded".into()));
            }),
        ),
        (
            "failed with artifacts",
            Box::new(|v| {
                let mut a = BTreeMap::new();
                a.insert("x.bin".to_owned(), J::String("0".repeat(64)));
                step_mut(v, "sim").insert("artifacts".into(), J::Object(a));
            }),
        ),
        (
            "artifact path traversal",
            Box::new(|v| {
                let mut a = BTreeMap::new();
                a.insert("../../etc/passwd".to_owned(), J::String("0".repeat(64)));
                step_mut(v, "cad").insert("artifacts".into(), J::Object(a));
            }),
        ),
        (
            "artifact absolute path",
            Box::new(|v| {
                let mut a = BTreeMap::new();
                a.insert("/abs".to_owned(), J::String("0".repeat(64)));
                step_mut(v, "cad").insert("artifacts".into(), J::Object(a));
            }),
        ),
        (
            "artifact digest not hex",
            Box::new(|v| {
                let mut a = BTreeMap::new();
                a.insert("ok.bin".to_owned(), J::String("z".repeat(64)));
                step_mut(v, "cad").insert("artifacts".into(), J::Object(a));
            }),
        ),
        (
            "negative duration",
            Box::new(|v| {
                step_mut(v, "cad").insert("duration_ms".into(), J::Int(-1));
            }),
        ),
        (
            "float duration",
            Box::new(|v| {
                step_mut(v, "cad").insert("duration_ms".into(), J::Float(1.5));
            }),
        ),
        (
            "skipped with duration",
            Box::new(|v| {
                step_mut(v, "media").insert("duration_ms".into(), J::Int(5));
            }),
        ),
        (
            "unknown status",
            Box::new(|v| {
                step_mut(v, "cad").insert("status".into(), J::String("done".into()));
            }),
        ),
        (
            "unknown studio",
            Box::new(|v| {
                step_mut(v, "cad").insert("studio".into(), J::String("photoshop".into()));
            }),
        ),
        (
            "bad cache key",
            Box::new(|v| {
                step_mut(v, "cad").insert("cache_key".into(), J::String("abc".into()));
            }),
        ),
        (
            "missing cache key on completed upstream",
            Box::new(|v| {
                step_mut(v, "cad").insert("cache_key".into(), J::Null);
            }),
        ),
        (
            "cache key on blocked step",
            Box::new(|v| {
                step_mut(v, "media").insert("cache_key".into(), J::String("0".repeat(64)));
            }),
        ),
        (
            "control char summary",
            Box::new(|v| {
                step_mut(v, "cad").insert("summary".into(), J::String("a\u{0}b".into()));
            }),
        ),
        (
            "oversized summary",
            Box::new(|v| {
                step_mut(v, "cad").insert(
                    "summary".into(),
                    J::String("x".repeat(MAX_STEP_SUMMARY_BYTES + 1)),
                );
            }),
        ),
        (
            "forward dependency",
            Box::new(|v| {
                step_mut(v, "cad").insert(
                    "depends_on".into(),
                    J::Array(vec![J::String("media".into())]),
                );
            }),
        ),
        (
            "bad step id",
            Box::new(|v| {
                step_mut(v, "geo").insert("id".into(), J::String("../geo".into()));
            }),
        ),
        (
            "duplicate step id",
            Box::new(|v| {
                step_mut(v, "geo").insert("id".into(), J::String("cad".into()));
            }),
        ),
        (
            "missing step field",
            Box::new(|v| {
                step_mut(v, "cad").remove("summary");
            }),
        ),
        (
            "unknown step field",
            Box::new(|v| {
                step_mut(v, "cad").insert("extra".into(), J::Bool(true));
            }),
        ),
        (
            "bad manifest digest",
            Box::new(|v| {
                let J::Object(root) = v else { unreachable!() };
                root.insert("manifest_sha256".into(), J::String("nope".into()));
            }),
        ),
        (
            "empty steps",
            Box::new(|v| {
                let J::Object(root) = v else { unreachable!() };
                root.insert("steps".into(), J::Array(Vec::new()));
            }),
        ),
    ];
    for (label, mutate) in cases {
        let res = reseal(mutate);
        assert!(
            matches!(res, Err(WorkflowRunError::Invalid { .. })),
            "{label}: {res:?}"
        );
    }
}

#[test]
fn diff_of_identical_runs_is_empty() {
    let m = pipeline();
    let (a, _) = run(&m, None, &[]);
    let d = diff_workflow_runs(&a, &a);
    assert!(d.is_empty());
    assert_eq!(d.cache_hit_delta(), 0);
    assert_eq!(
        d.to_json(),
        format!(
            r#"{{"added_steps":[],"cache_hits":{{"after":0,"before":0,"delta":0}},"changed_steps":[],"kind":"diff","manifest_changed":false,"removed_steps":[],"schema":"{WORKFLOW_RUN_SCHEMA}"}}"#
        )
    );
}

#[test]
fn diff_reports_cache_hits_and_status_transitions() {
    let m = pipeline();
    let (failed, _) = run(&m, None, &["sim"]);
    let (resumed, _) = run(&m, Some(&failed), &[]);
    let d = diff_workflow_runs(&failed, &resumed);
    assert!(!d.manifest_changed);
    assert_eq!(d.cache_hits_before, 0);
    assert_eq!(d.cache_hits_after, 3);
    assert_eq!(d.cache_hit_delta(), 3);
    let ids: Vec<&str> = d.changed_steps.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(ids, ["audio", "cad", "geo", "lookdev", "media", "sim"]);
    let sim = &d.changed_steps[5];
    let t = sim.status.unwrap();
    assert_eq!(
        (t.before, t.after),
        (StepStatus::Failed, StepStatus::Succeeded)
    );
    assert!(!sim.cache_key_changed);
    assert!(sim.summary_changed);
    assert_eq!(sim.artifacts.len(), 1);
    assert_eq!(sim.artifacts[0].before, None);
    assert!(sim.artifacts[0].after.is_some());
    let lookdev = &d.changed_steps[3];
    assert_eq!(lookdev.status.unwrap().after, StepStatus::Succeeded);
    assert!(lookdev.cache_key_changed, "null -> key");
    let cad = &d.changed_steps[1];
    assert_eq!(cad.status.unwrap().after, StepStatus::Cached);
    assert!(!cad.cache_key_changed && !cad.summary_changed && cad.artifacts.is_empty());

    let reverse = diff_workflow_runs(&resumed, &failed);
    assert_eq!(reverse.cache_hit_delta(), -3);
}

#[test]
fn diff_reports_added_removed_and_artifact_changes() {
    let m = pipeline();
    let (before, _) = run(&m, None, &[]);
    let mut edited = m.clone();
    edited.steps.retain(|s| s.id != "geo");
    edited.steps.push(step(
        "eda",
        StudioKind::Eda,
        "eda_route",
        &["board"],
        &["cad"],
    ));
    edited
        .steps
        .iter_mut()
        .find(|s| s.id == "audio")
        .unwrap()
        .args = vec!["remix".to_owned()];
    let (after, calls) = run(&edited, Some(&before), &[]);
    assert_eq!(calls, ["audio", "eda", "media"]);

    let d = diff_workflow_runs(&before, &after);
    assert!(d.manifest_changed);
    assert_eq!(d.added_steps, ["eda"]);
    assert_eq!(d.removed_steps, ["geo"]);
    assert_eq!(d.cache_hits_after, 3);
    assert_eq!(d.cache_hit_delta(), 3);
    let audio = d.changed_steps.iter().find(|c| c.id == "audio").unwrap();
    assert!(audio.status.is_none(), "succeeded -> succeeded");
    assert!(audio.cache_key_changed);
    assert!(!audio.definition_changed);
    assert_eq!(audio.artifacts.len(), 1);
    let a = &audio.artifacts[0];
    assert_eq!(a.path, "out/audio.bin");
    assert_eq!(
        a.before.as_deref(),
        before
            .step("audio")
            .unwrap()
            .artifacts
            .get("out/audio.bin")
            .map(String::as_str)
    );
    assert_ne!(a.before, a.after);
    let media = d.changed_steps.iter().find(|c| c.id == "media").unwrap();
    assert!(media.cache_key_changed, "upstream audio output changed");
    assert!(
        media.artifacts.is_empty(),
        "media bytes depend only on its own args"
    );

    let json = d.to_json();
    assert_eq!(json, diff_workflow_runs(&before, &after).to_json());
    let parsed = agent_api::parse_json(&json).unwrap();
    assert_eq!(
        parsed.get("added_steps"),
        Some(&agent_api::JsonValue::Array(vec![
            agent_api::JsonValue::String("eda".into())
        ]))
    );
    assert!(json.contains("\"delta\":3"));
}

#[test]
fn diff_detects_definition_changes() {
    let m = pipeline();
    let (before, _) = run(&m, None, &[]);
    let mut edited = m.clone();
    edited
        .steps
        .iter_mut()
        .find(|s| s.id == "geo")
        .unwrap()
        .studio = StudioKind::Dcc;
    let (after, _) = run(&edited, Some(&before), &[]);
    let d = diff_workflow_runs(&before, &after);
    let geo = d.changed_steps.iter().find(|c| c.id == "geo").unwrap();
    assert!(geo.definition_changed);
    assert!(geo.cache_key_changed);
}

#[test]
fn journal_records_manifest_digest() {
    let m = pipeline();
    let (j, _) = run(&m, None, &[]);
    assert_eq!(
        j.manifest_sha256,
        asset_db::sha256_hex(m.to_json().as_bytes())
    );
    // Step listing order does not change the run's execution order or keys.
    let mut reordered = m.clone();
    reordered.steps.reverse();
    let (r, _) = run(&reordered, None, &[]);
    let ids = |j: &WorkflowRunJournal| {
        j.steps
            .iter()
            .map(|s| (s.id.clone(), s.cache_key.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&j), ids(&r));
}

#[test]
fn hand_built_journal_must_validate_before_serializing() {
    let m = pipeline();
    let (mut j, _) = run(&m, None, &[]);
    j.schema = "other".to_owned();
    assert!(matches!(j.to_json(), Err(WorkflowRunError::WrongSchema(_))));
    let (mut j, _) = run(&m, None, &[]);
    j.steps[0].summary = "\u{0}".to_owned();
    assert!(matches!(j.to_json(), Err(WorkflowRunError::Invalid { .. })));
}
