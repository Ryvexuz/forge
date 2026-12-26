//! Find and replace in one script.

use std::ops::Range;

use regex::{Regex, RegexBuilder};
use studio_ui::controls::button::{Button, checkbox};
use studio_ui::controls::text::{TextField, select_all};
use studio_ui::{Icon, Id, Key, Palette, RichText, Ui};

use crate::document::{Caret, Document, Kind};
use crate::text::Edit;

const WIDTH: f32 = 220.0;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Wanted {
    pub text: String,
    /// Capital letters are other letters.
    pub exact: bool,
    pub words: bool,
    pub pattern: bool,
}

#[derive(Default)]
pub struct Find {
    pub open: bool,
    replaces: bool,
    pub wanted: Wanted,
    with: String,
    hits: Vec<Range<usize>>,
    /// The text and the question that `hits` are for.
    seen: Option<(u64, Wanted)>,
    regex: Option<Regex>,
    problem: Option<String>,
    focus: bool,
    /// What had the keyboard in the last frame. Escape takes it away before anybody can ask.
    had: Option<Id>,
}

/// What the bar wants the script to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asks {
    /// The view goes to the caret.
    Show,
    /// The keyboard goes back to the script.
    Leave,
}

impl Find {
    /// Opens the bar, with what is selected.
    pub fn start(&mut self, document: &Document, replaces: bool) {
        let caret = document.caret();
        let chosen = &document.text().as_str()[caret.range()];
        if !chosen.is_empty() && !chosen.contains('\n') {
            self.wanted.text = match self.wanted.pattern {
                true => regex::escape(chosen),
                false => chosen.to_owned(),
            };
        }
        self.open = true;
        self.had = None;
        self.replaces = replaces;
        self.focus = true;
    }

    pub fn hits(&self) -> &[Range<usize>] {
        if self.open { &self.hits } else { &[] }
    }

    /// Looks again if the text or the question changed.
    pub fn update(&mut self, document: &Document) {
        let now = (document.state(), self.wanted.clone());
        if !self.open || self.seen.as_ref() == Some(&now) {
            return;
        }
        self.hits.clear();
        (self.regex, self.problem) = match self.wanted.regex() {
            Ok(regex) => (regex, None),
            Err(problem) => (None, Some(problem)),
        };
        if let Some(regex) = &self.regex {
            let hits = regex.find_iter(document.text().as_str());
            let hits = hits.map(|hit| hit.range()).filter(|hit| !hit.is_empty());
            self.hits.extend(hits);
        }
        self.seen = Some(now);
    }

    /// Selects the next place after the caret, or before it, and goes on at the other end.
    pub fn step(&mut self, document: &mut Document, forward: bool) -> bool {
        self.update(document);
        let caret = document.caret().range();
        let hit = if forward {
            let next = self.hits.partition_point(|hit| hit.start < caret.end);
            let same = self.hits.get(next).is_some_and(|hit| *hit == caret);
            self.hits
                .get(next + usize::from(same))
                .or(self.hits.first())
        } else {
            let next = self.hits.partition_point(|hit| hit.start < caret.start);
            let before = next.checked_sub(1).and_then(|at| self.hits.get(at));
            before.or(self.hits.last())
        };
        let Some(hit) = hit else {
            return false;
        };
        document.set_caret(Caret::new(hit.start, hit.end));
        true
    }

    fn edit(&self, document: &Document, hit: &Range<usize>) -> Edit {
        let mut new = String::new();
        let text = document.text().as_str();
        let found = (self.regex.as_ref()).filter(|_| self.wanted.pattern);
        match found.and_then(|regex| regex.captures_at(text, hit.start)) {
            Some(parts) => parts.expand(&self.with, &mut new),
            None => new.push_str(&self.with),
        }
        Edit::new(hit.clone(), new)
    }

    /// Replaces what is selected, if it is a hit, and goes to the next one.
    pub fn replace(&mut self, document: &mut Document, now: f64) {
        self.update(document);
        let caret = document.caret().range();
        if let Some(hit) = self.hits.iter().find(|hit| **hit == caret) {
            let edit = self.edit(document, hit);
            let after = Caret::at(edit.range.start + edit.text.len());
            document.change("Replace", (Kind::Whole, now), vec![edit], Some(vec![after]));
        }
        self.step(document, true);
    }

    pub fn replace_all(&mut self, document: &mut Document, now: f64) {
        self.update(document);
        let edits = self.hits.iter().map(|hit| self.edit(document, hit));
        let edits = edits.collect();
        document.change("Replace All", (Kind::Whole, now), edits, None);
    }

    pub fn show(&mut self, ui: &mut Ui, id: Id, document: &mut Document) -> Option<Asks> {
        let mut asks = None;
        let now = ui.input(|input| input.time);
        let (query, with) = (id.with("find"), id.with("replace"));
        // Before the fields take them.
        let now_on = ui.memory(|memory| memory.focused());
        let focus = now_on.or(self.had);
        self.had = now_on;
        let here = focus == Some(query) || focus == Some(with);
        let key = |key| here && ui.input(|input| input.key_pressed(key));
        let (enter, leave) = (key(Key::Enter), key(Key::Escape));
        let back = ui.input(|input| input.modifiers.shift);
        // Escape would bring back what was there before.
        let kept = (self.wanted.text.clone(), self.with.clone());
        ui.horizontal(|ui| {
            let field = TextField::new("Find")
                .icon(Icon::Search)
                .width(WIDTH)
                .id(query);
            let shown = field
                .invalid(self.problem.as_deref())
                .code()
                .show(ui, &mut self.wanted.text);
            if std::mem::take(&mut self.focus) {
                shown.response.request_focus();
                select_all(ui, query, &self.wanted.text);
            }
            if shown.edit.live {
                // The first place from where the caret is.
                let start = document.caret().range().start;
                document.set_caret(Caret::at(start));
                self.step(document, true);
                asks = Some(Asks::Show);
            }
            let previous = Button::icon_only(Icon::ChevronUp, "Previous place");
            let next = Button::icon_only(Icon::ChevronDown, "Next place");
            let up = ui.add(previous).clicked();
            let down = ui.add(next).clicked();
            let typed = enter && focus == Some(query);
            if up || down || typed {
                self.step(document, down || (typed && !back));
                asks = Some(Asks::Show);
                if typed {
                    shown.response.request_focus();
                }
            }
            for (name, value) in [
                ("Match case", &mut self.wanted.exact),
                ("Whole words", &mut self.wanted.words),
                ("Pattern", &mut self.wanted.pattern),
            ] {
                let _ = checkbox(ui, name, std::slice::from_mut(value));
            }
            self.update(document);
            let caret = document.caret().range();
            let at = self.hits.iter().position(|hit| *hit == caret);
            let text = match (at, self.hits.len()) {
                (_, 0) if self.wanted.text.is_empty() => String::new(),
                (_, 0) => "Nothing found".to_owned(),
                (Some(at), all) => format!("{} of {all}", at + 1),
                (None, 1) => "1 place".to_owned(),
                (None, all) => format!("{all} places"),
            };
            ui.label(RichText::new(text).color(Palette::of(ui).text_weak));
            if ui
                .add(Button::icon_only(Icon::Close, "Close find"))
                .clicked()
            {
                self.open = false;
                asks = Some(Asks::Leave);
            }
        });
        if self.replaces && self.open {
            ui.horizontal(|ui| {
                let field = TextField::new("Replace with").hint("Replace with");
                let shown = field.width(WIDTH).id(with).code().show(ui, &mut self.with);
                let any = !self.hits.is_empty();
                let one = ui.add_enabled(any, Button::new("Replace")).clicked();
                let all = ui.add_enabled(any, Button::new("Replace All")).clicked();
                let typed = enter && focus == Some(with);
                if one || typed {
                    self.replace(document, now);
                    asks = Some(Asks::Show);
                    if typed {
                        shown.response.request_focus();
                    }
                } else if all {
                    self.replace_all(document, now);
                    asks = Some(Asks::Show);
                }
            });
        }
        if leave {
            (self.wanted.text, self.with) = kept;
            self.open = false;
            asks = Some(Asks::Leave);
        }
        asks
    }
}

impl Wanted {
    pub fn regex(&self) -> Result<Option<Regex>, String> {
        if self.text.is_empty() {
            return Ok(None);
        }
        let mut pattern = match self.pattern {
            true => self.text.clone(),
            false => regex::escape(&self.text),
        };
        if self.words {
            pattern = format!(r"\b(?:{pattern})\b");
        }
        let built = RegexBuilder::new(&pattern)
            .case_insensitive(!self.exact)
            .multi_line(true)
            .build();
        built.map(Some).map_err(|_| "This is no pattern".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::document::written;

    fn find(text: &str) -> Find {
        Find {
            open: true,
            wanted: Wanted {
                text: text.to_owned(),
                ..Wanted::default()
            },
            ..Find::default()
        }
    }

    #[test]
    fn places_go_round() {
        let mut document = written("Ab ab abc");
        let mut finds = find("ab");
        let mut starts = Vec::new();
        for forward in [true, true, true, true, false] {
            assert!(finds.step(&mut document, forward));
            starts.push(document.caret().range().start);
        }
        assert_eq!(starts, [0, 3, 6, 0, 6]);
        finds.wanted.words = true;
        finds.update(&document);
        assert_eq!(finds.hits().len(), 2);
        finds.wanted.exact = true;
        finds.update(&document);
        assert_eq!(finds.hits(), std::slice::from_ref(&(3..5)));
        assert!(!find("(").step(&mut written("a"), true), "not a pattern");
    }

    #[test]
    fn patterns_replace_with_what_they_found() {
        let mut document = written("a.x = 1\nb.x = 2\n");
        let mut finds = find(r"^(\w)\.x");
        finds.wanted.pattern = true;
        finds.with = "$1.y".to_owned();
        finds.step(&mut document, true);
        document.set_caret(Caret::new(0, 3));
        finds.replace(&mut document, 0.0);
        assert_eq!(document.text().as_str(), "a.y = 1\nb.x = 2\n");
        assert_eq!(document.caret(), Caret::new(8, 11));
        finds.replace_all(&mut document, 0.0);
        assert_eq!(document.text().as_str(), "a.y = 1\nb.y = 2\n");
        document.undo();
        assert_eq!(document.text().as_str(), "a.y = 1\nb.x = 2\n");
        finds.wanted.text = "(".to_owned();
        finds.update(&document);
        assert!(finds.problem.is_some());
    }
}
