//! What is missing or wrong in the texts of a game.

use std::collections::{BTreeMap, BTreeSet};

use crate::book::Book;
use crate::gather::{How, Use};
use crate::language::Language;
use crate::message::{Message, Part, Plural};
use crate::number::Style;
use crate::plural::{Form, form, forms, ordinal_forms};
use crate::table::Table;

/// Amounts that tell which forms matter. Some languages have one only for whole millions or for
/// parts of one, and few texts need it.
const USUAL: std::ops::RangeInclusive<u32> = 0..=200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// In which file it is.
    pub language: Language,
    pub key: String,
    pub trouble: Trouble,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// Nobody has translated it.
    Missing,
    /// The text of the source was another one when it was translated.
    Outdated { was: String },
    /// The source does not have it, so nothing shows it.
    Unknown,
    /// Nothing in the game seems to ask for it.
    Unused,
    /// The game asks for it, and there is none. Where it asks.
    Undefined { place: String },
    /// It is not written as a message has to be.
    Unreadable(String),
    /// It has other values than the source.
    Values(String),
    /// It lacks forms that the language has, or has some that it does not use.
    Forms(String),
    /// It has more letters than there is room for.
    Long { letters: usize, most: usize },
}

impl Trouble {
    /// Whether players see something that is broken, and not only something that could be better.
    pub fn is_error(&self) -> bool {
        matches!(
            self,
            Self::Undefined { .. } | Self::Unreadable(_) | Self::Values(_)
        )
    }
}

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => f.write_str("is not translated"),
            Self::Outdated { .. } => f.write_str("was translated from an older text"),
            Self::Unknown => f.write_str("is not in the source"),
            Self::Unused => f.write_str("is not used anywhere"),
            Self::Undefined { place } => write!(f, "is asked for in {place}, but has no text"),
            Self::Unreadable(why) => f.write_str(why),
            Self::Values(why) | Self::Forms(why) => f.write_str(why),
            Self::Long { letters, most } => {
                write!(f, "has {letters} letters, and there is room for {most}")
            }
        }
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: `{}` {}", self.language, self.key, self.trouble)
    }
}

/// Looks through all texts. `uses` are the places where the game asks for them, with the names of
/// the files, if somebody has looked for them.
pub fn check(book: &Book, uses: Option<&[(String, Vec<Use>)]>) -> Vec<Problem> {
    let mut out = Vec::new();
    let nothing = Table::new(book.source().clone());
    let source = book.table(book.source()).unwrap_or(&nothing);
    let mut add = |language: &Language, key: &str, trouble| {
        out.push(Problem {
            language: language.clone(),
            key: key.to_owned(),
            trouble,
        });
    };
    let mut messages = BTreeMap::new();
    for (key, entry) in source.texts.iter() {
        match Message::read(&entry.text) {
            Ok(message) => {
                for why in wrong_forms(&message, &source.language) {
                    add(&source.language, key, Trouble::Forms(why));
                }
                messages.insert(key.as_str(), message);
            }
            Err(why) => add(&source.language, key, Trouble::Unreadable(why)),
        }
        too_long(&source.language, key, &entry.text, entry.most, &mut add);
    }
    if let Some(uses) = uses {
        check_uses(source, uses, &mut add);
    }

    for table in book
        .tables()
        .filter(|table| table.language != source.language)
    {
        let language = &table.language;
        let line = book.line(language);
        // The English of another country does not have to be translated.
        let same = (line.iter().filter(|near| **near != source.language))
            .any(|near| near.base() == source.language.base());
        let near: Vec<_> = (line.iter().filter(|near| **near != source.language))
            .filter_map(|near| book.table(near))
            .collect();
        for (key, original) in source.texts.iter() {
            let there = |table: &&&Table| {
                table
                    .texts
                    .get(key)
                    .is_some_and(|entry| !entry.text.is_empty())
            };
            if original.text.is_empty() || near.iter().find(there).is_some() {
                continue;
            }
            if !same {
                add(language, key, Trouble::Missing);
            }
        }
        for (key, entry) in table.texts.iter() {
            let Some(original) = source.texts.get(key) else {
                add(language, key, Trouble::Unknown);
                continue;
            };
            if entry.text.is_empty() {
                continue;
            }
            if !entry.from.is_empty() && entry.from != original.text {
                let was = entry.from.clone();
                add(language, key, Trouble::Outdated { was });
            }
            too_long(language, key, &entry.text, original.most, &mut add);
            let message = match Message::read(&entry.text) {
                Ok(message) => message,
                Err(why) => {
                    add(language, key, Trouble::Unreadable(why));
                    continue;
                }
            };
            for why in wrong_forms(&message, language) {
                add(language, key, Trouble::Forms(why));
            }
            if let Some(why) = (messages.get(key.as_str())).and_then(|m| other_values(m, &message))
            {
                add(language, key, Trouble::Values(why));
            }
        }
    }
    out
}

fn check_uses(
    source: &Table,
    uses: &[(String, Vec<Use>)],
    add: &mut impl FnMut(&Language, &str, Trouble),
) {
    let mut used = BTreeSet::new();
    let mut starts = BTreeSet::new();
    for (file, uses) in uses {
        for found in uses {
            let key = found.key.as_str();
            match found.how {
                How::Start => {
                    starts.insert(key);
                }
                How::Asked if !source.texts.contains_key(key) && used.insert(key) => {
                    let place = format!("{file}:{}", found.line);
                    add(&source.language, key, Trouble::Undefined { place });
                }
                How::Asked | How::Written => {
                    used.insert(key);
                }
            }
        }
    }
    for key in source.texts.keys().map(String::as_str) {
        // One letter would be the start of too much.
        let begun = |start: &&&str| start.len() > 1 && key.starts_with(**start);
        if !used.contains(key) && starts.iter().find(begun).is_none() {
            add(&source.language, key, Trouble::Unused);
        }
    }
}

fn too_long(
    language: &Language,
    key: &str,
    text: &str,
    most: u32,
    add: &mut impl FnMut(&Language, &str, Trouble),
) {
    let most = most as usize;
    if most == 0 {
        return;
    }
    let letters = Message::read(text).map_or_else(|_| text.chars().count(), |m| longest(&m));
    if letters > most {
        add(language, key, Trouble::Long { letters, most });
    }
}

/// The letters of a message without its values, by the longest of each choice.
fn longest(message: &Message) -> usize {
    let parts = message.0.iter().map(|part| match part {
        Part::Words(words) => words.chars().count(),
        Part::Plural(plural) => {
            let forms = plural.forms.iter().map(|(_, message)| message);
            let all = forms.chain(plural.exact.iter().map(|(_, message)| message));
            all.map(longest).max().unwrap_or(0)
        }
        Part::Select(_, choices) => choices
            .iter()
            .map(|(_, message)| longest(message))
            .max()
            .unwrap_or(0),
        Part::Value(..) | Part::Count => 0,
    });
    parts.sum()
}

/// What differs between the values of a text and those of its translation.
fn other_values(source: &Message, translation: &Message) -> Option<String> {
    let (source, translation) = (source.values(), translation.values());
    let names = |names: Vec<&&str>| {
        let names: Vec<_> = names.iter().map(|name| format!("{{{name}}}")).collect();
        names.join(", ")
    };
    let new: Vec<_> = translation.difference(&source).collect();
    if !new.is_empty() {
        return Some(format!(
            "has {}, which the source does not have",
            names(new)
        ));
    }
    let lost: Vec<_> = source.difference(&translation).collect();
    (!lost.is_empty()).then(|| format!("leaves out {}", names(lost)))
}

/// What is wrong with the forms of the plurals in a message.
fn wrong_forms(message: &Message, language: &Language) -> Vec<String> {
    let mut out = Vec::new();
    message.walk(&mut |part| {
        if let Part::Plural(plural) = part {
            out.extend(wrong_plural(plural, language));
        }
    });
    out
}

fn wrong_plural(plural: &Plural, language: &Language) -> Option<String> {
    let has = |form: Form| plural.forms.iter().any(|(known, _)| *known == form);
    let words = |forms: &BTreeSet<Form>| {
        let words: Vec<_> = forms
            .iter()
            .map(|form| format!("`{}`", form.word()))
            .collect();
        words.join(", ")
    };
    let mut lacks = BTreeSet::new();
    for number in USUAL {
        let number = f64::from(number);
        // A number with a text of its own needs no form.
        if plural.exact.iter().any(|(exact, _)| *exact == number) || number < plural.offset {
            continue;
        }
        let written = Style::default().digits(number - plural.offset);
        let form = form(language, plural.ordinal, &written);
        if !has(form) {
            lacks.insert(form);
        }
    }
    if !lacks.is_empty() {
        let forms = words(&lacks);
        return Some(format!(
            "lacks the form {forms} of {{{}}} that {language} has",
            plural.name
        ));
    }
    let all = match plural.ordinal {
        true => ordinal_forms(language),
        false => forms(language),
    };
    let extra: BTreeSet<Form> = (plural.forms.iter().map(|(form, _)| *form))
        .filter(|form| !all.contains(form))
        .collect();
    let forms = words(&extra);
    (!extra.is_empty()).then(|| format!("has the form {forms}, which {language} never uses"))
}
