use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use debugger_profiler::dap::JsonValueDapExt;
use debugger_profiler::{
    JsonValue, LldbDapClient, LldbDapError, LldbDapEvent,
    clang_executable, encode_dap_frame, lldb_dap_executable, parse_json, query_lldb_dap_version,
    read_dap_frame, resolve_lldb_dap_dir, resolve_lldb_dap_dir_from,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "broadsword_lldb_dap_{prefix}_{}_{}",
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

fn require_native_tools() -> (PathBuf, PathBuf, PathBuf) {
    let lldb_dap_dir = resolve_lldb_dap_dir()
        .expect("foundation::native must resolve native_lldb_dap_dir via forge.toml or FORGE_NATIVE_ROOT");
    let lldb_dap_exe = lldb_dap_executable(&lldb_dap_dir);
    assert!(
        lldb_dap_exe.is_file(),
        "missing lldb-dap executable at {}",
        lldb_dap_exe.display()
    );
    let clang_exe = clang_executable(&lldb_dap_dir);
    assert!(
        clang_exe.is_file(),
        "missing clang executable at {}",
        clang_exe.display()
    );
    (lldb_dap_dir, lldb_dap_exe, clang_exe)
}

fn compile_c_fixture(clang_exe: &Path, dir: &Path, name: &str, source: &str) -> (PathBuf, PathBuf) {
    let src_path = dir.join(format!("{name}.c"));
    let exe_name = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    let exe_path = dir.join(exe_name);
    fs::write(&src_path, source).expect("write C fixture source");

    let output = Command::new(clang_exe)
        .args(["-g", "-O0"])
        .arg(&src_path)
        .arg("-o")
        .arg(&exe_path)
        .output()
        .expect("invoke clang.exe");
    assert!(
        output.status.success(),
        "clang.exe failed (status {:?}):\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(exe_path.is_file(), "compiled binary missing at {}", exe_path.display());
    (src_path, exe_path)
}

#[test]
fn lldb_dap_version_reports_llvm_23() {
    let (_dir, lldb_dap_exe, _clang_exe) = require_native_tools();
    let version = query_lldb_dap_version(&lldb_dap_exe).expect("query lldb-dap --version");
    assert!(
        version.contains("LLVM version 23.1.7") || version.contains("LLVM version 23."),
        "unexpected lldb-dap --version output:\n{version}"
    );
    assert!(
        version.contains("liblldb: lldb version 23."),
        "unexpected liblldb version output:\n{version}"
    );
}

#[test]
fn lldb_dap_e2e_breakpoint_stack_variables_continue_and_disconnect() {
    let (_dir, lldb_dap_exe, clang_exe) = require_native_tools();
    let tmp = TempDirGuard::new("e2e_bp");

    let c_source = "\
int compute_pair(int a, int b) {
    int x = a * 2 + 5;
    int y = b + 13;
    int sum = x + y;
    return sum;
}

int main(void) {
    int result = compute_pair(10, 7);
    return result == 45 ? 0 : 1;
}
";
    let (src_path, exe_path) = compile_c_fixture(&clang_exe, tmp.path(), "fixture_bp", c_source);
    let bp_line = 4_u32; // `int sum = x + y;` after x=25, y=20 are initialized

    let mut client = LldbDapClient::spawn(&lldb_dap_exe).expect("spawn lldb-dap");
    client.set_timeout(Duration::from_secs(10));

    let caps = client.initialize().expect("DAP initialize");
    assert!(
        caps.supports_configuration_done,
        "lldb-dap must advertise supportsConfigurationDoneRequest"
    );
    assert!(
        caps.lldb_version
            .as_deref()
            .is_some_and(|v| v.contains("23.")),
        "expected LLDB 23.x in initialize capabilities, got {:?}",
        caps.lldb_version
    );

    client
        .launch(&exe_path, false)
        .expect("DAP launch request");

    let bps = client
        .set_breakpoints(&src_path, &[bp_line])
        .expect("DAP setBreakpoints");
    assert_eq!(bps.len(), 1);
    assert!(bps[0].verified, "breakpoint should verify: {:?}", bps[0]);
    assert_eq!(bps[0].line, Some(u64::from(bp_line)));

    client
        .configuration_done()
        .expect("DAP configurationDone");

    let stopped = client
        .wait_for_stopped(Duration::from_secs(10))
        .expect("hit breakpoint");
    assert_eq!(stopped.reason, "breakpoint");
    let thread_id = stopped
        .thread_id
        .expect("stopped event must include threadId");

    let threads = client.threads().expect("DAP threads");
    assert!(
        threads.iter().any(|t| t.id == thread_id),
        "stopped threadId {thread_id} not in threads {threads:?}"
    );

    let frames = client.stack_trace(thread_id).expect("DAP stackTrace");
    assert!(frames.len() >= 2, "expected compute_pair -> main frames, got {frames:?}");
    let top = &frames[0];
    assert_eq!(top.name, "compute_pair");
    assert_eq!(top.line, u64::from(bp_line));
    assert_eq!(
        top.source.as_ref().and_then(|s| s.name.as_deref()),
        Some("fixture_bp.c")
    );
    assert_eq!(frames[1].name, "main");

    let scopes = client.scopes(top.id).expect("DAP scopes");
    let locals_scope = scopes
        .iter()
        .find(|s| s.name == "Locals" || s.presentation_hint.as_deref() == Some("locals"))
        .expect("Locals scope must exist");

    let vars = client
        .variables(locals_scope.variables_reference)
        .expect("DAP variables");
    let find_var = |name: &str| -> &str {
        vars.iter()
            .find(|v| v.name == name)
            .unwrap_or_else(|| panic!("missing local `{name}` in {vars:?}"))
            .value
            .as_str()
    };
    assert_eq!(find_var("a"), "10");
    assert_eq!(find_var("b"), "7");
    assert_eq!(find_var("x"), "25");
    assert_eq!(find_var("y"), "20");

    let continued = client
        .continue_execution(thread_id)
        .expect("DAP continue");
    assert!(continued);

    let mut saw_exited = false;
    let mut saw_terminated = false;
    for _ in 0..2 {
        match client
            .wait_for_event(&["exited", "terminated"], Duration::from_secs(10))
            .expect("wait for exit/termination")
        {
            LldbDapEvent::Exited(ex) => {
                assert_eq!(ex.exit_code, 0, "fixture_bp must exit with code 0");
                saw_exited = true;
            }
            LldbDapEvent::Terminated => {
                saw_terminated = true;
            }
            other => panic!("unexpected event {other:?}"),
        }
        if saw_exited && saw_terminated {
            break;
        }
    }
    assert!(saw_exited, "expected DAP exited event");
    assert!(saw_terminated, "expected DAP terminated event");

    client
        .disconnect(false)
        .expect("DAP disconnect cleanly");
}

#[test]
fn lldb_dap_stop_on_entry_and_clean_drop() {
    let (_dir, _lldb_dap_exe, clang_exe) = require_native_tools();
    let tmp = TempDirGuard::new("entry");

    let c_source = "int main(void) {\n    int k = 99;\n    return k - 99;\n}\n";
    let (_src_path, exe_path) = compile_c_fixture(&clang_exe, tmp.path(), "fixture_entry", c_source);

    let mut client = LldbDapClient::spawn_from_locator().expect("spawn lldb-dap from locator");
    client.initialize().expect("initialize");
    client.launch(&exe_path, true).expect("launch stopOnEntry");
    client.configuration_done().expect("configurationDone");

    let stopped = client
        .wait_for_stopped(Duration::from_secs(10))
        .expect("stop on entry");
    assert_eq!(stopped.reason, "entry");
    let threads = client.threads().expect("threads");
    assert!(!threads.is_empty());

    // Dropping without calling disconnect must kill and reap the child cleanly without hanging.
    drop(client);
}

#[test]
fn lldb_dap_rejects_invalid_executable_and_missing_target_cleanly() {
    let (_dir, lldb_dap_exe, _clang_exe) = require_native_tools();
    let tmp = TempDirGuard::new("errors");

    let missing_adapter = tmp.path().join("no_such_lldb_dap.exe");
    let err = match LldbDapClient::spawn(&missing_adapter) {
        Ok(_) => panic!("spawning invalid lldb-dap path must fail"),
        Err(e) => e,
    };
    assert!(
        matches!(err, LldbDapError::ExecutableNotFound(_)),
        "unexpected error for invalid lldb-dap path: {err}"
    );

    let missing_program = tmp.path().join("missing_program_xyz.exe");
    let mut client = LldbDapClient::spawn(&lldb_dap_exe).expect("spawn lldb-dap");
    client.set_timeout(Duration::from_secs(5));
    client.initialize().expect("initialize");
    let launch_res = client
        .launch(&missing_program, false)
        .and_then(|()| client.configuration_done());
    assert!(
        matches!(launch_res, Err(LldbDapError::AdapterError { .. })),
        "expected AdapterError for nonexistent binary, got {launch_res:?}"
    );
    let _ = client.disconnect(true);
}

#[test]
fn native_locator_skips_crate_toml_and_honors_relative_root_config() {
    let tmp = TempDirGuard::new("locator");
    fs::write(
        tmp.path().join("forge.toml"),
        "native_lldb_dap_dir = \"shared/native/lldb-dap-23.1.7\"\n",
    )
    .unwrap();
    let nested = tmp.path().join("domains").join("dev").join("debugger-profiler");
    fs::create_dir_all(&nested).unwrap();
    fs::write(
        nested.join("forge.toml"),
        "[crate]\nname = \"debugger-profiler\"\n",
    )
    .unwrap();

    let resolved = foundation::native::resolve_with_env(
        foundation::native::NativeLib::LldbDap,
        &nested,
        |_| None,
    )
    .expect("skip crate forge.toml");
    assert_eq!(
        resolved,
        tmp.path().join("shared").join("native").join("lldb-dap-23.1.7")
    );
    // Also verify resolve_lldb_dap_dir_from succeeds (honoring FORGE_NATIVE_ROOT if set, else forge.toml).
    assert!(resolve_lldb_dap_dir_from(&nested).is_ok());
}

#[test]
fn json_and_streaming_dap_frame_roundtrip_handles_escapes_and_surrogates() {
    let sample = r#"{"seq":1,"type":"event","event":"output","body":{"output":"C:\\temp\\a.c\n\u003c\uD83D\uDE00","val":-1.5e-2,"arr":[true,false,null,42]}}"#;
    let parsed = parse_json(sample).expect("parse sample JSON");
    assert_eq!(parsed.get("seq").and_then(JsonValue::as_u64), Some(1));
    assert_eq!(
        parsed
            .get("body")
            .and_then(|b| b.get("output"))
            .and_then(JsonValue::as_str),
        Some("C:\\temp\\a.c\n<\u{1F600}")
    );

    let f1 = encode_dap_frame(r#"{"seq":1,"type":"request","command":"initialize"}"#);
    let f2 = encode_dap_frame(&parsed.to_json_string());
    let mut wire = Vec::new();
    wire.extend_from_slice(&f1);
    wire.extend_from_slice(&f2);

    let mut cursor = Cursor::new(wire);
    let p1 = read_dap_frame(&mut cursor).unwrap().unwrap();
    let p2 = read_dap_frame(&mut cursor).unwrap().unwrap();
    let eof = read_dap_frame(&mut cursor).unwrap();
    assert!(p1.contains("initialize"));
    assert!(parse_json(&p2).is_ok());
    assert_eq!(eof, None);
}
