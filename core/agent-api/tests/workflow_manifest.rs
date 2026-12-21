//! Tests for the `forge.workflow.v1` cross-studio workflow manifest and DAG compiler.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use agent_api::workflow_manifest::{
    MAX_WORKFLOW_BYTES, MAX_WORKFLOW_STEPS, StudioKind, WORKFLOW_SCHEMA, WorkflowError,
    WorkflowManifest, WorkflowStep,
};

/// One step as JSON: `(id, studio, verb, args, depends_on, produces)`.
type StepSpec<'a> = (
    &'a str,
    &'a str,
    &'a str,
    &'a [&'a str],
    &'a [&'a str],
    &'a [&'a str],
);

/// Encodes `s` as a JSON string literal. Rust's `{:?}` is not JSON (it writes NUL as `\0`),
/// so control characters are written as `\uXXXX` escapes.
fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_str_array(items: &[&str]) -> String {
    let quoted: Vec<String> = items.iter().map(|s| json_str(s)).collect();
    format!("[{}]", quoted.join(","))
}

fn step_json(spec: &StepSpec<'_>) -> String {
    let (id, studio, verb, args, deps, produces) = spec;
    format!(
        r#"{{"id":{},"studio":{},"verb":{},"args":{},"depends_on":{},"produces":{}}}"#,
        json_str(id),
        json_str(studio),
        json_str(verb),
        json_str_array(args),
        json_str_array(deps),
        json_str_array(produces)
    )
}

fn manifest_json(steps: &[StepSpec<'_>]) -> String {
    let steps: Vec<String> = steps.iter().map(step_json).collect();
    format!(
        r#"{{"schema":"forge.workflow.v1","name":"bracket pipeline","description":"CAD to game","steps":[{}]}}"#,
        steps.join(",")
    )
}

/// CAD -> Sim -> Lookdev -> Media -> Game, plus an independent audio branch into Media.
fn pipeline_steps() -> Vec<StepSpec<'static>> {
    vec![
        (
            "cad_part",
            "cad",
            "cad_box",
            &["bracket", "2.0", "1.0", "0.5"],
            &[],
            &["forge://cad/bracket.step"],
        ),
        (
            "sim_stress",
            "sim_analysis",
            "sim_static",
            &["forge://cad/bracket.step", "load=1200N"],
            &["cad_part"],
            &["forge://sim/bracket_stress.vtu"],
        ),
        (
            "lookdev",
            "dcc",
            "dcc_lookdev",
            &["forge://cad/bracket.step", "material=Al-6061-T6"],
            &["cad_part", "sim_stress"],
            &["forge://dcc/bracket_lookdev.usd"],
        ),
        (
            "score",
            "audio",
            "mix_bounce",
            &["theme"],
            &[],
            &["forge://audio/theme.wav"],
        ),
        (
            "turntable",
            "media",
            "media_render",
            &["forge://dcc/bracket_lookdev.usd", "4k"],
            &["lookdev", "score"],
            &["forge://media/turntable.mp4"],
        ),
        (
            "game_package",
            "dev_self_host",
            "package_game",
            &["out/bracket_game"],
            &["turntable", "lookdev"],
            &["forge://game/bracket_game.pkg"],
        ),
    ]
}

const EXPECTED_ORDER: &[&str] = &[
    "cad_part",
    "score",
    "sim_stress",
    "lookdev",
    "turntable",
    "game_package",
];

fn order_ids(m: &WorkflowManifest) -> Vec<String> {
    m.execution_order()
        .expect("valid DAG orders")
        .into_iter()
        .map(|s| s.id.clone())
        .collect()
}

fn parse(steps: &[StepSpec<'_>]) -> Result<WorkflowManifest, WorkflowError> {
    WorkflowManifest::from_json_str(&manifest_json(steps))
}

fn scratch_dir() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "agent-api-workflow-manifest-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

#[test]
fn studio_kind_names_roundtrip_for_all_nine_studios() {
    assert_eq!(StudioKind::ALL.len(), 9);
    for studio in StudioKind::ALL {
        assert_eq!(StudioKind::from_name(studio.as_str()), Some(studio));
        assert_eq!(studio.to_string(), studio.as_str());
    }
    assert_eq!(StudioKind::from_name("CAD"), None);
    assert_eq!(StudioKind::from_name("game"), None);
}

#[test]
fn valid_multi_studio_dag_parses_and_roundtrips() {
    let m = parse(&pipeline_steps()).expect("valid manifest");
    assert_eq!(m.schema, WORKFLOW_SCHEMA);
    assert_eq!(m.name, "bracket pipeline");
    assert_eq!(m.description.as_deref(), Some("CAD to game"));
    assert_eq!(m.steps.len(), 6);
    assert_eq!(m.steps[1].studio, StudioKind::SimAnalysis);
    assert_eq!(m.steps[1].depends_on, vec!["cad_part".to_owned()]);

    let json = m.to_json();
    let again = WorkflowManifest::from_json_str(&json).expect("canonical JSON reparses");
    assert_eq!(again, m);
    assert_eq!(again.to_json(), json, "canonical JSON is a fixed point");
    assert!(json.starts_with(r#"{"description":"CAD to game","name":"bracket pipeline","#));
}

#[test]
fn optional_fields_default_and_description_is_omitted_when_absent() {
    let json = r#"{"schema":"forge.workflow.v1","name":"solo","steps":[{"id":"a","studio":"geo","verb":"geo_import"}]}"#;
    let m = WorkflowManifest::from_json_str(json).expect("minimal manifest");
    assert_eq!(m.description, None);
    assert!(m.steps[0].args.is_empty());
    assert!(m.steps[0].depends_on.is_empty());
    assert!(m.steps[0].produces.is_empty());
    let out = m.to_json();
    assert!(!out.contains("description"));
    assert_eq!(
        out,
        r#"{"name":"solo","schema":"forge.workflow.v1","steps":[{"args":[],"depends_on":[],"id":"a","produces":[],"studio":"geo","verb":"geo_import"}]}"#
    );

    let with_null = r#"{"schema":"forge.workflow.v1","name":"solo","description":null,"steps":[{"id":"a","studio":"geo","verb":"geo_import"}]}"#;
    assert_eq!(
        WorkflowManifest::from_json_str(with_null).expect("null description"),
        m
    );
}

#[test]
fn execution_order_is_deterministic_regardless_of_input_order() {
    let steps = pipeline_steps();
    let forward = parse(&steps).expect("forward");
    assert_eq!(order_ids(&forward), EXPECTED_ORDER);

    let mut reversed = steps.clone();
    reversed.reverse();
    let reversed = parse(&reversed).expect("reversed");
    assert_eq!(order_ids(&reversed), EXPECTED_ORDER);

    let mut rotated = steps.clone();
    rotated.rotate_left(3);
    let rotated = parse(&rotated).expect("rotated");
    assert_eq!(order_ids(&rotated), EXPECTED_ORDER);

    let script = forward.compile_script().expect("compile");
    assert_eq!(reversed.compile_script().expect("compile"), script);
    assert_eq!(rotated.compile_script().expect("compile"), script);
}

#[test]
fn ties_break_lexicographically_by_step_id() {
    let steps: Vec<StepSpec<'_>> = vec![
        ("zeta", "eda", "eda_drc", &[], &[], &[]),
        ("alpha", "geo", "geo_import", &[], &[], &[]),
        (
            "mid",
            "image_texture",
            "tex_bake",
            &[],
            &["zeta", "alpha"],
            &[],
        ),
        ("beta", "media", "media_render", &[], &[], &[]),
    ];
    let m = parse(&steps).expect("valid");
    assert_eq!(order_ids(&m), ["alpha", "beta", "zeta", "mid"]);
}

#[test]
fn compile_script_emits_clean_deterministic_lines() {
    let m = parse(&pipeline_steps()).expect("valid");
    let script = m.compile_script().expect("compile");
    let expected = "\
# forge.workflow.v1 workflow 'bracket pipeline' (6 steps) for broadsword-studio --script
# step 1/6 id=cad_part studio=cad
cad_box bracket 2.0 1.0 0.5
# step 2/6 id=score studio=audio
mix_bounce theme
# step 3/6 id=sim_stress studio=sim_analysis after=cad_part
sim_static forge://cad/bracket.step load=1200N
# step 4/6 id=lookdev studio=dcc after=cad_part,sim_stress
dcc_lookdev forge://cad/bracket.step material=Al-6061-T6
# step 5/6 id=turntable studio=media after=lookdev,score
media_render forge://dcc/bracket_lookdev.usd 4k
# step 6/6 id=game_package studio=dev_self_host after=lookdev,turntable
package_game out/bracket_game
";
    assert_eq!(script, expected);

    let commands: Vec<&str> = script
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .collect();
    assert_eq!(commands.len(), 6);
    for line in commands {
        assert!(!line.contains('\0') && !line.contains('\r'));
        assert_eq!(line, line.trim());
    }
}

#[test]
fn compile_script_revalidates_code_built_manifests() {
    let mut m = parse(&pipeline_steps()).expect("valid");
    m.steps[0].args.push("evil\nquit".to_owned());
    assert!(matches!(
        m.compile_script(),
        Err(WorkflowError::UnsafeArg { ref step, index: 4, .. }) if step == "cad_part"
    ));

    let mut m = parse(&pipeline_steps()).expect("valid");
    m.steps[2].verb = "dcc_lookdev\nquit".to_owned();
    assert!(matches!(
        m.compile_script(),
        Err(WorkflowError::UnsafeVerb { .. })
    ));

    let mut m = parse(&pipeline_steps()).expect("valid");
    m.steps.push(WorkflowStep {
        id: "loop".to_owned(),
        studio: StudioKind::Geo,
        verb: "geo_import".to_owned(),
        args: Vec::new(),
        depends_on: vec!["loop".to_owned()],
        produces: Vec::new(),
    });
    assert_eq!(
        m.execution_order().err(),
        Some(WorkflowError::SelfDependency("loop".to_owned()))
    );
    assert_eq!(
        m.compile_script().err(),
        Some(WorkflowError::SelfDependency("loop".to_owned()))
    );
}

#[test]
fn rejects_two_node_cycle() {
    let steps: Vec<StepSpec<'_>> = vec![
        ("a", "cad", "cad_box", &[], &["b"], &[]),
        ("b", "dcc", "dcc_lookdev", &[], &["a"], &[]),
    ];
    assert_eq!(
        parse(&steps).err(),
        Some(WorkflowError::Cycle(vec!["a".to_owned(), "b".to_owned()]))
    );
}

#[test]
fn rejects_three_node_cycle_and_reports_only_stuck_steps() {
    let steps: Vec<StepSpec<'_>> = vec![
        ("root", "geo", "geo_import", &[], &[], &[]),
        ("x", "cad", "cad_box", &[], &["root", "z"], &[]),
        ("y", "sim_analysis", "sim_static", &[], &["x"], &[]),
        ("z", "media", "media_render", &[], &["y"], &[]),
    ];
    let err = parse(&steps).expect_err("cycle refused");
    assert_eq!(
        err,
        WorkflowError::Cycle(vec!["x".to_owned(), "y".to_owned(), "z".to_owned()])
    );
    assert!(err.to_string().contains("x, y, z"));
}

#[test]
fn rejects_self_dependency() {
    let steps: Vec<StepSpec<'_>> = vec![("a", "cad", "cad_box", &[], &["a"], &[])];
    assert_eq!(
        parse(&steps).err(),
        Some(WorkflowError::SelfDependency("a".to_owned()))
    );
}

#[test]
fn rejects_missing_dependency() {
    let steps: Vec<StepSpec<'_>> = vec![("a", "cad", "cad_box", &[], &["ghost"], &[])];
    assert_eq!(
        parse(&steps).err(),
        Some(WorkflowError::MissingDependency {
            step: "a".to_owned(),
            dependency: "ghost".to_owned()
        })
    );
}

#[test]
fn rejects_duplicate_dependency_entries() {
    let steps: Vec<StepSpec<'_>> = vec![
        ("a", "cad", "cad_box", &[], &[], &[]),
        ("b", "dcc", "dcc_lookdev", &[], &["a", "a"], &[]),
    ];
    assert!(matches!(
        parse(&steps),
        Err(WorkflowError::DuplicateDependency { .. })
    ));
}

#[test]
fn rejects_duplicate_step_ids() {
    let steps: Vec<StepSpec<'_>> = vec![
        ("a", "cad", "cad_box", &[], &[], &[]),
        ("a", "dcc", "dcc_lookdev", &[], &[], &[]),
    ];
    assert_eq!(
        parse(&steps).err(),
        Some(WorkflowError::DuplicateStepId("a".to_owned()))
    );
}

#[test]
fn rejects_invalid_step_ids() {
    for bad in ["", "has space", "new\nline", "a/b", "ünï"] {
        let steps: Vec<StepSpec<'_>> = vec![(bad, "cad", "cad_box", &[], &[], &[])];
        assert_eq!(
            parse(&steps).err(),
            Some(WorkflowError::InvalidStepId(bad.to_owned())),
            "id {bad:?}"
        );
    }
}

#[test]
fn rejects_duplicate_produces_uris() {
    let steps: Vec<StepSpec<'_>> = vec![
        ("a", "cad", "cad_box", &[], &[], &["forge://x"]),
        ("b", "dcc", "dcc_lookdev", &[], &["a"], &["forge://x"]),
    ];
    assert_eq!(
        parse(&steps).err(),
        Some(WorkflowError::DuplicateProduces {
            uri: "forge://x".to_owned(),
            first: "a".to_owned(),
            second: "b".to_owned()
        })
    );

    let within: Vec<StepSpec<'_>> =
        vec![("a", "cad", "cad_box", &[], &[], &["forge://y", "forge://y"])];
    assert!(matches!(
        parse(&within),
        Err(WorkflowError::DuplicateProduces { .. })
    ));

    let unsafe_uri: Vec<StepSpec<'_>> = vec![("a", "cad", "cad_box", &[], &[], &["forge://a\nb"])];
    assert!(matches!(
        parse(&unsafe_uri),
        Err(WorkflowError::InvalidProduces { .. })
    ));
}

#[test]
fn rejects_unknown_json_keys() {
    let top = r#"{"schema":"forge.workflow.v1","name":"n","steps":[{"id":"a","studio":"cad","verb":"cad_box"}],"extra":1}"#;
    assert_eq!(
        WorkflowManifest::from_json_str(top).err(),
        Some(WorkflowError::UnknownField {
            context: "workflow manifest".to_owned(),
            field: "extra".to_owned()
        })
    );

    let step = r#"{"schema":"forge.workflow.v1","name":"n","steps":[{"id":"a","studio":"cad","verb":"cad_box","shell":"rm -rf /"}]}"#;
    assert_eq!(
        WorkflowManifest::from_json_str(step).err(),
        Some(WorkflowError::UnknownField {
            context: "steps[0]".to_owned(),
            field: "shell".to_owned()
        })
    );
}

#[test]
fn rejects_duplicate_json_keys_and_malformed_json() {
    let dup =
        r#"{"schema":"forge.workflow.v1","schema":"forge.workflow.v1","name":"n","steps":[]}"#;
    assert!(matches!(
        WorkflowManifest::from_json_str(dup),
        Err(WorkflowError::Parse(_))
    ));
    assert!(matches!(
        WorkflowManifest::from_json_str("{"),
        Err(WorkflowError::Parse(_))
    ));
    assert!(matches!(
        WorkflowManifest::from_json_str("[]"),
        Err(WorkflowError::InvalidType { .. })
    ));
}

#[test]
fn rejects_wrong_or_missing_schema_and_bad_types() {
    let wrong = r#"{"schema":"forge.workflow.v2","name":"n","steps":[{"id":"a","studio":"cad","verb":"cad_box"}]}"#;
    assert_eq!(
        WorkflowManifest::from_json_str(wrong).err(),
        Some(WorkflowError::WrongSchema("forge.workflow.v2".to_owned()))
    );
    let missing = r#"{"name":"n","steps":[]}"#;
    assert!(matches!(
        WorkflowManifest::from_json_str(missing),
        Err(WorkflowError::MissingField { ref field, .. }) if field == "schema"
    ));
    let numeric = r#"{"schema":1,"name":"n","steps":[]}"#;
    assert!(matches!(
        WorkflowManifest::from_json_str(numeric),
        Err(WorkflowError::InvalidType { .. })
    ));
    let bad_args = r#"{"schema":"forge.workflow.v1","name":"n","steps":[{"id":"a","studio":"cad","verb":"cad_box","args":[1]}]}"#;
    assert!(matches!(
        WorkflowManifest::from_json_str(bad_args),
        Err(WorkflowError::InvalidType { .. })
    ));
    let studio = r#"{"schema":"forge.workflow.v1","name":"n","steps":[{"id":"a","studio":"game","verb":"cad_box"}]}"#;
    assert_eq!(
        WorkflowManifest::from_json_str(studio).err(),
        Some(WorkflowError::UnknownStudio {
            step: "a".to_owned(),
            studio: "game".to_owned()
        })
    );
    let empty = r#"{"schema":"forge.workflow.v1","name":"n","steps":[]}"#;
    assert_eq!(
        WorkflowManifest::from_json_str(empty).err(),
        Some(WorkflowError::EmptyWorkflow)
    );
    let bad_name = r#"{"schema":"forge.workflow.v1","name":"a\nb","steps":[{"id":"a","studio":"cad","verb":"cad_box"}]}"#;
    assert!(matches!(
        WorkflowManifest::from_json_str(bad_name),
        Err(WorkflowError::InvalidMetadata { field: "name", .. })
    ));
}

#[test]
fn rejects_newline_and_nul_injection_in_verb() {
    for verb in [
        "cad_box\nquit",
        "cad_box\0",
        "",
        "Cad_Box",
        "cad box",
        "#cad",
        "1cad",
    ] {
        let steps: Vec<StepSpec<'_>> = vec![("a", "cad", verb, &[], &[], &[])];
        assert_eq!(
            parse(&steps).err(),
            Some(WorkflowError::UnsafeVerb {
                step: "a".to_owned(),
                verb: verb.to_owned()
            }),
            "verb {verb:?}"
        );
    }
}

#[test]
fn rejects_newline_and_nul_injection_in_args() {
    for arg in [
        "ok\nquit",
        "ok\r",
        "nul\0",
        "tab\there",
        "two words",
        "",
        "#comment",
    ] {
        let args = ["fine", arg];
        let steps: Vec<StepSpec<'_>> = vec![("a", "cad", "cad_box", &args, &[], &[])];
        assert!(
            matches!(
                parse(&steps),
                Err(WorkflowError::UnsafeArg { ref step, index: 1, .. }) if step == "a"
            ),
            "arg {arg:?}"
        );
    }
}

#[test]
fn enforces_step_and_byte_limits() {
    let ids: Vec<String> = (0..=MAX_WORKFLOW_STEPS)
        .map(|i| format!("s{i:03}"))
        .collect();
    let specs: Vec<StepSpec<'_>> = ids
        .iter()
        .map(|id| (id.as_str(), "geo", "geo_import", &[][..], &[][..], &[][..]))
        .collect();
    assert_eq!(
        parse(&specs).err(),
        Some(WorkflowError::TooManySteps {
            count: MAX_WORKFLOW_STEPS + 1,
            limit: MAX_WORKFLOW_STEPS
        })
    );
    assert!(parse(&specs[..MAX_WORKFLOW_STEPS]).is_ok());

    let huge = format!(
        r#"{{"schema":"forge.workflow.v1","name":"{}","steps":[]}}"#,
        "x".repeat(MAX_WORKFLOW_BYTES)
    );
    assert!(matches!(
        WorkflowManifest::from_json_str(&huge),
        Err(WorkflowError::TooLarge { .. })
    ));
}

#[test]
fn from_path_loads_regular_file_and_refuses_directories_and_oversize() {
    let dir = scratch_dir();
    let file = dir.join("pipeline.workflow.json");
    fs::write(&file, manifest_json(&pipeline_steps())).expect("write manifest");
    let m = WorkflowManifest::from_path(&file).expect("load from file");
    assert_eq!(order_ids(&m), EXPECTED_ORDER);

    assert!(matches!(
        WorkflowManifest::from_path(&dir),
        Err(WorkflowError::NotRegularFile(_))
    ));
    assert!(matches!(
        WorkflowManifest::from_path(&dir.join("missing.json")),
        Err(WorkflowError::Io(_))
    ));

    let big = dir.join("big.json");
    fs::write(&big, vec![b' '; MAX_WORKFLOW_BYTES + 1]).expect("write big");
    assert!(matches!(
        WorkflowManifest::from_path(&big),
        Err(WorkflowError::TooLarge { .. })
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn from_path_refuses_symlinks() {
    let dir = scratch_dir();
    let target = dir.join("real.json");
    fs::write(&target, manifest_json(&pipeline_steps())).expect("write manifest");
    let link = dir.join("link.json");
    std::os::unix::fs::symlink(&target, &link).expect("create symlink");

    assert!(WorkflowManifest::from_path(&target).is_ok());
    assert!(matches!(
        WorkflowManifest::from_path(&link),
        Err(WorkflowError::Symlink(_))
    ));

    let _ = fs::remove_dir_all(&dir);
}
