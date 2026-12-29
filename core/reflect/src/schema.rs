//! Canonical schema text and its FNV-1a 64 version signal.
//!
//! R9's docs/NODE16.md will copy these rules: LF-terminated lines, single spaces
//! between items, a `reflect schema 1` header, then root-first depth-first type
//! blocks (`type Name version=V fields=N`, ordered field lines, `end`).
//! Fields write name, kind, since, then present label/unit/min/max/readonly/hidden/
//! default/renamed_from in that order. Kinds use list<K>, array<K;N>, struct<Name>,
//! option<K>, enum<Name:V1|V2>; scalars use their lowercase names. Floats use 0x
//! plus sixteen lowercase bit-pattern digits; integers use decimal. Quoted UTF-8
//! strings escape backslash, quote, LF, CR, TAB and other controls as \u{hex}.
//! Defaults use comma-separated [] lists, {} structs, none/some(v) options,
//! true/false booleans and bare enum variants. Equal named types appear once.

use crate::desc::{Kind, TypeDesc};
use crate::value::Value;
use std::collections::BTreeMap;
use std::fmt;

/// FNV-1a 64, using the standard offset basis and wrapping prime multiplication.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Formats exactly sixteen zero-padded lowercase hexadecimal digits into a stack buffer.
#[inline]
pub(crate) fn hex16_bytes(mut hash: u64) -> [u8; 16] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [b'0'; 16];
    for i in (0..16).rev() {
        out[i] = HEX[(hash & 0xf) as usize];
        hash >>= 4;
    }
    out
}

/// Formats exactly sixteen zero-padded lowercase hexadecimal digits.
pub fn hash_hex(hash: u64) -> String {
    let bytes = hex16_bytes(hash);
    std::str::from_utf8(&bytes).unwrap_or("").to_owned()
}

/// A schema cannot assign different descriptors to one type name.
#[derive(Clone, Debug, PartialEq)]
pub enum SchemaError {
    /// A nested type differs from the first descriptor with this name.
    ConflictingType {
        /// The shared type name.
        name: String,
    },
}

impl std::fmt::Display for SchemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConflictingType { name } => write!(f, "conflicting schema type: {name}"),
        }
    }
}

impl std::error::Error for SchemaError {}

trait SchemaSink {
    fn push_str(&mut self, s: &str);
    fn push_char(&mut self, ch: char);
    fn write_fmt(&mut self, args: fmt::Arguments<'_>);
}

impl SchemaSink for String {
    #[inline]
    fn push_str(&mut self, s: &str) {
        String::push_str(self, s);
    }
    #[inline]
    fn push_char(&mut self, ch: char) {
        String::push(self, ch);
    }
    #[inline]
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) {
        let _ = fmt::Write::write_fmt(self, args);
    }
}

struct FnvSink(u64);

impl FnvSink {
    #[inline]
    fn new() -> Self {
        Self(0xcbf29ce484222325u64)
    }

    #[inline]
    fn write_bytes(&mut self, bytes: &[u8]) {
        let mut h = self.0;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
        self.0 = h;
    }
}

impl fmt::Write for FnvSink {
    #[inline]
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.write_bytes(s.as_bytes());
        Ok(())
    }
}

impl SchemaSink for FnvSink {
    #[inline]
    fn push_str(&mut self, s: &str) {
        self.write_bytes(s.as_bytes());
    }
    #[inline]
    fn push_char(&mut self, ch: char) {
        let mut buf = [0u8; 4];
        self.write_bytes(ch.encode_utf8(&mut buf).as_bytes());
    }
    #[inline]
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) {
        let _ = fmt::Write::write_fmt(self, args);
    }
}

fn collect_schema_types(desc: &TypeDesc) -> Result<Vec<&TypeDesc>, SchemaError> {
    let mut seen = BTreeMap::new();
    seen.insert(desc.name(), desc);
    let mut types = vec![desc];
    let mut pending: Vec<_> = desc.fields().iter().rev().map(|f| &f.kind).collect();
    while let Some(mut kind) = pending.pop() {
        loop {
            match kind {
                Kind::List(inner) | Kind::Array(inner, _) | Kind::Option(inner) => kind = inner,
                Kind::Struct(nested) => {
                    if let Some(first) = seen.get(nested.name()) {
                        if *first != nested.as_ref() {
                            return Err(SchemaError::ConflictingType {
                                name: nested.name().into(),
                            });
                        }
                    } else {
                        seen.insert(nested.name(), nested.as_ref());
                        types.push(nested.as_ref());
                        pending.extend(nested.fields().iter().rev().map(|f| &f.kind));
                    }
                    break;
                }
                _ => break,
            }
        }
    }
    Ok(types)
}

fn emit_schema<S: SchemaSink>(desc: &TypeDesc, out: &mut S) -> Result<(), SchemaError> {
    let types = collect_schema_types(desc)?;
    out.push_str("reflect schema 1\n");
    for ty in types {
        out.write_fmt(format_args!(
            "type {} version={} fields={}\n",
            ty.name(),
            ty.version(),
            ty.fields().len()
        ));
        for field in ty.fields() {
            out.push_str("field ");
            out.push_str(&field.name);
            out.push_str(" kind=");
            write_kind_into(out, &field.kind);
            out.write_fmt(format_args!(" since={}", field.since));
            for (key, value) in [("label", &field.label), ("unit", &field.unit)] {
                if let Some(value) = value {
                    out.push_char(' ');
                    out.push_str(key);
                    out.push_char('=');
                    write_text_into(out, value);
                }
            }
            for (key, value) in [("min", field.min), ("max", field.max)] {
                if let Some(value) = value {
                    let hex = hex16_bytes(value.to_bits());
                    out.push_char(' ');
                    out.push_str(key);
                    out.push_str("=0x");
                    out.push_str(std::str::from_utf8(&hex).unwrap_or(""));
                }
            }
            if field.readonly {
                out.push_str(" readonly");
            }
            if field.hidden {
                out.push_str(" hidden");
            }
            if let Some(value) = &field.default {
                out.push_str(" default=");
                write_value_into(out, value);
            }
            if let Some(name) = &field.renamed_from {
                out.push_str(" renamed_from=");
                out.push_str(name);
            }
            out.push_char('\n');
        }
        out.push_str("end\n");
    }
    Ok(())
}

/// Writes the root and all nested struct descriptors in canonical form.
pub fn schema_text(desc: &TypeDesc) -> Result<String, SchemaError> {
    let mut text = String::with_capacity(128 + desc.fields().len() * 48);
    emit_schema(desc, &mut text)?;
    Ok(text)
}

pub(crate) fn compute_schema_hash(desc: &TypeDesc) -> Result<u64, SchemaError> {
    let mut sink = FnvSink::new();
    emit_schema(desc, &mut sink)?;
    Ok(sink.0)
}

/// Hashes exactly the bytes returned by `schema_text`.
pub fn schema_hash(desc: &TypeDesc) -> Result<u64, SchemaError> {
    desc.cached_schema_hash()
}

fn write_kind_into<S: SchemaSink>(out: &mut S, mut kind: &Kind) {
    enum Ending {
        Close,
        Array(usize),
    }
    let mut endings = Vec::new();
    loop {
        match kind {
            Kind::List(inner) | Kind::Option(inner) => {
                out.push_str(kind.name());
                out.push_char('<');
                endings.push(Ending::Close);
                kind = inner;
            }
            Kind::Array(inner, size) => {
                out.push_str("array<");
                endings.push(Ending::Array(*size));
                kind = inner;
            }
            Kind::Struct(desc) => {
                out.push_str("struct<");
                out.push_str(desc.name());
                out.push_char('>');
                break;
            }
            Kind::Enum { name, variants } => {
                out.push_str("enum<");
                out.push_str(name);
                out.push_char(':');
                for (i, v) in variants.iter().enumerate() {
                    if i != 0 {
                        out.push_char('|');
                    }
                    out.push_str(v);
                }
                out.push_char('>');
                break;
            }
            _ => {
                out.push_str(kind.name());
                break;
            }
        }
    }
    for ending in endings.into_iter().rev() {
        match ending {
            Ending::Close => out.push_char('>'),
            Ending::Array(size) => out.write_fmt(format_args!(";{size}>")),
        }
    }
}

fn write_text_into<S: SchemaSink>(out: &mut S, value: &str) {
    out.push_char('"');
    let bytes = value.as_bytes();
    let mut start = 0usize;
    for (i, ch) in value.char_indices() {
        let esc = match ch {
            '\\' => Some("\\\\"),
            '"' => Some("\\\""),
            '\n' => Some("\\n"),
            '\r' => Some("\\r"),
            '\t' => Some("\\t"),
            ch if ch.is_control() => {
                if start < i {
                    out.push_str(&value[start..i]);
                }
                out.write_fmt(format_args!("\\u{{{:x}}}", u32::from(ch)));
                start = i + ch.len_utf8();
                continue;
            }
            _ => None,
        };
        if let Some(esc) = esc {
            if start < i {
                out.push_str(&value[start..i]);
            }
            out.push_str(esc);
            start = i + ch.len_utf8();
        }
    }
    if start < bytes.len() {
        out.push_str(&value[start..]);
    }
    out.push_char('"');
}

pub(crate) fn write_text(text: &mut String, value: &str) {
    write_text_into(text, value);
}

fn write_value_into<S: SchemaSink>(out: &mut S, value: &Value) {
    enum Part<'a> {
        Value(&'a Value),
        Char(char),
    }
    let mut pending = vec![Part::Value(value)];
    while let Some(part) = pending.pop() {
        let value = match part {
            Part::Char(ch) => {
                out.push_char(ch);
                continue;
            }
            Part::Value(value) => value,
        };
        match value {
            Value::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Value::I64(value) => out.write_fmt(format_args!("{value}")),
            Value::U64(value) => out.write_fmt(format_args!("{value}")),
            Value::F64(value) => {
                let hex = hex16_bytes(value.to_bits());
                out.push_str("0x");
                out.push_str(std::str::from_utf8(&hex).unwrap_or(""));
            }
            Value::Text(value) => write_text_into(out, value),
            Value::Enum(value) => out.push_str(value),
            Value::Option(None) => out.push_str("none"),
            Value::Option(Some(value)) => {
                out.push_str("some(");
                pending.push(Part::Char(')'));
                pending.push(Part::Value(value));
            }
            Value::List(values) | Value::Struct(values) => {
                let (open, close) = if matches!(value, Value::List(_)) {
                    ('[', ']')
                } else {
                    ('{', '}')
                };
                out.push_char(open);
                pending.push(Part::Char(close));
                for (i, value) in values.iter().enumerate().rev() {
                    pending.push(Part::Value(value));
                    if i != 0 {
                        pending.push(Part::Char(','));
                    }
                }
            }
        }
    }
}
