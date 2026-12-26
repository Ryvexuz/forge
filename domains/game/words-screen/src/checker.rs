//! Looks for what is missing or wrong, on another thread because a large game has a hundred
//! thousand texts.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

use studio_ui::Context;
use words::{Book, How, Language, Trouble, Use};

type Uses = Arc<Vec<(String, Vec<Use>)>>;

/// What was found in one language.
#[derive(Clone, Debug, Default)]
pub struct Findings {
    pub by_key: HashMap<String, Vec<Trouble>>,
    pub missing: usize,
    pub outdated: usize,
    /// What players would see as broken.
    pub wrong: usize,
}

/// What was found in all of them.
#[derive(Clone, Debug, Default)]
pub struct Found {
    /// Of which state of the document this is.
    revision: u64,
    pub languages: BTreeMap<Language, Findings>,
    /// Keys that the game asks for although there is no text, with the first place.
    pub undefined: BTreeMap<String, String>,
    /// Where each key is asked for or written.
    places: HashMap<String, Vec<String>>,
    uses: Option<Uses>,
    /// Why nobody knows what the game asks for.
    pub blind: Option<String>,
}

impl Found {
    pub fn troubles(&self, language: &Language, key: &str) -> &[Trouble] {
        let own = self.languages.get(language);
        own.and_then(|own| own.by_key.get(key))
            .map_or(&[], Vec::as_slice)
    }

    pub fn places(&self, key: &str) -> &[String] {
        self.places.get(key).map_or(&[], Vec::as_slice)
    }
}

pub struct Checker {
    level: PathBuf,
    under_way: Option<Receiver<Found>>,
    found: Arc<Found>,
    /// Files may ask for other texts than before.
    look_again: bool,
}

fn find(book: &Book, revision: u64, uses: Result<Uses, String>) -> Found {
    let (uses, blind) = match uses {
        Ok(uses) => (Some(uses), None),
        Err(problem) => (None, Some(problem)),
    };
    let mut found = Found {
        revision,
        blind,
        ..Found::default()
    };
    for problem in words::check(book, uses.as_ref().map(|uses| &uses[..])) {
        if let Trouble::Undefined { place } = &problem.trouble {
            found.undefined.insert(problem.key.clone(), place.clone());
        }
        let own = found.languages.entry(problem.language).or_default();
        match &problem.trouble {
            Trouble::Missing => own.missing += 1,
            Trouble::Outdated { .. } => own.outdated += 1,
            other if other.is_error() => own.wrong += 1,
            _ => {}
        }
        let known = own.by_key.entry(problem.key).or_default();
        known.push(problem.trouble);
    }
    for (file, uses) in uses.iter().flat_map(|uses| uses.iter()) {
        for found_use in uses.iter().filter(|found| found.how != How::Start) {
            let places = found.places.entry(found_use.key.clone()).or_default();
            places.push(format!("{file}:{}", found_use.line));
        }
    }
    found.uses = uses;
    found
}

impl Checker {
    /// `level` is any level of the game, by which its project is known.
    pub fn new(level: &Path) -> Self {
        Self {
            level: level.to_owned(),
            under_way: None,
            found: Arc::default(),
            look_again: true,
        }
    }

    pub fn found(&self) -> &Arc<Found> {
        &self.found
    }

    pub fn is_busy(&self) -> bool {
        self.under_way.is_some()
    }

    /// Scripts, screens and levels may have changed.
    pub fn look_again(&mut self) {
        self.look_again = true;
    }

    /// Follows the document. What was found about it comes a moment later.
    pub fn update(&mut self, ctx: &Context, book: &Book, revision: u64) {
        match self.under_way.as_ref().map(Receiver::try_recv) {
            Some(Ok(found)) => {
                self.found = Arc::new(found);
                self.under_way = None;
            }
            Some(Err(TryRecvError::Disconnected)) => {
                // Asking again would only end in the same way.
                self.found = Arc::new(Found {
                    revision,
                    blind: Some("the texts could not be checked".to_owned()),
                    ..Found::default()
                });
                self.under_way = None;
            }
            Some(Err(TryRecvError::Empty)) => return,
            None => {}
        }
        if self.found.revision == revision && !self.look_again {
            return;
        }
        let level = self.level.clone();
        let known = self.found.uses.clone().filter(|_| !self.look_again);
        self.look_again = false;
        let (send, receive) = channel();
        let (ctx, book) = (ctx.clone(), book.clone());
        std::thread::spawn(move || {
            let uses =
                known.map_or_else(|| game_runtime::world::find_uses(&level).map(Arc::new), Ok);
            // Nobody waits any more if the editor was closed.
            let _ = send.send(find(&book, revision, uses));
            ctx.request_repaint();
        });
        self.under_way = Some(receive);
    }
}
