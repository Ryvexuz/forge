//! Tests for saved-run comparison, regression/drift diffing and replay verification
//! (`forge.workflow-run-snapshot.v1` / `forge.workflow-diff.v1`).

use std::collections::BTreeMap;

use agent_api::workflow_diff::{
    ArtifactDrift, DiffOptions, DiffSeverity, DurationPolicy, MAX_DIFF_BYTES, MAX_SNAPSHOT_BYTES,
    MetricDirection, MetricDrift, MetricPolicy, RUN_SNAPSHOT_SCHEMA, ReplayCheck, RunSnapshot,
    StepDrift, StepDriftKind, StepSnapshot, WORKFLOW_DIFF_SCHEMA, WorkflowDiff, WorkflowDiffError,
    diff_workflow_runs, verify_replay_equivalence,
};
use agent_api::workflow_manifest::{StudioKind, WorkflowManifest, WorkflowStep};
use agent_api::workflow_runner::{
    StepExecutionOutput, StepStatus, WorkflowRunJournal, WorkflowRunner,
};

// ---------------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------------

fn hex(c: char) -> String {
    std::iter::repeat_n(c, 64).collect()
}

fn step(id: &str, status: StepStatus, key: char, ms: u64, arts: &[(&str, char)]) -> StepSnapshot {
    StepSnapshot {
        id: id.to_owned(),
        status,
        cache_key: Some(hex(key)),
        duration_ms: ms,
        artifacts: arts
            .iter()
            .map(|(p, d)| ((*p).to_owned(), hex(*d)))
            .collect(),
    }
}

fn metrics(items: &[(&str, f64)]) -> BTreeMap<String, f64> {
    items.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
}

/// A three-step bake: cad -> sim -> media, with two metrics.
fn baseline(run_id: &str) -> RunSnapshot {
    RunSnapshot {
        schema: RUN_SNAPSHOT_SCHEMA.to_owned(),
        run_id: run_id.to_owned(),
        workflow_name: "bracket pipeline".to_owned(),
        manifest_sha256: hex('1'),
        steps: vec![
            step(
                "cad",
                StepStatus::Succeeded,
                'a',
                100,
                &[("out/cad.step", 'b')],
            ),
            step(
                "sim",
                StepStatus::Succeeded,
                'c',
                1000,
                &[("out/sim.vtu", 'd')],
            ),
            step(
                "media",
                StepStatus::Succeeded,
                'e',
                500,
                &[("out/media.mp4", 'f'), ("out/poster.png", '0')],
            ),
        ],
        metrics: metrics(&[("frame_ms", 16.0), ("peak_stress_mpa", 120.5)]),
    }
}

fn opts() -> DiffOptions {
    DiffOptions::default()
}

fn diff(before: &RunSnapshot, after: &RunSnapshot) -> WorkflowDiff {
    diff_workflow_runs(before, after, &opts()).expect("diff succeeds")
}

fn invalid_context(err: &WorkflowDiffError) -> &str {
    match err {
        WorkflowDiffError::Invalid { context, .. } => context,
        other => panic!("expected Invalid, got {other:?}"),
    }
}

fn invalid_reason(err: &WorkflowDiffError) -> &str {
    match err {
        WorkflowDiffError::Invalid { reason, .. } => reason,
        other => panic!("expected Invalid, got {other:?}"),
    }
}

/// Re-emits a parsed JSON document after `edit`, without re-signing.
fn edit_json(text: &str, edit: impl FnOnce(&mut agent_api::JsonValue)) -> String {
    let mut value = agent_api::parse_json(text).expect("valid json");
    edit(&mut value);
    agent_api::to_json_canonical(&value).expect("serializes")
}

fn obj_mut(v: &mut agent_api::JsonValue) -> &mut BTreeMap<String, agent_api::JsonValue> {
    match v {
        agent_api::JsonValue::Object(m) => m,
        other => panic!("expected object, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------
// Diff engine
// ---------------------------------------------------------------------------------------------

#[test]
fn identical_runs_produce_an_empty_equivalent_diff() {
    let d = diff(&baseline("run-1"), &baseline("run-2"));
    assert!(d.is_empty());
    assert_eq!(d.severity(), DiffSeverity::Equivalent);
    assert!(!d.has_regressions());
    assert_eq!(d.before_run_id, "run-1");
    assert_eq!(d.after_run_id, "run-2");
}

#[test]
fn diff_is_deterministic_and_sorted() {
    let before = baseline("a");
    let mut after = baseline("b");
    after.steps.reverse();
    after.steps[0]
        .artifacts
        .insert("out/z.bin".to_owned(), hex('9'));
    after.steps[0]
        .artifacts
        .insert("out/a.bin".to_owned(), hex('8'));
    after
        .steps
        .push(step("zeta", StepStatus::Succeeded, '2', 1, &[]));
    after
        .steps
        .push(step("alpha", StepStatus::Succeeded, '3', 1, &[]));
    after.metrics.insert("zz".to_owned(), 1.0);
    after.metrics.insert("aa".to_owned(), 1.0);

    let d1 = diff(&before, &after);
    let d2 = diff(&before, &after);
    assert_eq!(d1, d2);
    assert_eq!(d1.to_json().unwrap(), d2.to_json().unwrap());

    let ids: Vec<&str> = d1.steps.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(ids, ["alpha", "zeta"]);
    let arts: Vec<&str> = d1.artifacts.iter().map(|a| a.path.as_str()).collect();
    assert_eq!(arts, ["out/a.bin", "out/z.bin"]);
    let names: Vec<&str> = d1.metrics.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["aa", "zz"]);
}

#[test]
fn removed_step_is_a_regression_and_added_step_a_warning() {
    let before = baseline("a");
    let mut after = baseline("b");
    after.steps.retain(|s| s.id != "media");
    after
        .steps
        .push(step("audio", StepStatus::Succeeded, '7', 10, &[]));

    let d = diff(&before, &after);
    assert_eq!(
        d.steps,
        vec![
            StepDrift {
                id: "audio".to_owned(),
                kind: StepDriftKind::Added,
                severity: DiffSeverity::Warning,
            },
            StepDrift {
                id: "media".to_owned(),
                kind: StepDriftKind::Removed,
                severity: DiffSeverity::Regression,
            },
        ]
    );
    // Artifacts of added and removed steps are covered by the step drift.
    assert!(d.artifacts.is_empty());
    assert!(d.has_regressions());
}

#[test]
fn status_transitions_are_graded_by_completeness() {
    let cases = [
        (
            StepStatus::Succeeded,
            StepStatus::Failed,
            DiffSeverity::Regression,
        ),
        (
            StepStatus::Cached,
            StepStatus::Pending,
            DiffSeverity::Regression,
        ),
        (
            StepStatus::Failed,
            StepStatus::Succeeded,
            DiffSeverity::Info,
        ),
        (
            StepStatus::Succeeded,
            StepStatus::Cached,
            DiffSeverity::Info,
        ),
        (
            StepStatus::Cached,
            StepStatus::Succeeded,
            DiffSeverity::Info,
        ),
        (
            StepStatus::Failed,
            StepStatus::Pending,
            DiffSeverity::Warning,
        ),
    ];
    for (from, to, expected) in cases {
        let kind = StepDriftKind::StatusChanged {
            before: from,
            after: to,
        };
        assert_eq!(kind.severity(), expected, "{from} -> {to}");
    }

    let before = baseline("a");
    let mut after = baseline("b");
    let sim = after.steps.iter_mut().find(|s| s.id == "sim").unwrap();
    sim.status = StepStatus::Failed;
    sim.artifacts.clear();
    let d = diff(&before, &after);
    assert_eq!(d.steps.len(), 1);
    assert_eq!(
        d.steps[0].kind,
        StepDriftKind::StatusChanged {
            before: StepStatus::Succeeded,
            after: StepStatus::Failed,
        }
    );
    assert_eq!(d.steps[0].severity, DiffSeverity::Regression);
    assert_eq!(
        d.artifacts,
        vec![ArtifactDrift {
            step_id: "sim".to_owned(),
            path: "out/sim.vtu".to_owned(),
            before: Some(hex('d')),
            after: None,
            severity: DiffSeverity::Regression,
        }]
    );
}

#[test]
fn cache_key_change_is_info_and_changes_artifact_grading() {
    let before = baseline("a");
    let mut after = baseline("b");
    let cad = after.steps.iter_mut().find(|s| s.id == "cad").unwrap();
    cad.cache_key = Some(hex('9'));
    cad.artifacts.insert("out/cad.step".to_owned(), hex('8'));

    let d = diff(&before, &after);
    assert_eq!(d.steps.len(), 1);
    assert_eq!(d.steps[0].kind, StepDriftKind::CacheKeyChanged);
    assert_eq!(d.steps[0].severity, DiffSeverity::Info);
    // New inputs, new output: worth a look but expected.
    assert_eq!(d.artifacts[0].severity, DiffSeverity::Warning);
    assert_eq!(d.severity(), DiffSeverity::Warning);
}

#[test]
fn changed_output_with_identical_inputs_is_a_nondeterminism_regression() {
    let before = baseline("a");
    let mut after = baseline("b");
    after.steps[2]
        .artifacts
        .insert("out/media.mp4".to_owned(), hex('5'));
    let d = diff(&before, &after);
    assert!(d.steps.is_empty());
    assert_eq!(d.artifacts.len(), 1);
    assert_eq!(d.artifacts[0].severity, DiffSeverity::Regression);
    assert_eq!(d.artifacts[0].before, Some(hex('f')));
    assert_eq!(d.artifacts[0].after, Some(hex('5')));
}

#[test]
fn new_artifact_is_info() {
    let before = baseline("a");
    let mut after = baseline("b");
    after.steps[0]
        .artifacts
        .insert("out/cad.glb".to_owned(), hex('4'));
    let d = diff(&before, &after);
    assert_eq!(d.artifacts.len(), 1);
    assert_eq!(d.artifacts[0].before, None);
    assert_eq!(d.artifacts[0].severity, DiffSeverity::Info);
    assert_eq!(d.severity(), DiffSeverity::Info);
    assert_eq!(d.count(DiffSeverity::Info), 1);
}

#[test]
fn duration_regression_needs_ratio_and_floor() {
    let before = baseline("a");
    let mut after = baseline("b");
    // sim: 1000 -> 1400 is +40%: under the default 50% ratio.
    after.steps[1].duration_ms = 1400;
    // cad: 100 -> 300 is +200% but only +200 ms: under the default 250 ms floor.
    after.steps[0].duration_ms = 300;
    assert!(diff(&before, &after).is_empty());

    // media: 500 -> 1000 is +100% and +500 ms.
    after.steps[2].duration_ms = 1000;
    let d = diff(&before, &after);
    assert_eq!(
        d.steps,
        vec![StepDrift {
            id: "media".to_owned(),
            kind: StepDriftKind::DurationRegressed {
                before_ms: 500,
                after_ms: 1000,
            },
            severity: DiffSeverity::Warning,
        }]
    );

    // Faster is never flagged; disabling the policy ignores durations entirely.
    let no_duration = DiffOptions {
        duration: None,
        ..opts()
    };
    assert!(
        diff_workflow_runs(&before, &after, &no_duration)
            .unwrap()
            .is_empty()
    );
    assert!(diff(&after, &before).is_empty());

    let strict = DiffOptions {
        duration: Some(DurationPolicy {
            max_slowdown_ratio: 0.0,
            min_delta_ms: 1,
        }),
        ..opts()
    };
    let d = diff_workflow_runs(&before, &after, &strict).unwrap();
    assert_eq!(d.steps.len(), 3);
}

#[test]
fn metric_tolerance_is_absolute_plus_relative() {
    let p = MetricPolicy {
        abs_tolerance: 0.5,
        rel_tolerance: 0.1,
        direction: MetricDirection::Neutral,
    };
    // 0.5 + 0.1 * 20 = 2.5
    assert!(p.within(18.0, 20.0));
    assert!(p.within(20.0, 17.5));
    assert!(!p.within(20.0, 17.4));
    assert!(MetricPolicy::default().within(3.0, 3.0));
    assert!(!MetricPolicy::default().within(3.0, 3.000_000_1));
}

#[test]
fn metric_drift_respects_direction_and_per_metric_policy() {
    let before = baseline("a");
    let mut after = baseline("b");
    after.metrics.insert("frame_ms".to_owned(), 20.0);
    after.metrics.insert("peak_stress_mpa".to_owned(), 100.0);

    // Default policy: exact and neutral -> two warnings.
    let d = diff(&before, &after);
    assert_eq!(d.metrics.len(), 2);
    assert!(
        d.metrics
            .iter()
            .all(|m| m.severity == DiffSeverity::Warning)
    );

    let mut options = opts();
    options.metric_policies.insert(
        "frame_ms".to_owned(),
        MetricPolicy {
            abs_tolerance: 1.0,
            rel_tolerance: 0.0,
            direction: MetricDirection::LowerIsBetter,
        },
    );
    options.metric_policies.insert(
        "peak_stress_mpa".to_owned(),
        MetricPolicy {
            abs_tolerance: 0.0,
            rel_tolerance: 0.0,
            direction: MetricDirection::LowerIsBetter,
        },
    );
    let d = diff_workflow_runs(&before, &after, &options).unwrap();
    assert_eq!(
        d.metrics,
        vec![
            MetricDrift {
                name: "frame_ms".to_owned(),
                before: Some(16.0),
                after: Some(20.0),
                severity: DiffSeverity::Regression,
            },
            MetricDrift {
                name: "peak_stress_mpa".to_owned(),
                before: Some(120.5),
                after: Some(100.0),
                severity: DiffSeverity::Info,
            },
        ]
    );
    assert_eq!(d.metrics[0].delta(), Some(4.0));
    assert_eq!(d.metrics[1].delta(), Some(-20.5));

    // Within tolerance -> not listed.
    options.default_metric = MetricPolicy {
        abs_tolerance: 50.0,
        rel_tolerance: 0.0,
        direction: MetricDirection::HigherIsBetter,
    };
    options.metric_policies.clear();
    assert!(
        diff_workflow_runs(&before, &after, &options)
            .unwrap()
            .is_empty()
    );

    // Higher-is-better flips the grading.
    options.default_metric.abs_tolerance = 0.0;
    let d = diff_workflow_runs(&before, &after, &options).unwrap();
    assert_eq!(d.metrics[0].severity, DiffSeverity::Info);
    assert_eq!(d.metrics[1].severity, DiffSeverity::Regression);
}

#[test]
fn missing_metric_is_a_regression_and_new_metric_info() {
    let before = baseline("a");
    let mut after = baseline("b");
    after.metrics.remove("frame_ms");
    after.metrics.insert("vram_mb".to_owned(), 512.0);
    let d = diff(&before, &after);
    assert_eq!(d.metrics.len(), 2);
    assert_eq!(d.metrics[0].name, "frame_ms");
    assert_eq!(d.metrics[0].after, None);
    assert_eq!(d.metrics[0].severity, DiffSeverity::Regression);
    assert_eq!(d.metrics[0].delta(), None);
    assert_eq!(d.metrics[1].name, "vram_mb");
    assert_eq!(d.metrics[1].severity, DiffSeverity::Info);
}

#[test]
fn manifest_and_name_changes_are_flagged() {
    let before = baseline("a");
    let mut after = baseline("b");
    after.manifest_sha256 = hex('2');
    let d = diff(&before, &after);
    assert!(d.manifest_changed);
    assert!(!d.is_empty());
    assert_eq!(d.severity(), DiffSeverity::Info);

    after.workflow_name = "renamed".to_owned();
    let d = diff(&before, &after);
    assert!(d.workflow_name_changed);
    assert_eq!(d.severity(), DiffSeverity::Warning);
}

#[test]
fn extreme_metric_values_do_not_overflow_the_diff() {
    let mut before = baseline("a");
    let mut after = baseline("b");
    before.metrics = metrics(&[("x", -f64::MAX)]);
    after.metrics = metrics(&[("x", f64::MAX)]);
    let d = diff(&before, &after);
    assert_eq!(d.metrics.len(), 1);
    assert_eq!(
        d.metrics[0].delta(),
        None,
        "overflowing delta is not reported as inf"
    );
    let text = d.to_json().unwrap();
    assert_eq!(WorkflowDiff::from_json_str(&text).unwrap(), d);
}

// ---------------------------------------------------------------------------------------------
// Fail-closed validation
// ---------------------------------------------------------------------------------------------

#[test]
fn rejects_non_finite_tolerances() {
    let (a, b) = (baseline("a"), baseline("b"));
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut o = opts();
        o.default_metric.abs_tolerance = bad;
        assert!(matches!(
            diff_workflow_runs(&a, &b, &o),
            Err(WorkflowDiffError::NonFinite { .. })
        ));

        let mut o = opts();
        o.metric_policies.insert(
            "frame_ms".to_owned(),
            MetricPolicy {
                rel_tolerance: bad,
                ..MetricPolicy::default()
            },
        );
        assert!(matches!(
            diff_workflow_runs(&a, &b, &o),
            Err(WorkflowDiffError::NonFinite { .. })
        ));

        let o = DiffOptions {
            duration: Some(DurationPolicy {
                max_slowdown_ratio: bad,
                min_delta_ms: 0,
            }),
            ..opts()
        };
        assert!(matches!(
            diff_workflow_runs(&a, &b, &o),
            Err(WorkflowDiffError::NonFinite { .. })
        ));
        assert!(matches!(
            verify_replay_equivalence(&a, &b, &{
                let mut o = opts();
                o.default_metric.rel_tolerance = bad;
                o
            }),
            Err(WorkflowDiffError::NonFinite { .. })
        ));
    }
}

#[test]
fn rejects_negative_tolerances_and_bad_policy_names() {
    let (a, b) = (baseline("a"), baseline("b"));
    let mut o = opts();
    o.default_metric.abs_tolerance = -1.0;
    let err = diff_workflow_runs(&a, &b, &o).unwrap_err();
    assert!(invalid_reason(&err).contains("negative"));

    let mut o = opts();
    o.metric_policies
        .insert("bad name".to_owned(), MetricPolicy::default());
    assert!(diff_workflow_runs(&a, &b, &o).is_err());
}

#[test]
fn rejects_non_finite_metric_values() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let a = baseline("a");
        let mut b = baseline("b");
        b.metrics.insert("frame_ms".to_owned(), bad);
        assert!(matches!(
            diff_workflow_runs(&a, &b, &opts()),
            Err(WorkflowDiffError::NonFinite { .. })
        ));
        assert!(matches!(
            diff_workflow_runs(&b, &a, &opts()),
            Err(WorkflowDiffError::NonFinite { .. })
        ));
        assert!(matches!(
            b.to_json(),
            Err(WorkflowDiffError::NonFinite { .. })
        ));
        assert!(matches!(
            RunSnapshot::from_journal("x", &journal_with(None, None, None), metrics(&[("m", bad)])),
            Err(WorkflowDiffError::NonFinite { .. })
        ));
    }
}

#[test]
fn rejects_mismatched_and_unsupported_schemas() {
    let a = baseline("a");
    let mut b = baseline("b");
    b.schema = "forge.workflow-run-snapshot.v2".to_owned();
    assert_eq!(
        diff_workflow_runs(&a, &b, &opts()).unwrap_err(),
        WorkflowDiffError::SchemaMismatch {
            before: RUN_SNAPSHOT_SCHEMA.to_owned(),
            after: "forge.workflow-run-snapshot.v2".to_owned(),
        }
    );
    assert!(matches!(
        verify_replay_equivalence(&a, &b, &opts()),
        Err(WorkflowDiffError::SchemaMismatch { .. })
    ));

    let mut a2 = a.clone();
    a2.schema = b.schema.clone();
    assert!(matches!(
        diff_workflow_runs(&a2, &b, &opts()),
        Err(WorkflowDiffError::WrongSchema { .. })
    ));
}

#[test]
fn rejects_empty_and_unsafe_run_ids() {
    let a = baseline("a");
    for bad in ["", "has space", "slash/id", "new\nline", &"x".repeat(129)] {
        let b = baseline(bad);
        let err = diff_workflow_runs(&a, &b, &opts()).unwrap_err();
        assert_eq!(invalid_context(&err), "run_id", "{bad:?}");
        assert!(b.to_json().is_err());
    }
    let err = diff_workflow_runs(&a, &baseline(""), &opts()).unwrap_err();
    assert!(invalid_reason(&err).contains("empty"));
    // Allowed punctuation.
    assert!(diff_workflow_runs(&a, &baseline("nightly-2026.12.21_r1:abc+1"), &opts()).is_ok());
}

type Mutation = Box<dyn Fn(&mut RunSnapshot)>;

#[test]
fn rejects_invalid_snapshot_contents() {
    let a = baseline("a");
    let mutations: Vec<(&str, Mutation)> = vec![
        ("empty steps", Box::new(|s| s.steps.clear())),
        (
            "bad manifest",
            Box::new(|s| s.manifest_sha256 = "ABC".to_owned()),
        ),
        (
            "empty name",
            Box::new(|s| s.workflow_name = "  ".to_owned()),
        ),
        (
            "duplicate step",
            Box::new(|s| {
                let dup = s.steps[0].clone();
                s.steps.push(dup);
            }),
        ),
        (
            "bad step id",
            Box::new(|s| s.steps[0].id = "a b".to_owned()),
        ),
        (
            "bad cache key",
            Box::new(|s| s.steps[0].cache_key = Some("zz".to_owned())),
        ),
        (
            "bad digest",
            Box::new(|s| {
                s.steps[0]
                    .artifacts
                    .insert("out/x".to_owned(), "nothex".to_owned());
            }),
        ),
        (
            "absolute path",
            Box::new(|s| {
                s.steps[0]
                    .artifacts
                    .insert("/etc/passwd".to_owned(), hex('1'));
            }),
        ),
        (
            "traversal path",
            Box::new(|s| {
                s.steps[0].artifacts.insert("out/../x".to_owned(), hex('1'));
            }),
        ),
        (
            "failed with artifacts",
            Box::new(|s| s.steps[0].status = StepStatus::Failed),
        ),
        (
            "skipped with duration",
            Box::new(|s| {
                s.steps[0].status = StepStatus::Skipped;
                s.steps[0].artifacts.clear();
            }),
        ),
        (
            "bad metric name",
            Box::new(|s| {
                s.metrics.insert(String::new(), 1.0);
            }),
        ),
    ];
    for (label, mutate) in mutations {
        let mut b = baseline("b");
        mutate(&mut b);
        assert!(
            matches!(
                diff_workflow_runs(&a, &b, &opts()),
                Err(WorkflowDiffError::Invalid { .. })
            ),
            "{label}"
        );
        assert!(b.validate().is_err(), "{label}");
    }
}

// ---------------------------------------------------------------------------------------------
// Snapshot JSON
// ---------------------------------------------------------------------------------------------

#[test]
fn snapshot_json_round_trips_canonically() {
    let mut s = baseline("run-1");
    s.steps[1].cache_key = None;
    s.steps[1].status = StepStatus::Skipped;
    s.steps[1].duration_ms = 0;
    s.steps[1].artifacts.clear();
    s.metrics.insert("whole".to_owned(), 3.0);
    s.metrics.insert("tiny".to_owned(), 1e-12);
    s.metrics.insert("neg_zero".to_owned(), -0.0);
    let text = s.to_json().unwrap();
    assert!(text.contains("\"snapshot_sha256\":\""));
    assert!(text.contains(&format!("\"schema\":\"{RUN_SNAPSHOT_SCHEMA}\"")));
    assert!(!text.contains('\n'));
    let back = RunSnapshot::from_json_str(&text).unwrap();
    assert_eq!(back, s);
    assert_eq!(back.to_json().unwrap(), text);
}

#[test]
fn snapshot_accepts_exact_integer_metrics() {
    let text = baseline("r").to_json().unwrap();
    // Swap a float for an integer and re-sign: integers are accepted where exact.
    let resigned = resign(&edit_json(&text, |v| {
        obj_mut(obj_mut(v).get_mut("metrics").unwrap())
            .insert("count".to_owned(), agent_api::JsonValue::Int(7));
    }));
    let s = RunSnapshot::from_json_str(&resigned).unwrap();
    assert_eq!(s.metrics["count"], 7.0);

    let resigned = resign(&edit_json(&text, |v| {
        obj_mut(obj_mut(v).get_mut("metrics").unwrap())
            .insert("count".to_owned(), agent_api::JsonValue::Int(i64::MAX));
    }));
    assert!(RunSnapshot::from_json_str(&resigned).is_err());
}

/// Recomputes `snapshot_sha256` by asking the library: parse fields, rebuild, re-serialize.
fn resign(text: &str) -> String {
    let mut value = agent_api::parse_json(text).unwrap();
    let root = obj_mut(&mut value);
    root.remove("snapshot_sha256");
    let body = agent_api::to_json_canonical(&agent_api::JsonValue::Object(root.clone())).unwrap();
    let digest = sha256_hex(body.as_bytes());
    root.insert(
        "snapshot_sha256".to_owned(),
        agent_api::JsonValue::String(digest),
    );
    agent_api::to_json_canonical(&value).unwrap()
}

fn sha256_hex(bytes: &[u8]) -> String {
    // Derive the digest through the runner's public artifact hashing.
    let out = StepExecutionOutput::new("").with_artifact_bytes("x", bytes);
    out.artifacts["x"].clone()
}

#[test]
fn snapshot_rejects_tampering() {
    let text = baseline("run-1").to_json().unwrap();
    let tampered = text.replace("\"frame_ms\":16.0", "\"frame_ms\":15.0");
    assert_ne!(tampered, text);
    assert!(matches!(
        RunSnapshot::from_json_str(&tampered),
        Err(WorkflowDiffError::Tampered { .. })
    ));
    // Re-signing a tampered but valid document is accepted (integrity, not authenticity).
    assert_eq!(
        RunSnapshot::from_json_str(&resign(&tampered))
            .unwrap()
            .metrics["frame_ms"],
        15.0
    );
}

#[test]
fn snapshot_rejects_malformed_json() {
    for bad in [
        "",
        "{",
        "[]",
        "null",
        "{\"schema\":1}",
        "{\"schema\":\"forge.workflow-run-snapshot.v1\",\"schema\":\"x\"}",
    ] {
        assert!(RunSnapshot::from_json_str(bad).is_err(), "{bad:?}");
    }
    assert!(matches!(
        RunSnapshot::from_json_str("{not json"),
        Err(WorkflowDiffError::Parse(_))
    ));
}

#[test]
fn snapshot_rejects_wrong_schema_unknown_and_missing_fields() {
    let text = baseline("run-1").to_json().unwrap();
    let wrong = resign(&edit_json(&text, |v| {
        obj_mut(v).insert(
            "schema".to_owned(),
            agent_api::JsonValue::String("forge.workflow-run-snapshot.v9".to_owned()),
        );
    }));
    assert!(matches!(
        RunSnapshot::from_json_str(&wrong),
        Err(WorkflowDiffError::WrongSchema { .. })
    ));

    let unknown = resign(&edit_json(&text, |v| {
        obj_mut(v).insert("extra".to_owned(), agent_api::JsonValue::Bool(true));
    }));
    let err = RunSnapshot::from_json_str(&unknown).unwrap_err();
    assert!(invalid_reason(&err).contains("unknown field 'extra'"));

    let missing = resign(&edit_json(&text, |v| {
        obj_mut(v).remove("metrics");
    }));
    let err = RunSnapshot::from_json_str(&missing).unwrap_err();
    assert!(invalid_reason(&err).contains("missing field 'metrics'"));

    let empty_id = resign(&edit_json(&text, |v| {
        obj_mut(v).insert(
            "run_id".to_owned(),
            agent_api::JsonValue::String(String::new()),
        );
    }));
    let err = RunSnapshot::from_json_str(&empty_id).unwrap_err();
    assert_eq!(invalid_context(&err), "run_id");

    let negative = resign(&edit_json(&text, |v| {
        let steps = obj_mut(v).get_mut("steps").unwrap();
        let agent_api::JsonValue::Array(items) = steps else {
            panic!()
        };
        obj_mut(&mut items[0]).insert("duration_ms".to_owned(), agent_api::JsonValue::Int(-1));
    }));
    assert!(RunSnapshot::from_json_str(&negative).is_err());

    let bad_status = resign(&edit_json(&text, |v| {
        let steps = obj_mut(v).get_mut("steps").unwrap();
        let agent_api::JsonValue::Array(items) = steps else {
            panic!()
        };
        obj_mut(&mut items[0]).insert(
            "status".to_owned(),
            agent_api::JsonValue::String("exploded".to_owned()),
        );
    }));
    assert!(RunSnapshot::from_json_str(&bad_status).is_err());

    let string_metric = resign(&edit_json(&text, |v| {
        obj_mut(obj_mut(v).get_mut("metrics").unwrap()).insert(
            "frame_ms".to_owned(),
            agent_api::JsonValue::String("16".to_owned()),
        );
    }));
    assert!(RunSnapshot::from_json_str(&string_metric).is_err());
}

#[test]
fn snapshot_rejects_oversized_input() {
    let big = " ".repeat(MAX_SNAPSHOT_BYTES + 1);
    assert!(matches!(
        RunSnapshot::from_json_str(&big),
        Err(WorkflowDiffError::TooLarge { .. })
    ));
}

// ---------------------------------------------------------------------------------------------
// Diff JSON
// ---------------------------------------------------------------------------------------------

fn rich_diff() -> WorkflowDiff {
    let before = baseline("before");
    let mut after = baseline("after");
    after.manifest_sha256 = hex('2');
    after.steps[0].cache_key = Some(hex('9'));
    after.steps[0]
        .artifacts
        .insert("out/cad.step".to_owned(), hex('8'));
    after.steps[1].status = StepStatus::Failed;
    after.steps[1].artifacts.clear();
    after.steps[2].duration_ms = 5000;
    after
        .steps
        .push(step("audio", StepStatus::Cached, '6', 0, &[]));
    after.metrics.insert("frame_ms".to_owned(), 33.25);
    after.metrics.remove("peak_stress_mpa");
    after.metrics.insert("new_metric".to_owned(), 1.0);
    diff(&before, &after)
}

#[test]
fn diff_json_round_trips_canonically() {
    let d = rich_diff();
    assert_eq!(d.severity(), DiffSeverity::Regression);
    let text = d.to_json().unwrap();
    assert!(text.starts_with('{'));
    assert!(text.contains(&format!("\"schema\":\"{WORKFLOW_DIFF_SCHEMA}\"")));
    assert!(text.contains("\"kind\":\"diff\""));
    assert!(text.contains("\"severity\":\"regression\""));
    assert!(text.contains("\"kind\":\"duration_regressed\""));
    let back = WorkflowDiff::from_json_str(&text).unwrap();
    assert_eq!(back, d);
    assert_eq!(back.to_json().unwrap(), text);

    let empty = diff(&baseline("x"), &baseline("y"));
    let text = empty.to_json().unwrap();
    assert!(text.contains("\"severity\":\"equivalent\""));
    assert_eq!(WorkflowDiff::from_json_str(&text).unwrap(), empty);
}

#[test]
fn diff_json_rejects_inconsistent_documents() {
    let text = rich_diff().to_json().unwrap();

    // Recorded overall severity must match the entries.
    let downgraded = text.replacen(
        "\"severity\":\"regression\",\"steps\"",
        "\"severity\":\"info\",\"steps\"",
        1,
    );
    assert_ne!(downgraded, text);
    let err = WorkflowDiff::from_json_str(&downgraded).unwrap_err();
    assert!(invalid_reason(&err).contains("recorded severity"));

    // A removed step must stay a regression.
    let mut d = rich_diff();
    d.steps.push(StepDrift {
        id: "zzz".to_owned(),
        kind: StepDriftKind::Removed,
        severity: DiffSeverity::Info,
    });
    assert!(d.to_json().is_err());

    // Entries must be sorted and unique.
    let mut d = rich_diff();
    d.metrics.reverse();
    assert!(d.validate().is_err());
    let mut d = rich_diff();
    let dup = d.artifacts[0].clone();
    d.artifacts.push(dup);
    assert!(d.validate().is_err());

    // A status change between equal statuses or a non-increasing duration is meaningless.
    let mut d = rich_diff();
    d.steps = vec![StepDrift {
        id: "a".to_owned(),
        kind: StepDriftKind::StatusChanged {
            before: StepStatus::Failed,
            after: StepStatus::Failed,
        },
        severity: DiffSeverity::Warning,
    }];
    assert!(d.validate().is_err());
    d.steps = vec![StepDrift {
        id: "a".to_owned(),
        kind: StepDriftKind::DurationRegressed {
            before_ms: 10,
            after_ms: 10,
        },
        severity: DiffSeverity::Warning,
    }];
    assert!(d.validate().is_err());

    // Artifact drifts must actually differ.
    let mut d = rich_diff();
    d.artifacts[0].after = d.artifacts[0].before.clone();
    assert!(d.validate().is_err());

    // Non-finite metric values in an in-memory diff are refused.
    let mut d = rich_diff();
    d.metrics[0].after = Some(f64::NAN);
    assert!(matches!(
        d.to_json(),
        Err(WorkflowDiffError::NonFinite { .. })
    ));
}

#[test]
fn diff_json_rejects_wrong_schema_kind_and_fields() {
    let text = rich_diff().to_json().unwrap();
    let wrong_schema = text.replace(WORKFLOW_DIFF_SCHEMA, "forge.workflow-diff.v0");
    assert!(matches!(
        WorkflowDiff::from_json_str(&wrong_schema),
        Err(WorkflowDiffError::WrongSchema { .. })
    ));
    let wrong_kind = text.replacen("\"kind\":\"diff\"", "\"kind\":\"replay_check\"", 1);
    assert!(WorkflowDiff::from_json_str(&wrong_kind).is_err());

    let extra = edit_json(&text, |v| {
        obj_mut(v).insert("x".to_owned(), agent_api::JsonValue::Null);
    });
    assert!(WorkflowDiff::from_json_str(&extra).is_err());
    let missing = edit_json(&text, |v| {
        obj_mut(v).remove("metrics");
    });
    assert!(WorkflowDiff::from_json_str(&missing).is_err());
    let empty_id = edit_json(&text, |v| {
        obj_mut(v).insert(
            "after_run_id".to_owned(),
            agent_api::JsonValue::String(String::new()),
        );
    });
    assert!(WorkflowDiff::from_json_str(&empty_id).is_err());
    let unknown_kind = text.replacen(
        "\"kind\":\"duration_regressed\"",
        "\"kind\":\"exploded\"",
        1,
    );
    assert!(WorkflowDiff::from_json_str(&unknown_kind).is_err());
    let string_metric = text.replacen("\"after\":33.25", "\"after\":\"33.25\"", 1);
    assert_ne!(string_metric, text);
    assert!(WorkflowDiff::from_json_str(&string_metric).is_err());
    assert!(matches!(
        WorkflowDiff::from_json_str(&" ".repeat(MAX_DIFF_BYTES + 1)),
        Err(WorkflowDiffError::TooLarge { .. })
    ));
    assert!(matches!(
        WorkflowDiff::from_json_str("{\"a\":"),
        Err(WorkflowDiffError::Parse(_))
    ));
}

// ---------------------------------------------------------------------------------------------
// Replay verification
// ---------------------------------------------------------------------------------------------

#[test]
fn identical_replay_is_equivalent_even_when_slower_or_cached() {
    let original = baseline("orig");
    let mut replay = baseline("replay");
    replay.steps[0].status = StepStatus::Cached;
    replay.steps[1].duration_ms = 999_999;
    let check = verify_replay_equivalence(&original, &replay, &opts()).unwrap();
    assert!(check.equivalent, "{:?}", check.mismatches);
    assert!(check.mismatches.is_empty());
    // The status change is still visible in the diff, but durations are ignored for replay.
    assert_eq!(check.diff.steps.len(), 1);
    assert_eq!(check.diff.severity(), DiffSeverity::Info);
}

#[test]
fn replay_detects_every_kind_of_divergence() {
    let original = baseline("orig");
    let mut replay = baseline("replay");
    replay.manifest_sha256 = hex('2');
    replay.steps[0].cache_key = Some(hex('9'));
    replay.steps[1].status = StepStatus::Failed;
    replay.steps[1].artifacts.clear();
    replay.steps[2]
        .artifacts
        .insert("out/media.mp4".to_owned(), hex('3'));
    replay.metrics.insert("frame_ms".to_owned(), 16.5);

    let check = verify_replay_equivalence(&original, &replay, &opts()).unwrap();
    assert!(!check.equivalent);
    assert_eq!(
        check.mismatches,
        vec![
            "manifest_sha256 differs".to_owned(),
            "step 'cad': cache key differs".to_owned(),
            "step 'sim': status succeeded -> failed".to_owned(),
            "artifact 'out/media.mp4' of step 'media': digest differs".to_owned(),
            "artifact 'out/sim.vtu' of step 'sim': missing from replay".to_owned(),
            "metric 'frame_ms': 16 -> 16.5 exceeds tolerance".to_owned(),
        ]
    );
}

#[test]
fn replay_metric_tolerance_is_honoured() {
    let original = baseline("orig");
    let mut replay = baseline("replay");
    replay.metrics.insert("frame_ms".to_owned(), 16.000_001);
    assert!(
        !verify_replay_equivalence(&original, &replay, &opts())
            .unwrap()
            .equivalent
    );
    let mut o = opts();
    o.default_metric.rel_tolerance = 1e-6;
    assert!(
        verify_replay_equivalence(&original, &replay, &o)
            .unwrap()
            .equivalent
    );
}

#[test]
fn replay_rejects_same_run_id() {
    let err = verify_replay_equivalence(&baseline("same"), &baseline("same"), &opts()).unwrap_err();
    assert_eq!(invalid_context(&err), "replay_run_id");
    // Plain diffing a run against itself is allowed.
    assert!(diff(&baseline("same"), &baseline("same")).is_empty());
}

#[test]
fn replay_check_json_round_trips_and_is_validated() {
    let original = baseline("orig");
    let mut replay = baseline("replay");
    replay.steps[2]
        .artifacts
        .insert("out/media.mp4".to_owned(), hex('3'));
    let check = verify_replay_equivalence(&original, &replay, &opts()).unwrap();
    let text = check.to_json().unwrap();
    assert!(text.contains("\"kind\":\"replay_check\""));
    assert!(text.contains("\"equivalent\":false"));
    let back = ReplayCheck::from_json_str(&text).unwrap();
    assert_eq!(back, check);
    assert_eq!(back.to_json().unwrap(), text);

    // Claiming equivalence while mismatches exist is refused.
    let lie = text.replace("\"equivalent\":false", "\"equivalent\":true");
    assert!(ReplayCheck::from_json_str(&lie).is_err());
    // Dropping the mismatch list is refused.
    let hidden = edit_json(&text, |v| {
        obj_mut(v).insert(
            "mismatches".to_owned(),
            agent_api::JsonValue::Array(Vec::new()),
        );
    });
    assert!(ReplayCheck::from_json_str(&hidden).is_err());
    // Run ids must agree with the embedded diff.
    let mut bad = check.clone();
    bad.replay_run_id = "other".to_owned();
    assert!(bad.to_json().is_err());
    // A diff document is not a replay check and vice versa.
    assert!(ReplayCheck::from_json_str(&check.diff.to_json().unwrap()).is_err());
    assert!(WorkflowDiff::from_json_str(&text).is_err());

    let ok = verify_replay_equivalence(&original, &baseline("r2"), &opts()).unwrap();
    let text = ok.to_json().unwrap();
    assert!(text.contains("\"equivalent\":true"));
    assert_eq!(ReplayCheck::from_json_str(&text).unwrap(), ok);
}

// ---------------------------------------------------------------------------------------------
// Integration with the workflow runner
// ---------------------------------------------------------------------------------------------

fn manifest() -> WorkflowManifest {
    let step = |id: &str, studio, verb: &str, args: &[&str], deps: &[&str]| WorkflowStep {
        id: id.to_owned(),
        studio,
        verb: verb.to_owned(),
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        depends_on: deps.iter().map(|s| (*s).to_owned()).collect(),
        produces: vec![format!("forge://{id}/out")],
    };
    let m = WorkflowManifest {
        schema: "forge.workflow.v1".to_owned(),
        name: "bracket pipeline".to_owned(),
        description: None,
        steps: vec![
            step("cad", StudioKind::Cad, "cad_box", &["2.0"], &[]),
            step(
                "sim",
                StudioKind::SimAnalysis,
                "sim_static",
                &["1200N"],
                &["cad"],
            ),
            step(
                "media",
                StudioKind::Media,
                "media_render",
                &["1080p"],
                &["sim"],
            ),
        ],
    };
    m.validate().expect("manifest is valid");
    m
}

/// Runs the manifest; `salt` perturbs one step's output bytes, `fail` fails one step.
fn journal_with(
    previous: Option<&WorkflowRunJournal>,
    salt: Option<&str>,
    fail: Option<&str>,
) -> WorkflowRunJournal {
    WorkflowRunner::new()
        .execute_with(&manifest(), previous, |s| {
            if fail == Some(s.id.as_str()) {
                return Err("exploded".to_owned());
            }
            let extra = if salt == Some(s.id.as_str()) { "!" } else { "" };
            let bytes = format!("{} {}{extra}", s.verb, s.args.join(" "));
            Ok(StepExecutionOutput::new(format!("ran {}", s.id))
                .with_artifact_bytes(format!("out/{}.bin", s.id), bytes.as_bytes())
                .with_duration_ms(10))
        })
        .expect("run produces a journal")
}

#[test]
fn snapshots_from_runner_journals_replay_equivalently() {
    let first = journal_with(None, None, None);
    let second = journal_with(None, None, None);
    let cached = journal_with(Some(&first), None, None);
    assert!(cached.steps.iter().all(|s| s.status == StepStatus::Cached));

    let m = metrics(&[("frame_ms", 16.0)]);
    let a = RunSnapshot::from_journal("first", &first, m.clone()).unwrap();
    let b = RunSnapshot::from_journal("second", &second, m.clone()).unwrap();
    let c = RunSnapshot::from_journal("cached", &cached, m).unwrap();
    assert_eq!(a.steps.len(), 3);
    assert_eq!(a.step("sim").unwrap().artifacts.len(), 1);

    assert!(
        verify_replay_equivalence(&a, &b, &opts())
            .unwrap()
            .equivalent
    );
    assert!(diff(&a, &b).is_empty());
    let check = verify_replay_equivalence(&a, &c, &opts()).unwrap();
    assert!(check.equivalent, "{:?}", check.mismatches);
    assert_eq!(check.diff.steps.len(), 3);

    // Snapshots of real runs survive a JSON round trip.
    let text = a.to_json().unwrap();
    assert_eq!(
        RunSnapshot::from_journal("first", &first, a.metrics.clone())
            .unwrap()
            .to_json()
            .unwrap(),
        text
    );
    assert_eq!(RunSnapshot::from_json_str(&text).unwrap(), a);
}

#[test]
fn nondeterministic_runner_output_is_caught_as_a_regression() {
    let first = journal_with(None, None, None);
    let drifted = journal_with(None, Some("sim"), None);
    let a = RunSnapshot::from_journal("first", &first, BTreeMap::new()).unwrap();
    let b = RunSnapshot::from_journal("drifted", &drifted, BTreeMap::new()).unwrap();

    let d = diff(&a, &b);
    // sim's inputs are unchanged, so a different output is a nondeterminism regression.
    let sim_art = d.artifacts.iter().find(|x| x.step_id == "sim").unwrap();
    assert_eq!(sim_art.severity, DiffSeverity::Regression);
    // Its downstream cache key changes because the upstream output digest changed.
    assert!(
        d.steps
            .iter()
            .any(|s| s.id == "media" && s.kind == StepDriftKind::CacheKeyChanged)
    );
    let check = verify_replay_equivalence(&a, &b, &opts()).unwrap();
    assert!(!check.equivalent);
}

#[test]
fn failed_runner_step_is_a_regression() {
    let first = journal_with(None, None, None);
    let failed = journal_with(None, None, Some("sim"));
    let a = RunSnapshot::from_journal("ok", &first, BTreeMap::new()).unwrap();
    let b = RunSnapshot::from_journal("broken", &failed, BTreeMap::new()).unwrap();
    let d = diff(&a, &b);
    assert!(d.has_regressions());
    let statuses: Vec<(&str, StepDriftKind)> =
        d.steps.iter().map(|s| (s.id.as_str(), s.kind)).collect();
    assert!(statuses.contains(&(
        "sim",
        StepDriftKind::StatusChanged {
            before: StepStatus::Succeeded,
            after: StepStatus::Failed,
        }
    )));
    assert!(statuses.contains(&(
        "media",
        StepDriftKind::StatusChanged {
            before: StepStatus::Succeeded,
            after: StepStatus::Skipped,
        }
    )));
}

#[test]
fn from_journal_rejects_invalid_journals_and_run_ids() {
    let mut j = journal_with(None, None, None);
    assert!(RunSnapshot::from_journal("", &j, BTreeMap::new()).is_err());
    j.manifest_sha256 = "nope".to_owned();
    let err = RunSnapshot::from_journal("r", &j, BTreeMap::new()).unwrap_err();
    assert_eq!(invalid_context(&err), "journal");
}

#[test]
fn severity_names_round_trip_and_order() {
    for s in DiffSeverity::ALL {
        assert_eq!(DiffSeverity::from_name(s.as_str()), Some(s));
        assert_eq!(s.to_string(), s.as_str());
    }
    assert_eq!(DiffSeverity::from_name("fatal"), None);
    assert!(DiffSeverity::Equivalent < DiffSeverity::Info);
    assert!(DiffSeverity::Info < DiffSeverity::Warning);
    assert!(DiffSeverity::Warning < DiffSeverity::Regression);
    assert_eq!(DiffSeverity::default(), DiffSeverity::Equivalent);
}

#[test]
fn errors_display_meaningfully() {
    let e = WorkflowDiffError::SchemaMismatch {
        before: "a".to_owned(),
        after: "b".to_owned(),
    };
    assert!(e.to_string().contains("different schemas"));
    let e = WorkflowDiffError::NonFinite {
        context: "default_metric abs_tolerance".to_owned(),
    };
    assert_eq!(
        e.to_string(),
        "default_metric abs_tolerance must be a finite number"
    );
}
