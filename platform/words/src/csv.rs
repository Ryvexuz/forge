//! All languages in one table, for programs that calculate: a row for each key and a column for
//! each language.

use crate::book::Book;
use crate::language::Language;
use crate::table::Received;

const KEY: &str = "key";
const NOTE: &str = "note";

fn quoted(text: &str) -> String {
    match text.contains(['"', ',', ';', '\n', '\r', '\t']) || text.trim() != text {
        true => format!("\"{}\"", text.replace('"', "\"\"")),
        false => text.to_owned(),
    }
}

/// Everything that the game has. It begins with a mark by which Excel knows that it is UTF-8.
pub fn write_csv(book: &Book) -> String {
    let languages = book.languages();
    let mut rows = vec![vec![KEY.to_owned(), NOTE.to_owned()]];
    rows[0].extend(languages.iter().map(|language| language.to_string()));
    let source = book.table(book.source());
    for (key, original) in source.iter().flat_map(|source| source.texts.iter()) {
        let mut row = vec![quoted(key), quoted(&original.note)];
        row.extend(languages.iter().map(|language| {
            let entry = book.table(language).and_then(|table| table.texts.get(key));
            entry.map_or(String::new(), |entry| quoted(&entry.text))
        }));
        rows.push(row);
    }
    let rows: Vec<String> = rows.iter().map(|row| row.join(",") + "\r\n").collect();
    "\u{feff}".to_owned() + &rows.concat()
}

fn read(text: &str) -> Result<Vec<Vec<String>>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    // Where the comma is for numbers, programs put something else between columns.
    let first = text.lines().next().unwrap_or_default();
    let between = *[',', ';', '\t']
        .iter()
        .max_by_key(|c| first.matches(**c).count())
        .unwrap_or(&',');
    let mut rows = vec![vec![String::new()]];
    let mut inside = false;
    let mut line = 1;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        line += usize::from(c == '\n');
        let last = rows.len() - 1;
        let row = &mut rows[last];
        let column = row.len() - 1;
        match c {
            '"' if inside && chars.peek() == Some(&'"') => {
                chars.next();
                row[column].push('"');
            }
            '"' if inside => inside = false,
            c if inside => row[column].push(c),
            '"' if row[column].is_empty() => inside = true,
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' => rows.push(vec![String::new()]),
            c if c == between => row.push(String::new()),
            c => row[column].push(c),
        }
    }
    if inside {
        return Err(format!("line {line}: a text in quotes has no end"));
    }
    rows.retain(|row| row.iter().any(|field| !field.is_empty()));
    Ok(rows)
}

/// Takes the translations of a file into the languages that `book` has. The column of the source
/// says from which text they were made. It changes nothing in the source itself.
pub fn read_csv(text: &str, book: &mut Book) -> Result<Vec<(Language, Received)>, String> {
    let mut rows = read(text)?.into_iter();
    let head = rows.next().ok_or("the file is empty")?;
    let key = head
        .iter()
        .position(|name| name.trim().eq_ignore_ascii_case(KEY));
    let key = key.ok_or("the first row has no column `key`")?;
    let source = book.source().clone();
    let mut columns = Vec::new();
    let mut original = None;
    for (at, name) in head.iter().enumerate() {
        let name = name.trim();
        if at == key || name.is_empty() || name.eq_ignore_ascii_case(NOTE) {
            continue;
        }
        let language = Language::new(name).map_err(|e| format!("the column `{name}`: {e}"))?;
        if language == source {
            original = Some(at);
        } else if book.table(&language).is_some() {
            columns.push((at, language, Received::default()));
        } else {
            return Err(format!("the game has no language {language}"));
        }
    }
    let texts = book
        .table(&source)
        .map(|table| table.texts.clone())
        .unwrap_or_default();
    for row in rows {
        let field = |at: usize| row.get(at).map_or("", String::as_str);
        let key = field(key);
        for (at, language, received) in &mut columns {
            let Some(known) = texts.get(key) else {
                let problem = format!("`{key}`: the source does not have it");
                received.problems.push(problem);
                continue;
            };
            let from = original.map_or(known.text.as_str(), field);
            if let Some(table) = book.table_mut(language) {
                received.take(table, key, field(*at), from);
            }
        }
    }
    Ok(columns
        .into_iter()
        .map(|(_, language, received)| (language, received))
        .collect())
}
