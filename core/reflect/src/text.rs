//! Canonical, versioned values. Only the top-level descriptor is versioned.

use crate::desc::{Kind, TypeDesc};
use crate::limits::Limits;
use crate::schema::{SchemaError, hex16_bytes, schema_hash, write_text};
use crate::value::Value;
use std::fmt::{self, Write as _};

#[derive(Clone, Debug, PartialEq)]
pub struct Loaded {
    pub value: Value,
    pub from_version: u32,
    pub notes: Vec<Note>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Note {
    Renamed {
        line: usize,
        from: String,
        to: String,
    },
    Ignored {
        line: usize,
        name: String,
    },
    Defaulted {
        field: String,
    },
}

impl fmt::Display for Note {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Renamed { line, from, to } => {
                write!(f, "field {to} read from old name {from} (line {line})")
            }
            Self::Ignored { line, name } => {
                write!(f, "unknown field {name} ignored (line {line})")
            }
            Self::Defaulted { field } => write!(f, "field {field} set to its default"),
        }
    }
}

// Keep the public variants and their exact diagnostic text together.
macro_rules! errors {
    ($name:ident { $($variant:ident $( { $($field:ident : $ty:ty),* } )? => $message:literal),* $(,)? }) => {
        #[derive(Clone, Debug, PartialEq)]
        pub enum $name {
            $($variant $( { $($field: $ty),* } )?,)*
            Schema(SchemaError),
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self {
                    $(Self::$variant $( { $($field),* } )? => write!(f, $message $(, $($field = $field),*)?),)*
                    Self::Schema(error) => fmt::Display::fmt(error, f),
                }
            }
        }
        impl std::error::Error for $name {}
    };
}

errors!(SaveError {
    WrongKind { path: String } => "{path}: value does not match its kind",
    NonFinite { path: String } => "{path}: NaN or infinity",
    TooLong { path: String, max: usize } => "{path}: more than {max} items",
    TooDeep { path: String, max: usize } => "{path}: nested deeper than {max}",
    TooLarge { bytes: u64, max: u64 } => "text is {bytes} bytes, over the limit {max}",
});

errors!(LoadError {
    TooLarge { bytes: u64, max: u64 } => "text is {bytes} bytes, over the limit {max}",
    CarriageReturn { line: usize } => "line {line}: carriage return (files use LF line ends)",
    NoFinalNewline => "text does not end with a line break",
    BadHeader { line: usize } => "line {line}: bad header",
    WrongType { line: usize, expected: String, found: String } => "line {line}: file holds type {found}, expected {expected}",
    NewerVersion { line: usize, file: u32, current: u32 } => "line {line}: file version {file} is newer than type version {current}",
    HashMismatch { line: usize, file: String, current: String } => "line {line}: schema hash {file} does not match {current}",
    BadLine { line: usize } => "line {line}: expected <field> = <value>",
    UnknownField { line: usize, name: String } => "line {line}: unknown field {name}",
    DuplicateField { line: usize, name: String } => "line {line}: field {name} given twice",
    OutOfOrder { line: usize, name: String } => "line {line}: field {name} out of order",
    MissingField { name: String } => "missing field {name}",
    MissingEnd => "missing end line",
    TrailingLine { line: usize } => "line {line}: text after end",
    BadValue { line: usize, path: String } => "line {line}: {path}: bad value",
    BadNumber { line: usize, path: String, text: String } => "line {line}: {path}: bad number {text}",
    IntegerRange { line: usize, path: String, text: String } => "line {line}: {path}: {text} is out of range",
    NonFinite { line: usize, path: String } => "line {line}: {path}: NaN or infinity",
    BadEscape { line: usize, path: String } => "line {line}: {path}: bad escape",
    RawControl { line: usize, path: String } => "line {line}: {path}: raw control character in text",
    BadVariant { line: usize, path: String, variant: String } => "line {line}: {path}: unknown variant {variant}",
    WrongLength { line: usize, path: String, len: usize, expected: usize } => "line {line}: {path}: array has {len} items, expected {expected}",
    StructFields { line: usize, path: String } => "line {line}: {path}: struct fields do not match its type",
    TooLong { line: usize, path: String, max: usize } => "line {line}: {path}: more than {max} items",
    TooDeep { line: usize, path: String, max: usize } => "line {line}: {path}: nested deeper than {max}",
});

// Value diagnostics always carry the same line/path context.
macro_rules! at {
    ($variant:ident, $line:expr, $path:expr $(, $key:ident = $value:expr)* $(,)?) => {
        LoadError::$variant { line: $line, path: $path.into(), $($key: $value),* }
    };
}

#[derive(Clone, Copy)]
enum PathHint<'a> {
    Root(&'a str),
    Field(&'a PathHint<'a>, &'a str),
    Index(&'a PathHint<'a>, usize),
}

impl PathHint<'_> {
    fn format_into(&self, out: &mut String) {
        match self {
            Self::Root(name) => out.push_str(name),
            Self::Field(parent, name) => {
                parent.format_into(out);
                out.push('.');
                out.push_str(name);
            }
            Self::Index(parent, i) => {
                parent.format_into(out);
                let _ = write!(out, "[{i}]");
            }
        }
    }

    fn into_string(self) -> String {
        let mut s = String::new();
        self.format_into(&mut s);
        s
    }
}

#[inline]
fn push_u64(out: &mut String, mut n: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    if n == 0 {
        out.push('0');
        return;
    }
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    if let Ok(s) = std::str::from_utf8(&buf[i..]) {
        out.push_str(s);
    }
}

#[inline]
fn push_i64(out: &mut String, n: i64) {
    if n < 0 {
        out.push('-');
    }
    push_u64(out, n.unsigned_abs());
}

pub fn save_text(desc: &TypeDesc, value: &Value, limits: &Limits) -> Result<String, SaveError> {
    if !desc.accepts_struct(value) {
        return Err(SaveError::WrongKind {
            path: desc.name().into(),
        });
    }
    let hash_bytes = hex16_bytes(schema_hash(desc).map_err(SaveError::Schema)?);
    let hash = std::str::from_utf8(&hash_bytes).unwrap_or("");
    let (name, version) = (desc.name(), desc.version());
    let mut text = String::with_capacity(64 + desc.fields().len() * 32);
    text.push_str("reflect value 1\ntype ");
    text.push_str(name);
    text.push_str(" version=");
    push_u64(&mut text, u64::from(version));
    text.push_str(" hash=");
    text.push_str(hash);
    text.push('\n');
    if let Value::Struct(values) = value {
        for (field, value) in desc.fields().iter().zip(values) {
            text.push_str(&field.name);
            text.push_str(" = ");
            write_value(
                &field.kind,
                value,
                PathHint::Root(&field.name),
                1,
                limits,
                &mut text,
            )?;
            text.push('\n');
        }
    }
    text.push_str("end\n");
    let bytes = text.len() as u64;
    if bytes > limits.max_text_file_bytes {
        return Err(SaveError::TooLarge {
            bytes,
            max: limits.max_text_file_bytes,
        });
    }
    Ok(text)
}

fn write_value(
    kind: &Kind,
    value: &Value,
    path: PathHint<'_>,
    depth: usize,
    limits: &Limits,
    out: &mut String,
) -> Result<(), SaveError> {
    if depth > limits.max_nesting_depth {
        return Err(SaveError::TooDeep {
            path: path.into_string(),
            max: limits.max_nesting_depth,
        });
    }
    match (kind, value) {
        (_, Value::Bool(v)) => out.push_str(if *v { "true" } else { "false" }),
        (_, Value::I64(v)) => push_i64(out, *v),
        (_, Value::U64(v)) => push_u64(out, *v),
        (_, Value::F64(v)) => {
            if !v.is_finite() {
                return Err(SaveError::NonFinite {
                    path: path.into_string(),
                });
            }
            let _ = write!(out, "{v:?}");
        }
        (_, Value::Text(v)) => write_text(out, v),
        (_, Value::Enum(v)) => out.push_str(v),
        (Kind::List(k) | Kind::Array(k, _), Value::List(values)) => {
            if values.len() > limits.max_list_length {
                return Err(SaveError::TooLong {
                    path: path.into_string(),
                    max: limits.max_list_length,
                });
            }
            out.push('[');
            for (i, v) in values.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                write_value(k, v, PathHint::Index(&path, i), depth + 1, limits, out)?;
            }
            out.push(']');
        }
        (Kind::Struct(d), Value::Struct(values)) => {
            out.push('{');
            for (i, (f, v)) in d.fields().iter().zip(values).enumerate() {
                if i != 0 {
                    out.push(',');
                }
                out.push_str(&f.name);
                out.push('=');
                write_value(
                    &f.kind,
                    v,
                    PathHint::Field(&path, &f.name),
                    depth + 1,
                    limits,
                    out,
                )?;
            }
            out.push('}');
        }
        (_, Value::Option(None)) => out.push_str("none"),
        (Kind::Option(k), Value::Option(Some(v))) => {
            out.push_str("some(");
            write_value(k, v, path, depth + 1, limits, out)?;
            out.push(')');
        }
        _ => {
            return Err(SaveError::WrongKind {
                path: path.into_string(),
            });
        }
    }
    Ok(())
}

fn validate_default(
    kind: &Kind,
    value: &Value,
    path: PathHint<'_>,
    depth: usize,
    limits: &Limits,
) -> Result<(), SaveError> {
    if depth > limits.max_nesting_depth {
        return Err(SaveError::TooDeep {
            path: path.into_string(),
            max: limits.max_nesting_depth,
        });
    }
    match (kind, value) {
        (_, Value::Bool(_) | Value::I64(_) | Value::U64(_) | Value::Text(_) | Value::Enum(_))
        | (_, Value::Option(None)) => Ok(()),
        (_, Value::F64(v)) => {
            if !v.is_finite() {
                return Err(SaveError::NonFinite {
                    path: path.into_string(),
                });
            }
            Ok(())
        }
        (Kind::List(k) | Kind::Array(k, _), Value::List(values)) => {
            if values.len() > limits.max_list_length {
                return Err(SaveError::TooLong {
                    path: path.into_string(),
                    max: limits.max_list_length,
                });
            }
            for (i, v) in values.iter().enumerate() {
                validate_default(k, v, PathHint::Index(&path, i), depth + 1, limits)?;
            }
            Ok(())
        }
        (Kind::Struct(d), Value::Struct(values)) => {
            for (f, v) in d.fields().iter().zip(values) {
                validate_default(
                    &f.kind,
                    v,
                    PathHint::Field(&path, &f.name),
                    depth + 1,
                    limits,
                )?;
            }
            Ok(())
        }
        (Kind::Option(k), Value::Option(Some(v))) => {
            validate_default(k, v, path, depth + 1, limits)
        }
        _ => Err(SaveError::WrongKind {
            path: path.into_string(),
        }),
    }
}

fn identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn load_text(desc: &TypeDesc, text: &str, limits: &Limits) -> Result<Loaded, LoadError> {
    let bytes = text.len() as u64;
    if bytes > limits.max_text_file_bytes {
        return Err(LoadError::TooLarge {
            bytes,
            max: limits.max_text_file_bytes,
        });
    }
    if let Some((prefix, _)) = text.split_once('\r') {
        return Err(LoadError::CarriageReturn {
            line: prefix.bytes().filter(|b| *b == b'\n').count() + 1,
        });
    }
    let body = text.strip_suffix('\n').ok_or(LoadError::NoFinalNewline)?;
    let mut lines = body.split('\n');
    if lines.next() != Some("reflect value 1") {
        return Err(LoadError::BadHeader { line: 1 });
    }
    let header = || LoadError::BadHeader { line: 2 };
    let mut parts = lines.next().ok_or_else(header)?.split(' ');
    if parts.next() != Some("type") {
        return Err(header());
    }
    let name = parts.next().ok_or_else(header)?;
    if name != desc.name() {
        return Err(LoadError::WrongType {
            line: 2,
            expected: desc.name().into(),
            found: name.into(),
        });
    }
    let version_str = parts
        .next()
        .and_then(|s| s.strip_prefix("version="))
        .ok_or_else(header)?;
    let version = if version_str.is_empty()
        || version_str.starts_with('0')
        || !version_str.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(header());
    } else {
        version_str.parse::<u32>().map_err(|_| header())?
    };
    if version > desc.version() {
        return Err(LoadError::NewerVersion {
            line: 2,
            file: version,
            current: desc.version(),
        });
    }
    let hash = parts
        .next()
        .and_then(|s| s.strip_prefix("hash="))
        .ok_or_else(header)?;
    if hash.len() != 16
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        || parts.next().is_some()
    {
        return Err(header());
    }
    let current_bytes = hex16_bytes(schema_hash(desc).map_err(LoadError::Schema)?);
    let current = std::str::from_utf8(&current_bytes).unwrap_or("");
    let old = version < desc.version();
    if !old && hash != current {
        return Err(LoadError::HashMismatch {
            line: 2,
            file: hash.into(),
            current: current.into(),
        });
    }
    if !lines.clone().any(|entry| entry == "end") {
        return Err(LoadError::MissingEnd);
    }
    let mut values: Vec<Option<Value>> = vec![None; desc.fields().len()];
    let mut notes = Vec::new();
    let mut previous = None;
    let mut ended = false;
    let mut scratch = String::with_capacity(32);
    for (offset, entry) in lines.enumerate() {
        let line = offset + 3;
        if ended {
            return Err(LoadError::TrailingLine { line });
        }
        if entry == "end" {
            ended = true;
            continue;
        }
        let (name, token) = entry
            .split_once(" = ")
            .filter(|(n, v)| identifier(n) && !v.is_empty())
            .ok_or(LoadError::BadLine { line })?;
        let index = desc.field_index(name).or_else(|| {
            if old {
                desc.fields()
                    .iter()
                    .position(|f| f.renamed_from.as_deref() == Some(name))
            } else {
                None
            }
        });
        let Some(index) = index else {
            if !old {
                return Err(LoadError::UnknownField {
                    line,
                    name: name.into(),
                });
            }
            notes.push(Note::Ignored {
                line,
                name: name.into(),
            });
            continue;
        };
        let field = desc.field(index).ok_or(LoadError::BadLine { line })?;
        let slot = values.get_mut(index).ok_or(LoadError::BadLine { line })?;
        if slot.is_some() {
            return Err(LoadError::DuplicateField {
                line,
                name: field.name.clone(),
            });
        }
        if !old && previous.is_some_and(|i| index < i) {
            return Err(LoadError::OutOfOrder {
                line,
                name: field.name.clone(),
            });
        }
        previous = Some(index);
        let mut parser = Parser {
            rest: token,
            line,
            limits,
            scratch: &mut scratch,
        };
        *slot = Some(parser.value(&field.kind, PathHint::Root(&field.name), 1)?);
        if !parser.rest.is_empty() {
            return Err(parser.bad(PathHint::Root(&field.name)));
        }
        if name != field.name {
            notes.push(Note::Renamed {
                line,
                from: name.into(),
                to: field.name.clone(),
            });
        }
    }
    let mut result = Vec::with_capacity(desc.fields().len());
    for (field, value) in desc.fields().iter().zip(values) {
        let default = field.default.as_ref();
        if let Some(value) = value {
            result.push(value);
        } else if let Some(default) = default.filter(|_| old && field.since > version) {
            // Defaults bypass parsing, but not finiteness, list or depth limits.
            validate_default(&field.kind, default, PathHint::Root(&field.name), 1, limits)
                .map_err(|e| match e {
                    SaveError::NonFinite { path } => at!(NonFinite, 2, path),
                    SaveError::TooLong { path, max } => at!(TooLong, 2, path, max = max),
                    SaveError::TooDeep { path, max } => at!(TooDeep, 2, path, max = max),
                    _ => at!(BadValue, 2, &field.name),
                })?;
            result.push(default.clone());
            notes.push(Note::Defaulted {
                field: field.name.clone(),
            });
        } else {
            return Err(LoadError::MissingField {
                name: field.name.clone(),
            });
        }
    }
    Ok(Loaded {
        value: Value::Struct(result),
        from_version: version,
        notes,
    })
}

struct Parser<'a> {
    rest: &'a str,
    line: usize,
    limits: &'a Limits,
    scratch: &'a mut String,
}

impl Parser<'_> {
    #[inline]
    fn take(&mut self, prefix: &str) -> bool {
        if let Some(rest) = self.rest.strip_prefix(prefix) {
            self.rest = rest;
            true
        } else {
            false
        }
    }

    fn bad(&self, path: PathHint<'_>) -> LoadError {
        at!(BadValue, self.line, path.into_string())
    }

    fn value(&mut self, kind: &Kind, path: PathHint<'_>, depth: usize) -> Result<Value, LoadError> {
        let line = self.line;
        if depth > self.limits.max_nesting_depth {
            return Err(at!(
                TooDeep,
                line,
                path.into_string(),
                max = self.limits.max_nesting_depth
            ));
        }
        match kind {
            Kind::Text | Kind::Any => self.string(path).map(Value::Text),
            Kind::List(k) | Kind::Array(k, _) => {
                if !self.take("[") {
                    return Err(self.bad(path));
                }
                let mut values = Vec::new();
                if !self.take("]") {
                    loop {
                        if values.len() >= self.limits.max_list_length {
                            return Err(at!(
                                TooLong,
                                line,
                                path.into_string(),
                                max = self.limits.max_list_length
                            ));
                        }
                        let idx = values.len();
                        values.push(self.value(k, PathHint::Index(&path, idx), depth + 1)?);
                        if self.take("]") {
                            break;
                        }
                        if !self.take(",") {
                            return Err(self.bad(path));
                        }
                    }
                }
                if let Kind::Array(_, expected) = kind
                    && values.len() != *expected
                {
                    let len = values.len();
                    return Err(at!(
                        WrongLength,
                        line,
                        path.into_string(),
                        len = len,
                        expected = *expected
                    ));
                }
                Ok(Value::List(values))
            }
            Kind::Struct(d) => {
                let error = || at!(StructFields, line, path.into_string());
                if !self.take("{") {
                    return Err(error());
                }
                let mut values = Vec::with_capacity(d.fields().len());
                for (i, field) in d.fields().iter().enumerate() {
                    if (i != 0 && !self.take(",")) || !self.take(&field.name) || !self.take("=") {
                        return Err(error());
                    }
                    values.push(self.value(
                        &field.kind,
                        PathHint::Field(&path, &field.name),
                        depth + 1,
                    )?);
                }
                if !self.take("}") {
                    return Err(error());
                }
                Ok(Value::Struct(values))
            }
            Kind::Option(k) => {
                if self.take("none") {
                    return Ok(Value::Option(None));
                }
                if !self.take("some(") {
                    return Err(self.bad(path));
                }
                let value = self.value(k, path, depth + 1)?;
                if !self.take(")") {
                    return Err(self.bad(path));
                }
                Ok(Value::Option(Some(Box::new(value))))
            }
            _ => {
                let end = self
                    .rest
                    .as_bytes()
                    .iter()
                    .position(|&b| matches!(b, b',' | b']' | b'}' | b')'))
                    .unwrap_or(self.rest.len());
                let token = self.rest.get(..end).ok_or_else(|| self.bad(path))?;
                self.rest = self.rest.get(end..).ok_or_else(|| self.bad(path))?;
                let number = || at!(BadNumber, line, path.into_string(), text = token.into());
                let range = || at!(IntegerRange, line, path.into_string(), text = token.into());
                match kind {
                    Kind::Bool => match token {
                        "true" => Ok(Value::Bool(true)),
                        "false" => Ok(Value::Bool(false)),
                        _ => Err(self.bad(path)),
                    },
                    Kind::I64 | Kind::U64 => {
                        let digits = if matches!(kind, Kind::I64) {
                            token.strip_prefix('-').map_or(token, |s| s)
                        } else {
                            token
                        };
                        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                            return Err(number());
                        }
                        let value = if matches!(kind, Kind::I64) {
                            let v = token.parse::<i64>().map_err(|_| range())?;
                            if (digits.len() > 1 && digits.starts_with('0'))
                                || (v == 0 && token != "0")
                            {
                                return Err(number());
                            }
                            Value::I64(v)
                        } else {
                            let v = token.parse::<u64>().map_err(|_| range())?;
                            if digits.len() > 1 && digits.starts_with('0') {
                                return Err(number());
                            }
                            Value::U64(v)
                        };
                        Ok(value)
                    }
                    Kind::F64 => {
                        let v = token.parse::<f64>().map_err(|_| number())?;
                        if !v.is_finite() {
                            return Err(at!(NonFinite, line, path.into_string()));
                        }
                        self.scratch.clear();
                        let _ = write!(self.scratch, "{v:?}");
                        if self.scratch.as_str() != token {
                            return Err(number());
                        }
                        Ok(Value::F64(v))
                    }
                    Kind::Enum { variants, .. } => {
                        if !variants.iter().any(|v| v == token) {
                            return Err(at!(
                                BadVariant,
                                line,
                                path.into_string(),
                                variant = token.into()
                            ));
                        }
                        Ok(Value::Enum(token.into()))
                    }
                    _ => Err(self.bad(path)),
                }
            }
        }
    }

    fn next(&mut self) -> Option<char> {
        let mut chars = self.rest.chars();
        let ch = chars.next()?;
        self.rest = chars.as_str();
        Some(ch)
    }

    fn string(&mut self, path: PathHint<'_>) -> Result<String, LoadError> {
        let original = self.rest;
        let line = self.line;
        if !self.take("\"") {
            return Err(self.bad(path));
        }
        // Fast path: plain ASCII/UTF-8 string with no escapes or control characters.
        let bytes = self.rest.as_bytes();
        let mut fast_end = None;
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'"' {
                fast_end = Some(i);
                break;
            }
            if b == b'\\' || !(0x20..0x7f).contains(&b) {
                break;
            }
        }
        if let Some(end) = fast_end {
            let s = self.rest[..end].to_owned();
            self.rest = &self.rest[end + 1..];
            return Ok(s);
        }

        let escape = || at!(BadEscape, line, path.into_string());
        let mut value = String::new();
        let mut saw_escape = false;
        loop {
            let ch = self.next().ok_or_else(|| self.bad(path))?;
            match ch {
                '"' => break,
                '\\' => {
                    saw_escape = true;
                    let ch = match self.next().ok_or_else(|| self.bad(path))? {
                        '\\' => '\\',
                        '"' => '"',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        'u' => {
                            if !self.take("{") {
                                return Err(escape());
                            }
                            let mut code = 0;
                            let mut count = 0;
                            loop {
                                let ch = self.next().ok_or_else(|| self.bad(path))?;
                                if ch == '}' {
                                    break;
                                }
                                count += 1;
                                if count > 6 {
                                    return Err(escape());
                                }
                                code = code * 16 + ch.to_digit(16).ok_or_else(escape)?;
                            }
                            if count == 0 {
                                return Err(escape());
                            }
                            char::from_u32(code).ok_or_else(escape)?
                        }
                        _ => return Err(escape()),
                    };
                    value.push(ch);
                }
                ch if ch.is_control() => return Err(at!(RawControl, line, path.into_string())),
                ch => value.push(ch),
            }
        }
        if saw_escape {
            self.scratch.clear();
            write_text(self.scratch, &value);
            if original.get(..original.len() - self.rest.len()) != Some(self.scratch.as_str()) {
                return Err(escape());
            }
        }
        Ok(value)
    }
}
