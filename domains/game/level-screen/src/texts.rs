//! The texts of the game for the other editors, and the language that they and the running game
//! show.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use studio_ui::controls::choice::choice;
use studio_ui::loading::Library;
use studio_ui::{Context, Ui};
use words::{Book, Language};
use words_screen::{ENDING, FOLDER};

/// Room for the choice in the bar.
const WIDTH: f32 = 140.0;

fn read(root: &Path, path: &str) -> Result<Book, String> {
    Book::open(&root.join(path))
}

/// The path under which a file is open: all languages are in one editor.
pub fn opened_as(path: &str) -> &str {
    let texts = (path.strip_prefix(FOLDER))
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|name| !name.contains('/') && name.ends_with(&format!(".{ENDING}")));
    if texts { FOLDER } else { path }
}

pub struct Texts {
    root: PathBuf,
    saved: Library<Book>,
    book: Arc<Book>,
    /// What a player reads. None is the source.
    language: Option<Language>,
}

impl Texts {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            saved: Library::new(root, read),
            book: Arc::default(),
            language: None,
        }
    }

    pub fn book(&self) -> &Arc<Book> {
        &self.book
    }

    pub fn language(&self) -> Option<&Language> {
        self.language.as_ref()
    }

    /// The files may have changed. What was read last shows until they are read again.
    pub fn refresh(&mut self) {
        self.saved = Library::new(&self.root, read);
    }

    /// `open` are the texts as they are in their editor.
    pub fn update(&mut self, ctx: &Context, open: Option<&Arc<Book>>) {
        self.saved.update();
        if let Some(open) = open {
            self.book = open.clone();
        } else if let Some(Ok(saved)) = self.saved.get(ctx, FOLDER) {
            // Files with mistakes say so in their own editor and when the game starts.
            self.book = saved;
        }
        self.language = self.language.take().filter(|l| self.book.has(l));
    }

    pub fn room(&self) -> f32 {
        if self.book.is_empty() { 0.0 } else { WIDTH }
    }

    /// The choice of the language. `true` if it is another one now.
    pub fn show(&mut self, ui: &mut Ui) -> bool {
        if self.book.is_empty() {
            return false;
        }
        let all = self.book.shown_languages();
        let names: Vec<String> = (all.iter())
            .map(|language| format!("{} ({language})", self.book.name(language)))
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let now = self.language.as_ref().unwrap_or(self.book.source());
        let mut at = [all.iter().position(|l| l == now).unwrap_or(0)];
        let edit = choice(ui, "Player's Language", &names, &mut at, WIDTH).edit;
        if edit.value_changed() {
            self.language = Some(all[at[0]].clone());
        }
        edit.value_changed()
    }
}
