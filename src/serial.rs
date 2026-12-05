//! Value model, canonical text (`bstext 1`), canonical binary (`BSBN`), and schema migrations.

use core::fmt;
use std::collections::BTreeMap;

pub const MAX_DEPTH: usize = 64;
pub const BSTEXT_HEADER: &str = "bstext 1\n";
pub const BSBN_MAGIC: &[u8; 4] = b"BSBN";
pub const BSBN_FORMAT_VERSION: u16 = 1;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Bytes(Vec<u8>),
    List(Vec<Value>),
    Map(BTreeMap<String, Value>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SerialError {
    DepthLimitExceeded { max: usize },
    NonFiniteFloat,
    NegativeZeroFloat,
    InvalidHeader,
    InvalidSyntax(String),
    UnexpectedEof,
    TrailingBytes,
    InvalidTag(u8),
    InvalidBoolByte(u8),
    InvalidUtf8,
    NonCanonicalMapKeys,
    MissingField(&'static str),
    FutureSchema { found: u32, target: u32 },
    MigrationGap { from: u32, to: u32 },
    MigrationFailed { version: u32, reason: String },
}

impl fmt::Display for SerialError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DepthLimitExceeded { max } => write!(f, "nesting depth exceeded max {max}"),
            Self::NonFiniteFloat => write!(f, "non-finite float is not allowed"),
            Self::NegativeZeroFloat => write!(f, "non-canonical -0.0 float"),
            Self::InvalidHeader => write!(f, "invalid serialization header"),
            Self::InvalidSyntax(msg) => write!(f, "syntax error: {msg}"),
            Self::UnexpectedEof => write!(f, "unexpected end of input"),
            Self::TrailingBytes => write!(f, "trailing bytes after value"),
            Self::InvalidTag(t) => write!(f, "invalid binary tag 0x{t:02x}"),
            Self::InvalidBoolByte(b) => write!(f, "invalid bool byte 0x{b:02x}"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8 string"),
            Self::NonCanonicalMapKeys => write!(f, "map keys not strictly sorted and unique"),
            Self::MissingField(name) => write!(f, "missing required envelope field '{name}'"),
            Self::FutureSchema { found, target } => {
                write!(f, "future schema version {found} > target {target}")
            }
            Self::MigrationGap { from, to } => write!(f, "missing migration step {from} -> {to}"),
            Self::MigrationFailed { version, reason } => {
                write!(f, "migration from v{version} failed: {reason}")
            }
        }
    }
}

impl std::error::Error for SerialError {}

fn check_depth(depth: usize) -> Result<(), SerialError> {
    if depth > MAX_DEPTH {
        Err(SerialError::DepthLimitExceeded { max: MAX_DEPTH })
    } else {
        Ok(())
    }
}

// ---------------- Canonical text format (`bstext 1`) ----------------

pub fn encode_text(value: &Value) -> Result<String, SerialError> {
    let mut out = String::from(BSTEXT_HEADER);
    write_text_value(value, 0, &mut out)?;
    out.push('\n');
    Ok(out)
}

fn write_text_value(value: &Value, depth: usize, out: &mut String) -> Result<(), SerialError> {
    check_depth(depth)?;
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Int(i) => out.push_str(&i.to_string()),
        Value::Float(v) => {
            if !v.is_finite() {
                return Err(SerialError::NonFiniteFloat);
            }
            let norm = if *v == 0.0 { 0.0 } else { *v };
            let mut s = norm.to_string();
            if !s.contains('.') && !s.contains('e') && !s.contains('E') {
                s.push_str(".0");
            }
            out.push_str(&s);
        }
        Value::Str(s) => write_escaped_str(s, out),
        Value::Bytes(bytes) => {
            out.push_str("b\"");
            for &b in bytes {
                out.push_str(&format!("{b:02x}"));
            }
            out.push('"');
        }
        Value::List(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_text_value(item, depth + 1, out)?;
            }
            out.push(']');
        }
        Value::Map(map) => {
            out.push('{');
            for (idx, (k, v)) in map.iter().enumerate() {
                if idx > 0 {
                    out.push_str(", ");
                }
                write_escaped_str(k, out);
                out.push_str(": ");
                write_text_value(v, depth + 1, out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

fn write_escaped_str(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn decode_text(input: &str) -> Result<Value, SerialError> {
    let rest = input.strip_prefix(BSTEXT_HEADER).ok_or(SerialError::InvalidHeader)?;
    let mut p = TextParser {
        bytes: rest.as_bytes(),
        pos: 0,
    };
    p.skip_ws();
    let v = p.parse_value(0)?;
    p.skip_ws();
    if p.pos != p.bytes.len() {
        return Err(SerialError::TrailingBytes);
    }
    Ok(v)
}

struct TextParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> TextParser<'a> {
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

    fn expect(&mut self, expected: u8) -> Result<(), SerialError> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            Some(b) => Err(SerialError::InvalidSyntax(format!(
                "expected '{}', found '{}'",
                expected as char, b as char
            ))),
            None => Err(SerialError::UnexpectedEof),
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<Value, SerialError> {
        check_depth(depth)?;
        self.skip_ws();
        let b = self.peek().ok_or(SerialError::UnexpectedEof)?;
        match b {
            b'n' => {
                if self.bytes[self.pos..].starts_with(b"null") {
                    self.pos += 4;
                    Ok(Value::Null)
                } else {
                    Err(SerialError::InvalidSyntax("expected 'null'".into()))
                }
            }
            b't' => {
                if self.bytes[self.pos..].starts_with(b"true") {
                    self.pos += 4;
                    Ok(Value::Bool(true))
                } else {
                    Err(SerialError::InvalidSyntax("expected 'true'".into()))
                }
            }
            b'f' => {
                if self.bytes[self.pos..].starts_with(b"false") {
                    self.pos += 5;
                    Ok(Value::Bool(false))
                } else {
                    Err(SerialError::InvalidSyntax("expected 'false'".into()))
                }
            }
            b'"' => Ok(Value::Str(self.parse_string()?)),
            b'b' => self.parse_bytes(),
            b'[' => self.parse_list(depth),
            b'{' => self.parse_map(depth),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(SerialError::InvalidSyntax(format!(
                "unexpected char '{}'",
                other as char
            ))),
        }
    }

    fn parse_string(&mut self) -> Result<String, SerialError> {
        self.expect(b'"')?;
        let mut s = String::new();
        while let Some(b) = self.peek() {
            self.pos += 1;
            match b {
                b'"' => return Ok(s),
                b'\\' => {
                    let esc = self.peek().ok_or(SerialError::UnexpectedEof)?;
                    self.pos += 1;
                    match esc {
                        b'"' => s.push('"'),
                        b'\\' => s.push('\\'),
                        b'n' => s.push('\n'),
                        b'r' => s.push('\r'),
                        b't' => s.push('\t'),
                        b'u' => {
                            if self.pos + 4 > self.bytes.len() {
                                return Err(SerialError::UnexpectedEof);
                            }
                            let hex = core::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
                                .map_err(|_| SerialError::InvalidUtf8)?;
                            self.pos += 4;
                            let code = u32::from_str_radix(hex, 16)
                                .map_err(|_| SerialError::InvalidSyntax("bad \\u escape".into()))?;
                            let ch = char::from_u32(code)
                                .ok_or_else(|| SerialError::InvalidSyntax("bad codepoint".into()))?;
                            s.push(ch);
                        }
                        _ => return Err(SerialError::InvalidSyntax("unknown escape".into())),
                    }
                }
                _ => {
                    // Decode UTF-8 sequence starting at self.pos - 1.
                    let start = self.pos - 1;
                    let rest_str = core::str::from_utf8(&self.bytes[start..])
                        .or_else(|e| {
                            let valid = e.valid_up_to();
                            if valid == 0 {
                                Err(SerialError::InvalidUtf8)
                            } else {
                                core::str::from_utf8(&self.bytes[start..start + valid])
                                    .map_err(|_| SerialError::InvalidUtf8)
                            }
                        })?;
                    let ch = rest_str.chars().next().ok_or(SerialError::InvalidUtf8)?;
                    self.pos = start + ch.len_utf8();
                    s.push(ch);
                }
            }
        }
        Err(SerialError::UnexpectedEof)
    }

    fn parse_bytes(&mut self) -> Result<Value, SerialError> {
        self.expect(b'b')?;
        self.expect(b'"')?;
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b == b'"' {
                let hex = core::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| SerialError::InvalidUtf8)?;
                self.pos += 1;
                if hex.len() % 2 != 0 {
                    return Err(SerialError::InvalidSyntax("odd hex length".into()));
                }
                let mut out = Vec::with_capacity(hex.len() / 2);
                for i in (0..hex.len()).step_by(2) {
                    let byte = u8::from_str_radix(&hex[i..i + 2], 16)
                        .map_err(|_| SerialError::InvalidSyntax("invalid hex byte".into()))?;
                    out.push(byte);
                }
                return Ok(Value::Bytes(out));
            }
            self.pos += 1;
        }
        Err(SerialError::UnexpectedEof)
    }

    fn parse_list(&mut self, depth: usize) -> Result<Value, SerialError> {
        self.expect(b'[')?;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(Value::List(items));
        }
        loop {
            items.push(self.parse_value(depth + 1)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Value::List(items));
                }
                Some(_) => return Err(SerialError::InvalidSyntax("expected ',' or ']'".into())),
                None => return Err(SerialError::UnexpectedEof),
            }
        }
    }

    fn parse_map(&mut self, depth: usize) -> Result<Value, SerialError> {
        self.expect(b'{')?;
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(Value::Map(map));
        }
        let mut prev_key: Option<String> = None;
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            if let Some(ref prev) = prev_key {
                if &key <= prev {
                    return Err(SerialError::NonCanonicalMapKeys);
                }
            }
            prev_key = Some(key.clone());
            self.skip_ws();
            self.expect(b':')?;
            let val = self.parse_value(depth + 1)?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Value::Map(map));
                }
                Some(_) => return Err(SerialError::InvalidSyntax("expected ',' or '}'".into())),
                None => return Err(SerialError::UnexpectedEof),
            }
        }
    }

    fn parse_number(&mut self) -> Result<Value, SerialError> {
        let start = self.pos;
        let mut is_float = false;
        while let Some(b) = self.peek() {
            match b {
                b'-' | b'+' | b'0'..=b'9' => self.pos += 1,
                b'.' | b'e' | b'E' => {
                    is_float = true;
                    self.pos += 1;
                }
                _ => break,
            }
        }
        let raw = core::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| SerialError::InvalidUtf8)?;
        if is_float {
            let v: f64 = raw
                .parse()
                .map_err(|_| SerialError::InvalidSyntax(format!("bad float '{raw}'")))?;
            if !v.is_finite() {
                return Err(SerialError::NonFiniteFloat);
            }
            if v == 0.0 && v.is_sign_negative() {
                return Err(SerialError::NegativeZeroFloat);
            }
            Ok(Value::Float(v))
        } else {
            let i: i64 = raw
                .parse()
                .map_err(|_| SerialError::InvalidSyntax(format!("bad int '{raw}'")))?;
            Ok(Value::Int(i))
        }
    }
}

// ---------------- Canonical binary format (`BSBN`) ----------------

const TAG_NULL: u8 = 0;
const TAG_BOOL: u8 = 1;
const TAG_INT: u8 = 2;
const TAG_FLOAT: u8 = 3;
const TAG_STR: u8 = 4;
const TAG_BYTES: u8 = 5;
const TAG_LIST: u8 = 6;
const TAG_MAP: u8 = 7;

pub fn encode_binary(value: &Value) -> Result<Vec<u8>, SerialError> {
    let mut out = Vec::new();
    out.extend_from_slice(BSBN_MAGIC);
    out.extend_from_slice(&BSBN_FORMAT_VERSION.to_le_bytes());
    write_bin_value(value, 0, &mut out)?;
    Ok(out)
}

fn write_bin_value(value: &Value, depth: usize, out: &mut Vec<u8>) -> Result<(), SerialError> {
    check_depth(depth)?;
    match value {
        Value::Null => out.push(TAG_NULL),
        Value::Bool(b) => {
            out.push(TAG_BOOL);
            out.push(if *b { 1 } else { 0 });
        }
        Value::Int(i) => {
            out.push(TAG_INT);
            out.extend_from_slice(&i.to_le_bytes());
        }
        Value::Float(v) => {
            if !v.is_finite() {
                return Err(SerialError::NonFiniteFloat);
            }
            let norm = if *v == 0.0 { 0.0_f64 } else { *v };
            out.push(TAG_FLOAT);
            out.extend_from_slice(&norm.to_bits().to_le_bytes());
        }
        Value::Str(s) => {
            out.push(TAG_STR);
            let len = u32::try_from(s.len())
                .map_err(|_| SerialError::InvalidSyntax("string too long".into()))?;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(s.as_bytes());
        }
        Value::Bytes(b) => {
            out.push(TAG_BYTES);
            let len = u32::try_from(b.len())
                .map_err(|_| SerialError::InvalidSyntax("bytes too long".into()))?;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(b);
        }
        Value::List(items) => {
            out.push(TAG_LIST);
            let len = u32::try_from(items.len())
                .map_err(|_| SerialError::InvalidSyntax("list too long".into()))?;
            out.extend_from_slice(&len.to_le_bytes());
            for item in items {
                write_bin_value(item, depth + 1, out)?;
            }
        }
        Value::Map(map) => {
            out.push(TAG_MAP);
            let len = u32::try_from(map.len())
                .map_err(|_| SerialError::InvalidSyntax("map too long".into()))?;
            out.extend_from_slice(&len.to_le_bytes());
            for (k, v) in map {
                let klen = u32::try_from(k.len())
                    .map_err(|_| SerialError::InvalidSyntax("key too long".into()))?;
                out.extend_from_slice(&klen.to_le_bytes());
                out.extend_from_slice(k.as_bytes());
                write_bin_value(v, depth + 1, out)?;
            }
        }
    }
    Ok(())
}

pub fn decode_binary(data: &[u8]) -> Result<Value, SerialError> {
    if data.len() < 6 || &data[0..4] != BSBN_MAGIC {
        return Err(SerialError::InvalidHeader);
    }
    let version = u16::from_le_bytes([data[4], data[5]]);
    if version != BSBN_FORMAT_VERSION {
        return Err(SerialError::InvalidHeader);
    }
    let mut r = BinReader { data, pos: 6 };
    let val = r.read_value(0)?;
    if r.pos != r.data.len() {
        return Err(SerialError::TrailingBytes);
    }
    Ok(val)
}

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], SerialError> {
        let end = self.pos.checked_add(n).ok_or(SerialError::UnexpectedEof)?;
        if end > self.data.len() {
            return Err(SerialError::UnexpectedEof);
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, SerialError> {
        Ok(self.take(1)?[0])
    }

    fn read_u32(&mut self) -> Result<u32, SerialError> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_str(&mut self) -> Result<String, SerialError> {
        let len = self.read_u32()? as usize;
        let bytes = self.take(len)?;
        let s = core::str::from_utf8(bytes).map_err(|_| SerialError::InvalidUtf8)?;
        Ok(s.to_string())
    }

    fn read_value(&mut self, depth: usize) -> Result<Value, SerialError> {
        check_depth(depth)?;
        let tag = self.read_u8()?;
        match tag {
            TAG_NULL => Ok(Value::Null),
            TAG_BOOL => match self.read_u8()? {
                0 => Ok(Value::Bool(false)),
                1 => Ok(Value::Bool(true)),
                other => Err(SerialError::InvalidBoolByte(other)),
            },
            TAG_INT => {
                let b = self.take(8)?;
                Ok(Value::Int(i64::from_le_bytes([
                    b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
                ])))
            }
            TAG_FLOAT => {
                let b = self.take(8)?;
                let bits = u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
                let v = f64::from_bits(bits);
                if !v.is_finite() {
                    return Err(SerialError::NonFiniteFloat);
                }
                if v == 0.0 && v.is_sign_negative() {
                    return Err(SerialError::NegativeZeroFloat);
                }
                Ok(Value::Float(v))
            }
            TAG_STR => Ok(Value::Str(self.read_str()?)),
            TAG_BYTES => {
                let len = self.read_u32()? as usize;
                Ok(Value::Bytes(self.take(len)?.to_vec()))
            }
            TAG_LIST => {
                let len = self.read_u32()? as usize;
                let mut items = Vec::with_capacity(len.min(1024));
                for _ in 0..len {
                    items.push(self.read_value(depth + 1)?);
                }
                Ok(Value::List(items))
            }
            TAG_MAP => {
                let len = self.read_u32()? as usize;
                let mut map = BTreeMap::new();
                let mut prev: Option<String> = None;
                for _ in 0..len {
                    let key = self.read_str()?;
                    if let Some(ref p) = prev {
                        if &key <= p {
                            return Err(SerialError::NonCanonicalMapKeys);
                        }
                    }
                    prev = Some(key.clone());
                    let val = self.read_value(depth + 1)?;
                    map.insert(key, val);
                }
                Ok(Value::Map(map))
            }
            other => Err(SerialError::InvalidTag(other)),
        }
    }
}

// ---------------- Schema Envelope & Migrations ----------------

#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    pub schema: u32,
    pub data: Value,
}

impl Envelope {
    pub fn to_value(&self) -> Value {
        let mut m = BTreeMap::new();
        m.insert("data".to_string(), self.data.clone());
        m.insert("schema".to_string(), Value::Int(self.schema as i64));
        Value::Map(m)
    }

    pub fn from_value(v: &Value) -> Result<Self, SerialError> {
        let Value::Map(m) = v else {
            return Err(SerialError::InvalidSyntax("envelope must be a map".into()));
        };
        let schema_val = m.get("schema").ok_or(SerialError::MissingField("schema"))?;
        let Value::Int(raw_schema) = schema_val else {
            return Err(SerialError::InvalidSyntax("schema must be int".into()));
        };
        let schema = u32::try_from(*raw_schema)
            .map_err(|_| SerialError::InvalidSyntax("schema out of u32 range".into()))?;
        let data = m.get("data").ok_or(SerialError::MissingField("data"))?.clone();
        Ok(Self { schema, data })
    }
}

pub type MigrationFn = fn(Value) -> Result<Value, String>;

pub struct MigrationRegistry {
    steps: BTreeMap<u32, MigrationFn>,
}

impl Default for MigrationRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl MigrationRegistry {
    pub fn new() -> Self {
        Self {
            steps: BTreeMap::new(),
        }
    }

    /// Register a step converting `from_version -> from_version + 1`.
    pub fn register(&mut self, from_version: u32, step: MigrationFn) {
        self.steps.insert(from_version, step);
    }

    pub fn migrate(&self, mut env: Envelope, target_version: u32) -> Result<Envelope, SerialError> {
        if env.schema > target_version {
            return Err(SerialError::FutureSchema {
                found: env.schema,
                target: target_version,
            });
        }
        while env.schema < target_version {
            let v = env.schema;
            let step = self.steps.get(&v).ok_or(SerialError::MigrationGap {
                from: v,
                to: v + 1,
            })?;
            let next_data = step(env.data).map_err(|reason| SerialError::MigrationFailed {
                version: v,
                reason,
            })?;
            env.data = next_data;
            env.schema = v + 1;
        }
        Ok(env)
    }
}
