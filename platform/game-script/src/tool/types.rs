//! What the type checker and completion have to know about commands.

use std::collections::BTreeMap;
use std::fmt::Write;

use reflect::command::{CommandDesc, choice_name};
use reflect::desc::{FieldDesc, Kind, TypeDesc};
use reflect::value::Value;

use super::is_vector;

/// The part that is the same for all programs.
const HEAD: &str = include_str!("../../types/tools.d.luau");

/// Words that are no names in Luau.
const KEYWORDS: [&str; 21] = [
    "and", "break", "do", "else", "elseif", "end", "false", "for", "function", "if", "in", "local",
    "nil", "not", "or", "repeat", "return", "then", "true", "until", "while",
];

/// Whether something is given to a command, or comes back from it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    In,
    Out,
}

#[derive(Default)]
struct Writer {
    /// The types that have a name, in the order in which they were needed.
    types: String,
    /// By their names, what they say.
    named: BTreeMap<String, String>,
}

/// Everything that a tool script can use, in the format of [`crate::TYPE_DEFINITIONS`].
pub fn tool_definitions(commands: &[&CommandDesc]) -> String {
    HEAD.to_owned() + &command_definitions(commands)
}

/// The commands alone, without what else there is.
pub fn command_definitions(commands: &[&CommandDesc]) -> String {
    let mut writer = Writer::default();
    let mut areas: BTreeMap<&str, String> = BTreeMap::new();
    for desc in commands {
        let (area, name) = desc.name.split_once('.').unwrap_or(("", &desc.name));
        let title = capitals(&desc.name);
        let optional = desc.inputs.fields().iter().all(can_be_left_out);
        let given = match desc.inputs.fields() {
            [] => String::new(),
            _ => {
                let given = writer.record(&title, &desc.inputs, Way::In);
                format!("inputs: {given}{}", if optional { "?" } else { "" })
            }
        };
        let answer = match desc.answer.fields() {
            [] => "()".to_owned(),
            _ => writer.record(&format!("{title}Answer"), &desc.answer, Way::Out),
        };
        let area = areas.entry(area).or_default();
        comment(area, 1, &desc.help);
        let _ = writeln!(area, "\t{name}: ({given}) -> {answer},");
    }
    let mut text = writer.types;
    for (area, functions) in areas {
        let _ = write!(text, "\ndeclare {area}: {{\n{functions}}}\n");
    }
    text
}

/// `object.add_part` is `ObjectAddPart`.
fn capitals(name: &str) -> String {
    name.split(['.', '_'])
        .map(|word| {
            let mut letters = word.chars();
            let first = letters.next().map(|c| c.to_ascii_uppercase());
            first.into_iter().chain(letters).collect::<String>()
        })
        .collect()
}

fn can_be_left_out(field: &FieldDesc) -> bool {
    field.default.is_some() || matches!(field.kind, Kind::Option(_))
}

/// A comment in lines of a length that can be read.
fn comment(out: &mut String, depth: usize, text: &str) {
    let mut line = String::new();
    let mut flush = |line: &mut String| {
        if !line.is_empty() {
            let _ = writeln!(out, "{}--{line}", "\t".repeat(depth));
            line.clear();
        }
    };
    for word in text.split_whitespace() {
        if line.len() + word.len() > 92 {
            flush(&mut line);
        }
        line.push(' ');
        line += word;
    }
    flush(&mut line);
}

/// What there is to know about a field beside its type. An answer needs no ranges.
fn about(field: &FieldDesc, way: Way) -> String {
    let mut parts: Vec<String> = field.help.iter().cloned().collect();
    let mut unit = field.unit.as_deref();
    match unit {
        // What it is rather than what it is measured in.
        Some("object") => unit = None,
        Some(what) if what.contains("file") => {
            parts.push(format!("The path of: {what}"));
            unit = None;
        }
        Some(what) if what.contains(' ') => {
            parts.push(format!("As {what}"));
            unit = None;
        }
        _ => {}
    }
    let with_unit = |text: String| match unit {
        Some(unit) => format!("{text} {unit}"),
        None => text,
    };
    let range = match (field.min, field.max) {
        _ if way == Way::Out => None,
        (Some(least), Some(most)) => Some(with_unit(format!("From {least} to {most}"))),
        // Anything but nothing.
        (Some(least), None) if least > 0.0 && least <= 1e-6 => Some(with_unit("Above 0".into())),
        (Some(least), None) => Some(with_unit(format!("At least {least}"))),
        (None, Some(most)) => Some(with_unit(format!("At most {most}"))),
        (None, None) => None,
    };
    parts.extend(range.or_else(|| unit.map(|unit| format!("In {unit}"))));
    if way == Way::In {
        let usual = field.default.as_ref().or(field.usual.as_ref());
        parts.extend(
            usual
                .and_then(plain)
                .map(|value| format!("Usually {value}")),
        );
    }
    let mut text = String::new();
    for part in parts {
        if !text.is_empty() {
            text += " ";
        }
        text += &part;
        if !text.ends_with(['.', '!', '?']) {
            text += ".";
        }
    }
    text
}

/// A value that is short enough to be said in a comment.
fn plain(value: &Value) -> Option<String> {
    Some(match value {
        Value::Bool(value) => value.to_string(),
        Value::I64(value) => value.to_string(),
        Value::U64(value) => value.to_string(),
        Value::F64(value) => value.to_string(),
        Value::Text(text) if !text.is_empty() => format!("\"{text}\""),
        Value::Enum(variant) => format!("\"{}\"", choice_name(variant)),
        Value::Option(Some(inner)) => return plain(inner),
        Value::List(values) if !values.is_empty() && values.len() <= 4 => {
            let values: Option<Vec<_>> = values.iter().map(plain).collect();
            values?.join(", ")
        }
        _ => return None,
    })
}

impl Writer {
    /// The name of the type for a table with names. It is written down when it is new.
    fn record(&mut self, name: &str, desc: &TypeDesc, way: Way) -> String {
        let mut text = "{\n".to_owned();
        for field in desc.fields() {
            comment(&mut text, 1, &about(field, way));
            let kind = self.kind(&field.kind, way);
            let kind = match can_be_left_out(field) && way == Way::In && !kind.ends_with('?') {
                true => format!("{}?", grouped(&kind)),
                false => kind,
            };
            let name = &field.name;
            let _ = match KEYWORDS.contains(&name.as_str()) {
                true => writeln!(text, "\t[\"{name}\"]: {kind},"),
                false => writeln!(text, "\t{name}: {kind},"),
            };
        }
        text += "}\n";
        let mut free = name.to_owned();
        let mut count = 1;
        while let Some(known) = self.named.get(&free) {
            if *known == text {
                return free;
            }
            count += 1;
            free = format!("{name}{count}");
        }
        let _ = write!(self.types, "\nexport type {free} = {text}");
        self.named.insert(free.clone(), text);
        free
    }

    fn kind(&mut self, kind: &Kind, way: Way) -> String {
        match kind {
            Kind::Bool => "boolean".to_owned(),
            Kind::I64 | Kind::U64 | Kind::F64 => "number".to_owned(),
            Kind::Text => "string".to_owned(),
            Kind::Any => "any".to_owned(),
            Kind::Enum { variants, .. } => {
                let names = variants
                    .iter()
                    .map(|name| format!("\"{}\"", choice_name(name)));
                names.collect::<Vec<_>>().join(" | ")
            }
            kind if is_vector(kind) => match way {
                Way::In => "vector | { number }".to_owned(),
                Way::Out => "vector".to_owned(),
            },
            Kind::List(inner) | Kind::Array(inner, _) => format!("{{ {} }}", self.kind(inner, way)),
            Kind::Struct(desc) => {
                let name = capitals(desc.name());
                match way {
                    Way::In => self.record(&name, desc, way),
                    Way::Out => self.record(&format!("{name}Now"), desc, way),
                }
            }
            Kind::Option(inner) => match (&**inner, way) {
                // `false` takes it away, and `true` is one with usual values.
                (Kind::Option(inside), Way::In) => {
                    let switch = match **inside {
                        Kind::Struct(_) => "boolean",
                        _ => "false",
                    };
                    format!("({} | {switch})?", self.kind(inside, way))
                }
                _ => {
                    let inner = self.kind(inner, way);
                    match inner.ends_with('?') {
                        true => inner,
                        false => format!("{}?", grouped(&inner)),
                    }
                }
            },
        }
    }
}

/// Puts a choice between brackets, so that something can follow.
fn grouped(kind: &str) -> String {
    match kind.contains(" | ") && !kind.starts_with(['(', '{']) {
        true => format!("({kind})"),
        false => kind.to_owned(),
    }
}
