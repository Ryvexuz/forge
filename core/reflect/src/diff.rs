//! Structural diff and fail-closed patch application for reflected values.

use crate::value::Value;

/// One structural edit produced by [`diff`] or consumed by [`apply`].
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    /// Replaces the value at `path`, after verifying it matches `old`.
    Replace {
        /// Field/element path from the root value.
        path: Vec<usize>,
        /// Expected existing value (compared bit-exactly for `F64`).
        old: Value,
        /// Replacement value.
        new: Value,
    },
    /// Inserts `value` into the list at `path` at position `index`.
    ListInsert {
        /// Path to the target list.
        path: Vec<usize>,
        /// Insertion index in `0..=len`.
        index: usize,
        /// Element to insert.
        value: Value,
    },
    /// Removes the element at `index` from the list at `path`, after verifying it matches `old`.
    ListRemove {
        /// Path to the target list.
        path: Vec<usize>,
        /// Removal index in `0..len`.
        index: usize,
        /// Expected existing element (compared bit-exactly for `F64`).
        old: Value,
    },
}

/// Failures returned by [`diff`] and [`apply`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiffError {
    /// Nesting exceeded the caller-supplied maximum depth.
    DepthExceeded(usize),
    /// A path does not address a valid container or field.
    BadPath(Vec<usize>),
    /// The existing value did not match the edit's expected `old` value.
    OldMismatch(Vec<usize>),
    /// A list index was outside the valid range for the operation.
    IndexOutOfRange {
        /// Current length of the list.
        len: usize,
        /// Requested list index.
        index: usize,
    },
}

impl std::fmt::Display for DiffError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DepthExceeded(limit) => {
                write!(f, "value nesting exceeds max depth {limit}")
            }
            Self::BadPath(path) => write!(f, "invalid path: {path:?}"),
            Self::OldMismatch(path) => {
                write!(f, "existing value mismatch at path: {path:?}")
            }
            Self::IndexOutOfRange { len, index } => {
                write!(f, "list index {index} out of range for length {len}")
            }
        }
    }
}

impl std::error::Error for DiffError {}

/// Computes a structural diff between `old` and `new`, enforcing `max_depth`.
///
/// Structs with matching field counts are traversed position by position.
/// Lists are trimmed by common prefix and suffix before emitting removals and
/// insertions. Floating-point values are compared by `f64::to_bits`, so NaN
/// matches the same NaN bit pattern and `-0.0` differs from `+0.0`.
pub fn diff(old: &Value, new: &Value, max_depth: usize) -> Result<Vec<Edit>, DiffError> {
    enum Frame<'a> {
        Visit(&'a Value, &'a Value, usize),
        Enter(usize, &'a Value, &'a Value, usize),
        PopPath,
    }
    let mut edits = Vec::new();
    let mut path = Vec::new();
    let mut stack = vec![Frame::Visit(old, new, 0)];

    while let Some(frame) = stack.pop() {
        let (old_val, new_val, depth) = match frame {
            Frame::PopPath => {
                path.pop();
                continue;
            }
            Frame::Enter(idx, o, n, d) => {
                path.push(idx);
                stack.push(Frame::PopPath);
                (o, n, d)
            }
            Frame::Visit(o, n, d) => (o, n, d),
        };
        if depth > max_depth {
            return Err(DiffError::DepthExceeded(max_depth));
        }

        match (old_val, new_val) {
            (Value::Bool(a), Value::Bool(b)) => {
                if a != b {
                    edits.push(Edit::Replace {
                        path: path.clone(),
                        old: old_val.clone(),
                        new: new_val.clone(),
                    });
                }
            }
            (Value::I64(a), Value::I64(b)) => {
                if a != b {
                    edits.push(Edit::Replace {
                        path: path.clone(),
                        old: old_val.clone(),
                        new: new_val.clone(),
                    });
                }
            }
            (Value::U64(a), Value::U64(b)) => {
                if a != b {
                    edits.push(Edit::Replace {
                        path: path.clone(),
                        old: old_val.clone(),
                        new: new_val.clone(),
                    });
                }
            }
            (Value::F64(a), Value::F64(b)) => {
                if a.to_bits() != b.to_bits() {
                    edits.push(Edit::Replace {
                        path: path.clone(),
                        old: old_val.clone(),
                        new: new_val.clone(),
                    });
                }
            }
            (Value::Text(a), Value::Text(b)) => {
                if a != b {
                    edits.push(Edit::Replace {
                        path: path.clone(),
                        old: old_val.clone(),
                        new: new_val.clone(),
                    });
                }
            }
            (Value::Enum(a), Value::Enum(b)) => {
                if a != b {
                    edits.push(Edit::Replace {
                        path: path.clone(),
                        old: old_val.clone(),
                        new: new_val.clone(),
                    });
                }
            }
            (Value::Struct(a), Value::Struct(b)) => {
                if a.len() != b.len() {
                    edits.push(Edit::Replace {
                        path: path.clone(),
                        old: old_val.clone(),
                        new: new_val.clone(),
                    });
                } else {
                    let next_depth = depth
                        .checked_add(1)
                        .ok_or(DiffError::DepthExceeded(max_depth))?;
                    for i in (0..a.len()).rev() {
                        stack.push(Frame::Enter(i, &a[i], &b[i], next_depth));
                    }
                }
            }
            (Value::List(a), Value::List(b)) => {
                if (!a.is_empty() || !b.is_empty()) && depth >= max_depth {
                    return Err(DiffError::DepthExceeded(max_depth));
                }
                let child_depth = depth.checked_add(1);
                let min_len = a.len().min(b.len());
                let mut prefix = 0;
                while prefix < min_len {
                    let next_depth = child_depth.ok_or(DiffError::DepthExceeded(max_depth))?;
                    if !values_equal_bounded(&a[prefix], &b[prefix], next_depth, max_depth)? {
                        break;
                    }
                    prefix += 1;
                }

                let max_suffix = min_len - prefix;
                let mut suffix = 0;
                while suffix < max_suffix {
                    let next_depth = child_depth.ok_or(DiffError::DepthExceeded(max_depth))?;
                    if !values_equal_bounded(
                        &a[a.len() - 1 - suffix],
                        &b[b.len() - 1 - suffix],
                        next_depth,
                        max_depth,
                    )? {
                        break;
                    }
                    suffix += 1;
                }

                let old_end = a.len() - suffix;
                let new_end = b.len() - suffix;

                for i in (prefix..old_end).rev() {
                    edits.push(Edit::ListRemove {
                        path: path.clone(),
                        index: i,
                        old: a[i].clone(),
                    });
                }
                for (offset, item) in b[prefix..new_end].iter().enumerate() {
                    edits.push(Edit::ListInsert {
                        path: path.clone(),
                        index: prefix + offset,
                        value: item.clone(),
                    });
                }
            }
            (Value::Option(a), Value::Option(b)) => match (a, b) {
                (None, None) => {}
                (Some(lv), Some(rv)) => {
                    let next_depth = depth
                        .checked_add(1)
                        .ok_or(DiffError::DepthExceeded(max_depth))?;
                    if !values_equal_bounded(lv, rv, next_depth, max_depth)? {
                        edits.push(Edit::Replace {
                            path: path.clone(),
                            old: old_val.clone(),
                            new: new_val.clone(),
                        });
                    }
                }
                _ => {
                    edits.push(Edit::Replace {
                        path: path.clone(),
                        old: old_val.clone(),
                        new: new_val.clone(),
                    });
                }
            },
            _ => {
                edits.push(Edit::Replace {
                    path: path.clone(),
                    old: old_val.clone(),
                    new: new_val.clone(),
                });
            }
        }
    }

    Ok(edits)
}

/// Applies `edits` sequentially to a clone of `base`, verifying every `old`
/// value before mutating and failing closed on any mismatch or bad path.
pub fn apply(base: &Value, edits: &[Edit]) -> Result<Value, DiffError> {
    let mut current = base.clone();

    for edit in edits {
        match edit {
            Edit::Replace { path, old, new } => {
                let target = resolve_mut(&mut current, path)?;
                if !values_equal_bits(target, old) {
                    return Err(DiffError::OldMismatch(path.clone()));
                }
                *target = new.clone();
            }
            Edit::ListInsert { path, index, value } => {
                let target = resolve_mut(&mut current, path)?;
                match target {
                    Value::List(items) => {
                        if *index > items.len() {
                            return Err(DiffError::IndexOutOfRange {
                                len: items.len(),
                                index: *index,
                            });
                        }
                        items.insert(*index, value.clone());
                    }
                    _ => return Err(DiffError::BadPath(path.clone())),
                }
            }
            Edit::ListRemove { path, index, old } => {
                let target = resolve_mut(&mut current, path)?;
                match target {
                    Value::List(items) => {
                        if *index >= items.len() {
                            return Err(DiffError::IndexOutOfRange {
                                len: items.len(),
                                index: *index,
                            });
                        }
                        if !values_equal_bits(&items[*index], old) {
                            return Err(DiffError::OldMismatch(path.clone()));
                        }
                        items.remove(*index);
                    }
                    _ => return Err(DiffError::BadPath(path.clone())),
                }
            }
        }
    }

    Ok(current)
}

fn resolve_mut<'a>(root: &'a mut Value, path: &[usize]) -> Result<&'a mut Value, DiffError> {
    let mut current = root;
    for &index in path {
        current = match current {
            Value::Struct(fields) => fields
                .get_mut(index)
                .ok_or_else(|| DiffError::BadPath(path.to_vec()))?,
            Value::List(items) => items
                .get_mut(index)
                .ok_or_else(|| DiffError::BadPath(path.to_vec()))?,
            _ => return Err(DiffError::BadPath(path.to_vec())),
        };
    }
    Ok(current)
}

fn values_equal_bounded(
    a: &Value,
    b: &Value,
    start_depth: usize,
    max_depth: usize,
) -> Result<bool, DiffError> {
    let mut stack = vec![(a, b, start_depth)];

    while let Some((left, right, depth)) = stack.pop() {
        if depth > max_depth {
            return Err(DiffError::DepthExceeded(max_depth));
        }

        match (left, right) {
            (Value::Bool(x), Value::Bool(y)) => {
                if x != y {
                    return Ok(false);
                }
            }
            (Value::I64(x), Value::I64(y)) => {
                if x != y {
                    return Ok(false);
                }
            }
            (Value::U64(x), Value::U64(y)) => {
                if x != y {
                    return Ok(false);
                }
            }
            (Value::F64(x), Value::F64(y)) => {
                if x.to_bits() != y.to_bits() {
                    return Ok(false);
                }
            }
            (Value::Text(x), Value::Text(y)) => {
                if x != y {
                    return Ok(false);
                }
            }
            (Value::Enum(x), Value::Enum(y)) => {
                if x != y {
                    return Ok(false);
                }
            }
            (Value::Option(x), Value::Option(y)) => match (x, y) {
                (None, None) => {}
                (Some(lv), Some(rv)) => {
                    let next_depth = depth
                        .checked_add(1)
                        .ok_or(DiffError::DepthExceeded(max_depth))?;
                    stack.push((lv, rv, next_depth));
                }
                _ => return Ok(false),
            },
            (Value::List(x), Value::List(y)) => {
                if x.len() != y.len() {
                    return Ok(false);
                }
                for (lv, rv) in x.iter().zip(y.iter()).rev() {
                    let next_depth = depth
                        .checked_add(1)
                        .ok_or(DiffError::DepthExceeded(max_depth))?;
                    stack.push((lv, rv, next_depth));
                }
            }
            (Value::Struct(x), Value::Struct(y)) => {
                if x.len() != y.len() {
                    return Ok(false);
                }
                for (lv, rv) in x.iter().zip(y.iter()).rev() {
                    let next_depth = depth
                        .checked_add(1)
                        .ok_or(DiffError::DepthExceeded(max_depth))?;
                    stack.push((lv, rv, next_depth));
                }
            }
            _ => return Ok(false),
        }
    }

    Ok(true)
}

fn values_equal_bits(a: &Value, b: &Value) -> bool {
    let mut stack = vec![(a, b)];

    while let Some((left, right)) = stack.pop() {
        match (left, right) {
            (Value::Bool(x), Value::Bool(y)) => {
                if x != y {
                    return false;
                }
            }
            (Value::I64(x), Value::I64(y)) => {
                if x != y {
                    return false;
                }
            }
            (Value::U64(x), Value::U64(y)) => {
                if x != y {
                    return false;
                }
            }
            (Value::F64(x), Value::F64(y)) => {
                if x.to_bits() != y.to_bits() {
                    return false;
                }
            }
            (Value::Text(x), Value::Text(y)) => {
                if x != y {
                    return false;
                }
            }
            (Value::Enum(x), Value::Enum(y)) => {
                if x != y {
                    return false;
                }
            }
            (Value::Option(x), Value::Option(y)) => match (x, y) {
                (None, None) => {}
                (Some(lv), Some(rv)) => stack.push((lv, rv)),
                _ => return false,
            },
            (Value::List(x), Value::List(y)) => {
                if x.len() != y.len() {
                    return false;
                }
                for (lv, rv) in x.iter().zip(y.iter()).rev() {
                    stack.push((lv, rv));
                }
            }
            (Value::Struct(x), Value::Struct(y)) => {
                if x.len() != y.len() {
                    return false;
                }
                for (lv, rv) in x.iter().zip(y.iter()).rev() {
                    stack.push((lv, rv));
                }
            }
            _ => return false,
        }
    }

    true
}
