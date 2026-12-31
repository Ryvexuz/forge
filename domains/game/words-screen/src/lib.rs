//! The editor for the texts of a game, as a panel of Studio.
//!
//! All texts are in a table with a column for each language. What is missing,
//! outdated or wrong has a mark and can be listed by itself, and everything
//! about a text is beside the table: what translators should know, where the
//! game uses it, and how it looks with other values. Files for translators
//! are written and brought in here. All changes are steps that can be undone,
//! and nothing is written before someone saves.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use studio_ui::controls::button::Button;
use studio_ui::controls::choice::choice;
use studio_ui::controls::sides::{Side, Sides};
use studio_ui::controls::status::status_line;
use studio_ui::controls::table::{Column, Table, TableState};
use studio_ui::controls::text::TextField;
use studio_ui::document::Contents;
use studio_ui::{
    CentralPanel, Command, CommandSet, Context, Frame, Icon, Id, Key, Margin, Palette, RichText,
    Shortcut, Ui, theme,
};
use words::{Book, Language, Received};

mod checker;
mod details;
mod dialogs;
mod document;
mod languages;
mod rows;

pub use checker::{Findings, Found};
pub use rows::Filter;

use checker::Checker;
use dialogs::{Decision, Question};
use document::Document;
use rows::{Listed, Rows, Wanted};

/// The folder of a project with its texts, which this editor opens as a whole.
pub const FOLDER: &str = game_runtime::world::WORDS_FOLDER;
/// The ending of the files in it.
pub const ENDING: &str = words::ENDING;

/// Problems of an import that are told one by one.
const TOLD: usize = 5;
/// Points for all that stands beside the search.
const BESIDE_SEARCH: f32 = 408.0;

/// What the properties show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Chosen {
    #[default]
    Nothing,
    Text(String),
    Language(Language),
}

/// How the table is looked at. None of it is in the files.
#[derive(Default)]
struct View {
    filter: Filter,
    search: String,
    /// Languages without a column.
    hidden: BTreeSet<Language>,
}

/// Changes a text in one language. A translation knows what it was made from.
fn set_text(book: &mut Book, key: &str, language: &Language, text: &str) -> Result<(), String> {
    let source = book.source().clone();
    let from = if *language == source {
        None
    } else {
        let original = book.table(&source).and_then(|table| table.texts.get(key));
        let original = original.map(|entry| entry.text.clone());
        Some(original.ok_or_else(|| format!("write `{key}` in {source} first"))?)
    };
    let table = book.table_mut(language);
    let table = table.ok_or_else(|| format!("there is no language {language}"))?;
    if from.is_some() && text.is_empty() {
        table.texts.remove(key);
        return Ok(());
    }
    table.set(key, text, from.as_deref())
}

/// The translation is right for what the source says now.
fn accept(book: &mut Book, key: &str, language: &Language) {
    let source = book.table(book.source());
    let original = source.and_then(|table| table.texts.get(key));
    let Some(original) = original.map(|entry| entry.text.clone()) else {
        return;
    };
    let translated = book.table_mut(language).filter(|table| !table.source);
    if let Some(entry) = translated.and_then(|table| table.texts.get_mut(key))
        && !entry.text.is_empty()
    {
        entry.from = original;
    }
}

/// The texts of a game that are open.
pub struct WordsScreen {
    root: PathBuf,
    document: Document,
    /// What [`Self::book`] gives out, and of which revision it is.
    book: (u64, Arc<Book>),
    checker: Checker,
    view: View,
    listed: Listed,
    table: TableState,
    chosen: Chosen,
    question: Option<Question>,
    /// Why the answer to the question did not work.
    refused: Option<String>,
    /// What came of an export or an import.
    told: Option<String>,
    commands: CommandSet,
    /// The keyboard is on the table.
    listens: bool,
}

impl WordsScreen {
    /// The texts of the project in the folder `root`. `level` is a level of it, which says where
    /// the others are, for finding out what the game asks for.
    pub fn open(root: &Path, level: &Path) -> Result<Self, String> {
        let document = Document::open(root, FOLDER)?;
        let new = |id, title: &str| Command::new(id, "Texts", title);
        Ok(Self {
            root: root.to_owned(),
            book: (document.revision(), document.shared()),
            document,
            checker: Checker::new(level),
            view: View::default(),
            listed: Listed::default(),
            table: TableState::default(),
            chosen: Chosen::Nothing,
            question: None,
            refused: None,
            told: None,
            commands: CommandSet::new([
                new("find", "Find")
                    .icon(Icon::Search)
                    .shortcut(Shortcut::ctrl(Key::F)),
                new("add_text", "Add Text")
                    .icon(Icon::Plus)
                    .shortcut(Shortcut::plain(Key::Insert)),
                new("still_right", "Still Right"),
                new("delete", "Delete")
                    .icon(Icon::Trash)
                    .shortcut(Shortcut::plain(Key::Delete)),
            ]),
            listens: false,
        })
    }

    pub fn path(&self) -> &str {
        self.document.path()
    }

    /// The texts as they are now, saved or not.
    pub fn book(&self) -> &Arc<Book> {
        &self.book.1
    }

    /// Changes with every change of [`Self::book`].
    pub fn revision(&self) -> u64 {
        self.document.revision()
    }

    pub fn chosen(&self) -> &Chosen {
        &self.chosen
    }

    pub fn choose(&mut self, chosen: Chosen) {
        self.chosen = chosen;
    }

    /// What is missing or wrong, as far as it is known yet.
    pub fn found(&self) -> &Found {
        self.checker.found()
    }

    /// The check looks at the last change.
    pub fn is_checking(&self) -> bool {
        self.checker.is_busy()
    }

    /// The keys in the table, from the top.
    pub fn listed(&self) -> &[String] {
        &self.listed.keys
    }

    /// Why the last change was refused.
    pub fn problem(&self) -> Option<&str> {
        self.document.problem.as_deref()
    }

    pub fn is_dirty(&self) -> bool {
        self.document.is_dirty()
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.document.undo_label()
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.document.redo_label()
    }

    /// Writes the languages that changed, in place of what is in their files now.
    pub fn save(&mut self) -> Result<(), String> {
        self.document.save()
    }

    /// Files may have changed while another program had the keyboard.
    pub fn refresh(&mut self) {
        self.document.look_again();
        self.checker.look_again();
        self.follow();
    }

    /// What it says as plain values, for commands.
    pub fn contents(&mut self) -> &mut dyn Contents {
        &mut self.document
    }

    /// Everything that it can be asked to do.
    pub fn commands(&self) -> &CommandSet {
        &self.commands
    }

    pub fn takes(&self, command: &str) -> bool {
        self.commands.get(command).is_some() || matches!(command, "undo" | "redo" | "save")
    }

    /// Does what a command says. Those of other screens are ignored.
    pub fn command(&mut self, id: &str) {
        match id {
            "undo" => self.document.undo(),
            "redo" => self.document.redo(),
            "add_text" if !self.document.now().is_empty() => {
                self.ask(Question::Text {
                    key: String::new(),
                    text: String::new(),
                });
            }
            "still_right" => {
                let (keys, languages) = (self.picked(), self.languages());
                self.document.edit("Still Right", |book| {
                    for (key, language) in keys
                        .iter()
                        .flat_map(|k| languages.iter().map(move |l| (k, l)))
                    {
                        let texts = book.table(language).map(|table| &table.texts);
                        if texts.is_some_and(|texts| texts.contains_key(key)) {
                            accept(book, key, language);
                        }
                    }
                    Ok(())
                });
            }
            "delete" => {
                let keys = self.picked();
                self.document.edit("Delete", |book| {
                    let languages: Vec<_> = book.languages().into_iter().cloned().collect();
                    for table in &languages {
                        if let Some(table) = book.table_mut(table) {
                            keys.iter().for_each(|key| drop(table.texts.remove(key)));
                        }
                    }
                    Ok(())
                });
            }
            _ => {}
        }
        self.follow();
    }

    /// The keys that a command is for.
    fn picked(&self) -> Vec<String> {
        let rows = self.table.selected().into_iter();
        let picked: Vec<_> = rows
            .filter_map(|row| self.listed.keys.get(row).cloned())
            .collect();
        match &self.chosen {
            Chosen::Text(key) if picked.is_empty() => vec![key.clone()],
            _ => picked,
        }
    }

    /// The languages with a column, the source first.
    fn languages(&self) -> Vec<Language> {
        let book = self.document.now();
        let shown = |language: &&Language| {
            *language == book.source() || !self.view.hidden.contains(*language)
        };
        book.languages()
            .into_iter()
            .filter(shown)
            .cloned()
            .collect()
    }

    fn ask(&mut self, question: Question) {
        self.question = Some(question);
        self.refused = None;
    }

    // --- The screen --------------------------------------------------------

    /// Show the editor in all the space of `ui`. `fonts` are the paths of those in the project.
    pub fn show(&mut self, ui: &mut Ui, fonts: &[String]) {
        let ctx = ui.ctx().clone();
        let mut find = false;
        if self.listens {
            for id in self.commands.take_shortcuts(&ctx) {
                find |= id == "find";
                self.command(id);
            }
        }
        self.document.watch(&ctx);
        self.follow();
        self.checker
            .update(&ctx, self.document.now(), self.document.revision());
        let languages = self.languages();
        self.list(&languages);

        let p = Palette::of(ui);
        let before = self.chosen.clone();
        let mut next = before.clone();
        Sides::new("words")
            .properties(330.0, 240.0..=700.0)
            .show(ui, |ui, side| match side {
                Side::Parts => {
                    let found = self.checker.found();
                    let (document, view) = (&self.document, &mut self.view);
                    if languages::show(ui, document, found, view, &mut next) {
                        let search = String::new();
                        self.ask(Question::Language { search });
                    }
                }
                Side::Properties => {
                    let mut work = details::Work {
                        document: &mut self.document,
                        found: self.checker.found(),
                        chosen: &mut self.chosen,
                        book: &self.book.1,
                        languages: &languages,
                        fonts,
                    };
                    details::show(ui, &mut work);
                }
            });
        CentralPanel::default()
            .frame(Frame::new().fill(p.field))
            .show(ui, |ui| {
                self.banner(ui);
                self.bar(ui, find);
                if self.document.now().is_empty() {
                    self.begin(ui);
                } else {
                    self.count(ui);
                    self.table(ui, &languages, &mut next);
                }
            });
        if next != before {
            self.chosen = next;
            ctx.request_repaint();
        }
        self.answer(&ctx);
        if self.follow() {
            ctx.request_repaint();
        }
    }

    /// Keeps [`Self::book`] and what is chosen in step with the document.
    fn follow(&mut self) -> bool {
        let revision = self.document.revision();
        if self.book.0 == revision {
            return false;
        }
        self.book = (revision, self.document.shared());
        let book = &self.book.1;
        let there = match &self.chosen {
            Chosen::Nothing => true,
            Chosen::Language(language) => book.table(language).is_some(),
            Chosen::Text(key) => {
                book.tables().any(|table| table.texts.contains_key(key))
                    || self.checker.found().undefined.contains_key(key)
            }
        };
        if !there {
            self.chosen = Chosen::Nothing;
        }
        true
    }

    /// Finds the rows of the table, and keeps the same texts selected.
    fn list(&mut self, languages: &[Language]) {
        let wanted = Wanted {
            revision: self.document.revision(),
            filter: self.view.filter,
            search: self.view.search.trim().to_owned(),
            languages: languages.to_vec(),
        };
        let old = self.listed.keys.clone();
        if self
            .listed
            .update(self.document.now(), wanted, self.checker.found())
        {
            let keys = &self.listed.keys;
            self.table
                .rows_moved(|row| keys.binary_search(old.get(row)?).ok());
        }
    }

    /// A project without any texts.
    fn begin(&mut self, ui: &mut Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(theme::space::L);
            ui.label("This game has no texts yet.");
            ui.label("They live in files of their own, one for each language, so that players read theirs.");
            ui.add_space(theme::space::S);
            if ui.add(Button::new("Choose the First Language")).clicked() {
                let search = String::new();
                self.ask(Question::Language { search });
            }
        });
    }

    fn table(&mut self, ui: &mut Ui, languages: &[Language], next: &mut Chosen) {
        let book = &self.book.1;
        let names: Vec<String> = (languages.iter())
            .map(|language| format!("{} ({language})", book.name(language)))
            .collect();
        let mut columns = vec![Column::new("Key", 190.0)];
        columns.extend(names.iter().map(|name| Column::new(name, 250.0)));
        // Hidden columns would leave the others with their widths.
        if self.table.widths.len() != columns.len() {
            self.table.widths.clear();
            self.table.columns.clear();
        }
        let rows = Rows {
            book,
            listed: &self.listed,
            languages,
            found: self.checker.found(),
        };
        let empty = match self.view.filter {
            Filter::All if self.view.search.is_empty() => "No texts yet",
            _ => "No text fits",
        };
        let out = Table::new("Texts", &columns)
            .editable()
            .empty_text(empty)
            .show(ui, &mut self.table, &rows);
        self.listens = out.response.has_focus();
        let at = |row: usize| self.listed.keys.get(row).cloned();
        if out.selection_changed
            && let Some(key) = self.table.cursor().and_then(at)
        {
            *next = Chosen::Text(key);
        }
        let change = out.change.and_then(|change| {
            let language = rows.language(change.column)?.clone();
            Some((at(change.row)?, language, change.text))
        });
        if let Some((key, language, text)) = change {
            self.document
                .edit("Text", |book| set_text(book, &key, &language, &text));
        }
    }

    /// What is wrong or was done, over the table.
    fn banner(&mut self, ui: &mut Ui) {
        self.document.banner(ui);
        let p = Palette::of(ui);
        let (text, color) = match (&self.document.problem, &self.told) {
            (Some(problem), _) => (problem, p.error),
            (None, Some(told)) => (told, p.text),
            _ => return,
        };
        let bar = Frame::new()
            .fill(p.bar)
            .inner_margin(Margin::symmetric(8, 4));
        let mut read = false;
        bar.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                read = ui.add(Button::icon_only(Icon::Close, "Got It")).clicked();
                ui.label(RichText::new(text).color(color));
            });
        });
        if read {
            self.document.problem = None;
            self.told = None;
        }
    }

    fn bar(&mut self, ui: &mut Ui, find: bool) {
        let p = Palette::of(ui);
        let bar = Frame::new()
            .fill(p.bar)
            .inner_margin(Margin::symmetric(4, 2));
        let mut asked = None;
        bar.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                let id = Id::unique("words search");
                let _ = TextField::new("Find")
                    .hint("Find key or text")
                    .icon(Icon::Search)
                    .width((ui.available_width() - BESIDE_SEARCH).clamp(130.0, 220.0))
                    .id(id)
                    .show(ui, &mut self.view.search);
                if find {
                    ui.memory_mut(|memory| memory.request_focus(id));
                }
                let names = Filter::ALL.map(|(name, _)| name);
                let now = Filter::ALL.iter().position(|(_, f)| *f == self.view.filter);
                let mut at = [now.unwrap_or(0)];
                let edit = choice(ui, "Show", &names, &mut at, 130.0).edit;
                if edit.value_changed() {
                    self.view.filter = Filter::ALL[at[0]].1;
                }
                let some = !self.document.now().is_empty();
                ui.add_enabled_ui(some, |ui| {
                    if ui.add(Button::new("Add Text").icon(Icon::Plus)).clicked() {
                        self.command("add_text");
                    }
                    if ui.add(Button::new("Export…")).clicked() {
                        asked = Some(Question::Export {
                            what: 0,
                            file: None,
                        });
                    }
                    if ui.add(Button::new("Import…")).clicked() {
                        let file = "translations/".to_owned();
                        asked = Some(Question::Import { file });
                    }
                });
            });
        });
        if let Some(question) = asked {
            self.ask(question);
        }
    }

    /// How many texts the table shows, below it.
    fn count(&self, ui: &mut Ui) {
        let count = self.listed.keys.len();
        let mut text = match count {
            1 => "1 text".to_owned(),
            _ => format!("{count} texts"),
        };
        if self.checker.is_busy() {
            text += "   ·   looking…";
        }
        status_line(ui, "count of texts", text);
    }

    // --- Questions ---------------------------------------------------------

    fn answer(&mut self, ctx: &Context) {
        let Some(mut question) = self.question.take() else {
            return;
        };
        let book = self.document.now();
        match question.show(ctx, &self.root, book, self.refused.as_deref()) {
            None => self.question = Some(question),
            Some(Err(())) => {}
            Some(Ok(decision)) => {
                if let Err(problem) = self.decide(decision) {
                    // What was typed stays, so that it can be put right.
                    self.refused = Some(problem);
                    self.question = Some(question);
                }
                ctx.request_repaint();
            }
        }
    }

    /// Like [`Document::edit`], but the dialog says what was wrong.
    fn change(
        &mut self,
        label: &str,
        change: impl FnOnce(&mut Book) -> Result<(), String>,
    ) -> Result<(), String> {
        match self.document.edit(label, change) {
            true => Ok(()),
            false => Err(self.document.problem.take().unwrap_or_default()),
        }
    }

    fn decide(&mut self, decision: Decision) -> Result<(), String> {
        match decision {
            Decision::Text { key, text } => {
                self.change("Add Text", |book| {
                    let source = book.source().clone();
                    let there = |table: &words::Table| table.texts.contains_key(&key);
                    if book.table(&source).is_some_and(there) {
                        return Err(format!("there is a text `{key}` already"));
                    }
                    set_text(book, &key, &source, &text)
                })?;
                // It shows whatever was looked for.
                self.view.search.clear();
                self.view.filter = Filter::All;
                self.list(&self.languages());
                if let Ok(row) = self.listed.keys.binary_search(&key) {
                    self.table.select(row);
                }
                self.chosen = Chosen::Text(key);
            }
            Decision::Language(language) => {
                self.change("Add Language", |book| {
                    book.add(words::Table::new(language.clone()))
                })?;
                self.chosen = Chosen::Language(language);
            }
            Decision::Export { file } => {
                let folder = file.parent().unwrap_or(&self.root);
                std::fs::create_dir_all(folder)
                    .map_err(|e| format!("{}: {e}", folder.display()))?;
                let game = self.root.file_name().unwrap_or_default().to_string_lossy();
                game_runtime::world::export_words(self.document.now(), &game, &file)?;
                self.told = Some(format!("Written: {}", file.display()));
            }
            Decision::Import { file } => {
                let mut received = Vec::new();
                self.change("Import", |book| {
                    received = game_runtime::world::import_words(book, &file)?;
                    Ok(())
                })?;
                self.told = Some(tell(&received));
            }
        }
        Ok(())
    }
}

/// What came of an import.
fn tell(received: &[(Language, Received)]) -> String {
    let mut lines = Vec::new();
    for (language, received) in received {
        lines.push(format!(
            "{language}: {} new or different, {} as they were, {} without a translation",
            received.changed, received.same, received.empty
        ));
        let problems = received.problems.iter().take(TOLD);
        lines.extend(problems.map(|problem| format!("{language}: {problem}")));
        let more = received.problems.len().saturating_sub(TOLD);
        if more > 0 {
            lines.push(format!("{language}: {more} more could not be taken"));
        }
    }
    lines.join("\n")
}
