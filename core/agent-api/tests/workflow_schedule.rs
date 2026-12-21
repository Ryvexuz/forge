//! Integration tests for the `forge.workflow-schedule.v1` batch scheduler, matrix expander and
//! artifact verification policy.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use agent_api::workflow_manifest::{StudioKind, WORKFLOW_SCHEMA, WorkflowManifest, WorkflowStep};
use agent_api::workflow_schedule::{
    ArtifactFailure, ArtifactPolicy, ArtifactRequirement, MAX_ARTIFACT_BYTES, MAX_MATRIX_CASES,
    MAX_PLAN_BYTES, MAX_PLANNED_STEPS, SCHEDULE_PLAN_SCHEMA, SchedulePlan,
    WORKFLOW_SCHEDULE_SCHEMA, WorkflowSchedule, WorkflowScheduleError, verify_step_artifacts,
};

// ---------------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------------

fn step(
    id: &str,
    studio: StudioKind,
    args: &[&str],
    deps: &[&str],
    produces: &[&str],
) -> WorkflowStep {
    WorkflowStep {
        id: id.to_owned(),
        studio,
        verb: "run".to_owned(),
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        depends_on: deps.iter().map(|s| (*s).to_owned()).collect(),
        produces: produces.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn manifest(steps: Vec<WorkflowStep>) -> WorkflowManifest {
    WorkflowManifest {
        schema: WORKFLOW_SCHEMA.to_owned(),
        name: "matrix pipeline".to_owned(),
        description: None,
        steps,
    }
}

/// model, tex (independent) -> render -> pack.
fn pipeline_steps() -> Vec<WorkflowStep> {
    vec![
        step(
            "model",
            StudioKind::Dcc,
            &["--lod=${quality}"],
            &[],
            &["asset://mesh/${res}-${quality}.glb"],
        ),
        step(
            "tex",
            StudioKind::ImageTexture,
            &["--size=${res}"],
            &[],
            &["asset://tex/${res}-${quality}.png"],
        ),
        step(
            "render",
            StudioKind::Media,
            &["--res=${res}", "--quality=${quality}"],
            &["model", "tex"],
            &["asset://render/${res}/${quality}.exr"],
        ),
        step(
            "pack",
            StudioKind::DevSelfHost,
            &["bundle"],
            &["render"],
            &["asset://pack/${res}-${quality}.zip"],
        ),
    ]
}

fn axes(pairs: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
    pairs
        .iter()
        .map(|(k, vs)| {
            (
                (*k).to_owned(),
                vs.iter().map(|v| (*v).to_owned()).collect(),
            )
        })
        .collect()
}

fn render_policy() -> BTreeMap<String, ArtifactPolicy> {
    let mut m = BTreeMap::new();
    m.insert(
        "render".to_owned(),
        ArtifactPolicy::new(vec![ArtifactRequirement::new(
            "renders/${res}/${quality}.exr",
            1,
            1024,
        )]),
    );
    m
}

fn schedule(width: usize, matrix: BTreeMap<String, Vec<String>>) -> WorkflowSchedule {
    WorkflowSchedule::new(
        "render matrix",
        manifest(pipeline_steps()),
        matrix,
        width,
        render_policy(),
    )
    .expect("valid schedule")
}

fn two_by_two() -> BTreeMap<String, Vec<String>> {
    axes(&[("res", &["512", "1024"]), ("quality", &["low", "high"])])
}

fn wave_ids(plan: &SchedulePlan) -> Vec<Vec<String>> {
    plan.waves
        .iter()
        .map(|w| w.steps.iter().map(|s| s.id.clone()).collect())
        .collect()
}

fn assert_wave_invariants(plan: &SchedulePlan) {
    let mut done = BTreeSet::new();
    for (i, wave) in plan.waves.iter().enumerate() {
        assert_eq!(wave.index, i);
        assert!(!wave.steps.is_empty());
        assert!(wave.steps.len() <= plan.max_parallel_per_wave);
        for s in &wave.steps {
            for d in &s.depends_on {
                assert!(
                    done.contains(d),
                    "{} depends on {d} outside earlier waves",
                    s.id
                );
            }
        }
        for s in &wave.steps {
            assert!(done.insert(s.id.clone()), "duplicate {}", s.id);
        }
    }
    assert_eq!(done.len(), plan.step_count());
}

fn scratch_dir() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "agent-api-workflow-schedule-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn write(root: &std::path::Path, rel: &str, bytes: &[u8]) {
    let path = root.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, bytes).expect("write artifact");
}

fn artifact_failure(err: WorkflowScheduleError) -> ArtifactFailure {
    match err {
        WorkflowScheduleError::Artifact { failure, .. } => failure,
        other => panic!("expected artifact failure, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------------------------
// Matrix expansion
// ---------------------------------------------------------------------------------------------

#[test]
fn matrix_expands_cartesian_product_with_last_axis_fastest() {
    let s = schedule(4, two_by_two());
    assert_eq!(s.case_count().unwrap(), 4);
    let cases = s.expand_matrix().unwrap();
    let got: Vec<(String, String, String)> = cases
        .iter()
        .map(|c| {
            (
                c.id.clone(),
                c.params["quality"].clone(),
                c.params["res"].clone(),
            )
        })
        .collect();
    // Axes iterate in key order (quality, res); values keep declared order; res varies fastest.
    assert_eq!(
        got,
        vec![
            ("case-0000".into(), "low".into(), "512".into()),
            ("case-0001".into(), "low".into(), "1024".into()),
            ("case-0002".into(), "high".into(), "512".into()),
            ("case-0003".into(), "high".into(), "1024".into()),
        ]
    );
    for (i, c) in cases.iter().enumerate() {
        assert_eq!(c.index, i);
    }
}

#[test]
fn empty_matrix_yields_single_parameterless_case() {
    let base = manifest(vec![
        step("a", StudioKind::Cad, &["x"], &[], &["asset://a"]),
        step("b", StudioKind::Cad, &["y"], &["a"], &["asset://b"]),
    ]);
    let s = WorkflowSchedule::new("plain", base, BTreeMap::new(), 2, BTreeMap::new()).unwrap();
    let cases = s.expand_matrix().unwrap();
    assert_eq!(cases.len(), 1);
    assert_eq!(cases[0].id, "case-0000");
    assert!(cases[0].params.is_empty());
    let plan = s.plan().unwrap();
    assert_eq!(
        wave_ids(&plan),
        vec![vec!["case-0000.a"], vec!["case-0000.b"]]
    );
}

#[test]
fn matrix_rejects_empty_axis_duplicate_value_and_bad_axis_name() {
    let base = || manifest(pipeline_steps());
    let err = WorkflowSchedule::new(
        "x",
        base(),
        axes(&[("res", &[]), ("quality", &["low"])]),
        2,
        BTreeMap::new(),
    )
    .unwrap_err();
    assert!(
        matches!(err, WorkflowScheduleError::InvalidMatrix(_)),
        "{err:?}"
    );

    let err = WorkflowSchedule::new(
        "x",
        base(),
        axes(&[("res", &["512", "512"]), ("quality", &["low"])]),
        2,
        BTreeMap::new(),
    )
    .unwrap_err();
    assert!(
        matches!(err, WorkflowScheduleError::InvalidMatrix(_)),
        "{err:?}"
    );

    let bad_name = manifest(vec![step("a", StudioKind::Cad, &["${Res}"], &[], &[])]);
    let err = WorkflowSchedule::new("x", bad_name, axes(&[("Res", &["1"])]), 2, BTreeMap::new())
        .unwrap_err();
    assert!(
        matches!(
            err,
            WorkflowScheduleError::InvalidMatrix(_)
                | WorkflowScheduleError::UnresolvedPlaceholder { .. }
        ),
        "{err:?}"
    );
}

#[test]
fn unreferenced_axis_is_rejected() {
    let mut m = two_by_two();
    m.insert("unused".into(), vec!["a".into()]);
    let err =
        WorkflowSchedule::new("x", manifest(pipeline_steps()), m, 2, render_policy()).unwrap_err();
    match err {
        WorkflowScheduleError::InvalidMatrix(msg) => assert!(msg.contains("unused"), "{msg}"),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn axis_referenced_only_by_artifact_policy_counts_as_used() {
    let base = manifest(vec![step("a", StudioKind::Cad, &["x"], &[], &[])]);
    let mut pol = BTreeMap::new();
    pol.insert(
        "a".to_owned(),
        ArtifactPolicy::new(vec![ArtifactRequirement::new("out/${seed}.bin", 0, 10)]),
    );
    let s = WorkflowSchedule::new("x", base, axes(&[("seed", &["1", "2"])]), 2, pol).unwrap();
    let plan = s.plan().unwrap();
    assert_eq!(
        plan.step("case-0001.a").unwrap().artifacts.artifacts[0].path,
        "out/2.bin"
    );
}

// ---------------------------------------------------------------------------------------------
// Combinatorial DoS caps
// ---------------------------------------------------------------------------------------------

#[test]
fn combinatorial_matrix_is_refused_before_expansion() {
    let values: Vec<String> = (0..64).map(|i| format!("v{i}")).collect();
    let mut matrix = BTreeMap::new();
    let mut args = Vec::new();
    for a in 0..8 {
        let name = format!("axis{a}");
        args.push(format!("${{{name}}}"));
        matrix.insert(name, values.clone());
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let base = manifest(vec![step("a", StudioKind::Cad, &arg_refs, &[], &[])]);
    let err = WorkflowSchedule::new("dos", base, matrix, 4, BTreeMap::new()).unwrap_err();
    assert_eq!(
        err,
        WorkflowScheduleError::MatrixTooLarge {
            cases: 64u64.pow(8),
            limit: MAX_MATRIX_CASES,
        }
    );
}

#[test]
fn too_many_axes_is_refused() {
    let mut matrix = BTreeMap::new();
    let mut args = Vec::new();
    for a in 0..9 {
        let name = format!("axis{a}");
        args.push(format!("${{{name}}}"));
        matrix.insert(name, vec!["1".to_owned()]);
    }
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let base = manifest(vec![step("a", StudioKind::Cad, &arg_refs, &[], &[])]);
    let err = WorkflowSchedule::new("dos", base, matrix, 4, BTreeMap::new()).unwrap_err();
    assert!(
        matches!(err, WorkflowScheduleError::InvalidMatrix(_)),
        "{err:?}"
    );
}

#[test]
fn planned_step_total_is_capped() {
    // 16 x 16 = 256 cases (at the case cap) x 17 steps = 4352 > MAX_PLANNED_STEPS.
    let vals: Vec<String> = (0..16).map(|i| i.to_string()).collect();
    let mut matrix = BTreeMap::new();
    matrix.insert("a".to_owned(), vals.clone());
    matrix.insert("b".to_owned(), vals);
    let steps = (0..17)
        .map(|i| {
            step(
                &format!("s{i:02}"),
                StudioKind::Geo,
                &["${a}", "${b}"],
                &[],
                &[],
            )
        })
        .collect();
    let err =
        WorkflowSchedule::new("big", manifest(steps), matrix, 8, BTreeMap::new()).unwrap_err();
    assert_eq!(
        err,
        WorkflowScheduleError::PlanTooLarge {
            steps: 256 * 17,
            limit: MAX_PLANNED_STEPS,
        }
    );
}

#[test]
fn oversized_matrix_in_json_is_refused() {
    let s = schedule(4, two_by_two());
    let text = s.to_json().unwrap();
    let values: Vec<String> = (0..64).map(|i| format!("\"v{i}\"")).collect();
    let list = format!("[{}]", values.join(","));
    let big = text.replace(
        "\"quality\":[\"low\",\"high\"],\"res\":[\"512\",\"1024\"]",
        &format!("\"quality\":{list},\"res\":{list}"),
    );
    assert_ne!(big, text, "fixture replacement must apply");
    let err = WorkflowSchedule::from_json(&big).unwrap_err();
    assert_eq!(
        err,
        WorkflowScheduleError::MatrixTooLarge {
            cases: 64 * 64,
            limit: MAX_MATRIX_CASES,
        }
    );
}

// ---------------------------------------------------------------------------------------------
// Placeholder and injection safety
// ---------------------------------------------------------------------------------------------

#[test]
fn injection_values_are_rejected() {
    for bad in [
        "a;rm", "x\ny", "..", "a..b", "a/b", "$(id)", "`id`", "-rf", ".hidden", "", "a b", "a|b",
        "a&b", "a\"b", "a\\b", "\u{0}",
    ] {
        let err = WorkflowSchedule::new(
            "x",
            manifest(pipeline_steps()),
            axes(&[("res", &[bad]), ("quality", &["low"])]),
            2,
            render_policy(),
        )
        .unwrap_err();
        assert!(
            matches!(err, WorkflowScheduleError::UnsafeParameter { .. }),
            "value {bad:?} gave {err:?}"
        );
    }
    let long = "a".repeat(65);
    let err = WorkflowSchedule::new(
        "x",
        manifest(pipeline_steps()),
        axes(&[("res", &[long.as_str()]), ("quality", &["low"])]),
        2,
        render_policy(),
    )
    .unwrap_err();
    assert!(matches!(err, WorkflowScheduleError::UnsafeParameter { .. }));
}

#[test]
fn safe_values_are_accepted() {
    let s = schedule(
        4,
        axes(&[
            ("res", &["1920x1080", "v1.2", "a=b,c+d"]),
            ("quality", &["x_y-z"]),
        ]),
    );
    let plan = s.plan().unwrap();
    assert_eq!(plan.cases.len(), 3);
    assert_eq!(
        plan.step("case-0002.render").unwrap().args,
        vec!["--res=a=b,c+d", "--quality=x_y-z"]
    );
}

#[test]
fn unresolved_and_malformed_placeholders_are_rejected() {
    for arg in [
        "${missing}",
        "$res",
        "${res",
        "${RES}",
        "${}",
        "pre$",
        "${res}${",
    ] {
        let base = manifest(vec![step("a", StudioKind::Cad, &["${res}", arg], &[], &[])]);
        let err = WorkflowSchedule::new("x", base, axes(&[("res", &["1"])]), 2, BTreeMap::new())
            .unwrap_err();
        assert!(
            matches!(err, WorkflowScheduleError::UnresolvedPlaceholder { .. }),
            "arg {arg:?} gave {err:?}"
        );
    }
    // In produces URIs too.
    let base = manifest(vec![step(
        "a",
        StudioKind::Cad,
        &["${res}"],
        &[],
        &["asset://${nope}"],
    )]);
    let err =
        WorkflowSchedule::new("x", base, axes(&[("res", &["1"])]), 2, BTreeMap::new()).unwrap_err();
    assert!(matches!(
        err,
        WorkflowScheduleError::UnresolvedPlaceholder { .. }
    ));
    // And in artifact policy paths.
    let base = manifest(vec![step("a", StudioKind::Cad, &["${res}"], &[], &[])]);
    let mut pol = BTreeMap::new();
    pol.insert(
        "a".to_owned(),
        ArtifactPolicy::new(vec![ArtifactRequirement::new("out/${nope}.bin", 0, 1)]),
    );
    let err = WorkflowSchedule::new("x", base, axes(&[("res", &["1"])]), 2, pol).unwrap_err();
    assert!(matches!(
        err,
        WorkflowScheduleError::UnresolvedPlaceholder { .. }
    ));
}

#[test]
fn substitution_resolves_args_produces_and_policy_paths() {
    let plan = schedule(8, two_by_two()).plan().unwrap();
    let r = plan.step("case-0001.render").unwrap();
    assert_eq!(r.case_id, "case-0001");
    assert_eq!(r.step_id, "render");
    assert_eq!(r.studio, StudioKind::Media);
    assert_eq!(r.args, vec!["--res=1024", "--quality=low"]);
    assert_eq!(r.produces, vec!["asset://render/1024/low.exr"]);
    assert_eq!(r.depends_on, vec!["case-0001.model", "case-0001.tex"]);
    assert_eq!(r.artifacts.artifacts[0].path, "renders/1024/low.exr");
    assert!(
        plan.step("case-0001.pack")
            .unwrap()
            .artifacts
            .artifacts
            .is_empty()
    );
    for s in plan.waves.iter().flat_map(|w| &w.steps) {
        for a in s.args.iter().chain(&s.produces) {
            assert!(!a.contains('$'), "{} kept a placeholder: {a}", s.id);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Wave planning
// ---------------------------------------------------------------------------------------------

#[test]
fn waves_respect_dependencies_and_width() {
    let m = axes(&[("res", &["512", "1024"]), ("quality", &["low"])]);
    let plan = schedule(3, m).plan().unwrap();
    assert_eq!(plan.schema, SCHEDULE_PLAN_SCHEMA);
    assert_eq!(
        wave_ids(&plan),
        vec![
            vec!["case-0000.model", "case-0000.tex", "case-0001.model"],
            vec!["case-0000.render", "case-0001.tex"],
            vec!["case-0000.pack", "case-0001.render"],
            vec!["case-0001.pack"],
        ]
    );
    assert_wave_invariants(&plan);
    assert_eq!(plan.wave_of("case-0001.render"), Some(2));
}

#[test]
fn unbounded_width_gives_dag_depth_waves() {
    let plan = schedule(64, two_by_two()).plan().unwrap();
    assert_eq!(plan.waves.len(), 3);
    assert_eq!(plan.waves[0].steps.len(), 8);
    assert_eq!(plan.waves[1].steps.len(), 4);
    assert_eq!(plan.waves[2].steps.len(), 4);
    assert_wave_invariants(&plan);
}

#[test]
fn width_one_serializes_every_step() {
    let plan = schedule(1, two_by_two()).plan().unwrap();
    assert_eq!(plan.step_count(), 16);
    assert_eq!(plan.waves.len(), 16);
    assert_wave_invariants(&plan);
}

#[test]
fn plan_is_independent_of_step_declaration_order() {
    let a = schedule(3, two_by_two()).plan().unwrap();
    let mut steps = pipeline_steps();
    steps.reverse();
    let b = WorkflowSchedule::new(
        "render matrix",
        manifest(steps),
        two_by_two(),
        3,
        render_policy(),
    )
    .unwrap()
    .plan()
    .unwrap();
    assert_eq!(wave_ids(&a), wave_ids(&b));
    assert_eq!(a.cases, b.cases);
    // Same inputs plan identically, byte for byte.
    let again = schedule(3, two_by_two()).plan().unwrap();
    assert_eq!(a.to_json().unwrap(), again.to_json().unwrap());
}

#[test]
fn width_limits_are_enforced() {
    for width in [0, 65] {
        let err = WorkflowSchedule::new(
            "x",
            manifest(pipeline_steps()),
            two_by_two(),
            width,
            render_policy(),
        )
        .unwrap_err();
        assert!(
            matches!(err, WorkflowScheduleError::Invalid { .. }),
            "{err:?}"
        );
    }
}

#[test]
fn cyclic_template_is_rejected() {
    let base = manifest(vec![
        step("a", StudioKind::Cad, &["x"], &["b"], &[]),
        step("b", StudioKind::Cad, &["y"], &["a"], &[]),
    ]);
    let err = WorkflowSchedule::new("x", base, BTreeMap::new(), 2, BTreeMap::new()).unwrap_err();
    assert_eq!(
        err,
        WorkflowScheduleError::Cycle(vec!["a".into(), "b".into()])
    );
}

#[test]
fn produces_colliding_across_cases_is_rejected() {
    let base = manifest(vec![step(
        "a",
        StudioKind::Cad,
        &["${res}"],
        &[],
        &["asset://same"],
    )]);
    let s = WorkflowSchedule::new("x", base, axes(&[("res", &["1", "2"])]), 2, BTreeMap::new())
        .unwrap();
    let err = s.plan().unwrap_err();
    assert_eq!(
        err,
        WorkflowScheduleError::DuplicateProduces {
            uri: "asset://same".into(),
            first: "case-0000.a".into(),
            second: "case-0001.a".into(),
        }
    );
}

#[test]
fn plan_records_schedule_digest() {
    let s = schedule(3, two_by_two());
    let plan = s.plan().unwrap();
    assert_eq!(
        plan.schedule_sha256,
        asset_db::sha256_hex(s.to_json().unwrap().as_bytes())
    );
    assert_eq!(plan.schedule_name, "render matrix");
}

// ---------------------------------------------------------------------------------------------
// Artifact policies
// ---------------------------------------------------------------------------------------------

#[test]
fn malformed_policies_are_rejected() {
    let cases: Vec<ArtifactRequirement> = vec![
        ArtifactRequirement::new("out.bin", 10, 5),
        ArtifactRequirement::new("out.bin", 0, 1).with_sha256("ABC"),
        ArtifactRequirement::new("out.bin", 0, 1).with_sha256("A".repeat(64)),
        ArtifactRequirement::new("/abs/out.bin", 0, 1),
        ArtifactRequirement::new("../out.bin", 0, 1),
        ArtifactRequirement::new("a/./b", 0, 1),
        ArtifactRequirement::new("a//b", 0, 1),
        ArtifactRequirement::new("a\\b", 0, 1),
        ArtifactRequirement::new("C:/x", 0, 1),
        ArtifactRequirement::new("a\nb", 0, 1),
        ArtifactRequirement::new("", 0, 1),
        ArtifactRequirement::new("out.bin", 0, (1u64 << 40) + 1),
    ];
    for req in cases {
        let policy = ArtifactPolicy::new(vec![req.clone()]);
        let err = policy.validate().unwrap_err();
        assert!(
            matches!(err, WorkflowScheduleError::InvalidPolicy { .. }),
            "{req:?} gave {err:?}"
        );
    }
    let dup = ArtifactPolicy::new(vec![
        ArtifactRequirement::new("a", 0, 1),
        ArtifactRequirement::new("a", 0, 1),
    ]);
    assert!(matches!(
        dup.validate().unwrap_err(),
        WorkflowScheduleError::InvalidPolicy { .. }
    ));

    let mut pol = BTreeMap::new();
    pol.insert("ghost".to_owned(), ArtifactPolicy::default());
    let err =
        WorkflowSchedule::new("x", manifest(pipeline_steps()), two_by_two(), 2, pol).unwrap_err();
    assert!(
        matches!(err, WorkflowScheduleError::InvalidPolicy { .. }),
        "{err:?}"
    );
}

#[test]
fn verification_passes_with_bounds_and_digest() {
    let root = scratch_dir();
    write(&root, "renders/1024/low.exr", b"pixels!");
    write(&root, "log.txt", b"ok");
    let digest = asset_db::sha256_hex(b"pixels!");
    let policy = ArtifactPolicy::new(vec![
        ArtifactRequirement::new("renders/1024/low.exr", 7, 7).with_sha256(digest.clone()),
        ArtifactRequirement::new("log.txt", 0, 100),
    ]);
    let report = verify_step_artifacts(&policy, &root).unwrap();
    assert_eq!(report.artifacts.len(), 2);
    assert_eq!(report.artifacts[0].path, "renders/1024/low.exr");
    assert_eq!(report.artifacts[0].bytes, 7);
    assert_eq!(report.artifacts[0].sha256, digest);
    assert_eq!(report.artifacts[1].sha256, asset_db::sha256_hex(b"ok"));
    assert_eq!(report.total_bytes, 9);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn verification_of_planned_step_policy() {
    let plan = schedule(8, two_by_two()).plan().unwrap();
    let policy = &plan.step("case-0003.render").unwrap().artifacts;
    let root = scratch_dir();
    write(&root, "renders/1024/high.exr", b"frame");
    let report = verify_step_artifacts(policy, &root).unwrap();
    assert_eq!(report.artifacts[0].bytes, 5);
    // A different case's artifact is not there.
    let other = &plan.step("case-0000.render").unwrap().artifacts;
    let err = verify_step_artifacts(other, &root).unwrap_err();
    assert_eq!(artifact_failure(err), ArtifactFailure::Missing);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn verification_fails_on_missing_file() {
    let root = scratch_dir();
    let policy = ArtifactPolicy::new(vec![ArtifactRequirement::new("nope/out.bin", 0, 10)]);
    let err = verify_step_artifacts(&policy, &root).unwrap_err();
    match &err {
        WorkflowScheduleError::Artifact { path, failure } => {
            assert_eq!(path, "nope/out.bin");
            assert_eq!(*failure, ArtifactFailure::Missing);
        }
        other => panic!("unexpected {other:?}"),
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn verification_fails_on_size_out_of_bounds() {
    let root = scratch_dir();
    write(&root, "out.bin", b"12345");
    let small = ArtifactPolicy::new(vec![ArtifactRequirement::new("out.bin", 6, 10)]);
    assert_eq!(
        artifact_failure(verify_step_artifacts(&small, &root).unwrap_err()),
        ArtifactFailure::SizeOutOfBounds {
            bytes: 5,
            min: 6,
            max: 10
        }
    );
    let big = ArtifactPolicy::new(vec![ArtifactRequirement::new("out.bin", 0, 4)]);
    assert_eq!(
        artifact_failure(verify_step_artifacts(&big, &root).unwrap_err()),
        ArtifactFailure::SizeOutOfBounds {
            bytes: 5,
            min: 0,
            max: 4
        }
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn verification_fails_on_digest_mismatch() {
    let root = scratch_dir();
    write(&root, "out.bin", b"actual");
    let expected = asset_db::sha256_hex(b"expected");
    let policy = ArtifactPolicy::new(vec![
        ArtifactRequirement::new("out.bin", 0, 100).with_sha256(expected.clone()),
    ]);
    assert_eq!(
        artifact_failure(verify_step_artifacts(&policy, &root).unwrap_err()),
        ArtifactFailure::DigestMismatch {
            expected,
            found: asset_db::sha256_hex(b"actual"),
        }
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn verification_rejects_traversal_and_absolute_paths_before_io() {
    let root = scratch_dir();
    let outside = root.parent().unwrap().join("secret.bin");
    for path in ["../secret.bin", "a/../../secret.bin", "/etc/passwd", "C:/x"] {
        let policy = ArtifactPolicy::new(vec![ArtifactRequirement::new(path, 0, 10)]);
        let err = verify_step_artifacts(&policy, &root).unwrap_err();
        assert!(
            matches!(err, WorkflowScheduleError::InvalidPolicy { .. }),
            "{path} gave {err:?}"
        );
    }
    assert!(!outside.exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn verification_rejects_unresolved_placeholder_policy() {
    let root = scratch_dir();
    let policy = ArtifactPolicy::new(vec![ArtifactRequirement::new("out/${res}.bin", 0, 10)]);
    let err = verify_step_artifacts(&policy, &root).unwrap_err();
    assert!(
        matches!(err, WorkflowScheduleError::UnresolvedPlaceholder { .. }),
        "{err:?}"
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn verification_rejects_directory_and_non_directory_root() {
    let root = scratch_dir();
    fs::create_dir_all(root.join("dir.bin")).unwrap();
    write(&root, "file", b"x");
    let policy = ArtifactPolicy::new(vec![ArtifactRequirement::new("dir.bin", 0, 10)]);
    assert_eq!(
        artifact_failure(verify_step_artifacts(&policy, &root).unwrap_err()),
        ArtifactFailure::NotRegularFile
    );
    // A file used as an intermediate directory.
    let policy = ArtifactPolicy::new(vec![ArtifactRequirement::new("file/inner", 0, 10)]);
    let failure = artifact_failure(verify_step_artifacts(&policy, &root).unwrap_err());
    assert!(
        matches!(
            failure,
            ArtifactFailure::NotRegularFile | ArtifactFailure::Missing | ArtifactFailure::Io(_)
        ),
        "{failure:?}"
    );
    // Root that is a file.
    let policy = ArtifactPolicy::new(vec![ArtifactRequirement::new("x", 0, 10)]);
    assert_eq!(
        artifact_failure(verify_step_artifacts(&policy, &root.join("file")).unwrap_err()),
        ArtifactFailure::NotRegularFile
    );
    // Missing root.
    assert_eq!(
        artifact_failure(verify_step_artifacts(&policy, &root.join("missing")).unwrap_err()),
        ArtifactFailure::Missing
    );
    let _ = fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn verification_rejects_symlinked_file_dir_and_root() {
    use std::os::unix::fs::symlink;

    let root = scratch_dir();
    let outside = scratch_dir();
    write(&outside, "secret.bin", b"secret");
    write(&outside, "sub/inner.bin", b"inner");

    symlink(outside.join("secret.bin"), root.join("link.bin")).unwrap();
    let policy = ArtifactPolicy::new(vec![ArtifactRequirement::new("link.bin", 0, 100)]);
    assert_eq!(
        artifact_failure(verify_step_artifacts(&policy, &root).unwrap_err()),
        ArtifactFailure::Symlink
    );

    symlink(outside.join("sub"), root.join("linkdir")).unwrap();
    let policy = ArtifactPolicy::new(vec![ArtifactRequirement::new("linkdir/inner.bin", 0, 100)]);
    assert_eq!(
        artifact_failure(verify_step_artifacts(&policy, &root).unwrap_err()),
        ArtifactFailure::Symlink
    );

    // In-root symlink is refused too.
    write(&root, "real.bin", b"r");
    symlink(root.join("real.bin"), root.join("alias.bin")).unwrap();
    let policy = ArtifactPolicy::new(vec![ArtifactRequirement::new("alias.bin", 0, 100)]);
    assert_eq!(
        artifact_failure(verify_step_artifacts(&policy, &root).unwrap_err()),
        ArtifactFailure::Symlink
    );

    let link_root = outside.join("root-link");
    symlink(&root, &link_root).unwrap();
    let policy = ArtifactPolicy::new(vec![ArtifactRequirement::new("real.bin", 0, 100)]);
    assert_eq!(
        artifact_failure(verify_step_artifacts(&policy, &link_root).unwrap_err()),
        ArtifactFailure::Symlink
    );
    // The real root still verifies.
    assert!(verify_step_artifacts(&policy, &root).is_ok());

    let _ = fs::remove_dir_all(root);
    let _ = fs::remove_dir_all(outside);
}

#[test]
fn empty_policy_verifies_trivially() {
    let root = scratch_dir();
    let report = verify_step_artifacts(&ArtifactPolicy::default(), &root).unwrap();
    assert!(report.artifacts.is_empty());
    assert_eq!(report.total_bytes, 0);
    let _ = fs::remove_dir_all(root);
}

// ---------------------------------------------------------------------------------------------
// JSON round-trip
// ---------------------------------------------------------------------------------------------

#[test]
fn schedule_json_round_trips_canonically() {
    let mut pol = render_policy();
    pol.insert(
        "pack".to_owned(),
        ArtifactPolicy::new(vec![
            ArtifactRequirement::new("pack/${res}.zip", 1, 2048).with_sha256("0".repeat(64)),
        ]),
    );
    let s = WorkflowSchedule::new(
        "render matrix",
        manifest(pipeline_steps()),
        two_by_two(),
        3,
        pol,
    )
    .unwrap();
    let text = s.to_json().unwrap();
    assert!(text.contains(WORKFLOW_SCHEDULE_SCHEMA));
    let back = WorkflowSchedule::from_json(&text).unwrap();
    assert_eq!(back, s);
    assert_eq!(back.to_json().unwrap(), text);
    assert_eq!(back.plan().unwrap(), s.plan().unwrap());
}

#[test]
fn schedule_json_is_fail_closed() {
    let text = schedule(3, two_by_two()).to_json().unwrap();

    let unknown = text.replacen('{', "{\"extra\":1,", 1);
    assert!(matches!(
        WorkflowSchedule::from_json(&unknown).unwrap_err(),
        WorkflowScheduleError::Invalid { .. }
    ));

    let wrong = text.replace(WORKFLOW_SCHEDULE_SCHEMA, "forge.workflow-schedule.v2");
    assert!(matches!(
        WorkflowSchedule::from_json(&wrong).unwrap_err(),
        WorkflowScheduleError::WrongSchema { .. }
    ));

    let dup = text.replacen('{', "{\"name\":\"a\",", 1);
    assert!(matches!(
        WorkflowSchedule::from_json(&dup).unwrap_err(),
        WorkflowScheduleError::Parse(_)
    ));

    let missing = text.replace("\"max_parallel_per_wave\":3,", "");
    assert_ne!(missing, text);
    assert!(matches!(
        WorkflowSchedule::from_json(&missing).unwrap_err(),
        WorkflowScheduleError::Invalid { .. }
    ));

    let negative = text.replace(
        "\"max_parallel_per_wave\":3",
        "\"max_parallel_per_wave\":-3",
    );
    assert!(matches!(
        WorkflowSchedule::from_json(&negative).unwrap_err(),
        WorkflowScheduleError::Invalid { .. }
    ));

    let float = text.replace(
        "\"max_parallel_per_wave\":3",
        "\"max_parallel_per_wave\":3.5",
    );
    assert!(matches!(
        WorkflowSchedule::from_json(&float).unwrap_err(),
        WorkflowScheduleError::Invalid { .. }
    ));

    let injected = text.replace("\"512\"", "\"512;rm\"");
    assert!(matches!(
        WorkflowSchedule::from_json(&injected).unwrap_err(),
        WorkflowScheduleError::UnsafeParameter { .. }
    ));

    let bad_base = text.replace("\"verb\":\"run\"", "\"verb\":\"RUN\"");
    assert!(matches!(
        WorkflowSchedule::from_json(&bad_base).unwrap_err(),
        WorkflowScheduleError::Manifest(_)
    ));

    let huge = " ".repeat(512 * 1024 + 1);
    assert!(matches!(
        WorkflowSchedule::from_json(&huge).unwrap_err(),
        WorkflowScheduleError::TooLarge { .. }
    ));

    for junk in ["", "[]", "null", "{", "{\"schema\":1}"] {
        assert!(WorkflowSchedule::from_json(junk).is_err(), "{junk:?}");
    }
}

#[test]
fn plan_json_round_trips_canonically() {
    let plan = schedule(3, two_by_two()).plan().unwrap();
    let text = plan.to_json().unwrap();
    let back = SchedulePlan::from_json(&text).unwrap();
    assert_eq!(back, plan);
    assert_eq!(back.to_json().unwrap(), text);
}

#[test]
fn plan_json_is_fail_closed() {
    let plan = schedule(3, axes(&[("res", &["512"]), ("quality", &["low"])]))
        .plan()
        .unwrap();
    let text = plan.to_json().unwrap();

    // Dependency moved into the same wave as its dependent.
    let mut same_wave = plan.clone();
    let render = same_wave.waves[1].steps.remove(0);
    same_wave.waves[0].steps.push(render);
    assert!(same_wave.validate().is_err());

    // Width exceeded.
    let mut wide = plan.clone();
    wide.max_parallel_per_wave = 1;
    assert!(matches!(
        wide.validate().unwrap_err(),
        WorkflowScheduleError::Invalid { .. }
    ));

    // Unresolved placeholder / injected argument.
    let injected = text.replace("--res=512", "--res=${res}");
    assert_ne!(injected, text);
    assert!(SchedulePlan::from_json(&injected).is_err());
    let spaced = text.replace("--res=512", "--res=512 ; rm");
    assert!(SchedulePlan::from_json(&spaced).is_err());

    // Mismatched planned id.
    let renamed = text.replace("\"id\":\"case-0000.pack\"", "\"id\":\"case-0000.evil\"");
    assert_ne!(renamed, text);
    assert!(SchedulePlan::from_json(&renamed).is_err());

    // Traversal in artifact path.
    let trav = text.replace("renders/512/low.exr", "../512/low.exr");
    assert_ne!(trav, text);
    assert!(matches!(
        SchedulePlan::from_json(&trav).unwrap_err(),
        WorkflowScheduleError::InvalidPolicy { .. }
    ));

    // Bad digest, schema, unknown field.
    let digest = text.replace(&plan.schedule_sha256, "xyz");
    assert!(SchedulePlan::from_json(&digest).is_err());
    let schema = text.replace(SCHEDULE_PLAN_SCHEMA, "forge.other");
    assert!(matches!(
        SchedulePlan::from_json(&schema).unwrap_err(),
        WorkflowScheduleError::WrongSchema { .. }
    ));
    let unknown = text.replacen('{', "{\"zzz\":0,", 1);
    assert!(SchedulePlan::from_json(&unknown).is_err());

    for junk in ["", "[]", "{}", "{\"schema\":null}"] {
        assert!(SchedulePlan::from_json(junk).is_err(), "{junk:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// Expansion bounds and plan coverage (HR-IW7-I)
// ---------------------------------------------------------------------------------------------

/// 64-byte matrix values, distinct per index.
fn long_values(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("v{i:063}")).collect()
}

#[test]
fn per_field_substitution_expansion_is_capped() {
    // 256 placeholders (1024 template bytes) would expand to 16 KiB per arg.
    let arg = "${a}".repeat(256);
    let mut matrix = BTreeMap::new();
    matrix.insert("a".to_owned(), long_values(1));
    let schedule = WorkflowSchedule::new(
        "blowup",
        manifest(vec![step("x", StudioKind::Dcc, &[&arg], &[], &[])]),
        matrix,
        4,
        BTreeMap::new(),
    )
    .expect("template itself is within limits");
    match schedule.plan().unwrap_err() {
        WorkflowScheduleError::Invalid { reason, .. } => {
            assert!(reason.contains("more than 1024 bytes"), "{reason}");
        }
        other => panic!("expected Invalid, got {other:?}"),
    }

    // Exactly at the cap is accepted.
    let arg = "${a}".repeat(16);
    let mut matrix = BTreeMap::new();
    matrix.insert("a".to_owned(), long_values(1));
    let plan = WorkflowSchedule::new(
        "at cap",
        manifest(vec![step("x", StudioKind::Dcc, &[&arg], &[], &[])]),
        matrix,
        4,
        BTreeMap::new(),
    )
    .unwrap()
    .plan()
    .unwrap();
    assert_eq!(plan.waves[0].steps[0].args[0].len(), 1024);
}

#[test]
fn aggregate_expansion_from_small_schedule_is_refused() {
    // Each of 1024 args resolves to 1024 bytes; 16 cases => ~16 MiB of resolved tokens from a
    // schedule document well under 256 KiB.
    let arg = "${a}".repeat(16);
    let args: Vec<&str> = std::iter::repeat_n(arg.as_str(), 1024).collect();
    let mut matrix = BTreeMap::new();
    matrix.insert("a".to_owned(), long_values(16));
    let schedule = WorkflowSchedule::new(
        "aggregate",
        manifest(vec![step("x", StudioKind::Dcc, &args, &[], &[])]),
        matrix,
        4,
        BTreeMap::new(),
    )
    .expect("template itself is within limits");
    let text = schedule.to_json().unwrap();
    assert!(text.len() < 256 * 1024, "{} bytes", text.len());
    let parsed = WorkflowSchedule::from_json(&text).unwrap();
    assert!(matches!(
        parsed.plan().unwrap_err(),
        WorkflowScheduleError::TooLarge { .. }
    ));
}

/// Four steps, each with a full policy of 32 near-maximal artifact paths pinned by digest.
fn heavy_policy_schedule(matrix: BTreeMap<String, Vec<String>>) -> WorkflowSchedule {
    let ids = ["s0", "s1", "s2", "s3"];
    let steps = ids
        .iter()
        .map(|id| step(id, StudioKind::Dcc, &["--a=${a}", "--b=${b}"], &[], &[]))
        .collect();
    let policies = ids
        .iter()
        .map(|id| {
            let artifacts = (0..32)
                .map(|i| {
                    let path = format!("out/{id}/{i:02}/{}", "p".repeat(240));
                    ArtifactRequirement::new(path, 0, 1).with_sha256("0".repeat(64))
                })
                .collect();
            ((*id).to_owned(), ArtifactPolicy::new(artifacts))
        })
        .collect();
    WorkflowSchedule::new("heavy policies", manifest(steps), matrix, 4, policies)
        .expect("template itself is within limits")
}

#[test]
fn plan_budget_charges_resolved_artifacts() {
    // 256 cases x 4 steps x 32 artifacts of ~320 bytes => ~10 MiB of plan JSON from a schedule
    // document under 512 KiB, with every arg and produces entry tiny.
    let values: Vec<String> = (0..16).map(|i| format!("{i:02}")).collect();
    let mut matrix = BTreeMap::new();
    matrix.insert("a".to_owned(), values.clone());
    matrix.insert("b".to_owned(), values);
    let text = heavy_policy_schedule(matrix).to_json().unwrap();
    assert!(text.len() < 512 * 1024, "{} bytes", text.len());
    let parsed = WorkflowSchedule::from_json(&text).unwrap();
    match parsed.plan().unwrap_err() {
        WorkflowScheduleError::TooLarge { bytes, limit } => assert!(bytes > limit),
        other => panic!("expected TooLarge, got {other:?}"),
    }

    // The same policies over a small matrix plan and serialize fine.
    let plan = heavy_policy_schedule(axes(&[("a", &["x", "y"]), ("b", &["z"])]))
        .plan()
        .unwrap();
    let round = SchedulePlan::from_json(&plan.to_json().unwrap()).unwrap();
    assert_eq!(round, plan);
}

/// `axis_values`^2 cases (two axes) over `steps` copies of one step with the given args and
/// policy.
fn wide_schedule(
    axis_values: usize,
    steps: usize,
    args: &[&str],
    policy: impl Fn(&str) -> ArtifactPolicy,
) -> WorkflowSchedule {
    let values: Vec<String> = (0..axis_values).map(|i| format!("{i:02}")).collect();
    let mut matrix = BTreeMap::new();
    matrix.insert("a".to_owned(), values.clone());
    matrix.insert("b".to_owned(), values);
    let ids: Vec<String> = (0..steps).map(|i| format!("s{i:02}")).collect();
    let mut all_args = vec!["--a=${a}", "--b=${b}"];
    all_args.extend_from_slice(args);
    let step_list = ids
        .iter()
        .map(|id| step(id, StudioKind::Dcc, &all_args, &[], &[]))
        .collect();
    let policies = ids.iter().map(|id| (id.clone(), policy(id))).collect();
    WorkflowSchedule::new("wide", manifest(step_list), matrix, 64, policies)
        .expect("template itself is within limits")
}

fn assert_plan_too_large(schedule: &WorkflowSchedule, max_schedule_bytes: usize) {
    let text = schedule.to_json().unwrap();
    assert!(text.len() < max_schedule_bytes, "{} bytes", text.len());
    let parsed = WorkflowSchedule::from_json(&text).unwrap();
    match parsed.plan().unwrap_err() {
        WorkflowScheduleError::TooLarge { bytes, limit } => {
            assert_eq!(limit, MAX_PLAN_BYTES);
            assert!(bytes > limit);
        }
        other => panic!("expected TooLarge, got {other:?}"),
    }
}

#[test]
fn plan_budget_charges_artifact_bound_digits() {
    // 256 cases x 16 steps x 32 artifacts whose bounds are 13-digit `1 << 40` values: ~11 MiB of
    // plan JSON from a ~44 KiB schedule. Charging one digit per bound under-counted it as ~8 MiB.
    let policy = |bound: u64| {
        move |id: &str| {
            ArtifactPolicy::new(
                (0..32)
                    .map(|i| ArtifactRequirement::new(format!("{id}/{i:02}"), bound, bound))
                    .collect(),
            )
        }
    };
    assert_plan_too_large(
        &wide_schedule(16, 16, &[], policy(MAX_ARTIFACT_BYTES)),
        64 * 1024,
    );

    // The same shape over 4 cases still plans and serializes within the limit.
    let plan = wide_schedule(2, 16, &[], policy(MAX_ARTIFACT_BYTES))
        .plan()
        .unwrap();
    assert!(plan.to_json().unwrap().len() <= MAX_PLAN_BYTES);
}

#[test]
fn plan_budget_charges_json_escaped_args() {
    // Each step carries 1200 `"`/`\` bytes of args that serialize as 2400 escaped bytes:
    // 4096 steps => ~10 MiB of plan JSON, but under 8 MiB when charged by raw UTF-8 length.
    let quotes = "\"".repeat(600);
    let slashes = "\\".repeat(600);
    let schedule = wide_schedule(16, 16, &[&quotes, &slashes], |_| ArtifactPolicy::default());
    assert_plan_too_large(&schedule, 64 * 1024);
}

#[test]
fn template_arg_count_and_verb_length_are_capped() {
    let args: Vec<&str> = std::iter::repeat_n("${a}", 1025).collect();
    let err = WorkflowSchedule::new(
        "many args",
        manifest(vec![step("x", StudioKind::Dcc, &args, &[], &[])]),
        axes(&[("a", &["1"])]),
        4,
        BTreeMap::new(),
    )
    .unwrap_err();
    assert!(
        matches!(err, WorkflowScheduleError::Invalid { .. }),
        "{err:?}"
    );

    let uris: Vec<String> = (0..1025).map(|i| format!("asset://o/{i}-${{a}}")).collect();
    let uris: Vec<&str> = uris.iter().map(String::as_str).collect();
    let err = WorkflowSchedule::new(
        "many produces",
        manifest(vec![step("x", StudioKind::Dcc, &[], &[], &uris)]),
        axes(&[("a", &["1"])]),
        4,
        BTreeMap::new(),
    )
    .unwrap_err();
    assert!(
        matches!(err, WorkflowScheduleError::Invalid { .. }),
        "{err:?}"
    );

    let mut long_verb = step("x", StudioKind::Dcc, &["${a}"], &[], &[]);
    long_verb.verb = "v".repeat(1025);
    let err = WorkflowSchedule::new(
        "long verb",
        manifest(vec![long_verb]),
        axes(&[("a", &["1"])]),
        4,
        BTreeMap::new(),
    )
    .unwrap_err();
    assert!(
        matches!(err, WorkflowScheduleError::Invalid { .. }),
        "{err:?}"
    );
}

#[test]
fn plan_rejects_empty_waves_and_unscheduled_cases() {
    // Width 1, one step, two cases => one wave per case.
    let plan = WorkflowSchedule::new(
        "coverage",
        manifest(vec![step(
            "x",
            StudioKind::Dcc,
            &["${a}"],
            &[],
            &["asset://x/${a}"],
        )]),
        axes(&[("a", &["1", "2"])]),
        1,
        BTreeMap::new(),
    )
    .unwrap()
    .plan()
    .unwrap();
    assert_eq!(plan.waves.len(), 2);
    plan.validate().unwrap();

    let mut empty = plan.clone();
    empty.waves.clear();
    assert!(matches!(
        empty.validate().unwrap_err(),
        WorkflowScheduleError::Invalid { .. }
    ));
    assert!(empty.to_json().is_err());

    let mut missing = plan.clone();
    missing.waves.pop();
    match missing.validate().unwrap_err() {
        WorkflowScheduleError::Invalid { reason, .. } => {
            assert!(reason.contains("case-0001"), "{reason}");
        }
        other => panic!("expected Invalid, got {other:?}"),
    }

    // The same refusals hold for parsed plans.
    let mut text = plan.to_json().unwrap();
    let waves_at = text.find("\"waves\":[").unwrap() + "\"waves\":[".len();
    let close = text.rfind(']').unwrap();
    text.replace_range(waves_at..close, "");
    assert!(SchedulePlan::from_json(&text).is_err());
}
