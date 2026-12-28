//! Deterministic pure-`std` RFC-8259 JSON parser and canonical serializer.

use core::fmt;
use std::collections::BTreeMap;

pub const MAX_JSON_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonError(pub String);

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for JsonError {}

/// Parser configuration limits and strictness flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JsonOptions {
    pub max_bytes: usize,
    pub max_depth: usize,
    pub reject_duplicate_keys: bool,
    pub overflow_int_to_float: bool,
}

impl Default for JsonOptions {
    fn default() -> Self {
        Self {
            max_bytes: usize::MAX,
            max_depth: MAX_JSON_DEPTH,
            reject_duplicate_keys: false,
            overflow_int_to_float: false,
        }
    }
}

impl JsonOptions {
    #[must_use]
    pub const fn strict(max_bytes: usize, max_depth: usize) -> Self {
        Self {
            max_bytes,
            max_depth,
            reject_duplicate_keys: true,
            overflow_int_to_float: true,
        }
    }
}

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

    /// The same as [`Self::as_object`], for what a script may have written: it cannot say which of
    /// the two its empty table is.
    pub fn as_table(&self) -> Option<&BTreeMap<String, JsonValue>> {
        static NOTHING: BTreeMap<String, JsonValue> = BTreeMap::new();
        match self {
            Self::Array(items) if items.is_empty() => Some(&NOTHING),
            value => value.as_object(),
        }
    }

    /// The same as [`Self::as_array`], for what a script may have written.
    pub fn as_list(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Object(map) if map.is_empty() => Some(&[]),
            value => value.as_array(),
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
        let i = self.as_i64()?;
        u64::try_from(i).ok()
    }

    pub fn as_u32(&self) -> Option<u32> {
        let i = self.as_i64()?;
        u32::try_from(i).ok()
    }

    pub fn as_usize(&self) -> Option<usize> {
        match self {
            Self::Int(i) => usize::try_from(*i).ok(),
            Self::Float(n) if n.is_finite() && *n >= 0.0 && (*n - n.trunc()).abs() == 0.0 => {
                Some(*n as usize)
            }
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(v) if v.is_finite() => Some(*v),
            Self::Int(i) => Some(*i as f64),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        self.as_object()?.get(key)
    }
}

/// Serialize a [`JsonValue`] to compact deterministic canonical JSON (appending `.0` to integral floats).
pub fn to_json_canonical(val: &JsonValue) -> Result<String, JsonError> {
    let mut out = String::new();
    write_json(val, 0, None, true, &mut out)?;
    Ok(out)
}

/// Serialize a [`JsonValue`] to compact JSON without forcing `.0` on floats.
pub fn to_json_compact(val: &JsonValue) -> Result<String, JsonError> {
    let mut out = String::new();
    write_json(val, 0, None, false, &mut out)?;
    Ok(out)
}

/// Serialize a [`JsonValue`] to deterministic 2-space pretty JSON.
pub fn to_json_pretty(val: &JsonValue) -> Result<String, JsonError> {
    let mut out = String::new();
    write_json(val, 0, Some(2), true, &mut out)?;
    Ok(out)
}

fn write_json(
    val: &JsonValue,
    depth: usize,
    indent: Option<usize>,
    canonical_float_dot: bool,
    out: &mut String,
) -> Result<(), JsonError> {
    if depth > MAX_JSON_DEPTH {
        return Err(JsonError(format!("JSON depth exceeded {MAX_JSON_DEPTH}")));
    }
    match val {
        JsonValue::Null => out.push_str("null"),
        JsonValue::Bool(true) => out.push_str("true"),
        JsonValue::Bool(false) => out.push_str("false"),
        JsonValue::Int(i) => out.push_str(&i.to_string()),
        JsonValue::Float(v) => {
            if !v.is_finite() {
                return Err(JsonError(
                    "non-finite float cannot be serialized to JSON".to_string(),
                ));
            }
            let norm = if *v == 0.0 { 0.0 } else { *v };
            let mut s = norm.to_string();
            if canonical_float_dot && !s.contains('.') && !s.contains('e') && !s.contains('E') {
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
                write_json(item, depth + 1, indent, canonical_float_dot, out)?;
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
                write_json(v, depth + 1, indent, canonical_float_dot, out)?;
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

/// Writes an escaped JSON string literal including surrounding quotes.
pub fn write_escaped_str(s: &str, out: &mut String) {
    out.push('"');
    write_escaped_str_contents(s, out);
    out.push('"');
}

/// Writes the escaped contents of a JSON string literal, without surrounding quotes.
///
/// Escapes `"`, `\\`, `\b`, `\f`, `\n`, `\r` and `\t` by name, other code points below
/// U+0020 as lower-case `\u00xx`, and passes every other character (including non-ASCII)
/// through unchanged.
pub fn write_escaped_str_contents(s: &str, out: &mut String) {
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
}

/// Returns `s` escaped as the contents of a JSON string literal, without surrounding quotes.
///
/// Same escaping as [`write_escaped_str`]; wrap the result in `"` to form a literal.
#[must_use]
pub fn escape_json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    write_escaped_str_contents(s, &mut out);
    out
}

/// Parse an RFC-8259 JSON string into a deterministic [`JsonValue`] using default options.
pub fn parse_json(input: &str) -> Result<JsonValue, JsonError> {
    parse_json_with_options(input, JsonOptions::default())
}

/// Parse an RFC-8259 JSON string with explicit size/depth/duplicate-key options.
pub fn parse_json_with_options(input: &str, opts: JsonOptions) -> Result<JsonValue, JsonError> {
    if input.len() > opts.max_bytes {
        return Err(JsonError(format!(
            "JSON payload size {} exceeds max_bytes {}",
            input.len(),
            opts.max_bytes
        )));
    }
    let mut parser = Parser {
        bytes: input.as_bytes(),
        pos: 0,
        opts,
    };
    let val = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(JsonError(format!(
            "trailing JSON input at byte {}",
            parser.pos
        )));
    }
    Ok(val)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    opts: JsonOptions,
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

    fn expect_byte(&mut self, expected: u8) -> Result<(), JsonError> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            other => Err(JsonError(format!(
                "expected '{}' at byte {}, found {:?}",
                expected as char,
                self.pos,
                other.map(|c| c as char)
            ))),
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
        if depth > self.opts.max_depth {
            return Err(JsonError(format!(
                "JSON nesting exceeded {}",
                self.opts.max_depth
            )));
        }
        self.skip_ws();
        let b = self
            .peek()
            .ok_or_else(|| JsonError("unexpected end of JSON input".to_string()))?;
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
            other => Err(JsonError(format!(
                "unexpected byte '{}' at {}",
                other as char, self.pos
            ))),
        }
    }

    fn expect_literal(&mut self, lit: &[u8]) -> Result<(), JsonError> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(JsonError(format!(
                "invalid JSON literal at byte {}",
                self.pos
            )))
        }
    }

    fn parse_string(&mut self) -> Result<String, JsonError> {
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
                let esc = *self
                    .bytes
                    .get(self.pos)
                    .ok_or_else(|| JsonError("unterminated JSON escape".to_string()))?;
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
                                return Err(JsonError(
                                    "unpaired UTF-16 high surrogate".to_string(),
                                ));
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(JsonError("invalid UTF-16 low surrogate".to_string()));
                            }
                            let cp = 0x10000
                                + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                            let ch = char::from_u32(cp)
                                .ok_or_else(|| JsonError("invalid unicode scalar".to_string()))?;
                            out.push(ch);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            return Err(JsonError("unpaired UTF-16 low surrogate".to_string()));
                        } else {
                            let ch = char::from_u32(u32::from(code))
                                .ok_or_else(|| JsonError("invalid unicode scalar".to_string()))?;
                            out.push(ch);
                        }
                    }
                    other => {
                        return Err(JsonError(format!(
                            "invalid JSON escape '\\{}'",
                            other as char
                        )));
                    }
                }
            } else if b < 0x20 {
                return Err(JsonError(
                    "unescaped control byte in JSON string".to_string(),
                ));
            } else if b < 0x80 {
                out.push(b as char);
                self.pos += 1;
            } else {
                let rest = std::str::from_utf8(&self.bytes[self.pos..])
                    .map_err(|_| JsonError("invalid UTF-8 in JSON string".to_string()))?;
                let ch = rest
                    .chars()
                    .next()
                    .ok_or_else(|| JsonError("unexpected end of UTF-8".to_string()))?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err(JsonError("unterminated JSON string".to_string()))
    }

    fn parse_hex4(&mut self) -> Result<u16, JsonError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(JsonError("truncated \\uXXXX escape".to_string()));
        }
        let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| JsonError("invalid UTF-8 in \\uXXXX escape".to_string()))?;
        self.pos += 4;
        u16::from_str_radix(hex, 16)
            .map_err(|_| JsonError(format!("invalid hex escape '\\u{hex}'")))
    }

    fn parse_number(&mut self) -> Result<JsonValue, JsonError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(JsonError(
                        "leading zeros are invalid in JSON numbers".to_string(),
                    ));
                }
            }
            Some(b'1'..=b'9') => {
                while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => {
                return Err(JsonError(format!("invalid JSON number at byte {start}")));
            }
        }

        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return Err(JsonError(format!(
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
                return Err(JsonError(format!(
                    "expected exponent digits at byte {}",
                    self.pos
                )));
            }
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
        }

        let raw = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| JsonError("invalid number UTF-8".to_string()))?;
        if !is_float {
            if let Ok(v) = raw.parse::<i64>() {
                return Ok(JsonValue::Int(v));
            }
            if !self.opts.overflow_int_to_float {
                return Err(JsonError(format!("invalid JSON integer '{raw}'")));
            }
        }
        let v: f64 = raw
            .parse()
            .map_err(|_| JsonError(format!("invalid JSON float '{raw}'")))?;
        if !v.is_finite() {
            return Err(JsonError(format!("non-finite JSON float '{raw}'")));
        }
        Ok(JsonValue::Float(if v == 0.0 { 0.0 } else { v }))
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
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
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => {
                    return Err(JsonError(format!(
                        "expected ',' or ']' in JSON array at byte {}",
                        self.pos
                    )));
                }
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, JsonError> {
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
                return Err(JsonError(format!(
                    "expected object key string at byte {}",
                    self.pos
                )));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            self.expect_byte(b':')?;
            let val = self.parse_value(depth)?;
            if map.insert(key.clone(), val).is_some() && self.opts.reject_duplicate_keys {
                return Err(JsonError(format!("duplicate object key '{key}'")));
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => {
                    return Err(JsonError(format!(
                        "expected ',' or '}}' in JSON object at byte {}",
                        self.pos
                    )));
                }
            }
        }
    }
}
