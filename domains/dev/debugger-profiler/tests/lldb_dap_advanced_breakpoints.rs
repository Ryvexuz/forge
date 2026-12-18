//! Live `lldb-dap` coverage for conditional, hit-count, logpoint and function breakpoints
//! plus `setVariable` on [`LldbDapClient`].

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use debugger_profiler::{
    DAP_MAX_ARGUMENT_BYTES, DapFunctionBreakpoint, DapSourceBreakpoint, DapStoppedBody,
    LldbDapClient, LldbDapError, LldbDapEvent, clang_executable, lldb_dap_executable,
    resolve_lldb_dap_dir,
};

const WAIT: Duration = Duration::from_secs(10);

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "broadsword_lldb_dap_adv_{prefix}_{}_{}",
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

fn require_native_tools() -> (PathBuf, PathBuf) {
    let lldb_dap_dir = resolve_lldb_dap_dir().expect(
        "foundation::native must resolve native_lldb_dap_dir via forge.toml or FORGE_NATIVE_ROOT",
    );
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
    (lldb_dap_exe, clang_exe)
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
        .expect("invoke clang");
    assert!(
        output.status.success(),
        "clang failed (status {:?}):\nstdout: {}\nstderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        exe_path.is_file(),
        "compiled binary missing at {}",
        exe_path.display()
    );
    (src_path, exe_path)
}

/// Loop-and-helper fixture: `main` calls `helper_add(total, i)` on line [`LOOP_LINE`] for
/// `i` in `0..iterations` and exits 0 when the sum matches.
const LOOP_LINE: u32 = 9;

fn loop_source(iterations: u32) -> String {
    let expected: u32 = (0..iterations).sum();
    format!(
        "\
int helper_add(int a, int b) {{
    int sum = a + b;
    return sum;
}}

int main(void) {{
    int total = 0;
    for (int i = 0; i < {iterations}; i++) {{
        total = helper_add(total, i);
    }}
    return total == {expected} ? 0 : 1;
}}
"
    )
}

/// `helper_add(10, 0)` returns `a`, so the exit code reflects `a` after `setVariable`.
const MUTATE_SOURCE: &str = "\
int helper_add(int a, int b) {
    int sum = a + b;
    return sum;
}

int main(void) {
    return helper_add(10, 0);
}
";

fn start_session(lldb_dap_exe: &Path, exe_path: &Path) -> LldbDapClient {
    let mut client = LldbDapClient::spawn(lldb_dap_exe).expect("spawn lldb-dap");
    client.set_timeout(WAIT);
    let caps = client.initialize().expect("DAP initialize");
    assert!(caps.supports_configuration_done);
    assert!(
        caps.supports_conditional_breakpoints(),
        "lldb-dap must advertise supportsConditionalBreakpoints: {:?}",
        caps.raw
    );
    assert!(caps.supports_hit_conditional_breakpoints());
    assert!(caps.supports_log_points());
    assert!(caps.supports_function_breakpoints());
    assert!(caps.supports_set_variable());
    client.launch(exe_path, false).expect("DAP launch");
    client
}

/// Reads the value of local `name` in the top frame of `stopped`'s thread.
fn top_frame_local(
    client: &mut LldbDapClient,
    stopped: &DapStoppedBody,
    name: &str,
) -> (String, u64) {
    let thread_id = stopped.thread_id.expect("stopped threadId");
    let frames = client.stack_trace(thread_id).expect("stackTrace");
    let top = frames.first().expect("at least one frame");
    let scopes = client.scopes(top.id).expect("scopes");
    let locals = scopes
        .iter()
        .find(|s| s.name == "Locals" || s.presentation_hint.as_deref() == Some("locals"))
        .expect("Locals scope");
    let vars = client
        .variables(locals.variables_reference)
        .expect("variables");
    let value = vars
        .iter()
        .find(|v| v.name == name)
        .unwrap_or_else(|| panic!("missing local `{name}` in {vars:?}"))
        .value
        .clone();
    (value, locals.variables_reference)
}

/// Continues `thread_id` and waits for `exited` + `terminated`, failing on any further stop.
/// Returns the exit code and every event that arrived before termination.
fn continue_to_exit(
    client: &mut LldbDapClient,
    thread_id: Option<u64>,
) -> (i64, Vec<LldbDapEvent>) {
    if let Some(thread_id) = thread_id {
        client.continue_execution(thread_id).expect("DAP continue");
    }
    let mut exit_code = None;
    loop {
        match client
            .wait_for_event(&["stopped", "exited", "terminated"], WAIT)
            .expect("wait for exit")
        {
            LldbDapEvent::Stopped(body) => panic!("target stopped unexpectedly: {body:?}"),
            LldbDapEvent::Exited(body) => exit_code = Some(body.exit_code),
            LldbDapEvent::Terminated => break,
            other => panic!("unexpected event {other:?}"),
        }
    }
    let events = client.drain_events();
    (
        exit_code.expect("DAP exited event before terminated"),
        events,
    )
}

#[test]
fn conditional_breakpoint_stops_once_when_condition_holds() {
    let (lldb_dap_exe, clang_exe) = require_native_tools();
    let tmp = TempDirGuard::new("cond");
    let (src, exe) = compile_c_fixture(&clang_exe, tmp.path(), "fixture_cond", &loop_source(10));

    let mut client = start_session(&lldb_dap_exe, &exe);
    let bps = client
        .set_source_breakpoints(
            &src,
            &[DapSourceBreakpoint {
                condition: Some("i == 7".into()),
                ..DapSourceBreakpoint::at_line(LOOP_LINE)
            }],
        )
        .expect("setBreakpoints with condition");
    assert_eq!(bps.len(), 1);
    assert!(
        bps[0].verified,
        "conditional breakpoint must verify: {bps:?}"
    );
    assert_eq!(bps[0].line, Some(u64::from(LOOP_LINE)));
    client.configuration_done().expect("configurationDone");

    let stopped = client.wait_for_stopped(WAIT).expect("conditional stop");
    assert_eq!(stopped.reason, "breakpoint");
    assert_eq!(
        stopped.hit_breakpoint_ids,
        vec![bps[0].id.expect("breakpoint id")]
    );
    let (i, _) = top_frame_local(&mut client, &stopped, "i");
    assert_eq!(i, "7");

    let (code, _) = continue_to_exit(&mut client, stopped.thread_id);
    assert_eq!(
        code, 0,
        "loop fixture must finish its sum after one conditional stop"
    );
    client.disconnect(false).expect("disconnect");
}

#[test]
fn hit_count_breakpoint_stops_on_third_pass() {
    let (lldb_dap_exe, clang_exe) = require_native_tools();
    let tmp = TempDirGuard::new("hit");
    let (src, exe) = compile_c_fixture(&clang_exe, tmp.path(), "fixture_hit", &loop_source(10));

    let mut client = start_session(&lldb_dap_exe, &exe);
    let bps = client
        .set_source_breakpoints(
            &src,
            &[DapSourceBreakpoint {
                hit_condition: Some("3".into()),
                ..DapSourceBreakpoint::at_line(LOOP_LINE)
            }],
        )
        .expect("setBreakpoints with hitCondition");
    assert_eq!(bps.len(), 1);
    assert!(bps[0].verified, "hit-count breakpoint must verify: {bps:?}");
    client.configuration_done().expect("configurationDone");

    let stopped = client.wait_for_stopped(WAIT).expect("hit-count stop");
    assert_eq!(stopped.reason, "breakpoint");
    let (i, _) = top_frame_local(&mut client, &stopped, "i");
    assert_eq!(i, "2", "hitCondition \"3\" must skip passes i=0 and i=1");

    client
        .disconnect(true)
        .expect("disconnect and terminate debuggee");
}

#[test]
fn logpoint_traces_without_stopping() {
    let (lldb_dap_exe, clang_exe) = require_native_tools();
    let tmp = TempDirGuard::new("log");
    let (src, exe) = compile_c_fixture(&clang_exe, tmp.path(), "fixture_log", &loop_source(5));

    let mut client = start_session(&lldb_dap_exe, &exe);
    let bps = client
        .set_source_breakpoints(
            &src,
            &[DapSourceBreakpoint {
                log_message: Some("seen_iter={i}".into()),
                ..DapSourceBreakpoint::at_line(LOOP_LINE)
            }],
        )
        .expect("setBreakpoints with logMessage");
    assert_eq!(bps.len(), 1);
    assert!(bps[0].verified, "logpoint must verify: {bps:?}");
    client.configuration_done().expect("configurationDone");

    let (code, events) = continue_to_exit(&mut client, None);
    assert_eq!(code, 0, "logpoint fixture must run to completion");
    assert!(
        !events
            .iter()
            .any(|ev| matches!(ev, LldbDapEvent::Stopped(_))),
        "logpoint must not stop the target: {events:?}"
    );
    let logged: Vec<String> = events
        .iter()
        .filter_map(|ev| match ev {
            LldbDapEvent::Output { output, .. } => Some(output.as_str()),
            _ => None,
        })
        .flat_map(str::lines)
        .map(str::trim)
        .filter(|line| line.starts_with("seen_iter="))
        .map(str::to_string)
        .collect();
    let expected: Vec<String> = (0..5).map(|i| format!("seen_iter={i}")).collect();
    assert_eq!(logged, expected, "logpoint output events: {events:?}");
    client.disconnect(false).expect("disconnect");
}

#[test]
fn function_breakpoint_and_set_variable_change_exit_code() {
    let (lldb_dap_exe, clang_exe) = require_native_tools();
    let tmp = TempDirGuard::new("setvar");
    let (_src, exe) = compile_c_fixture(&clang_exe, tmp.path(), "fixture_setvar", MUTATE_SOURCE);

    let mut client = start_session(&lldb_dap_exe, &exe);
    let bps = client
        .set_function_breakpoints(&[DapFunctionBreakpoint::named("helper_add")])
        .expect("setFunctionBreakpoints");
    assert_eq!(bps.len(), 1);
    assert!(bps[0].verified, "function breakpoint must resolve: {bps:?}");
    client.configuration_done().expect("configurationDone");

    let stopped = client
        .wait_for_stopped(WAIT)
        .expect("function breakpoint stop");
    // lldb-dap 23 reports function-breakpoint stops with reason "breakpoint"; the hit id
    // ties the stop to the function breakpoint itself.
    assert_eq!(stopped.reason, "breakpoint");
    assert_eq!(
        stopped.hit_breakpoint_ids,
        vec![bps[0].id.expect("breakpoint id")]
    );
    let thread_id = stopped.thread_id.expect("stopped threadId");
    let frames = client.stack_trace(thread_id).expect("stackTrace");
    assert_eq!(frames[0].name, "helper_add");
    assert_eq!(frames[1].name, "main");
    let (a, locals_ref) = top_frame_local(&mut client, &stopped, "a");
    assert_eq!(a, "10");

    // A nonexistent variable is an adapter-side failure and must leave the session usable.
    let missing = client.set_variable(locals_ref, "no_such_local", "1");
    assert!(
        matches!(missing, Err(LldbDapError::AdapterError { ref command, .. }) if command == "setVariable"),
        "expected AdapterError for nonexistent variable, got {missing:?}"
    );

    let set = client
        .set_variable(locals_ref, "a", "42")
        .expect("setVariable a = 42");
    assert_eq!(set.value, "42");
    assert_eq!(set.var_type.as_deref(), Some("int"));
    let (a, _) = top_frame_local(&mut client, &stopped, "a");
    assert_eq!(a, "42", "Locals must reflect the mutated value");

    let (code, _) = continue_to_exit(&mut client, Some(thread_id));
    assert_eq!(code, 42, "helper_add(a, 0) must return the mutated a");
    client.disconnect(false).expect("disconnect");
}

#[test]
fn invalid_arguments_fail_locally_before_dap_traffic() {
    let (lldb_dap_exe, clang_exe) = require_native_tools();
    let tmp = TempDirGuard::new("invalid");
    let (src, exe) = compile_c_fixture(&clang_exe, tmp.path(), "fixture_invalid", MUTATE_SOURCE);

    let expect_local = |res: Result<_, LldbDapError>, needle: &str| match res {
        Err(LldbDapError::Protocol(msg)) => {
            assert!(msg.contains(needle), "`{msg}` does not mention `{needle}`")
        }
        other => panic!("expected local validation error `{needle}`, got {other:?}"),
    };
    let check_all = |client: &mut LldbDapClient| {
        expect_local(
            client
                .set_source_breakpoints(&src, &[DapSourceBreakpoint::at_line(0)])
                .map(drop),
            "line must be non-zero",
        );
        expect_local(
            client
                .set_source_breakpoints(
                    &src,
                    &[DapSourceBreakpoint {
                        column: Some(0),
                        ..DapSourceBreakpoint::at_line(2)
                    }],
                )
                .map(drop),
            "column must be non-zero",
        );
        expect_local(
            client
                .set_source_breakpoints(
                    &src,
                    &[DapSourceBreakpoint {
                        condition: Some(String::new()),
                        ..DapSourceBreakpoint::at_line(2)
                    }],
                )
                .map(drop),
            "breakpoint condition must not be empty",
        );
        expect_local(
            client
                .set_source_breakpoints(
                    &src,
                    &[DapSourceBreakpoint {
                        log_message: Some("a\0b".into()),
                        ..DapSourceBreakpoint::at_line(2)
                    }],
                )
                .map(drop),
            "logpoint message must not contain NUL",
        );
        expect_local(
            client
                .set_source_breakpoints(
                    &src,
                    &[DapSourceBreakpoint {
                        hit_condition: Some("9".repeat(DAP_MAX_ARGUMENT_BYTES + 1)),
                        ..DapSourceBreakpoint::at_line(2)
                    }],
                )
                .map(drop),
            "breakpoint hit condition exceeds",
        );
        expect_local(
            client
                .set_function_breakpoints(&[DapFunctionBreakpoint::named("")])
                .map(drop),
            "function breakpoint name must not be empty",
        );
        expect_local(client.set_variable(0, "a", "42").map(drop), "non-zero");
        expect_local(
            client.set_variable(1, "", "42").map(drop),
            "variable name must not be empty",
        );
        expect_local(
            client.set_variable(1, "a", "").map(drop),
            "variable value must not be empty",
        );
    };

    // Live session: every invalid call fails locally and the session stays usable.
    let mut client = start_session(&lldb_dap_exe, &exe);
    check_all(&mut client);
    let bps = client
        .set_function_breakpoints(&[DapFunctionBreakpoint::named("helper_add")])
        .expect("valid setFunctionBreakpoints after rejected calls");
    assert!(bps[0].verified, "{bps:?}");
    client.configuration_done().expect("configurationDone");
    let stopped = client
        .wait_for_stopped(WAIT)
        .expect("function breakpoint stop");
    let (a, _) = top_frame_local(&mut client, &stopped, "a");
    assert_eq!(a, "10");
    let (code, _) = continue_to_exit(&mut client, stopped.thread_id);
    assert_eq!(code, 10);
    client.disconnect(false).expect("disconnect");

    // After disconnect the adapter's stdin is closed, so any request that reached the wire
    // would fail with "stdin already closed". Validation errors prove nothing was sent.
    check_all(&mut client);
    assert!(matches!(
        client.set_variable(1, "a", "42"),
        Err(LldbDapError::Protocol(msg)) if msg.contains("stdin already closed")
    ));
}
