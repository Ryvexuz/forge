//! Content-Length framed Debug Adapter Protocol (DAP) codec, JSON value parser, and request router.

use std::io::BufRead;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapRequest {
    pub seq: u64,
    pub command: String,
    pub args: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapResponse {
    pub seq: u64,
    pub request_seq: u64,
    pub success: bool,
    pub command: String,
    pub body: String,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DapEvent {
    pub seq: u64,
    pub event: String,
    pub body: String,
}

pub fn encode_dap_frame(json_payload: &str) -> Vec<u8> {
    let header = format!("Content-Length: {}\r\n\r\n", json_payload.len());
    let mut out = header.into_bytes();
    out.extend_from_slice(json_payload.as_bytes());
    out
}

pub fn decode_dap_frame(bytes: &[u8]) -> Result<(String, usize), String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "DAP frame not valid utf-8")?;
    let sep = text
        .find("\r\n\r\n")
        .ok_or("missing CRLFCRLF DAP header terminator")?;
    let header = &text[..sep];
    let mut len: Option<usize> = None;
    for line in header.split("\r\n") {
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("content-length:") {
            len = Some(
                rest.trim()
                    .parse::<usize>()
                    .map_err(|_| "invalid Content-Length")?,
            );
        }
    }
    let content_len = len.ok_or("missing Content-Length header")?;
    let body_start = sep + 4;
    let body_end = body_start + content_len;
    if bytes.len() < body_end {
        return Err(format!(
            "truncated DAP payload: need {body_end} bytes, got {}",
            bytes.len()
        ));
    }
    let payload = std::str::from_utf8(&bytes[body_start..body_end])
        .map_err(|_| "DAP payload not valid utf-8")?
        .to_string();
    Ok((payload, body_end))
}

/// Parses a flat JSON object request (`{"seq":1,"type":"request","command":"...","arguments":{...}}`).
pub fn parse_dap_request_json(json: &str) -> Result<DapRequest, String> {
    let seq = extract_json_u64(json, "seq").ok_or("missing seq")?;
    let command = extract_json_string(json, "command").ok_or("missing command")?;
    let mut args = Vec::new();
    for key in ["file", "line", "threadId", "expression", "target"] {
        if let Some(v) = extract_json_string(json, key) {
            args.push((key.to_string(), v));
        } else if let Some(n) = extract_json_u64(json, key) {
            args.push((key.to_string(), n.to_string()));
        }
    }
    Ok(DapRequest { seq, command, args })
}

pub fn format_dap_response(resp: &DapResponse) -> String {
    let msg_part = match &resp.message {
        Some(m) => format!(r#","message":"{}""#, escape_json(m)),
        None => String::new(),
    };
    format!(
        r#"{{"seq":{},"type":"response","request_seq":{},"success":{},"command":"{}","body":{}{}}}"#,
        resp.seq,
        resp.request_seq,
        resp.success,
        escape_json(&resp.command),
        resp.body,
        msg_part
    )
}

pub fn format_dap_event(ev: &DapEvent) -> String {
    format!(
        r#"{{"seq":{},"type":"event","event":"{}","body":{}}}"#,
        ev.seq,
        escape_json(&ev.event),
        ev.body
    )
}

fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let pat = format!(r#""{key}""#);
    let pos = json.find(&pat)?;
    let after = json[pos + pat.len()..].trim_start();
    let after_colon = after.strip_prefix(':')?.trim_start();
    let inner = after_colon.strip_prefix('"')?;
    let mut out = String::new();
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn extract_json_u64(json: &str, key: &str) -> Option<u64> {
    let pat = format!(r#""{key}""#);
    let pos = json.find(&pat)?;
    let after = json[pos + pat.len()..].trim_start();
    let after_colon = after.strip_prefix(':')?.trim_start();
    let digits: String = after_colon
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

/// Escapes `s` as JSON string contents (no quotes); delegates to
/// [`foundation::json::escape_json_string`].
pub fn escape_json(s: &str) -> String {
    foundation::json::escape_json_string(s)
}

const MAX_DAP_FRAME_BYTES: usize = 64 * 1024 * 1024;
const MAX_JSON_DEPTH: usize = 128;

/// Reads a single `Content-Length` framed DAP JSON payload from a buffered stream.
/// Returns `Ok(None)` on clean EOF before the start of a frame.
pub fn read_dap_frame<R: BufRead>(reader: &mut R) -> Result<Option<String>, String> {
    read_dap_frame_limited(reader, MAX_DAP_FRAME_BYTES)
}

pub(crate) fn read_dap_frame_limited<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    let mut content_length: Option<usize> = None;
    let mut saw_header_line = false;
    let mut line = Vec::new();
    let mut remaining = 8192;

    loop {
        line.clear();
        let n = std::io::Read::take(&mut *reader, remaining + 1)
            .read_until(b'\n', &mut line)
            .map_err(|e| format!("DAP header read error: {e}"))?;
        remaining = remaining
            .checked_sub(n as u64)
            .ok_or("DAP header exceeds 8192 bytes")?;
        if n == 0 {
            if !saw_header_line {
                return Ok(None);
            }
            return Err("unexpected EOF inside DAP header".to_string());
        }
        saw_header_line = true;
        let text = std::str::from_utf8(&line).map_err(|_| "DAP header is not valid UTF-8")?;
        let trimmed = text.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, val)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("content-length")
        {
            let parsed = val
                .trim()
                .parse::<usize>()
                .map_err(|_| format!("invalid DAP Content-Length: `{}`", val.trim()))?;
            if parsed > max_bytes {
                return Err(format!(
                    "DAP Content-Length {parsed} exceeds max {max_bytes}"
                ));
            }
            content_length = Some(parsed);
        }
    }

    let len = content_length.ok_or_else(|| "missing Content-Length header".to_string())?;
    let mut payload = vec![0_u8; len];
    reader
        .read_exact(&mut payload)
        .map_err(|e| format!("DAP body read error ({len} bytes): {e}"))?;
    String::from_utf8(payload)
        .map(Some)
        .map_err(|_| "DAP payload is not valid UTF-8".to_string())
}

pub use foundation::json::JsonValue;

pub trait JsonValueDapExt {
    fn to_json_string(&self) -> String;
}

impl JsonValueDapExt for JsonValue {
    fn to_json_string(&self) -> String {
        let mut out = String::new();
        write_dap_json(self, &mut out);
        out
    }
}

fn write_dap_json(val: &JsonValue, out: &mut String) {
    match val {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(true) => out.push_str("true"),
        JsonValue::Bool(false) => out.push_str("false"),
        JsonValue::Int(i) => out.push_str(&i.to_string()),
        JsonValue::Float(f) => {
            if f.is_finite() {
                out.push_str(&f.to_string());
            } else {
                out.push_str("null");
            }
        }
        JsonValue::String(s) => foundation::json::write_escaped_str(s, out),
        JsonValue::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_dap_json(item, out);
            }
            out.push(']');
        }
        JsonValue::Object(map) => {
            out.push('{');
            for (idx, (k, v)) in map.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                foundation::json::write_escaped_str(k, out);
                out.push(':');
                write_dap_json(v, out);
            }
            out.push('}');
        }
    }
}

/// Parses an RFC-8259 JSON document into [`JsonValue`] via `foundation::json`.
pub fn parse_json(input: &str) -> Result<JsonValue, String> {
    foundation::json::parse_json_with_options(
        input,
        foundation::json::JsonOptions {
            max_depth: MAX_JSON_DEPTH,
            overflow_int_to_float: true,
            ..Default::default()
        },
    )
    .map_err(|e| e.0)
}

#[cfg(test)]
mod escape_json_tests {
    use super::escape_json;

    #[test]
    fn escape_json_is_byte_identical_to_pre_consolidation_output() {
        assert_eq!(escape_json(""), "");
        assert_eq!(escape_json("main.rs:12"), "main.rs:12");
        assert_eq!(escape_json("say \"hi\" C:\\x"), "say \\\"hi\\\" C:\\\\x");
        assert_eq!(escape_json("\u{8}\u{c}\n\r\t"), "\\b\\f\\n\\r\\t");
        assert_eq!(escape_json("\u{0}\u{1f}\u{7f}"), "\\u0000\\u001f\u{7f}");
        assert_eq!(escape_json("Vec<é漢🦀>"), "Vec<é漢🦀>");
    }
}
