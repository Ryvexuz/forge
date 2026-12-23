//! Shared process transport for Studio MCP integration tests.
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use agent_api::mcp::json_obj;
use agent_api::{JsonValue, parse_json, to_json_canonical};
use desktop_studio::agent_stdio::{MAX_LINE_BYTES, TOOL_CAPABILITIES};
use desktop_studio::agent_studio_tools::TOOL_RUN_VERB;

const REPLY_TIMEOUT: Duration = Duration::from_secs(120);

const STUDIO_BIN: &str = env!("CARGO_BIN_EXE_broadsword-studio");
const MCP_PROTOCOL_VERSION: &str = "2025-06-18";

/// Isolated temp folder removed on drop, keeping `--out` and `FORGE_SCRATCH_DIR` contained.
pub struct Scratch {
    root: PathBuf,
    pub cwd: PathBuf,
    pub out: PathBuf,
    pub shared_scratch: PathBuf,
}

impl Scratch {
    pub fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "bs-w21c-agent-studios-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let cwd = root.join("cwd");
        let out = root.join("out");
        let shared_scratch = root.join("shared-scratch");
        fs::create_dir_all(&cwd).expect("create cwd");
        Self {
            root,
            cwd,
            out,
            shared_scratch,
        }
    }

    pub fn entries(&self) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut stack = vec![self.root.clone()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).expect("read dir") {
                let path = entry.expect("dir entry").path();
                if path.is_dir() {
                    stack.push(path.clone());
                }
                found.push(path);
            }
        }
        found.sort();
        found
    }

    pub fn assert_contained_in_out(&self) {
        for path in self.entries() {
            assert!(
                path.starts_with(&self.out) || path == self.cwd,
                "unexpected file outside --out: {}",
                path.display()
            );
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

pub fn s(text: &str) -> JsonValue {
    JsonValue::String(text.into())
}

pub fn str_array(items: &[&str]) -> JsonValue {
    JsonValue::Array(items.iter().map(|item| s(item)).collect())
}

fn json_request(id: Option<i64>, method: &str, params: JsonValue) -> String {
    let mut fields = vec![
        ("jsonrpc", s("2.0")),
        ("method", s(method)),
        ("params", params),
    ];
    if let Some(id) = id {
        fields.push(("id", JsonValue::Int(id)));
    }
    to_json_canonical(&json_obj(fields)).expect("serialize JSON-RPC request")
}

/// Interactive JSON-RPC 2.0 client connected to a real `broadsword-studio --agent` process.
pub struct AgentSessionClient {
    child: Child,
    stdin: Option<ChildStdin>,
    replies: Receiver<io::Result<String>>,
    stderr: Receiver<Vec<u8>>,
    pub last_reply_bytes: usize,
    next_id: i64,
}

impl AgentSessionClient {
    pub fn spawn(scratch: &Scratch, args: &[&str]) -> Self {
        let mut child = Command::new(STUDIO_BIN)
            .args(args)
            .current_dir(&scratch.cwd)
            .env("FORGE_SCRATCH_DIR", &scratch.shared_scratch)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn broadsword-studio --agent");
        let stdin = child.stdin.take();
        let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut errors = child.stderr.take().expect("piped stderr");
        let (tx, replies) = mpsc::sync_channel(1);
        thread::spawn(move || {
            loop {
                let mut line = String::new();
                let read = stdout
                    .by_ref()
                    .take(MAX_LINE_BYTES as u64 + 1)
                    .read_line(&mut line);
                match read {
                    Ok(0) => break,
                    Ok(bytes) if bytes > MAX_LINE_BYTES || !line.ends_with('\n') => {
                        let _ = tx.send(Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "oversized or unterminated response",
                        )));
                        break;
                    }
                    Err(error) => {
                        let _ = tx.send(Err(error));
                        break;
                    }
                    Ok(_) => {
                        if tx.send(Ok(line)).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        // Drain stderr concurrently. A full pipe must never stop a valid reply.
        let (err_tx, stderr) = mpsc::channel();
        thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = errors
                .by_ref()
                .take(MAX_LINE_BYTES as u64)
                .read_to_end(&mut bytes);
            let _ = io::copy(&mut errors, &mut io::sink());
            let _ = err_tx.send(bytes);
        });
        Self {
            child,
            stdin,
            replies,
            stderr,
            next_id: 1,
            last_reply_bytes: 0,
        }
    }

    fn write_line(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("open stdin");
        writeln!(stdin, "{line}").expect("write request");
        stdin.flush().expect("flush request");
    }

    fn terminate(&mut self) {
        self.stdin.take();
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn receive(&mut self, timeout: Duration) -> io::Result<String> {
        let result = match self.replies.recv_timeout(timeout) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => Err(io::ErrorKind::TimedOut.into()),
            Err(RecvTimeoutError::Disconnected) => Err(io::ErrorKind::UnexpectedEof.into()),
        };
        if result.is_err() {
            self.terminate();
        }
        result
    }

    /// Withhold a newline from a real Studio child. A timeout must close its
    /// input and reap it, even when a test cannot complete a request.
    pub fn verify_stalled_read_cleanup(&mut self) {
        let stdin = self.stdin.as_mut().unwrap();
        stdin.write_all(b"{").unwrap();
        stdin.flush().unwrap();
        let error = self.receive(Duration::from_millis(150)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(self.stdin.is_none());
        assert!(self.child.try_wait().unwrap().is_some());
    }

    fn send_notification(&mut self, method: &str, params: JsonValue) {
        let line = json_request(None, method, params);
        self.write_line(&line);
    }

    pub fn request(&mut self, method: &str, params: JsonValue) -> JsonValue {
        let id = self.next_id;
        self.next_id += 1;
        let line = json_request(Some(id), method, params);
        self.write_line(&line);
        let reply_line = self.receive(REPLY_TIMEOUT).unwrap_or_else(|error| {
            let details = self
                .stderr
                .recv_timeout(Duration::from_secs(1))
                .unwrap_or_default();
            panic!(
                "response {id} for {method}: {error}, stderr={}",
                String::from_utf8_lossy(&details)
            );
        });
        let bytes = reply_line.len();
        self.last_reply_bytes = bytes;
        assert!(bytes > 0, "unexpected EOF waiting for reply to id={id}");
        let reply = parse_json(&reply_line).expect("parse JSON-RPC reply");
        assert_eq!(
            reply.get("jsonrpc").and_then(JsonValue::as_str),
            Some("2.0"),
            "missing jsonrpc 2.0: {reply:?}"
        );
        assert_eq!(
            reply.get("id").and_then(JsonValue::as_i64),
            Some(id),
            "reply id mismatch: {reply:?}"
        );
        reply
    }

    pub fn initialize(&mut self) -> JsonValue {
        let reply = self.request(
            "initialize",
            json_obj(vec![("protocolVersion", s(MCP_PROTOCOL_VERSION))]),
        );
        let result = reply
            .get("result")
            .unwrap_or_else(|| panic!("initialize failed: {reply:?}"))
            .clone();
        assert_eq!(
            result.get("protocolVersion").and_then(JsonValue::as_str),
            Some(MCP_PROTOCOL_VERSION)
        );
        assert_eq!(
            result
                .get("serverInfo")
                .and_then(|info| info.get("name"))
                .and_then(JsonValue::as_str),
            Some("broadsword-studio")
        );
        self.send_notification("notifications/initialized", json_obj(vec![]));
        result
    }

    pub fn tools_list(&mut self) -> Vec<JsonValue> {
        let reply = self.request("tools/list", json_obj(vec![]));
        reply
            .get("result")
            .and_then(|r| r.get("tools"))
            .and_then(JsonValue::as_array)
            .unwrap_or_else(|| panic!("tools/list failed: {reply:?}"))
            .to_vec()
    }

    pub fn call_tool_raw(&mut self, name: &str, arguments: JsonValue) -> JsonValue {
        self.request(
            "tools/call",
            json_obj(vec![("name", s(name)), ("arguments", arguments)]),
        )
    }

    pub fn call_tool_ok(&mut self, name: &str, arguments: JsonValue) -> JsonValue {
        let reply = self.call_tool_raw(name, arguments);
        let result = reply
            .get("result")
            .unwrap_or_else(|| panic!("{name} returned error: {reply:?}"));
        assert_eq!(
            result.get("isError").and_then(JsonValue::as_bool),
            Some(false),
            "{name} reported tool error: {result:?}"
        );
        result
            .get("structuredContent")
            .unwrap_or_else(|| panic!("{name} missing structuredContent: {result:?}"))
            .clone()
    }

    pub fn call_tool_failed(&mut self, name: &str, arguments: JsonValue) -> String {
        let reply = self.call_tool_raw(name, arguments);
        let result = reply.get("result").unwrap_or_else(|| {
            panic!("{name} returned RPC error instead of tool error: {reply:?}")
        });
        assert_eq!(
            result.get("isError").and_then(JsonValue::as_bool),
            Some(true),
            "{name} unexpectedly succeeded: {result:?}"
        );
        result
            .get("content")
            .and_then(JsonValue::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("text"))
            .and_then(JsonValue::as_str)
            .unwrap_or_else(|| panic!("{name} missing error text: {result:?}"))
            .to_owned()
    }

    pub fn call_tool_rpc_error(&mut self, name: &str, arguments: JsonValue) -> (i64, String) {
        let reply = self.call_tool_raw(name, arguments);
        let error = reply
            .get("error")
            .unwrap_or_else(|| panic!("{name} unexpectedly succeeded: {reply:?}"));
        (
            error.get("code").and_then(JsonValue::as_i64).expect("code"),
            error
                .get("message")
                .and_then(JsonValue::as_str)
                .expect("message")
                .to_owned(),
        )
    }

    pub fn run_verb_ok(&mut self, verb: &str, args: &[&str]) -> JsonValue {
        self.call_tool_ok(
            TOOL_RUN_VERB,
            json_obj(vec![("verb", s(verb)), ("args", str_array(args))]),
        )
    }

    pub fn run_verb_reply(&mut self, verb: &str, args: &[&str]) -> String {
        let result = self.run_verb_ok(verb, args);
        result
            .get("replies")
            .and_then(JsonValue::as_array)
            .and_then(|arr| arr.first())
            .and_then(JsonValue::as_str)
            .unwrap_or_else(|| panic!("{verb} {args:?} missing reply: {result:?}"))
            .to_owned()
    }

    pub fn run_verb_failed(&mut self, verb: &str, args: &[&str]) -> String {
        self.call_tool_failed(
            TOOL_RUN_VERB,
            json_obj(vec![("verb", s(verb)), ("args", str_array(args))]),
        )
    }

    pub fn query(&mut self, args: &[&str]) -> String {
        let mut verb_args = vec!["query"];
        verb_args.extend(args);
        self.run_verb_reply(verb_args[0], &verb_args[1..])
    }

    pub fn commands_used(&mut self) -> i64 {
        let caps = self.call_tool_ok(TOOL_CAPABILITIES, json_obj(vec![]));
        caps.get("commands_used")
            .and_then(JsonValue::as_i64)
            .expect("commands_used")
    }

    pub fn close(mut self) {
        self.stdin.take();
        let until = Instant::now() + REPLY_TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().expect("wait for broadsword-studio") {
                assert!(
                    status.success(),
                    "broadsword-studio exited with {status:?}, stderr={}",
                    String::from_utf8_lossy(
                        &self
                            .stderr
                            .recv_timeout(Duration::from_secs(1))
                            .unwrap_or_default()
                    )
                );
                return;
            }
            if Instant::now() >= until {
                self.terminate();
                panic!("broadsword-studio failed to exit after EOF");
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for AgentSessionClient {
    fn drop(&mut self) {
        self.terminate();
    }
}
