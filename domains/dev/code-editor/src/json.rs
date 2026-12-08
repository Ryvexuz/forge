use crate::error::EditorError;
use std::collections::BTreeMap;
use std::fmt::Write as _;

#[derive(Debug, Clone, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Integer(i64),
    Float(f64),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Integer(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Integer(i) if *i >= 0 => Some(*i as u64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Integer(i) => Some(*i as f64),
            Self::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            Self::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&BTreeMap<String, JsonValue>> {
        match self {
            Self::Object(o) => Some(o),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        self.as_object()?.get(key)
    }

    pub fn parse(src: &str, max_bytes: usize, max_depth: usize) -> Result<Self, EditorError> {
        if src.len() > max_bytes {
            return Err(EditorError::JsonError(format!(
                "JSON payload size {} exceeds max_bytes {}",
                src.len(),
                max_bytes
            )));
        }
        let mut parser = Parser {
            bytes: src.as_bytes(),
            pos: 0,
            max_depth,
        };
        parser.skip_ws();
        let val = parser.parse_value(0)?;
        parser.skip_ws();
        if parser.pos < parser.bytes.len() {
            return Err(EditorError::JsonError(format!(
                "trailing data at byte offset {}",
                parser.pos
            )));
        }
        Ok(val)
    }

    pub fn to_json_string(&self) -> Result<String, EditorError> {
        let mut out = String::new();
        self.write_to(&mut out)?;
        Ok(out)
    }

    fn write_to(&self, out: &mut String) -> Result<(), EditorError> {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Self::Integer(i) => {
                let _ = write!(out, "{i}");
            }
            Self::Float(f) => {
                if !f.is_finite() {
                    return Err(EditorError::JsonError(
                        "cannot serialize non-finite float".to_string(),
                    ));
                }
                let _ = write!(out, "{f}");
            }
            Self::String(s) => write_escaped_str(s, out),
            Self::Array(arr) => {
                out.push('[');
                for (idx, item) in arr.iter().enumerate() {
                    if idx > 0 {
                        out.push(',');
                    }
                    item.write_to(out)?;
                }
                out.push(']');
            }
            Self::Object(map) => {
                out.push('{');
                for (idx, (k, v)) in map.iter().enumerate() {
                    if idx > 0 {
                        out.push(',');
                    }
                    write_escaped_str(k, out);
                    out.push(':');
                    v.write_to(out)?;
                }
                out.push('}');
            }
        }
        Ok(())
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
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    max_depth: usize,
}

impl<'a> Parser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next(&mut self) -> Result<u8, EditorError> {
        let b = self
            .bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| EditorError::JsonError("unexpected end of JSON".to_string()))?;
        self.pos += 1;
        Ok(b)
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonValue, EditorError> {
        if depth > self.max_depth {
            return Err(EditorError::JsonError(format!(
                "JSON nesting depth exceeds max_depth {}",
                self.max_depth
            )));
        }
        self.skip_ws();
        let b = self
            .peek()
            .ok_or_else(|| EditorError::JsonError("unexpected EOF expecting value".to_string()))?;
        match b {
            b'n' => self.parse_null(),
            b't' | b'f' => self.parse_bool(),
            b'"' => self.parse_string().map(JsonValue::String),
            b'[' => self.parse_array(depth),
            b'{' => self.parse_object(depth),
            b'-' | b'0'..=b'9' => self.parse_number(),
            _ => Err(EditorError::JsonError(format!(
                "unexpected byte 0x{b:02x} at offset {}",
                self.pos
            ))),
        }
    }

    fn parse_null(&mut self) -> Result<JsonValue, EditorError> {
        if self.bytes[self.pos..].starts_with(b"null") {
            self.pos += 4;
            Ok(JsonValue::Null)
        } else {
            Err(EditorError::JsonError("invalid literal, expected null".to_string()))
        }
    }

    fn parse_bool(&mut self) -> Result<JsonValue, EditorError> {
        if self.bytes[self.pos..].starts_with(b"true") {
            self.pos += 4;
            Ok(JsonValue::Bool(true))
        } else if self.bytes[self.pos..].starts_with(b"false") {
            self.pos += 5;
            Ok(JsonValue::Bool(false))
        } else {
            Err(EditorError::JsonError("invalid boolean literal".to_string()))
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, EditorError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(EditorError::JsonError(
                        "leading zeros are invalid in JSON numbers".to_string(),
                    ));
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => {
                return Err(EditorError::JsonError("invalid number".to_string()));
            }
        }

        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(EditorError::JsonError(
                    "expected digit after decimal point".to_string(),
                ));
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
                return Err(EditorError::JsonError(
                    "expected digit in exponent".to_string(),
                ));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }

        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| EditorError::JsonError("invalid UTF-8 in number".to_string()))?;
        if !is_float {
            if let Ok(i) = slice.parse::<i64>() {
                return Ok(JsonValue::Integer(i));
            }
        }
        let f: f64 = slice
            .parse()
            .map_err(|_| EditorError::JsonError(format!("invalid float '{slice}'")))?;
        if !f.is_finite() {
            return Err(EditorError::JsonError(format!(
                "non-finite float '{slice}'"
            )));
        }
        Ok(JsonValue::Float(f))
    }

    fn parse_string(&mut self) -> Result<String, EditorError> {
        if self.next()? != b'"' {
            return Err(EditorError::JsonError("expected '\"'".to_string()));
        }
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b < 0x20 {
                return Err(EditorError::JsonError(
                    "unescaped control character in JSON string".to_string(),
                ));
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = self.next()?;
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
                            if self.pos + 2 > self.bytes.len()
                                || self.bytes[self.pos] != b'\\'
                                || self.bytes[self.pos + 1] != b'u'
                            {
                                return Err(EditorError::JsonError(
                                    "unpaired high UTF-16 surrogate".to_string(),
                                ));
                            }
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(EditorError::JsonError(
                                    "high surrogate not followed by low surrogate".to_string(),
                                ));
                            }
                            let cp = 0x10000
                                + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                            let ch = char::from_u32(cp).ok_or_else(|| {
                                EditorError::JsonError("invalid surrogate pair".to_string())
                            })?;
                            out.push(ch);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            return Err(EditorError::JsonError(
                                "unpaired low UTF-16 surrogate".to_string(),
                            ));
                        } else {
                            let ch = char::from_u32(code as u32).ok_or_else(|| {
                                EditorError::JsonError("invalid unicode escape".to_string())
                            })?;
                            out.push(ch);
                        }
                    }
                    _ => {
                        return Err(EditorError::JsonError(format!(
                            "invalid escape '\\{}'",
                            esc as char
                        )));
                    }
                }
            } else {
                // Consume valid UTF-8 char
                let s = std::str::from_utf8(&self.bytes[self.pos..]).map_err(|e| {
                    if e.valid_up_to() == 0 {
                        EditorError::JsonError("invalid UTF-8 in JSON string".to_string())
                    } else {
                        EditorError::JsonError("invalid UTF-8 sequence in JSON string".to_string())
                    }
                });
                let valid = s?;
                let next_special = valid
                    .bytes()
                    .position(|c| c == b'"' || c == b'\\' || c < 0x20)
                    .unwrap_or(valid.len());
                out.push_str(&valid[..next_special]);
                self.pos += next_special;
            }
        }
        Err(EditorError::JsonError("unterminated JSON string".to_string()))
    }

    fn parse_hex4(&mut self) -> Result<u16, EditorError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(EditorError::JsonError(
                "truncated \\uXXXX escape".to_string(),
            ));
        }
        let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| EditorError::JsonError("invalid hex escape".to_string()))?;
        let val = u16::from_str_radix(hex, 16)
            .map_err(|_| EditorError::JsonError(format!("invalid hex escape '\\u{hex}'")))?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonValue, EditorError> {
        if depth + 1 > self.max_depth {
            return Err(EditorError::JsonError(format!(
                "JSON nesting depth exceeds max_depth {}",
                self.max_depth
            )));
        }
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            let val = self.parse_value(depth + 1)?;
            items.push(val);
            self.skip_ws();
            match self.next()? {
                b',' => {}
                b']' => return Ok(JsonValue::Array(items)),
                other => {
                    return Err(EditorError::JsonError(format!(
                        "expected ',' or ']' in array, got 0x{other:02x}"
                    )));
                }
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonValue, EditorError> {
        if depth + 1 > self.max_depth {
            return Err(EditorError::JsonError(format!(
                "JSON nesting depth exceeds max_depth {}",
                self.max_depth
            )));
        }
        self.pos += 1; // '{'
        self.skip_ws();
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(EditorError::JsonError(
                    "expected string key in object".to_string(),
                ));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.next()? != b':' {
                return Err(EditorError::JsonError(
                    "expected ':' after object key".to_string(),
                ));
            }
            let val = self.parse_value(depth + 1)?;
            if map.insert(key.clone(), val).is_some() {
                return Err(EditorError::JsonError(format!(
                    "duplicate object key '{key}'"
                )));
            }
            self.skip_ws();
            match self.next()? {
                b',' => {}
                b'}' => return Ok(JsonValue::Object(map)),
                other => {
                    return Err(EditorError::JsonError(format!(
                        "expected ',' or '}}' in object, got 0x{other:02x}"
                    )));
                }
            }
        }
    }
}
