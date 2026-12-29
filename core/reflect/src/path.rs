//! Root-relative paths and the validated, announced field-edit entry point.

use crate::change::{Change, ChangeError, ChangeSink};
use crate::desc::{FieldDesc, Kind, Reflect, SetError, TypeDesc};
use crate::limits::Limits;
use crate::value::Value;
use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Segment {
    Field(String),
    Index(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Path {
    segments: Vec<Segment>,
}

impl Path {
    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, segment) in self.segments.iter().enumerate() {
            match segment {
                Segment::Field(name) => write!(f, "{}{name}", if i == 0 { "" } else { "." })?,
                Segment::Index(index) => write!(f, "[{index}]")?,
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathError {
    TooLong { len: usize, max: usize },
    Empty,
    EmptySegment { at: usize },
    BadName { at: usize },
    BadChar { at: usize },
    UnclosedIndex { at: usize },
    BadIndex { at: usize, text: String },
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong { len, max } => write!(f, "path is {len} bytes, over the limit {max}"),
            Self::Empty => f.write_str("empty path"),
            Self::EmptySegment { at } => write!(f, "empty name at byte {at}"),
            Self::BadName { at } => write!(f, "bad name at byte {at}"),
            Self::BadChar { at } => write!(f, "unexpected character at byte {at}"),
            Self::UnclosedIndex { at } => write!(f, "unclosed index at byte {at}"),
            Self::BadIndex { at, text } => write!(f, "bad index \"{text}\" at byte {at}"),
        }
    }
}

impl std::error::Error for PathError {}

pub fn parse_path(text: &str, limits: &Limits) -> Result<Path, PathError> {
    if text.len() > limits.max_path_length {
        return Err(PathError::TooLong {
            len: text.len(),
            max: limits.max_path_length,
        });
    }
    if text.is_empty() {
        return Err(PathError::Empty);
    }
    let bytes = text.as_bytes();
    let mut at = 0;
    let mut segments = Vec::new();
    loop {
        match bytes.get(at) {
            None | Some(b'.' | b'[') => return Err(PathError::EmptySegment { at }),
            Some(b) if b.is_ascii_alphabetic() || *b == b'_' => {}
            _ => return Err(PathError::BadName { at }),
        }
        let start = at;
        at += 1;
        while bytes
            .get(at)
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        {
            at += 1;
        }
        // Name boundaries are ASCII; index boundaries are ASCII brackets.
        let name = text
            .get(start..at)
            .ok_or(PathError::BadName { at: start })?;
        segments.push(Segment::Field(name.into()));
        loop {
            match bytes.get(at) {
                None => return Ok(Path { segments }),
                Some(b'.') => {
                    at += 1;
                    break;
                }
                Some(b'[') => {
                    let open = at;
                    at += 1;
                    let start = at;
                    while bytes.get(at).is_some_and(|b| *b != b']') {
                        at += 1;
                    }
                    if bytes.get(at).is_none() {
                        return Err(PathError::UnclosedIndex { at: open });
                    }
                    let raw = text
                        .get(start..at)
                        .ok_or(PathError::BadChar { at: start })?;
                    let bad = || PathError::BadIndex {
                        at: start,
                        text: raw.into(),
                    };
                    if raw.is_empty()
                        || !raw.bytes().all(|b| b.is_ascii_digit())
                        || (raw.len() > 1 && raw.starts_with('0'))
                    {
                        return Err(bad());
                    }
                    segments.push(Segment::Index(raw.parse().map_err(|_| bad())?));
                    at += 1;
                }
                _ => return Err(PathError::BadChar { at }),
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum AccessError {
    NoField {
        path: String,
        name: String,
    },
    IndexOutOfRange {
        path: String,
        index: usize,
        len: usize,
    },
    NotIndexable {
        path: String,
        kind: &'static str,
    },
    NotAStruct {
        path: String,
        kind: &'static str,
    },
    WrongKind {
        path: String,
        expected: &'static str,
        got: &'static str,
    },
    NonFinite {
        path: String,
    },
    OutOfRange {
        path: String,
    },
    ReadOnly {
        path: String,
    },
    TooLong {
        path: String,
        max: usize,
    },
    Set {
        path: String,
        error: SetError,
    },
    Change {
        path: String,
        error: ChangeError,
    },
}

impl fmt::Display for AccessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoField { path, name } => write!(f, "{path}: no field {name}"),
            Self::IndexOutOfRange { path, index, len } => {
                write!(f, "{path}: index {index} out of range (length {len})")
            }
            Self::NotIndexable { path, kind } => write!(f, "{path}: {kind} cannot be indexed"),
            Self::NotAStruct { path, kind } => write!(f, "{path}: {kind} has no fields"),
            Self::WrongKind {
                path,
                expected,
                got,
            } => {
                write!(f, "{path}: expected {expected}, got {got}")
            }
            Self::NonFinite { path } => write!(f, "{path}: NaN or infinity"),
            Self::OutOfRange { path } => write!(f, "{path}: value outside the field's range"),
            Self::ReadOnly { path } => write!(f, "{path}: field is read-only"),
            Self::TooLong { path, max } => write!(f, "{path}: more than {max} items"),
            Self::Set { path, error } => write!(f, "{path}: {error}"),
            Self::Change { path, error } => write!(f, "{path}: {error}"),
        }
    }
}

impl std::error::Error for AccessError {}

fn no_field(path: &str, name: &str) -> AccessError {
    AccessError::NoField {
        path: path.into(),
        name: name.into(),
    }
}

fn root_field<'a>(desc: &'a TypeDesc, path: &Path) -> Result<(usize, &'a FieldDesc), AccessError> {
    let name = match path.segments.first() {
        Some(Segment::Field(name)) => name,
        _ => return Err(no_field(&path.to_string(), "")),
    };
    let index = desc
        .field_index(name)
        .ok_or_else(|| no_field(&path.to_string(), name))?;
    Ok((
        index,
        desc.field(index)
            .ok_or_else(|| no_field(&path.to_string(), name))?,
    ))
}

fn format_prefix(segments: &[Segment]) -> String {
    let mut out = String::new();
    for (i, seg) in segments.iter().enumerate() {
        match seg {
            Segment::Field(name) => {
                if i != 0 {
                    out.push('.');
                }
                out.push_str(name);
            }
            Segment::Index(idx) => {
                use std::fmt::Write as _;
                let _ = write!(out, "[{idx}]");
            }
        }
    }
    out
}

// Both accessors walk an owned snapshot, never mutable object state.
fn walk<'a>(
    mut value: &'a mut Value,
    field: &'a FieldDesc,
    path: &Path,
    writing: bool,
) -> Result<(&'a mut Value, &'a Kind, Option<&'a FieldDesc>), AccessError> {
    if path.segments.len() == 1 {
        if writing && field.readonly {
            return Err(AccessError::ReadOnly {
                path: field.name.clone(),
            });
        }
        return Ok((value, &field.kind, Some(field)));
    }
    let mut target = Some(field);
    let mut kind = &field.kind;
    let mut first_readonly_len: Option<usize> = if writing && field.readonly {
        Some(1)
    } else {
        None
    };
    for (seg_idx, segment) in path.segments.iter().enumerate().skip(1) {
        let (index, next, next_field) = match (segment, kind) {
            (Segment::Field(name), Kind::Struct(desc)) => {
                let i = desc
                    .field_index(name)
                    .ok_or_else(|| no_field(&path.to_string(), name))?;
                let f = desc
                    .field(i)
                    .ok_or_else(|| no_field(&path.to_string(), name))?;
                if writing && f.readonly && first_readonly_len.is_none() {
                    first_readonly_len = Some(seg_idx + 1);
                }
                (i, &f.kind, Some(f))
            }
            (Segment::Index(i), Kind::List(k) | Kind::Array(k, _)) => (*i, k.as_ref(), None),
            (Segment::Field(_), _) => {
                return Err(AccessError::NotAStruct {
                    path: path.to_string(),
                    kind: kind.name(),
                });
            }
            (Segment::Index(_), _) => {
                return Err(AccessError::NotIndexable {
                    path: path.to_string(),
                    kind: kind.name(),
                });
            }
        };
        let got = value.kind_name();
        value = match (segment, value) {
            (Segment::Field(name), Value::Struct(items)) => items
                .get_mut(index)
                .ok_or_else(|| no_field(&path.to_string(), name))?,
            (Segment::Index(_), Value::List(items)) => {
                let len = items.len();
                items
                    .get_mut(index)
                    .ok_or_else(|| AccessError::IndexOutOfRange {
                        path: path.to_string(),
                        index,
                        len,
                    })?
            }
            _ => {
                return Err(AccessError::WrongKind {
                    path: path.to_string(),
                    expected: kind.name(),
                    got,
                });
            }
        };
        kind = next;
        target = next_field;
    }
    if let Some(ro_len) = first_readonly_len {
        return Err(AccessError::ReadOnly {
            path: format_prefix(&path.segments[..ro_len]),
        });
    }
    Ok((value, kind, target))
}

pub fn get_path(root: &dyn Reflect, path: &Path) -> Result<Value, AccessError> {
    let owned_desc;
    let desc = match root.dyn_desc_ref() {
        Some(d) => d,
        None => {
            owned_desc = root.dyn_desc();
            &owned_desc
        }
    };
    let (index, field) = root_field(desc, path)?;
    let mut top = root
        .get(index)
        .ok_or_else(|| no_field(&path.to_string(), &field.name))?;
    if path.segments.len() == 1 {
        return Ok(top);
    }
    let (value, _, _) = walk(&mut top, field, path, false)?;
    Ok(value.clone())
}

// Separate passes preserve non-finite-before-length error precedence.
#[inline]
fn values_valid(value: &Value, max: Option<usize>) -> bool {
    match value {
        Value::Bool(_) | Value::I64(_) | Value::U64(_) | Value::Text(_) | Value::Enum(_) => true,
        Value::F64(n) => max.is_some() || n.is_finite(),
        Value::Option(None) => true,
        Value::Option(Some(inner)) => values_valid(inner, max),
        Value::List(_) | Value::Struct(_) => values_valid_iter(value, max),
    }
}

fn values_valid_iter(root: &Value, max: Option<usize>) -> bool {
    let mut pending = vec![root];
    while let Some(value) = pending.pop() {
        match value {
            Value::F64(n) if max.is_none() && !n.is_finite() => return false,
            Value::List(items) if max.is_some_and(|max| items.len() > max) => return false,
            Value::List(items) | Value::Struct(items) => pending.extend(items),
            Value::Option(Some(item)) => pending.push(item),
            _ => {}
        }
    }
    true
}

#[derive(Clone, Copy)]
enum RangePath<'a> {
    Root(&'a Path),
    Field(&'a RangePath<'a>, &'a str),
    Index(&'a RangePath<'a>, usize),
}

impl RangePath<'_> {
    fn format_into(&self, out: &mut String) {
        use std::fmt::Write as _;
        match self {
            Self::Root(path) => {
                let _ = write!(out, "{path}");
            }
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

fn ranges(
    kind: &Kind,
    value: &Value,
    field: Option<&FieldDesc>,
    path: RangePath<'_>,
) -> Result<(), AccessError> {
    if let Some(field) = field {
        let inside = match value {
            Value::F64(n) => {
                field.min.is_none_or(|min| *n >= min) && field.max.is_none_or(|max| *n <= max)
            }
            Value::I64(n) => integer_range(i128::from(*n), field),
            Value::U64(n) => integer_range(i128::from(*n), field),
            _ => true,
        };
        if !inside {
            return Err(AccessError::OutOfRange {
                path: path.into_string(),
            });
        }
    }
    match (kind, value) {
        (Kind::Struct(desc), Value::Struct(items)) => {
            for (field, item) in desc.fields().iter().zip(items) {
                ranges(
                    &field.kind,
                    item,
                    Some(field),
                    RangePath::Field(&path, &field.name),
                )?;
            }
        }
        (Kind::List(k) | Kind::Array(k, _), Value::List(items)) => {
            for (i, item) in items.iter().enumerate() {
                ranges(k, item, field, RangePath::Index(&path, i))?;
            }
        }
        (Kind::Option(k), Value::Option(Some(item))) => ranges(k, item, field, path)?,
        _ => {}
    }
    Ok(())
}

fn integer_range(n: i128, field: &FieldDesc) -> bool {
    field.min.is_none_or(|min| n >= min.ceil() as i128)
        && field.max.is_none_or(|max| n <= max.floor() as i128)
}

#[inline]
fn holds_readonly(kind: &Kind) -> bool {
    match kind {
        Kind::Struct(desc) => desc.has_readonly_tree(),
        Kind::List(k) | Kind::Array(k, _) | Kind::Option(k) => holds_readonly(k),
        _ => false,
    }
}

pub fn set_path(
    root: &mut dyn Reflect,
    path: &Path,
    value: Value,
    limits: &Limits,
    sink: &mut dyn ChangeSink,
) -> Result<(), AccessError> {
    let owned_desc;
    let desc = match root.dyn_desc_ref() {
        Some(d) => d,
        None => {
            owned_desc = root.dyn_desc();
            &owned_desc
        }
    };
    let (index, field) = root_field(desc, path)?;
    if path.segments.len() == 1 {
        let old = root
            .get(index)
            .ok_or_else(|| no_field(&field.name, &field.name))?;
        if field.readonly {
            return Err(AccessError::ReadOnly {
                path: field.name.clone(),
            });
        }
        let kind = &field.kind;
        if !kind.accepts(&value) {
            return Err(AccessError::WrongKind {
                path: field.name.clone(),
                expected: kind.name(),
                got: value.kind_name(),
            });
        }
        if !values_valid(&value, None) {
            return Err(AccessError::NonFinite {
                path: field.name.clone(),
            });
        }
        if !values_valid(&value, Some(limits.max_list_length)) {
            return Err(AccessError::TooLong {
                path: field.name.clone(),
                max: limits.max_list_length,
            });
        }
        ranges(kind, &value, Some(field), RangePath::Root(path))?;
        if holds_readonly(kind) && old != value {
            return Err(AccessError::ReadOnly {
                path: field.name.clone(),
            });
        }
        let change = Change::new(desc.name(), &field.name, old, value).map_err(|error| {
            AccessError::Change {
                path: field.name.clone(),
                error,
            }
        })?;
        root.set(index, change.new_value().clone())
            .map_err(|error| AccessError::Set {
                path: change.path().to_owned(),
                error,
            })?;
        sink.changed(&change);
        return Ok(());
    }

    let mut top = root
        .get(index)
        .ok_or_else(|| no_field(&path.to_string(), &field.name))?;
    let (target, kind, target_field) = walk(&mut top, field, path, true)?;
    if !kind.accepts(&value) {
        return Err(AccessError::WrongKind {
            path: path.to_string(),
            expected: kind.name(),
            got: value.kind_name(),
        });
    }
    if !values_valid(&value, None) {
        return Err(AccessError::NonFinite {
            path: path.to_string(),
        });
    }
    if !values_valid(&value, Some(limits.max_list_length)) {
        return Err(AccessError::TooLong {
            path: path.to_string(),
            max: limits.max_list_length,
        });
    }
    ranges(kind, &value, target_field, RangePath::Root(path))?;
    if holds_readonly(kind) && *target != value {
        return Err(AccessError::ReadOnly {
            path: path.to_string(),
        });
    }
    let old = target.clone();
    *target = value.clone();
    let text = path.to_string();
    let change =
        Change::new(desc.name(), &text, old, value).map_err(|error| AccessError::Change {
            path: text.clone(),
            error,
        })?;
    root.set(index, top)
        .map_err(|error| AccessError::Set { path: text, error })?;
    sink.changed(&change);
    Ok(())
}
