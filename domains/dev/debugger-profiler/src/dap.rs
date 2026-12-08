//! Content-Length framed Debug Adapter Protocol (DAP) codec, JSON value parser, and request router.

use std::collections::BTreeMap;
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

pub fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

const MAX_DAP_FRAME_BYTES: usize = 64 * 1024 * 1024;
const MAX_JSON_DEPTH: usize = 128;

/// Reads a single `Content-Length` framed DAP JSON payload from a buffered stream.
/// Returns `Ok(None)` on clean EOF before the start of a frame.
pub fn read_dap_frame<R: BufRead>(reader: &mut R) -> Result<Option<String>, String> {
    let mut content_length: Option<usize> = None;
    let mut saw_header_line = false;
    let mut line = Vec::new();

    loop {
        line.clear();
        let n = reader
            .read_until(b'\n', &mut line)
            .map_err(|e| format!("DAP header read error: {e}"))?;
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
            if parsed > MAX_DAP_FRAME_BYTES {
                return Err(format!(
                    "DAP Content-Length {parsed} exceeds max {MAX_DAP_FRAME_BYTES}"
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

/// Minimal zero-dependency RFC-8259 JSON value representation for DAP messages.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    pub fn as_object(&self) -> Option<&BTreeMap<String, JsonValue>> {
        match self {
            Self::Object(map) => Some(map),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Int(i) if *i >= 0 => Some(*i as u64),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        self.as_object()?.get(key)
    }

    pub fn to_json_string(&self) -> String {
        let mut out = String::new();
        self.write_json(&mut out);
        out
    }

    fn write_json(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(true) => out.push_str("true"),
            Self::Bool(false) => out.push_str("false"),
            Self::Int(i) => out.push_str(&i.to_string()),
            Self::Float(f) => {
                if f.is_finite() {
                    out.push_str(&f.to_string());
                } else {
                    out.push_str("null");
                }
            }
            Self::String(s) => {
                out.push('"');
                out.push_str(&escape_json(s));
                out.push('"');
            }
            Self::Array(items) => {
                out.push('[');
                for (idx, item) in items.iter().enumerate() {
                    if idx > 0 {
                        out.push(',');
                    }
                    item.write_json(out);
                }
                out.push(']');
            }
            Self::Object(map) => {
                out.push('{');
                for (idx, (k, v)) in map.iter().enumerate() {
                    if idx > 0 {
                        out.push(',');
                    }
                    out.push('"');
                    out.push_str(&escape_json(k));
                    out.push_str("\":");
                    v.write_json(out);
                }
                out.push('}');
            }
        }
    }
}

/// Parses an RFC-8259 JSON document into [`JsonValue`].
pub fn parse_json(input: &str) -> Result<JsonValue, String> {
    let mut parser = JsonParser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    let val = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(format!("trailing bytes in JSON at offset {}", parser.pos));
    }
    Ok(val)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), String> {
        match self.peek() {
            Some(b) if b == byte => {
                self.pos += 1;
                Ok(())
            }
            Some(b) => Err(format!(
                "expected '{}', found '{}' at offset {}",
                byte as char, b as char, self.pos
            )),
            None => Err(format!("expected '{}', found EOF", byte as char)),
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, String> {
        if depth > MAX_JSON_DEPTH {
            return Err(format!("JSON nesting depth exceeded {MAX_JSON_DEPTH}"));
        }
        self.skip_ws();
        let b = self.peek().ok_or_else(|| "unexpected EOF in JSON".to_string())?;
        match b {
            b'n' => self.consume_literal(b"null", JsonValue::Null),
            b't' => self.consume_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.consume_literal(b"false", JsonValue::Bool(false)),
            b'"' => Ok(JsonValue::String(self.parse_string()?)),
            b'[' => self.parse_array(depth),
            b'{' => self.parse_object(depth),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(format!(
                "unexpected byte '{}' at offset {}",
                other as char, self.pos
            )),
        }
    }

    fn consume_literal(&mut self, lit: &[u8], value: JsonValue) -> Result<JsonValue, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(value)
        } else {
            Err(format!("invalid literal at offset {}", self.pos))
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("truncated \\u escape in JSON string".to_string());
        }
        let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| "invalid UTF-8 in \\u escape".to_string())?;
        self.pos += 4;
        u16::from_str_radix(hex, 16).map_err(|_| format!("invalid \\u escape: {hex}"))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = self.peek().ok_or_else(|| "unterminated escape in JSON".to_string())?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if !self.bytes[self.pos..].starts_with(b"\\u") {
                                return Err("unpaired high UTF-16 surrogate in JSON".to_string());
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err("invalid low UTF-16 surrogate in JSON".to_string());
                            }
                            let cp = 0x10000
                                + ((u32::from(code) - 0xD800) << 10)
                                + (u32::from(low) - 0xDC00);
                            let ch = char::from_u32(cp)
                                .ok_or_else(|| "invalid unicode codepoint".to_string())?;
                            out.push(ch);
                        } else {
                            let ch = char::from_u32(u32::from(code))
                                .ok_or_else(|| "invalid unicode codepoint".to_string())?;
                            out.push(ch);
                        }
                    }
                    other => return Err(format!("invalid JSON escape \\{}", other as char)),
                }
            } else if b < 0x20 {
                return Err(format!("unescaped control byte 0x{b:02x} in JSON string"));
            } else {
                let start = self.pos;
                let rest = std::str::from_utf8(&self.bytes[start..]).or_else(|e| {
                    let valid = e.valid_up_to();
                    if valid == 0 {
                        Err("invalid UTF-8 in JSON string".to_string())
                    } else {
                        std::str::from_utf8(&self.bytes[start..start + valid])
                            .map_err(|_| "invalid UTF-8 in JSON string".to_string())
                    }
                })?;
                let ch = rest
                    .chars()
                    .next()
                    .ok_or_else(|| "invalid UTF-8 in JSON string".to_string())?;
                self.pos = start + ch.len_utf8();
                out.push(ch);
            }
        }
        Err("unterminated JSON string".to_string())
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value(depth + 1)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                Some(other) => {
                    return Err(format!(
                        "expected ',' or ']', found '{}' at offset {}",
                        other as char, self.pos
                    ));
                }
                None => return Err("unterminated JSON array".to_string()),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, String> {
        self.expect(b'{')?;
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect(b':')?;
            let val = self.parse_value(depth + 1)?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                Some(other) => {
                    return Err(format!(
                        "expected ',' or '}}', found '{}' at offset {}",
                        other as char, self.pos
                    ));
                }
                None => return Err("unterminated JSON object".to_string()),
            }
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(format!("invalid JSON number at offset {start}")),
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid JSON fraction at offset {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(format!("invalid JSON exponent at offset {}", self.pos));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        let raw = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "invalid UTF-8 in JSON number".to_string())?;
        if !is_float && let Ok(i) = raw.parse::<i64>() {
            return Ok(JsonValue::Int(i));
        }
        let f = raw
            .parse::<f64>()
            .map_err(|_| format!("invalid JSON float `{raw}`"))?;
        Ok(JsonValue::Float(f))
    }
}
