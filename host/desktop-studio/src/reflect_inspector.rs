//! Studio property inspector over `core/reflect`: typed field edits, range clamping and undo.
//!
//! Widgets come from `reflect::inspector::widgets`; every edit goes through
//! `reflect::path::set_path`, so kind, readonly, finiteness and list-length rules stay the
//! reflect crate's. Numeric edits outside a field's `min`/`max` are clamped into range first
//! (the reflect crate itself refuses them). Each applied edit is one undo step.

use reflect::change::{Change, ChangeSink};
use reflect::desc::{FieldDesc, Kind, Reflect, TypeDesc};
use reflect::inspector::{self, Widget};
use reflect::limits::Limits;
use reflect::path::{AccessError, Path, PathError, Segment, get_path, parse_path, set_path};
use reflect::value::Value;

/// Limits for inspector paths and edited values.
pub const INSPECTOR_LIMITS: Limits = Limits {
    max_path_length: 256,
    max_text_file_bytes: 1 << 20,
    max_list_length: 4096,
    max_nesting_depth: 16,
};

#[derive(Clone, Debug, PartialEq)]
pub enum InspectorError {
    Path(PathError),
    Access(AccessError),
    /// A numeric nudge was aimed at a field that does not hold an `f64`, `i64` or `u64`.
    NotNumeric {
        path: String,
        kind: &'static str,
    },
}

impl std::fmt::Display for InspectorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Path(e) => write!(f, "bad inspector path: {e}"),
            Self::Access(e) => write!(f, "inspector edit refused: {e:?}"),
            Self::NotNumeric { path, kind } => write!(f, "{path} holds {kind}, not a number"),
        }
    }
}

impl std::error::Error for InspectorError {}

impl From<PathError> for InspectorError {
    fn from(e: PathError) -> Self {
        Self::Path(e)
    }
}

impl From<AccessError> for InspectorError {
    fn from(e: AccessError) -> Self {
        Self::Access(e)
    }
}

/// Result of one inspector edit.
#[derive(Clone, Debug, PartialEq)]
pub enum EditOutcome {
    /// The value changed. `clamped` is set when the request was pulled into the field's range.
    Applied {
        path: String,
        old: Value,
        new: Value,
        clamped: bool,
    },
    /// The (clamped) value equals the current one; nothing changed and no undo step was added.
    Unchanged { clamped: bool },
}

/// One inspector row: a widget and, when the path addresses a live value, that value.
#[derive(Clone, Debug, PartialEq)]
pub struct InspectorRow {
    pub widget: Widget,
    pub value: Option<Value>,
}

/// Collects the change `set_path` announces.
#[derive(Default)]
struct LastChange(Option<Change>);

impl ChangeSink for LastChange {
    fn changed(&mut self, change: &Change) {
        self.0 = Some(change.clone());
    }
}

/// Edits one reflected value with clamping and a linear undo/redo history.
pub struct ReflectInspector<T: Reflect> {
    target: T,
    limits: Limits,
    undo: Vec<Change>,
    redo: Vec<Change>,
}

impl<T: Reflect> ReflectInspector<T> {
    pub fn new(target: T) -> Self {
        Self::with_limits(target, INSPECTOR_LIMITS)
    }

    pub fn with_limits(target: T, limits: Limits) -> Self {
        Self {
            target,
            limits,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    pub fn target(&self) -> &T {
        &self.target
    }

    pub fn into_target(self) -> T {
        self.target
    }

    pub fn undo_depth(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_depth(&self) -> usize {
        self.redo.len()
    }

    /// Visible widgets in descriptor order.
    pub fn widgets(&self) -> Vec<Widget> {
        inspector::widgets(&self.target.dyn_desc())
    }

    /// The inspector's widget listing (`reflect::inspector::to_text`).
    pub fn to_text(&self) -> String {
        inspector::to_text(&self.target.dyn_desc())
    }

    /// Widgets with their current values. List item template rows (`name[0]...`) carry a value
    /// only when that element exists.
    pub fn rows(&self) -> Vec<InspectorRow> {
        self.widgets()
            .into_iter()
            .map(|widget| {
                let value = self.get(&widget.path).ok();
                InspectorRow { widget, value }
            })
            .collect()
    }

    pub fn get(&self, path: &str) -> Result<Value, InspectorError> {
        let path = parse_path(path, &self.limits)?;
        Ok(get_path(&self.target, &path)?)
    }

    /// Set the field at `path`, clamping numbers into the field's `min`/`max`.
    pub fn set(&mut self, path: &str, value: Value) -> Result<EditOutcome, InspectorError> {
        let parsed = parse_path(path, &self.limits)?;
        let desc = self.target.dyn_desc();
        let (value, clamped) = match target_field(&desc, &parsed) {
            Some(field) => clamp(field, value),
            None => (value, false),
        };
        let current = get_path(&self.target, &parsed)?;
        if current == value {
            return Ok(EditOutcome::Unchanged { clamped });
        }
        let change = self.apply(&parsed, value)?;
        let outcome = EditOutcome::Applied {
            path: change.path().to_owned(),
            old: change.old().clone(),
            new: change.new_value().clone(),
            clamped,
        };
        self.undo.push(change);
        self.redo.clear();
        Ok(outcome)
    }

    pub fn set_f64(&mut self, path: &str, value: f64) -> Result<EditOutcome, InspectorError> {
        self.set(path, Value::F64(value))
    }

    pub fn set_i64(&mut self, path: &str, value: i64) -> Result<EditOutcome, InspectorError> {
        self.set(path, Value::I64(value))
    }

    pub fn set_u64(&mut self, path: &str, value: u64) -> Result<EditOutcome, InspectorError> {
        self.set(path, Value::U64(value))
    }

    pub fn set_bool(&mut self, path: &str, value: bool) -> Result<EditOutcome, InspectorError> {
        self.set(path, Value::Bool(value))
    }

    pub fn set_text(&mut self, path: &str, value: &str) -> Result<EditOutcome, InspectorError> {
        self.set(path, Value::Text(value.to_owned()))
    }

    pub fn set_enum(&mut self, path: &str, variant: &str) -> Result<EditOutcome, InspectorError> {
        self.set(path, Value::Enum(variant.to_owned()))
    }

    /// Add `delta` to a numeric field (integers round to nearest, saturating), then clamp.
    pub fn nudge(&mut self, path: &str, delta: f64) -> Result<EditOutcome, InspectorError> {
        let next = match self.get(path)? {
            Value::F64(n) => Value::F64(n + delta),
            Value::I64(n) => Value::I64((n as f64 + delta).round() as i64),
            Value::U64(n) => Value::U64((n as f64 + delta).round() as u64),
            other => {
                return Err(InspectorError::NotNumeric {
                    path: path.to_owned(),
                    kind: other.kind_name(),
                });
            }
        };
        self.set(path, next)
    }

    /// Revert the most recent edit. Returns `false` when there is nothing to undo.
    pub fn undo(&mut self) -> Result<bool, InspectorError> {
        self.step(false)
    }

    /// Re-apply the most recently undone edit. Returns `false` when there is nothing to redo.
    pub fn redo(&mut self) -> Result<bool, InspectorError> {
        self.step(true)
    }

    fn step(&mut self, redo: bool) -> Result<bool, InspectorError> {
        let Some(change) = (if redo { &self.redo } else { &self.undo }).last().cloned() else {
            return Ok(false);
        };
        let path = parse_path(change.path(), &self.limits)?;
        let value = if redo {
            change.new_value()
        } else {
            change.old()
        };
        self.apply(&path, value.clone())?;
        let (from, to) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        to.push(from.pop().expect("history entry"));
        Ok(true)
    }

    fn apply(&mut self, path: &Path, value: Value) -> Result<Change, InspectorError> {
        let mut sink = LastChange::default();
        set_path(&mut self.target, path, value, &self.limits, &mut sink)?;
        Ok(sink.0.expect("set_path announces every applied change"))
    }
}

/// The descriptor of the field `path` ends on, or `None` when it ends on a list element.
fn target_field<'a>(desc: &'a TypeDesc, path: &Path) -> Option<&'a FieldDesc> {
    let mut fields = desc.fields();
    let mut kind: Option<&Kind> = None;
    let mut last = None;
    for segment in path.segments() {
        match segment {
            Segment::Field(name) => {
                if let Some(kind) = kind {
                    fields = struct_of(kind)?.fields();
                }
                let field = fields.iter().find(|f| &f.name == name)?;
                kind = Some(&field.kind);
                last = Some(field);
            }
            Segment::Index(_) => {
                last = None;
                kind = match kind? {
                    Kind::List(item) | Kind::Array(item, _) => Some(item.as_ref()),
                    _ => return None,
                };
            }
        }
    }
    last
}

fn struct_of(kind: &Kind) -> Option<&TypeDesc> {
    match kind {
        Kind::Struct(desc) => Some(desc),
        Kind::Option(inner) => struct_of(inner),
        _ => None,
    }
}

/// Pull a number into `[min, max]`. Integers use the nearest in-range integer. Non-finite
/// floats are left for `set_path` to refuse.
fn clamp(field: &FieldDesc, value: Value) -> (Value, bool) {
    let (lo, hi) = (field.min, field.max);
    match value {
        Value::F64(n) if n.is_finite() => {
            let c = hi.map_or(n, |hi| n.min(hi));
            let c = lo.map_or(c, |lo| c.max(lo));
            (Value::F64(c), c != n)
        }
        Value::I64(n) => {
            let mut c = n;
            if let Some(hi) = hi
                && (c as f64) > hi
            {
                c = hi.floor() as i64;
            }
            if let Some(lo) = lo
                && (c as f64) < lo
            {
                c = lo.ceil() as i64;
            }
            (Value::I64(c), c != n)
        }
        Value::U64(n) => {
            let mut c = n;
            if let Some(hi) = hi
                && (c as f64) > hi
            {
                c = hi.floor().max(0.0) as u64;
            }
            if let Some(lo) = lo
                && (c as f64) < lo
            {
                c = lo.ceil() as u64;
            }
            (Value::U64(c), c != n)
        }
        other => (other, false),
    }
}
