//! The file of a language: a text for each key.

use std::path::Path;

use foundation::json::{JsonOptions, parse_json_with_options, to_json_pretty};
use foundation::json_form::{Fields, Form, JsonValue, Record, Types, read_record, write_record};

use crate::language::Language;
use crate::texts::Texts;

/// Value of `format` in a file.
pub const FORMAT: &str = "game-words";
/// Version that is written and read.
pub const VERSION: u32 = 1;
pub const MAX_FILE_BYTES: usize = 32 << 20;
/// The ending of a file with a table.
pub const ENDING: &str = "bswords";
/// Longest key, in bytes.
pub const MAX_KEY: usize = 120;

/// A text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub text: String,
    /// In the language of the source: what translators should know about it.
    pub note: String,
    /// In the language of the source: the most letters there is room for, or 0.
    pub most: u32,
    /// In a translation: the text of the source that it was made from. When that is another one
    /// now, somebody should look at it again.
    pub from: String,
}

impl Entry {
    pub fn new(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            ..Self::default()
        }
    }
}

impl Record for Entry {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.needed("text", &mut self.text)?;
        f.field("note", &mut self.note, &String::new())?;
        f.field("most", &mut self.most, &0)?;
        f.field("from", &mut self.from, &String::new())
    }
}

/// Only the text if nothing else is known about it, so that most of a file is one line for each.
impl Form for Entry {
    fn read(value: &JsonValue) -> Result<Self, String> {
        match value.as_str() {
            Some(text) => Ok(Self::new(text)),
            None => read_record(value, Self::default()),
        }
    }
    fn write(&self) -> JsonValue {
        if *self == Self::new(&self.text) {
            return self.text.write();
        }
        write_record(self)
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>("", |types| {
            format!("string | {}", types.fields(Self::default()))
        })
    }
}

impl Form for Language {
    fn read(value: &JsonValue) -> Result<Self, String> {
        Self::new(&String::read(value)?)
    }
    fn write(&self) -> JsonValue {
        self.as_str().to_owned().write()
    }
    fn describe(types: &mut Types) -> String {
        types.alias::<Self>("Such as \"en\" or \"pt-BR\".", |_| "string".to_owned())
    }
}

/// In the order of the keys, so that changes of several people seldom meet.
impl Form for Texts {
    fn read(value: &JsonValue) -> Result<Self, String> {
        let texts = value.as_object().ok_or("needs { }")?;
        let read = |(key, value): (&String, &JsonValue)| {
            check_key(key)?;
            let entry = Entry::read(value).map_err(|e| format!("`{key}`: {e}"))?;
            Ok((key.clone(), entry))
        };
        texts.iter().map(read).collect()
    }
    fn write(&self) -> JsonValue {
        JsonValue::Object(
            self.iter()
                .map(|(key, entry)| (key.clone(), entry.write()))
                .collect(),
        )
    }
    fn describe(types: &mut Types) -> String {
        format!("{{ [string]: {} }}", Entry::describe(types))
    }
}

/// All texts in one language.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    pub language: Language,
    /// Whether the texts are written in this language first, and the others are translations.
    pub source: bool,
    /// What a list of languages calls it, if not by its own name.
    pub name: Option<String>,
    /// Where texts come from that are missing here. None is the next more general language.
    pub falls_back_to: Option<Language>,
    /// Files from the folder of the project whose letters go before those of other fonts.
    pub fonts: Vec<String>,
    pub texts: Texts,
}

#[derive(Clone, Default, PartialEq)]
struct File {
    format: String,
    version: u32,
    language: Option<Language>,
    source: bool,
    name: Option<String>,
    falls_back_to: Option<Language>,
    fonts: Vec<String>,
    texts: Texts,
}

impl Record for File {
    fn fields(&mut self, f: &mut Fields) -> Result<(), String> {
        f.needed("format", &mut self.format)?;
        f.needed("version", &mut self.version)?;
        f.needed("language", &mut self.language)?;
        f.field("source", &mut self.source, &false)?;
        f.field("name", &mut self.name, &None)?;
        f.field("falls_back_to", &mut self.falls_back_to, &None)?;
        f.field("fonts", &mut self.fonts, &Vec::new())?;
        f.field("texts", &mut self.texts, &Texts::default())
    }
}

/// Whether something can be the name of a text.
pub fn check_key(key: &str) -> Result<(), String> {
    let plain = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | ':');
    if key.is_empty() || key.len() > MAX_KEY || !key.chars().all(plain) {
        let shown: String = key.chars().take(60).collect();
        return Err(format!(
            "a key cannot be `{}`: use up to {MAX_KEY} letters, digits and . _ - / :",
            shown.escape_debug()
        ));
    }
    Ok(())
}

impl Table {
    pub fn new(language: Language) -> Self {
        Self {
            language,
            source: false,
            name: None,
            falls_back_to: None,
            fonts: Vec::new(),
            texts: Texts::default(),
        }
    }

    /// Changes or adds a text and keeps what else is known about it. With `from` it is a
    /// translation of that text.
    pub fn set(&mut self, key: &str, text: &str, from: Option<&str>) -> Result<(), String> {
        check_key(key)?;
        let mut entry = self.texts.get(key).cloned().unwrap_or_default();
        text.clone_into(&mut entry.text);
        entry.from = from.unwrap_or_default().to_owned();
        self.texts.insert(key.to_owned(), entry);
        Ok(())
    }

    /// What a file of texts can say, for scripts and for people.
    pub fn describe() -> String {
        let format = FORMAT.to_owned();
        foundation::json_form::describe(File {
            format,
            ..File::default()
        })
    }

    pub fn open(path: &Path) -> Result<Self, String> {
        let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        if size > MAX_FILE_BYTES as u64 {
            return Err(format!("the file is larger than {MAX_FILE_BYTES} bytes"));
        }
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        Self::from_json(&text)
    }

    /// Refuses a table that is in the file of another language.
    pub fn in_file(self, path: &Path) -> Result<Self, String> {
        let language = &self.language;
        if path.file_stem().and_then(|name| name.to_str()) != Some(language.as_str()) {
            return Err(format!(
                "the texts of {language} belong into {language}.{ENDING}"
            ));
        }
        Ok(self)
    }

    pub fn from_json(json: &str) -> Result<Self, String> {
        if json.len() > MAX_FILE_BYTES {
            return Err(format!("the file is larger than {MAX_FILE_BYTES} bytes"));
        }
        let options = JsonOptions {
            reject_duplicate_keys: true,
            ..JsonOptions::default()
        };
        // Editors on Windows like to put this in front.
        let json = json.strip_prefix('\u{feff}').unwrap_or(json);
        let json = parse_json_with_options(json, options).map_err(|e| e.to_string())?;
        // Said first, because a file of another kind or time has other fields too.
        let format = json.get("format").and_then(JsonValue::as_str);
        if format != Some(FORMAT) {
            return Err(format!("`format` is not `{FORMAT}`"));
        }
        match json.get("version").and_then(JsonValue::as_u32) {
            Some(VERSION) => {}
            Some(other) => return Err(format!("version {other} is not known here")),
            None => return Err("`version` is missing".to_owned()),
        }
        let file = read_record(&json, File::default())?;
        Ok(Self {
            language: file.language.ok_or("`language` is missing")?,
            source: file.source,
            name: file.name,
            falls_back_to: file.falls_back_to,
            fonts: file.fonts,
            texts: file.texts,
        })
    }

    pub fn to_json(&self) -> Result<String, String> {
        for key in self.texts.keys() {
            check_key(key)?;
        }
        let json = write_record(&File {
            format: FORMAT.to_owned(),
            version: VERSION,
            language: Some(self.language.clone()),
            source: self.source,
            name: self.name.clone(),
            falls_back_to: self.falls_back_to.clone(),
            fonts: self.fonts.clone(),
            texts: self.texts.clone(),
        });
        to_json_pretty(&json)
            .map(|json| json + "\n")
            .map_err(|e| e.to_string())
    }
}

/// What came back from translators.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Received {
    /// How many texts are new or different.
    pub changed: usize,
    /// How many are as they were.
    pub same: usize,
    /// How many have no translation yet.
    pub empty: usize,
    /// What could not be taken, and why.
    pub problems: Vec<String>,
}

impl Received {
    /// Puts a translation into a table, unless there is something wrong with it.
    pub(crate) fn take(&mut self, table: &mut Table, key: &str, text: &str, from: &str) {
        if text.is_empty() {
            self.empty += 1;
            return;
        }
        if let Err(problem) = crate::Message::read(text) {
            self.problems.push(format!("`{key}`: {problem}"));
            return;
        }
        let old = table.texts.get(key);
        if old.is_some_and(|old| old.text == text && old.from == from) {
            self.same += 1;
            return;
        }
        match table.set(key, text, Some(from).filter(|from| !from.is_empty())) {
            Ok(()) => self.changed += 1,
            Err(problem) => self.problems.push(problem),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_comes_back_as_it_was() {
        let mut table = Table::new(Language::new("de-AT").unwrap());
        table.falls_back_to = Some(Language::new("de").unwrap());
        table.fonts = vec!["fonts/a.ttf".into()];
        table
            .set(
                "door.locked",
                "Die Tür\nist \"zu\".",
                Some("The door is locked."),
            )
            .unwrap();
        table.set("a", "x", None).unwrap();
        table.texts.get_mut("a").unwrap().note = "Größe".into();
        let json = table.to_json().unwrap();
        assert_eq!(Table::from_json(&json).unwrap(), table);
        assert_eq!(Table::from_json(&format!("\u{feff}{json}")).unwrap(), table);
        // People read and merge these files.
        assert!(json.contains("Die Tür") && json.contains("Größe"), "{json}");
        assert!(
            !json.contains("\"most\"") && !json.contains("\"source\""),
            "{json}"
        );
        assert!(json.lines().count() > 12 && json.ends_with("}\n"));
        table.set("b", "y", None).unwrap();
        let json = table.to_json().unwrap();
        assert!(json.contains("\"b\": \"y\""), "{json}");
    }

    #[test]
    fn mistakes_say_where_they_are() {
        let file = |rest: &str| {
            format!("{{\"format\":\"game-words\",\"version\":1,\"language\":\"de\"{rest}}}")
        };
        assert!(Table::from_json(&file("")).unwrap().texts.is_empty());
        for (json, part) in [
            ("{}".to_owned(), "`format`"),
            (file("").replace("n\":1", "n\":2"), "version 2 is not known"),
            (
                file("").replace("\"de\"", "\"deutsch\""),
                "`language`: no language is called `deutsch`",
            ),
            (file(",\"text\":{}"), "no field called `text`"),
            (
                file(",\"texts\":{\"a b\":{\"text\":\"x\"}}"),
                "`texts`: a key cannot be `a b`",
            ),
            (
                file(",\"texts\":{\"a\":{\"txt\":\"x\"}}"),
                "`text` is missing",
            ),
            (file(",\"texts\":{\"a\":[1]}"), "needs { }"),
            (file(",\"texts\":{\"a\":[]}"), "`text` is missing"),
            (file(",\"texts\":[1]"), "needs { }"),
            (
                file(",\"texts\":{\"a\":{\"text\":\"x\"},\"a\":{\"text\":\"y\"}}"),
                "uplicate",
            ),
        ] {
            let error = Table::from_json(&json).unwrap_err();
            assert!(error.contains(part), "{json}: {error}");
        }
        assert!(check_key(&"x".repeat(MAX_KEY + 1)).is_err());
        assert!(check_key("Gegenstände/schwert.name").is_ok());
    }
}
