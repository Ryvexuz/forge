//! All languages of a game as one document. Each has a file of its own, and saving writes those
//! that changed.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use foundation::json::{JsonValue, parse_json, to_json_compact};
use studio_ui::document::Format;
use words::{Book, ENDING, Table};

/// Between the files in one text, and between the name and the content of each. It is in no file
/// that can be read.
const BETWEEN: char = '\0';

pub struct WordsFormat;

pub type Document = studio_ui::document::Document<WordsFormat>;

fn files_of(text: &str) -> BTreeMap<&str, &str> {
    let mut pieces = text.split(BETWEEN).skip(1);
    std::iter::from_fn(|| Some((pieces.next()?, pieces.next()?))).collect()
}

fn put(out: &mut String, name: &str, content: &str) {
    for piece in [name, content] {
        out.push(BETWEEN);
        *out += piece;
    }
}

impl Format for WordsFormat {
    type Content = Book;
    type Error = String;

    fn read(text: &str) -> Result<Book, String> {
        let tables = files_of(text).into_iter().map(|(name, content)| {
            let table = Table::from_json(content);
            let table = table.and_then(|table| table.in_file(Path::new(name)));
            table.map_err(|e| format!("{name}: {e}"))
        });
        Book::new(tables.collect::<Result<Vec<_>, _>>()?)
    }

    fn write(book: &Book) -> Result<String, String> {
        let mut files = BTreeMap::new();
        for table in book.tables() {
            files.insert(format!("{}.{ENDING}", table.language), table.to_json()?);
        }
        let mut out = String::new();
        for (name, content) in &files {
            put(&mut out, name, content);
        }
        Ok(out)
    }

    fn words(error: &String) -> String {
        error.clone()
    }

    fn describe() -> String {
        format!(
            "-- All languages by their names, such as {{ en = File, de = File }}.\n{}",
            Table::describe()
        )
    }

    /// Each language by its name.
    fn values(text: &str) -> Result<JsonValue, String> {
        let files = files_of(text).into_iter().map(|(name, content)| {
            let language = name.strip_suffix(&format!(".{ENDING}")).unwrap_or(name);
            let table = parse_json(content).map_err(|e| format!("{name}: {e}"))?;
            Ok((language.to_owned(), table))
        });
        files.collect::<Result<_, String>>().map(JsonValue::Object)
    }

    fn text_of(values: &JsonValue) -> Result<String, String> {
        let mut out = String::new();
        for (language, table) in values.as_object().ok_or("needs { }")? {
            let content = to_json_compact(table).map_err(|e| e.to_string())?;
            put(&mut out, &format!("{language}.{ENDING}"), &content);
        }
        Ok(out)
    }

    /// A folder that is not there has no languages yet.
    fn load(folder: &Path) -> Result<String, String> {
        let shown =
            |path: &Path, error: &dyn std::fmt::Display| format!("{}: {error}", path.display());
        let entries = match fs::read_dir(folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(String::new()),
            Err(error) => return Err(shown(folder, &error)),
        };
        let mut files = BTreeMap::new();
        for entry in entries {
            let path = entry.map_err(|e| shown(folder, &e))?.path();
            if path.extension().is_none_or(|ending| ending != ENDING) {
                continue;
            }
            let name = path.file_name().and_then(|name| name.to_str());
            let name = name.ok_or_else(|| shown(&path, &"the name is not text"))?;
            let content = fs::read_to_string(&path).map_err(|e| shown(&path, &e))?;
            if content.contains(BETWEEN) {
                return Err(shown(&path, &"this is not a file with texts"));
            }
            files.insert(name.to_owned(), content);
        }
        let mut out = String::new();
        for (name, content) in &files {
            put(&mut out, name, content);
        }
        Ok(out)
    }

    fn store(folder: &Path, text: &str, before: &str) -> Result<(), String> {
        let (now, before) = (files_of(text), files_of(before));
        fs::create_dir_all(folder).map_err(|e| format!("{}: {e}", folder.display()))?;
        for (name, content) in &now {
            let file = folder.join(name);
            // Compared with the disk and not with `before`, because another program may have
            // changed it and somebody said that this text counts.
            if fs::read_to_string(&file).ok().as_deref() != Some(*content) {
                studio_ui::document::write(&file, content)?;
            }
        }
        // Only what was here before is taken away. Another program may have added a language.
        for name in before.keys().filter(|name| !now.contains_key(*name)) {
            let file = folder.join(name);
            match fs::remove_file(&file) {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    return Err(format!("{}: {error}", file.display()));
                }
                _ => {}
            }
        }
        Ok(())
    }
}
