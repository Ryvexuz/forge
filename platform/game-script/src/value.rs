//! Plain data that scripts, the game and save files exchange.

use std::collections::BTreeMap;

use foundation::json::{JsonValue, parse_json, to_json_canonical};
use live_link::level_document::Value as LevelValue;

use crate::host::EntityId;

/// How deep tables may nest. Also what stops a table that contains itself.
pub(crate) const MAX_DEPTH: usize = 16;
/// Items of one value, all levels together. Scripts for tools have [`crate::ScriptLimits::tools`].
pub(crate) const MAX_ITEMS: usize = 65_536;

/// Data without functions or references. Scripts run in separate interpreters, so events, saved
/// values and kept state travel in this form.
#[derive(Clone, Debug, PartialEq)]
pub enum ScriptValue {
    Bool(bool),
    Number(f64),
    Text(String),
    Vec3([f32; 3]),
    Entity(EntityId),
    List(Vec<ScriptValue>),
    Map(BTreeMap<String, ScriptValue>),
}

impl ScriptValue {
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::Bool(_) => "boolean",
            Self::Number(_) => "number",
            Self::Text(_) => "string",
            Self::Vec3(_) => "vector",
            Self::Entity(_) => "Entity",
            Self::List(_) | Self::Map(_) => "table",
        }
    }

    /// One line of JSON for save files. Vectors, entities and numbers JSON cannot hold are
    /// written as `{"$vec3": [x, y, z]}`, `{"$entity": id}` and `{"$number": "inf"}`.
    pub fn to_json(&self) -> Result<String, String> {
        to_json_canonical(&self.json()).map_err(|e| e.to_string())
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        let mut items = 0;
        Self::from_json_value(&parse_json(text).map_err(|e| e.to_string())?, 0, &mut items)
    }

    fn json(&self) -> JsonValue {
        let tagged = |tag: &str, value| JsonValue::Object(BTreeMap::from([(tag.into(), value)]));
        match self {
            Self::Bool(v) => JsonValue::Bool(*v),
            Self::Number(v) if v.is_finite() && !(*v == 0.0 && v.is_sign_negative()) => {
                JsonValue::Float(*v)
            }
            Self::Number(v) => tagged("$number", JsonValue::String(v.to_string())),
            Self::Text(v) => JsonValue::String(v.clone()),
            Self::Vec3(v) => {
                let number = |x: &f32| Self::Number(f64::from(*x)).json();
                tagged("$vec3", JsonValue::Array(v.iter().map(number).collect()))
            }
            Self::Entity(v) => tagged("$entity", JsonValue::String(v.to_string())),
            Self::List(v) => JsonValue::Array(v.iter().map(Self::json).collect()),
            Self::Map(v) => {
                let entry = |(key, value): (&String, &Self)| {
                    // A script's own key that starts with `$` must not look like a tag.
                    let escape = if key.starts_with('$') { "$" } else { "" };
                    (format!("{escape}{key}"), value.json())
                };
                JsonValue::Object(v.iter().map(entry).collect())
            }
        }
    }

    fn from_json_value(json: &JsonValue, depth: usize, items: &mut usize) -> Result<Self, String> {
        *items += 1;
        if depth > MAX_DEPTH || *items > MAX_ITEMS {
            return Err("the saved value is too large".to_owned());
        }
        Ok(match json {
            JsonValue::Null => return Err("null is not a script value".to_owned()),
            JsonValue::Bool(v) => Self::Bool(*v),
            JsonValue::Int(v) => Self::Number(*v as f64),
            JsonValue::Float(v) => Self::Number(*v),
            JsonValue::String(v) => Self::Text(v.clone()),
            JsonValue::Array(v) => Self::List(
                v.iter()
                    .map(|item| Self::from_json_value(item, depth + 1, items))
                    .collect::<Result<_, _>>()?,
            ),
            JsonValue::Object(map) => {
                if let Some(value) = Self::from_tag(map, depth, items) {
                    return value;
                }
                let mut out = BTreeMap::new();
                for (key, item) in map {
                    let key = key.strip_prefix('$').unwrap_or(key).to_owned();
                    out.insert(key, Self::from_json_value(item, depth + 1, items)?);
                }
                Self::Map(out)
            }
        })
    }

    fn from_tag(
        map: &BTreeMap<String, JsonValue>,
        depth: usize,
        items: &mut usize,
    ) -> Option<Result<Self, String>> {
        let (tag, value) = map.iter().next().filter(|_| map.len() == 1)?;
        let text = value.as_str();
        let parsed = match tag.as_str() {
            "$entity" => text.and_then(|v| v.parse().ok()).map(Self::Entity),
            "$number" => text.and_then(|v| v.parse().ok()).map(Self::Number),
            "$vec3" => match value.as_array() {
                Some([x, y, z]) => {
                    let mut out = [0.0; 3];
                    for (slot, item) in out.iter_mut().zip([x, y, z]) {
                        match Self::from_json_value(item, depth + 1, items) {
                            Ok(Self::Number(v)) => *slot = v as f32,
                            _ => return Some(Err("a saved vector is damaged".to_owned())),
                        }
                    }
                    Some(Self::Vec3(out))
                }
                _ => None,
            },
            _ => return None,
        };
        Some(parsed.ok_or_else(|| format!("a saved `{tag}` is damaged")))
    }

    /// Feeds a form that differs for any two different values.
    pub fn add_to_hash(&self, out: &mut foundation::hash::Fnv1a64Hasher) {
        match self {
            Self::Bool(v) => out.update(&[0, u8::from(*v)]),
            Self::Number(v) => {
                out.update(&[1]);
                out.update(&v.to_bits().to_le_bytes());
            }
            Self::Text(v) => {
                out.update(&[2]);
                out.update(&(v.len() as u64).to_le_bytes());
                out.update(v.as_bytes());
            }
            Self::Vec3(v) => {
                out.update(&[3]);
                v.iter()
                    .for_each(|x| out.update(&x.to_bits().to_le_bytes()));
            }
            Self::Entity(v) => {
                out.update(&[4]);
                out.update(&v.to_le_bytes());
            }
            Self::List(v) => {
                out.update(&[5]);
                out.update(&(v.len() as u64).to_le_bytes());
                v.iter().for_each(|item| item.add_to_hash(out));
            }
            Self::Map(v) => {
                out.update(&[6]);
                out.update(&(v.len() as u64).to_le_bytes());
                for (key, item) in v {
                    Self::Text(key.clone()).add_to_hash(out);
                    item.add_to_hash(out);
                }
            }
        }
    }
}

impl From<&LevelValue> for ScriptValue {
    /// Assets become their name in the asset table.
    fn from(value: &LevelValue) -> Self {
        match value {
            LevelValue::Bool(v) => Self::Bool(*v),
            LevelValue::Number(v) => Self::Number(*v),
            LevelValue::Text(v) | LevelValue::Asset(v) => Self::Text(v.clone()),
            LevelValue::Vec3(v) => Self::Vec3(*v),
            LevelValue::Entity(v) => Self::Entity(*v),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_keeps_every_value() {
        let map = |entries: &[(&str, ScriptValue)]| {
            ScriptValue::Map(
                entries
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), v.clone()))
                    .collect(),
            )
        };
        for value in [
            ScriptValue::Bool(true),
            ScriptValue::Number(0.1),
            ScriptValue::Number(-0.0),
            ScriptValue::Number(1e300),
            ScriptValue::Number(f64::NEG_INFINITY),
            ScriptValue::Text("a \"b\"\n\0ä".into()),
            ScriptValue::Vec3([0.1, -0.0, f32::MAX]),
            ScriptValue::Entity((1 << 50) + 3),
            ScriptValue::List(vec![]),
            map(&[]),
            map(&[("$vec3", ScriptValue::Number(1.0))]),
            map(&[
                ("$$a", ScriptValue::Bool(false)),
                ("list", ScriptValue::List(vec![map(&[])])),
            ]),
        ] {
            let json = value.to_json().unwrap();
            let back = ScriptValue::from_json(&json).unwrap();
            // Compared as text, because -0.0 equals 0.0 as a number.
            assert_eq!(format!("{back:?}"), format!("{value:?}"), "{json}");
        }
        for text in [
            "null",
            "{",
            "{\"$entity\":1}",
            "{\"$vec3\":[1,2]}",
            "[null]",
        ] {
            assert!(ScriptValue::from_json(text).is_err(), "{text}");
        }
        let deep = "[".repeat(40) + &"]".repeat(40);
        assert!(ScriptValue::from_json(&deep).is_err());
    }
}
