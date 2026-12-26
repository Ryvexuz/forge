//! The files of gettext, which most programs and services for translators read: one for each
//! language, with the text of the source and room for the translation.
//!
//! Plurals stay as they are in the message, because gettext knows only one number in a text.
//! Programs that know the MessageFormat of the ICU are told by the mark `icu-message-format`.

use std::fmt::Write as _;

use crate::message::Message;
use crate::table::{Received, Table};

fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out += "\\\"",
            '\\' => out += "\\\\",
            '\n' => out += "\\n",
            '\t' => out += "\\t",
            '\r' => out += "\\r",
            c => out.push(c),
        }
    }
    out + "\""
}

/// A field such as `msgid "..."`. Texts with several lines have one line each.
fn field(out: &mut String, before: &str, name: &str, text: &str) {
    if text.trim_end_matches('\n').contains('\n') {
        let _ = writeln!(out, "{before}{name} \"\"");
        for line in text.split_inclusive('\n') {
            let _ = writeln!(out, "{before}{}", quoted(line));
        }
    } else {
        let _ = writeln!(out, "{before}{name} {}", quoted(text));
    }
}

/// A file for whoever translates into the language of `table`.
pub fn write_po(game: &str, source: &Table, table: &Table) -> String {
    let language = &table.language;
    let mut out = String::from("msgid \"\"\nmsgstr \"\"\n");
    for line in [
        format!("Project-Id-Version: {game}\n"),
        format!("Language: {}\n", language.as_str().replace('-', "_")),
        "MIME-Version: 1.0\n".to_owned(),
        "Content-Type: text/plain; charset=UTF-8\n".to_owned(),
        "Content-Transfer-Encoding: 8bit\n".to_owned(),
        format!("X-Source-Language: {}\n", source.language),
    ] {
        let _ = writeln!(out, "{}", quoted(&line));
    }
    for (key, original) in source.texts.iter() {
        if original.text.is_empty() {
            continue;
        }
        let translated = table.texts.get(key);
        let old = translated.filter(|t| !t.from.is_empty() && t.from != original.text);
        out.push('\n');
        for line in original.note.lines() {
            let _ = writeln!(out, "#. {line}");
        }
        if original.most > 0 {
            let _ = writeln!(out, "#. At most {} letters.", original.most);
        }
        let _ = writeln!(out, "#: {key}");
        let mut marks = Vec::new();
        if old.is_some_and(|old| !old.text.is_empty()) {
            marks.push("fuzzy");
        }
        let has_values = Message::read(&original.text).is_ok_and(|m| !m.values().is_empty());
        if has_values {
            marks.push("icu-message-format");
        }
        if !marks.is_empty() {
            let _ = writeln!(out, "#, {}", marks.join(", "));
        }
        if let Some(old) = old {
            field(&mut out, "#| ", "msgid", &old.from);
        }
        field(&mut out, "", "msgctxt", key);
        field(&mut out, "", "msgid", &original.text);
        field(&mut out, "", "msgstr", translated.map_or("", |t| &t.text));
    }
    out
}

/// A text as a file of gettext has it.
#[derive(Debug, Default)]
struct Item {
    context: Option<String>,
    id: String,
    text: String,
    /// The text of the source that it was made from, if that is an older one.
    before: Option<String>,
    fuzzy: bool,
    plural: bool,
    line: usize,
}

#[derive(Clone, Copy)]
enum At {
    Nothing,
    Context,
    Id,
    Text,
    Before,
    Ignored,
}

fn unquoted(text: &str) -> Option<String> {
    let inside = text.trim().strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inside.len());
    let mut chars = inside.chars();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\\' => match chars.next()? {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                other => other,
            },
            '"' => return None,
            c => c,
        });
    }
    Some(out)
}

fn read(text: &str) -> Result<Vec<Item>, String> {
    let mut items: Vec<Item> = Vec::new();
    let mut item = Item::default();
    let mut at = At::Nothing;
    let mut begun = false;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (number, line) in text
        .lines()
        .enumerate()
        .map(|(at, line)| (at + 1, line.trim()))
    {
        let wrong = |what: &str| format!("line {number}: {what}");
        // Comments and the context come before the text that they are about.
        let mut next = |item: &mut Item, begun: &mut bool| {
            if std::mem::take(begun) {
                items.push(std::mem::take(item));
            }
            item.line = number;
        };
        if line.is_empty() || line.starts_with("#~") {
            continue;
        }
        let (old, content) = match line.strip_prefix("#|") {
            Some(content) => (true, content.trim_start()),
            None => (false, line),
        };
        if !old && line.starts_with('#') {
            next(&mut item, &mut begun);
            if let Some(marks) = line.strip_prefix("#,") {
                item.fuzzy |= marks.split(',').any(|mark| mark.trim() == "fuzzy");
            }
            continue;
        }
        let (name, value) = match content.find('"') {
            Some(quote) => (content[..quote].trim_end(), &content[quote..]),
            None => return Err(wrong("there is nothing in quotes")),
        };
        let value = unquoted(value).ok_or_else(|| wrong("the text in quotes has no end"))?;
        match (old, name) {
            (_, "") => {}
            (true, name) => {
                next(&mut item, &mut begun);
                at = if name == "msgid" {
                    At::Before
                } else {
                    At::Ignored
                };
            }
            (false, "msgctxt") => {
                next(&mut item, &mut begun);
                at = At::Context;
            }
            (false, "msgid") => {
                next(&mut item, &mut begun);
                at = At::Id;
            }
            (false, "msgstr") => {
                begun = true;
                at = At::Text;
            }
            (false, name) if name == "msgid_plural" || name.starts_with("msgstr[") => {
                (item.plural, begun) = (true, true);
                at = At::Ignored;
            }
            (false, name) => return Err(wrong(&format!("`{name}` is not known"))),
        }
        match at {
            At::Nothing => return Err(wrong("a text stands alone")),
            At::Context => *item.context.get_or_insert_default() += &value,
            At::Id => item.id += &value,
            At::Text => item.text += &value,
            At::Before => *item.before.get_or_insert_default() += &value,
            At::Ignored => {}
        }
    }
    if begun {
        items.push(item);
    }
    Ok(items)
}

/// Takes the translations of a file into `table`. A text that somebody marked as `fuzzy` counts as
/// made from an older text of the source.
pub fn read_po(text: &str, source: &Table, table: &mut Table) -> Result<Received, String> {
    let mut out = Received::default();
    let mut items = read(text)?;
    if items
        .first()
        .is_some_and(|item| item.id.is_empty() && item.context.is_none())
    {
        let head = items.remove(0).text;
        let named = head.lines().find_map(|line| line.strip_prefix("Language:"));
        let named = named.map(str::trim).filter(|named| !named.is_empty());
        if let Some(named) = named {
            let language = crate::Language::new(named)?;
            if language != table.language {
                return Err(format!("it is for {language}, not for {}", table.language));
            }
        }
    }
    for item in items {
        let line = item.line;
        // Without a key, a text that is there only once says which one it is.
        let key = match &item.context {
            Some(key) => key.as_str(),
            None => {
                let mut same = source
                    .texts
                    .iter()
                    .filter(|(_, entry)| entry.text == item.id);
                match (same.next(), same.next()) {
                    (Some((key, _)), None) => key,
                    _ => {
                        out.problems
                            .push(format!("line {line}: there is no `msgctxt` with the key"));
                        continue;
                    }
                }
            }
        };
        if !source.texts.contains_key(key) {
            out.problems
                .push(format!("`{key}`: the source does not have it any more"));
            continue;
        }
        if item.plural {
            out.problems.push(format!(
                "`{key}`: it has the plurals of gettext; write them as {{count, plural, one {{…}} other {{…}}}} in one text"
            ));
            continue;
        }
        let from = match (item.fuzzy, item.before) {
            (true, Some(before)) => before,
            // Nobody knows from which text, but not from this one.
            (true, None) => "?".to_owned(),
            (false, _) => item.id,
        };
        out.take(table, key, &item.text, &from);
    }
    Ok(out)
}
