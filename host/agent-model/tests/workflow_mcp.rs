//! Integration tests for IW6-J: Agent-Model Workflow Validation & Plan-Summary Surface.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use agent_api::json::JsonValue;
use agent_api::mcp::json_obj;
use agent_api::workflow_manifest::{MAX_WORKFLOW_BYTES, StudioKind, WorkflowError};
use agent_model::diff::{estimate_tokens, to_text};
use agent_model::mcp::{McpServer, ServerConfig, tools_list};
use agent_model::workflow_mcp::{
    WorkflowInspectConfig, WorkflowInspectError, WorkflowPlanInspector, compare_workflow_plans,
    inspect_workflow_file, inspect_workflow_json, is_valid_studio_verb, validate_relative_path,
};
use agent_model::{BrepBackend, ModelSession, SessionConfig};

/// `(id, studio, verb, args, depends_on, produces)`.
type StepSpec<'a> = (
    &'a str,
    &'a str,
    &'a str,
    &'a [&'a str],
    &'a [&'a str],
    &'a [&'a str],
);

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
        json_str_array(produces),
    )
}

fn manifest_json(name: &str, description: Option<&str>, steps: &[StepSpec<'_>]) -> String {
    let steps_str: Vec<String> = steps.iter().map(step_json).collect();
    match description {
        Some(desc) => format!(
            r#"{{"schema":"forge.workflow.v1","name":{},"description":{},"steps":[{}]}}"#,
            json_str(name),
            json_str(desc),
            steps_str.join(","),
        ),
        None => format!(
            r#"{{"schema":"forge.workflow.v1","name":{},"steps":[{}]}}"#,
            json_str(name),
            steps_str.join(","),
        ),
    }
}

fn scratch_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "agent-model-workflow-mcp-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn get<'a>(v: &'a JsonValue, path: &[&str]) -> &'a JsonValue {
    let mut cur = v;
    for k in path {
        cur = cur
            .get(k)
            .unwrap_or_else(|| panic!("missing key '{k}' in {}", to_text(v)));
    }
    cur
}

fn str_vec(v: &JsonValue) -> Vec<String> {
    v.as_array()
        .expect("expected JSON array")
        .iter()
        .map(|item| item.as_str().expect("expected string item").to_owned())
        .collect()
}

/// Multi-studio DAG touching CAD, Audio, Geo, Sim, DCC, ImageTexture, EDA, Media, and DevSelfHost.
fn nine_studio_dag() -> Vec<StepSpec<'static>> {
    vec![
        (
            "cad_plate",
            "cad",
            "cad_sketch_cam",
            &["bracket", "80", "50", "6"],
            &[],
            &["cad://bracket/plate.step", "cad://bracket/plate.gcode"],
        ),
        (
            "audio_bed",
            "audio",
            "mix_bounce",
            &["forge_theme"],
            &[],
            &["audio://mix/forge_theme.wav"],
        ),
        (
            "geo_site",
            "geo",
            "geo_import",
            &["dem_tile_01"],
            &[],
            &["geo://site/dem_tile_01.tif"],
        ),
        (
            "sim_flow",
            "sim_analysis",
            "sim_field_study",
            &["bracket_flow", "cfd"],
            &["cad_plate"],
            &["sim://flow/report.json"],
        ),
        (
            "pcb_check",
            "eda",
            "eda_drc",
            &["controller_rev1"],
            &["cad_plate"],
            &["eda://controller/drc.json"],
        ),
        (
            "rig_hero",
            "dcc",
            "dcc_character_bundle",
            &["operator", "16"],
            &["sim_flow", "geo_site"],
            &["dcc://operator/rig.json"],
        ),
        (
            "lookdev_sheet",
            "image_texture",
            "lookdev_turntable",
            &["bracket_look", "4"],
            &["rig_hero", "pcb_check"],
            &["render://lookdev/sheet.png"],
        ),
        (
            "promo_cut",
            "media",
            "media_mograph",
            &["bracket_promo", "FORGE"],
            &["lookdev_sheet", "audio_bed"],
            &["media://promo/manifest.json"],
        ),
        (
            "intel_pkg",
            "dev_self_host",
            "dev_intel_snapshot",
            &["bracket_intel"],
            &["promo_cut"],
            &["dev://intel/snapshot.json"],
        ),
    ]
}

#[test]
fn valid_multi_studio_dag_summary_is_compact_and_order_invariant() {
    let steps = nine_studio_dag();
    let forward_json = manifest_json("forge release chain", Some("All 9 studios"), &steps);

    let mut reversed = steps.clone();
    reversed.reverse();
    let reversed_json = manifest_json("forge release chain", Some("All 9 studios"), &reversed);

    let mut rotated = steps.clone();
    rotated.rotate_left(4);
    let rotated_json = manifest_json("forge release chain", Some("All 9 studios"), &rotated);

    let forward_val = inspect_workflow_json(&forward_json).expect("forward inspect");
    let reversed_val = inspect_workflow_json(&reversed_json).expect("reversed inspect");
    let rotated_val = inspect_workflow_json(&rotated_json).expect("rotated inspect");

    // Invariant to input step listing order.
    assert_eq!(forward_val, reversed_val);
    assert_eq!(forward_val, rotated_val);
    assert_eq!(to_text(&forward_val), to_text(&reversed_val));

    assert_eq!(get(&forward_val, &["ok"]), &JsonValue::Bool(true));
    assert_eq!(
        get(&forward_val, &["schema"]).as_str(),
        Some("forge.workflow.v1")
    );
    assert_eq!(
        get(&forward_val, &["name"]).as_str(),
        Some("forge release chain")
    );
    assert_eq!(
        get(&forward_val, &["description"]).as_str(),
        Some("All 9 studios")
    );
    assert_eq!(
        get(&forward_val, &["plan_sha256"]).as_str().unwrap().len(),
        64
    );
    assert_eq!(get(&forward_val, &["step_count"]).as_i64(), Some(9));
    assert_eq!(get(&forward_val, &["wave_count"]).as_i64(), Some(6));
    assert_eq!(get(&forward_val, &["max_parallelism"]).as_i64(), Some(3));
    assert_eq!(get(&forward_val, &["produced_count"]).as_i64(), Some(10));
    assert_eq!(get(&forward_val, &["script_line_count"]).as_i64(), Some(9));

    // All 9 studios counted once each.
    let studio_counts = get(&forward_val, &["studio_counts"]).as_object().unwrap();
    assert_eq!(studio_counts.len(), 9);
    for studio in StudioKind::ALL {
        assert_eq!(
            studio_counts
                .get(studio.as_str())
                .and_then(JsonValue::as_i64),
            Some(1),
            "studio {}",
            studio.as_str()
        );
    }

    // Verify parallel waves:
    // Wave 0: audio_bed, cad_plate, geo_site
    // Wave 1: pcb_check, sim_flow
    // Wave 2: rig_hero
    // Wave 3: lookdev_sheet
    // Wave 4: promo_cut
    // Wave 5: intel_pkg
    let waves = get(&forward_val, &["waves"]).as_array().unwrap();
    assert_eq!(waves.len(), 6);
    assert_eq!(get(&waves[0], &["level"]).as_i64(), Some(0));
    assert_eq!(
        str_vec(get(&waves[0], &["steps"])),
        vec!["audio_bed", "cad_plate", "geo_site"]
    );
    assert_eq!(
        str_vec(get(&waves[0], &["studios"])),
        vec!["audio", "cad", "geo"]
    );
    assert_eq!(
        str_vec(get(&waves[1], &["steps"])),
        vec!["pcb_check", "sim_flow"]
    );
    assert_eq!(str_vec(get(&waves[2], &["steps"])), vec!["rig_hero"]);
    assert_eq!(str_vec(get(&waves[3], &["steps"])), vec!["lookdev_sheet"]);
    assert_eq!(str_vec(get(&waves[4], &["steps"])), vec!["promo_cut"]);
    assert_eq!(str_vec(get(&waves[5], &["steps"])), vec!["intel_pkg"]);

    // Token estimate matches actual compact JSON serialization.
    let actual_tokens = estimate_tokens(&to_text(&forward_val));
    assert_eq!(
        get(&forward_val, &["estimated_tokens"]).as_i64(),
        Some(actual_tokens as i64)
    );
    assert!(
        actual_tokens < 450,
        "summary payload should stay compact, got {actual_tokens} tokens"
    );
}

#[test]
fn parallel_wave_grouping_handles_linear_diamond_and_fully_parallel_dags() {
    // 1. Fully parallel: 4 independent roots -> 1 wave, max_parallelism = 4.
    let parallel_json = manifest_json(
        "wide",
        None,
        &[
            ("d_step", "geo", "geo_import", &["tile_d"], &[], &[]),
            ("b_step", "cad", "cad_box", &["part_b"], &[], &[]),
            ("a_step", "eda", "eda_drc", &["board_a"], &[], &[]),
            ("c_step", "audio", "daw_open", &[], &[], &[]),
        ],
    );
    let summary = WorkflowPlanInspector::default()
        .summarize_json(&parallel_json)
        .expect("parallel summary");
    assert_eq!(summary.wave_count, 1);
    assert_eq!(summary.max_parallelism, 4);
    assert_eq!(
        summary.waves[0].step_ids,
        vec!["a_step", "b_step", "c_step", "d_step"]
    );
    assert_eq!(summary.waves[0].studios, vec!["audio", "cad", "eda", "geo"]);

    // 2. Linear chain: 3 dependent steps -> 3 waves, max_parallelism = 1.
    let linear_json = manifest_json(
        "chain",
        None,
        &[
            ("s1", "cad", "cad_box", &["base"], &[], &[]),
            ("s2", "sim_analysis", "sim_static", &["base"], &["s1"], &[]),
            ("s3", "media", "media_render", &["base"], &["s2"], &[]),
        ],
    );
    let linear = WorkflowPlanInspector::default()
        .summarize_json(&linear_json)
        .expect("linear summary");
    assert_eq!(linear.wave_count, 3);
    assert_eq!(linear.max_parallelism, 1);
    assert_eq!(linear.execution_order, vec!["s1", "s2", "s3"]);

    // 3. Diamond with asymmetric branch lengths:
    // root -> fast -> join
    // root -> slow_a -> slow_b -> join
    // join must be placed at wave 3 (longest path), not wave 2!
    let asym_json = manifest_json(
        "asymmetric diamond",
        None,
        &[
            ("root", "cad", "cad_box", &["r"], &[], &[]),
            ("fast", "audio", "mix_bounce", &["f"], &["root"], &[]),
            (
                "slow_a",
                "sim_analysis",
                "sim_static",
                &["a"],
                &["root"],
                &[],
            ),
            ("slow_b", "dcc", "dcc_lookdev", &["b"], &["slow_a"], &[]),
            (
                "join",
                "media",
                "media_render",
                &["j"],
                &["fast", "slow_b"],
                &[],
            ),
        ],
    );
    let asym = WorkflowPlanInspector::default()
        .summarize_json(&asym_json)
        .expect("asymmetric diamond");
    assert_eq!(asym.wave_count, 4);
    assert_eq!(asym.max_parallelism, 2);
    assert_eq!(asym.waves[0].step_ids, vec!["root"]);
    assert_eq!(asym.waves[1].step_ids, vec!["fast", "slow_a"]);
    assert_eq!(asym.waves[2].step_ids, vec!["slow_b"]);
    assert_eq!(asym.waves[3].step_ids, vec!["join"]);
}

#[test]
fn script_preview_truncates_safely_on_utf8_char_boundaries() {
    let inspector = WorkflowPlanInspector::new(WorkflowInspectConfig {
        max_preview_lines: 3,
        max_preview_line_chars: 24,
        ..WorkflowInspectConfig::default()
    });

    const UTF8_ARG: &str = "title=αβγδεζηθικλμνξοπρστυφχψω";
    let steps: Vec<StepSpec<'_>> = vec![
        (
            "s01",
            "media",
            "media_mograph",
            &["seq_a", UTF8_ARG],
            &[],
            &[],
        ),
        (
            "s02",
            "media",
            "media_mograph",
            &["seq_b", UTF8_ARG],
            &[],
            &[],
        ),
        (
            "s03",
            "media",
            "media_mograph",
            &["seq_c", UTF8_ARG],
            &[],
            &[],
        ),
        (
            "s04",
            "media",
            "media_mograph",
            &["seq_d", UTF8_ARG],
            &[],
            &[],
        ),
        (
            "s05",
            "media",
            "media_mograph",
            &["seq_e", UTF8_ARG],
            &[],
            &[],
        ),
    ];
    let raw = manifest_json("utf8 preview", None, &steps);
    let summary = inspector.summarize_json(&raw).expect("summarize utf8");

    assert_eq!(summary.script_line_count, 5);
    assert_eq!(summary.script_preview.len(), 3);
    assert_eq!(summary.script_preview_truncated, 2);
    for line in &summary.script_preview {
        assert!(line.ends_with("..."), "expected ellipsis in {line:?}");
        assert!(
            line.chars().count() <= 24,
            "line exceeded 24 chars: {line:?}"
        );
    }

    let json = summary.to_json();
    assert_eq!(get(&json, &["script_preview_truncated"]).as_i64(), Some(2));
}

#[test]
fn compare_workflow_plans_detects_equivalent_reordered_plans_as_unchanged() {
    let steps_a: Vec<StepSpec<'_>> = vec![
        (
            "cad_a",
            "cad",
            "cad_box",
            &["p1"],
            &[],
            &["cad://a", "cad://b"],
        ),
        ("geo_b", "geo", "geo_import", &["g1"], &[], &["geo://g"]),
        (
            "mix_c",
            "media",
            "media_render",
            &["out"],
            &["cad_a", "geo_b"],
            &["media://out"],
        ),
    ];
    // Reversed step order, reversed depends_on order, reversed produces order.
    let steps_b: Vec<StepSpec<'_>> = vec![
        (
            "mix_c",
            "media",
            "media_render",
            &["out"],
            &["geo_b", "cad_a"],
            &["media://out"],
        ),
        ("geo_b", "geo", "geo_import", &["g1"], &[], &["geo://g"]),
        (
            "cad_a",
            "cad",
            "cad_box",
            &["p1"],
            &[],
            &["cad://b", "cad://a"],
        ),
    ];

    let before = manifest_json("same plan", Some("desc"), &steps_a);
    let after = manifest_json("same plan", Some("desc"), &steps_b);

    let diff = compare_workflow_plans(&before, &after).expect("compare equivalent");
    assert_eq!(get(&diff, &["ok"]), &JsonValue::Bool(true));
    assert_eq!(get(&diff, &["changed"]), &JsonValue::Bool(false));
    assert_eq!(
        get(&diff, &["before_sha256"]),
        get(&diff, &["after_sha256"])
    );
    assert!(str_vec(get(&diff, &["added_steps"])).is_empty());
    assert!(str_vec(get(&diff, &["removed_steps"])).is_empty());
    assert!(
        get(&diff, &["modified_steps"])
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(get(&diff, &["wave_shifts"]).as_array().unwrap().is_empty());
    assert!(
        get(&diff, &["studio_deltas"])
            .as_object()
            .unwrap()
            .is_empty()
    );
    assert_eq!(get(&diff, &["order_changed"]), &JsonValue::Bool(false));
    assert_eq!(get(&diff, &["waves_changed"]), &JsonValue::Bool(false));
    assert_eq!(get(&diff, &["script_changed"]), &JsonValue::Bool(false));
}

#[test]
fn compare_workflow_plans_reports_additions_removals_modifications_and_wave_shifts() {
    let before = manifest_json(
        "pipeline v1",
        Some("initial"),
        &[
            (
                "cad_a",
                "cad",
                "cad_box",
                &["plate", "80"],
                &[],
                &["cad://plate"],
            ),
            (
                "sim_b",
                "sim_analysis",
                "sim_static",
                &["cad://plate"],
                &["cad_a"],
                &["sim://stress"],
            ),
            (
                "render_c",
                "media",
                "media_render",
                &["1080p"],
                &["sim_b"],
                &["media://v1.mp4"],
            ),
            (
                "legacy_d",
                "audio",
                "mix_bounce",
                &["old"],
                &[],
                &["audio://old.wav"],
            ),
        ],
    );

    // Changes:
    // - rename workflow to "pipeline v2"
    // - modify cad_a args ("80" -> "100")
    // - insert new step "mesh_prep" between cad_a and sim_b (shifting render_c from wave 2 to wave 3!)
    // - modify sim_b depends_on (["cad_a"] -> ["mesh_prep"])
    // - remove legacy_d (audio -1)
    // - add new parallel step "eda_check" in wave 0 (eda +1)
    let after = manifest_json(
        "pipeline v2",
        Some("revised"),
        &[
            (
                "cad_a",
                "cad",
                "cad_box",
                &["plate", "100"],
                &[],
                &["cad://plate"],
            ),
            (
                "mesh_prep",
                "dcc",
                "dcc_lookdev",
                &["cad://plate"],
                &["cad_a"],
                &["dcc://mesh.usd"],
            ),
            (
                "sim_b",
                "sim_analysis",
                "sim_static",
                &["cad://plate"],
                &["mesh_prep"],
                &["sim://stress"],
            ),
            (
                "render_c",
                "media",
                "media_render",
                &["1080p"],
                &["sim_b"],
                &["media://v1.mp4"],
            ),
            (
                "eda_check",
                "eda",
                "eda_drc",
                &["board"],
                &[],
                &["eda://drc.json"],
            ),
        ],
    );

    let diff = compare_workflow_plans(&before, &after).expect("compare plans");
    assert_eq!(get(&diff, &["ok"]), &JsonValue::Bool(true));
    assert_eq!(get(&diff, &["changed"]), &JsonValue::Bool(true));
    assert_eq!(get(&diff, &["name_changed"]), &JsonValue::Bool(true));
    assert_eq!(get(&diff, &["description_changed"]), &JsonValue::Bool(true));
    assert_ne!(
        get(&diff, &["before_sha256"]),
        get(&diff, &["after_sha256"])
    );
    assert_eq!(get(&diff, &["step_count_before"]).as_i64(), Some(4));
    assert_eq!(get(&diff, &["step_count_after"]).as_i64(), Some(5));
    assert_eq!(get(&diff, &["step_count_delta"]).as_i64(), Some(1));
    assert_eq!(get(&diff, &["wave_count_before"]).as_i64(), Some(3));
    assert_eq!(get(&diff, &["wave_count_after"]).as_i64(), Some(4));
    assert_eq!(get(&diff, &["wave_count_delta"]).as_i64(), Some(1));
    assert_eq!(
        str_vec(get(&diff, &["added_steps"])),
        vec!["eda_check", "mesh_prep"]
    );
    assert_eq!(str_vec(get(&diff, &["removed_steps"])), vec!["legacy_d"]);

    let modified = get(&diff, &["modified_steps"]).as_array().unwrap();
    assert_eq!(modified.len(), 2);
    assert_eq!(get(&modified[0], &["id"]).as_str(), Some("cad_a"));
    assert_eq!(
        str_vec(get(&modified[0], &["changed_fields"])),
        vec!["args"]
    );
    assert_eq!(get(&modified[1], &["id"]).as_str(), Some("sim_b"));
    assert_eq!(
        str_vec(get(&modified[1], &["changed_fields"])),
        vec!["depends_on"]
    );
    assert_eq!(get(&modified[1], &["before_wave"]).as_i64(), Some(1));
    assert_eq!(get(&modified[1], &["after_wave"]).as_i64(), Some(2));

    // render_c was untouched itself, but shifted from wave 2 -> wave 3.
    let shifts = get(&diff, &["wave_shifts"]).as_array().unwrap();
    assert_eq!(shifts.len(), 1);
    assert_eq!(get(&shifts[0], &["id"]).as_str(), Some("render_c"));
    assert_eq!(get(&shifts[0], &["before_wave"]).as_i64(), Some(2));
    assert_eq!(get(&shifts[0], &["after_wave"]).as_i64(), Some(3));

    let studio_deltas = get(&diff, &["studio_deltas"]).as_object().unwrap();
    assert_eq!(
        studio_deltas.get("audio").and_then(JsonValue::as_i64),
        Some(-1)
    );
    assert_eq!(
        studio_deltas.get("dcc").and_then(JsonValue::as_i64),
        Some(1)
    );
    assert_eq!(
        studio_deltas.get("eda").and_then(JsonValue::as_i64),
        Some(1)
    );
    assert!(!studio_deltas.contains_key("cad"));

    assert_eq!(
        str_vec(get(&diff, &["added_produces"])),
        vec!["dcc://mesh.usd", "eda://drc.json"]
    );
    assert_eq!(
        str_vec(get(&diff, &["removed_produces"])),
        vec!["audio://old.wav"]
    );
    assert_eq!(get(&diff, &["order_changed"]), &JsonValue::Bool(true));
    assert_eq!(get(&diff, &["waves_changed"]), &JsonValue::Bool(true));
    assert_eq!(get(&diff, &["script_changed"]), &JsonValue::Bool(true));

    let actual_tokens = estimate_tokens(&to_text(&diff));
    assert_eq!(
        get(&diff, &["estimated_tokens"]).as_i64(),
        Some(actual_tokens as i64)
    );
}

#[test]
fn rejects_recursive_workflow_run_injection_in_verb_and_args() {
    for bad_verb in [
        "workflow_run",
        "workflow_run_nested",
        "workflow_run.v2",
        "workflow_run-extra",
        "run_workflow",
    ] {
        let raw = manifest_json(
            "nested",
            None,
            &[("evil", "dev_self_host", bad_verb, &["other.json"], &[], &[])],
        );
        let err = inspect_workflow_json(&raw).expect_err("must reject recursive verb");
        assert!(
            matches!(err, WorkflowInspectError::RecursiveWorkflowRun { ref step, .. } if step == "evil"),
            "verb {bad_verb}: got {err:?}"
        );
        assert_eq!(err.code(), "recursive_workflow_run");
        let payload = err.to_json();
        assert_eq!(get(&payload, &["ok"]), &JsonValue::Bool(false));
        assert_eq!(
            get(&payload, &["code"]).as_str(),
            Some("recursive_workflow_run")
        );
    }

    // Argument injection attempting to smuggle `workflow_run` into another verb.
    for bad_arg in [
        "workflow_run",
        "WORKFLOW_RUN",
        "cmd=workflow_run",
        "workflow_run=nested.json",
    ] {
        let raw = manifest_json(
            "arg_inject",
            None,
            &[("s1", "dev_self_host", "query", &[bad_arg], &[], &[])],
        );
        let err = inspect_workflow_json(&raw).expect_err("must reject recursive arg");
        assert!(
            matches!(err, WorkflowInspectError::RecursiveWorkflowRun { ref step, .. } if step == "s1"),
            "arg {bad_arg}: got {err:?}"
        );
    }
}

#[test]
fn rejects_invalid_and_mismatched_studio_verbs() {
    // Valid examples across all 9 studios.
    let valid_pairs = [
        (StudioKind::Cad, "cad_sketch_cam"),
        (StudioKind::Cad, "model_eval"),
        (StudioKind::Dcc, "dcc_character_bundle"),
        (StudioKind::Dcc, "physics_sandbox"),
        (StudioKind::ImageTexture, "lookdev_turntable"),
        (StudioKind::ImageTexture, "tex_bake"),
        (StudioKind::Media, "media_mograph"),
        (StudioKind::Audio, "daw_open"),
        (StudioKind::Audio, "set_audio_fx"),
        (StudioKind::SimAnalysis, "sim_field_study"),
        (StudioKind::DevSelfHost, "dev_intel_snapshot"),
        (StudioKind::DevSelfHost, "package_game"),
        (StudioKind::Eda, "eda_drc"),
        (StudioKind::Geo, "geo_import"),
    ];
    for (studio, verb) in valid_pairs {
        assert!(
            is_valid_studio_verb(studio, verb),
            "expected valid ({studio}, {verb})"
        );
    }

    // Cross-studio mismatches, shell/unknown verbs, and empty-suffix prefixes must fail closed.
    let invalid_cases = [
        ("cad", "media_mograph"),
        ("audio", "cad_sketch_cam"),
        ("geo", "eda_drc"),
        ("eda", "geo_import"),
        ("media", "shell_exec"),
        ("cad", "rm"),
        ("dcc", "cad_"),
        ("cad", "cad_"),
        ("dev_self_host", "bash"),
    ];
    for (studio, verb) in invalid_cases {
        let raw = manifest_json("bad_verb", None, &[("s1", studio, verb, &[], &[], &[])]);
        let err = inspect_workflow_json(&raw).expect_err("must reject invalid studio verb");
        assert!(
            matches!(err, WorkflowInspectError::InvalidStudioVerb { ref step, .. } if step == "s1"),
            "({studio}, {verb}) -> {err:?}"
        );
        assert_eq!(err.code(), "invalid_studio_verb");
        let payload = err.to_json();
        assert_eq!(get(&payload, &["verb"]).as_str(), Some(verb));
        assert_eq!(get(&payload, &["studio"]).as_str(), Some(studio));
    }
}

#[test]
fn rejects_cycles_malformed_and_oversized_manifests() {
    // 1. Cycle (3-node loop after a clean root).
    let cyclic = manifest_json(
        "cyclic",
        None,
        &[
            ("root", "cad", "cad_box", &[], &[], &[]),
            ("x", "sim_analysis", "sim_static", &[], &["root", "z"], &[]),
            ("y", "dcc", "dcc_lookdev", &[], &["x"], &[]),
            ("z", "media", "media_render", &[], &["y"], &[]),
        ],
    );
    let err = inspect_workflow_json(&cyclic).expect_err("cycle rejected");
    assert_eq!(
        err,
        WorkflowInspectError::Manifest(WorkflowError::Cycle(vec![
            "x".to_owned(),
            "y".to_owned(),
            "z".to_owned(),
        ]))
    );
    assert_eq!(err.code(), "dependency_cycle");
    assert_eq!(
        str_vec(get(&err.to_json(), &["cycle"])),
        vec!["x", "y", "z"]
    );

    // 2. compare_workflow_plans fails closed if either side is invalid.
    let valid = manifest_json("ok", None, &[("a", "cad", "cad_box", &[], &[], &[])]);
    assert!(compare_workflow_plans(&valid, &cyclic).is_err());
    assert!(compare_workflow_plans(&cyclic, &valid).is_err());
    assert!(compare_workflow_plans("{bad json", &valid).is_err());

    // 3. Oversized payload (over MAX_WORKFLOW_BYTES).
    let oversized = format!(
        r#"{{"schema":"forge.workflow.v1","name":"{}","steps":[]}}"#,
        "a".repeat(MAX_WORKFLOW_BYTES)
    );
    let err = inspect_workflow_json(&oversized).expect_err("oversized rejected");
    assert!(matches!(
        err,
        WorkflowInspectError::PayloadTooLarge {
            limit: MAX_WORKFLOW_BYTES,
            ..
        }
    ));
    assert_eq!(err.code(), "payload_too_large");

    // 4. Custom smaller byte cap enforced before JSON parsing.
    let tiny_inspector = WorkflowPlanInspector::new(WorkflowInspectConfig {
        max_bytes: 32,
        ..WorkflowInspectConfig::default()
    });
    let err = tiny_inspector
        .inspect_json(&valid)
        .expect_err("custom cap rejected");
    assert!(matches!(
        err,
        WorkflowInspectError::PayloadTooLarge { limit: 32, .. }
    ));

    // 5. Malformed JSON, duplicate JSON keys, unknown fields, wrong schema, empty steps.
    for (label, bad_json, expected_code) in [
        (
            "truncated",
            r#"{"schema":"forge.workflow.v1""#,
            "invalid_json",
        ),
        (
            "dup_key",
            r#"{"schema":"forge.workflow.v1","schema":"forge.workflow.v1","name":"n","steps":[]}"#,
            "invalid_json",
        ),
        (
            "unknown_field",
            r#"{"schema":"forge.workflow.v1","name":"n","steps":[{"id":"a","studio":"cad","verb":"cad_box"}],"extra":1}"#,
            "unknown_field",
        ),
        (
            "wrong_schema",
            r#"{"schema":"forge.workflow.v9","name":"n","steps":[{"id":"a","studio":"cad","verb":"cad_box"}]}"#,
            "wrong_schema",
        ),
        (
            "empty_steps",
            r#"{"schema":"forge.workflow.v1","name":"n","steps":[]}"#,
            "empty_workflow",
        ),
        (
            "self_dep",
            r#"{"schema":"forge.workflow.v1","name":"n","steps":[{"id":"a","studio":"cad","verb":"cad_box","depends_on":["a"]}]}"#,
            "self_dependency",
        ),
    ] {
        let err = inspect_workflow_json(bad_json).expect_err(label);
        assert_eq!(err.code(), expected_code, "{label}: {err:?}");
    }
}

#[test]
fn file_inspection_enforces_path_safety_and_size_caps() {
    // Reject unsafe relative paths outright before touching the filesystem.
    for bad in [
        "",
        "   ",
        ".",
        "./.",
        "../outside.json",
        "plans/../../outside.json",
        "/etc/passwd",
        "\\windows\\system32\\hosts",
        "plans\\nested.json",
        "C:/plans/a.json",
        "D:plan.json",
        "plan\0.json",
        "plan\n.json",
        "plan\r.json",
    ] {
        let err = validate_relative_path(bad).expect_err("must reject unsafe path");
        assert!(
            matches!(err, WorkflowInspectError::UnsafePath { .. }),
            "path {bad:?} -> {err:?}"
        );
        assert_eq!(err.code(), "unsafe_path");
    }

    let root = scratch_dir("files");
    let plans_dir = root.join("plans");
    fs::create_dir_all(&plans_dir).expect("create plans dir");

    let valid = manifest_json("from disk", None, &nine_studio_dag());
    fs::write(plans_dir.join("multi.workflow.json"), &valid).expect("write valid file");

    let from_file =
        inspect_workflow_file(&root, "plans/multi.workflow.json").expect("inspect valid file");
    let from_str = inspect_workflow_json(&valid).expect("inspect valid str");
    assert_eq!(from_file, from_str);

    // Reject directory target.
    assert!(matches!(
        inspect_workflow_file(&root, "plans"),
        Err(WorkflowInspectError::UnsafePath { .. })
    ));

    // Reject non-UTF-8 file.
    fs::write(plans_dir.join("binary.json"), [0xff_u8, 0xfe, 0x00, 0x80]).expect("write binary");
    assert!(matches!(
        inspect_workflow_file(&root, "plans/binary.json"),
        Err(WorkflowInspectError::InvalidUtf8(_))
    ));

    // Reject oversized file before loading full content.
    fs::write(
        plans_dir.join("huge.json"),
        vec![b' '; MAX_WORKFLOW_BYTES + 1],
    )
    .expect("write huge");
    assert!(matches!(
        inspect_workflow_file(&root, "plans/huge.json"),
        Err(WorkflowInspectError::PayloadTooLarge { .. })
    ));

    // Reject missing file.
    assert!(matches!(
        inspect_workflow_file(&root, "plans/missing.json"),
        Err(WorkflowInspectError::Io(_))
    ));

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn file_inspection_rejects_symlinks_and_symlinked_parent_dirs() {
    let root = scratch_dir("symlink");
    let outside = scratch_dir("outside");
    let valid = manifest_json("real", None, &[("a", "cad", "cad_box", &[], &[], &[])]);

    let target = outside.join("secret.json");
    fs::write(&target, &valid).expect("write outside target");

    // 1. Direct file symlink inside root pointing outside.
    let link_file = root.join("link.json");
    std::os::unix::fs::symlink(&target, &link_file).expect("symlink file");
    assert!(matches!(
        inspect_workflow_file(&root, "link.json"),
        Err(WorkflowInspectError::UnsafePath { .. })
    ));

    // 2. Intermediate directory symlink pointing outside.
    let link_dir = root.join("escape_dir");
    std::os::unix::fs::symlink(&outside, &link_dir).expect("symlink dir");
    assert!(matches!(
        inspect_workflow_file(&root, "escape_dir/secret.json"),
        Err(WorkflowInspectError::UnsafePath { .. })
    ));

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn mcp_tools_list_remains_untouched_and_within_900_token_budget() {
    let list = tools_list();
    let tools = get(&list, &["tools"]).as_array().expect("tools array");
    let names: Vec<&str> = tools
        .iter()
        .map(|t| get(t, &["name"]).as_str().expect("tool name"))
        .collect();
    assert_eq!(names, ["eval", "inspect", "tx", "export", "asset_gen"]);

    let tokens = estimate_tokens(&to_text(&list));
    assert!(
        tokens <= 900,
        "mcp::tools_list() bloated to {tokens} tokens (budget 900)"
    );

    // Also verify over a live McpServer JSON-RPC initialize -> tools/list round-trip.
    let session = ModelSession::new(SessionConfig {
        brep_backend: BrepBackend::Faceted,
        ..SessionConfig::default()
    });
    let mut server = McpServer::new(session, ServerConfig::default());
    let init_req = to_text(&json_obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", JsonValue::Int(1)),
        ("method", JsonValue::String("initialize".into())),
        ("params", json_obj(vec![])),
    ]));
    assert!(server.handle_line(&init_req).is_some());

    let list_req = to_text(&json_obj(vec![
        ("jsonrpc", JsonValue::String("2.0".into())),
        ("id", JsonValue::Int(2)),
        ("method", JsonValue::String("tools/list".into())),
        ("params", json_obj(vec![])),
    ]));
    let reply_raw = server.handle_line(&list_req).expect("tools/list reply");
    let reply = agent_api::parse_json(&reply_raw).expect("parse reply");
    let result = get(&reply, &["result"]);
    assert_eq!(result, &list);
    assert!(estimate_tokens(&to_text(result)) <= 900);
}
