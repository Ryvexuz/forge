//! A script that is being written: its text, the carets in it, and the steps to undo.

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use foundation::json::JsonValue;
use studio_ui::Context;
use studio_ui::document::{Contents, next_step};

use crate::text::{Edit, Text, follow};

/// Seconds between looks at whether another program changed the file.
const LOOK: f64 = 1.0;
/// Seconds without a key after which typing is a new step.
const PAUSE: f64 = 1.5;
/// More steps are not kept. The oldest go first.
const MOST_STEPS: usize = 5000;
/// As [`crate::Scripts`] and the level read them.
const MOST_BYTES: u64 = 1 << 20;

/// Where something is typed, and what is selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caret {
    /// Where the selection began.
    pub anchor: usize,
    pub head: usize,
    /// The column that going up and down returns to, in characters.
    pub column: Option<usize>,
}

impl Caret {
    pub fn at(at: usize) -> Self {
        Self::new(at, at)
    }

    pub fn new(anchor: usize, head: usize) -> Self {
        Self {
            anchor,
            head,
            column: None,
        }
    }

    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

/// Which changes belong to one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Never together with others.
    Whole,
    Typing,
    Erasing,
}

#[derive(Debug)]
struct Step {
    label: &'static str,
    /// What was done, in this order: new texts in place of old ones, each list from the start of
    /// the text to its end.
    changes: Vec<(Vec<Edit>, Vec<Edit>)>,
    before: (u64, Vec<Caret>),
    after: (u64, Vec<Caret>),
}

/// The lines that a change touched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Touched {
    pub first: usize,
    /// How many there were, and how many there are now.
    pub old: usize,
    pub new: usize,
}

pub struct Document {
    path: String,
    file: PathBuf,
    text: Text,
    /// The file ends its lines with `\r\n`.
    returns: bool,
    /// In the order of the text, and never into each other. There is always one.
    carets: Vec<Caret>,
    /// The one that was set last. The view follows it.
    main: usize,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// What could be done again before the step that led to this state.
    before: (u64, Vec<Step>),
    /// What the last step may still take in, and when that was.
    open: Option<(Kind, f64)>,
    /// Every text has a number, and gets it back when steps are undone.
    state: u64,
    states: u64,
    saved: u64,
    /// What was in the file when it was last read or written.
    there: String,
    /// Another program changed the file, and here are changes, too.
    changed: bool,
    looked: f64,
    /// What to colour again, and what has to move. `None` for all of it.
    touched: Vec<(Option<Touched>, Vec<Edit>)>,
}

fn read(file: &Path, path: &str) -> Result<String, String> {
    let fail = |e: std::io::Error| format!("`{path}` cannot be read: {e}");
    if fs::metadata(file).map_err(fail)?.len() > MOST_BYTES {
        return Err(format!(
            "`{path}` is larger than a megabyte, which no script may be"
        ));
    }
    let bytes = fs::read(file).map_err(fail)?;
    String::from_utf8(bytes).map_err(|_| format!("`{path}` is not text in UTF-8"))
}

/// One text for every way to end lines.
pub fn plain(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

impl Document {
    pub fn open(root: &Path, path: &str) -> Result<Self, String> {
        let file = root.join(path);
        let there = read(&file, path)?;
        Ok(Self {
            path: path.to_owned(),
            file,
            text: Text::new(plain(&there)),
            returns: there.contains("\r\n"),
            carets: vec![Caret::at(0)],
            main: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            before: (0, Vec::new()),
            open: None,
            state: 0,
            states: 0,
            saved: 0,
            there,
            changed: false,
            looked: f64::NEG_INFINITY,
            touched: vec![(None, Vec::new())],
        })
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn text(&self) -> &Text {
        &self.text
    }

    /// Another number for every text.
    pub fn state(&self) -> u64 {
        self.state
    }

    pub fn is_dirty(&self) -> bool {
        self.state != self.saved
    }

    /// What the file says, as far as it is known here. The number is another one for every such text
    /// and every text here.
    pub fn in_file(&self) -> (String, (u64, u64)) {
        (plain(&self.there), self.versions())
    }

    pub fn versions(&self) -> (u64, u64) {
        (self.state, self.saved)
    }

    pub fn take_touched(&mut self) -> Vec<(Option<Touched>, Vec<Edit>)> {
        std::mem::take(&mut self.touched)
    }

    // --- Carets ------------------------------------------------------------

    pub fn carets(&self) -> &[Caret] {
        &self.carets
    }

    pub fn caret(&self) -> Caret {
        self.carets[self.main]
    }

    /// Sets the carets, the main one at `main`. Those that touch become one.
    pub fn set_carets(&mut self, carets: Vec<Caret>, main: usize) {
        self.open = None;
        self.put_carets(carets, main);
    }

    pub fn set_caret(&mut self, caret: Caret) {
        self.set_carets(vec![caret], 0);
    }

    fn put_carets(&mut self, carets: Vec<Caret>, main: usize) {
        let end = self.text.len();
        let mut all: Vec<(Caret, bool)> = carets
            .into_iter()
            .enumerate()
            .map(|(at, caret)| {
                let caret = Caret {
                    anchor: self.text.floor(caret.anchor.min(end)),
                    head: self.text.floor(caret.head.min(end)),
                    column: caret.column,
                };
                (caret, at == main)
            })
            .collect();
        all.sort_by_key(|(caret, _)| caret.range().start);
        let mut kept: Vec<(Caret, bool)> = Vec::with_capacity(all.len());
        for (caret, main) in all {
            let range = caret.range();
            if let Some((last, was)) = kept.last_mut() {
                let old = last.range();
                let empty = range.is_empty() || old.is_empty();
                if range.start < old.end || (empty && range.start == old.end) {
                    let (start, stop) = (old.start.min(range.start), old.end.max(range.end));
                    let forward = if range.is_empty() {
                        last.head >= last.anchor
                    } else {
                        caret.head >= caret.anchor
                    };
                    let column = caret.column;
                    *last = if forward {
                        Caret::new(start, stop)
                    } else {
                        Caret::new(stop, start)
                    };
                    last.column = column;
                    *was |= main;
                    continue;
                }
            }
            kept.push((caret, main));
        }
        self.main = kept.iter().position(|(_, main)| *main).unwrap_or(0);
        self.carets = kept.into_iter().map(|(caret, _)| caret).collect();
    }

    // --- Steps -------------------------------------------------------------

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|step| step.label)
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|step| step.label)
    }

    fn write(&mut self, edits: &[Edit]) -> Vec<Edit> {
        let (Some(first), Some(last)) = (edits.first(), edits.last()) else {
            return Vec::new();
        };
        let old_lines = self.text.lines();
        let from = self.text.line_of(first.range.start);
        let old = self.text.line_of(last.range.end) + 1 - from;
        let gone: Vec<String> = (edits.iter())
            .map(|edit| self.text.as_str()[edit.range.clone()].to_owned())
            .collect();
        let new = self.text.apply(edits);
        let touched = Touched {
            first: from,
            old,
            new: old + self.text.lines() - old_lines,
        };
        self.touched.push((Some(touched), edits.to_vec()));
        let back = new.into_iter().zip(gone);
        back.map(|(range, text)| Edit { range, text }).collect()
    }

    /// Changes the text. `edits` are for the text as it is, in order, and do not touch each other.
    /// Without `carets`, those that are there stay with their text.
    pub fn change(
        &mut self,
        label: &'static str,
        (kind, now): (Kind, f64),
        edits: Vec<Edit>,
        carets: Option<Vec<Caret>>,
    ) {
        if edits.is_empty() {
            return;
        }
        let before = (self.state, self.carets.clone());
        let back = self.write(&edits);
        let carets = carets.unwrap_or_else(|| {
            let moved = self
                .carets
                .iter()
                .map(|caret| Caret::new(follow(&edits, caret.anchor), follow(&edits, caret.head)));
            moved.collect()
        });
        let main = self.main.min(carets.len().saturating_sub(1));
        self.put_carets(carets, main);
        self.states = next_step();
        self.state = self.states;
        let undone = std::mem::take(&mut self.redo);
        if !undone.is_empty() {
            self.before = (self.state, undone);
        }
        let after = (self.state, self.carets.clone());
        let goes_on = self
            .open
            .is_some_and(|(open, then)| open == kind && kind != Kind::Whole && now - then < PAUSE);
        match self.undo.last_mut() {
            // What is saved has to stay a state of its own.
            Some(last) if goes_on && before.0 != self.saved => {
                last.changes.push((edits, back));
                last.after = after;
            }
            _ => {
                if self.undo.len() == MOST_STEPS {
                    self.undo.remove(0);
                }
                self.undo.push(Step {
                    label,
                    changes: vec![(edits, back)],
                    before,
                    after,
                });
            }
        }
        self.open = Some((kind, now));
    }

    /// The next change is a step of its own.
    pub fn close_step(&mut self) {
        self.open = None;
    }

    pub fn undo(&mut self) {
        let Some(step) = self.undo.pop() else {
            return;
        };
        self.open = None;
        for (_, back) in step.changes.iter().rev() {
            self.write(back);
        }
        self.state = step.before.0;
        let carets = step.before.1.clone();
        self.put_carets(carets, 0);
        self.redo.push(step);
    }

    pub fn redo(&mut self) {
        let Some(step) = self.redo.pop() else {
            return;
        };
        self.open = None;
        for (edits, _) in &step.changes {
            self.write(edits);
        }
        self.state = step.after.0;
        let carets = step.after.1.clone();
        self.put_carets(carets, 0);
        self.undo.push(step);
    }

    /// Lets it say something else, as one step. Only what differs changes, so that the carets stay
    /// where they are.
    pub fn put(&mut self, label: &'static str, text: &str) {
        let (old, new) = (self.text.as_str().as_bytes(), text.as_bytes());
        let same = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let start = self.text.floor(same).min(text.floor_char_boundary(same));
        let rest = old[start..].iter().rev().zip(new[start..].iter().rev());
        let mut end = rest.take_while(|(a, b)| a == b).count();
        while !self.text.as_str().is_char_boundary(old.len() - end) {
            end -= 1;
        }
        let range = start..old.len() - end;
        let edit = Edit::new(range, &text[start..new.len() - end]);
        if !edit.range.is_empty() || !edit.text.is_empty() {
            self.change(label, (Kind::Whole, 0.0), vec![edit], None);
        }
    }

    // --- The file ----------------------------------------------------------

    /// Writes the script, in place of what is in the file now.
    pub fn save(&mut self) -> Result<(), String> {
        let text = match self.returns {
            true => self.text.as_str().replace('\n', "\r\n"),
            false => self.text.as_str().to_owned(),
        };
        if text.len() as u64 > MOST_BYTES {
            return Err("A script may not be larger than a megabyte".to_owned());
        }
        studio_ui::document::write(&self.file, &text)?;
        self.there = text;
        self.saved = self.state;
        self.changed = false;
        self.open = None;
        Ok(())
    }

    /// Reads the file again. That is a step that can be undone.
    pub fn reload(&mut self) -> Result<(), String> {
        let there = read(&self.file, &self.path)?;
        let text = plain(&there);
        self.returns = there.contains("\r\n");
        self.put("Read Again", &text);
        self.there = there;
        self.saved = self.state;
        self.changed = false;
        Ok(())
    }

    /// Looks at the file now and then. What another program wrote is taken over if nothing here
    /// would be lost.
    pub fn watch(&mut self, ctx: &Context) {
        let time = ctx.input(|input| input.time);
        if time - self.looked <= LOOK {
            return;
        }
        self.looked = time;
        let differs = fs::read(&self.file).is_ok_and(|now| now != self.there.as_bytes());
        self.changed = differs && (self.is_dirty() || self.reload().is_err());
    }

    /// Looks at the file again in the next frame.
    pub fn look_again(&mut self) {
        self.looked = f64::NEG_INFINITY;
    }

    /// Another program changed the file, and somebody has to say what counts.
    pub fn is_contested(&self) -> bool {
        self.changed
    }
}

#[cfg(test)]
pub(crate) fn written(text: &str) -> Document {
    static LAST: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let id = LAST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = format!("forge-script-document-{}-{id}.luau", std::process::id());
    let folder = std::env::temp_dir();
    fs::write(folder.join(&name), text).unwrap();
    let document = Document::open(&folder, &name);
    fs::remove_file(folder.join(name)).unwrap();
    document.unwrap()
}

impl Contents for Document {
    fn values(&self) -> Result<JsonValue, String> {
        Ok(JsonValue::String(self.text.as_str().to_owned()))
    }

    fn set_values(&mut self, _: &str, _: u64, values: &JsonValue) -> Result<(), String> {
        let text = values.as_str().ok_or("a script is a text")?;
        if text.len() as u64 > MOST_BYTES {
            return Err("a script may not be larger than a megabyte".to_owned());
        }
        self.put("Change Script", &plain(text));
        Ok(())
    }

    fn new_step(&mut self) -> u64 {
        0
    }

    fn mark(&self) -> u64 {
        self.states
    }

    fn back_to(&mut self, mark: u64) {
        while self.undo.last().is_some_and(|step| step.after.0 > mark) {
            self.undo();
        }
        self.redo.retain(|step| step.after.0 <= mark);
        if self.before.0 > mark {
            self.redo = std::mem::take(&mut self.before.1);
        }
    }

    fn last_step(&self) -> Option<u64> {
        self.undo.last().map(|step| step.after.0)
    }

    fn undone_step(&self) -> Option<u64> {
        self.redo.last().map(|step| step.after.0)
    }

    fn follow(&mut self) -> Result<(), String> {
        let differs = |now: Vec<u8>| now != self.there.as_bytes();
        match !self.is_dirty() && fs::read(&self.file).is_ok_and(differs) {
            true => self.reload(),
            false => Ok(()),
        }
    }

    fn describe(&self) -> String {
        "A script is one text, in Luau. `content.read` gives it and `content.put` replaces it."
            .to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn insert(document: &mut Document, at: usize, text: &str, now: f64) {
        let edits = vec![Edit::new(at..at, text)];
        let caret = vec![Caret::at(at + text.len())];
        document.change("Type", (Kind::Typing, now), edits, Some(caret));
    }

    #[test]
    fn typing_is_one_step_until_a_pause() {
        let mut document = written("ab");
        insert(&mut document, 1, "x", 1.0);
        insert(&mut document, 2, "y", 1.2);
        insert(&mut document, 3, "z", 9.0);
        assert_eq!(document.text().as_str(), "axyzb");
        document.undo();
        assert_eq!(document.text().as_str(), "axyb");
        assert_eq!(document.caret(), Caret::at(3));
        document.undo();
        assert_eq!(document.text().as_str(), "ab");
        assert!(!document.is_dirty());
        document.redo();
        document.redo();
        assert_eq!(document.text().as_str(), "axyzb");
        assert!(document.is_dirty());
        assert_eq!(document.redo_label(), None);
    }

    #[test]
    fn carets_that_meet_become_one() {
        let mut document = written("one two three");
        document.set_carets(vec![Caret::new(8, 4), Caret::at(4), Caret::new(6, 13)], 2);
        assert_eq!(document.carets(), [Caret::new(4, 13)]);
        document.set_carets(vec![Caret::new(0, 3), Caret::new(3, 5), Caret::at(99)], 2);
        assert_eq!(
            document.carets().len(),
            3,
            "selections may lie side by side"
        );
        assert_eq!(document.caret(), Caret::at(13));
    }

    #[test]
    fn files_keep_the_way_their_lines_end() {
        let folder = std::env::temp_dir().join(format!("forge-script-ends-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join("a.luau");
        fs::write(&file, "one\r\ntwo\r\n").unwrap();
        let mut document = Document::open(&folder, "a.luau").unwrap();
        assert_eq!(document.text().as_str(), "one\ntwo\n");
        insert(&mut document, 3, "\nmore", 0.0);
        document.save().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "one\r\nmore\r\ntwo\r\n");
        assert!(!document.is_dirty());

        // Another program writes it. The caret stays with its text.
        document.set_caret(Caret::at(9));
        fs::write(&file, "zero\r\none\r\nmore\r\ntwo\r\n").unwrap();
        document.watch(&Context::default());
        assert_eq!(document.text().as_str(), "zero\none\nmore\ntwo\n");
        assert_eq!(document.caret(), Caret::at(14));
        assert!(!document.is_dirty());
        document.undo();
        assert_eq!(document.text().as_str(), "one\nmore\ntwo\n");
        assert!(document.is_dirty());

        // Now both have changes.
        fs::write(&file, "other").unwrap();
        document.look_again();
        document.watch(&Context::default());
        assert!(document.is_contested());
        fs::remove_dir_all(&folder).unwrap();
    }
}
