//! Files of JSON whose fields are described once, for reading and writing alike, so that the two
//! cannot differ. What has its usual value is left out of the file.
//!
//! A type with fields is a [`Record`]: its `fields` names each with its usual value, and
//! [`json_record!`](crate::json_record) makes it a [`Form`]. Errors lead to the place, such as
//! `` `emitters.number 2: size`: needs a number ``.

use std::collections::{BTreeMap, BTreeSet};

pub use crate::json::JsonValue;

/// A value of a field.
pub trait Form: Sized + PartialEq {
    fn read(value: &JsonValue) -> Result<Self, String>;
    fn write(&self) -> JsonValue;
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
        }
        Ok(())
    }
}

/// `a: b: what is wrong` reads worse than `a.b: what is wrong`.
fn below(key: &str, error: &str) -> String {
    match error.starts_with('`') {
        true => format!("`{key}.{}", &error[1..]),
        false => format!("`{key}`: {error}"),
    }
}

pub fn read_record<T: Record>(value: &JsonValue, mut new: T) -> Result<T, String> {
    let from = value.as_object().ok_or("needs { }")?;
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
        Fields::Reading { .. } => JsonValue::Null,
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
}

impl Form for bool {
    fn read(value: &JsonValue) -> Result<Self, String> {
        value.as_bool().ok_or_else(|| "needs true or false".into())
    }
    fn write(&self) -> JsonValue {
        JsonValue::Bool(*self)
    }
}

impl Form for u32 {
    fn read(value: &JsonValue) -> Result<Self, String> {
        value.as_u32().ok_or_else(|| "needs a whole number".into())
    }
    fn write(&self) -> JsonValue {
        JsonValue::Int(i64::from(*self))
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
}

impl Form for u8 {
    fn read(value: &JsonValue) -> Result<Self, String> {
        (value.as_u32().and_then(|v| v.try_into().ok()))
            .ok_or_else(|| "needs a whole number up to 255".into())
    }
    fn write(&self) -> JsonValue {
        JsonValue::Int(i64::from(*self))
    }
}

impl Form for String {
    fn read(value: &JsonValue) -> Result<Self, String> {
        (value.as_str().map(str::to_owned)).ok_or_else(|| "needs text".into())
    }
    fn write(&self) -> JsonValue {
        JsonValue::String(self.clone())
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
        }
    };
}
