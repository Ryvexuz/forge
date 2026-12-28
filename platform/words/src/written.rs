//! How files of a game say a text: as words, or as the key of a text.

use std::collections::BTreeMap;

use foundation::json::JsonValue;
use foundation::json_form::{Form, Types};

use crate::live::{Value, is_live, live, taken_apart};
use crate::table::check_key;

type Object = BTreeMap<String, JsonValue>;

/// A text in a file: `"Start"`, or `{ "key": "menu.start" }` with `values` if the text has some.
/// In the game the second is a [live text](crate::live).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Words(pub String);

impl Form for Words {
    fn read(value: &JsonValue) -> Result<Self, String> {
        match value {
            JsonValue::String(words) => Ok(Self(words.clone())),
            JsonValue::Object(from) => read_key(from).map(Self),
            _ => Err(NEEDS.to_owned()),
        }
    }

    fn write(&self) -> JsonValue {
        let Some((key, values)) = taken_apart(&self.0) else {
            return self.0.write();
        };
        let mut out = Object::from([("key".to_owned(), key.write())]);
        let given = values
            .iter()
            .map(|(name, value)| Some((name.clone(), write_value(value)?)));
        match given.collect::<Option<Object>>() {
            // Something that only a program can have put together.
            None => return self.0.write(),
            Some(given) if !given.is_empty() => {
                out.insert("values".to_owned(), JsonValue::Object(given));
            }
            Some(_) => {}
        }
        JsonValue::Object(out)
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>(
            "What it says, or the key of a text in the files of the languages.",
            |_| "string | { key: string, values: { [string]: any }? }".to_owned(),
        )
    }
}

const NEEDS: &str = "needs a text or { \"key\": … }";

fn read_key(from: &Object) -> Result<String, String> {
    if from.keys().any(|name| name != "key" && name != "values") {
        return Err(NEEDS.to_owned());
    }
    let key = from.get("key").and_then(JsonValue::as_str).ok_or(NEEDS)?;
    check_key(key)?;
    let mut values = BTreeMap::new();
    if let Some(given) = from.get("values") {
        for (name, value) in given.as_object().ok_or(NEEDS)? {
            let value = match (value.as_str(), value.as_f64()) {
                (Some(text), _) => Value::from(text),
                (_, Some(number)) if number.is_finite() => number.into(),
                _ => {
                    return Err(format!(
                        "the value `{name}` of `{key}` needs a text or number"
                    ));
                }
            };
            values.insert(name.clone(), value);
        }
    }
    Ok(live(key, &values))
}

fn write_value(value: &Value) -> Option<JsonValue> {
    match value {
        Value::Text(value) if !is_live(value) => Some(value.write()),
        Value::Number(value) if value.fract() == 0.0 && value.abs() < 1e15 => {
            Some(JsonValue::Int(*value as i64))
        }
        Value::Number(value) => Some(JsonValue::Float(*value)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use foundation::json::parse_json;

    fn read(json: &str) -> Result<Words, String> {
        Words::read(&parse_json(json).unwrap())
    }

    #[test]
    fn a_file_has_words_or_a_key() {
        assert_eq!(read("\"Start\"").unwrap().0, "Start");
        let key = read(r#"{"key": "menu.start"}"#).unwrap();
        assert_eq!(key.0, live("menu.start", &BTreeMap::new()));
        let given = read(r#"{"key": "lives", "values": {"count": 3, "half": 0.5, "who": "Ada"}}"#);
        let given = given.unwrap();
        let (key, values) = taken_apart(&given.0).unwrap();
        assert_eq!(key, "lives");
        assert_eq!(values["count"], Value::from(3.0));
        assert_eq!(values["who"], Value::from("Ada"));
        for json in [
            "\"Start\"",
            r#"{"key": "menu.start"}"#,
            r#"{"key": "lives", "values": {"count": 3, "half": 0.5, "who": "Ada"}}"#,
        ] {
            let words = read(json).unwrap();
            assert_eq!(words.write(), parse_json(json).unwrap());
        }
    }

    #[test]
    fn what_is_neither_is_refused() {
        for json in [
            "3",
            "{}",
            r#"{"key": 3}"#,
            r#"{"key": "a", "colour": "red"}"#,
        ] {
            assert_eq!(read(json).unwrap_err(), NEEDS, "{json}");
        }
        assert!(
            read(r#"{"key": "two words"}"#)
                .unwrap_err()
                .contains("a key cannot be `two words`")
        );
        let wrong = read(r#"{"key": "a", "values": {"b": []}}"#).unwrap_err();
        assert!(wrong.contains("value `b` of `a`"), "{wrong}");
    }
}
