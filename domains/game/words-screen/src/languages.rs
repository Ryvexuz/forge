//! The languages of the game: how far each is, and which ones have a column.

use studio_ui::controls::button::Button;
use studio_ui::controls::parts::{heading, line};
use studio_ui::{Icon, ScrollArea, Ui};
use words::Language;

use crate::checker::Found;
use crate::document::Document;
use crate::{Chosen, View};

/// `true` if somebody wants another language.
pub fn show(
    ui: &mut Ui,
    document: &Document,
    found: &Found,
    view: &mut View,
    chosen: &mut Chosen,
) -> bool {
    let book = document.now();
    let mut add = false;
    ui.spacing_mut().item_spacing.y = 1.0;
    ScrollArea::vertical()
        .id_salt("languages")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let (open, button) = heading(ui, "Languages", "Add Language");
            add = button.clicked();
            for language in book.languages().into_iter().filter(|_| open) {
                let is_source = language == book.source();
                let tail = match is_source {
                    true => "source".to_owned(),
                    false => share(document, found, language),
                };
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    eye(ui, view, language, is_source);
                    let on = *chosen == Chosen::Language(language.clone());
                    let name = format!("{} ({language})", book.name(language));
                    let response = line(ui, Icon::Letter, "Language", &name, &tail, on);
                    if response.clicked() {
                        response.request_focus();
                        *chosen = Chosen::Language(language.clone());
                    }
                });
            }
        });
    add
}

/// The share of the texts that a language needs and has, as the check counts them.
fn share(document: &Document, found: &Found, language: &Language) -> String {
    let book = document.now();
    let all = book
        .table(book.source())
        .map_or(0, |table| table.texts.len());
    let missing = (found.languages.get(language)).map_or(0, |findings| findings.missing);
    if all == 0 {
        return String::new();
    }
    // Rounded down, so that 100 % means all of them.
    format!("{} %", all.saturating_sub(missing) * 100 / all)
}

fn eye(ui: &mut Ui, view: &mut View, language: &Language, is_source: bool) {
    let hidden = view.hidden.contains(language) && !is_source;
    let (icon, what) = match hidden {
        true => (Icon::Hidden, format!("Show {language}")),
        false => (Icon::Visible, format!("Hide {language}")),
    };
    // Translations without what they are made from would be of little use.
    let button = Button::icon_only(icon, &what);
    if ui.add_enabled(!is_source, button).clicked() && !view.hidden.remove(language) {
        view.hidden.insert(language.clone());
    }
}
