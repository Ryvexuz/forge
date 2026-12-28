//! Screens as JSON. The names are those that scripts use.

use std::collections::BTreeMap;

use foundation::json::{JsonOptions, JsonValue, parse_json_with_options, to_json_pretty};
use foundation::json_form::Form as _;
use words::Words;

use crate::def::{LookDef, MAX_DEPTH, PartDef, PieceDef, ScreenDef};
use crate::make::{Part, Values, is_state};
use crate::value::Value;

/// Value of `format` in a saved screen.
pub const SCREEN_FORMAT: &str = "game-screen";
/// Version that [`ScreenDef::to_json`] writes and [`ScreenDef::from_json`] reads.
pub const SCREEN_VERSION: u32 = 1;
pub const MAX_FILE_BYTES: usize = 1 << 20;
/// What parts and looks there are, for scripts and for people.
pub const DESCRIPTION: &str = include_str!("../docs/SCREENS.md");

type Object = BTreeMap<String, JsonValue>;

fn text(text: &str) -> JsonValue {
    JsonValue::String(text.to_owned())
}

fn read_text(name: &str, value: &JsonValue) -> Result<String, String> {
    let text = value.as_str().map(str::to_owned);
    text.ok_or_else(|| format!("`{name}` needs a text"))
}

/// Words, or the key of a text that is in the files of the languages.
fn read_words(name: &str, value: &JsonValue) -> Result<String, String> {
    let words = Words::read(value).map_err(|e| format!("`{name}` {e}"))?;
    Ok(words.0)
}

fn write_words(words: &str) -> JsonValue {
    Words(words.to_owned()).write()
}

fn read_value(name: &str, value: &JsonValue) -> Result<Value, String> {
    Ok(match value {
        // A text that is in the files of the languages.
        JsonValue::Object(_) => Value::Text(read_words(name, value)?),
        JsonValue::Bool(v) => Value::Flag(*v),
        JsonValue::String(v) => Value::Text(v.clone()),
        JsonValue::Array(list) => {
            let list = list.iter().map(|value| read_value(name, value));
            Value::List(list.collect::<Result<_, _>>()?)
        }
        _ => match value.as_f64().map(|v| v as f32) {
            Some(v) if v.is_finite() => Value::Number(v),
            _ => return Err(format!("`{name}` cannot be this")),
        },
    })
}

fn write_value(value: &Value) -> JsonValue {
    match value {
        Value::Flag(v) => JsonValue::Bool(*v),
        Value::Text(v) => write_words(v),
        Value::List(list) => JsonValue::Array(list.iter().map(write_value).collect()),
        Value::Number(v) if v.fract() == 0.0 && v.abs() < 1.0e6 => JsonValue::Int(*v as i64),
        // The shortest text for the number, not all the digits of its nearest f64.
        Value::Number(v) => JsonValue::Float(v.to_string().parse().unwrap_or(f64::from(*v))),
    }
}

fn read_values<'a>(
    from: impl IntoIterator<Item = (&'a String, &'a JsonValue)>,
) -> Result<Values, String> {
    let read = |(name, value): (&'a String, _)| Ok((name.clone(), read_value(name, value)?));
    from.into_iter().map(read).collect()
}

fn write_values(values: &Values) -> Object {
    let write = |(name, value): (&String, &Value)| (name.clone(), write_value(value));
    values.iter().map(write).collect()
}

/// Splits looks in states from the values.
fn read_look<'a>(
    from: impl IntoIterator<Item = (&'a String, &'a JsonValue)>,
) -> Result<LookDef, String> {
    let mut look = LookDef::default();
    for (name, value) in from {
        if is_state(name) {
            let values = value.as_object();
            let values = values.ok_or_else(|| format!("`{name}` needs {{ }}"))?;
            look.states.insert(name.clone(), read_values(values)?);
        } else {
            let value = read_value(name, value)?;
            look.values.insert(name.clone(), value);
        }
    }
    Ok(look)
}

fn write_look(values: &Values, states: &BTreeMap<String, Values>) -> Object {
    let mut out = write_values(values);
    let states = states.iter().filter(|(_, values)| !values.is_empty());
    out.extend(states.map(|(name, values)| {
        let values = JsonValue::Object(write_values(values));
        (name.clone(), values)
    }));
    out
}

fn read_piece(value: &JsonValue) -> Result<PieceDef, String> {
    if let Some(text) = value.as_str() {
        return Ok(PieceDef {
            text: text.to_owned(),
            values: Values::new(),
        });
    }
    let from = value
        .as_object()
        .ok_or("a piece of text needs a text or { }")?;
    let is_key = |name: &str| matches!(name, "key" | "values");
    let text = match from.get("text") {
        Some(words) => read_words("text", words)?,
        // Its key may stand beside its look.
        None if from.contains_key("key") => {
            let own = from.iter().filter(|(name, _)| is_key(name));
            let own = own.map(|(name, value)| (name.clone(), value.clone()));
            read_words("text", &JsonValue::Object(own.collect()))?
        }
        None => return Err("a piece of text has no `text` and no `key`".to_owned()),
    };
    let given = from.contains_key("text");
    let look = (from.iter()).filter(|(name, _)| *name != "text" && (given || !is_key(name)));
    Ok(PieceDef {
        text,
        values: read_values(look)?,
    })
}

fn write_pieces(pieces: &[PieceDef]) -> JsonValue {
    let write = |piece: &PieceDef| {
        if piece.values.is_empty() {
            return write_words(&piece.text);
        }
        let mut out = write_values(&piece.values);
        match write_words(&piece.text) {
            JsonValue::Object(key) => out.extend(key),
            words => {
                out.insert("text".to_owned(), words);
            }
        }
        JsonValue::Object(out)
    };
    match pieces {
        [only] if only.values.is_empty() => write_words(&only.text),
        _ => JsonValue::Array(pieces.iter().map(write).collect()),
    }
}

fn read_part(value: &JsonValue, depth: usize) -> Result<PartDef, String> {
    if depth > MAX_DEPTH {
        return Err(format!("the parts lie in more than {MAX_DEPTH} levels"));
    }
    let from = value.as_object().ok_or("a part needs { }")?;
    let kind = read_text("kind", from.get("kind").ok_or("a part has no `kind`")?)?;
    let part = Part::named(&kind).ok_or_else(|| {
        let known: Vec<_> = Part::ALL.iter().map(|(word, _)| *word).collect();
        format!("there is no kind `{kind}`, only {}", known.join(", "))
    })?;
    let mut out = PartDef::new(part);
    let mut title = kind;
    if let Some(name) = from.get("name") {
        out.name = read_text("name", name)?;
        title += &format!(" `{}`", out.name);
    }
    let inside = |e: String| format!("in the {title}: {e}");
    if let Some(look) = from.get("look") {
        out.look = read_text("look", look).map_err(inside)?;
    }
    if let Some(children) = from.get("children") {
        let children = children.as_array().ok_or("`children` needs [ ]".to_owned());
        for child in children.map_err(inside)? {
            out.children
                .push(read_part(child, depth + 1).map_err(inside)?);
        }
    }
    let is_label = part == Part::Label;
    if let Some(words) = from.get("text").filter(|_| is_label) {
        let pieces = match words {
            JsonValue::Array(pieces) => pieces.iter().map(read_piece).collect(),
            only => read_piece(only).map(|piece| vec![piece]),
        };
        out.text = pieces.map_err(inside)?;
    }
    let known = |name: &str| match name {
        "kind" | "name" | "look" | "children" => true,
        "text" => is_label,
        _ => false,
    };
    let rest = from.iter().filter(|(name, _)| !known(name));
    let look = read_look(rest).map_err(inside)?;
    (out.values, out.states) = (look.values, look.states);
    Ok(out)
}

fn write_part(part: &PartDef) -> JsonValue {
    let mut out = write_look(&part.values, &part.states);
    out.insert("kind".to_owned(), text(part.part.word()));
    for (name, value) in [("name", &part.name), ("look", &part.look)] {
        if !value.is_empty() {
            out.insert(name.to_owned(), text(value));
        }
    }
    if !part.text.is_empty() {
        out.insert("text".to_owned(), write_pieces(&part.text));
    }
    if !part.children.is_empty() {
        let children = part.children.iter().map(write_part).collect();
        out.insert("children".to_owned(), JsonValue::Array(children));
    }
    JsonValue::Object(out)
}

impl ScreenDef {
    pub fn from_json(json: &str) -> Result<Self, String> {
        if json.len() > MAX_FILE_BYTES {
            return Err(format!("the file is larger than {MAX_FILE_BYTES} bytes"));
        }
        let options = JsonOptions {
            // Every level of parts is an object in a list, and values lie a little deeper.
            max_depth: 2 * MAX_DEPTH + 8,
            ..JsonOptions::default()
        };
        let json = parse_json_with_options(json, options).map_err(|e| e.to_string())?;
        let from = json.as_object().ok_or("the file needs { }")?;
        if from.get("format").and_then(JsonValue::as_str) != Some(SCREEN_FORMAT) {
            return Err(format!("`format` is not `{SCREEN_FORMAT}`"));
        }
        match from.get("version").and_then(JsonValue::as_u32) {
            Some(SCREEN_VERSION) => {}
            Some(other) => return Err(format!("version {other} is not known here")),
            None => return Err("`version` is missing".to_owned()),
        }
        let mut out = Self {
            root: read_part(from.get("root").ok_or("`root` is missing")?, 0)?,
            ..Self::default()
        };
        for (name, value) in from {
            match &**name {
                "format" | "version" | "root" => {}
                "layer" => {
                    let layer = value.as_i64().and_then(|v| v.try_into().ok());
                    out.layer = layer.ok_or("`layer` needs a whole number")?;
                }
                "modal" => out.modal = value.as_bool().ok_or("`modal` needs true or false")?,
                "looks" => {
                    for (name, look) in value.as_object().ok_or("`looks` needs { }")? {
                        let inside = |e: String| format!("in the look `{name}`: {e}");
                        let look = look.as_object().ok_or_else(|| inside("needs { }".into()))?;
                        let look = read_look(look).map_err(inside)?;
                        out.looks.insert(name.clone(), look);
                    }
                }
                other => return Err(format!("there is no `{other}` in a screen")),
            }
        }
        out.check()?;
        Ok(out)
    }

    pub fn to_json(&self) -> Result<String, String> {
        self.check()?;
        let mut out = Object::from([
            ("format".to_owned(), text(SCREEN_FORMAT)),
            ("version".to_owned(), JsonValue::Int(SCREEN_VERSION.into())),
            ("root".to_owned(), write_part(&self.root)),
        ]);
        if self.layer != 0 {
            out.insert("layer".to_owned(), JsonValue::Int(self.layer.into()));
        }
        if self.modal {
            out.insert("modal".to_owned(), JsonValue::Bool(true));
        }
        if !self.looks.is_empty() {
            let looks = self.looks.iter().map(|(name, look)| {
                let look = JsonValue::Object(write_look(&look.values, &look.states));
                (name.clone(), look)
            });
            out.insert("looks".to_owned(), JsonValue::Object(looks.collect()));
        }
        to_json_pretty(&JsonValue::Object(out)).map_err(|e| e.to_string())
    }
}
