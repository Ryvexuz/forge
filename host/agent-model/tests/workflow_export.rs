//! Comprehensive unit & integration tests for IW7-J:
//! `forge.workflow-report.v1` Cross-Studio Execution Report Generator.

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use agent_api::workflow_manifest::{
    MAX_WORKFLOW_STEPS, StudioKind, WORKFLOW_SCHEMA, WorkflowError, WorkflowManifest, WorkflowStep,
};
use agent_api::workflow_runner::{
    FailurePolicy, StepExecutionOutput, StepRunRecord, StepStatus, WORKFLOW_RUN_SCHEMA,
    WorkflowRunError, WorkflowRunJournal, WorkflowRunner,
};
use agent_model::diff::{estimate_tokens, to_text};
use agent_model::mcp::tools_list;
use agent_model::workflow_export::{
    ReportFormat, ReportOutcome, WORKFLOW_REPORT_SCHEMA, WorkflowExecutionReport,
    WorkflowReportConfig, WorkflowReportError, escape_dot_string, escape_markdown,
};
use foundation::json::{JsonOptions, JsonValue, MAX_JSON_DEPTH, parse_json_with_options};
use foundation::sha256::sha256_hex;

fn step(
    id: &str,
    studio: StudioKind,
    verb: &str,
    args: &[&str],
    depends_on: &[&str],
    produces: &[&str],
) -> WorkflowStep {
    WorkflowStep {
        id: id.to_owned(),
        studio,
        verb: verb.to_owned(),
        args: args.iter().map(|s| (*s).to_owned()).collect(),
        depends_on: depends_on.iter().map(|s| (*s).to_owned()).collect(),
        produces: produces.iter().map(|s| (*s).to_owned()).collect(),
    }
}

fn manifest(name: &str, description: Option<&str>, steps: Vec<WorkflowStep>) -> WorkflowManifest {
    WorkflowManifest {
        schema: WORKFLOW_SCHEMA.to_owned(),
        name: name.to_owned(),
        description: description.map(str::to_owned),
        steps,
    }
}

fn parse_strict_json(raw: &str) -> JsonValue {
    parse_json_with_options(raw, JsonOptions::strict(2 * 1024 * 1024, MAX_JSON_DEPTH))
        .expect("rendered report JSON must parse cleanly under strict options")
}

fn scratch_dir(tag: &str) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "agent-model-workflow-export-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

/// Counts unescaped `|` characters in a Markdown table row.
fn count_unescaped_pipes(line: &str) -> usize {
    let mut count = 0usize;
    let mut escaped = false;
    for c in line.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
        } else if c == '|' {
            count += 1;
        }
    }
    count
}

fn cross_studio_diamond_manifest() -> WorkflowManifest {
    manifest(
        "cross-studio-drone",
        Some("Multi-studio drone assembly pipeline"),
        vec![
            step(
                "cad_frame",
                StudioKind::Cad,
                "cad_sketch_cam",
                &["frame", "220", "180"],
                &[],
                &["cad://drone/frame.step"],
            ),
            step(
                "sim_aero",
                StudioKind::SimAnalysis,
                "sim_field_study",
                &["frame_cfd"],
                &["cad_frame"],
                &["sim://drone/cfd.json"],
            ),
            step(
                "tex_carbon",
                StudioKind::ImageTexture,
                "tex_bake_pbr",
                &["carbon_weave"],
                &["cad_frame"],
                &["tex://drone/carbon.png"],
            ),
            step(
                "audio_prop",
                StudioKind::Audio,
                "audio_synth",
                &["prop_hum"],
                &[],
                &["audio://drone/prop.wav"],
            ),
            step(
                "dcc_assemble",
                StudioKind::Dcc,
                "dcc_assemble_scene",
                &["drone_hero"],
                &["sim_aero", "tex_carbon", "audio_prop"],
                &["dcc://drone/hero.usda"],
            ),
            step(
                "media_trailer",
                StudioKind::Media,
                "media_render",
                &["drone_hero", "1080p"],
                &["dcc_assemble"],
                &["media://drone/trailer.mp4"],
            ),
        ],
    )
}

#[test]
fn manifest_only_report_computes_studios_statuses_and_critical_path() {
    let wf = cross_studio_diamond_manifest();
    let report = WorkflowExecutionReport::generate(&wf, None).expect("manifest-only report");

    assert_eq!(report.schema, WORKFLOW_REPORT_SCHEMA);
    assert_eq!(report.workflow_name, "cross-studio-drone");
    assert_eq!(
        report.description.as_deref(),
        Some("Multi-studio drone assembly pipeline")
    );
    assert!(!report.has_journal);
    assert_eq!(report.outcome, ReportOutcome::Planned);
    assert_eq!(report.step_count, 6);
    assert_eq!(report.edge_count, 6);
    assert_eq!(report.wave_count, 4);
    assert_eq!(report.max_parallelism, 2);
    assert_eq!(report.total_duration_ms, 0);
    assert_eq!(report.critical_path_duration_ms, 0);
    assert!(report.artifacts.is_empty());

    // All steps are pending in manifest-only mode.
    assert_eq!(report.status_breakdown.pending, 6);
    assert_eq!(report.status_breakdown.succeeded, 0);
    assert_eq!(report.status_breakdown.cached, 0);
    assert_eq!(report.status_breakdown.failed, 0);
    assert_eq!(report.status_breakdown.skipped, 0);
    assert_eq!(report.status_breakdown.total(), 6);

    // Per-studio step counts cover all 6 studios.
    assert_eq!(report.studio_counts.len(), 6);
    assert_eq!(report.studio_counts.get("cad"), Some(&1));
    assert_eq!(report.studio_counts.get("sim_analysis"), Some(&1));
    assert_eq!(report.studio_counts.get("image_texture"), Some(&1));
    assert_eq!(report.studio_counts.get("audio"), Some(&1));
    assert_eq!(report.studio_counts.get("dcc"), Some(&1));
    assert_eq!(report.studio_counts.get("media"), Some(&1));

    // Equal-length 4-step paths: `sim_aero` < `tex_carbon`, so tie breaks to `sim_aero`.
    assert_eq!(
        report.critical_path,
        vec!["cad_frame", "sim_aero", "dcc_assemble", "media_trailer"]
    );
    assert_eq!(
        report.critical_path_edges(),
        vec![
            ("cad_frame", "sim_aero"),
            ("sim_aero", "dcc_assemble"),
            ("dcc_assemble", "media_trailer"),
        ]
    );

    // Exporters all render cleanly and deterministically.
    let json = report.render_json();
    let parsed = parse_strict_json(&json);
    assert_eq!(
        parsed.get("schema").and_then(JsonValue::as_str),
        Some(WORKFLOW_REPORT_SCHEMA)
    );
    assert_eq!(
        parsed.get("has_journal").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(
        parsed.get("outcome").and_then(JsonValue::as_str),
        Some("planned")
    );

    let md = report.render_markdown();
    assert!(md.contains("# Workflow Execution Report: cross-studio-drone"));
    assert!(md.contains("Manifest plan only (`planned`)"));
    assert!(md.contains("## Studio Breakdown"));
    assert!(md.contains("## Critical Path"));
    assert!(md.contains("## Step Status"));
    assert!(md.contains("_No artifacts recorded._"));

    let dot = report.render_dot();
    assert!(dot.starts_with("digraph \"forge_workflow_report\" {\n"));
    assert!(dot.contains("fillcolor=\"#f1f5f9\""));
    assert!(dot.contains("\"cad_frame\" -> \"sim_aero\" [color=\"#dc2626\", penwidth=2.5, style=\"bold\", label=\"critical\"];"));
    assert!(dot.contains("\"cad_frame\" -> \"tex_carbon\" [color=\"#64748b\", penwidth=1.0];"));
}

#[test]
fn manifest_and_journal_report_with_mixed_statuses_and_artifacts() {
    let wf = cross_studio_diamond_manifest();
    let runner_continue =
        WorkflowRunner::new().with_failure_policy(FailurePolicy::ContinueIndependent);

    // First run: cad_frame, sim_aero, tex_carbon, audio_prop succeed; dcc_assemble fails; media_trailer skipped.
    let first_journal = runner_continue
        .execute_with(&wf, None, |s| match s.id.as_str() {
            "cad_frame" => Ok(StepExecutionOutput::new("Generated STEP frame")
                .with_artifact_bytes("cad/frame.step", b"STEP-FRAME-V1")
                .with_duration_ms(120)),
            "sim_aero" => Ok(StepExecutionOutput::new("CFD converged")
                .with_artifact_bytes("sim/cfd.json", b"{\"drag\":0.24}")
                .with_duration_ms(260)),
            "tex_carbon" => Ok(StepExecutionOutput::new("Baked 4K PBR")
                .with_artifact_bytes("tex/carbon.png", b"PNG-CARBON-BYTES")
                .with_duration_ms(45)),
            "audio_prop" => Ok(StepExecutionOutput::new("Synthesized rotor hum")
                .with_artifact_bytes("audio/prop.wav", b"WAV-PROP-BYTES")
                .with_duration_ms(30)),
            "dcc_assemble" => Err("mesh manifold check failed".to_owned()),
            _ => unreachable!("media_trailer must be skipped"),
        })
        .expect("first run journal");

    // Second run reusing `first_journal`: upstream steps are CACHED (0 ms), `dcc_assemble` now fails
    // on a different step? Let's make a fresh manifest variant or fail `sim_aero`? No — to test
    // succeeded + cached + failed + skipped together on the SAME manifest:
    // Reuse `first_journal` on a partial first run where `cad_frame` & `tex_carbon` succeeded,
    // `audio_prop` succeeded, `sim_aero` failed (so `dcc_assemble` and `media_trailer` skipped).
    let partial_first = runner_continue
        .execute_with(&wf, None, |s| match s.id.as_str() {
            "cad_frame" => Ok(StepExecutionOutput::new("Generated STEP frame")
                .with_artifact_bytes("cad/frame.step", b"STEP-FRAME-V1")
                .with_duration_ms(120)),
            "tex_carbon" => Ok(StepExecutionOutput::new("Baked 4K PBR")
                .with_artifact_bytes("tex/carbon.png", b"PNG-CARBON-BYTES")
                .with_duration_ms(45)),
            "audio_prop" => Ok(StepExecutionOutput::new("Synthesized rotor hum")
                .with_artifact_bytes("audio/prop.wav", b"WAV-PROP-BYTES")
                .with_duration_ms(30)),
            "sim_aero" => Err("solver diverged".to_owned()),
            _ => unreachable!("downstream steps must be skipped"),
        })
        .expect("partial first run");

    // Second run: `cad_frame`, `tex_carbon`, `audio_prop` are CACHED; `sim_aero` now SUCCEEDS;
    // `dcc_assemble` FAILS; `media_trailer` is SKIPPED!
    let mixed_journal = runner_continue
        .execute_with(&wf, Some(&partial_first), |s| match s.id.as_str() {
            "sim_aero" => Ok(StepExecutionOutput::new("CFD converged on retry")
                .with_artifact_bytes("sim/cfd.json", b"{\"drag\":0.21}")
                .with_duration_ms(190)),
            "dcc_assemble" => Err("rig constraint conflict".to_owned()),
            other => panic!("step {other} should have been cached or skipped"),
        })
        .expect("mixed run journal");

    let report =
        WorkflowExecutionReport::generate(&wf, Some(&mixed_journal)).expect("mixed status report");

    assert!(report.has_journal);
    assert_eq!(report.outcome, ReportOutcome::Failed);
    assert_eq!(report.status_breakdown.cached, 3);
    assert_eq!(report.status_breakdown.succeeded, 1);
    assert_eq!(report.status_breakdown.failed, 1);
    assert_eq!(report.status_breakdown.skipped, 1);
    assert_eq!(report.status_breakdown.pending, 0);

    // Cached steps have duration 0 ms; sim_aero ran for 190 ms; dcc_assemble measured >= 0 ms.
    let dcc_dur = mixed_journal
        .step("dcc_assemble")
        .expect("dcc record")
        .duration_ms;
    assert_eq!(report.total_duration_ms, 190 + dcc_dur);
    assert_eq!(report.critical_path_duration_ms, 190 + dcc_dur);
    assert_eq!(
        report.critical_path,
        vec!["cad_frame", "sim_aero", "dcc_assemble", "media_trailer"]
    );

    // Artifact inventory must contain all 4 artifacts sorted by path with exact SHA-256 digests.
    let expected_paths = [
        (
            "audio/prop.wav",
            "audio_prop",
            sha256_hex(b"WAV-PROP-BYTES"),
        ),
        ("cad/frame.step", "cad_frame", sha256_hex(b"STEP-FRAME-V1")),
        ("sim/cfd.json", "sim_aero", sha256_hex(b"{\"drag\":0.21}")),
        (
            "tex/carbon.png",
            "tex_carbon",
            sha256_hex(b"PNG-CARBON-BYTES"),
        ),
    ];
    assert_eq!(report.artifacts.len(), expected_paths.len());
    for (actual, (exp_path, exp_step, exp_sha)) in report.artifacts.iter().zip(expected_paths) {
        assert_eq!(actual.path, exp_path);
        assert_eq!(actual.step_id, exp_step);
        assert_eq!(actual.sha256, exp_sha);
    }

    // DOT colors reflect succeeded, cached, failed, and skipped simultaneously.
    let dot = report.render_dot();
    assert!(dot.contains("fillcolor=\"#dbeafe\"")); // cached
    assert!(dot.contains("fillcolor=\"#d4edda\"")); // succeeded
    assert!(dot.contains("fillcolor=\"#fee2e2\"")); // failed
    assert!(dot.contains("fillcolor=\"#fef3c7\"")); // skipped

    // Markdown artifact table includes every artifact path & SHA-256.
    let md = report.render_markdown();
    assert!(md.contains("succeeded=1, cached=3, failed=1, skipped=1, pending=0"));
    for entry in &report.artifacts {
        assert!(md.contains(&entry.path));
        assert!(md.contains(&entry.sha256));
    }

    // Also verify StopOnFirstFailure yields Pending alongside Failed/Skipped/Cached.
    let runner_stop = WorkflowRunner::new().with_failure_policy(FailurePolicy::StopOnFirstFailure);
    let stopped_journal = runner_stop
        .execute_with(&wf, Some(&first_journal), |s| match s.id.as_str() {
            "dcc_assemble" => Err("stopped here".to_owned()),
            other => panic!("unexpected execution of {other}"),
        })
        .expect("stopped journal");
    let stopped_report =
        WorkflowExecutionReport::generate(&wf, Some(&stopped_journal)).expect("stopped report");
    assert_eq!(stopped_report.status_breakdown.cached, 4);
    assert_eq!(stopped_report.status_breakdown.failed, 1);
    assert_eq!(stopped_report.status_breakdown.skipped, 1);

    // Explicit StopOnFirstFailure with independent step left Pending.
    let parallel_wf = manifest(
        "stop-on-first",
        None,
        vec![
            step("a_fail", StudioKind::Cad, "cad_box", &[], &[], &[]),
            step(
                "b_child",
                StudioKind::Dcc,
                "dcc_mesh",
                &[],
                &["a_fail"],
                &[],
            ),
            step("c_independent", StudioKind::Audio, "mix_bus", &[], &[], &[]),
        ],
    );
    let stop_j = runner_stop
        .execute_with(&parallel_wf, None, |s| {
            assert_eq!(s.id, "a_fail");
            Err("boom".to_owned())
        })
        .expect("stop journal");
    let stop_rep = WorkflowExecutionReport::generate(&parallel_wf, Some(&stop_j))
        .expect("stop-on-first report");
    assert_eq!(stop_rep.status_breakdown.failed, 1);
    assert_eq!(stop_rep.status_breakdown.skipped, 1);
    assert_eq!(stop_rep.status_breakdown.pending, 1);
    assert!(stop_rep.render_dot().contains("fillcolor=\"#f1f5f9\"")); // pending
}

#[test]
fn critical_path_on_diamond_dags_weighted_and_unweighted() {
    // Asymmetric diamond:
    //   start -> heavy_single -> finish         (3 steps, 10 + 500 + 5 = 515 ms)
    //   start -> mid_1 -> mid_2 -> finish       (4 steps, 10 + 20 + 25 + 5 = 60 ms)
    let diamond = manifest(
        "asymmetric-diamond",
        None,
        vec![
            step(
                "finish",
                StudioKind::Media,
                "media_pack",
                &[],
                &["heavy_single", "mid_2"],
                &[],
            ),
            step("mid_2", StudioKind::Dcc, "dcc_rig", &[], &["mid_1"], &[]),
            step(
                "heavy_single",
                StudioKind::SimAnalysis,
                "sim_fem",
                &[],
                &["start"],
                &[],
            ),
            step(
                "mid_1",
                StudioKind::ImageTexture,
                "tex_gen",
                &[],
                &["start"],
                &[],
            ),
            step("start", StudioKind::Cad, "cad_init", &[], &[], &[]),
        ],
    );

    // Manifest-only: all durations 0 -> 4-step chain wins.
    let plan_report = WorkflowExecutionReport::generate(&diamond, None).expect("plan report");
    assert_eq!(
        plan_report.critical_path,
        vec!["start", "mid_1", "mid_2", "finish"]
    );
    assert_eq!(plan_report.critical_path_duration_ms, 0);

    // Journaled run: heavy_single (500 ms) makes the 3-step branch dominate (515 ms vs 60 ms).
    let journal = WorkflowRunner::new()
        .execute_with(&diamond, None, |s| {
            let dur = match s.id.as_str() {
                "start" => 10,
                "heavy_single" => 500,
                "mid_1" => 20,
                "mid_2" => 25,
                "finish" => 5,
                _ => 0,
            };
            Ok(StepExecutionOutput::new("ok").with_duration_ms(dur))
        })
        .expect("diamond journal");

    let exec_report =
        WorkflowExecutionReport::generate(&diamond, Some(&journal)).expect("exec report");
    assert_eq!(exec_report.outcome, ReportOutcome::Succeeded);
    assert_eq!(
        exec_report.critical_path,
        vec!["start", "heavy_single", "finish"]
    );
    assert_eq!(exec_report.critical_path_duration_ms, 515);
    assert_eq!(exec_report.total_duration_ms, 560);
    assert_eq!(
        exec_report.critical_path_edges(),
        vec![("start", "heavy_single"), ("heavy_single", "finish")]
    );

    for step_rep in &exec_report.steps {
        let expected_critical = matches!(step_rep.id.as_str(), "start" | "heavy_single" | "finish");
        assert_eq!(step_rep.on_critical_path, expected_critical);
    }

    // Equal-duration diamond: tie breaks by step count, then lexicographically smallest path.
    let equal_diamond = manifest(
        "equal-diamond",
        None,
        vec![
            step("root", StudioKind::Cad, "cad_a", &[], &[], &[]),
            step("branch_z", StudioKind::Dcc, "dcc_z", &[], &["root"], &[]),
            step("branch_a", StudioKind::Dcc, "dcc_a", &[], &["root"], &[]),
            step(
                "sink",
                StudioKind::Media,
                "media_out",
                &[],
                &["branch_z", "branch_a"],
                &[],
            ),
        ],
    );
    let eq_journal = WorkflowRunner::new()
        .execute_with(&equal_diamond, None, |_| {
            Ok(StepExecutionOutput::new("ok").with_duration_ms(50))
        })
        .expect("equal journal");
    let eq_report =
        WorkflowExecutionReport::generate(&equal_diamond, Some(&eq_journal)).expect("eq report");
    assert_eq!(eq_report.critical_path, vec!["root", "branch_a", "sink"]);
    assert_eq!(eq_report.critical_path_duration_ms, 150);
}

#[test]
fn markdown_json_and_dot_escaping_and_determinism() {
    let wf = manifest(
        r#"pipe|quote"backslash\tag<script>`bt`"#,
        Some(r#"desc with | pipes, "quotes", \slash, and <b>html</b>"#),
        vec![
            step(
                "step_one",
                StudioKind::Cad,
                "cad_build",
                &["part_a"],
                &[],
                &["cad://part_a.step"],
            ),
            step(
                "step_two",
                StudioKind::Dcc,
                "dcc_render",
                &["scene_a"],
                &["step_one"],
                &["dcc://scene_a.png"],
            ),
        ],
    );

    // Summary includes pipes, quotes, backslashes, backticks, HTML angle brackets, newlines, tabs,
    // and multi-byte UTF-8 characters longer than 160 chars.
    let long_utf8_summary = format!(
        "ok | pipe | \"quoted\" \\path `code` <tag>\nline2\tindented {}",
        "🚀世界é".repeat(40)
    );
    let journal = WorkflowRunner::new()
        .execute_with(&wf, None, |s| match s.id.as_str() {
            "step_one" => Ok(StepExecutionOutput::new(long_utf8_summary.clone())
                .with_artifact_bytes("out/part_a.step", b"DATA1")
                .with_duration_ms(42)),
            "step_two" => Ok(StepExecutionOutput::new("done|ok")
                .with_artifact_bytes("out/scene_a.png", b"DATA2")
                .with_duration_ms(58)),
            _ => unreachable!(),
        })
        .expect("run journal");

    let report_a = WorkflowExecutionReport::generate(&wf, Some(&journal)).expect("report A");

    // Round-trip through raw JSON inputs (`from_json_inputs`) must produce identical report & outputs.
    let wf_json = wf.to_json();
    let j_json = journal.to_json().expect("journal json");
    let report_b = WorkflowExecutionReport::from_json_inputs(&wf_json, Some(&j_json))
        .expect("report B from JSON");

    assert_eq!(report_a, report_b);
    assert_eq!(report_a.render_json(), report_b.render_json());
    assert_eq!(report_a.render_markdown(), report_b.render_markdown());
    assert_eq!(report_a.render_dot(), report_b.render_dot());

    // Canonical JSON parses strictly and preserves raw strings faithfully.
    let json_text = report_a.render_json();
    let parsed = parse_strict_json(&json_text);
    assert_eq!(
        parsed.get("workflow_name").and_then(JsonValue::as_str),
        Some(r#"pipe|quote"backslash\tag<script>`bt`"#)
    );

    // Markdown: every table row in Step Status has exactly 10 unescaped pipes (9 columns).
    let md = report_a.render_markdown();
    assert!(!md.contains("<script>"));
    assert!(md.contains("&lt;script&gt;"));
    assert!(md.contains("\\|"));
    assert!(md.contains("\\n"));
    assert!(md.contains("\\t"));
    assert!(md.contains("...")); // long UTF-8 summary truncated safely without panic
    for line in md.lines() {
        assert!(
            !line.chars().any(char::is_control),
            "markdown line contains raw control char: {line:?}"
        );
    }
    let step_table_rows: Vec<&str> = md
        .lines()
        .filter(|l| l.starts_with("| `step_one`") || l.starts_with("| `step_two`"))
        .collect();
    assert_eq!(step_table_rows.len(), 2);
    for row in step_table_rows {
        assert_eq!(
            count_unescaped_pipes(row),
            10,
            "broken markdown table row: {row}"
        );
    }

    // DOT: quotes and backslashes inside graph label are properly escaped; no raw control chars.
    let dot = report_a.render_dot();
    assert!(dot.contains(r#"pipe|quote\"backslash\\tag<script>`bt`"#));
    for line in dot.lines() {
        assert!(
            !line.chars().any(char::is_control),
            "DOT line contains raw control char: {line:?}"
        );
    }

    // Direct helper tests for raw C0/C1 control characters.
    let ctrl_md = escape_markdown("bad\x00\x07\x1b\u{0085}|x");
    assert!(!ctrl_md.chars().any(char::is_control));
    assert!(ctrl_md.contains("\\|"));
    let ctrl_dot = escape_dot_string("bad\x00\x1b\"\\");
    assert!(!ctrl_dot.chars().any(char::is_control));
    assert!(ctrl_dot.contains("\\\""));
    assert!(ctrl_dot.contains("\\\\"));
}

#[test]
fn step_order_invariance_in_manifest_only_exporters() {
    let wf_a = manifest(
        "order-invariant",
        None,
        vec![
            step("a", StudioKind::Cad, "cad_a", &[], &[], &[]),
            step("b", StudioKind::Dcc, "dcc_b", &[], &["a"], &[]),
            step("c", StudioKind::Audio, "audio_c", &[], &["a"], &[]),
            step("d", StudioKind::Media, "media_d", &[], &["c", "b"], &[]),
        ],
    );
    let wf_b = manifest(
        "order-invariant",
        None,
        vec![
            step("d", StudioKind::Media, "media_d", &[], &["b", "c"], &[]),
            step("c", StudioKind::Audio, "audio_c", &[], &["a"], &[]),
            step("b", StudioKind::Dcc, "dcc_b", &[], &["a"], &[]),
            step("a", StudioKind::Cad, "cad_a", &[], &[], &[]),
        ],
    );

    let rep_a = WorkflowExecutionReport::generate(&wf_a, None).expect("rep_a");
    let rep_b = WorkflowExecutionReport::generate(&wf_b, None).expect("rep_b");

    assert_eq!(rep_a.steps, rep_b.steps);
    assert_eq!(rep_a.critical_path, rep_b.critical_path);
    assert_eq!(rep_a.studios, rep_b.studios);
    assert_eq!(rep_a.render_dot(), rep_b.render_dot());
}

#[test]
fn fail_closed_rejects_mismatched_manifest_and_journal() {
    let wf_a = manifest(
        "workflow-alpha",
        None,
        vec![
            step("s1", StudioKind::Cad, "cad_a", &["10"], &[], &[]),
            step("s2", StudioKind::Dcc, "dcc_b", &["20"], &["s1"], &[]),
        ],
    );
    let journal_a = WorkflowRunner::new()
        .execute_with(&wf_a, None, |_| Ok(StepExecutionOutput::new("ok")))
        .expect("journal_a");

    // 1. Mismatched workflow_name
    let mut wf_wrong_name = wf_a.clone();
    wf_wrong_name.name = "workflow-beta".to_owned();
    let err = WorkflowExecutionReport::generate(&wf_wrong_name, Some(&journal_a))
        .expect_err("must reject workflow_name mismatch");
    assert!(matches!(
        err,
        WorkflowReportError::ManifestJournalMismatch {
            field: "workflow_name",
            ..
        }
    ));
    assert_eq!(err.code(), "manifest_journal_mismatch");

    // 2. Mismatched manifest_sha256 (same name and step IDs/verbs/deps, different args)
    let mut wf_changed_arg = wf_a.clone();
    wf_changed_arg.steps[0].args = vec!["999".to_owned()];
    let err = WorkflowExecutionReport::generate(&wf_changed_arg, Some(&journal_a))
        .expect_err("must reject manifest_sha256 mismatch");
    assert!(matches!(
        err,
        WorkflowReportError::ManifestJournalMismatch {
            field: "manifest_sha256",
            ..
        }
    ));

    // 3. Journal has an unknown/extra step not in manifest (or manifest missing step)
    let wf_missing_step = manifest(
        "workflow-alpha",
        None,
        vec![step("s1", StudioKind::Cad, "cad_a", &["10"], &[], &[])],
    );
    let err = WorkflowExecutionReport::generate(&wf_missing_step, Some(&journal_a))
        .expect_err("must reject extra step in journal");
    assert!(matches!(
        err,
        WorkflowReportError::StepMismatch { ref step_id, .. } if step_id == "s2"
    ));

    // 4. Manifest has a step missing from journal
    let wf_extra_step = manifest(
        "workflow-alpha",
        None,
        vec![
            step("s1", StudioKind::Cad, "cad_a", &["10"], &[], &[]),
            step("s2", StudioKind::Dcc, "dcc_b", &["20"], &["s1"], &[]),
            step("s3", StudioKind::Media, "media_c", &[], &["s2"], &[]),
        ],
    );
    let err = WorkflowExecutionReport::generate(&wf_extra_step, Some(&journal_a))
        .expect_err("must reject missing step in journal");
    assert!(matches!(
        err,
        WorkflowReportError::StepMismatch { ref step_id, .. } if step_id == "s3"
    ));

    // 5. Step studio mismatch
    let mut wf_diff_studio = wf_a.clone();
    wf_diff_studio.steps[1].studio = StudioKind::Audio;
    let err = WorkflowExecutionReport::generate(&wf_diff_studio, Some(&journal_a))
        .expect_err("must reject step studio mismatch");
    assert!(matches!(
        err,
        WorkflowReportError::StepMismatch { ref step_id, .. } if step_id == "s2"
    ));

    // 6. Step verb mismatch
    let mut wf_diff_verb = wf_a.clone();
    wf_diff_verb.steps[1].verb = "dcc_other".to_owned();
    let err = WorkflowExecutionReport::generate(&wf_diff_verb, Some(&journal_a))
        .expect_err("must reject step verb mismatch");
    assert!(matches!(
        err,
        WorkflowReportError::StepMismatch { ref step_id, .. } if step_id == "s2"
    ));

    // 7. Tampered JSON journal fails closed via from_json_inputs
    let tampered = journal_a.to_json().unwrap().replace("\"ok\"", "\"edited\"");
    let err = WorkflowExecutionReport::from_json_inputs(&wf_a.to_json(), Some(&tampered))
        .expect_err("must reject tampered journal");
    assert!(matches!(
        err,
        WorkflowReportError::Journal(WorkflowRunError::Tampered { .. })
    ));
}

#[test]
fn fail_closed_rejects_invalid_refs_cycles_oversized_graphs_and_controls() {
    // Missing dependency reference
    let missing_dep = manifest(
        "bad-ref",
        None,
        vec![step(
            "s1",
            StudioKind::Cad,
            "cad_a",
            &[],
            &["ghost_step"],
            &[],
        )],
    );
    let err = WorkflowExecutionReport::generate(&missing_dep, None)
        .expect_err("must reject missing dependency");
    assert!(matches!(
        err,
        WorkflowReportError::InvalidStepReference {
            ref step_id,
            ref dependency
        } if step_id == "s1" && dependency == "ghost_step"
    ));

    // Self-dependency reference
    let self_dep = manifest(
        "self-ref",
        None,
        vec![step("s1", StudioKind::Cad, "cad_a", &[], &["s1"], &[])],
    );
    let err = WorkflowExecutionReport::generate(&self_dep, None).expect_err("must reject self dep");
    assert!(matches!(
        err,
        WorkflowReportError::InvalidStepReference {
            ref step_id,
            ref dependency
        } if step_id == "s1" && dependency == "s1"
    ));

    // Dependency cycle
    let cycle_wf = manifest(
        "cycle",
        None,
        vec![
            step("a", StudioKind::Cad, "cad_a", &[], &["b"], &[]),
            step("b", StudioKind::Dcc, "dcc_b", &[], &["a"], &[]),
        ],
    );
    let err = WorkflowExecutionReport::generate(&cycle_wf, None).expect_err("must reject cycle");
    assert!(matches!(
        err,
        WorkflowReportError::Manifest(WorkflowError::Cycle(_))
    ));

    // Oversized step count (> MAX_WORKFLOW_STEPS)
    let too_many_steps: Vec<WorkflowStep> = (0..=MAX_WORKFLOW_STEPS)
        .map(|i| {
            step(
                &format!("step_{i:03}"),
                StudioKind::Cad,
                "cad_a",
                &[],
                &[],
                &[],
            )
        })
        .collect();
    let huge_wf = manifest("huge", None, too_many_steps);
    let err = WorkflowExecutionReport::generate(&huge_wf, None)
        .expect_err("must reject > MAX_WORKFLOW_STEPS");
    assert!(matches!(
        err,
        WorkflowReportError::GraphTooLarge {
            kind: "steps",
            count,
            limit
        } if count == MAX_WORKFLOW_STEPS + 1 && limit == MAX_WORKFLOW_STEPS
    ));

    // Oversized edge count via custom config
    let edge_wf = manifest(
        "edges",
        None,
        vec![
            step("a", StudioKind::Cad, "cad_a", &[], &[], &[]),
            step("b", StudioKind::Dcc, "dcc_b", &[], &["a"], &[]),
            step("c", StudioKind::Media, "media_c", &[], &["a", "b"], &[]),
        ],
    );
    let tight_edges = WorkflowReportConfig {
        max_edges: 2,
        ..WorkflowReportConfig::default()
    };
    let err = WorkflowExecutionReport::generate_with_config(&edge_wf, None, &tight_edges)
        .expect_err("must reject oversized edges");
    assert!(matches!(
        err,
        WorkflowReportError::GraphTooLarge {
            kind: "edges",
            limit: 2,
            ..
        }
    ));

    // Oversized artifact count via custom config
    let art_journal = WorkflowRunner::new()
        .execute_with(&edge_wf, None, |s| {
            Ok(StepExecutionOutput::new("ok")
                .with_artifact_bytes(format!("{}/out1.bin", s.id), b"1")
                .with_artifact_bytes(format!("{}/out2.bin", s.id), b"2"))
        })
        .expect("art journal");
    let tight_artifacts = WorkflowReportConfig {
        max_artifacts: 3,
        ..WorkflowReportConfig::default()
    };
    let err = WorkflowExecutionReport::generate_with_config(
        &edge_wf,
        Some(&art_journal),
        &tight_artifacts,
    )
    .expect_err("must reject oversized artifacts");
    assert!(matches!(
        err,
        WorkflowReportError::GraphTooLarge {
            kind: "artifacts",
            limit: 3,
            ..
        }
    ));

    // Control characters in manifest name / description
    let ctrl_name = manifest(
        "bad\x00name",
        None,
        vec![step("s1", StudioKind::Cad, "cad_a", &[], &[], &[])],
    );
    let err = WorkflowExecutionReport::generate(&ctrl_name, None)
        .expect_err("must reject NUL in manifest name");
    assert!(matches!(
        err,
        WorkflowReportError::InvalidControlChars { .. }
    ));

    let ctrl_desc = manifest(
        "ok-name",
        Some("line1\nline2"),
        vec![step("s1", StudioKind::Cad, "cad_a", &[], &[], &[])],
    );
    let err = WorkflowExecutionReport::generate(&ctrl_desc, None)
        .expect_err("must reject newline in manifest description");
    assert!(matches!(
        err,
        WorkflowReportError::InvalidControlChars { .. }
    ));

    // Disallowed control char (ESC) in manually crafted journal summary
    let valid_wf = manifest(
        "ctrl-journal",
        None,
        vec![step("s1", StudioKind::Cad, "cad_a", &[], &[], &[])],
    );
    let mut bad_journal = WorkflowRunner::new()
        .execute_with(&valid_wf, None, |_| Ok(StepExecutionOutput::new("ok")))
        .expect("base journal");
    bad_journal.steps[0].summary = "ansi\x1b[31mred".to_owned();
    let err = WorkflowExecutionReport::generate(&valid_wf, Some(&bad_journal))
        .expect_err("must reject ESC control char in journal summary");
    assert!(matches!(
        err,
        WorkflowReportError::InvalidControlChars { .. }
    ));

    // Unsafe artifact path & malformed SHA-256 digest in manually crafted journal
    let mut bad_art_path = WorkflowRunJournal {
        schema: WORKFLOW_RUN_SCHEMA.to_owned(),
        workflow_name: valid_wf.name.clone(),
        manifest_sha256: sha256_hex(valid_wf.to_json().as_bytes()),
        steps: vec![StepRunRecord {
            id: "s1".to_owned(),
            studio: StudioKind::Cad,
            verb: "cad_a".to_owned(),
            depends_on: vec![],
            cache_key: Some("a".repeat(64)),
            status: StepStatus::Succeeded,
            summary: "ok".to_owned(),
            artifacts: BTreeMap::from([("../escape.bin".to_owned(), "b".repeat(64))]),
            duration_ms: 1,
        }],
    };
    let err = WorkflowExecutionReport::generate(&valid_wf, Some(&bad_art_path))
        .expect_err("must reject '..' artifact path");
    assert!(matches!(err, WorkflowReportError::InvalidArtifact { .. }));

    bad_art_path.steps[0].artifacts =
        BTreeMap::from([("out/ok.bin".to_owned(), "NOT_HEX".to_owned())]);
    let err = WorkflowExecutionReport::generate(&valid_wf, Some(&bad_art_path))
        .expect_err("must reject invalid SHA-256 digest");
    assert!(matches!(err, WorkflowReportError::InvalidArtifact { .. }));
}

#[test]
fn sandboxed_report_file_export_writes_and_blocks_unsafe_paths() {
    let wf = cross_studio_diamond_manifest();
    let report = WorkflowExecutionReport::generate(&wf, None).expect("report");
    let root = scratch_dir("sandbox");

    for (rel, fmt) in [
        ("nested/report.json", ReportFormat::Json),
        ("nested/report.md", ReportFormat::Markdown),
        ("nested/report.dot", ReportFormat::Dot),
    ] {
        let rec = report
            .write_to_sandbox(&root, rel, fmt)
            .expect("safe sandbox write");
        assert_eq!(rec.format, fmt);
        let written = fs::read_to_string(&rec.path).expect("read written report");
        let expected = report.render(fmt);
        assert_eq!(written, expected);
        assert_eq!(rec.bytes, expected.len());
        assert_eq!(rec.sha256, sha256_hex(expected.as_bytes()));
    }

    // Unsafe paths are always rejected.
    for bad_path in [
        "../outside.json",
        "nested/../../outside.md",
        "/tmp/abs.dot",
        "C:/win.json",
        "nested\\slash.md",
        "bad\0name.json",
        "bad\nname.md",
    ] {
        let err = report
            .write_to_sandbox(&root, bad_path, ReportFormat::Json)
            .expect_err("unsafe path must fail");
        assert!(matches!(err, WorkflowReportError::UnsafePath { .. }));
    }

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn sandboxed_report_file_export_refuses_symlinks() {
    use std::os::unix::fs::symlink;

    let wf = cross_studio_diamond_manifest();
    let report = WorkflowExecutionReport::generate(&wf, None).expect("report");
    let base = scratch_dir("symlink");
    let real_root = base.join("real_root");
    let outside = base.join("outside");
    fs::create_dir_all(&real_root).expect("real_root");
    fs::create_dir_all(&outside).expect("outside");

    // 1. Symlink root refused.
    let link_root = base.join("link_root");
    symlink(&real_root, &link_root).expect("symlink root");
    let err = report
        .write_to_sandbox(&link_root, "report.json", ReportFormat::Json)
        .expect_err("symlink root must be rejected");
    assert!(matches!(err, WorkflowReportError::UnsafePath { .. }));

    // 2. Symlink intermediate dir refused.
    let link_sub = real_root.join("linked_dir");
    symlink(&outside, &link_sub).expect("symlink subdir");
    let err = report
        .write_to_sandbox(&real_root, "linked_dir/report.md", ReportFormat::Markdown)
        .expect_err("symlink subdir must be rejected");
    assert!(matches!(err, WorkflowReportError::UnsafePath { .. }));

    // 3. Symlink destination file refused without touching target.
    let sentinel = outside.join("sentinel.dot");
    fs::write(&sentinel, "DO_NOT_OVERWRITE").expect("write sentinel");
    let link_file = real_root.join("report.dot");
    symlink(&sentinel, &link_file).expect("symlink file");
    let err = report
        .write_to_sandbox(&real_root, "report.dot", ReportFormat::Dot)
        .expect_err("symlink target file must be rejected");
    assert!(matches!(err, WorkflowReportError::UnsafePath { .. }));
    assert_eq!(
        fs::read_to_string(&sentinel).expect("read sentinel"),
        "DO_NOT_OVERWRITE"
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn mcp_tools_list_token_budget_preserved() {
    let list = tools_list();
    let tokens = estimate_tokens(&to_text(&list));
    assert!(
        tokens <= 900,
        "tools/list token budget regression: {tokens} > 900"
    );
    let tools = list
        .get("tools")
        .and_then(JsonValue::as_array)
        .expect("tools array");
    for tool in tools {
        let name = tool
            .get("name")
            .and_then(JsonValue::as_str)
            .unwrap_or_default();
        assert!(
            !name.contains("workflow_export") && !name.contains("workflow_report"),
            "workflow_export must remain a library module and not be added to MCP tools/list"
        );
    }
}
