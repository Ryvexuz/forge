//! Deterministic pure-`std` RFC-8259 JSON parser and canonical serializer.

use std::collections::BTreeMap;

use crate::AgentError;

pub const MAX_JSON_DEPTH: usize = 64;

/// Deterministic JSON value tree with lexicographically ordered object keys.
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
    pub fn as_object(&self) -> Result<&BTreeMap<String, JsonValue>, AgentError> {
        match self {
            Self::Object(map) => Ok(map),
            _ => Err(AgentError::SerializationError(
                "expected JSON object".to_string(),
            )),
        }
    }

    pub fn as_array(&self) -> Result<&[JsonValue], AgentError> {
        match self {
            Self::Array(items) => Ok(items),
            _ => Err(AgentError::SerializationError(
                "expected JSON array".to_string(),
            )),
        }
    }

    pub fn as_str(&self) -> Result<&str, AgentError> {
        match self {
            Self::String(s) => Ok(s.as_str()),
            _ => Err(AgentError::SerializationError(
                "expected JSON string".to_string(),
            )),
        }
    }

    pub fn as_bool(&self) -> Result<bool, AgentError> {
        match self {
            Self::Bool(b) => Ok(*b),
            _ => Err(AgentError::SerializationError(
                "expected JSON boolean".to_string(),
            )),
        }
    }

    pub fn as_i64(&self) -> Result<i64, AgentError> {
        match self {
            Self::Int(i) => Ok(*i),
            _ => Err(AgentError::SerializationError(
                "expected JSON integer".to_string(),
            )),
        }
    }

    pub fn as_u64(&self) -> Result<u64, AgentError> {
        let i = self.as_i64()?;
        u64::try_from(i)
            .map_err(|_| AgentError::SerializationError(format!("expected unsigned int, got {i}")))
    }

    pub fn as_u32(&self) -> Result<u32, AgentError> {
        let i = self.as_i64()?;
        u32::try_from(i)
            .map_err(|_| AgentError::SerializationError(format!("expected u32, got {i}")))
    }

    pub fn as_usize(&self) -> Result<usize, AgentError> {
        let i = self.as_i64()?;
        usize::try_from(i)
            .map_err(|_| AgentError::SerializationError(format!("expected usize, got {i}")))
    }

    pub fn as_f64(&self) -> Result<f64, AgentError> {
        match self {
            Self::Float(v) if v.is_finite() => Ok(*v),
            Self::Int(i) => Ok(*i as f64),
            _ => Err(AgentError::SerializationError(
                "expected finite JSON number".to_string(),
            )),
        }
    }
}

pub(crate) fn obj_req<'a>(
    map: &'a BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<&'a JsonValue, AgentError> {
    map.get(key)
        .ok_or_else(|| AgentError::SerializationError(format!("missing JSON field '{key}'")))
}

pub(crate) fn obj_req_str<'a>(
    map: &'a BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<&'a str, AgentError> {
    obj_req(map, key)?.as_str()
}

pub(crate) fn obj_opt_str(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Option<String>, AgentError> {
    match map.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(v) => Ok(Some(v.as_str()?.to_string())),
    }
}

pub(crate) fn obj_req_str_vec(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<Vec<String>, AgentError> {
    let arr = obj_req(map, key)?.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(item.as_str()?.to_string());
    }
    Ok(out)
}

pub(crate) fn obj_req_f64_3(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<[f64; 3], AgentError> {
    let arr = obj_req(map, key)?.as_array()?;
    if arr.len() != 3 {
        return Err(AgentError::SerializationError(format!(
            "field '{key}' must have 3 elements"
        )));
    }
    Ok([arr[0].as_f64()?, arr[1].as_f64()?, arr[2].as_f64()?])
}

pub(crate) fn obj_req_f64_4(
    map: &BTreeMap<String, JsonValue>,
    key: &str,
) -> Result<[f64; 4], AgentError> {
    let arr = obj_req(map, key)?.as_array()?;
    if arr.len() != 4 {
        return Err(AgentError::SerializationError(format!(
            "field '{key}' must have 4 elements"
        )));
    }
    Ok([
        arr[0].as_f64()?,
        arr[1].as_f64()?,
        arr[2].as_f64()?,
        arr[3].as_f64()?,
    ])
}

pub(crate) fn str_list_json(items: &[String]) -> JsonValue {
    JsonValue::Array(items.iter().cloned().map(JsonValue::String).collect())
}

pub(crate) fn f64_slice_json(items: &[f64]) -> JsonValue {
    JsonValue::Array(items.iter().copied().map(JsonValue::Float).collect())
}

/// Serialize a [`JsonValue`] to compact deterministic canonical JSON.
pub fn to_json_canonical(val: &JsonValue) -> Result<String, AgentError> {
    let mut out = String::new();
    write_json(val, 0, None, &mut out)?;
    Ok(out)
}

/// Serialize a [`JsonValue`] to deterministic 2-space pretty JSON.
pub fn to_json_pretty(val: &JsonValue) -> Result<String, AgentError> {
    let mut out = String::new();
    write_json(val, 0, Some(2), &mut out)?;
    Ok(out)
}

fn write_json(
    val: &JsonValue,
    depth: usize,
    indent: Option<usize>,
    out: &mut String,
) -> Result<(), AgentError> {
    if depth > MAX_JSON_DEPTH {
        return Err(AgentError::SerializationError(format!(
            "JSON depth exceeded {MAX_JSON_DEPTH}"
        )));
    }
    match val {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(true) => out.push_str("true"),
        JsonValue::Bool(false) => out.push_str("false"),
        JsonValue::Int(i) => out.push_str(&i.to_string()),
        JsonValue::Float(v) => {
            if !v.is_finite() {
                return Err(AgentError::SerializationError(
                    "non-finite float cannot be serialized to JSON".to_string(),
                ));
            }
            let norm = if *v == 0.0 { 0.0 } else { *v };
            let mut s = norm.to_string();
            if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                s.push_str(".0");
            }
            out.push_str(&s);
        }
        JsonValue::String(s) => write_escaped_str(s, out),
        JsonValue::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return Ok(());
            }
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if let Some(step) = indent {
                    out.push('\n');
                    push_spaces(out, (depth + 1) * step);
                }
                write_json(item, depth + 1, indent, out)?;
            }
            if let Some(step) = indent {
                out.push('\n');
                push_spaces(out, depth * step);
            }
            out.push(']');
        }
        JsonValue::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return Ok(());
            }
            out.push('{');
            for (idx, (k, v)) in map.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                if let Some(step) = indent {
                    out.push('\n');
                    push_spaces(out, (depth + 1) * step);
                }
                write_escaped_str(k, out);
                out.push(':');
                if indent.is_some() {
                    out.push(' ');
                }
                write_json(v, depth + 1, indent, out)?;
            }
            if let Some(step) = indent {
                out.push('\n');
                push_spaces(out, depth * step);
            }
            out.push('}');
        }
    }
    Ok(())
}

fn push_spaces(out: &mut String, count: usize) {
    for _ in 0..count {
        out.push(' ');
    }
}

fn write_escaped_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Parse an RFC-8259 JSON string into a deterministic [`JsonValue`].
pub fn parse_json(input: &str) -> Result<JsonValue, AgentError> {
    let mut parser = Parser {
        bytes: input.as_bytes(),
        pos: 0,
    };
    let val = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(AgentError::SerializationError(format!(
            "trailing JSON input at byte {}",
            parser.pos
        )));
    }
    Ok(val)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\n' | b'\r')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), AgentError> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            other => Err(AgentError::SerializationError(format!(
                "expected '{}' at byte {}, found {:?}",
                expected as char,
                self.pos,
                other.map(|c| c as char)
            ))),
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, AgentError> {
        if depth > MAX_JSON_DEPTH {
            return Err(AgentError::SerializationError(format!(
                "JSON nesting exceeded {MAX_JSON_DEPTH}"
            )));
        }
        self.skip_ws();
        let b = self.peek().ok_or_else(|| {
            AgentError::SerializationError("unexpected end of JSON input".to_string())
        })?;
        match b {
            b'n' => {
                self.expect_literal(b"null")?;
                Ok(JsonValue::Null)
            }
            b't' => {
                self.expect_literal(b"true")?;
                Ok(JsonValue::Bool(true))
            }
            b'f' => {
                self.expect_literal(b"false")?;
                Ok(JsonValue::Bool(false))
            }
            b'"' => Ok(JsonValue::String(self.parse_string()?)),
            b'[' => self.parse_array(depth + 1),
            b'{' => self.parse_object(depth + 1),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(AgentError::SerializationError(format!(
                "unexpected byte '{}' at {}",
                other as char, self.pos
            ))),
        }
    }

    fn expect_literal(&mut self, lit: &[u8]) -> Result<(), AgentError> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(AgentError::SerializationError(format!(
                "invalid JSON literal at byte {}",
                self.pos
            )))
        }
    }

    fn parse_string(&mut self) -> Result<String, AgentError> {
        self.expect_byte(b'"')?;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = *self.bytes.get(self.pos).ok_or_else(|| {
                    AgentError::SerializationError("unterminated JSON escape".to_string())
                })?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\x08'),
                    b'f' => out.push('\x0c'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            if !self.bytes[self.pos..].starts_with(b"\\u") {
                                return Err(AgentError::SerializationError(
                                    "unpaired UTF-16 high surrogate".to_string(),
                                ));
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(AgentError::SerializationError(
                                    "invalid UTF-16 low surrogate".to_string(),
                                ));
                            }
                            let cp =
                                0x10000 + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                            let ch = char::from_u32(cp).ok_or_else(|| {
                                AgentError::SerializationError("invalid unicode scalar".to_string())
                            })?;
                            out.push(ch);
                        } else {
                            let ch = char::from_u32(u32::from(code)).ok_or_else(|| {
                                AgentError::SerializationError("invalid unicode scalar".to_string())
                            })?;
                            out.push(ch);
                        }
                    }
                    other => {
                        return Err(AgentError::SerializationError(format!(
                            "invalid JSON escape '\\{}'",
                            other as char
                        )));
                    }
                }
            } else if b < 0x20 {
                return Err(AgentError::SerializationError(
                    "unescaped control byte in JSON string".to_string(),
                ));
            } else if b < 0x80 {
                out.push(b as char);
                self.pos += 1;
            } else {
                let rest = std::str::from_utf8(&self.bytes[self.pos..]).map_err(|_| {
                    AgentError::SerializationError("invalid UTF-8 in JSON string".to_string())
                })?;
                let ch = rest.chars().next().ok_or_else(|| {
                    AgentError::SerializationError("unexpected end of UTF-8".to_string())
                })?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err(AgentError::SerializationError(
            "unterminated JSON string".to_string(),
        ))
    }

    fn parse_hex4(&mut self) -> Result<u16, AgentError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(AgentError::SerializationError(
                "truncated \\uXXXX escape".to_string(),
            ));
        }
        let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4]).map_err(|_| {
            AgentError::SerializationError("invalid UTF-8 in \\uXXXX escape".to_string())
        })?;
        self.pos += 4;
        u16::from_str_radix(hex, 16).map_err(|_| {
            AgentError::SerializationError(format!("invalid hex escape '\\u{hex}'"))
        })
    }

    fn parse_number(&mut self) -> Result<JsonValue, AgentError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
            }
            Some(b'1'..=b'9') => {
                while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => {
                return Err(AgentError::SerializationError(format!(
                    "invalid JSON number at byte {start}"
                )));
            }
        }

        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(AgentError::SerializationError(format!(
                    "expected fractional digits at byte {}",
                    self.pos
                )));
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }

        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(AgentError::SerializationError(format!(
                    "expected exponent digits at byte {}",
                    self.pos
                )));
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }

        let raw = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| AgentError::SerializationError("invalid number UTF-8".to_string()))?;
        if is_float {
            let v: f64 = raw.parse().map_err(|_| {
                AgentError::SerializationError(format!("invalid JSON float '{raw}'"))
            })?;
            if !v.is_finite() {
                return Err(AgentError::SerializationError(format!(
                    "non-finite JSON float '{raw}'"
                )));
            }
            Ok(JsonValue::Float(if v == 0.0 { 0.0 } else { v }))
        } else {
            let v: i64 = raw.parse().map_err(|_| {
                AgentError::SerializationError(format!("invalid JSON integer '{raw}'"))
            })?;
            Ok(JsonValue::Int(v))
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, AgentError> {
        self.expect_byte(b'[')?;
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => {
                    return Err(AgentError::SerializationError(format!(
                        "expected ',' or ']' in JSON array at byte {}",
                        self.pos
                    )));
                }
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, AgentError> {
        self.expect_byte(b'{')?;
        self.skip_ws();
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(AgentError::SerializationError(format!(
                    "expected object key string at byte {}",
                    self.pos
                )));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect_byte(b':')?;
            let val = self.parse_value(depth)?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => {
                    return Err(AgentError::SerializationError(format!(
                        "expected ',' or '}}' in JSON object at byte {}",
                        self.pos
                    )));
                }
            }
        }
    }
}
