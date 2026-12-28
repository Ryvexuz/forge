//! Files of JSON whose fields are described once, for reading and writing alike, so that the two
//! cannot differ. What has its usual value is left out of the file.
//!
//! A type with fields is a [`Record`]: its `fields` names each with its usual value, and
//! [`json_record!`](crate::json_record) makes it a [`Form`]. Errors lead to the place, such as
//! `` `emitters.number 2: size`: needs a number ``.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

pub use crate::json::JsonValue;
use crate::json::to_json_compact;

/// A value of a field.
pub trait Form: Sized + PartialEq {
    fn read(value: &JsonValue) -> Result<Self, String>;
    fn write(&self) -> JsonValue;
    /// What can be written there, as a type of Luau. See [`describe`].
    fn describe(types: &mut Types) -> String;
}

/// Something with fields.
pub trait Record {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String>;
}

pub enum Fields<'a> {
    Reading {
        from: &'a BTreeMap<String, JsonValue>,
        known: BTreeSet<&'static str>,
    },
    Writing(BTreeMap<String, JsonValue>),
    /// Says what the fields are. The values stay as they are.
    Describing {
        types: &'a mut Types,
        /// A line for each field.
        lines: Vec<String>,
        /// The field that says which of several records this is, and its word here.
        tag: Option<(&'static str, &'static str)>,
    },
}

impl Fields<'_> {
    /// A field that is left out when it has the value it already has in a new record.
    pub fn field<T: Form>(
        &mut self,
        key: &'static str,
        value: &mut T,
        usual: &T,
    ) -> Result<(), String> {
        match self {
            Self::Reading { from, known } => {
                known.insert(key);
                if let Some(json) = from.get(key) {
                    *value = T::read(json).map_err(|e| below(key, &e))?;
                }
            }
            Self::Writing(into) => {
                if value != usual {
                    into.insert(key.into(), value.write());
                }
            }
            Self::Describing { types, lines, .. } => {
                let kind = T::describe(types);
                let kind = match kind.ends_with('?') {
                    true => kind,
                    false => format!("{}?", grouped(&kind)),
                };
                lines.push(format!(
                    "{}: {kind},{}",
                    quoted(key),
                    usually(&usual.write())
                ));
            }
        }
        Ok(())
    }

    pub fn needed<T: Form>(&mut self, key: &'static str, value: &mut T) -> Result<(), String> {
        match self {
            Self::Reading { from, known } => {
                known.insert(key);
                let json = (from.get(key)).ok_or_else(|| format!("`{key}` is missing"))?;
                *value = T::read(json).map_err(|e| below(key, &e))?;
            }
            Self::Writing(into) => {
                into.insert(key.into(), value.write());
            }
            Self::Describing { types, lines, tag } => {
                let kind = match (tag, value.write()) {
                    (Some((own, word)), _) if *own == key => format!("{word:?}"),
                    (_, JsonValue::String(format)) if key == "format" => format!("{format:?}"),
                    _ => T::describe(types),
                };
                lines.push(format!("{}: {kind},", quoted(key)));
            }
        }
        Ok(())
    }
}

/// What is left out has this value, if that is short enough to say.
fn usually(value: &JsonValue) -> String {
    let empty = match value {
        JsonValue::Null => true,
        JsonValue::String(text) => text.is_empty(),
        JsonValue::Array(items) => items.is_empty(),
        JsonValue::Object(map) => map.is_empty(),
        _ => false,
    };
    match to_json_compact(value) {
        Ok(text) if !empty && text.len() <= 40 => format!(" -- Usually {text}."),
        _ => String::new(),
    }
}

/// A name as Luau takes it in a table.
fn quoted(key: &str) -> String {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    match key.chars().all(word) && !matches!(key, "do" | "in" | "end" | "for" | "not" | "repeat") {
        true => key.to_owned(),
        false => format!("[{key:?}]"),
    }
}

/// Puts a choice between brackets, so that something can follow.
pub fn grouped(kind: &str) -> String {
    match kind.contains([' ']) && !kind.starts_with(['(', '{']) {
        true => format!("({kind})"),
        false => kind.to_owned(),
    }
}

/// The types with names that a description needs, in the order in which they came up.
#[derive(Default)]
pub struct Types {
    named: Vec<(String, String)>,
}

impl Types {
    fn name_of<T>() -> String {
        let name = std::any::type_name::<T>();
        // What comes after the last `::` in front of any `<`.
        let name = name.split('<').next().unwrap_or(name);
        name.rsplit("::").next().unwrap_or(name).to_owned()
    }

    /// Gives a value a name of its own, that of its type in the code. `about` says what it means.
    pub fn alias<T>(&mut self, about: &str, kind: impl FnOnce(&mut Self) -> String) -> String {
        let name = Self::name_of::<T>();
        if !self.named.iter().any(|(known, _)| *known == name) {
            let at = self.named.len();
            // It may be needed again inside of itself.
            self.named.push((name.clone(), String::new()));
            let kind = kind(self);
            let about = match about {
                "" => String::new(),
                about => format!("-- {about}\n"),
            };
            self.named[at].1 = format!("{about}export type {name} = {kind}\n");
        }
        name
    }

    fn lines<T: Record>(
        &mut self,
        mut new: T,
        tag: Option<(&'static str, &'static str)>,
    ) -> Vec<String> {
        let mut fields = Fields::Describing {
            types: self,
            lines: Vec::new(),
            tag,
        };
        let told = new.fields(&mut fields);
        debug_assert!(told.is_ok(), "describing does not fail");
        match fields {
            Fields::Describing { lines, .. } => lines,
            _ => Vec::new(),
        }
    }

    pub fn record<T: Record>(&mut self, new: T) -> String {
        self.alias::<T>("", |types| types.fields(new))
    }

    /// A record without a name.
    pub fn fields<T: Record>(&mut self, new: T) -> String {
        table(&self.lines(new, None))
    }

    /// Records that a field `tag` tells apart, by its words. What all of them have is said once.
    pub fn kinds<T: Record>(
        &mut self,
        tag: &'static str,
        kinds: impl IntoIterator<Item = (&'static str, T)>,
    ) -> String {
        self.alias::<T>("", |types| {
            let kinds: Vec<_> = kinds.into_iter().collect();
            let mut all: Vec<Vec<String>> = Vec::new();
            for (word, new) in kinds {
                all.push(types.lines(new, Some((tag, word))));
            }
            let first = all.first().cloned().unwrap_or_default();
            let (shared, _): (Vec<_>, Vec<_>) = first
                .into_iter()
                .partition(|line| all.iter().all(|lines| lines.contains(line)));
            let own = all.iter().map(|lines| {
                let own = lines.iter().filter(|line| !shared.contains(line));
                table(&own.cloned().collect::<Vec<_>>())
            });
            let own = own.collect::<Vec<_>>().join(" | ");
            match shared.is_empty() {
                true => own,
                false => format!("{} & ({own})", table(&shared)),
            }
        })
    }

    /// All of them, one after the other.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for (_, own) in &self.named {
            let _ = writeln!(text, "{own}");
        }
        text
    }
}

fn table(lines: &[String]) -> String {
    let mut text = "{\n".to_owned();
    for line in lines {
        let _ = writeln!(text, "\t{line}");
    }
    text + "}"
}

/// Everything that a file of this kind can say, as types of Luau: the file first, and after it what
/// is in it.
pub fn describe<T: Record>(new: T) -> String {
    let mut types = Types::default();
    types.record(new);
    types.text()
}

/// `a: b: what is wrong` reads worse than `a.b: what is wrong`.
fn below(key: &str, error: &str) -> String {
    match error.starts_with('`') {
        true => format!("`{key}.{}", &error[1..]),
        false => format!("`{key}`: {error}"),
    }
}

pub fn read_record<T: Record>(value: &JsonValue, mut new: T) -> Result<T, String> {
    let nothing = BTreeMap::new();
    let from = match value {
        // A script cannot say which of the two its empty table is.
        JsonValue::Array(items) if items.is_empty() => &nothing,
        value => value.as_object().ok_or("needs { }")?,
    };
    let mut fields = Fields::Reading {
        from,
        known: BTreeSet::new(),
    };
    new.fields(&mut fields)?;
    if let Fields::Reading { known, .. } = fields
        && let Some(key) = from.keys().find(|key| !known.contains(key.as_str()))
    {
        return Err(format!("there is no field called `{key}`"));
    }
    Ok(new)
}

pub fn write_record<T: Record + Clone>(record: &T) -> JsonValue {
    let mut fields = Fields::Writing(BTreeMap::new());
    let written = record.clone().fields(&mut fields);
    debug_assert!(written.is_ok(), "writing does not fail");
    match fields {
        Fields::Writing(map) => JsonValue::Object(map),
        Fields::Reading { .. } | Fields::Describing { .. } => JsonValue::Null,
    }
}

impl Form for f32 {
    fn read(value: &JsonValue) -> Result<Self, String> {
        let number = value.as_f64().ok_or("needs a number")? as f32;
        if number.is_finite() {
            return Ok(number);
        }
        Err("the number is too large".into())
    }
    fn write(&self) -> JsonValue {
        if self.fract() == 0.0 && self.abs() < 1.0e6 {
            return JsonValue::Int(*self as i64);
        }
        // The shortest text for the number, not all the digits of its nearest f64.
        JsonValue::Float(self.to_string().parse().unwrap_or(f64::from(*self)))
    }
    fn describe(_: &mut Types) -> String {
        "number".to_owned()
    }
}

impl Form for bool {
    fn read(value: &JsonValue) -> Result<Self, String> {
        value.as_bool().ok_or_else(|| "needs true or false".into())
    }
    fn write(&self) -> JsonValue {
        JsonValue::Bool(*self)
    }
    fn describe(_: &mut Types) -> String {
        "boolean".to_owned()
    }
}

impl Form for u32 {
    fn read(value: &JsonValue) -> Result<Self, String> {
        value.as_u32().ok_or_else(|| "needs a whole number".into())
    }
    fn write(&self) -> JsonValue {
        JsonValue::Int(i64::from(*self))
    }
    fn describe(_: &mut Types) -> String {
        "number".to_owned()
    }
}

impl Form for i32 {
    fn read(value: &JsonValue) -> Result<Self, String> {
        (value.as_i64().and_then(|v| v.try_into().ok()))
            .ok_or_else(|| "needs a whole number".into())
    }
    fn write(&self) -> JsonValue {
        JsonValue::Int(i64::from(*self))
    }
    fn describe(_: &mut Types) -> String {
        "number".to_owned()
    }
}

impl Form for u8 {
    fn read(value: &JsonValue) -> Result<Self, String> {
        (value.as_u32().and_then(|v| v.try_into().ok()))
            .ok_or_else(|| "needs a whole number up to 255".into())
    }
    fn write(&self) -> JsonValue {
        JsonValue::Int(i64::from(*self))
    }
    fn describe(_: &mut Types) -> String {
        "number".to_owned()
    }
}

impl Form for String {
    fn read(value: &JsonValue) -> Result<Self, String> {
        (value.as_str().map(str::to_owned)).ok_or_else(|| "needs text".into())
    }
    fn write(&self) -> JsonValue {
        JsonValue::String(self.clone())
    }
    fn describe(_: &mut Types) -> String {
        "string".to_owned()
    }
}

impl<T: Form> Form for Option<T> {
    fn read(value: &JsonValue) -> Result<Self, String> {
        match value {
            JsonValue::Null => Ok(None),
            value => T::read(value).map(Some),
        }
    }
    fn write(&self) -> JsonValue {
        self.as_ref().map_or(JsonValue::Null, T::write)
    }
    fn describe(types: &mut Types) -> String {
        format!("{}?", grouped(&T::describe(types)))
    }
}

pub fn list(value: &JsonValue) -> Result<&[JsonValue], String> {
    value.as_array().ok_or_else(|| "needs [ ]".into())
}

impl<T: Form> Form for Vec<T> {
    fn read(value: &JsonValue) -> Result<Self, String> {
        let items = list(value)?.iter().enumerate();
        items
            .map(|(at, item)| T::read(item).map_err(|e| format!("number {}: {e}", at + 1)))
            .collect()
    }
    fn write(&self) -> JsonValue {
        JsonValue::Array(self.iter().map(T::write).collect())
    }
    fn describe(types: &mut Types) -> String {
        format!("{{ {} }}", T::describe(types))
    }
}

impl<T: Form, const N: usize> Form for [T; N] {
    fn read(value: &JsonValue) -> Result<Self, String> {
        let items = Vec::<T>::read(value)?;
        let count = items.len();
        (items.try_into()).map_err(|_| format!("needs {N} values, but has {count}"))
    }
    fn write(&self) -> JsonValue {
        JsonValue::Array(self.iter().map(T::write).collect())
    }
    fn describe(types: &mut Types) -> String {
        format!("{{ {} }}", T::describe(types))
    }
}

/// A record whose first field says which of several it is.
pub fn kind(value: &JsonValue) -> Result<&str, String> {
    let kind = value.as_object().ok_or("needs { }")?.get("kind");
    (kind.ok_or("`kind` is missing")?.as_str()).ok_or_else(|| "`kind`: needs text".into())
}

/// Makes a [`Record`] a [`Form`]. The second value is the record without any fields given.
#[macro_export]
macro_rules! json_record {
    ($type:ty, $new:expr) => {
        impl $crate::json_form::Form for $type {
            fn read(value: &$crate::json_form::JsonValue) -> Result<Self, String> {
                $crate::json_form::read_record(value, $new)
            }
            fn write(&self) -> $crate::json_form::JsonValue {
                $crate::json_form::write_record(self)
            }
            fn describe(types: &mut $crate::json_form::Types) -> String {
                types.record::<$type>($new)
            }
        }
    };
}

/// Words that stand for the values of a type.
#[macro_export]
macro_rules! json_words {
    ($type:ty, $($word:literal => $value:path),+) => {
        impl $crate::json_form::Form for $type {
            fn read(value: &$crate::json_form::JsonValue) -> Result<Self, String> {
                match value.as_str() {
                    $(Some($word) => Ok($value),)+
                    _ => Err(concat!("needs one of", $(" ", $word),+).into()),
                }
            }
            fn write(&self) -> $crate::json_form::JsonValue {
                $crate::json_form::JsonValue::String(match self { $($value => $word,)+ }.into())
            }
            fn describe(_: &mut $crate::json_form::Types) -> String {
                let words: &[&str] = &[$(concat!("\"", $word, "\"")),+];
                words.join(" | ")
            }
        }
    };
}

/// Variants of a type with their fields, told apart by a field `kind`.
#[macro_export]
macro_rules! json_kinds {
    ($type:ident, $($word:literal => $variant:ident {
        $($key:ident: $usual:expr),*
    }),+) => {
        impl $crate::json_form::Record for $type {
            fn fields(&mut self, f: &mut $crate::json_form::Fields) -> Result<(), String> {
                match self {
                    $($type::$variant { $($key),* } => {
                        f.needed("kind", &mut String::from($word))?;
                        $(f.field(stringify!($key), $key, &$usual)?;)*
                    })+
                }
                Ok(())
            }
        }
        impl $crate::json_form::Form for $type {
            fn read(value: &$crate::json_form::JsonValue) -> Result<Self, String> {
                match $crate::json_form::kind(value)? {
                    $($word => $crate::json_form::read_record(value, $type::$variant { $($key: $usual),* }),)+
                    _ => Err(concat!("`kind`: needs one of", $(" ", $word),+).into()),
                }
            }
            fn write(&self) -> $crate::json_form::JsonValue {
                $crate::json_form::write_record(self)
            }
            fn describe(types: &mut $crate::json_form::Types) -> String {
                types.kinds::<$type>("kind", [
                    $(($word, $type::$variant { $($key: $usual),* })),+
                ])
            }
        }
    };
}
