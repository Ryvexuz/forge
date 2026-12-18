//! Fake-adapter integration tests for GAP12-03 on [`RustDebugSession`]:
//! scratch-dir RAII cleanup, advanced source/function breakpoints, capability gating,
//! and `set_variable` semantics. Runs without requiring an external `lldb-dap` binary.

// The fake-adapter shebang script (chmod 0755) and ELF `sample_bin` fixture are Unix-specific.
#![cfg(unix)]

use std::collections::BTreeSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use debugger_profiler::{
    DAP_MAX_ARGUMENT_BYTES, DapFunctionBreakpoint, DapSourceBreakpoint, DebugState, JsonValue,
    LldbDapError, RustDebugSession, parse_json,
};

const WAIT: Duration = Duration::from_secs(5);

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);
/// Serializes directory-snapshot spawn-failure assertions against sibling tests sharing this PID.
static SCRATCH_LOCK: RwLock<()> = RwLock::new(());

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "broadsword_rust_debug_adv_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&path).expect("create unique temp directory");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn scratch_base() -> PathBuf {
    foundation::native::resolve_scratch_dir(Some(Path::new(env!("CARGO_MANIFEST_DIR"))))
}

fn my_scratch_dirs() -> BTreeSet<PathBuf> {
    let prefix = format!("rust-debug-{}-", std::process::id());
    let base = scratch_base();
    let Ok(entries) = fs::read_dir(&base) else {
        return BTreeSet::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix))
        })
        .collect()
}

fn resolve_python3() -> PathBuf {
    for candidate in ["/usr/bin/python3", "/bin/python3"] {
        let path = PathBuf::from(candidate);
        if path.is_file() {
            return path;
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("python3");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    panic!("python3 interpreter not found for fake DAP adapter");
}

fn json_str(value: &str) -> String {
    format!("\"{}\"", foundation::json::escape_json_string(value))
}

fn write_fixture_files(dir: &Path) -> (PathBuf, PathBuf) {
    let source = dir.join("sample.rs");
    let program = dir.join("sample_bin");
    fs::write(
        &source,
        "fn helper(x: i32) -> i32 {\n    let y = x + 1;\n    y\n}\nfn main() {\n    let _ = helper(10);\n}\n",
    )
    .expect("write fixture source");
    fs::write(&program, b"\x7fELF\x02\x01\x01\x00dummy-elf-fixture")
        .expect("write fixture executable");
    // Ensure source mtime <= program mtime regardless of filesystem clock granularity.
    let now = SystemTime::now();
    let older = now - Duration::from_secs(2);
    fs::File::options()
        .write(true)
        .open(&source)
        .expect("open source for mtime")
        .set_modified(older)
        .expect("set source mtime");
    fs::File::options()
        .write(true)
        .open(&program)
        .expect("open program for mtime")
        .set_modified(now)
        .expect("set program mtime");
    (program, source)
}

fn canonical_path_str(path: &Path) -> String {
    path.canonicalize()
        .expect("canonicalize path")
        .to_string_lossy()
        .into_owned()
}

struct FakeAdapter {
    exe: PathBuf,
    log: PathBuf,
}

impl FakeAdapter {
    fn write(dir: &Path, config_json: &str) -> Self {
        let python = resolve_python3();
        let python_str = python.to_str().expect("UTF-8 python3 path");
        assert!(
            !python_str.contains([' ', '\n', '\r']),
            "python3 path unsafe for shebang: {python_str}"
        );
        let config_path = dir.join("adapter_config.json");
        let log_path = dir.join("adapter_log.jsonl");
        let exe_path = dir.join("fake_dap_adapter.py");
        fs::write(&config_path, config_json).expect("write adapter config");
        let script = FAKE_ADAPTER_SCRIPT
            .replace("__SHEBANG__", python_str)
            .replace("__CONFIG_PATH__", &json_str(&config_path.to_string_lossy()))
            .replace("__LOG_PATH__", &json_str(&log_path.to_string_lossy()));
        fs::write(&exe_path, script).expect("write fake adapter script");
        let mut perms = fs::metadata(&exe_path).expect("stat script").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&exe_path, perms).expect("chmod +x fake adapter");
        Self {
            exe: exe_path,
            log: log_path,
        }
    }

    fn events(&self) -> Vec<JsonValue> {
        let raw = fs::read_to_string(&self.log).unwrap_or_default();
        raw.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| parse_json(line).unwrap_or_else(|e| panic!("bad log json `{line}`: {e}")))
            .collect()
    }

    fn startup_cwd(&self) -> PathBuf {
        let events = self.events();
        let startup = events
            .iter()
            .find(|ev| ev.get("event").and_then(JsonValue::as_str) == Some("startup"))
            .unwrap_or_else(|| panic!("missing startup event in log: {events:?}"));
        PathBuf::from(
            startup
                .get("cwd")
                .and_then(JsonValue::as_str)
                .expect("startup cwd"),
        )
    }

    fn request_events(&self, command: &str) -> Vec<JsonValue> {
        self.events()
            .into_iter()
            .filter(|ev| {
                ev.get("event").and_then(JsonValue::as_str) == Some("request")
                    && ev.get("command").and_then(JsonValue::as_str) == Some(command)
            })
            .collect()
    }
}

const FAKE_ADAPTER_SCRIPT: &str = r#"#!__SHEBANG__
import json
import os
import sys

CONFIG_PATH = __CONFIG_PATH__
LOG_PATH = __LOG_PATH__

with open(CONFIG_PATH, "r", encoding="utf-8") as f:
    CFG = json.load(f)

seq = 1

def log(entry):
    with open(LOG_PATH, "a", encoding="utf-8") as lf:
        lf.write(json.dumps(entry) + "\n")
        lf.flush()

def send(obj):
    global seq
    obj["seq"] = seq
    seq += 1
    body = json.dumps(obj).encode("utf-8")
    header = f"Content-Length: {len(body)}\r\n\r\n".encode("ascii")
    sys.stdout.buffer.write(header + body)
    sys.stdout.buffer.flush()

def respond(req, success=True, body=None, message=None):
    msg = {
        "type": "response",
        "request_seq": req["seq"],
        "success": success,
        "command": req["command"],
    }
    if body is not None:
        msg["body"] = body
    if message is not None:
        msg["message"] = message
    send(msg)

def event(name, body=None):
    msg = {"type": "event", "event": name}
    if body is not None:
        msg["body"] = body
    send(msg)

def read_msg():
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        k, _, v = line.decode("ascii").partition(":")
        headers[k.strip().lower()] = v.strip()
    length = int(headers["content-length"])
    payload = sys.stdin.buffer.read(length)
    if len(payload) != length:
        return None
    return json.loads(payload.decode("utf-8"))

log({
    "event": "startup",
    "cwd": os.getcwd(),
    "cwd_exists": os.path.isdir(os.getcwd()),
    "argv": sys.argv[1:],
})

pending_launch = None
next_bp_id = 100
next_fn_bp_id = 200
last_hit_ids = []
scopes_calls = 0
variables = {
    item["name"]: dict(item)
    for item in CFG.get("variables", [
        {"name": "x", "value": "10", "type": "i32", "variablesReference": 0},
        {"name": "y", "value": "11", "type": "i32", "variablesReference": 0},
    ])
}

while True:
    req = read_msg()
    if req is None:
        break
    cmd = req["command"]
    args = req.get("arguments") or {}
    log({
        "event": "request",
        "seq": req["seq"],
        "command": cmd,
        "arguments": args,
        "cwd": os.getcwd(),
        "cwd_exists": os.path.isdir(os.getcwd()),
    })

    if cmd == "initialize":
        if CFG.get("exit_on_initialize"):
            sys.exit(42)
        if CFG.get("fail_initialize"):
            respond(req, success=False, message=CFG["fail_initialize"])
            continue
        caps = CFG.get("capabilities", {
            "supportsConfigurationDoneRequest": True,
            "supportsConditionalBreakpoints": True,
            "supportsHitConditionalBreakpoints": True,
            "supportsLogPoints": True,
            "supportsFunctionBreakpoints": True,
            "supportsSetVariable": True,
        })
        respond(req, body=caps)
    elif cmd == "launch":
        if CFG.get("fail_launch"):
            respond(req, success=False, message=CFG["fail_launch"])
            continue
        pending_launch = req
        event("initialized")
    elif cmd == "setBreakpoints":
        src_path = args.get("source", {}).get("path", "")
        bps = []
        for bp in args.get("breakpoints", []):
            bp_id = next_bp_id
            next_bp_id += 1
            last_hit_ids.append(bp_id)
            bps.append({
                "id": bp_id,
                "verified": True,
                "line": bp["line"],
                "source": {"path": src_path},
            })
        respond(req, body={"breakpoints": bps})
    elif cmd == "setFunctionBreakpoints":
        bps = []
        for bp in args.get("breakpoints", []):
            bp_id = next_fn_bp_id
            next_fn_bp_id += 1
            last_hit_ids.append(bp_id)
            bps.append({
                "id": bp_id,
                "verified": True,
                "line": CFG.get("function_bp_line", 1),
            })
        respond(req, body={"breakpoints": bps})
    elif cmd == "configurationDone":
        respond(req, body={})
        if pending_launch is not None:
            respond(pending_launch, body={})
            pending_launch = None
        stop_ids = CFG.get("stop_hit_ids")
        if stop_ids is None:
            stop_ids = [last_hit_ids[0]] if last_hit_ids else []
        event("stopped", {
            "reason": "breakpoint",
            "threadId": 1,
            "hitBreakpointIds": stop_ids,
        })
    elif cmd == "stackTrace":
        frames = CFG.get("frames", [])
        respond(req, body={"stackFrames": frames, "totalFrames": len(frames)})
    elif cmd == "scopes":
        scopes_calls += 1
        if CFG.get("drop_locals_after_first_scope") and scopes_calls > 1:
            scopes = [
                {
                    "name": "Registers",
                    "presentationHint": "registers",
                    "variablesReference": 77,
                    "expensive": False,
                }
            ]
        else:
            scopes = CFG.get("scopes", [
                {
                    "name": "Locals",
                    "presentationHint": "locals",
                    "variablesReference": 42,
                    "expensive": False,
                }
            ])
        respond(req, body={"scopes": scopes})
    elif cmd == "variables":
        respond(req, body={"variables": list(variables.values())})
    elif cmd == "setVariable":
        if CFG.get("fail_set_variable"):
            respond(req, success=False, message=CFG["fail_set_variable"])
            continue
        name = args.get("name")
        value = args.get("value")
        if name not in variables:
            respond(req, success=False, message=f"variable not found: {name}")
            continue
        variables[name]["value"] = value
        resp_body = {
            "value": value,
            "variablesReference": int(CFG.get("set_variable_ref", 0)),
        }
        if "type" in variables[name]:
            resp_body["type"] = variables[name]["type"]
        respond(req, body=resp_body)
    elif cmd == "evaluate":
        expr = args.get("expression", "")
        if expr in variables:
            respond(req, body={
                "result": variables[expr]["value"],
                "type": variables[expr].get("type", "i32"),
                "variablesReference": 0,
            })
        else:
            respond(req, success=False, message=f"unknown expression: {expr}")
    elif cmd == "continue":
        respond(req, body={"allThreadsContinued": True})
        event("exited", {"exitCode": int(CFG.get("exit_code", 0))})
        event("terminated")
    elif cmd == "disconnect":
        if CFG.get("fail_disconnect"):
            respond(req, success=False, message=CFG["fail_disconnect"])
        else:
            respond(req, body={})
        break
    else:
        respond(req, success=False, message=f"unsupported command: {cmd}")
"#;

fn default_frames_json(source_path: &str, line: u32) -> String {
    format!(
        r#"[{{"id":1,"name":"sample::helper","line":{line},"column":1,"source":{{"name":"sample.rs","path":{}}}}},{{"id":2,"name":"sample::main","line":6,"column":1,"source":{{"name":"sample.rs","path":{}}}}}]"#,
        json_str(source_path),
        json_str(source_path),
    )
}

#[test]
fn scratch_dir_cleaned_on_missing_and_non_executable_adapter_spawn_failure() {
    let _exclusive = SCRATCH_LOCK.write().expect("scratch write lock");
    let tmp = TempDirGuard::new("spawn_fail");
    let (program, source) = write_fixture_files(tmp.path());
    let before = my_scratch_dirs();

    let missing = tmp.path().join("does_not_exist_adapter");
    let err = RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
        &program,
        &[(&source, &[DapSourceBreakpoint::at_line(2)])],
        &[],
        &missing,
        WAIT,
    )
    .err()
    .expect("missing adapter must fail");
    assert!(
        matches!(err, LldbDapError::ExecutableNotFound(ref p) if p == &missing),
        "expected ExecutableNotFound, got {err:?}"
    );
    assert_eq!(
        my_scratch_dirs(),
        before,
        "missing adapter must not leave scratch dir"
    );

    // Existing regular file without execute permission passes `is_file()` and fails `Command::spawn()`.
    let non_exec = tmp.path().join("not_executable_adapter");
    fs::write(&non_exec, b"#!/usr/bin/python3\n").expect("write non-exec file");
    let mut perms = fs::metadata(&non_exec)
        .expect("stat non-exec")
        .permissions();
    perms.set_mode(0o644);
    fs::set_permissions(&non_exec, perms).expect("chmod 0644");
    let err = RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
        &program,
        &[(&source, &[DapSourceBreakpoint::at_line(2)])],
        &[],
        &non_exec,
        WAIT,
    )
    .err()
    .expect("non-executable adapter must fail spawn");
    assert!(
        matches!(err, LldbDapError::Io(_)),
        "expected Io spawn error, got {err:?}"
    );
    assert_eq!(
        my_scratch_dirs(),
        before,
        "RAII ScratchDirGuard must remove scratch dir on Command::spawn() failure"
    );
}

#[test]
fn scratch_dir_cleaned_on_initialize_and_launch_failures() {
    let _shared = SCRATCH_LOCK.read().expect("scratch read lock");

    // 1. initialize returns success=false
    {
        let tmp = TempDirGuard::new("init_err");
        let (program, source) = write_fixture_files(tmp.path());
        let adapter = FakeAdapter::write(tmp.path(), r#"{"fail_initialize":"init boom"}"#);
        let err = RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
            &program,
            &[(&source, &[DapSourceBreakpoint::at_line(2)])],
            &[],
            &adapter.exe,
            WAIT,
        )
        .err()
        .expect("init failure must error");
        assert!(
            matches!(err, LldbDapError::AdapterError { ref command, ref message }
                if command == "initialize" && message.contains("init boom")),
            "unexpected error: {err:?}"
        );
        let scratch = adapter.startup_cwd();
        assert!(
            !scratch.exists(),
            "scratch dir leaked after initialize error: {}",
            scratch.display()
        );
    }

    // 2. adapter exits during initialize (EOF)
    {
        let tmp = TempDirGuard::new("init_exit");
        let (program, source) = write_fixture_files(tmp.path());
        let adapter = FakeAdapter::write(tmp.path(), r#"{"exit_on_initialize":true}"#);
        let err = RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
            &program,
            &[(&source, &[DapSourceBreakpoint::at_line(2)])],
            &[],
            &adapter.exe,
            WAIT,
        )
        .err()
        .expect("adapter exit during initialize must error");
        assert!(
            matches!(
                err,
                LldbDapError::ProcessExited {
                    status: Some(42),
                    ..
                }
            ),
            "unexpected error: {err:?}"
        );
        let scratch = adapter.startup_cwd();
        assert!(
            !scratch.exists(),
            "scratch dir leaked after initialize exit: {}",
            scratch.display()
        );
    }

    // 3. launch returns success=false
    {
        let tmp = TempDirGuard::new("launch_err");
        let (program, source) = write_fixture_files(tmp.path());
        let adapter = FakeAdapter::write(tmp.path(), r#"{"fail_launch":"launch boom"}"#);
        let err = RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
            &program,
            &[(&source, &[DapSourceBreakpoint::at_line(2)])],
            &[],
            &adapter.exe,
            WAIT,
        )
        .err()
        .expect("launch failure must error");
        assert!(
            matches!(err, LldbDapError::AdapterError { ref command, ref message }
                if command == "launch" && message.contains("launch boom")),
            "unexpected error: {err:?}"
        );
        let scratch = adapter.startup_cwd();
        assert!(
            !scratch.exists(),
            "scratch dir leaked after launch error: {}",
            scratch.display()
        );
    }
}

#[test]
fn scratch_dir_removed_after_disconnect_on_close_and_on_drop() {
    let _shared = SCRATCH_LOCK.read().expect("scratch read lock");

    // close() removes scratch dir AFTER disconnect(true); repeated close() + Drop do not panic.
    {
        let tmp = TempDirGuard::new("close_order");
        let (program, source) = write_fixture_files(tmp.path());
        let src_str = canonical_path_str(&source);
        let cfg = format!(r#"{{"frames":{}}}"#, default_frames_json(&src_str, 2));
        let adapter = FakeAdapter::write(tmp.path(), &cfg);

        let mut session =
            RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
                &program,
                &[(&source, &[DapSourceBreakpoint::at_line(2)])],
                &[],
                &adapter.exe,
                WAIT,
            )
            .expect("launch session");
        let scratch = session
            .scratch_dir()
            .expect("active session exposes scratch_dir")
            .to_path_buf();
        assert!(scratch.is_dir(), "scratch dir must exist while active");
        assert_eq!(scratch, adapter.startup_cwd());

        session.close().expect("close session");
        assert_eq!(session.state(), &DebugState::Closed);
        assert_eq!(session.scratch_dir(), None);
        assert!(
            !scratch.exists(),
            "scratch dir must be removed by close(): {}",
            scratch.display()
        );

        let disconnects = adapter.request_events("disconnect");
        assert_eq!(disconnects.len(), 1, "expected exactly one disconnect");
        assert_eq!(
            disconnects[0]
                .get("arguments")
                .and_then(|a| a.get("terminateDebuggee"))
                .and_then(JsonValue::as_bool),
            Some(true),
            "disconnect must send terminateDebuggee=true"
        );
        assert_eq!(
            disconnects[0]
                .get("cwd_exists")
                .and_then(JsonValue::as_bool),
            Some(true),
            "scratch dir must still exist when disconnect(true) runs"
        );

        // Idempotent close() followed by Drop must not panic or error.
        session.close().expect("idempotent second close");
        drop(session);
        assert!(!scratch.exists());
    }

    // close() still removes scratch dir even if disconnect returns an adapter error.
    {
        let tmp = TempDirGuard::new("close_err");
        let (program, source) = write_fixture_files(tmp.path());
        let src_str = canonical_path_str(&source);
        let cfg = format!(
            r#"{{"frames":{},"fail_disconnect":"disconnect boom"}}"#,
            default_frames_json(&src_str, 2)
        );
        let adapter = FakeAdapter::write(tmp.path(), &cfg);

        let mut session =
            RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
                &program,
                &[(&source, &[DapSourceBreakpoint::at_line(2)])],
                &[],
                &adapter.exe,
                WAIT,
            )
            .expect("launch session");
        let scratch = session.scratch_dir().expect("scratch_dir").to_path_buf();
        assert!(scratch.is_dir());

        let err = session
            .close()
            .expect_err("disconnect failure must surface");
        assert!(matches!(
            err,
            LldbDapError::AdapterError { ref command, .. } if command == "disconnect"
        ));
        assert_eq!(session.scratch_dir(), None);
        assert!(
            !scratch.exists(),
            "scratch dir must be removed even when disconnect errors"
        );
    }

    // Drop without close() removes scratch dir.
    {
        let tmp = TempDirGuard::new("drop_cleanup");
        let (program, source) = write_fixture_files(tmp.path());
        let src_str = canonical_path_str(&source);
        let cfg = format!(r#"{{"frames":{}}}"#, default_frames_json(&src_str, 2));
        let adapter = FakeAdapter::write(tmp.path(), &cfg);

        let session = RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
            &program,
            &[(&source, &[DapSourceBreakpoint::at_line(2)])],
            &[],
            &adapter.exe,
            WAIT,
        )
        .expect("launch session");
        let scratch = session.scratch_dir().expect("scratch_dir").to_path_buf();
        assert!(scratch.is_dir());

        drop(session);
        assert!(
            !scratch.exists(),
            "Drop must remove scratch dir when close() was not called: {}",
            scratch.display()
        );
        let disconnects = adapter.request_events("disconnect");
        assert_eq!(disconnects.len(), 1);
    }
}

#[test]
fn launch_sends_advanced_source_and_function_breakpoints_verbatim() {
    let _shared = SCRATCH_LOCK.read().expect("scratch read lock");
    let tmp = TempDirGuard::new("adv_bps");
    let (program, source) = write_fixture_files(tmp.path());
    let src_str = canonical_path_str(&source);
    let cfg = format!(r#"{{"frames":{}}}"#, default_frames_json(&src_str, 2));
    let adapter = FakeAdapter::write(tmp.path(), &cfg);

    let source_bps = [
        DapSourceBreakpoint {
            line: 2,
            column: Some(5),
            condition: Some("x == 10".into()),
            hit_condition: None,
            log_message: None,
        },
        DapSourceBreakpoint {
            line: 3,
            column: None,
            condition: None,
            hit_condition: Some("3".into()),
            log_message: None,
        },
        DapSourceBreakpoint {
            line: 6,
            column: None,
            condition: None,
            hit_condition: None,
            log_message: Some("seen={x}".into()),
        },
    ];
    let fn_bps = [
        DapFunctionBreakpoint {
            name: "sample::helper".into(),
            condition: Some("x > 0".into()),
            hit_condition: Some("2".into()),
        },
        DapFunctionBreakpoint::named("sample::main"),
    ];

    let mut session = RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
        &program,
        &[(&source, &source_bps)],
        &fn_bps,
        &adapter.exe,
        WAIT,
    )
    .expect("launch with advanced breakpoints");

    let set_bps = adapter.request_events("setBreakpoints");
    assert_eq!(set_bps.len(), 1);
    let args = set_bps[0].get("arguments").expect("setBreakpoints args");
    assert_eq!(
        args.get("source")
            .and_then(|s| s.get("path"))
            .and_then(JsonValue::as_str),
        Some(src_str.as_str())
    );
    let arr = args
        .get("breakpoints")
        .and_then(JsonValue::as_array)
        .expect("breakpoints array");
    assert_eq!(arr.len(), 3);
    assert_eq!(arr[0].get("line").and_then(JsonValue::as_u64), Some(2));
    assert_eq!(arr[0].get("column").and_then(JsonValue::as_u64), Some(5));
    assert_eq!(
        arr[0].get("condition").and_then(JsonValue::as_str),
        Some("x == 10")
    );
    assert_eq!(arr[1].get("line").and_then(JsonValue::as_u64), Some(3));
    assert_eq!(
        arr[1].get("hitCondition").and_then(JsonValue::as_str),
        Some("3")
    );
    assert_eq!(arr[2].get("line").and_then(JsonValue::as_u64), Some(6));
    assert_eq!(
        arr[2].get("logMessage").and_then(JsonValue::as_str),
        Some("seen={x}")
    );

    let set_fn_bps = adapter.request_events("setFunctionBreakpoints");
    assert_eq!(set_fn_bps.len(), 1);
    let fn_arr = set_fn_bps[0]
        .get("arguments")
        .and_then(|a| a.get("breakpoints"))
        .and_then(JsonValue::as_array)
        .expect("function breakpoints array");
    assert_eq!(fn_arr.len(), 2);
    assert_eq!(
        fn_arr[0].get("name").and_then(JsonValue::as_str),
        Some("sample::helper")
    );
    assert_eq!(
        fn_arr[0].get("condition").and_then(JsonValue::as_str),
        Some("x > 0")
    );
    assert_eq!(
        fn_arr[0].get("hitCondition").and_then(JsonValue::as_str),
        Some("2")
    );
    assert_eq!(
        fn_arr[1].get("name").and_then(JsonValue::as_str),
        Some("sample::main")
    );
    assert!(fn_arr[1].get("condition").is_none());
    assert!(fn_arr[1].get("hitCondition").is_none());

    assert_eq!(session.sources().len(), 1);
    let canonical_source = source.canonicalize().expect("canonical source");
    assert_eq!(session.sources()[0], canonical_source.as_path());
    assert_eq!(
        session.breakpoints(),
        vec![
            (canonical_source.as_path(), 2),
            (canonical_source.as_path(), 3),
            (canonical_source.as_path(), 6),
        ]
    );
    let DebugState::Stopped(stop) = session.state() else {
        panic!("expected stopped state, got {:?}", session.state());
    };
    assert_eq!(stop.reason, "breakpoint");
    assert_eq!(stop.frames[0].name, "sample::helper");
    assert_eq!(stop.frames[0].line, 2);
    assert_eq!(stop.locals[0].name, "x");
    assert_eq!(stop.locals[0].value, "10");

    let scratch = session.scratch_dir().expect("scratch_dir").to_path_buf();
    session.close().expect("close");
    assert!(!scratch.exists());
}

#[test]
fn launch_supports_function_breakpoints_only() {
    let _shared = SCRATCH_LOCK.read().expect("scratch read lock");
    let tmp = TempDirGuard::new("fn_only");
    let (program, source) = write_fixture_files(tmp.path());
    let src_str = canonical_path_str(&source);
    let cfg = format!(
        r#"{{"frames":{},"function_bp_line":1}}"#,
        default_frames_json(&src_str, 1)
    );
    let adapter = FakeAdapter::write(tmp.path(), &cfg);

    let mut session = RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
        &program,
        &[],
        &[DapFunctionBreakpoint::named("sample::helper")],
        &adapter.exe,
        WAIT,
    )
    .expect("function-only launch");

    assert!(adapter.request_events("setBreakpoints").is_empty());
    assert_eq!(adapter.request_events("setFunctionBreakpoints").len(), 1);
    assert!(session.sources().is_empty());
    assert!(session.breakpoints().is_empty());
    assert!(matches!(session.state(), DebugState::Stopped(_)));

    let scratch = session.scratch_dir().expect("scratch_dir").to_path_buf();
    session.close().expect("close");
    assert!(!scratch.exists());
}

#[test]
fn mixed_breakpoints_accept_function_hit_outside_selected_sources() {
    let _shared = SCRATCH_LOCK.read().expect("scratch read lock");
    let tmp = TempDirGuard::new("mixed_fn_outside");
    let (program, source) = write_fixture_files(tmp.path());
    let other_source = tmp.path().join("other.rs");
    fs::write(&other_source, "pub fn f() -> i32 {\n    7\n}\n").expect("write other.rs");
    let src_str = canonical_path_str(&source);
    let other_str = canonical_path_str(&other_source);
    let frames = format!(
        r#"[{{"id":1,"name":"other::f","line":2,"column":1,"source":{{"name":"other.rs","path":{}}}}},{{"id":2,"name":"sample::main","line":6,"column":1,"source":{{"name":"sample.rs","path":{}}}}}]"#,
        json_str(&other_str),
        json_str(&src_str),
    );
    // Source bp gets id 100, function bp gets id 200; stop hits the function bp in unselected other.rs.
    let cfg = format!(r#"{{"frames":{frames},"stop_hit_ids":[200],"function_bp_line":2}}"#);
    let adapter = FakeAdapter::write(tmp.path(), &cfg);

    let mut session = RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
        &program,
        &[(&source, &[DapSourceBreakpoint::at_line(2)])],
        &[DapFunctionBreakpoint::named("other::f")],
        &adapter.exe,
        WAIT,
    )
    .expect("mixed launch hitting function breakpoint in unselected source must succeed");

    assert_eq!(adapter.request_events("setBreakpoints").len(), 1);
    assert_eq!(adapter.request_events("setFunctionBreakpoints").len(), 1);
    let canonical_source = source.canonicalize().expect("canonical source");
    assert_eq!(session.sources(), vec![canonical_source.as_path()]);
    assert_eq!(session.breakpoints(), vec![(canonical_source.as_path(), 2)]);
    let DebugState::Stopped(stop) = session.state() else {
        panic!("expected stopped state, got {:?}", session.state());
    };
    assert_eq!(stop.reason, "breakpoint");
    assert_eq!(stop.frames[0].name, "other::f");
    assert_eq!(stop.frames[0].line, 2);
    assert_eq!(
        stop.frames[0]
            .source
            .as_ref()
            .and_then(|s| s.path.as_deref()),
        Some(other_str.as_str())
    );

    let scratch = session.scratch_dir().expect("scratch_dir").to_path_buf();
    session.close().expect("close");
    assert!(!scratch.exists());
}

#[test]
fn capability_gating_fails_closed_and_cleans_scratch_dir() {
    let _shared = SCRATCH_LOCK.read().expect("scratch read lock");
    let cases = [
        (
            "no_config_done",
            r#"{"supportsConfigurationDoneRequest":false}"#,
            vec![DapSourceBreakpoint::at_line(2)],
            vec![],
            "configurationDone",
        ),
        (
            "src_cond_false",
            r#"{"supportsConfigurationDoneRequest":true,"supportsConditionalBreakpoints":false}"#,
            vec![DapSourceBreakpoint {
                condition: Some("x == 1".into()),
                ..DapSourceBreakpoint::at_line(2)
            }],
            vec![],
            "conditional breakpoints",
        ),
        (
            "fn_cond_omitted",
            r#"{"supportsConfigurationDoneRequest":true,"supportsFunctionBreakpoints":true}"#,
            vec![],
            vec![DapFunctionBreakpoint {
                condition: Some("x == 1".into()),
                ..DapFunctionBreakpoint::named("sample::helper")
            }],
            "conditional breakpoints",
        ),
        (
            "src_hit_false",
            r#"{"supportsConfigurationDoneRequest":true,"supportsHitConditionalBreakpoints":false}"#,
            vec![DapSourceBreakpoint {
                hit_condition: Some("2".into()),
                ..DapSourceBreakpoint::at_line(2)
            }],
            vec![],
            "hit-conditional breakpoints",
        ),
        (
            "fn_hit_omitted",
            r#"{"supportsConfigurationDoneRequest":true,"supportsFunctionBreakpoints":true}"#,
            vec![],
            vec![DapFunctionBreakpoint {
                hit_condition: Some("2".into()),
                ..DapFunctionBreakpoint::named("sample::helper")
            }],
            "hit-conditional breakpoints",
        ),
        (
            "logpoint_false",
            r#"{"supportsConfigurationDoneRequest":true,"supportsLogPoints":false}"#,
            vec![DapSourceBreakpoint {
                log_message: Some("x={x}".into()),
                ..DapSourceBreakpoint::at_line(2)
            }],
            vec![],
            "logpoints",
        ),
        (
            "fn_bp_omitted",
            r#"{"supportsConfigurationDoneRequest":true}"#,
            vec![],
            vec![DapFunctionBreakpoint::named("sample::helper")],
            "function breakpoints",
        ),
    ];

    for (label, caps_json, src_bps, fn_bps, expected_needle) in cases {
        let tmp = TempDirGuard::new(label);
        let (program, source) = write_fixture_files(tmp.path());
        let cfg = format!(r#"{{"capabilities":{caps_json}}}"#);
        let adapter = FakeAdapter::write(tmp.path(), &cfg);

        let source_arg: Vec<(&Path, &[DapSourceBreakpoint])> = if src_bps.is_empty() {
            Vec::new()
        } else {
            vec![(source.as_path(), src_bps.as_slice())]
        };

        let err = RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
            &program,
            &source_arg,
            &fn_bps,
            &adapter.exe,
            WAIT,
        )
        .err()
        .unwrap_or_else(|| panic!("case {label} must fail closed"));
        assert!(
            matches!(err, LldbDapError::Protocol(ref msg) if msg.contains(expected_needle)),
            "case {label}: expected Protocol containing `{expected_needle}`, got {err:?}"
        );
        assert!(
            adapter.request_events("launch").is_empty(),
            "case {label}: must fail before sending launch"
        );
        assert!(
            adapter.request_events("setBreakpoints").is_empty(),
            "case {label}: must fail before sending setBreakpoints"
        );
        assert!(
            adapter.request_events("setFunctionBreakpoints").is_empty(),
            "case {label}: must fail before sending setFunctionBreakpoints"
        );
        let scratch = adapter.startup_cwd();
        assert!(
            !scratch.exists(),
            "case {label}: scratch dir leaked at {}",
            scratch.display()
        );
    }
}

#[test]
fn set_variable_updates_locals_and_matches_evaluate_semantics() {
    let _shared = SCRATCH_LOCK.read().expect("scratch read lock");
    let tmp = TempDirGuard::new("set_var");
    let (program, source) = write_fixture_files(tmp.path());
    let src_str = canonical_path_str(&source);
    let cfg = format!(
        r#"{{"frames":{},"exit_code":7,"set_variable_ref":99}}"#,
        default_frames_json(&src_str, 2)
    );
    let adapter = FakeAdapter::write(tmp.path(), &cfg);

    let mut session = RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
        &program,
        &[(&source, &[DapSourceBreakpoint::at_line(2)])],
        &[],
        &adapter.exe,
        WAIT,
    )
    .expect("launch session");

    // 1. Local validation fails before any wire traffic and leaves session stopped.
    let huge = "9".repeat(DAP_MAX_ARGUMENT_BYTES + 1);
    for (name, val) in [("", "1"), ("x", ""), ("x\0y", "1"), ("x", huge.as_str())] {
        let err = session
            .set_variable(name, val)
            .expect_err("invalid set_variable args must fail");
        assert!(matches!(err, LldbDapError::Protocol(_)), "{err:?}");
    }
    assert!(adapter.request_events("setVariable").is_empty());
    assert!(matches!(session.state(), DebugState::Stopped(_)));

    // 2. Missing variable returns AdapterError and leaves session stopped and usable.
    let missing = session
        .set_variable("no_such_local", "99")
        .expect_err("missing variable must error");
    assert!(
        matches!(missing, LldbDapError::AdapterError { ref command, ref message }
            if command == "setVariable" && message.contains("no_such_local")),
        "unexpected error: {missing:?}"
    );
    assert!(matches!(session.state(), DebugState::Stopped(_)));

    // 3. Valid set_variable sends exact variablesReference, name, value and updates cached locals.
    let updated = session.set_variable("x", "42").expect("set_variable x=42");
    assert_eq!(updated.value, "42");
    assert_eq!(updated.var_type.as_deref(), Some("i32"));
    assert_eq!(updated.variables_reference, 99);

    let set_reqs = adapter.request_events("setVariable");
    assert_eq!(set_reqs.len(), 2);
    let last_args = set_reqs[1].get("arguments").expect("setVariable args");
    assert_eq!(
        last_args
            .get("variablesReference")
            .and_then(JsonValue::as_u64),
        Some(42)
    );
    assert_eq!(last_args.get("name").and_then(JsonValue::as_str), Some("x"));
    assert_eq!(
        last_args.get("value").and_then(JsonValue::as_str),
        Some("42")
    );

    let DebugState::Stopped(stop) = session.state() else {
        panic!("expected stopped after set_variable");
    };
    let x_local = stop
        .locals
        .iter()
        .find(|v| v.name == "x")
        .expect("x in locals");
    assert_eq!(x_local.value, "42");
    assert_eq!(x_local.var_type.as_deref(), Some("i32"));
    assert_eq!(x_local.variables_reference, 99);

    // Subsequent evaluate() confirms adapter state and session health.
    let eval = session.evaluate("x").expect("evaluate after set_variable");
    assert_eq!(eval.result, "42");

    // 4. After exit (not stopped), set_variable matches evaluate() error semantics.
    assert_eq!(
        session.resume().expect("resume to exit"),
        &DebugState::Exited(7)
    );
    let eval_err = session
        .evaluate("x")
        .expect_err("evaluate while exited must fail");
    let set_err = session
        .set_variable("x", "5")
        .expect_err("set_variable while exited must fail");
    assert!(
        matches!(eval_err, LldbDapError::Protocol(ref msg) if msg == "target is not stopped"),
        "{eval_err:?}"
    );
    assert!(
        matches!(set_err, LldbDapError::Protocol(ref msg) if msg == "target is not stopped"),
        "{set_err:?}"
    );

    // 5. After close() (not stopped), set_variable still matches evaluate().
    let scratch = adapter.startup_cwd();
    session.close().expect("close");
    assert!(!scratch.exists());
    let eval_closed = session
        .evaluate("x")
        .expect_err("evaluate while closed must fail");
    let set_closed = session
        .set_variable("x", "5")
        .expect_err("set_variable while closed must fail");
    assert!(
        matches!(eval_closed, LldbDapError::Protocol(ref msg) if msg == "target is not stopped"),
        "{eval_closed:?}"
    );
    assert!(
        matches!(set_closed, LldbDapError::Protocol(ref msg) if msg == "target is not stopped"),
        "{set_closed:?}"
    );
}

#[test]
fn set_variable_gates_on_capability_and_missing_locals_scope() {
    let _shared = SCRATCH_LOCK.read().expect("scratch read lock");

    // Unsupported supportsSetVariable fails locally without wire request and stays stopped.
    {
        let tmp = TempDirGuard::new("setvar_cap");
        let (program, source) = write_fixture_files(tmp.path());
        let src_str = canonical_path_str(&source);
        let cfg = format!(
            r#"{{"capabilities":{{"supportsConfigurationDoneRequest":true,"supportsSetVariable":false}},"frames":{}}}"#,
            default_frames_json(&src_str, 2)
        );
        let adapter = FakeAdapter::write(tmp.path(), &cfg);
        let mut session =
            RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
                &program,
                &[(&source, &[DapSourceBreakpoint::at_line(2)])],
                &[],
                &adapter.exe,
                WAIT,
            )
            .expect("launch session");
        let err = session
            .set_variable("x", "9")
            .expect_err("unsupported setVariable must fail");
        assert!(
            matches!(err, LldbDapError::Protocol(ref msg) if msg.contains("setVariable")),
            "{err:?}"
        );
        assert!(adapter.request_events("setVariable").is_empty());
        assert!(matches!(session.state(), DebugState::Stopped(_)));
        let scratch = session.scratch_dir().expect("scratch_dir").to_path_buf();
        session.close().expect("close");
        assert!(!scratch.exists());
    }

    // Missing Locals scope on scopes() during set_variable fails cleanly and stays stopped.
    {
        let tmp = TempDirGuard::new("setvar_noscope");
        let (program, source) = write_fixture_files(tmp.path());
        let src_str = canonical_path_str(&source);
        let cfg = format!(
            r#"{{"frames":{},"drop_locals_after_first_scope":true}}"#,
            default_frames_json(&src_str, 2)
        );
        let adapter = FakeAdapter::write(tmp.path(), &cfg);
        let mut session =
            RustDebugSession::launch_with_source_and_function_breakpoints_with_adapter(
                &program,
                &[(&source, &[DapSourceBreakpoint::at_line(2)])],
                &[],
                &adapter.exe,
                WAIT,
            )
            .expect("launch session");
        let err = session
            .set_variable("x", "9")
            .expect_err("missing Locals scope during set_variable must fail cleanly");
        assert!(
            matches!(err, LldbDapError::Protocol(ref msg) if msg.contains("missing locals scope")),
            "{err:?}"
        );
        assert!(adapter.request_events("setVariable").is_empty());
        assert!(matches!(session.state(), DebugState::Stopped(_)));
        let scratch = session.scratch_dir().expect("scratch_dir").to_path_buf();
        session.close().expect("close");
        assert!(!scratch.exists());
    }
}
