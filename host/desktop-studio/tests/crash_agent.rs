//! The agent session: describe, run, read, compare. These call the library and the binary.
//! They do not set or read the Stage 6 margin constants.

use desktop_studio::crash_agent::{
    self as agent,
    json_compat::{json, parse_json, to_json_compact, JsonValue as Value},
    Mode, Session,
};
use crash_sim::{run_checked, to_csv, Config};

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn jstr(v: &Value) -> String {
    to_json_compact(v).unwrap_or_else(|_| format!("{v:?}"))
}

fn key<'a>(v: &'a Value, k: &str) -> &'a Value {
    v.get(k)
        .unwrap_or_else(|| panic!("missing key `{k}` in {}", jstr(v)))
}

fn idx<'a>(v: &'a Value, i: usize) -> &'a Value {
    v.as_array()
        .and_then(|a| a.get(i))
        .unwrap_or_else(|| panic!("missing index {i} in {}", jstr(v)))
}

fn as_num(v: &Value) -> f64 {
    v.as_f64()
        .unwrap_or_else(|| panic!("expected number in {}", jstr(v)))
}

fn crash_sim_bin() -> PathBuf {
    if let Some(path) = std::env::var_os("CARGO_BIN_EXE_crash-race-cli") {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().expect("current_exe of the test executable");
    let name = format!("crash-race-cli{}", std::env::consts::EXE_SUFFIX);
    let dir = exe
        .parent()
        .and_then(|parent| parent.parent())
        .expect("the test executable has a grandparent folder");
    let bin = dir.join(name);
    assert!(bin.is_file(), "no crash-sim binary at {}", bin.display());
    bin
}

fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../domains/physics/crash-sim"))
}

fn call(method: &str, params: Value) -> Result<Value, desktop_studio::crash_agent::AgentError> {
    agent::call(method, &params, root())
}

fn ok(method: &str, params: Value) -> Value {
    call(method, params).unwrap_or_else(|err| panic!("{method} failed: {err}"))
}

fn err_message(method: &str, params: Value) -> String {
    match call(method, params) {
        Ok(value) => panic!("{method} unexpectedly succeeded: {}", jstr(&value)),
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
    assert_eq!(key(&described, "canonical_bsn").as_str(), Some(file.as_str()));
    assert_eq!(key(&described, "nodes").as_u64(), Some(2));
    assert_eq!(key(&described, "beams").as_u64(), Some(1));
    assert_eq!(as_num(key(&described, "mass_kg")), 2.0);
    assert_eq!(key(&described, "header").as_str(), Some("bsn 1"));
    assert_eq!(key(&described, "source").as_str(), Some("spec"));
    assert_eq!(key(&described, "input_sha256"), key(&described, "canonical_sha256"));
}

#[test]
fn describe_builtin_cube_and_cube_file() {
    let cube = ok("scenario_describe", json!({"builtin": "cube"}));
    assert_eq!(key(&cube, "nodes").as_u64(), Some(8));
    assert_eq!(key(&cube, "beams").as_u64(), Some(28));
    assert_eq!(as_num(key(&cube, "mass_kg")), 8.0);
    assert_eq!(key(&cube, "wheels").as_u64(), Some(0));
    assert!(cube.get("canonical_bsn").is_none());

    let file = ok("scenario_describe", json!({"path": "scenarios/cube.bsn"}));
    assert_eq!(key(&file, "nodes").as_u64(), Some(8));
    assert_eq!(key(&file, "beams").as_u64(), Some(28));
    assert_eq!(key(&file, "source").as_str(), Some("path"));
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
    assert_eq!(key(&car, "wheels").as_u64(), Some(4));
    assert!(key(&car, "nodes").as_u64().unwrap() > 0);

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
    assert_eq!(key(&run, "ok").as_bool(), Some(true));
    assert_eq!(key(&run, "solver").as_str(), Some("symplectic-euler"));
    assert_eq!(key(&run, "finished").as_bool(), Some(true));
    assert_eq!(
        key(&run, "header").as_str(),
        Some("t,min_y,center_y,max_beam_strain")
    );
    assert_eq!(key(&run, "csv").as_str(), Some(expected.as_str()));
    assert_eq!(key(&run, "rows").as_usize(), Some(samples.len()));
    assert_eq!(key(&run, "csv_sha256").as_str().unwrap().len(), 64);

    let again = ok(
        "sim_run",
        json!({"builtin": "cube", "duration": 0.05, "include_csv": true}),
    );
    assert_eq!(key(&run, "csv_sha256"), key(&again, "csv_sha256"));

    let read = ok("results_read", json!({"csv": expected}));
    assert_eq!(key(&read, "csv_sha256"), key(&run, "csv_sha256"));
    assert_eq!(key(&read, "rows"), key(&run, "rows"));
    assert_eq!(key(&read, "first_contact_known").as_bool(), Some(false));
    let raw = as_num(key(key(&run, "final"), "center_y"));
    let parsed = as_num(key(key(&read, "final"), "center_y"));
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
    assert_eq!(key(&run, "ok").as_bool(), Some(true));
    assert_eq!(key(&run, "source").as_str(), Some("spec"));
    assert_eq!(
        key(&run, "header").as_str(),
        Some("t,min_y,center_y,max_beam_strain,broken_beams")
    );
    let csv = key(&run, "csv").as_str().unwrap();
    assert!(csv.starts_with("t,min_y,center_y,max_beam_strain,broken_beams\n"));
    assert!(as_num(key(key(&run, "final"), "center_y")).is_finite());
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
    assert_eq!(key(&run, "ok").as_bool(), Some(true));
    assert!(key(&run, "csv_bytes").as_u64().unwrap() > 64 * 1024);
    assert_eq!(key(&run, "csv_omitted").as_bool(), Some(true));
    assert!(run.get("csv").is_none());
    assert_eq!(key(&run, "csv_sha256").as_str().unwrap().len(), 64);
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
        json!({"left": {"csv": left.as_str()}, "right": {"csv": left.as_str()}}),
    );
    assert_eq!(key(&same, "verdict").as_str(), Some("pass"));
    assert_eq!(key(&same, "identical_text").as_bool(), Some(true));

    let mut shifted = samples.clone();
    shifted[1].center_y += 1e-4;
    let right = to_csv(&shifted);
    let exact = ok(
        "compare_runs",
        json!({"left": {"csv": left.as_str()}, "right": {"csv": right.as_str()}}),
    );
    assert_eq!(key(&exact, "verdict").as_str(), Some("fail"));
    assert_eq!(key(&exact, "identical_text").as_bool(), Some(false));

    let loose = ok(
        "compare_runs",
        json!({
            "left": {"csv": left.as_str()},
            "right": {"csv": right.as_str()},
            "tolerances": {"min_y": 0.0, "center_y": 1.0e-3, "max_beam_strain": 0.0}
        }),
    );
    assert_eq!(key(&loose, "verdict").as_str(), Some("pass"), "{}", jstr(&loose));

    let tight = ok(
        "compare_runs",
        json!({
            "left": {"csv": left.as_str()},
            "right": {"csv": right.as_str()},
            "tolerances": {"min_y": 0.0, "center_y": 1.0e-6, "max_beam_strain": 0.0}
        }),
    );
    assert_eq!(key(&tight, "verdict").as_str(), Some("fail"));
    assert!(key(&tight, "reason").as_str().unwrap().contains("center_y"));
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
    assert_eq!(key(&unjudged, "verdict").as_str(), Some("unjudged"));
    assert_eq!(key(&unjudged, "margin_source").as_str(), Some("none"));
    assert_eq!(key(&unjudged, "filter").as_str(), Some("none"));
    assert!(idx(key(&unjudged, "metrics"), 0).get("ok").is_none());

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
    assert_eq!(key(&same, "verdict").as_str(), Some("fail"));
    assert_eq!(key(&same, "failed").as_str(), Some("dv_mps"));
    assert_eq!(key(&same, "margin_source").as_str(), Some("request"));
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
    assert_eq!(key(&scored, "verdict").as_str(), Some("pass"), "{}", jstr(&scored));
    assert_eq!(key(&scored, "filter").as_str(), Some("none"));
    assert_eq!(
        key(key(&scored, "reference_meta"), "test").as_str(),
        Some("7504")
    );
    assert_eq!(key(&scored, "static_crush_scored").as_bool(), Some(false));
    assert_eq!(
        as_num(key(key(&scored, "reference_meta"), "static_crush_m")),
        0.3508
    );
    for metric in key(&scored, "metrics").as_array().unwrap() {
        assert_eq!(as_num(key(metric, "error")), 0.0, "{}", jstr(metric));
        assert_eq!(key(metric, "ok").as_bool(), Some(true), "{}", jstr(metric));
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
    assert_eq!(
        key(&scored, "verdict").as_str(),
        Some("pass"),
        "{}",
        jstr(&scored)
    );
    assert_eq!(
        as_num(key(idx(key(&scored, "metrics"), 0), "error")),
        0.0
    );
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
    let value = parse_json(&line).unwrap();
    assert_eq!(key(&value, "id").as_str(), Some("cube"));
    assert_eq!(key(key(&value, "result"), "nodes").as_u64(), Some(8));
    assert!(value.get("error").is_none());

    let missing = agent::reply(
        r#"{"jsonrpc":"2.0","id":2,"method":"nope","params":{}}"#,
        root(),
        Mode::Rpc,
        &mut session,
    )
    .unwrap();
    let value = parse_json(&missing).unwrap();
    assert_eq!(key(key(&value, "error"), "code").as_i64(), Some(-32601));

    let mut mcp = Session::default();
    let early = agent::reply(
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        root(),
        Mode::Mcp,
        &mut mcp,
    )
    .unwrap();
    let early = parse_json(&early).unwrap();
    assert!(key(key(&early, "error"), "message")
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
    let init = parse_json(&init).unwrap();
    assert_eq!(
        key(key(&init, "result"), "protocolVersion").as_str(),
        Some("2025-06-18")
    );
    assert_eq!(
        key(key(key(&init, "result"), "serverInfo"), "name").as_str(),
        Some("crash-sim")
    );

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
    let listed = parse_json(&listed).unwrap();
    let names: Vec<&str> = key(key(&listed, "result"), "tools")
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| key(tool, "name").as_str().unwrap())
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
    assert!(idx(key(key(&listed, "result"), "tools"), 0)
        .get("outputSchema")
        .is_some());

    let called = agent::reply(
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"scenario_describe","arguments":{"builtin":"cube"}}}"#,
        root(),
        Mode::Mcp,
        &mut mcp,
    )
    .unwrap();
    let called = parse_json(&called).unwrap();
    assert_eq!(
        key(key(&called, "result"), "isError").as_bool(),
        Some(false)
    );
    assert_eq!(
        key(key(key(&called, "result"), "structuredContent"), "nodes").as_u64(),
        Some(8)
    );
    let text = parse_json(
        key(idx(key(key(&called, "result"), "content"), 0), "text")
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(key(&text, "beams").as_u64(), Some(28));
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
    let value = parse_json(lines[0]).unwrap();
    assert_eq!(key(&value, "id").as_u64(), Some(7));
    assert_eq!(key(key(&value, "result"), "nodes").as_u64(), Some(8));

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
                "resample_dt": parse_json(dt).unwrap()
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
    let first = parse_json(lines[0]).unwrap();
    assert_eq!(key(&first, "id").as_u64(), Some(1));
    assert!(
        key(key(&first, "error"), "message")
            .as_str()
            .unwrap()
            .contains("the limit is 50000"),
        "{}",
        jstr(&first)
    );
    let second = parse_json(lines[1]).unwrap();
    assert_eq!(key(&second, "id").as_u64(), Some(2));
    assert_eq!(key(key(&second, "result"), "nodes").as_u64(), Some(8));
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
    let first = parse_json(lines[0]).unwrap();
    assert_eq!(key(key(&first, "error"), "code").as_i64(), Some(-32700));
    let second = parse_json(lines[1]).unwrap();
    assert_eq!(key(&second, "id").as_u64(), Some(9));
    assert_eq!(key(key(&second, "result"), "nodes").as_u64(), Some(8));
}
