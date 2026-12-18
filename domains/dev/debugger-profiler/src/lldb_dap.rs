//! Real `lldb-dap` process-backed Debug Adapter Protocol (DAP) client.
//!
//! Resolves `shared/native/lldb-dap-*` via [`foundation::native`]
//! (`NativeLib::LldbDap` / `native_lldb_dap_dir` / `FORGE_LLDB_DAP_DIR` / `FORGE_NATIVE_ROOT`),
//! spawns `lldb-dap.exe` with piped stdio, and speaks Content-Length framed DAP JSON.

use core::fmt;
use std::collections::{BTreeMap, VecDeque};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use foundation::native::{
    NativeError, NativeLib, resolve_from_dir, resolve_from_manifest_or_cwd,
};

use crate::dap::{JsonValue, JsonValueDapExt, encode_dap_frame, parse_json, read_dap_frame};
use crate::dap_path::dap_path;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Errors returned by [`LldbDapClient`] and native `lldb-dap` discovery.
#[derive(Debug)]
pub enum LldbDapError {
    Native(NativeError),
    ExecutableNotFound(PathBuf),
    Io(std::io::Error),
    Protocol(String),
    AdapterError { command: String, message: String },
    Timeout { operation: String, timeout: Duration },
    ProcessExited { status: Option<i32>, stderr: String },
}

impl fmt::Display for LldbDapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Native(e) => write!(f, "native lldb-dap locator error: {e}"),
            Self::ExecutableNotFound(path) => {
                write!(f, "lldb-dap executable not found at {}", path.display())
            }
            Self::Io(e) => write!(f, "lldb-dap I/O error: {e}"),
            Self::Protocol(msg) => write!(f, "lldb-dap protocol error: {msg}"),
            Self::AdapterError { command, message } => {
                write!(f, "lldb-dap `{command}` failed: {message}")
            }
            Self::Timeout { operation, timeout } => {
                write!(f, "lldb-dap `{operation}` timed out after {timeout:?}")
            }
            Self::ProcessExited { status, stderr } => {
                if stderr.trim().is_empty() {
                    write!(f, "lldb-dap exited unexpectedly (status: {status:?})")
                } else {
                    write!(
                        f,
                        "lldb-dap exited unexpectedly (status: {status:?}): {}",
                        stderr.trim()
                    )
                }
            }
        }
    }
}

impl std::error::Error for LldbDapError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Native(e) => Some(e),
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<NativeError> for LldbDapError {
    fn from(value: NativeError) -> Self {
        Self::Native(value)
    }
}

impl From<std::io::Error> for LldbDapError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

/// Resolves the `lldb-dap` native package directory walking up from `start_dir` via
/// [`foundation::native::resolve_from_dir`] (`FORGE_LLDB_DAP_DIR`, `FORGE_NATIVE_ROOT`, or `forge.toml`).
pub fn resolve_lldb_dap_dir_from(start_dir: &Path) -> Result<PathBuf, LldbDapError> {
    Ok(resolve_from_dir(NativeLib::LldbDap, start_dir)?)
}

/// Resolves the `lldb-dap` native package directory from `CARGO_MANIFEST_DIR`, CWD, or exe dir.
pub fn resolve_lldb_dap_dir() -> Result<PathBuf, LldbDapError> {
    Ok(resolve_from_manifest_or_cwd(
        NativeLib::LldbDap,
        option_env!("CARGO_MANIFEST_DIR"),
    )?)
}

/// Returns `<lldb_dap_dir>/bin/lldb-dap(.exe)`.
pub fn lldb_dap_executable(lldb_dap_dir: &Path) -> PathBuf {
    let exe = if cfg!(windows) {
        "lldb-dap.exe"
    } else {
        "lldb-dap"
    };
    lldb_dap_dir.join("bin").join(exe)
}

/// Returns `<lldb_dap_dir>/bin/clang(.exe)` shipped alongside `lldb-dap`.
pub fn clang_executable(lldb_dap_dir: &Path) -> PathBuf {
    let exe = if cfg!(windows) {
        "clang.exe"
    } else {
        "clang"
    };
    lldb_dap_dir.join("bin").join(exe)
}

/// Invokes `<lldb_dap_exe> --version` and returns its stdout output.
pub fn query_lldb_dap_version(lldb_dap_exe: &Path) -> Result<String, LldbDapError> {
    if !lldb_dap_exe.is_file() {
        return Err(LldbDapError::ExecutableNotFound(lldb_dap_exe.to_path_buf()));
    }
    let out = Command::new(lldb_dap_exe).arg("--version").output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        return Err(LldbDapError::ProcessExited {
            status: out.status.code(),
            stderr,
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[derive(Debug, Clone, PartialEq)]
pub struct DapInitializeCapabilities {
    pub supports_configuration_done: bool,
    pub lldb_version: Option<String>,
    pub raw: JsonValue,
}

impl DapInitializeCapabilities {
    fn raw_flag(&self, key: &str) -> bool {
        self.raw
            .get(key)
            .and_then(JsonValue::as_bool)
            .unwrap_or(false)
    }

    /// `supportsConditionalBreakpoints` from the adapter's `initialize` response.
    pub fn supports_conditional_breakpoints(&self) -> bool {
        self.raw_flag("supportsConditionalBreakpoints")
    }

    /// `supportsHitConditionalBreakpoints` from the adapter's `initialize` response.
    pub fn supports_hit_conditional_breakpoints(&self) -> bool {
        self.raw_flag("supportsHitConditionalBreakpoints")
    }

    /// `supportsLogPoints` from the adapter's `initialize` response.
    pub fn supports_log_points(&self) -> bool {
        self.raw_flag("supportsLogPoints")
    }

    /// `supportsFunctionBreakpoints` from the adapter's `initialize` response.
    pub fn supports_function_breakpoints(&self) -> bool {
        self.raw_flag("supportsFunctionBreakpoints")
    }

    /// `supportsSetVariable` from the adapter's `initialize` response.
    pub fn supports_set_variable(&self) -> bool {
        self.raw_flag("supportsSetVariable")
    }
}

/// Maximum byte length accepted for breakpoint conditions, hit conditions, log messages,
/// function names, variable names and values before any DAP traffic is sent.
pub const DAP_MAX_ARGUMENT_BYTES: usize = 4096;

/// One DAP `SourceBreakpoint` for [`LldbDapClient::set_source_breakpoints`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DapSourceBreakpoint {
    /// 1-based source line; must be non-zero.
    pub line: u32,
    /// Optional 1-based column; must be non-zero when present.
    pub column: Option<u32>,
    /// Expression that must evaluate true for the breakpoint to stop (e.g. `i == 7`).
    pub condition: Option<String>,
    /// Adapter hit-count expression (e.g. `"3"` stops on the third hit).
    pub hit_condition: Option<String>,
    /// Logpoint message; `{expr}` segments are interpolated and the target does not stop.
    pub log_message: Option<String>,
}

impl DapSourceBreakpoint {
    /// A plain line breakpoint with no column, condition, hit condition or log message.
    pub fn at_line(line: u32) -> Self {
        Self {
            line,
            ..Self::default()
        }
    }
}

/// One DAP `FunctionBreakpoint` for [`LldbDapClient::set_function_breakpoints`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DapFunctionBreakpoint {
    /// Function symbol name; must be non-empty.
    pub name: String,
    pub condition: Option<String>,
    pub hit_condition: Option<String>,
}

impl DapFunctionBreakpoint {
    /// An unconditional breakpoint on entry to `name`.
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }
}

/// Result of a DAP `setVariable` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapSetVariableResult {
    pub value: String,
    pub var_type: Option<String>,
    pub variables_reference: u64,
}

fn validate_dap_text(field: &str, value: &str) -> Result<(), LldbDapError> {
    if value.is_empty() {
        return Err(LldbDapError::Protocol(format!("{field} must not be empty")));
    }
    if value.contains('\0') {
        return Err(LldbDapError::Protocol(format!(
            "{field} must not contain NUL"
        )));
    }
    if value.len() > DAP_MAX_ARGUMENT_BYTES {
        return Err(LldbDapError::Protocol(format!(
            "{field} exceeds {DAP_MAX_ARGUMENT_BYTES} bytes"
        )));
    }
    Ok(())
}

fn insert_optional_text(
    map: &mut BTreeMap<String, JsonValue>,
    key: &str,
    field: &str,
    value: Option<&str>,
) -> Result<(), LldbDapError> {
    if let Some(value) = value {
        validate_dap_text(field, value)?;
        map.insert(key.to_string(), JsonValue::String(value.to_string()));
    }
    Ok(())
}

fn parse_dap_breakpoints(resp: &DapRawResponse) -> Result<Vec<DapBreakpoint>, LldbDapError> {
    let arr = resp
        .body
        .get("breakpoints")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| {
            LldbDapError::Protocol(format!("{} response missing breakpoints", resp.command))
        })?;
    Ok(arr
        .iter()
        .map(|item| DapBreakpoint {
            id: item.get("id").and_then(JsonValue::as_u64),
            verified: item
                .get("verified")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            line: item.get("line").and_then(JsonValue::as_u64),
            column: item.get("column").and_then(JsonValue::as_u64),
            source_path: item
                .get("source")
                .and_then(|s| s.get("path"))
                .and_then(JsonValue::as_str)
                .map(|path| dap_path(path).to_owned()),
            message: item
                .get("message")
                .and_then(JsonValue::as_str)
                .map(str::to_string),
        })
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapBreakpoint {
    pub id: Option<u64>,
    pub verified: bool,
    pub line: Option<u64>,
    pub column: Option<u64>,
    pub source_path: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapThread {
    pub id: u64,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapSource {
    pub name: Option<String>,
    pub path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapStackFrame {
    pub id: u64,
    pub name: String,
    pub line: u64,
    pub column: u64,
    pub source: Option<DapSource>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapScope {
    pub name: String,
    pub presentation_hint: Option<String>,
    pub variables_reference: u64,
    pub expensive: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapVariable {
    pub name: String,
    pub value: String,
    pub var_type: Option<String>,
    pub variables_reference: u64,
    pub evaluate_name: Option<String>,
}

/// Result of a DAP `evaluate` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapEvaluateResult {
    pub result: String,
    pub var_type: Option<String>,
    pub variables_reference: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapStoppedBody {
    pub reason: String,
    pub thread_id: Option<u64>,
    pub hit_breakpoint_ids: Vec<u64>,
    pub description: Option<String>,
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapExitedBody {
    pub exit_code: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LldbDapEvent {
    Initialized,
    Stopped(DapStoppedBody),
    Exited(DapExitedBody),
    Terminated,
    Output {
        category: Option<String>,
        output: String,
    },
    Other {
        event: String,
        body: JsonValue,
    },
}

impl LldbDapEvent {
    pub fn event_name(&self) -> &str {
        match self {
            Self::Initialized => "initialized",
            Self::Stopped(_) => "stopped",
            Self::Exited(_) => "exited",
            Self::Terminated => "terminated",
            Self::Output { .. } => "output",
            Self::Other { event, .. } => event.as_str(),
        }
    }
}

#[derive(Debug, Clone)]
struct DapRawResponse {
    success: bool,
    command: String,
    message: Option<String>,
    body: JsonValue,
}

enum ReaderPacket {
    Message(JsonValue),
    Eof,
    Error(String),
}

/// Process-backed DAP client speaking to a real `lldb-dap` child process over stdio.
pub struct LldbDapClient {
    child: Option<Child>,
    stdin: Option<BufWriter<ChildStdin>>,
    rx: Receiver<ReaderPacket>,
    stderr_buf: Arc<Mutex<String>>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    next_seq: u64,
    timeout: Duration,
    pending_launch_seq: Option<u64>,
    session: bool,
    events: VecDeque<LldbDapEvent>,
    responses: BTreeMap<u64, DapRawResponse>,
}

impl LldbDapClient {
    /// Resolves `NativeLib::LldbDap` via [`NativeLocator`] and spawns `lldb-dap.exe`.
    pub fn spawn_from_locator() -> Result<Self, LldbDapError> {
        let dir = resolve_lldb_dap_dir()?;
        Self::spawn(&lldb_dap_executable(&dir))
    }

    /// Spawns `lldb-dap` from an explicit executable path with piped stdio.
    pub fn spawn(lldb_dap_exe: &Path) -> Result<Self, LldbDapError> {
        if !lldb_dap_exe.is_file() {
            return Err(LldbDapError::ExecutableNotFound(lldb_dap_exe.to_path_buf()));
        }

        Self::spawn_configured(Command::new(lldb_dap_exe), false)
    }

    pub(crate) fn spawn_configured(mut command: Command, session: bool) -> Result<Self, LldbDapError> {
        let mut child = command
            .arg("--no-lldbinit")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| LldbDapError::Protocol("failed to capture child stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| LldbDapError::Protocol("failed to capture child stdout".into()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| LldbDapError::Protocol("failed to capture child stderr".into()))?;

        let (tx, rx) = mpsc::sync_channel(8);
        let stdout_thread = thread::Builder::new()
            .name("lldb-dap-stdout".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let frame = if session {
                        crate::dap::read_dap_frame_limited(&mut reader, 1024 * 1024)
                    } else {
                        read_dap_frame(&mut reader)
                    };
                    match frame {
                        Ok(Some(payload)) => match parse_json(&payload) {
                            Ok(val) => {
                                // A stopped-session consumer never requests output, module or
                                // telemetry events. Drain these even while the UI is idle.
                                if session && val.get("type").and_then(JsonValue::as_str) == Some("event")
                                    && !matches!(val.get("event").and_then(JsonValue::as_str),
                                        Some("initialized" | "stopped" | "exited" | "terminated"))
                                {
                                    continue;
                                }
                                if tx.send(ReaderPacket::Message(val)).is_err() {
                                    break;
                                }
                            }
                            Err(e) => {
                                let _ = tx.send(ReaderPacket::Error(format!(
                                    "invalid DAP JSON payload: {e}"
                                )));
                                break;
                            }
                        },
                        Ok(None) => {
                            let _ = tx.send(ReaderPacket::Eof);
                            break;
                        }
                        Err(e) => {
                            let _ = tx.send(ReaderPacket::Error(e));
                            break;
                        }
                    }
                }
            })?;

        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let stderr_clone = Arc::clone(&stderr_buf);
        let stderr_thread = thread::Builder::new()
            .name("lldb-dap-stderr".into())
            .spawn(move || {
                let mut r = stderr;
                let mut buf = [0_u8; 4096];
                while let Ok(n) = r.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let chunk = String::from_utf8_lossy(&buf[..n]);
                    if let Ok(mut guard) = stderr_clone.lock()
                        && guard.len() < 64 * 1024
                    {
                        guard.push_str(&chunk);
                    }
                }
            })?;

        Ok(Self {
            child: Some(child),
            stdin: Some(BufWriter::new(stdin)),
            rx,
            stderr_buf,
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
            next_seq: 1,
            timeout: DEFAULT_TIMEOUT,
            pending_launch_seq: None,
            session,
            events: VecDeque::new(),
            responses: BTreeMap::new(),
        })
    }

    pub fn set_timeout(&mut self, timeout: Duration) {
        self.timeout = timeout;
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    pub fn stderr_output(&self) -> String {
        self.stderr_buf
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn drain_events(&mut self) -> Vec<LldbDapEvent> {
        self.events.drain(..).collect()
    }

    pub fn initialize(&mut self) -> Result<DapInitializeCapabilities, LldbDapError> {
        let mut args = BTreeMap::new();
        args.insert(
            "clientID".to_string(),
            JsonValue::String("broadsword-debugger-profiler".to_string()),
        );
        args.insert(
            "clientName".to_string(),
            JsonValue::String("Broadsword Debugger Profiler".to_string()),
        );
        args.insert(
            "adapterID".to_string(),
            JsonValue::String("lldb-dap".to_string()),
        );
        args.insert("pathFormat".to_string(), JsonValue::String("path".to_string()));
        args.insert("linesStartAt1".to_string(), JsonValue::Bool(true));
        args.insert("columnsStartAt1".to_string(), JsonValue::Bool(true));
        args.insert("supportsVariableType".to_string(), JsonValue::Bool(true));
        args.insert(
            "supportsRunInTerminalRequest".to_string(),
            JsonValue::Bool(false),
        );

        let seq = self.send_request("initialize", Some(JsonValue::Object(args)))?;
        let resp = self.wait_for_response(seq, "initialize", self.timeout)?;
        ensure_success(&resp)?;

        let supports_configuration_done = resp
            .body
            .get("supportsConfigurationDoneRequest")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let lldb_version = resp
            .body
            .get("$__lldb_version")
            .and_then(JsonValue::as_str)
            .map(str::to_string);

        Ok(DapInitializeCapabilities {
            supports_configuration_done,
            lldb_version,
            raw: resp.body,
        })
    }

    /// Sends a `launch` request for `program` (`stopOnEntry = stop_on_entry`).
    ///
    /// Note: `lldb-dap` emits an `initialized` event after target creation and holds
    /// the `launch` response until [`Self::configuration_done`] is sent, so callers can
    /// issue [`Self::set_breakpoints`] between `launch` and `configuration_done`.
    pub fn launch(&mut self, program: &Path, stop_on_entry: bool) -> Result<(), LldbDapError> {
        let mut args = BTreeMap::new();
        args.insert(
            "program".to_string(),
            JsonValue::String(program.to_string_lossy().into_owned()),
        );
        args.insert("stopOnEntry".to_string(), JsonValue::Bool(stop_on_entry));

        let seq = self.send_request("launch", Some(JsonValue::Object(args)))?;
        let deadline = Instant::now() + self.timeout;
        loop {
            if let Some(resp) = self.responses.remove(&seq) {
                return ensure_success(&resp);
            }
            if let Some(idx) = self
                .events
                .iter()
                .position(|ev| matches!(ev, LldbDapEvent::Initialized))
            {
                self.events.remove(idx);
                self.pending_launch_seq = Some(seq);
                return Ok(());
            }
            self.pump_one(deadline, "launch")?;
        }
    }

    pub fn set_breakpoints(
        &mut self,
        source_path: &Path,
        lines: &[u32],
    ) -> Result<Vec<DapBreakpoint>, LldbDapError> {
        let mut source_obj = BTreeMap::new();
        source_obj.insert(
            "path".to_string(),
            JsonValue::String(dap_path(&source_path.to_string_lossy()).to_owned()),
        );

        let bp_items: Vec<JsonValue> = lines
            .iter()
            .map(|&line| {
                let mut m = BTreeMap::new();
                m.insert("line".to_string(), JsonValue::Int(i64::from(line)));
                JsonValue::Object(m)
            })
            .collect();

        let mut args = BTreeMap::new();
        args.insert("source".to_string(), JsonValue::Object(source_obj));
        args.insert("breakpoints".to_string(), JsonValue::Array(bp_items));

        let seq = self.send_request("setBreakpoints", Some(JsonValue::Object(args)))?;
        let resp = self.wait_for_response(seq, "setBreakpoints", self.timeout)?;
        ensure_success(&resp)?;

        let arr = resp
            .body
            .get("breakpoints")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| LldbDapError::Protocol("setBreakpoints response missing breakpoints".into()))?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            out.push(DapBreakpoint {
                id: item.get("id").and_then(JsonValue::as_u64),
                verified: item
                    .get("verified")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false),
                line: item.get("line").and_then(JsonValue::as_u64),
                column: item.get("column").and_then(JsonValue::as_u64),
                source_path: item
                    .get("source")
                    .and_then(|s| s.get("path"))
                    .and_then(JsonValue::as_str)
                    .map(|path| dap_path(path).to_owned()),
                message: item
                    .get("message")
                    .and_then(JsonValue::as_str)
                    .map(str::to_string),
            });
        }
        Ok(out)
    }

    /// Replaces all breakpoints in `source_path` with `breakpoints` (DAP `setBreakpoints`),
    /// including column, condition, hit-condition and logpoint fields.
    ///
    /// Every line (and column, when set) must be non-zero and every string non-empty,
    /// NUL-free and at most [`DAP_MAX_ARGUMENT_BYTES`]; violations fail with
    /// [`LldbDapError::Protocol`] before any DAP traffic is sent.
    pub fn set_source_breakpoints(
        &mut self,
        source_path: &Path,
        breakpoints: &[DapSourceBreakpoint],
    ) -> Result<Vec<DapBreakpoint>, LldbDapError> {
        let path = source_path.to_string_lossy();
        validate_dap_text("source path", &path)?;
        let mut bp_items = Vec::with_capacity(breakpoints.len());
        for bp in breakpoints {
            if bp.line == 0 {
                return Err(LldbDapError::Protocol(
                    "source breakpoint line must be non-zero".into(),
                ));
            }
            let mut m = BTreeMap::new();
            m.insert("line".to_string(), JsonValue::Int(i64::from(bp.line)));
            if let Some(column) = bp.column {
                if column == 0 {
                    return Err(LldbDapError::Protocol(
                        "source breakpoint column must be non-zero".into(),
                    ));
                }
                m.insert("column".to_string(), JsonValue::Int(i64::from(column)));
            }
            insert_optional_text(
                &mut m,
                "condition",
                "breakpoint condition",
                bp.condition.as_deref(),
            )?;
            insert_optional_text(
                &mut m,
                "hitCondition",
                "breakpoint hit condition",
                bp.hit_condition.as_deref(),
            )?;
            insert_optional_text(
                &mut m,
                "logMessage",
                "logpoint message",
                bp.log_message.as_deref(),
            )?;
            bp_items.push(JsonValue::Object(m));
        }

        let mut source_obj = BTreeMap::new();
        source_obj.insert(
            "path".to_string(),
            JsonValue::String(dap_path(&path).to_owned()),
        );
        let mut args = BTreeMap::new();
        args.insert("source".to_string(), JsonValue::Object(source_obj));
        args.insert("breakpoints".to_string(), JsonValue::Array(bp_items));

        let seq = self.send_request("setBreakpoints", Some(JsonValue::Object(args)))?;
        let resp = self.wait_for_response(seq, "setBreakpoints", self.timeout)?;
        ensure_success(&resp)?;
        parse_dap_breakpoints(&resp)
    }

    /// Replaces all function breakpoints with `breakpoints` (DAP `setFunctionBreakpoints`).
    ///
    /// Names must be non-empty; names and optional conditions must be NUL-free and at most
    /// [`DAP_MAX_ARGUMENT_BYTES`]. Violations fail with [`LldbDapError::Protocol`] before any
    /// DAP traffic is sent.
    pub fn set_function_breakpoints(
        &mut self,
        breakpoints: &[DapFunctionBreakpoint],
    ) -> Result<Vec<DapBreakpoint>, LldbDapError> {
        let mut bp_items = Vec::with_capacity(breakpoints.len());
        for bp in breakpoints {
            validate_dap_text("function breakpoint name", &bp.name)?;
            let mut m = BTreeMap::new();
            m.insert("name".to_string(), JsonValue::String(bp.name.clone()));
            insert_optional_text(
                &mut m,
                "condition",
                "breakpoint condition",
                bp.condition.as_deref(),
            )?;
            insert_optional_text(
                &mut m,
                "hitCondition",
                "breakpoint hit condition",
                bp.hit_condition.as_deref(),
            )?;
            bp_items.push(JsonValue::Object(m));
        }
        let mut args = BTreeMap::new();
        args.insert("breakpoints".to_string(), JsonValue::Array(bp_items));

        let seq = self.send_request("setFunctionBreakpoints", Some(JsonValue::Object(args)))?;
        let resp = self.wait_for_response(seq, "setFunctionBreakpoints", self.timeout)?;
        ensure_success(&resp)?;
        parse_dap_breakpoints(&resp)
    }

    /// Assigns `value` to the variable `name` in container `variables_reference`
    /// (DAP `setVariable`) while the target is stopped.
    ///
    /// `variables_reference` must be non-zero and `name`/`value` non-empty, NUL-free and at
    /// most [`DAP_MAX_ARGUMENT_BYTES`]; violations fail with [`LldbDapError::Protocol`]
    /// before any DAP traffic is sent. Adapter rejections (unknown variable, bad value)
    /// return [`LldbDapError::AdapterError`] and leave the session usable.
    pub fn set_variable(
        &mut self,
        variables_reference: u64,
        name: &str,
        value: &str,
    ) -> Result<DapSetVariableResult, LldbDapError> {
        if variables_reference == 0 {
            return Err(LldbDapError::Protocol(
                "setVariable variables_reference must be non-zero".into(),
            ));
        }
        let variables_reference_json = i64::try_from(variables_reference).map_err(|_| {
            LldbDapError::Protocol("setVariable variables_reference exceeds i64".into())
        })?;
        validate_dap_text("variable name", name)?;
        validate_dap_text("variable value", value)?;

        let mut args = BTreeMap::new();
        args.insert(
            "variablesReference".to_string(),
            JsonValue::Int(variables_reference_json),
        );
        args.insert("name".to_string(), JsonValue::String(name.to_string()));
        args.insert("value".to_string(), JsonValue::String(value.to_string()));

        let seq = self.send_request("setVariable", Some(JsonValue::Object(args)))?;
        let resp = self.wait_for_response(seq, "setVariable", self.timeout)?;
        ensure_success(&resp)?;
        let value = resp
            .body
            .get("value")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| LldbDapError::Protocol("setVariable response missing value".into()))?
            .to_string();
        let var_type = resp
            .body
            .get("type")
            .and_then(JsonValue::as_str)
            .map(str::to_string);
        let variables_reference = resp
            .body
            .get("variablesReference")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0);
        Ok(DapSetVariableResult {
            value,
            var_type,
            variables_reference,
        })
    }

    pub fn configuration_done(&mut self) -> Result<(), LldbDapError> {
        let cd_seq = self.send_request("configurationDone", None)?;
        let cd_resp = self.wait_for_response(cd_seq, "configurationDone", self.timeout)?;

        if let Some(launch_seq) = self.pending_launch_seq.take() {
            let launch_resp = self.wait_for_response(launch_seq, "launch", self.timeout)?;
            ensure_success(&launch_resp)?;
        }
        ensure_success(&cd_resp)
    }

    /// Waits up to `timeout` for the next DAP event matching one of `event_names`.
    /// Non-matching events remain buffered in arrival order for subsequent reads.
    pub fn wait_for_event(
        &mut self,
        event_names: &[&str],
        timeout: Duration,
    ) -> Result<LldbDapEvent, LldbDapError> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(idx) = self
                .events
                .iter()
                .position(|ev| event_names.contains(&ev.event_name()))
            {
                return Ok(self.events.remove(idx).expect("checked index"));
            }
            self.pump_one(
                deadline,
                &format!("wait_for_event({})", event_names.join("|")),
            )?;
        }
    }

    /// Waits up to `timeout` for a `stopped` event, failing early if the target exits first.
    pub fn wait_for_stopped(&mut self, timeout: Duration) -> Result<DapStoppedBody, LldbDapError> {
        match self.wait_for_event(&["stopped", "terminated", "exited"], timeout)? {
            LldbDapEvent::Stopped(body) => Ok(body),
            LldbDapEvent::Exited(body) => Err(LldbDapError::Protocol(format!(
                "target exited with code {} before stopping",
                body.exit_code
            ))),
            LldbDapEvent::Terminated => Err(LldbDapError::Protocol(
                "target terminated before stopping".to_string(),
            )),
            other => Err(LldbDapError::Protocol(format!(
                "unexpected event `{}` while waiting for stop",
                other.event_name()
            ))),
        }
    }

    pub fn threads(&mut self) -> Result<Vec<DapThread>, LldbDapError> {
        let seq = self.send_request("threads", None)?;
        let resp = self.wait_for_response(seq, "threads", self.timeout)?;
        ensure_success(&resp)?;

        let arr = resp
            .body
            .get("threads")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| LldbDapError::Protocol("threads response missing threads array".into()))?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let id = item
                .get("id")
                .and_then(JsonValue::as_u64)
                .ok_or_else(|| LldbDapError::Protocol("thread entry missing id".into()))?;
            let name = item
                .get("name")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string();
            out.push(DapThread { id, name });
        }
        Ok(out)
    }

    pub fn stack_trace(&mut self, thread_id: u64) -> Result<Vec<DapStackFrame>, LldbDapError> {
        let mut args = BTreeMap::new();
        args.insert("threadId".to_string(), JsonValue::Int(thread_id as i64));

        let seq = self.send_request("stackTrace", Some(JsonValue::Object(args)))?;
        let resp = self.wait_for_response(seq, "stackTrace", self.timeout)?;
        ensure_success(&resp)?;

        let arr = resp
            .body
            .get("stackFrames")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| {
                LldbDapError::Protocol("stackTrace response missing stackFrames array".into())
            })?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let id = item
                .get("id")
                .and_then(JsonValue::as_u64)
                .ok_or_else(|| LldbDapError::Protocol("stackFrame missing id".into()))?;
            let name = item
                .get("name")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string();
            let line = item.get("line").and_then(JsonValue::as_u64).unwrap_or(0);
            let column = item.get("column").and_then(JsonValue::as_u64).unwrap_or(0);
            let source = item.get("source").map(|s| DapSource {
                name: s.get("name").and_then(JsonValue::as_str).map(str::to_string),
                path: s
                    .get("path")
                    .and_then(JsonValue::as_str)
                    .map(|path| dap_path(path).to_owned()),
            });
            out.push(DapStackFrame {
                id,
                name,
                line,
                column,
                source,
            });
        }
        Ok(out)
    }

    pub fn scopes(&mut self, frame_id: u64) -> Result<Vec<DapScope>, LldbDapError> {
        let mut args = BTreeMap::new();
        args.insert("frameId".to_string(), JsonValue::Int(frame_id as i64));

        let seq = self.send_request("scopes", Some(JsonValue::Object(args)))?;
        let resp = self.wait_for_response(seq, "scopes", self.timeout)?;
        ensure_success(&resp)?;

        let arr = resp
            .body
            .get("scopes")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| LldbDapError::Protocol("scopes response missing scopes array".into()))?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let name = item
                .get("name")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string();
            let presentation_hint = item
                .get("presentationHint")
                .and_then(JsonValue::as_str)
                .map(str::to_string);
            let variables_reference = item
                .get("variablesReference")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            let expensive = item
                .get("expensive")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            out.push(DapScope {
                name,
                presentation_hint,
                variables_reference,
                expensive,
            });
        }
        Ok(out)
    }

    pub fn variables(&mut self, variables_reference: u64) -> Result<Vec<DapVariable>, LldbDapError> {
        let mut args = BTreeMap::new();
        args.insert(
            "variablesReference".to_string(),
            JsonValue::Int(variables_reference as i64),
        );

        let seq = self.send_request("variables", Some(JsonValue::Object(args)))?;
        let resp = self.wait_for_response(seq, "variables", self.timeout)?;
        ensure_success(&resp)?;

        let arr = resp
            .body
            .get("variables")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| {
                LldbDapError::Protocol("variables response missing variables array".into())
            })?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let name = item
                .get("name")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string();
            let value = item
                .get("value")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string();
            let var_type = item
                .get("type")
                .and_then(JsonValue::as_str)
                .map(str::to_string);
            let variables_reference = item
                .get("variablesReference")
                .and_then(JsonValue::as_u64)
                .unwrap_or(0);
            let evaluate_name = item
                .get("evaluateName")
                .and_then(JsonValue::as_str)
                .map(str::to_string);
            out.push(DapVariable {
                name,
                value,
                var_type,
                variables_reference,
                evaluate_name,
            });
        }
        Ok(out)
    }

    /// Requests one source-level step over on the stopped thread.
    pub fn step_over(&mut self, thread_id: u64) -> Result<(), LldbDapError> {
        let mut args = BTreeMap::new();
        args.insert("threadId".to_string(), JsonValue::Int(thread_id as i64));
        let seq = self.send_request("next", Some(JsonValue::Object(args)))?;
        let resp = self.wait_for_response(seq, "next", self.timeout)?;
        ensure_success(&resp)
    }

    /// Requests one source-level step into the call on the current line (DAP `stepIn`).
    pub fn step_in(&mut self, thread_id: u64) -> Result<(), LldbDapError> {
        self.thread_request("stepIn", thread_id)
    }

    /// Requests a step out of the current function to its caller (DAP `stepOut`).
    pub fn step_out(&mut self, thread_id: u64) -> Result<(), LldbDapError> {
        self.thread_request("stepOut", thread_id)
    }

    /// Asks the adapter to suspend the running target (DAP `pause`). The stop arrives
    /// later as a `stopped` event, normally with reason `pause`.
    pub fn pause(&mut self, thread_id: u64) -> Result<(), LldbDapError> {
        self.thread_request("pause", thread_id)
    }

    /// Evaluates `expression` in `context` (`watch`, `repl`, `hover`, ...), optionally
    /// in the scope of `frame_id` (DAP `evaluate`).
    pub fn evaluate(
        &mut self,
        expression: &str,
        frame_id: Option<u64>,
        context: &str,
    ) -> Result<DapEvaluateResult, LldbDapError> {
        let mut args = BTreeMap::new();
        args.insert(
            "expression".to_string(),
            JsonValue::String(expression.to_string()),
        );
        args.insert("context".to_string(), JsonValue::String(context.to_string()));
        if let Some(frame_id) = frame_id {
            args.insert("frameId".to_string(), JsonValue::Int(frame_id as i64));
        }
        let seq = self.send_request("evaluate", Some(JsonValue::Object(args)))?;
        let resp = self.wait_for_response(seq, "evaluate", self.timeout)?;
        ensure_success(&resp)?;
        let result = resp
            .body
            .get("result")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| LldbDapError::Protocol("evaluate response missing result".into()))?
            .to_string();
        let var_type = resp
            .body
            .get("type")
            .and_then(JsonValue::as_str)
            .map(str::to_string);
        let variables_reference = resp
            .body
            .get("variablesReference")
            .and_then(JsonValue::as_u64)
            .unwrap_or(0);
        Ok(DapEvaluateResult {
            result,
            var_type,
            variables_reference,
        })
    }

    fn thread_request(&mut self, command: &str, thread_id: u64) -> Result<(), LldbDapError> {
        let mut args = BTreeMap::new();
        args.insert("threadId".to_string(), JsonValue::Int(thread_id as i64));
        let seq = self.send_request(command, Some(JsonValue::Object(args)))?;
        let resp = self.wait_for_response(seq, command, self.timeout)?;
        ensure_success(&resp)
    }

    pub fn continue_execution(&mut self, thread_id: u64) -> Result<bool, LldbDapError> {
        let mut args = BTreeMap::new();
        args.insert("threadId".to_string(), JsonValue::Int(thread_id as i64));

        let seq = self.send_request("continue", Some(JsonValue::Object(args)))?;
        let resp = self.wait_for_response(seq, "continue", self.timeout)?;
        ensure_success(&resp)?;

        Ok(resp
            .body
            .get("allThreadsContinued")
            .and_then(JsonValue::as_bool)
            .unwrap_or(true))
    }

    pub fn disconnect(&mut self, terminate_debuggee: bool) -> Result<(), LldbDapError> {
        if self.stdin.is_none() {
            return Ok(());
        }
        let mut args = BTreeMap::new();
        args.insert(
            "terminateDebuggee".to_string(),
            JsonValue::Bool(terminate_debuggee),
        );

        let seq = self.send_request("disconnect", Some(JsonValue::Object(args)))?;
        let resp_res = self.wait_for_response(seq, "disconnect", self.timeout);
        drop(self.stdin.take());

        // Give lldb-dap a brief window to exit cleanly before forcing kill+reap.
        self.reap_child(Duration::from_millis(500));

        match resp_res {
            Ok(resp) => ensure_success(&resp),
            Err(LldbDapError::ProcessExited {
                status: Some(0) | None,
                ..
            }) => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn send_request(
        &mut self,
        command: &str,
        arguments: Option<JsonValue>,
    ) -> Result<u64, LldbDapError> {
        let seq = self.next_seq;
        self.next_seq += 1;

        let mut req = BTreeMap::new();
        req.insert("seq".to_string(), JsonValue::Int(seq as i64));
        req.insert("type".to_string(), JsonValue::String("request".to_string()));
        req.insert(
            "command".to_string(),
            JsonValue::String(command.to_string()),
        );
        if let Some(args) = arguments {
            req.insert("arguments".to_string(), args);
        }

        let json_payload = JsonValue::Object(req).to_json_string();
        let frame = encode_dap_frame(&json_payload);
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| LldbDapError::Protocol("stdin already closed".to_string()))?;
        stdin.write_all(&frame)?;
        stdin.flush()?;
        Ok(seq)
    }

    fn wait_for_response(
        &mut self,
        request_seq: u64,
        command: &str,
        timeout: Duration,
    ) -> Result<DapRawResponse, LldbDapError> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(resp) = self.responses.remove(&request_seq) {
                return Ok(resp);
            }
            self.pump_one(deadline, command)?;
        }
    }

    fn pump_one(&mut self, deadline: Instant, operation: &str) -> Result<(), LldbDapError> {
        let now = Instant::now();
        if now >= deadline {
            return Err(LldbDapError::Timeout {
                operation: operation.to_string(),
                timeout: self.timeout,
            });
        }
        let remaining = deadline.saturating_duration_since(now);
        match self.rx.recv_timeout(remaining) {
            Ok(ReaderPacket::Message(val)) => {
                self.dispatch_incoming(val)?;
                Ok(())
            }
            Ok(ReaderPacket::Eof) => Err(self.eof_error()),
            Ok(ReaderPacket::Error(msg)) => Err(LldbDapError::Protocol(msg)),
            Err(RecvTimeoutError::Timeout) => Err(LldbDapError::Timeout {
                operation: operation.to_string(),
                timeout: remaining,
            }),
            Err(RecvTimeoutError::Disconnected) => Err(self.eof_error()),
        }
    }

    fn dispatch_incoming(&mut self, val: JsonValue) -> Result<(), LldbDapError> {
        if self.session && self.events.len() + self.responses.len() >= 16 {
            return Err(LldbDapError::Protocol("too many pending DAP messages".into()));
        }
        let msg_type = val
            .get("type")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| LldbDapError::Protocol("DAP message missing `type`".to_string()))?;

        match msg_type {
            "response" => {
                let request_seq = val
                    .get("request_seq")
                    .and_then(JsonValue::as_u64)
                    .ok_or_else(|| {
                        LldbDapError::Protocol("DAP response missing `request_seq`".to_string())
                    })?;
                let success = val
                    .get("success")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);
                let command = val
                    .get("command")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("")
                    .to_string();
                let message = val
                    .get("message")
                    .and_then(JsonValue::as_str)
                    .map(str::to_string);
                let body = val.get("body").cloned().unwrap_or(JsonValue::Null);
                self.responses.insert(
                    request_seq,
                    DapRawResponse {
                        success,
                        command,
                        message,
                        body,
                    },
                );
            }
            "event" => {
                let event = val
                    .get("event")
                    .and_then(JsonValue::as_str)
                    .ok_or_else(|| LldbDapError::Protocol("DAP event missing `event`".to_string()))?;
                let body = val.get("body").cloned().unwrap_or(JsonValue::Null);
                if self.session && event == "exited"
                    && body.get("exitCode").and_then(JsonValue::as_i64).is_none()
                {
                    return Err(LldbDapError::Protocol("missing target exit code".into()));
                }
                self.events.push_back(parse_dap_event(event, body));
            }
            "request" => {
                // Reverse request from adapter (e.g. runInTerminal): reply unsupported so it does not stall.
                if let (Some(req_seq), Some(cmd)) = (
                    val.get("seq").and_then(JsonValue::as_u64),
                    val.get("command").and_then(JsonValue::as_str),
                ) {
                    let resp_seq = self.next_seq;
                    self.next_seq += 1;
                    let mut resp = BTreeMap::new();
                    resp.insert("seq".to_string(), JsonValue::Int(resp_seq as i64));
                    resp.insert(
                        "type".to_string(),
                        JsonValue::String("response".to_string()),
                    );
                    resp.insert("request_seq".to_string(), JsonValue::Int(req_seq as i64));
                    resp.insert("success".to_string(), JsonValue::Bool(false));
                    resp.insert("command".to_string(), JsonValue::String(cmd.to_string()));
                    resp.insert(
                        "message".to_string(),
                        JsonValue::String("reverse requests are not supported".to_string()),
                    );
                    if let Some(stdin) = self.stdin.as_mut() {
                        let frame = encode_dap_frame(&JsonValue::Object(resp).to_json_string());
                        let _ = stdin.write_all(&frame);
                        let _ = stdin.flush();
                    }
                }
            }
            other => {
                return Err(LldbDapError::Protocol(format!(
                    "unknown DAP message type `{other}`"
                )));
            }
        }
        Ok(())
    }

    fn eof_error(&mut self) -> LldbDapError {
        let status = self
            .child
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten())
            .and_then(|s| s.code());
        LldbDapError::ProcessExited {
            status,
            stderr: self.stderr_output(),
        }
    }

    fn reap_child(&mut self, grace: Duration) {
        // Release a reader blocked on the bounded queue before waiting for it.
        drop(std::mem::replace(&mut self.rx, mpsc::channel().1));
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + grace;
            let mut exited = false;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => {
                        exited = true;
                        break;
                    }
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    _ => break,
                }
            }
            if !exited {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        let deadline = Instant::now() + Duration::from_millis(250);
        for handle in [self.stdout_thread.take(), self.stderr_thread.take()].into_iter().flatten() {
            // A detached descendant can still hold a pipe after the adapter exits.
            while !handle.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            if handle.is_finished() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for LldbDapClient {
    fn drop(&mut self) {
        drop(self.stdin.take());
        self.reap_child(Duration::from_millis(50));
    }
}

fn ensure_success(resp: &DapRawResponse) -> Result<(), LldbDapError> {
    if resp.success {
        return Ok(());
    }
    let error_format = resp
        .body
        .get("error")
        .and_then(|e| e.get("format"))
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let message = error_format
        .or(resp.message.as_deref())
        .unwrap_or("unknown DAP adapter error")
        .to_string();
    Err(LldbDapError::AdapterError {
        command: resp.command.clone(),
        message,
    })
}

fn parse_dap_event(event: &str, body: JsonValue) -> LldbDapEvent {
    match event {
        "initialized" => LldbDapEvent::Initialized,
        "terminated" => LldbDapEvent::Terminated,
        "stopped" => {
            let reason = body
                .get("reason")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string();
            let thread_id = body.get("threadId").and_then(JsonValue::as_u64);
            let hit_breakpoint_ids = body
                .get("hitBreakpointIds")
                .and_then(JsonValue::as_array)
                .map(|arr| arr.iter().filter_map(JsonValue::as_u64).collect())
                .unwrap_or_default();
            let description = body
                .get("description")
                .and_then(JsonValue::as_str)
                .map(str::to_string);
            let text = body
                .get("text")
                .and_then(JsonValue::as_str)
                .map(str::to_string);
            LldbDapEvent::Stopped(DapStoppedBody {
                reason,
                thread_id,
                hit_breakpoint_ids,
                description,
                text,
            })
        }
        "exited" => {
            let exit_code = body
                .get("exitCode")
                .and_then(JsonValue::as_i64)
                .unwrap_or(-1);
            LldbDapEvent::Exited(DapExitedBody { exit_code })
        }
        "output" => {
            let category = body
                .get("category")
                .and_then(JsonValue::as_str)
                .map(str::to_string);
            let output = body
                .get("output")
                .and_then(JsonValue::as_str)
                .unwrap_or("")
                .to_string();
            LldbDapEvent::Output { category, output }
        }
        _ => LldbDapEvent::Other {
            event: event.to_string(),
            body,
        },
    }
}
