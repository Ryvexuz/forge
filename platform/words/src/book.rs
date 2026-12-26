//! All languages of a game, and reading it in one of them.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use crate::language::Language;
use crate::live::{MESSAGE, Piece, Value, pieces, without_marks};
use crate::message::{Message, Show};
use crate::pseudo::{PSEUDO_LONG, PSEUDO_RIGHT_TO_LEFT, pseudo};
use crate::table::{ENDING, Table};

/// Texts that have texts as values, which have texts as values.
const MAX_DEPTH: usize = 6;
/// Keys without a text that are remembered.
const MAX_UNKNOWN: usize = 100_000;
/// Keys without a text that are reported at once.
const MAX_REPORTED: usize = 20;

/// The tables of a game. Copies share what they have in common.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Book {
    tables: BTreeMap<Language, Table>,
    /// Texts that a game has without doing anything, such as those of the engine. The game's own
    /// ones go before them.
    base: BTreeMap<Language, Table>,
    source: Language,
}

fn english() -> Language {
    // A code that is written here is right.
    Language::new("en").unwrap_or_else(|_| unreachable!())
}

fn by_language(
    tables: impl IntoIterator<Item = Table>,
) -> Result<BTreeMap<Language, Table>, String> {
    let mut out = BTreeMap::new();
    for table in tables {
        if let Some(twice) = out.insert(table.language.clone(), table) {
            return Err(format!(
                "there are two files for the language {}",
                twice.language
            ));
        }
    }
    Ok(out)
}

impl Default for Book {
    fn default() -> Self {
        Self {
            tables: BTreeMap::new(),
            base: BTreeMap::new(),
            source: english(),
        }
    }
}

impl Book {
    /// Puts the languages of a game together. One of them is the source, and with only one that is
    /// clear.
    pub fn new(tables: impl IntoIterator<Item = Table>) -> Result<Self, String> {
        let mut tables = by_language(tables)?;
        let sources = tables.values().filter(|table| table.source);
        let mut sources: Vec<Language> = sources.map(|table| table.language.clone()).collect();
        if sources.is_empty() && tables.len() == 1 {
            sources.extend(tables.keys().cloned());
        }
        let source = match &sources[..] {
            [] if tables.is_empty() => return Ok(Self::default()),
            [] => {
                return Err("no language says `\"source\": true`: put that into the file of the language that you write first".into());
            }
            [only] => only.clone(),
            [a, b, ..] => {
                return Err(format!(
                    "both {a}.{ENDING} and {b}.{ENDING} say that they are the source"
                ));
            }
        };
        if let Some(table) = tables.get_mut(&source) {
            table.source = true;
        }
        Ok(Self {
            tables,
            base: BTreeMap::new(),
            source,
        })
    }

    /// Reads the files `<language>.bswords` of a folder. One that does not exist has no languages.
    pub fn open(folder: &Path) -> Result<Self, String> {
        let shown =
            |path: &Path, error: &dyn std::fmt::Display| format!("{}: {error}", path.display());
        let entries = match std::fs::read_dir(folder) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(shown(folder, &error)),
        };
        let mut tables = Vec::new();
        for entry in entries {
            let path = entry.map_err(|e| shown(folder, &e))?.path();
            if path.extension().is_none_or(|ending| ending != ENDING) {
                continue;
            }
            let table = Table::open(&path).and_then(|table| table.in_file(&path));
            tables.push(table.map_err(|e| shown(&path, &e))?);
        }
        Self::new(tables).map_err(|e| shown(folder, &e))
    }

    /// Adds a language. The first one is the source.
    pub fn add(&mut self, mut table: Table) -> Result<(), String> {
        let language = table.language.clone();
        if self.tables.contains_key(&language) {
            return Err(format!("{language} is there already"));
        }
        table.source = self.tables.is_empty();
        if table.source {
            self.source = language.clone();
        }
        self.tables.insert(language, table);
        Ok(())
    }

    /// Takes a language away. The source can only be the last one to go.
    pub fn remove(&mut self, language: &Language) -> Result<(), String> {
        if *language == self.source && self.tables.len() > 1 {
            return Err(format!("the others are translated from {language}"));
        }
        self.tables.remove(language);
        Ok(())
    }

    /// Gives a text another key in every language.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), String> {
        crate::check_key(to)?;
        if from == to {
            return Ok(());
        }
        if self
            .tables
            .values()
            .any(|table| table.texts.contains_key(to))
        {
            return Err(format!("there is a text `{to}` already"));
        }
        for table in self.tables.values_mut() {
            if let Some(entry) = table.texts.remove(from) {
                table.texts.insert(to.to_owned(), entry);
            }
        }
        Ok(())
    }

    /// Adds texts that are there without the game doing anything. The one in English is their
    /// source.
    pub fn with_base(mut self, tables: impl IntoIterator<Item = Table>) -> Result<Self, String> {
        self.base = by_language(tables)?;
        Ok(self)
    }

    /// The language that the texts are written in first.
    pub fn source(&self) -> &Language {
        &self.source
    }

    /// The languages of the game: the source first, then the others in the order of their codes.
    pub fn languages(&self) -> Vec<&Language> {
        let others = self
            .tables
            .keys()
            .filter(|language| **language != self.source);
        let first = self
            .tables
            .keys()
            .find(|language| **language == self.source);
        first.into_iter().chain(others).collect()
    }

    /// Every language to look at the game in: its own, and those for finding mistakes.
    pub fn shown_languages(&self) -> Vec<Language> {
        let pseudo = [PSEUDO_LONG, PSEUDO_RIGHT_TO_LEFT];
        let pseudo = pseudo
            .into_iter()
            .filter_map(|code| Language::new(code).ok());
        self.languages()
            .into_iter()
            .cloned()
            .chain(pseudo)
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.tables.is_empty()
    }

    pub fn table(&self, language: &Language) -> Option<&Table> {
        self.tables.get(language)
    }

    pub fn table_mut(&mut self, language: &Language) -> Option<&mut Table> {
        self.tables.get_mut(language)
    }

    pub fn tables(&self) -> impl Iterator<Item = &Table> {
        self.tables.values()
    }

    /// What a list of languages calls it.
    pub fn name<'a>(&'a self, language: &'a Language) -> &'a str {
        let own = self
            .tables
            .get(language)
            .and_then(|table| table.name.as_deref());
        own.unwrap_or_else(|| match language.as_str() {
            PSEUDO_LONG => "[Ļöñğ ~~~]",
            PSEUDO_RIGHT_TO_LEFT => "[Right to left]",
            _ => language.own_name(),
        })
    }

    /// The language of a code that somebody chose, if texts can be shown in it.
    pub fn language(&self, code: &str) -> Result<Language, String> {
        let language = Language::new(code)?;
        if self.has(&language) {
            return Ok(language);
        }
        let known: Vec<_> = self.languages().iter().map(|l| l.as_str()).collect();
        Err(format!(
            "there is no language `{code}` in this game, only {}",
            known.join(", ")
        ))
    }

    /// Share of the texts of the source that a language has, from 0 to 1.
    pub fn done(&self, language: &Language) -> f32 {
        let (Some(source), Some(own)) = (self.table(&self.source), self.table(language)) else {
            return f32::from(u8::from(*language == self.source));
        };
        let has = |key: &&String| own.texts.contains_key(key);
        let all = source.texts.len().max(1) as f32;
        source.texts.keys().filter(has).count() as f32 / all
    }

    /// Whether texts can be shown in a language: one of the game, or one for finding mistakes.
    pub fn has(&self, language: &Language) -> bool {
        self.tables.contains_key(language)
            || matches!(language.as_str(), PSEUDO_LONG | PSEUDO_RIGHT_TO_LEFT)
    }

    /// Where the texts of a language are looked for, the nearest first and the source last.
    pub fn line(&self, language: &Language) -> Vec<Language> {
        let mut out = vec![language.clone()];
        let mut at = 0;
        while let Some(language) = out.get(at).cloned() {
            at += 1;
            let own = self.tables.get(&language);
            let own = own.and_then(|table| table.falls_back_to.clone());
            if let Some(next) = own.or_else(|| language.parent())
                && !out.contains(&next)
            {
                out.push(next);
            }
        }
        if !out.contains(&self.source) {
            out.push(self.source.clone());
        }
        out
    }

    /// Files of fonts that go before others in a language, the most wanted first.
    pub fn fonts(&self, language: &Language) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        let tables = self.line(language);
        for table in tables
            .iter()
            .filter_map(|language| self.tables.get(language))
        {
            for font in &table.fonts {
                if !out.contains(&&**font) {
                    out.push(font);
                }
            }
        }
        out
    }

    /// The text of a key and the language it is in.
    fn find(&self, key: &str, line: &[Language]) -> Option<(&str, &Language)> {
        let english = english();
        let own = line.iter().map(|language| (&self.tables, language));
        // Those of the engine are better in English than not at all.
        let base = line.iter().chain([&english]);
        let base = base.map(|language| (&self.base, language));
        own.chain(base).find_map(|(tables, language)| {
            let (language, table) = tables.get_key_value(language)?;
            // An empty text is one that nobody has translated yet.
            let entry = table
                .texts
                .get(key)
                .filter(|entry| !entry.text.is_empty())?;
            Some((entry.text.as_str(), language))
        })
    }
}

/// A text that has been looked up.
#[derive(Debug)]
struct Found {
    message: Message,
    /// Whose words these are.
    language: Language,
    /// How numbers look in it.
    customs: Language,
}

/// Shows the texts of a book in one language.
#[derive(Debug)]
pub struct Reader {
    book: Arc<Book>,
    language: Language,
    line: Vec<Language>,
    /// What has been looked up so far.
    known: RefCell<HashMap<String, Option<Rc<Found>>>>,
    /// Keys without a text that have not been reported.
    missing: RefCell<BTreeSet<String>>,
}

impl Default for Reader {
    fn default() -> Self {
        Self::new(Arc::default(), None)
    }
}

impl Reader {
    /// None is the source.
    pub fn new(book: Arc<Book>, language: Option<Language>) -> Self {
        let language = language.unwrap_or_else(|| book.source.clone());
        Self {
            line: book.line(&language),
            book,
            language,
            known: RefCell::default(),
            missing: RefCell::default(),
        }
    }

    pub fn book(&self) -> &Arc<Book> {
        &self.book
    }

    pub fn language(&self) -> &Language {
        &self.language
    }

    /// Where the texts come from, the nearest first.
    pub fn line(&self) -> &[Language] {
        &self.line
    }

    pub fn has(&self, key: &str) -> bool {
        self.find(key).is_some()
    }

    fn find(&self, key: &str) -> Option<Rc<Found>> {
        if let Some(known) = self.known.borrow().get(key) {
            return known.clone();
        }
        let own = key.strip_prefix(MESSAGE).map(|text| (text, &self.language));
        let found = own
            .or_else(|| self.book.find(key, &self.line))
            .map(|(text, language)| {
                // One that cannot be read is better than none. The check says what is wrong with it.
                let message = Message::read(text).unwrap_or_else(|_| Message::words(text));
                let message = pseudo(self.language.as_str(), &message).unwrap_or(message);
                let near = language.base() == self.language.base();
                Rc::new(Found {
                    message,
                    language: language.clone(),
                    // Austria writes numbers in its own way also in texts from Germany. But an English
                    // sentence with French numbers would be neither.
                    customs: if near { &self.language } else { language }.clone(),
                })
            });
        let mut known = self.known.borrow_mut();
        // Others can ask for any number of keys that do not exist.
        if (found.is_some() && !key.starts_with(MESSAGE)) || known.len() < MAX_UNKNOWN {
            known.insert(key.to_owned(), found.clone());
        }
        found
    }

    /// Makes finished words of a text that may be [live](crate::live).
    pub fn show<'a>(&self, text: &'a str) -> Cow<'a, str> {
        match crate::is_live(text) {
            true => Cow::Owned(self.finish(text, 0)),
            false => Cow::Borrowed(text),
        }
    }

    /// The text of a key with values. A key without a text stands for itself.
    pub fn get(&self, key: &str, values: &BTreeMap<String, Value>) -> String {
        self.put(key, values, 0)
    }

    fn finish(&self, text: &str, depth: usize) -> String {
        if depth > MAX_DEPTH {
            return without_marks(text).into_owned();
        }
        let mut out = String::new();
        for piece in pieces(text) {
            match piece {
                Piece::Plain(text) => out += &without_marks(text),
                Piece::Live(inner) => out += &self.put(&inner.key, &inner.values, depth),
            }
        }
        out
    }

    fn put(&self, key: &str, values: &BTreeMap<String, Value>, depth: usize) -> String {
        let Some(found) = self.find(key) else {
            let mut missing = self.missing.borrow_mut();
            if missing.len() < MAX_REPORTED {
                missing.insert(key.to_owned());
            }
            return key.to_owned();
        };
        let show = Show {
            language: &found.language,
            customs: &found.customs,
            words: &|text| self.finish(text, depth + 1),
        };
        found.message.show(values, &show)
    }

    /// Keys without a text that were shown since the last call, up to a few.
    pub fn take_missing(&self) -> Vec<String> {
        self.missing.take().into_iter().collect()
    }
}
