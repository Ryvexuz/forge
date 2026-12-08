//! The agent session: describe, run, read, compare. These call the library and the binary.
//! They do not set or read the Stage 6 margin constants.

use crash_sim::agent::{self, Mode, Session};
use crash_sim::{run_checked, to_csv, Config};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn crash_sim_bin() -> PathBuf {
    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_crash-sim") {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().expect("current_exe of the test executable");
    let name = format!("crash-sim{}", std::env::consts::EXE_SUFFIX);
    let dir = exe
        .parent()
        .and_then(|parent| parent.parent())
        .expect("the test executable has a grandparent folder");
    let bin = dir.join(name);
    assert!(bin.is_file(), "no crash-sim binary at {}", bin.display());
    bin
}

fn root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn call(method: &str, params: Value) -> Result<Value, crash_sim::agent::AgentError> {
    agent::call(method, &params, root())
}

fn ok(method: &str, params: Value) -> Value {
    call(method, params).unwrap_or_else(|err| panic!("{method} failed: {err}"))
}

fn err_message(method: &str, params: Value) -> String {
    match call(method, params) {
        Ok(value) => panic!("{method} unexpectedly succeeded: {value}"),
        Err(err) => err.message,
    }
}

fn break_pull_spec() -> Value {
    json!({
        "materials": [{
            "name": "pull_beam",
            "stiffness": 20000,
            "damping": 20,
            "break_strain": 0.01
        }],
        "nodes": [
            {"id": 0, "x": 0, "y": 2, "z": 0, "mass": 1},
            {"id": 1, "x": 1, "y": 2, "z": 0, "mass": 1}
        ],
        "beams": [{"a": 0, "b": 1, "material": "pull_beam"}],
        "groups": [
            {"name": "left", "nodes": [0]},
            {"name": "right", "nodes": [1]}
        ],
        "velocities": [
            {"group": "left", "x": -2.5, "y": 0, "z": 0},
            {"group": "right", "x": 2.5, "y": 0, "z": 0}
        ]
    })
}

fn ramp(offset: f64) -> Vec<f64> {
    (0..12).map(|i| offset - 1.0 - i as f64).collect()
}

#[test]
fn describe_spec_matches_the_canonical_break_pull_file() {
    let described = ok(
        "scenario_describe",
        json!({"spec": break_pull_spec(), "include_text": true}),
    );
    let file = std::fs::read_to_string(root().join("scenarios/break_pull.bsn")).unwrap();
    assert_eq!(described["canonical_bsn"], file);
    assert_eq!(described["nodes"], 2);
    assert_eq!(described["beams"], 1);
    assert_eq!(described["mass_kg"], 2.0);
    assert_eq!(described["header"], "bsn 1");
    assert_eq!(described["source"], "spec");
    assert_eq!(described["input_sha256"], described["canonical_sha256"]);
}

#[test]
fn describe_builtin_cube_and_cube_file() {
    let cube = ok("scenario_describe", json!({"builtin": "cube"}));
    assert_eq!(cube["nodes"], 8);
    assert_eq!(cube["beams"], 28);
    assert_eq!(cube["mass_kg"], 8.0);
    assert_eq!(cube["wheels"], 0);
    assert!(cube.get("canonical_bsn").is_none());

    let file = ok("scenario_describe", json!({"path": "scenarios/cube.bsn"}));
    assert_eq!(file["nodes"], 8);
    assert_eq!(file["beams"], 28);
    assert_eq!(file["source"], "path");
}

#[test]
fn describe_refuses_bad_input() {
    let spec_solver = err_message(
        "scenario_describe",
        json!({"spec": {"solver": "rapier", "nodes": []}}),
    );
    assert!(spec_solver.contains("spec.solver"), "{spec_solver}");

    let dotdot = err_message(
        "scenario_describe",
        json!({"path": "scenarios/../cube.bsn"}),
    );
    assert!(dotdot.contains(".."), "{dotdot}");

    let secret = err_message("scenario_describe", json!({"path": ".env"}));
    assert!(secret.contains("secret"), "{secret}");

    let absolute = err_message("scenario_describe", json!({"path": "/tmp/cube.bsn"}));
    assert!(absolute.contains("relative"), "{absolute}");

    let both = err_message(
        "scenario_describe",
        json!({"builtin": "cube", "path": "scenarios/cube.bsn"}),
    );
    assert!(both.contains("exactly one"), "{both}");

    let bad = err_message("scenario_describe", json!({"bsn": "not a body\n"}));
    assert!(bad.contains("scenario:"), "{bad}");
}

#[test]
fn describe_car_reports_wheels_and_run_refuses_them() {
    let car = ok(
        "scenario_describe",
        json!({"path": "scenarios/car_basic.bsn"}),
    );
    assert_eq!(car["wheels"], 4);
    assert!(car["nodes"].as_u64().unwrap() > 0);

    let refused = err_message(
        "sim_run",
        json!({"path": "scenarios/car_basic.bsn", "duration": 0.02, "dt": 0.01}),
    );
    assert!(refused.contains("wheels"), "{refused}");
}

#[test]
fn sim_run_cube_matches_the_library_csv() {
    let cfg = Config {
        duration: 0.05,
        ..Default::default()
    };
    let (samples, result) = run_checked(&cfg);
    result.unwrap();
    let expected = to_csv(&samples);

    let run = ok(
        "sim_run",
        json!({"builtin": "cube", "duration": 0.05, "include_csv": true}),
    );
    assert_eq!(run["ok"], true);
    assert_eq!(run["solver"], "symplectic-euler");
    assert_eq!(run["finished"], true);
    assert_eq!(run["header"], "t,min_y,center_y,max_beam_strain");
    assert_eq!(run["csv"], expected);
    assert_eq!(run["rows"], samples.len());
    assert!(run["csv_sha256"].as_str().unwrap().len() == 64);

    let again = ok(
        "sim_run",
        json!({"builtin": "cube", "duration": 0.05, "include_csv": true}),
    );
    assert_eq!(run["csv_sha256"], again["csv_sha256"]);

    let read = ok("results_read", json!({"csv": expected}));
    assert_eq!(read["csv_sha256"], run["csv_sha256"]);
    assert_eq!(read["rows"], run["rows"]);
    assert_eq!(read["first_contact_known"], false);
    let raw = run["final"]["center_y"].as_f64().unwrap();
    let parsed = read["final"]["center_y"].as_f64().unwrap();
    assert!((raw - parsed).abs() < 1e-6, "{raw} vs {parsed}");
}

#[test]
fn sim_run_spec_uses_the_body_header() {
    let run = ok(
        "sim_run",
        json!({
            "spec": break_pull_spec(),
            "duration": 0.02,
            "dt": 0.01,
            "substeps": 10,
            "gravity": 0.0,
            "include_csv": true
        }),
    );
    assert_eq!(run["ok"], true);
    assert_eq!(run["source"], "spec");
    assert_eq!(
        run["header"],
        "t,min_y,center_y,max_beam_strain,broken_beams"
    );
    let csv = run["csv"].as_str().unwrap();
    assert!(csv.starts_with("t,min_y,center_y,max_beam_strain,broken_beams\n"));
    assert!(run["final"]["center_y"].as_f64().unwrap().is_finite());
}

#[test]
fn sim_run_refuses_a_huge_or_invalid_config() {
    let huge = err_message(
        "sim_run",
        json!({"builtin": "cube", "duration": 100000, "dt": 0.01}),
    );
    assert!(huge.contains("output steps"), "{huge}");

    let bad_dt = err_message("sim_run", json!({"builtin": "cube", "dt": -1.0}));
    assert!(bad_dt.contains("dt"), "{bad_dt}");

    let drop_on_body = err_message(
        "sim_run",
        json!({"spec": break_pull_spec(), "drop_height": 1.0, "duration": 0.01}),
    );
    assert!(drop_on_body.contains("builtin cube"), "{drop_on_body}");
}

#[test]
fn long_csv_is_hashed_and_not_inlined() {
    let run = ok(
        "sim_run",
        json!({"builtin": "cube", "duration": 40.0, "include_csv": true}),
    );
    assert_eq!(run["ok"], true);
    assert!(run["csv_bytes"].as_u64().unwrap() > 64 * 1024);
    assert_eq!(run["csv_omitted"], true);
    assert!(run.get("csv").is_none());
    assert_eq!(run["csv_sha256"].as_str().unwrap().len(), 64);
}

#[test]
fn compare_runs_exact_and_with_tolerance() {
    let cfg = Config {
        duration: 0.05,
        ..Default::default()
    };
    let (samples, result) = run_checked(&cfg);
    result.unwrap();
    let left = to_csv(&samples);
    let same = ok(
        "compare_runs",
        json!({"left": {"csv": left}, "right": {"csv": left}}),
    );
    assert_eq!(same["verdict"], "pass");
    assert_eq!(same["identical_text"], true);

    let mut shifted = samples.clone();
    shifted[1].center_y += 1e-4;
    let right = to_csv(&shifted);
    let exact = ok(
        "compare_runs",
        json!({"left": {"csv": left}, "right": {"csv": right}}),
    );
    assert_eq!(exact["verdict"], "fail");
    assert_eq!(exact["identical_text"], false);

    let loose = ok(
        "compare_runs",
        json!({
            "left": {"csv": left},
            "right": {"csv": right},
            "tolerances": {"min_y": 0.0, "center_y": 1.0e-3, "max_beam_strain": 0.0}
        }),
    );
    assert_eq!(loose["verdict"], "pass", "{loose}");

    let tight = ok(
        "compare_runs",
        json!({
            "left": {"csv": left},
            "right": {"csv": right},
            "tolerances": {"min_y": 0.0, "center_y": 1.0e-6, "max_beam_strain": 0.0}
        }),
    );
    assert_eq!(tight["verdict"], "fail");
    assert!(tight["reason"].as_str().unwrap().contains("center_y"));
}

#[test]
fn compare_reference_is_unjudged_without_margins_and_fails_a_shift() {
    let unjudged = ok(
        "compare_reference",
        json!({
            "sim": {"dt": 0.01, "accel": ramp(0.0)},
            "reference": "validation/test-a.pulse.csv",
            "resample_dt": 0.01
        }),
    );
    // The ramp and the NHTSA file are not on one time base, so resample. The verdict
    // must still be unjudged: this call sent no margins.
    assert_eq!(unjudged["verdict"], "unjudged");
    assert_eq!(unjudged["margin_source"], "none");
    assert_eq!(unjudged["filter"], "none");
    assert!(unjudged["metrics"][0].get("ok").is_none());

    let same = ok(
        "compare_reference",
        json!({
            "sim": {"dt": 0.01, "accel": ramp(0.0)},
            "reference": "validation/test-a.pulse.csv",
            "resample_dt": 0.01,
            "margins": {"dv": 1.0e-9}
        }),
    );
    // A ramp is not the Accent pulse. A tiny margin fails. The number 1e-9 is this
    // test's input, not a Stage 6 margin.
    assert_eq!(same["verdict"], "fail");
    assert_eq!(same["failed"], "dv_mps");
    assert_eq!(same["margin_source"], "request");
}

#[test]
fn compare_reference_scores_the_real_accent_file_against_itself() {
    let pulse =
        crash_sim::reference::load_pulse(root().join("validation/test-a.pulse.csv")).unwrap();
    let scored = ok(
        "compare_reference",
        json!({
            "sim": {"path": "validation/test-a.pulse.csv"},
            "reference": "validation/test-a.pulse.csv",
            "duration_threshold": 10.0,
            "margins": {"dv": 0.01, "peak": 0.01, "peak_time_s": 0.01, "duration": 0.01, "olc": 0.01},
            "resample_dt": pulse.dt
        }),
    );
    assert_eq!(scored["verdict"], "pass", "{scored}");
    assert_eq!(scored["filter"], "none");
    assert_eq!(scored["reference_meta"]["test"], "7504");
    assert_eq!(scored["static_crush_scored"], false);
    assert_eq!(scored["reference_meta"]["static_crush_m"], 0.3508);
    for metric in scored["metrics"].as_array().unwrap() {
        assert_eq!(metric["error"], 0.0, "{metric}");
        assert_eq!(metric["ok"], true, "{metric}");
    }
}

#[test]
fn identical_synthetic_pulse_passes_a_caller_margin() {
    let message = err_message(
        "compare_reference",
        json!({
            "sim": {"dt": 0.01, "accel": ramp(0.0)},
            "reference": "validation/test-a.pulse.csv"
        }),
    );
    assert!(message.contains("resample_dt"), "{message}");

    struct TempDirGuard(PathBuf);
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let dir = std::env::temp_dir().join(format!("crash-sim-agent-pulse-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let guard = TempDirGuard(dir);

    let mut accel = String::from("t_s,accel_mps2\n");
    for (i, sample) in ramp(0.0).iter().enumerate() {
        accel.push_str(&format!("{:.4},{sample}\n", i as f64 * 0.01));
    }
    let rel = "ramp.pulse.csv";
    let pulse_path = guard.0.join(rel);
    std::fs::write(&pulse_path, &accel).unwrap();
    let scored = agent::call(
        "compare_reference",
        &json!({
            "sim": {"path": rel},
            "reference": rel,
            "margins": {"dv": 0.01, "peak": 0.01}
        }),
        &guard.0,
    )
    .unwrap_or_else(|err| panic!("compare_reference failed: {err}"));
    assert_eq!(scored["verdict"].as_str(), Some("pass"), "{scored}");
    assert_eq!(scored["metrics"][0]["error"].as_f64(), Some(0.0));
}

#[test]
fn json_rpc_echoes_the_id_and_mcp_lists_the_tools() {
    let mut session = Session::default();
    let line = agent::reply(
        r#"{"jsonrpc":"2.0","id":"cube","method":"scenario_describe","params":{"builtin":"cube"}}"#,
        root(),
        Mode::Rpc,
        &mut session,
    )
    .unwrap();
    let value: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(value["id"], "cube");
    assert_eq!(value["result"]["nodes"], 8);
    assert!(value.get("error").is_none());

    let missing = agent::reply(
        r#"{"jsonrpc":"2.0","id":2,"method":"nope","params":{}}"#,
        root(),
        Mode::Rpc,
        &mut session,
    )
    .unwrap();
    let value: Value = serde_json::from_str(&missing).unwrap();
    assert_eq!(value["error"]["code"], -32601);

    let mut mcp = Session::default();
    let early = agent::reply(
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        root(),
        Mode::Mcp,
        &mut mcp,
    )
    .unwrap();
    let early: Value = serde_json::from_str(&early).unwrap();
    assert!(early["error"]["message"]
        .as_str()
        .unwrap()
        .contains("initialize"));

    let init = agent::reply(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"0"}}}"#,
        root(),
        Mode::Mcp,
        &mut mcp,
    )
    .unwrap();
    let init: Value = serde_json::from_str(&init).unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "crash-sim");

    assert!(agent::reply(
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        root(),
        Mode::Mcp,
        &mut mcp,
    )
    .is_none());

    let listed = agent::reply(
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#,
        root(),
        Mode::Mcp,
        &mut mcp,
    )
    .unwrap();
    let listed: Value = serde_json::from_str(&listed).unwrap();
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "scenario_describe",
            "sim_run",
            "results_read",
            "compare_reference",
            "compare_runs"
        ]
    );
    assert!(listed["result"]["tools"][0].get("outputSchema").is_some());

    let called = agent::reply(
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"scenario_describe","arguments":{"builtin":"cube"}}}"#,
        root(),
        Mode::Mcp,
        &mut mcp,
    )
    .unwrap();
    let called: Value = serde_json::from_str(&called).unwrap();
    assert_eq!(called["result"]["isError"], false);
    assert_eq!(called["result"]["structuredContent"]["nodes"], 8);
    let text: Value =
        serde_json::from_str(called["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(text["beams"], 28);
}

fn run_agent(args: &[&str], stdin: &str) -> std::process::Output {
    let mut child = Command::new(crash_sim_bin())
        .args(args)
        .current_dir(root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn cli_answers_one_line_and_rejects_a_bad_flag() {
    let output = run_agent(
        &["agent"],
        "{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"scenario_describe\",\"params\":{\"builtin\":\"cube\"}}\n",
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "{stdout}");
    let value: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(value["id"], 7);
    assert_eq!(value["result"]["nodes"], 8);

    let help = run_agent(&["agent", "--help"], "");
    assert_eq!(help.status.code(), Some(0));
    assert!(help.stdout.is_empty());
    assert!(String::from_utf8_lossy(&help.stderr).contains("scenario_describe"));

    let bad = run_agent(&["agent", "--nope"], "");
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn resample_dt_refuses_tiny_zero_and_negative_without_stopping() {
    for (dt, needle) in [
        ("1e-300", "the limit is 50000"),
        ("0", "finite and > 0"),
        ("-1", "finite and > 0"),
    ] {
        let message = err_message(
            "compare_reference",
            json!({
                "sim": {"path": "validation/test-a.pulse.csv"},
                "reference": "validation/test-a.pulse.csv",
                "resample_dt": serde_json::from_str::<Value>(dt).unwrap()
            }),
        );
        assert!(message.contains(needle), "dt {dt}: {message}");
    }

    // The reviewer's input: a finite tiny step must be a JSON-RPC error, then the next line still runs.
    let output = run_agent(
        &["agent"],
        concat!(
            r#"{"jsonrpc":"2.0","id":1,"method":"compare_reference","params":{"sim":{"path":"validation/test-a.pulse.csv"},"reference":"validation/test-a.pulse.csv","resample_dt":1e-300}}"#,
            "\n",
            r#"{"jsonrpc":"2.0","id":2,"method":"scenario_describe","params":{"builtin":"cube"}}"#,
            "\n",
        ),
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    let first: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(first["id"], 1);
    assert!(
        first["error"]["message"]
            .as_str()
            .unwrap()
            .contains("the limit is 50000"),
        "{first}"
    );
    let second: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(second["id"], 2);
    assert_eq!(second["result"]["nodes"], 8);
}

#[test]
fn cli_skips_a_blank_line_and_rejects_an_overlong_line() {
    let output = run_agent(
        &["agent"],
        "\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"scenario_describe\",\"params\":{\"builtin\":\"cube\"}}\n",
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8(output.stdout).unwrap().lines().count(), 1);

    let mut stdin = vec![b'x'; agent::MAX_LINE_BYTES + 1];
    stdin.push(b'\n');
    stdin.extend_from_slice(
        b"{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"scenario_describe\",\"params\":{\"builtin\":\"cube\"}}\n",
    );
    let mut child = Command::new(crash_sim_bin())
        .arg("agent")
        .current_dir(root())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&stdin).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8(output.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    let first: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(first["error"]["code"], -32700);
    let second: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!(second["id"], 9);
    assert_eq!(second["result"]["nodes"], 8);
}
