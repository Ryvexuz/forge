//! JSON-RPC 2.0 framing and the MCP stdio server that calls the same methods.

use super::{call, AgentError, INVALID_REQUEST, MAX_LINE_BYTES, METHOD_NOT_FOUND, PARSE_ERROR};
use serde_json::{Map, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;

pub const USAGE: &str = "\
crash-sim agent [--mcp]
  JSON-RPC 2.0 on stdin/stdout, one object per line. --mcp speaks MCP instead.
  Methods: scenario_describe, sim_run, results_read, compare_reference, compare_runs.
  docs/AGENT.md
";

/// Protocol versions this MCP server accepts. The last one is the newest.
const MCP_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];

const MCP_TOOLS: &[(&str, &str)] = &[
    (
        "scenario_describe",
        "Describe a node-beam scenario: inline bsn text, a .bsn path, a JSON spec, or builtin \"cube\". Returns counts and the canonical-body sha256. Does not run the solver.",
    ),
    (
        "sim_run",
        "Run a scenario headless with the symplectic Euler solver and return a structured summary plus the sha256 of the CSV. The builtin cube CSV keeps the four-column header. A body with wheels is refused.",
    ),
    (
        "results_read",
        "Read a result CSV (inline text or a path) and return the same summary shape as sim_run, including the sha256 of the exact text.",
    ),
    (
        "compare_reference",
        "Compare an acceleration pulse with a reference .pulse.csv using the existing delta-v, peak, duration and OLC metrics. No CFC filter. Pass margins to score; otherwise the verdict is unjudged. Does not apply or change the Stage 6 margins.",
    ),
    (
        "compare_runs",
        "Compare two result CSVs. With no tolerances the texts must be identical. With tolerances, each named column must be within that absolute error. broken_beams and sample times must match exactly.",
    ),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Rpc,
    Mcp,
}

#[derive(Debug, Default)]
pub struct Session {
    initialized: bool,
    version: Option<&'static str>,
}

/// Answer one line. `None` means the client gets no response (a blank line, or an MCP notification).
pub fn reply(line: &str, root: &Path, mode: Mode, session: &mut Session) -> Option<String> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let response = match serde_json::from_str::<Value>(line) {
        Ok(value) => dispatch(value, root, mode, session),
        Err(err) => Some(error_body(
            Value::Null,
            PARSE_ERROR,
            format!("JSON: {err}"),
            None,
        )),
    }?;
    Some(response.to_string())
}

pub fn run_cli(args: &[String]) -> i32 {
    match args {
        [] => serve(Mode::Rpc),
        [flag] if flag == "--mcp" => serve(Mode::Mcp),
        [flag] if flag == "--help" || flag == "-h" => {
            eprintln!("{USAGE}");
            0
        }
        _ => {
            eprintln!("{USAGE}");
            2
        }
    }
}

fn serve(mode: Mode) -> i32 {
    let root = match std::env::current_dir() {
        Ok(path) => path,
        Err(err) => {
            eprintln!("crash-sim agent: working directory: {err}");
            return 1;
        }
    };
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut writer = stdout.lock();
    let mut session = Session::default();
    loop {
        let line = match read_line(&mut reader) {
            Ok(Some(line)) => line,
            Ok(None) => return 0,
            Err(err) => {
                if err.starts_with("cannot read stdin") {
                    eprintln!("crash-sim agent: {err}");
                    return 1;
                }
                let response = error_body(Value::Null, PARSE_ERROR, err, None);
                if write_line(&mut writer, &response.to_string()).is_err() {
                    return 1;
                }
                continue;
            }
        };
        if let Some(response) = reply(&line, &root, mode, &mut session) {
            if write_line(&mut writer, &response).is_err() {
                return 1;
            }
        }
    }
}

fn write_line(writer: &mut impl Write, text: &str) -> std::io::Result<()> {
    writer.write_all(text.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

enum ReadLine {
    Data(String),
    TooLong,
    BadUtf8,
}

fn read_line(reader: &mut impl BufRead) -> Result<Option<String>, String> {
    match read_capped(reader).map_err(|e| format!("cannot read stdin: {e}"))? {
        None => Ok(None),
        Some(ReadLine::Data(text)) => Ok(Some(text)),
        Some(ReadLine::TooLong) => Err(format!("line is longer than {MAX_LINE_BYTES} bytes")),
        Some(ReadLine::BadUtf8) => Err("line is not UTF-8".into()),
    }
}

enum Step {
    Eof,
    Drop(usize),
    Line(Vec<u8>, usize),
    Overflow(usize),
    More(Vec<u8>),
}

fn read_capped(reader: &mut impl BufRead) -> std::io::Result<Option<ReadLine>> {
    let mut out: Vec<u8> = Vec::new();
    loop {
        let step = {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                Step::Eof
            } else if let Some(index) = available.iter().position(|byte| *byte == b'\n') {
                if out.len() + index > MAX_LINE_BYTES {
                    Step::Drop(index + 1)
                } else {
                    Step::Line(available[..index].to_vec(), index + 1)
                }
            } else if out.len() + available.len() > MAX_LINE_BYTES {
                Step::Overflow(available.len())
            } else {
                Step::More(available.to_vec())
            }
        };
        match step {
            Step::Eof => {
                return if out.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(decode(out)))
                };
            }
            Step::Drop(count) => {
                reader.consume(count);
                return Ok(Some(ReadLine::TooLong));
            }
            Step::Line(piece, count) => {
                reader.consume(count);
                out.extend_from_slice(&piece);
                if out.last() == Some(&b'\r') {
                    out.pop();
                }
                return Ok(Some(decode(out)));
            }
            Step::Overflow(count) => {
                reader.consume(count);
                discard_until_newline(reader)?;
                return Ok(Some(ReadLine::TooLong));
            }
            Step::More(piece) => {
                reader.consume(piece.len());
                out.extend_from_slice(&piece);
            }
        }
    }
}

fn discard_until_newline(reader: &mut impl BufRead) -> std::io::Result<()> {
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(());
        }
        if let Some(index) = available.iter().position(|byte| *byte == b'\n') {
            reader.consume(index + 1);
            return Ok(());
        }
        let count = available.len();
        reader.consume(count);
    }
}

fn decode(bytes: Vec<u8>) -> ReadLine {
    match String::from_utf8(bytes) {
        Ok(text) => ReadLine::Data(text),
        Err(_) => ReadLine::BadUtf8,
    }
}

fn dispatch(value: Value, root: &Path, mode: Mode, session: &mut Session) -> Option<Value> {
    let Some(object) = value.as_object() else {
        return Some(error_body(
            Value::Null,
            INVALID_REQUEST,
            "request must be a JSON object",
            None,
        ));
    };
    let id = object.get("id").cloned().unwrap_or(Value::Null);
    let method = match object.get("method").and_then(Value::as_str) {
        Some(method) => method,
        None => {
            return Some(error_body(
                id,
                INVALID_REQUEST,
                "request has no method",
                None,
            ));
        }
    };
    if method.starts_with("notifications/") {
        if mode == Mode::Mcp && method == "notifications/initialized" {
            session.initialized = session.version.is_some();
        }
        return None;
    }
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(error_body(
            id,
            INVALID_REQUEST,
            "jsonrpc must be \"2.0\"",
            None,
        ));
    }
    let params = object.get("params").cloned().unwrap_or(Value::Null);
    match mode {
        Mode::Rpc => Some(rpc_result(id, call(method, &params, root))),
        Mode::Mcp => Some(mcp_result(id, method, &params, root, session)),
    }
}

fn rpc_result(id: Value, result: Result<Value, AgentError>) -> Value {
    match result {
        Ok(result) => serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(err) => error_body(id, err.code, err.message, err.data),
    }
}

fn mcp_result(
    id: Value,
    method: &str,
    params: &Value,
    root: &Path,
    session: &mut Session,
) -> Value {
    match method {
        "initialize" => initialize(id, params, session),
        "ping" => {
            if let Some(err) = require_initialized(session) {
                return error_body(id, err.code, err.message, None);
            }
            serde_json::json!({"jsonrpc": "2.0", "id": id, "result": {}})
        }
        "tools/list" => {
            if let Some(err) = require_initialized(session) {
                return error_body(id, err.code, err.message, None);
            }
            serde_json::json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {"tools": tool_list(session)}
            })
        }
        "tools/call" => {
            if let Some(err) = require_initialized(session) {
                return error_body(id, err.code, err.message, None);
            }
            tools_call(id, params, root, session)
        }
        other => error_body(
            id,
            METHOD_NOT_FOUND,
            format!("unknown MCP method {other}; call tools/call with a tool name"),
            None,
        ),
    }
}

fn require_initialized(session: &Session) -> Option<AgentError> {
    if session.version.is_some() {
        None
    } else {
        Some(AgentError::new(
            INVALID_REQUEST,
            "initialize must be the first request",
        ))
    }
}

fn initialize(id: Value, params: &Value, session: &mut Session) -> Value {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or("");
    let Some(version) = MCP_VERSIONS.iter().copied().find(|v| *v == requested) else {
        return error_body(
            id,
            INVALID_REQUEST,
            format!(
                "unsupported protocolVersion {requested:?}; supported: {}",
                MCP_VERSIONS.join(", ")
            ),
            None,
        );
    };
    session.version = Some(version);
    session.initialized = false;
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "protocolVersion": version,
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": "crash-sim", "version": env!("CARGO_PKG_VERSION")},
            "instructions": "Tools describe a scenario, run the node-beam solver headless, read CSV evidence, and compare pulses or CSVs. compare_reference does not apply Stage 6 margins unless you pass margins. filter is always none."
        }
    })
}

fn tool_list(session: &Session) -> Vec<Value> {
    MCP_TOOLS
        .iter()
        .map(|(name, description)| {
            let mut tool = serde_json::json!({
                "name": name,
                "description": description,
                "inputSchema": tool_schema(name),
            });
            if session.version.is_some_and(|v| v >= "2025-06-18") {
                tool["outputSchema"] = serde_json::json!({
                    "type": "object",
                    "description": "The tool's JSON result. compare_reference includes verdict, filter and metrics."
                });
            }
            tool
        })
        .collect()
}

fn tool_schema(name: &str) -> Value {
    match name {
        "scenario_describe" => serde_json::json!({
            "type": "object",
            "description": "Exactly one of bsn, path, spec, builtin.",
            "properties": {
                "bsn": {"type": "string"},
                "path": {"type": "string", "description": "Relative .bsn path, no .."},
                "spec": {"type": "object"},
                "builtin": {"type": "string", "enum": ["cube"]},
                "include_text": {"type": "boolean"}
            }
        }),
        "sim_run" => serde_json::json!({
            "type": "object",
            "properties": {
                "bsn": {"type": "string"},
                "path": {"type": "string"},
                "spec": {"type": "object"},
                "builtin": {"type": "string"},
                "duration": {"type": "number"},
                "dt": {"type": "number"},
                "substeps": {"type": "integer"},
                "gravity": {"type": "number"},
                "drop_height": {"type": "number"},
                "no_tilt": {"type": "boolean"},
                "include_csv": {"type": "boolean"},
                "include_events": {"type": "boolean"}
            }
        }),
        "results_read" => serde_json::json!({
            "type": "object",
            "properties": {
                "csv": {"type": "string"},
                "path": {"type": "string"}
            }
        }),
        "compare_reference" => serde_json::json!({
            "type": "object",
            "required": ["sim", "reference"],
            "properties": {
                "sim": {"type": "object"},
                "reference": {"type": "string"},
                "resample_dt": {"type": "number"},
                "duration_threshold": {"type": "number"},
                "v0_mps": {"type": "number"},
                "margins": {"type": "object"}
            }
        }),
        "compare_runs" => serde_json::json!({
            "type": "object",
            "required": ["left", "right"],
            "properties": {
                "left": {"type": "object"},
                "right": {"type": "object"},
                "tolerances": {"type": "object"}
            }
        }),
        _ => serde_json::json!({"type": "object"}),
    }
}

fn tools_call(id: Value, params: &Value, root: &Path, session: &Session) -> Value {
    let name = match params.get("name").and_then(Value::as_str) {
        Some(name) => name,
        None => {
            return error_body(id, INVALID_REQUEST, "tools/call needs a string name", None);
        }
    };
    if !MCP_TOOLS.iter().any(|(tool, _)| *tool == name) {
        return error_body(id, METHOD_NOT_FOUND, format!("unknown tool {name}"), None);
    }
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(Value::Object(map)) => Value::Object(map.clone()),
        Some(_) => {
            return error_body(id, INVALID_REQUEST, "arguments must be an object", None);
        }
    };
    match call(name, &arguments, root) {
        Ok(result) => tool_result(id, &result, false, session),
        Err(err) => {
            let text = err.message.clone();
            let mut body = serde_json::json!({
                "content": [{"type": "text", "text": text}],
                "isError": true,
            });
            if let Some(data) = err.data {
                if session.version.is_some_and(|v| v >= "2025-06-18") {
                    body["structuredContent"] = data;
                }
            }
            serde_json::json!({"jsonrpc": "2.0", "id": id, "result": body})
        }
    }
}

fn tool_result(id: Value, result: &Value, is_error: bool, session: &Session) -> Value {
    let text = result.to_string();
    let mut body = serde_json::json!({
        "content": [{"type": "text", "text": text}],
        "isError": is_error,
    });
    if session.version.is_some_and(|v| v >= "2025-06-18") {
        body["structuredContent"] = result.clone();
    }
    serde_json::json!({"jsonrpc": "2.0", "id": id, "result": body})
}

fn error_body(id: Value, code: i64, message: impl Into<String>, data: Option<Value>) -> Value {
    let mut error = serde_json::json!({"code": code, "message": message.into()});
    if let Some(data) = data {
        error["data"] = data;
    }
    serde_json::json!({"jsonrpc": "2.0", "id": id, "error": error})
}
