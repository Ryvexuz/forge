//! Questions that have to be answered before something is made or brought in.

use std::path::{Path, PathBuf};

use studio_ui::controls::button::Button;
use studio_ui::controls::choice::choice;
use studio_ui::controls::dialog::{Answer, Dialog};
use studio_ui::controls::text::TextField;
use studio_ui::{Context, Palette, RichText, ScrollArea, Ui, theme};
use words::{Book, Language};

/// Languages in the list of the dialog.
const LISTED: f32 = 220.0;

pub enum Question {
    Text {
        key: String,
        text: String,
    },
    Language {
        search: String,
    },
    Export {
        /// The first one is all of them, then come the translations in their order.
        what: usize,
        /// None follows `what`.
        file: Option<String>,
    },
    Import {
        file: String,
    },
}

/// What to do.
pub enum Decision {
    Text { key: String, text: String },
    Language(Language),
    Export { file: PathBuf },
    Import { file: PathBuf },
}

fn explain(ui: &mut Ui, text: &str) {
    let p = Palette::of(ui);
    ui.label(RichText::new(text).color(p.text_weak));
    ui.add_space(theme::space::S);
}

fn complain(ui: &mut Ui, problem: Option<&str>) {
    let p = Palette::of(ui);
    if let Some(problem) = problem {
        ui.add_space(theme::space::S);
        ui.label(RichText::new(problem).color(p.error));
    }
}

fn labeled(ui: &mut Ui, name: &str, text: &mut String) {
    ui.label(name);
    let _ = TextField::new(name).show(ui, text);
}

/// `Err` closes the dialog without doing anything.
type Answered = Option<Result<Decision, ()>>;

fn answered(answer: Option<Answer>, decision: impl FnOnce() -> Option<Decision>) -> Answered {
    match answer? {
        Answer::Button(1) => decision().map(Ok),
        _ => Some(Err(())),
    }
}

impl Question {
    /// `root` is the folder of the project, where paths begin. `problem` is why the last answer
    /// did not work.
    pub fn show(
        &mut self,
        ctx: &Context,
        root: &Path,
        book: &Book,
        problem: Option<&str>,
    ) -> Answered {
        match self {
            Self::Text { key, text } => {
                let answer = Dialog::new("Add Text", &["Cancel", "Add"])
                    .main_enabled(!key.trim().is_empty())
                    .show(ctx, |ui| {
                        explain(
                            ui,
                            "Scripts and screens ask for a text by its key, such as door.locked.",
                        );
                        labeled(ui, "Key", key);
                        labeled(ui, &format!("Text in {}", book.source()), text);
                        complain(ui, problem);
                    });
                answered(answer, || {
                    let (key, text) = (key.trim().to_owned(), text.clone());
                    Some(Decision::Text { key, text })
                })
            }
            Self::Language { search } => {
                let mut picked = None;
                let typed = Language::new(search.trim()).ok();
                let title = match book.is_empty() {
                    true => "First Language",
                    false => "Add Language",
                };
                let answer = Dialog::new(title, &["Cancel", "Add"])
                    .main_enabled(typed.is_some())
                    .show(ctx, |ui| {
                        explain(ui, match book.is_empty() {
                            true => "The language that you write texts in. The others are translated from it.",
                            false => "By its name or its code. Regions have a code such as de-AT or pt-BR.",
                        });
                        labeled(ui, "Language", search);
                        picked = list(ui, book, search);
                        complain(ui, problem);
                    });
                match picked {
                    Some(language) => Some(Ok(Decision::Language(language))),
                    None => answered(answer, || typed.map(Decision::Language)),
                }
            }
            Self::Export { what, file } => {
                let languages = translations(book);
                let mut shown = file
                    .clone()
                    .unwrap_or_else(|| usual_file(&languages, *what));
                let there = root.join(shown.trim()).exists();
                let answer = Dialog::new("Export for Translators", &["Cancel", "Export"])
                    .main_enabled(!shown.trim().is_empty())
                    .show(ctx, |ui| {
                        explain(ui, "A PO file is for one language and for the programs of translators. A CSV file has all of them and is for spreadsheets.");
                        let mut names = vec!["All languages, CSV".to_owned()];
                        names.extend(languages.iter().map(|language| format!("{} ({language}), PO", book.name(language))));
                        let names: Vec<&str> = names.iter().map(String::as_str).collect();
                        let mut at = [*what];
                        let width = ui.available_width();
                        if choice(ui, "What", &names, &mut at, width).edit.value_changed() {
                            *what = at[0];
                            *file = None;
                            shown = usual_file(&languages, *what);
                        }
                        let before = shown.clone();
                        labeled(ui, "File", &mut shown);
                        if shown != before {
                            *file = Some(shown.clone());
                        }
                        if there {
                            explain(ui, "This file is there already and will be written anew.");
                        }
                        complain(ui, problem);
                    });
                answered(answer, || {
                    let file = root.join(shown.trim());
                    Some(Decision::Export { file })
                })
            }
            Self::Import { file } => {
                let answer = Dialog::new("Import Translations", &["Cancel", "Import"])
                    .main_enabled(!file.trim().is_empty())
                    .show(ctx, |ui| {
                        explain(ui, "A PO file with the name of its language, such as de.po, or a CSV file as it was exported. It is one step that can be undone.");
                        labeled(ui, "File", file);
                        complain(ui, problem);
                    });
                answered(answer, || {
                    let file = root.join(file.trim());
                    Some(Decision::Import { file })
                })
            }
        }
    }
}

fn translations(book: &Book) -> Vec<Language> {
    let mut languages = book.languages().into_iter().cloned();
    languages.next();
    languages.collect()
}

fn usual_file(languages: &[Language], what: usize) -> String {
    match what.checked_sub(1).and_then(|at| languages.get(at)) {
        Some(language) => format!("translations/{language}.po"),
        None => "translations/all.csv".to_owned(),
    }
}

/// Well-known languages that fit what was typed.
fn list(ui: &mut Ui, book: &Book, search: &str) -> Option<Language> {
    let search = search.trim().to_lowercase();
    let mut picked = None;
    ui.add_space(theme::space::S);
    ScrollArea::vertical()
        .id_salt("known languages")
        .max_height(LISTED)
        .show(ui, |ui| {
            for (code, name) in words::all_languages() {
                let fits = code.to_lowercase().starts_with(&search)
                    || name.to_lowercase().contains(&search);
                let language = Language::new(code).ok().filter(|_| fits);
                let Some(language) = language.filter(|l| book.table(l).is_none()) else {
                    continue;
                };
                if ui.add(Button::new(&format!("{name} ({code})"))).clicked() {
                    picked = Some(language);
                }
            }
        });
    picked
}
