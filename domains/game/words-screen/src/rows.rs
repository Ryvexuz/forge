//! The table of all texts: which rows show, and what is in the cells.

use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::Arc;

use studio_ui::Icon;
use studio_ui::controls::table::{CellProblem, TableSource};
use words::{Book, Language, Message, Trouble};

use crate::checker::Found;

/// Which texts show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Missing,
    Outdated,
    Wrong,
    Unused,
}

impl Filter {
    pub const ALL: [(&'static str, Self); 5] = [
        ("All Texts", Self::All),
        ("Missing", Self::Missing),
        ("Outdated", Self::Outdated),
        ("With Mistakes", Self::Wrong),
        ("Not Used", Self::Unused),
    ];

    fn fits(self, trouble: &Trouble) -> bool {
        match self {
            Self::All => true,
            Self::Missing => matches!(trouble, Trouble::Missing | Trouble::Undefined { .. }),
            Self::Outdated => matches!(trouble, Trouble::Outdated { .. }),
            Self::Wrong => matches!(
                trouble,
                Trouble::Unreadable(_)
                    | Trouble::Values(_)
                    | Trouble::Forms(_)
                    | Trouble::Long { .. }
                    | Trouble::Unknown
            ),
            Self::Unused => matches!(trouble, Trouble::Unused),
        }
    }
}

/// What the rows were made from.
#[derive(Clone, PartialEq)]
pub struct Wanted {
    pub revision: u64,
    pub filter: Filter,
    pub search: String,
    /// The languages that have a column, the source first.
    pub languages: Vec<Language>,
}

/// The keys that show.
#[derive(Default)]
pub struct Listed {
    pub keys: Vec<String>,
    made_from: Option<(Wanted, Arc<Found>)>,
    revision: u64,
}

impl Listed {
    /// Whether other rows show now. Texts that were in the list before stay in it while only the
    /// texts changed, so that one does not vanish the moment it is translated.
    pub fn update(&mut self, book: &Book, wanted: Wanted, found: &Arc<Found>) -> bool {
        let old = self.made_from.as_ref();
        if old.is_some_and(|(old, known)| *old == wanted && Arc::ptr_eq(known, found)) {
            return false;
        }
        let same_question = old.is_some_and(|(old, _)| {
            (old.filter, &old.search, &old.languages)
                == (wanted.filter, &wanted.search, &wanted.languages)
        });
        let stay: BTreeSet<&String> = match same_question {
            true => self.keys.iter().collect(),
            false => BTreeSet::new(),
        };
        let mut all: BTreeSet<&String> = book.tables().flat_map(|t| t.texts.keys()).collect();
        all.extend(found.undefined.keys());
        let search = wanted.search.to_lowercase();
        let fits = |key: &&String| {
            stay.contains(key) || (has(book, &wanted, key, &search) && passes(&wanted, found, key))
        };
        let keys: Vec<String> = all.into_iter().filter(fits).cloned().collect();
        let changed = keys != self.keys;
        self.keys = keys;
        self.revision += 1;
        self.made_from = Some((wanted, found.clone()));
        changed
    }
}

fn has(book: &Book, wanted: &Wanted, key: &str, search: &str) -> bool {
    if search.is_empty() || key.to_lowercase().contains(search) {
        return true;
    }
    let mut texts = (wanted.languages.iter())
        .filter_map(|language| book.table(language)?.texts.get(key))
        .flat_map(|entry| [&entry.text, &entry.note]);
    texts.any(|text| text.to_lowercase().contains(search))
}

fn passes(wanted: &Wanted, found: &Found, key: &str) -> bool {
    wanted.filter == Filter::All
        || wanted.languages.iter().any(|language| {
            let mut troubles = found.troubles(language, key).iter();
            troubles.any(|trouble| wanted.filter.fits(trouble))
        })
}

/// The first column has the keys, and then there is one for each language.
pub struct Rows<'a> {
    pub book: &'a Book,
    pub listed: &'a Listed,
    pub languages: &'a [Language],
    pub found: &'a Found,
}

impl Rows<'_> {
    pub fn language(&self, column: usize) -> Option<&Language> {
        self.languages.get(column.checked_sub(1)?)
    }

    fn text(&self, row: usize, column: usize) -> &str {
        let key = &self.listed.keys[row];
        let table = self.language(column).and_then(|l| self.book.table(l));
        let entry = table.and_then(|table| table.texts.get(key));
        entry.map_or("", |entry| &entry.text)
    }
}

impl TableSource for Rows<'_> {
    fn revision(&self) -> u64 {
        self.listed.revision
    }

    fn row_count(&self) -> usize {
        self.listed.keys.len()
    }

    fn cell(&self, row: usize, column: usize) -> Cow<'_, str> {
        match column {
            0 => self.listed.keys[row].as_str().into(),
            _ => match self.text(row, column) {
                text if text.contains('\n') => text.replace('\n', " ↵ ").into(),
                text => text.into(),
            },
        }
    }

    fn icon(&self, row: usize) -> Option<Icon> {
        let key = &self.listed.keys[row];
        let troubles = || {
            let all = self.languages.iter();
            all.flat_map(|language| self.found.troubles(language, key))
        };
        if troubles().any(Trouble::is_error) {
            Some(Icon::Error)
        } else if troubles().next().is_some() {
            Some(Icon::Warning)
        } else {
            Some(Icon::Letter)
        }
    }

    /// Several lines need more room than a cell has.
    fn can_edit(&self, row: usize, column: usize) -> bool {
        column > 0 && !self.text(row, column).contains('\n')
    }

    fn edit_text(&self, row: usize, column: usize) -> String {
        self.text(row, column).to_owned()
    }

    fn check(&self, _row: usize, _column: usize, text: &str) -> Result<(), String> {
        Message::read(text).map(|_| ())
    }

    fn problem(&self, row: usize, column: usize) -> Option<CellProblem> {
        let language = self.language(column)?;
        let troubles = self.found.troubles(language, &self.listed.keys[row]);
        let texts: Vec<String> = troubles.iter().map(ToString::to_string).collect();
        (!texts.is_empty()).then(|| CellProblem {
            text: texts.join("\n"),
            error: troubles.iter().any(Trouble::is_error),
        })
    }
}
