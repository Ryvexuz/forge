use code_editor::json::JsonValue;
use code_editor::lsp::{encode_lsp_message, LspWireDecoder};
use code_editor::{decode_file_uri, EditorConfig};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const OVERALL_TIMEOUT: Duration = Duration::from_secs(45);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(150);

const SAMPLE_CARGO_TOML: &str = "\
[package]
name = \"node210_rust_lsp_probe\"
version = \"0.1.0\"
edition = \"2021\"

[workspace]
";

const SAMPLE_LIB_RS: &str = "\
pub struct Solver {
    pub value: i32,
}

impl Solver {
    pub fn compute(&self, x: i32) -> i32 {
        self.value + x
    }
}

pub fn demo(s: &Solver) -> i32 {
    s.compute(2)
}

pub fn complete_probe(s: &Solver) {
    s.
}
";

pub fn run_rust_lsp(config: &EditorConfig, corrupt_query: bool) -> Result<(), String> {
    let repo_root = find_repo_root()?;
    let rust_analyzer = locate_rust_analyzer(config, &repo_root)?;
    let staged = StagedProject::create(&repo_root)?;

    let root_uri = path_to_file_uri(&staged.root)?;
    let lib_uri = path_to_file_uri(&staged.lib_rs)?;

    let mut client = LspClient::spawn(&rust_analyzer, &staged.root, config)?;
    let deadline = Instant::now() + OVERALL_TIMEOUT;

    let res = run_rust_lsp_exchange(&mut client, &staged, &root_uri, &lib_uri, corrupt_query, deadline);
    let shutdown_res = client.shutdown();

    match (res, shutdown_res) {
        (Ok((def_line, completions)), Ok(())) => {
            println!("NODE210 rust-lsp PASS definition_line={def_line} completions={completions}");
            Ok(())
        }
        (Err(e), _) => Err(e),
        (Ok(_), Err(se)) => Err(se),
    }
}

pub fn run_ll_lsp(config: &EditorConfig) -> Result<(), String> {
    let _ = config.ll_server_exe.as_deref();
    Err("NODE210 ll-lsp FAIL: blocked pending Lazlo's Language grammar and server".to_string())
}

fn run_rust_lsp_exchange(
    client: &mut LspClient,
    staged: &StagedProject,
    root_uri: &str,
    lib_uri: &str,
    corrupt_query: bool,
    deadline: Instant,
) -> Result<(u32, usize), String> {
    let init_params = json_obj([
        ("processId", JsonValue::Integer(std::process::id() as i64)),
        ("rootUri", JsonValue::String(root_uri.to_string())),
        ("capabilities", json_obj([])),
    ]);
    let init_id = client.send_request("initialize", init_params)?;
    let _init_result = client
        .wait_response(init_id, deadline)
        .map_err(|e| format!("{e} | {}", client.diagnostics_summary()))?;

    client.send_notification("initialized", json_obj([]))?;

    let did_open_params = json_obj([(
        "textDocument",
        json_obj([
            ("uri", JsonValue::String(lib_uri.to_string())),
            ("languageId", JsonValue::String("rust".to_string())),
            ("version", JsonValue::Integer(1)),
            ("text", JsonValue::String(SAMPLE_LIB_RS.to_string())),
        ]),
    )]);
    client.send_notification("textDocument/didOpen", did_open_params)?;

    if corrupt_query {
        return run_corrupt_query(client, staged, lib_uri, deadline);
    }

    let def_line_zero_based = poll_definition(client, staged, lib_uri, deadline)?;
    let completion_count = poll_completion(client, staged, lib_uri, deadline)?;
    Ok((def_line_zero_based + 1, completion_count))
}

fn run_corrupt_query(
    client: &mut LspClient,
    staged: &StagedProject,
    lib_uri: &str,
    deadline: Instant,
) -> Result<(u32, usize), String> {
    let corrupt_params = text_doc_pos_params(lib_uri, 9_999, 9_999);
    loop {
        let def_id = client.send_request("textDocument/definition", corrupt_params.clone())?;
        match client.wait_response(def_id, deadline) {
            Ok(result) => {
                if let Some((uri, line)) = extract_definition_target(&result) {
                    if paths_refer_to_same_file(&uri, &staged.lib_rs)
                        && line == staged.compute_def_line
                    {
                        return Err(
                            "NODE210 rust-lsp FAIL: corrupt offset unexpectedly resolved compute definition"
                                .to_string(),
                        );
                    }
                }
                return Err(
                    "NODE210 rust-lsp FAIL: corrupt query at line=9999 col=9999 did not resolve valid symbol"
                        .to_string(),
                );
            }
            Err(ResponseError::Transient(_)) => {
                if Instant::now() >= deadline {
                    return Err(format!(
                        "NODE210 rust-lsp FAIL: corrupt query timed out | {}",
                        client.diagnostics_summary()
                    ));
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(ResponseError::Fatal(err)) => {
                return Err(format!("NODE210 rust-lsp FAIL: corrupt query rejected: {err}"));
            }
        }
    }
}

fn poll_definition(
    client: &mut LspClient,
    staged: &StagedProject,
    lib_uri: &str,
    deadline: Instant,
) -> Result<u32, String> {
    let mut last_note = String::from("none");
    loop {
        let params = text_doc_pos_params(lib_uri, staged.def_query_line, staged.def_query_char);
        let req_id = client.send_request("textDocument/definition", params)?;
        match client.wait_response(req_id, deadline) {
            Ok(result) => {
                if let Some((uri, line)) = extract_definition_target(&result) {
                    if !paths_refer_to_same_file(&uri, &staged.lib_rs) {
                        return Err(format!(
                            "NODE210 rust-lsp FAIL: definition pointed to unexpected URI '{uri}'"
                        ));
                    }
                    if line != staged.compute_def_line {
                        return Err(format!(
                            "NODE210 rust-lsp FAIL: definition line mismatch (got 0-based {line}, expected {})",
                            staged.compute_def_line
                        ));
                    }
                    return Ok(line);
                }
                last_note = format!("empty:{result:?}");
            }
            Err(ResponseError::Transient(msg)) => {
                last_note = format!("transient:{msg}");
            }
            Err(ResponseError::Fatal(e)) => {
                return Err(format!("{e} (last={last_note}) | {}", client.diagnostics_summary()));
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "NODE210 rust-lsp FAIL: timed out waiting for non-empty textDocument/definition (last={last_note}) | {}",
                client.diagnostics_summary()
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn poll_completion(
    client: &mut LspClient,
    staged: &StagedProject,
    lib_uri: &str,
    deadline: Instant,
) -> Result<usize, String> {
    let mut last_note = String::from("none");
    loop {
        let params = text_doc_pos_params(lib_uri, staged.comp_query_line, staged.comp_query_char);
        let req_id = client.send_request("textDocument/completion", params)?;
        match client.wait_response(req_id, deadline) {
            Ok(result) => {
                let labels = extract_completion_labels(&result);
                let has_compute = labels.iter().any(|l| completion_matches(l, "compute"));
                let has_value = labels.iter().any(|l| completion_matches(l, "value"));
                if has_compute && has_value {
                    return Ok(labels.len());
                }
                last_note = format!("labels:{labels:?}");
            }
            Err(ResponseError::Transient(msg)) => {
                last_note = format!("transient:{msg}");
            }
            Err(ResponseError::Fatal(e)) => {
                return Err(format!("{e} (last={last_note}) | {}", client.diagnostics_summary()));
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "NODE210 rust-lsp FAIL: timed out waiting for completion items 'compute' and 'value' (last={last_note}) | {}",
                client.diagnostics_summary()
            ));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

fn completion_matches(label: &str, expected: &str) -> bool {
    label == expected
        || label
            .strip_prefix(expected)
            .is_some_and(|rest| rest.starts_with('('))
}

fn extract_definition_target(result: &JsonValue) -> Option<(String, u32)> {
    let loc = match result {
        JsonValue::Null => return None,
        JsonValue::Array(arr) => arr.first()?,
        JsonValue::Object(_) => result,
        _ => return None,
    };

    if let Some(uri) = loc.get("uri").and_then(JsonValue::as_str) {
        let line = loc
            .get("range")
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("line"))
            .and_then(JsonValue::as_u64)?;
        return Some((uri.to_string(), u32::try_from(line).ok()?));
    }

    if let Some(uri) = loc.get("targetUri").and_then(JsonValue::as_str) {
        let range = loc
            .get("targetSelectionRange")
            .or_else(|| loc.get("targetRange"))?;
        let line = range
            .get("start")
            .and_then(|s| s.get("line"))
            .and_then(JsonValue::as_u64)?;
        return Some((uri.to_string(), u32::try_from(line).ok()?));
    }

    None
}

fn extract_completion_labels(result: &JsonValue) -> Vec<String> {
    let items: &[JsonValue] = match result {
        JsonValue::Array(arr) => arr.as_slice(),
        JsonValue::Object(obj) => match obj.get("items").and_then(JsonValue::as_array) {
            Some(arr) => arr,
            None => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    items
        .iter()
        .filter_map(|item| {
            item.get("filterText")
                .or_else(|| item.get("label"))
                .and_then(JsonValue::as_str)
                .map(ToString::to_string)
        })
        .collect()
}

fn find_repo_root() -> Result<PathBuf, String> {
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(found) = walk_for_broadsword_toml(&cwd) {
            return Ok(found);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            if let Some(found) = walk_for_broadsword_toml(dir) {
                return Ok(found);
            }
        }
    }
    Err("NODE210 rust-lsp FAIL: could not locate repo root (forge.toml)".to_string())
}

fn walk_for_broadsword_toml(start: &Path) -> Option<PathBuf> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        if dir.join("forge.toml").is_file() || (dir.join("Cargo.toml").is_file() && dir.join("core").is_dir()) {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

fn locate_rust_analyzer(config: &EditorConfig, repo_root: &Path) -> Result<PathBuf, String> {
    if let Some(ref exe) = config.rust_server_exe {
        let direct = Path::new(exe);
        if direct.is_file() {
            return Ok(direct.to_path_buf());
        }
        let under_root = repo_root.join(exe);
        if under_root.is_file() {
            return Ok(under_root);
        }
    }

    if let Ok(output) = Command::new("rustup")
        .args(["which", "rust-analyzer"])
        .stderr(Stdio::null())
        .output()
    {
        if output.status.success() {
            let candidate = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !candidate.is_empty() {
                let p = PathBuf::from(&candidate);
                if p.is_file() {
                    return Ok(p);
                }
            }
        }
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        let names: &[&str] = if cfg!(windows) {
            &["rust-analyzer.exe", "rust-analyzer"]
        } else {
            &["rust-analyzer"]
        };
        for dir in std::env::split_paths(&path_var) {
            for name in names {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }

    Err(
        "NODE210 rust-lsp FAIL: could not locate rust-analyzer via config.rust_server_exe, `rustup which rust-analyzer`, or PATH"
            .to_string(),
    )
}

struct StagedProject {
    root: PathBuf,
    lib_rs: PathBuf,
    compute_def_line: u32,
    def_query_line: u32,
    def_query_char: u32,
    comp_query_line: u32,
    comp_query_char: u32,
}

impl StagedProject {
    fn create(repo_root: &Path) -> Result<Self, String> {
        let root = repo_root.join("scratch").join("node210-rust-lsp");
        let src_dir = root.join("src");
        std::fs::create_dir_all(&src_dir)
            .map_err(|e| format!("NODE210 rust-lsp FAIL: failed to create {}: {e}", src_dir.display()))?;

        let cargo_toml = root.join("Cargo.toml");
        std::fs::write(&cargo_toml, SAMPLE_CARGO_TOML)
            .map_err(|e| format!("NODE210 rust-lsp FAIL: failed to write {}: {e}", cargo_toml.display()))?;

        let lib_rs = src_dir.join("lib.rs");
        std::fs::write(&lib_rs, SAMPLE_LIB_RS)
            .map_err(|e| format!("NODE210 rust-lsp FAIL: failed to write {}: {e}", lib_rs.display()))?;

        let compute_def_line = find_line_col(SAMPLE_LIB_RS, "pub fn compute")?.0;
        let (def_query_line, def_col) = find_line_col(SAMPLE_LIB_RS, "s.compute(2)")?;
        let (comp_query_line, comp_col) = find_exact_trimmed_line(SAMPLE_LIB_RS, "s.")?;

        Ok(Self {
            root,
            lib_rs,
            compute_def_line,
            def_query_line,
            def_query_char: def_col + 3,
            comp_query_line,
            comp_query_char: comp_col + 2,
        })
    }
}

impl Drop for StagedProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn find_exact_trimmed_line(text: &str, trimmed_needle: &str) -> Result<(u32, u32), String> {
    for (line_idx, line) in text.lines().enumerate() {
        if line.trim() == trimmed_needle {
            let byte_col = line.find(trimmed_needle).unwrap_or(0);
            let line_u32 = u32::try_from(line_idx)
                .map_err(|_| "NODE210 rust-lsp FAIL: line index overflow".to_string())?;
            let char_col = u32::try_from(line[..byte_col].encode_utf16().count())
                .map_err(|_| "NODE210 rust-lsp FAIL: col index overflow".to_string())?;
            return Ok((line_u32, char_col));
        }
    }
    Err(format!(
        "NODE210 rust-lsp FAIL: internal fixture error missing exact line '{trimmed_needle}'"
    ))
}

fn find_line_col(text: &str, needle: &str) -> Result<(u32, u32), String> {
    for (line_idx, line) in text.lines().enumerate() {
        if let Some(byte_col) = line.find(needle) {
            let line_u32 = u32::try_from(line_idx)
                .map_err(|_| "NODE210 rust-lsp FAIL: line index overflow".to_string())?;
            let char_col = u32::try_from(line[..byte_col].encode_utf16().count())
                .map_err(|_| "NODE210 rust-lsp FAIL: col index overflow".to_string())?;
            return Ok((line_u32, char_col));
        }
    }
    Err(format!(
        "NODE210 rust-lsp FAIL: internal fixture error missing '{needle}'"
    ))
}

fn path_to_file_uri(path: &Path) -> Result<String, String> {
    let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = abs.to_string_lossy();
    let stripped = if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.into_owned()
    };
    let forward = stripped.replace('\\', "/");
    let bytes = forward.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = bytes[0] as char;
        let tail = &forward[2..];
        Ok(format!("file:///{drive}%3A{tail}"))
    } else if forward.starts_with('/') {
        Ok(format!("file://{forward}"))
    } else {
        Err(format!(
            "NODE210 rust-lsp FAIL: cannot form file URI from relative path '{}'",
            path.display()
        ))
    }
}

fn paths_refer_to_same_file(uri: &str, expected: &Path) -> bool {
    let Ok(decoded) = decode_file_uri(uri) else {
        return false;
    };
    let trimmed = if decoded.len() >= 3
        && decoded.as_bytes()[0] == b'/'
        && decoded.as_bytes()[1].is_ascii_alphabetic()
        && decoded.as_bytes()[2] == b':'
    {
        &decoded[1..]
    } else {
        decoded.as_str()
    };
    let uri_path = PathBuf::from(trimmed);
    let uri_norm = normalize_comparable_path(&uri_path);
    let exp_norm = normalize_comparable_path(expected);
    if cfg!(windows) {
        uri_norm.eq_ignore_ascii_case(&exp_norm)
    } else {
        uri_norm == exp_norm
    }
}

fn normalize_comparable_path(path: &Path) -> String {
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = canon.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    stripped.replace('\\', "/")
}

enum ResponseError {
    Transient(String),
    Fatal(String),
}

impl std::fmt::Display for ResponseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transient(s) | Self::Fatal(s) => f.write_str(s),
        }
    }
}

enum ReaderMsg {
    Json(JsonValue),
    Error(String),
    Eof,
}

struct LspClient {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<ReaderMsg>,
    reader_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    notifications: Vec<String>,
    next_id: i64,
    terminated: bool,
}

impl LspClient {
    fn spawn(exe: &Path, workdir: &Path, config: &EditorConfig) -> Result<Self, String> {
        let mut cmd = Command::new(exe);
        cmd.current_dir(workdir)
            .env_remove("CARGO_TARGET_DIR")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "NODE210 rust-lsp FAIL: failed to spawn {}: {e}",
                exe.display()
            )
        })?;

        let stdin = child.stdin.take().ok_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            "NODE210 rust-lsp FAIL: child stdin pipe unavailable".to_string()
        })?;

        let stdout = child.stdout.take().ok_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            "NODE210 rust-lsp FAIL: child stdout pipe unavailable".to_string()
        })?;

        let stderr = child.stderr.take().ok_or_else(|| {
            let _ = child.kill();
            let _ = child.wait();
            "NODE210 rust-lsp FAIL: child stderr pipe unavailable".to_string()
        })?;

        let (tx, rx) = mpsc::channel();
        let header_bytes = config.header_bytes;
        let message_bytes = config.message_bytes;
        let json_depth = config.json_depth;

        let reader_thread = std::thread::spawn(move || {
            let mut reader = stdout;
            let mut decoder = LspWireDecoder::new(header_bytes, message_bytes);
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => {
                        if let Err(err) = decoder.finish() {
                            let _ = tx.send(ReaderMsg::Error(err.to_string()));
                        } else {
                            let _ = tx.send(ReaderMsg::Eof);
                        }
                        break;
                    }
                    Ok(n) => match decoder.feed_json(&buf[..n], json_depth) {
                        Ok(msgs) => {
                            for msg in msgs {
                                if tx.send(ReaderMsg::Json(msg)).is_err() {
                                    return;
                                }
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(ReaderMsg::Error(err.to_string()));
                            break;
                        }
                    },
                    Err(e) => {
                        let _ = tx.send(ReaderMsg::Error(e.to_string()));
                        break;
                    }
                }
            }
        });

        let stderr_tail = Arc::new(Mutex::new(Vec::new()));
        let stderr_buf = Arc::clone(&stderr_tail);
        let stderr_thread = std::thread::spawn(move || {
            let mut reader = stderr;
            let mut chunk = [0u8; 2048];
            const MAX_TAIL: usize = 4096;
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Ok(mut guard) = stderr_buf.lock() {
                            guard.extend_from_slice(&chunk[..n]);
                            if guard.len() > MAX_TAIL {
                                let excess = guard.len() - MAX_TAIL;
                                guard.drain(..excess);
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            child,
            stdin: Some(stdin),
            rx,
            reader_thread: Some(reader_thread),
            stderr_thread: Some(stderr_thread),
            stderr_tail,
            notifications: Vec::new(),
            next_id: 1,
            terminated: false,
        })
    }

    fn diagnostics_summary(&self) -> String {
        let stderr_str = self
            .stderr_tail
            .lock()
            .map(|g| String::from_utf8_lossy(&g).trim().to_string())
            .unwrap_or_default();
        format!(
            "notifications={:?} stderr={:?}",
            self.notifications, stderr_str
        )
    }

    fn send_json(&mut self, msg: &JsonValue) -> Result<(), String> {
        let bytes = encode_lsp_message(msg)
            .map_err(|e| format!("NODE210 rust-lsp FAIL: LSP encode error: {e}"))?;
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| "NODE210 rust-lsp FAIL: child stdin closed".to_string())?;
        stdin
            .write_all(&bytes)
            .and_then(|()| stdin.flush())
            .map_err(|e| format!("NODE210 rust-lsp FAIL: failed writing to child stdin: {e}"))
    }

    fn send_request(&mut self, method: &str, params: JsonValue) -> Result<i64, String> {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json_obj([
            ("jsonrpc", JsonValue::String("2.0".to_string())),
            ("id", JsonValue::Integer(id)),
            ("method", JsonValue::String(method.to_string())),
            ("params", params),
        ]);
        self.send_json(&msg)?;
        Ok(id)
    }

    fn send_notification(&mut self, method: &str, params: JsonValue) -> Result<(), String> {
        let msg = json_obj([
            ("jsonrpc", JsonValue::String("2.0".to_string())),
            ("method", JsonValue::String(method.to_string())),
            ("params", params),
        ]);
        self.send_json(&msg)
    }

    fn wait_response(
        &mut self,
        expected_id: i64,
        deadline: Instant,
    ) -> Result<JsonValue, ResponseError> {
        loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(ResponseError::Fatal(format!(
                    "NODE210 rust-lsp FAIL: timed out waiting for LSP response id={expected_id}"
                )));
            }
            let msg = match self.rx.recv_timeout(rem) {
                Ok(ReaderMsg::Json(val)) => val,
                Ok(ReaderMsg::Error(e)) => {
                    return Err(ResponseError::Fatal(format!(
                        "NODE210 rust-lsp FAIL: LSP wire error: {e}"
                    )));
                }
                Ok(ReaderMsg::Eof) => {
                    return Err(ResponseError::Fatal(format!(
                        "NODE210 rust-lsp FAIL: rust-analyzer closed stdout while waiting for id={expected_id}"
                    )));
                }
                Err(RecvTimeoutError::Timeout) => {
                    return Err(ResponseError::Fatal(format!(
                        "NODE210 rust-lsp FAIL: timed out waiting for LSP response id={expected_id}"
                    )));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(ResponseError::Fatal(
                        "NODE210 rust-lsp FAIL: rust-analyzer stdout reader disconnected"
                            .to_string(),
                    ));
                }
            };

            let Some(obj) = msg.as_object() else {
                continue;
            };

            if let Some(method_val) = obj.get("method") {
                if let Some(method) = method_val.as_str() {
                    if self.notifications.len() < 16 {
                        self.notifications.push(format!(
                            "{method}:{}",
                            obj.get("params")
                                .and_then(|p| p.to_json_string().ok())
                                .unwrap_or_default()
                        ));
                    }
                }
                if let Some(req_id) = obj.get("id").filter(|v| !matches!(v, JsonValue::Null)) {
                    let reply = json_obj([
                        ("jsonrpc", JsonValue::String("2.0".to_string())),
                        ("id", req_id.clone()),
                        ("result", JsonValue::Null),
                    ]);
                    self.send_json(&reply).map_err(ResponseError::Fatal)?;
                }
                continue;
            }

            let Some(id) = obj.get("id").and_then(JsonValue::as_i64) else {
                continue;
            };
            if id != expected_id {
                continue;
            }

            if let Some(err_val) = obj.get("error").filter(|v| !matches!(v, JsonValue::Null)) {
                let err_code = err_val.get("code").and_then(JsonValue::as_i64);
                let err_msg = err_val
                    .get("message")
                    .and_then(JsonValue::as_str)
                    .unwrap_or("unknown JSON-RPC error");
                if matches!(err_code, Some(-32801 | -32800)) {
                    return Err(ResponseError::Transient(format!(
                        "code={err_code:?} {err_msg}"
                    )));
                }
                return Err(ResponseError::Fatal(format!(
                    "NODE210 rust-lsp FAIL: JSON-RPC error for id={expected_id} (code={err_code:?}): {err_msg}"
                )));
            }

            return Ok(obj.get("result").cloned().unwrap_or(JsonValue::Null));
        }
    }

    fn shutdown(&mut self) -> Result<(), String> {
        if self.terminated {
            return Ok(());
        }
        let shut_deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        let shut_res = self
            .send_request("shutdown", JsonValue::Null)
            .and_then(|id| {
                self.wait_response(id, shut_deadline)
                    .map_err(|e| e.to_string())
            })
            .and_then(|_| self.send_notification("exit", JsonValue::Null));

        drop(self.stdin.take());

        let exit_res = if shut_res.is_ok() {
            wait_for_child_exit(&mut self.child, SHUTDOWN_TIMEOUT)
        } else {
            let _ = self.child.kill();
            let _ = self.child.wait();
            Ok(())
        };

        self.terminated = true;
        if let Some(h) = self.reader_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.stderr_thread.take() {
            let _ = h.join();
        }

        shut_res?;
        exit_res
    }

    fn force_kill(&mut self) {
        if self.terminated {
            return;
        }
        self.terminated = true;
        drop(self.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(h) = self.reader_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.stderr_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for LspClient {
    fn drop(&mut self) {
        self.force_kill();
    }
}

fn wait_for_child_exit(child: &mut Child, timeout: Duration) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(format!(
                        "NODE210 rust-lsp FAIL: rust-analyzer exited with {status}"
                    ));
                }
                return Ok(());
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(
                        "NODE210 rust-lsp FAIL: timed out waiting for rust-analyzer exit"
                            .to_string(),
                    );
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "NODE210 rust-lsp FAIL: failed waiting for rust-analyzer: {e}"
                ));
            }
        }
    }
}

fn json_obj<const N: usize>(entries: [(&str, JsonValue); N]) -> JsonValue {
    let mut map = BTreeMap::new();
    for (k, v) in entries {
        map.insert(k.to_string(), v);
    }
    JsonValue::Object(map)
}

fn text_doc_pos_params(uri: &str, line: u32, character: u32) -> JsonValue {
    json_obj([
        (
            "textDocument",
            json_obj([("uri", JsonValue::String(uri.to_string()))]),
        ),
        (
            "position",
            json_obj([
                ("line", JsonValue::Integer(line as i64)),
                ("character", JsonValue::Integer(character as i64)),
            ]),
        ),
    ])
}
