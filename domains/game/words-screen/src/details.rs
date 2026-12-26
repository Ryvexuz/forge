//! Everything about the text or the language that is chosen.

use std::sync::Arc;

use studio_ui::controls::button::Button;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::{AssetSpec, PropertyGrid, section_heading};
use studio_ui::controls::text::TextField;
use studio_ui::{Icon, Id, Palette, RichText, ScrollArea, Ui, theme};
use words::{Book, Language, Message, Reader, Trouble};

use crate::checker::Found;
use crate::document::Document;
use crate::{Chosen, accept, set_text};

/// Places in the game that are listed.
const PLACES: usize = 6;
/// Ways that a text can look with other values.
const EXAMPLES: usize = 6;

pub struct Work<'a> {
    pub document: &'a mut Document,
    pub found: &'a Found,
    pub chosen: &'a mut Chosen,
    /// The same as in the document, for reading texts.
    pub book: &'a Arc<Book>,
    /// The languages that have a column.
    pub languages: &'a [Language],
    pub fonts: &'a [String],
}

fn note(ui: &mut Ui, text: &str) {
    let weak = Palette::of(ui).text_weak;
    ui.label(RichText::new(text).color(weak));
}

pub fn show(ui: &mut Ui, work: &mut Work<'_>) {
    ScrollArea::vertical()
        .id_salt("words details")
        .auto_shrink([false, false])
        .show(ui, |ui| match work.chosen.clone() {
            Chosen::Nothing => {
                note(
                    ui,
                    "Choose a text or a language to see everything about it.",
                );
            }
            Chosen::Text(key) => text(ui, work, &key),
            Chosen::Language(language) => of_language(ui, work, &language),
        });
}

// --- A text ----------------------------------------------------------------

fn text(ui: &mut Ui, work: &mut Work<'_>, key: &str) {
    let source = work.book.source().clone();
    let entry = work.book.table(&source).and_then(|t| t.texts.get(key));
    let Some(entry) = entry.cloned() else {
        if let Some(place) = work.found.undefined.get(key) {
            note(
                ui,
                &format!("{place} asks for `{key}`, and there is no text for it yet."),
            );
        } else {
            note(
                ui,
                "The source does not have this text, so nothing shows it.",
            );
        }
        one_language(ui, work, key, &source);
        return;
    };
    PropertyGrid::new("Text").show(ui, |rows| {
        let mut to = String::new();
        let before = work.document.revision();
        work.document.whole_text(rows, "Key", key, |book, new| {
            book.rename(key, &new)?;
            to = new;
            Ok(())
        });
        if work.document.revision() != before {
            *work.chosen = Chosen::Text(to);
        }
        let set = |book: &mut Book, change: &dyn Fn(&mut words::Entry)| {
            let table = book.table_mut(&source);
            if let Some(entry) = table.and_then(|table| table.texts.get_mut(key)) {
                change(entry);
            }
        };
        let document = &mut *work.document;
        document.whole_text(rows, "Note", &entry.note, |book, note| {
            set(book, &|entry| entry.note.clone_from(&note));
            Ok(())
        });
        let spec = NumberSpec::whole().range(0.0, 10_000.0);
        let most = f64::from(entry.most);
        document.number(rows, "Most letters", spec, Some(0.0), most, |book, most| {
            set(book, &|entry| entry.most = most as u32);
        });
    });
    let places = work.found.places(key);
    let used = match (places, &work.found.blind) {
        (_, Some(problem)) => format!("Nobody knows where it is used: {problem}"),
        ([], None) => "Nothing in the game seems to ask for it.".to_owned(),
        (places, None) => {
            let more = places.len().saturating_sub(PLACES);
            let mut text = format!("Used in {}", places[..places.len() - more].join(", "));
            if more > 0 {
                text += &format!(" and {more} more");
            }
            text
        }
    };
    note(ui, &used);
    for language in work.languages {
        one_language(ui, work, key, language);
    }
}

fn one_language(ui: &mut Ui, work: &mut Work<'_>, key: &str, language: &Language) {
    let name = format!("{} ({language})", work.book.name(language));
    ui.add_space(theme::space::S);
    let folded = Id::unique(("words folded", language.as_str()));
    let open = ui.data(|data| data.get_temp(folded)).unwrap_or(true);
    let now = section_heading(ui, &name, open);
    ui.data_mut(|data| data.insert_temp(folded, now));
    if !now {
        return;
    }
    let entry = (work.book.table(language)).and_then(|table| table.texts.get(key));
    let mut text = entry.map_or(String::new(), |entry| entry.text.clone());
    let wrong = Message::read(&text).err();
    let outcome = TextField::new(&format!("Text in {language}"))
        .id(Id::unique(("words text", key, language.as_str())))
        .lines(2)
        .invalid(wrong.as_deref())
        .show(ui, &mut text);
    work.document.apply("Text", outcome.edit, |book| {
        set_text(book, key, language, &text)
    });
    let p = Palette::of(ui);
    let mut outdated = false;
    for trouble in work.found.troubles(language, key) {
        let color = if trouble.is_error() {
            p.error
        } else {
            p.warning
        };
        let shown = match trouble {
            Trouble::Outdated { was } => {
                outdated = true;
                format!("Translated when the source said: {was}")
            }
            Trouble::Missing => "Not translated yet".to_owned(),
            other => sentence(&other.to_string()),
        };
        ui.label(RichText::new(shown).color(color));
    }
    if outdated {
        let button = Button::new("Still Right");
        let button = ui.push_id(("still right", language.as_str()), |ui| ui.add(button));
        if button.inner.clicked() {
            work.document.edit("Still Right", |book| {
                accept(book, key, language);
                Ok(())
            });
        }
    }
    let message = entry.filter(|entry| !entry.text.is_empty());
    let message = message.and_then(|entry| Message::read(&entry.text).ok());
    if let Some(message) = message.filter(|message| !message.values().is_empty()) {
        let reader = Reader::new(work.book.clone(), Some(language.clone()));
        let mut shown: Vec<String> = Vec::new();
        for values in message.examples(language, EXAMPLES) {
            let text = reader.get(key, &values);
            if !shown.contains(&text) {
                shown.push(text);
            }
        }
        note(ui, &format!("For example: {}", shown.join("  ·  ")));
    }
}

/// With a large first letter.
fn sentence(text: &str) -> String {
    let mut letters = text.chars();
    let first = letters.next().map(char::to_uppercase);
    first.into_iter().flatten().chain(letters).collect()
}

// --- A language --------------------------------------------------------------

fn of_language(ui: &mut Ui, work: &mut Work<'_>, language: &Language) {
    let Some(table) = work.book.table(language) else {
        return;
    };
    let is_source = language == work.book.source();
    PropertyGrid::new("Language").show(ui, |rows| {
        let own = language.own_name().to_owned();
        let name = table.name.clone().unwrap_or_else(|| own.clone());
        let document = &mut *work.document;
        document.whole_text(rows, "Name", &name, |book, name| {
            if let Some(table) = book.table_mut(language) {
                // Without one, the language has the name that its speakers use.
                table.name = Some(name).filter(|name| !name.is_empty() && *name != own);
            }
            Ok(())
        });
        if !is_source {
            let others: Vec<String> = (work.book.languages().into_iter())
                .filter(|other| *other != language)
                .map(ToString::to_string)
                .collect();
            let usual = language
                .parent()
                .filter(|near| work.book.table(near).is_some());
            let usual = usual.unwrap_or_else(|| work.book.source().clone());
            let usual = format!("As usual ({usual})");
            let now = table.falls_back_to.as_ref().map(Language::as_str);
            document.named(
                rows,
                "Missing from",
                &others,
                Some(&usual),
                now,
                |book, to| {
                    if let Some(table) = book.table_mut(language) {
                        table.falls_back_to = to.and_then(|to| Language::new(&to).ok());
                    }
                },
            );
        }
        let available: Vec<&str> = work.fonts.iter().map(String::as_str).collect();
        let spec = AssetSpec {
            kind: "font",
            icon: Icon::Letter,
            available: &available,
        };
        // One more, for the next font.
        for at in 0..=table.fonts.len() {
            let name = format!("Font {}", at + 1);
            let now = table.fonts.get(at).map(String::as_str);
            document.file(rows, &name, spec, now, |book, to| {
                let Some(table) = book.table_mut(language) else {
                    return Ok(());
                };
                match to {
                    Some(font) if at < table.fonts.len() => table.fonts[at] = font,
                    Some(font) => table.fonts.push(font),
                    None if at < table.fonts.len() => {
                        table.fonts.remove(at);
                    }
                    None => {}
                }
                Ok(())
            });
        }
    });
    let nothing = Default::default();
    let found = work.found.languages.get(language).unwrap_or(&nothing);
    let texts = table.texts.len();
    let text = match is_source {
        true => format!("{texts} texts. The others are translated from this language."),
        false => format!(
            "{texts} texts, {} missing, {} outdated, {} broken",
            found.missing, found.outdated, found.wrong
        ),
    };
    note(ui, &text);
    if !is_source || work.book.languages().len() == 1 {
        ui.add_space(theme::space::S);
        let button = Button::new("Remove Language").icon(Icon::Trash);
        if ui.add(button).clicked() {
            let done = work
                .document
                .edit("Remove Language", |book| book.remove(language));
            if done {
                *work.chosen = Chosen::Nothing;
            }
        }
    }
}
