//! RFC 6902 JSON Patch over [`JsonValue`].
//!
//! [`parse_patch`] turns a patch document (a JSON array of operation objects)
//! into a list of [`PatchOp`]s. [`apply_patch`] applies a list atomically: it
//! works on a clone, so the input is returned untouched on any error.
//! [`apply_op`] applies a single operation in place and also leaves the
//! document unchanged when it fails.
//!
//! Semantics follow RFC 6902:
//!
//! - `add` at `-` appends, at an index equal to the array length inserts at
//!   the end, and at a larger index fails with [`PatchError::IndexOutOfBounds`].
//!   `add` on an existing object member replaces it, and `add` at the root
//!   replaces the whole document.
//! - `remove` at the root is [`PatchError::InvalidOperation`].
//! - `move` whose `from` is a proper prefix of `path` is
//!   [`PatchError::MoveIntoChild`]; `move` with `from == path` is a no-op
//!   (the `from` location must still exist).
//! - `test` uses structural equality. [`JsonValue`] distinguishes `Int` from
//!   `Float`, so numbers are compared by numeric value: `1` equals `1.0`, but
//!   only when the float is integral and exactly representable as that `i64`.
//!   `NaN` equals nothing. Strings never equal numbers.
//!
//! Determinism: objects are `BTreeMap`s, so serialising a result with
//! [`crate::to_json_canonical`] is stable. Traversal and equality are
//! iterative, and pointer depth is capped by
//! [`crate::json_pointer::MAX_POINTER_DEPTH`] on parsing, so no input can
//! drive unbounded recursion here. No function in this module panics on
//! malformed input.

use std::collections::BTreeMap;
use std::fmt;

use crate::json::JsonValue;
use crate::json_pointer::{ArrayIndex, JsonPointer, PointerError, array_index};

/// One RFC 6902 patch operation.
#[derive(Debug, Clone, PartialEq)]
pub enum PatchOp {
    Add {
        path: JsonPointer,
        value: JsonValue,
    },
    Remove {
        path: JsonPointer,
    },
    Replace {
        path: JsonPointer,
        value: JsonValue,
    },
    Move {
        from: JsonPointer,
        path: JsonPointer,
    },
    Copy {
        from: JsonPointer,
        path: JsonPointer,
    },
    Test {
        path: JsonPointer,
        value: JsonValue,
    },
}

impl PatchOp {
    /// The RFC 6902 `op` name of this operation.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Add { .. } => "add",
            Self::Remove { .. } => "remove",
            Self::Replace { .. } => "replace",
            Self::Move { .. } => "move",
            Self::Copy { .. } => "copy",
            Self::Test { .. } => "test",
        }
    }

    /// The target `path` of this operation.
    pub fn path(&self) -> &JsonPointer {
        match self {
            Self::Add { path, .. }
            | Self::Remove { path }
            | Self::Replace { path, .. }
            | Self::Move { path, .. }
            | Self::Copy { path, .. }
            | Self::Test { path, .. } => path,
        }
    }
}

/// Errors produced while parsing or applying a patch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchError {
    /// A pointer string or array index token was malformed.
    Pointer(PointerError),
    /// A referenced location (or its parent) does not exist.
    PathNotFound(String),
    /// Traversal reached a scalar where an object or array was required.
    NotAContainer(String),
    /// An array index is past the permitted range for the operation.
    IndexOutOfBounds {
        path: String,
        index: usize,
        len: usize,
    },
    /// A `move` would place a value inside itself.
    MoveIntoChild(String),
    /// A `test` operation found a different value (or none).
    TestFailed(String),
    /// The patch document or an operation is structurally invalid.
    InvalidOperation(String),
}

impl fmt::Display for PatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pointer(err) => write!(f, "invalid JSON pointer: {err}"),
            Self::PathNotFound(path) => write!(f, "path {path:?} does not exist"),
            Self::NotAContainer(path) => {
                write!(f, "value at {path:?} is not an object or array")
            }
            Self::IndexOutOfBounds { path, index, len } => write!(
                f,
                "array index {index} at {path:?} out of bounds for length {len}"
            ),
            Self::MoveIntoChild(path) => {
                write!(f, "cannot move {path:?} into one of its own children")
            }
            Self::TestFailed(path) => write!(f, "test failed at {path:?}"),
            Self::InvalidOperation(msg) => write!(f, "invalid patch operation: {msg}"),
        }
    }
}

impl std::error::Error for PatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Pointer(err) => Some(err),
            _ => None,
        }
    }
}

impl From<PointerError> for PatchError {
    fn from(err: PointerError) -> Self {
        Self::Pointer(err)
    }
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// Parses an RFC 6902 patch document into operations.
///
/// The document must be an array of objects, each with a string `op` and a
/// string `path`. `value` is required for `add`, `replace` and `test`, and a
/// string `from` for `move` and `copy`. Unrecognised members are ignored
/// (RFC 6902 section 4). An unknown `op` is [`PatchError::InvalidOperation`].
pub fn parse_patch(doc: &JsonValue) -> Result<Vec<PatchOp>, PatchError> {
    let JsonValue::Array(items) = doc else {
        return Err(PatchError::InvalidOperation(
            "patch document must be a JSON array".to_owned(),
        ));
    };
    items
        .iter()
        .enumerate()
        .map(|(i, item)| parse_op(i, item))
        .collect()
}

fn parse_op(i: usize, item: &JsonValue) -> Result<PatchOp, PatchError> {
    let JsonValue::Object(obj) = item else {
        return Err(PatchError::InvalidOperation(format!(
            "operation {i} must be a JSON object"
        )));
    };
    let op = required_str(obj, i, "op")?;
    let path = JsonPointer::parse(required_str(obj, i, "path")?)?;
    let value = |name: &str| {
        obj.get("value").cloned().ok_or_else(|| {
            PatchError::InvalidOperation(format!(
                "operation {i} ({name}) is missing member \"value\""
            ))
        })
    };
    let from = || -> Result<JsonPointer, PatchError> {
        Ok(JsonPointer::parse(required_str(obj, i, "from")?)?)
    };
    Ok(match op {
        "add" => PatchOp::Add {
            path,
            value: value(op)?,
        },
        "remove" => PatchOp::Remove { path },
        "replace" => PatchOp::Replace {
            path,
            value: value(op)?,
        },
        "move" => PatchOp::Move {
            from: from()?,
            path,
        },
        "copy" => PatchOp::Copy {
            from: from()?,
            path,
        },
        "test" => PatchOp::Test {
            path,
            value: value(op)?,
        },
        other => {
            return Err(PatchError::InvalidOperation(format!(
                "operation {i} has unknown op {other:?}"
            )));
        }
    })
}

fn required_str<'a>(
    obj: &'a BTreeMap<String, JsonValue>,
    i: usize,
    member: &str,
) -> Result<&'a str, PatchError> {
    match obj.get(member) {
        Some(JsonValue::String(s)) => Ok(s),
        Some(_) => Err(PatchError::InvalidOperation(format!(
            "operation {i} member {member:?} must be a string"
        ))),
        None => Err(PatchError::InvalidOperation(format!(
            "operation {i} is missing member {member:?}"
        ))),
    }
}

// ---------------------------------------------------------------------------
// Application
// ---------------------------------------------------------------------------

/// Applies `ops` in order to a clone of `target` and returns the result.
///
/// Atomic: if any operation fails, the error is returned and `target` (which
/// is only borrowed) is untouched; no partially patched document escapes.
pub fn apply_patch(target: &JsonValue, ops: &[PatchOp]) -> Result<JsonValue, PatchError> {
    let mut doc = target.clone();
    for op in ops {
        apply_op(&mut doc, op)?;
    }
    Ok(doc)
}

/// Applies one operation to `doc` in place.
///
/// On error `doc` is left exactly as it was.
pub fn apply_op(doc: &mut JsonValue, op: &PatchOp) -> Result<(), PatchError> {
    match op {
        PatchOp::Add { path, value } => add(doc, path, value.clone()),
        PatchOp::Remove { path } => remove(doc, path).map(drop),
        PatchOp::Replace { path, value } => replace(doc, path, value.clone()),
        PatchOp::Move { from, path } => move_value(doc, from, path),
        PatchOp::Copy { from, path } => {
            let value = get(doc, from)?.clone();
            add(doc, path, value)
        }
        PatchOp::Test { path, value } => {
            let actual = get(doc, path).map_err(|_| PatchError::TestFailed(path.to_string()))?;
            if json_equal(actual, value) {
                Ok(())
            } else {
                Err(PatchError::TestFailed(path.to_string()))
            }
        }
    }
}

/// Pointer string for the first `n` tokens of `ptr`, for error messages.
fn prefix_string(ptr: &JsonPointer, n: usize) -> String {
    let mut p = JsonPointer::root();
    for t in ptr.tokens().iter().take(n) {
        p.push(t);
    }
    p.to_string()
}

/// Resolves an existing element index within an array during traversal or
/// for `remove`/`replace`. `-` never names an existing element.
fn existing_index(
    ptr: &JsonPointer,
    depth: usize,
    token: &str,
    len: usize,
) -> Result<usize, PatchError> {
    match array_index(token, len) {
        Ok(ArrayIndex::At(i)) => Ok(i),
        Ok(ArrayIndex::End) => Err(PatchError::PathNotFound(prefix_string(ptr, depth + 1))),
        Err(PointerError::IndexOutOfRange { index, len }) => Err(PatchError::IndexOutOfBounds {
            path: prefix_string(ptr, depth + 1),
            index,
            len,
        }),
        Err(err) => Err(PatchError::Pointer(err)),
    }
}

/// Shared reference to the value at `ptr`.
fn get<'a>(doc: &'a JsonValue, ptr: &JsonPointer) -> Result<&'a JsonValue, PatchError> {
    let mut cur = doc;
    for (depth, token) in ptr.tokens().iter().enumerate() {
        cur = match cur {
            JsonValue::Object(map) => map
                .get(token)
                .ok_or_else(|| PatchError::PathNotFound(prefix_string(ptr, depth + 1)))?,
            JsonValue::Array(items) => {
                let i = existing_index(ptr, depth, token, items.len())?;
                items
                    .get(i)
                    .ok_or_else(|| PatchError::PathNotFound(prefix_string(ptr, depth + 1)))?
            }
            _ => return Err(PatchError::NotAContainer(prefix_string(ptr, depth))),
        };
    }
    Ok(cur)
}

/// Mutable reference to the container holding the last token of `ptr`, plus
/// that token. `ptr` must not be the root.
fn parent_mut<'a, 'p>(
    doc: &'a mut JsonValue,
    ptr: &'p JsonPointer,
) -> Result<(&'a mut JsonValue, &'p str), PatchError> {
    let Some((last, init)) = ptr.tokens().split_last() else {
        return Err(PatchError::InvalidOperation(
            "operation requires a non-root path".to_owned(),
        ));
    };
    let mut cur = doc;
    for (depth, token) in init.iter().enumerate() {
        cur = match cur {
            JsonValue::Object(map) => map
                .get_mut(token)
                .ok_or_else(|| PatchError::PathNotFound(prefix_string(ptr, depth + 1)))?,
            JsonValue::Array(items) => {
                let i = existing_index(ptr, depth, token, items.len())?;
                items
                    .get_mut(i)
                    .ok_or_else(|| PatchError::PathNotFound(prefix_string(ptr, depth + 1)))?
            }
            _ => return Err(PatchError::NotAContainer(prefix_string(ptr, depth))),
        };
    }
    Ok((cur, last))
}

/// Inserts `value` at `ptr`. Fails without mutating `doc`.
fn add(doc: &mut JsonValue, ptr: &JsonPointer, value: JsonValue) -> Result<(), PatchError> {
    if ptr.tokens().is_empty() {
        *doc = value;
        return Ok(());
    }
    let depth = ptr.tokens().len() - 1;
    let (parent, token) = parent_mut(doc, ptr)?;
    match parent {
        JsonValue::Object(map) => {
            map.insert(token.to_owned(), value);
            Ok(())
        }
        JsonValue::Array(items) => {
            let len = items.len();
            // Index == len is a valid insertion point, so validate against len + 1.
            let at = match array_index(token, len.saturating_add(1)) {
                Ok(ArrayIndex::End) => len,
                Ok(ArrayIndex::At(i)) => i,
                Err(PointerError::IndexOutOfRange { index, .. }) => {
                    return Err(PatchError::IndexOutOfBounds {
                        path: ptr.to_string(),
                        index,
                        len,
                    });
                }
                Err(err) => return Err(PatchError::Pointer(err)),
            };
            items.insert(at, value);
            Ok(())
        }
        _ => Err(PatchError::NotAContainer(prefix_string(ptr, depth))),
    }
}

/// Where a removed value lived, so a failed `move` can put it back.
enum Slot {
    Key(String),
    Index(usize),
}

/// Removes and returns the value at `ptr`. Fails without mutating `doc`.
fn remove(doc: &mut JsonValue, ptr: &JsonPointer) -> Result<(JsonValue, Slot), PatchError> {
    if ptr.tokens().is_empty() {
        return Err(PatchError::InvalidOperation(
            "cannot remove the document root".to_owned(),
        ));
    }
    let depth = ptr.tokens().len() - 1;
    let (parent, token) = parent_mut(doc, ptr)?;
    match parent {
        JsonValue::Object(map) => map
            .remove(token)
            .map(|v| (v, Slot::Key(token.to_owned())))
            .ok_or_else(|| PatchError::PathNotFound(ptr.to_string())),
        JsonValue::Array(items) => {
            let i = existing_index(ptr, depth, token, items.len())?;
            Ok((items.remove(i), Slot::Index(i)))
        }
        _ => Err(PatchError::NotAContainer(prefix_string(ptr, depth))),
    }
}

/// Replaces the existing value at `ptr`. Fails without mutating `doc`.
fn replace(doc: &mut JsonValue, ptr: &JsonPointer, value: JsonValue) -> Result<(), PatchError> {
    if ptr.tokens().is_empty() {
        *doc = value;
        return Ok(());
    }
    let depth = ptr.tokens().len() - 1;
    let (parent, token) = parent_mut(doc, ptr)?;
    let slot = match parent {
        JsonValue::Object(map) => map
            .get_mut(token)
            .ok_or_else(|| PatchError::PathNotFound(ptr.to_string()))?,
        JsonValue::Array(items) => {
            let i = existing_index(ptr, depth, token, items.len())?;
            items
                .get_mut(i)
                .ok_or_else(|| PatchError::PathNotFound(ptr.to_string()))?
        }
        _ => return Err(PatchError::NotAContainer(prefix_string(ptr, depth))),
    };
    *slot = value;
    Ok(())
}

/// RFC 6902 `move`: remove from `from`, then add at `path`.
fn move_value(
    doc: &mut JsonValue,
    from: &JsonPointer,
    path: &JsonPointer,
) -> Result<(), PatchError> {
    if from == path {
        // A no-op, but the source must still exist.
        return get(doc, from).map(drop);
    }
    if from.is_prefix_of(path) {
        return Err(PatchError::MoveIntoChild(from.to_string()));
    }
    let (value, slot) = remove(doc, from)?;
    // `add` does not take ownership on failure paths, so keep a copy to
    // restore the source; this keeps `apply_op` all-or-nothing.
    let backup = value.clone();
    if let Err(err) = add(doc, path, value) {
        restore(doc, from, slot, backup);
        return Err(err);
    }
    Ok(())
}

/// Puts a value removed by [`remove`] back exactly where it was.
fn restore(doc: &mut JsonValue, from: &JsonPointer, slot: Slot, value: JsonValue) {
    // The parent existed a moment ago and the failed `add` did not mutate
    // anything, so this lookup succeeds; failure is ignored rather than panicking.
    if let Ok((parent, _)) = parent_mut(doc, from) {
        match (parent, slot) {
            (JsonValue::Object(map), Slot::Key(k)) => {
                map.insert(k, value);
            }
            (JsonValue::Array(items), Slot::Index(i)) if i <= items.len() => {
                items.insert(i, value);
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Equality
// ---------------------------------------------------------------------------

/// Structural JSON equality used by `test`.
///
/// Objects compare by key set and member values (order is irrelevant), arrays
/// element-wise, and numbers by numeric value across `Int`/`Float` (see the
/// module docs). Iterative, so arbitrarily deep values cannot overflow the stack.
pub fn json_equal(a: &JsonValue, b: &JsonValue) -> bool {
    let mut stack = vec![(a, b)];
    while let Some((x, y)) = stack.pop() {
        match (x, y) {
            (JsonValue::Null, JsonValue::Null) => {}
            (JsonValue::Bool(p), JsonValue::Bool(q)) if p == q => {}
            (JsonValue::Int(p), JsonValue::Int(q)) if p == q => {}
            (JsonValue::Float(p), JsonValue::Float(q)) if p == q => {}
            (JsonValue::Int(i), JsonValue::Float(f)) | (JsonValue::Float(f), JsonValue::Int(i))
                if int_equals_float(*i, *f) => {}
            (JsonValue::String(p), JsonValue::String(q)) if p == q => {}
            (JsonValue::Array(p), JsonValue::Array(q)) if p.len() == q.len() => {
                stack.extend(p.iter().zip(q.iter()));
            }
            (JsonValue::Object(p), JsonValue::Object(q)) if p.len() == q.len() => {
                for (key, pv) in p {
                    let Some(qv) = q.get(key) else {
                        return false;
                    };
                    stack.push((pv, qv));
                }
            }
            _ => return false,
        }
    }
    true
}

/// Exact `i64` / `f64` numeric equality without lossy casts.
fn int_equals_float(i: i64, f: f64) -> bool {
    // 2^63 is exactly representable; the valid i64 range as f64 is [-2^63, 2^63).
    const TWO_POW_63: f64 = 9_223_372_036_854_775_808.0;
    if !f.is_finite() || f.fract() != 0.0 || !(-TWO_POW_63..TWO_POW_63).contains(&f) {
        return false;
    }
    // In range and integral, so the cast is exact.
    #[allow(clippy::cast_possible_truncation)]
    let as_int = f as i64;
    as_int == i
}
