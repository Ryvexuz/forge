//! Texts on their way: a key and values inside of an ordinary text.
//!
//! ```text
//! STX key US name=n12 US name=tWord US name=lOne RS Two ETX
//! ```
//!
//! The marks are control characters that no keyboard types and no font draws. A live text can be
//! joined to others, saved and sent like any text, and values can be live themselves.

use std::borrow::Cow;
use std::collections::BTreeMap;

const START: char = '\u{2}';
const END: char = '\u{3}';
/// Between the key and the values.
const NEXT: char = '\u{1f}';
/// Between the items of a list.
const ITEM: char = '\u{1e}';
/// In front of a message that stands where a key would be. No key has this in it.
pub(crate) const MESSAGE: char = '=';
const MARKS: [char; 4] = [START, END, NEXT, ITEM];

/// Something that a message puts in its place.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Number(f64),
    /// May be live itself.
    Text(String),
    List(Vec<Value>),
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Self::Number(value)
    }
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Text(value.to_string())
    }
}

/// What a live text stands for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Reference {
    pub key: String,
    pub values: BTreeMap<String, Value>,
}

/// A piece of a text.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Piece<'a> {
    Plain(&'a str),
    Live(Reference),
}

/// Makes a text that is shown in the language of whoever reads it. The key and the names of values
/// have no marks in them if they come from a program, and otherwise lose them.
pub fn live(key: &str, values: &BTreeMap<String, Value>) -> String {
    start(&without_marks(key), values)
}

fn start(key: &str, values: &BTreeMap<String, Value>) -> String {
    let mut out = String::from(START);
    out += key;
    for (name, value) in values {
        out.push(NEXT);
        out += &without_marks(name);
        out.push('=');
        put(value, &mut out, true);
    }
    out.push(END);
    out
}

/// Like [`live`] for a message that is in no table and the same in every language, such as
/// `{part, number, percent}`: numbers, dates and lists still look as the reader is used to.
pub fn live_message(message: &str, values: &BTreeMap<String, Value>) -> Result<String, String> {
    crate::Message::read(message)?;
    Ok(start(
        &format!("{MESSAGE}{}", without_marks(message)),
        values,
    ))
}

fn put(value: &Value, out: &mut String, lists: bool) {
    match value {
        Value::Number(number) => *out += &format!("n{number}"),
        Value::Text(text) => {
            out.push('t');
            for piece in pieces(text) {
                match piece {
                    Piece::Plain(text) => *out += &without_marks(text),
                    Piece::Live(inner) => *out += &live(&inner.key, &inner.values),
                }
            }
        }
        // A list inside of a list has no way to be written, and none to be shown.
        Value::List(_) if !lists => out.push('t'),
        Value::List(items) => {
            out.push('l');
            for (at, item) in items.iter().enumerate() {
                if at > 0 {
                    out.push(ITEM);
                }
                put(item, out, false);
            }
        }
    }
}

/// Whether there is something in the text that depends on the language.
pub fn is_live(text: &str) -> bool {
    text.contains(START)
}

/// The key and the values of a text that is one live text and nothing else.
pub fn taken_apart(text: &str) -> Option<(String, BTreeMap<String, Value>)> {
    match pieces(text).pop() {
        Some(Piece::Live(it)) if text.starts_with(START) && pieces(text).len() == 1 => {
            Some((it.key, it.values))
        }
        _ => None,
    }
}

/// Takes the marks out of a text that comes from outside, so that it stands only for itself.
pub fn without_marks(text: &str) -> Cow<'_, str> {
    match text.contains(MARKS) {
        true => Cow::Owned(text.replace(MARKS, "")),
        false => Cow::Borrowed(text),
    }
}

/// The text with its keys and values in a form that a person can read, for tools that show what a
/// program has: `Open ‹chest.found count=3›`.
pub fn readable(text: &str) -> Cow<'_, str> {
    fn value(it: &Value) -> String {
        match it {
            Value::Number(number) => number.to_string(),
            Value::Text(text) => readable(text).into_owned(),
            Value::List(items) => {
                let items: Vec<_> = items.iter().map(value).collect();
                format!("[{}]", items.join(", "))
            }
        }
    }
    if !is_live(text) {
        return Cow::Borrowed(text);
    }
    let mut out = String::new();
    for piece in pieces(text) {
        match piece {
            Piece::Plain(text) => out += text,
            Piece::Live(it) => {
                out.push('‹');
                out += it.key.strip_prefix(MESSAGE).unwrap_or(&it.key);
                for (name, it) in &it.values {
                    out += &format!(" {name}={}", value(it));
                }
                out.push('›');
            }
        }
    }
    Cow::Owned(out)
}

/// Splits at `mark` where it is not inside of another live text.
fn split(text: &str, mark: char) -> Vec<&str> {
    let mut depth = 0_usize;
    let at = |c: char| {
        match c {
            START => depth += 1,
            END => depth = depth.saturating_sub(1),
            _ => {}
        }
        depth == 0 && c == mark
    };
    text.split(at).collect()
}

fn read(text: &str) -> Reference {
    let parts = split(text, NEXT);
    let (key, values) = parts.split_first().unwrap_or((&"", &[]));
    let values = values.iter().filter_map(|value| {
        let (name, value) = value.split_once('=')?;
        Some((name.to_owned(), read_value(value)?))
    });
    Reference {
        key: (*key).to_owned(),
        values: values.collect(),
    }
}

fn read_value(text: &str) -> Option<Value> {
    let rest = text.get(1..)?;
    Some(match text.as_bytes()[0] {
        b'n' => Value::Number(rest.parse().ok()?),
        b't' => Value::Text(rest.to_owned()),
        b'l' if rest.is_empty() => Value::List(Vec::new()),
        b'l' => Value::List(
            split(rest, ITEM)
                .into_iter()
                .filter_map(read_value)
                .collect(),
        ),
        _ => return None,
    })
}

/// Splits a text into what stands for itself and what does not. A start without an end stands for
/// itself.
pub(crate) fn pieces(text: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let mut plain = 0;
    let mut at = 0;
    while let Some(start) = text[at..].find(START).map(|start| at + start) {
        let mut depth = 0_usize;
        let end = text[start..].char_indices().find(|(_, c)| {
            match *c {
                START => depth += 1,
                END => depth -= 1,
                _ => {}
            }
            depth == 0
        });
        let Some((length, _)) = end else {
            // Something after it may still have an end.
            at = start + 1;
            continue;
        };
        if plain < start {
            out.push(Piece::Plain(&text[plain..start]));
        }
        out.push(Piece::Live(read(&text[start + 1..start + length])));
        at = start + length + 1;
        plain = at;
    }
    if plain < text.len() {
        out.push(Piece::Plain(&text[plain..]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn values<const N: usize>(values: [(&str, Value); N]) -> BTreeMap<String, Value> {
        let values = values.map(|(name, value)| (name.to_owned(), value));
        values.into_iter().collect()
    }

    #[test]
    fn everything_comes_back() {
        let sword = live("item.sword", &values([("level", 3.0.into())]));
        let all = values([
            ("count", (-0.1).into()),
            ("what", Value::Text(format!("a {sword} = b"))),
            (
                "list",
                Value::List(vec![Value::Text(sword), 2.0.into(), "x=1".into()]),
            ),
            ("none", Value::List(vec![])),
            ("empty", "".into()),
            ("yes", true.into()),
        ]);
        let text = live("quest.done", &all);
        let mixed = format!("({text})ü{text}");
        let whole_values = all.clone();
        let whole = Reference {
            key: "quest.done".into(),
            values: all,
        };
        let expected = [
            Piece::Plain("("),
            Piece::Live(whole.clone()),
            Piece::Plain(")ü"),
            Piece::Live(whole),
        ];
        assert_eq!(pieces(&mixed), expected);
        assert!(is_live(&mixed) && !is_live("plain"));
        assert_eq!(
            taken_apart(&text),
            Some(("quest.done".into(), whole_values))
        );
        for other in [&*mixed, "plain", "", &format!("{text}{text}")] {
            assert_eq!(taken_apart(other), None);
        }
        assert_eq!(pieces("plain"), [Piece::Plain("plain")]);
        assert_eq!(pieces(""), []);
    }

    #[test]
    fn nobody_can_put_in_a_value_what_is_not_theirs() {
        // Half a mark in a name would otherwise end the text around it or add a value to it.
        for name in [
            "a\u{3}b",
            "a\u{1f}count=n9",
            "\u{2}a",
            "a\u{1e}b",
            "\u{3}\u{2}x",
        ] {
            let text = live("hello", &values([("name", name.into()), ("z", 1.0.into())]));
            let [Piece::Live(back)] = &pieces(&text)[..] else {
                panic!("{name:?}");
            };
            assert_eq!(back.values.len(), 2, "{name:?}");
            assert_eq!(back.values["name"], (&*without_marks(name)).into());
        }
        assert_eq!(without_marks("a\u{2}b\u{3}"), "ab");
    }

    #[test]
    fn a_person_can_read_what_a_program_has() {
        let coin = live("item.coin", &BTreeMap::new());
        let list = Value::List(vec![1.0.into(), "b".into()]);
        let all = values([
            ("count", 3.0.into()),
            ("list", list),
            ("what", Value::Text(coin)),
        ]);
        let text = format!("Look: {}!", live("chest.found", &all));
        let expected = "Look: ‹chest.found count=3 list=[1, b] what=‹item.coin››!";
        assert_eq!(readable(&text), expected);
        let part = live_message("{part, number, percent}", &values([("part", 0.5.into())]));
        assert_eq!(
            readable(&part.unwrap()),
            "‹{part, number, percent} part=0.5›"
        );
        assert_eq!(readable("plain"), "plain");
    }

    #[test]
    fn broken_texts_stand_for_themselves() {
        let whole = live("a", &BTreeMap::new());
        assert_eq!(pieces("\u{2}abc"), [Piece::Plain("\u{2}abc")]);
        assert_eq!(pieces("\u{3}abc"), [Piece::Plain("\u{3}abc")]);
        assert_eq!(pieces(&format!("\u{2}{whole}")).len(), 2);
        // Values that nobody understands are left out.
        let [Piece::Live(back)] = &pieces("\u{2}a\u{1f}x\u{1f}y=\u{1f}z=nine\u{1f}w=q1\u{3}")[..]
        else {
            panic!();
        };
        assert!(back.values.is_empty());
    }
}
