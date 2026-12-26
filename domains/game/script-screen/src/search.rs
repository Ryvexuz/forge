//! Find and replace in all scripts of a project.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use regex::Regex;
use script_check::Place;
use studio_ui::controls::button::{Button, checkbox, checkbox_with};
use studio_ui::controls::parts;
use studio_ui::controls::text::{TextField, select_all};
use studio_ui::{Icon, Id, Palette, RichText, ScrollArea, Ui, theme};

use crate::document::plain;
use crate::find::Wanted;
use crate::project::{MOST_BYTES, Stamp, stamp};
use crate::screen::ScriptScreen;
use crate::text::{Edit, Text};

const WIDTH: f32 = 260.0;
/// Seconds between looks at whether files changed.
const LOOK: f64 = 1.0;
/// More places are not listed, and not replaced.
const MOST: usize = 5000;

/// The editor of a script, if it is open.
pub type Open<'a> = &'a dyn Fn(&str) -> Option<&'a ScriptScreen>;

/// What the person wants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// See a place.
    Show { path: String, at: Place },
    /// Replace all places, in one script or in all. [`Search::replace`] does it.
    Replace(Option<String>),
    /// Take back what was replaced last, with [`Search::undo`].
    Undo,
}

struct Hit {
    range: Range<usize>,
    at: Place,
    /// The line it is in, without what is around it.
    line: String,
    /// Where in that line.
    within: Range<usize>,
    /// Lines like this one that came before in the script.
    nth: usize,
    /// It is replaced with the others.
    on: bool,
}

struct Script {
    path: String,
    text: Arc<str>,
    hits: Vec<Hit>,
}

/// A script that was changed here: its text before, and after.
struct Done {
    path: String,
    before: String,
    after: String,
}

#[derive(Default)]
pub struct Search {
    root: PathBuf,
    wanted: Wanted,
    with: String,
    found: Vec<Script>,
    /// Places that stay as they are, by the script, the line and how many like it come before. That
    /// stays the same while somebody writes elsewhere.
    left_out: BTreeSet<(String, String, usize)>,
    /// Texts of files that were read, with the ends of lines as they are.
    files: BTreeMap<String, (Stamp, Option<Arc<str>>)>,
    seen: Option<Wanted>,
    looked: f64,
    /// There are more than are listed.
    more: bool,
    problem: Option<String>,
    done: Vec<Done>,
    told: Option<String>,
    focus: bool,
}

fn places(count: usize) -> String {
    match count {
        1 => "1 place".to_owned(),
        many => format!("{many} places"),
    }
}

impl Search {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            looked: f64::NEG_INFINITY,
            ..Self::default()
        }
    }

    /// Gives the keyboard to the field, with something to look for if there is some.
    pub fn start(&mut self, text: &str) {
        if !text.is_empty() && !text.contains('\n') {
            self.wanted.text = match self.wanted.pattern {
                true => regex::escape(text),
                false => text.to_owned(),
            };
        }
        self.focus = true;
    }

    /// How many places are ticked.
    pub fn count(&self) -> usize {
        let hits = self.found.iter().flat_map(|script| &script.hits);
        hits.filter(|hit| hit.on).count()
    }

    fn read(&mut self, path: &str) -> Option<Arc<str>> {
        let now = stamp(&self.root.join(path));
        if let Some((then, text)) = self.files.get(path)
            && *then == now
        {
            return text.clone();
        }
        let fits = now.is_some_and(|(_, bytes)| bytes <= MOST_BYTES);
        let text = fits.then(|| std::fs::read_to_string(self.root.join(path)).ok());
        let text = text.flatten().map(Arc::from);
        self.files.insert(path.to_owned(), (now, text.clone()));
        text
    }

    fn look(&mut self, paths: &[String], open: Open<'_>) {
        self.found.clear();
        self.more = false;
        let regex = match self.wanted.regex() {
            Ok(regex) => regex,
            Err(problem) => {
                self.problem = Some(problem);
                return;
            }
        };
        self.problem = None;
        let Some(regex) = regex else {
            return;
        };
        let mut left = MOST;
        for path in paths {
            let text: Arc<str> = match open(path) {
                Some(script) => script.text().into(),
                None => match self.read(path) {
                    Some(text) if text.contains('\r') => plain(&text).into(),
                    Some(text) => text,
                    None => continue,
                },
            };
            let mut lines = None;
            let mut hits = Vec::new();
            for hit in regex.find_iter(&text).filter(|hit| !hit.is_empty()) {
                if left == 0 {
                    self.more = true;
                    break;
                }
                left -= 1;
                let lines = lines.get_or_insert_with(|| Text::new(text.to_string()));
                let at = lines.place(hit.start());
                let whole = lines.line(at.line as usize);
                let line = whole.trim();
                let start = lines.line_range(at.line as usize).start;
                let start = start + whole.len() - whole.trim_start().len();
                let from = hit.start().saturating_sub(start).min(line.len());
                let within = from..(hit.end().saturating_sub(start)).clamp(from, line.len());
                let nth = hits.iter().filter(|hit: &&Hit| hit.line == line).count();
                let key = (path.clone(), line.to_owned(), nth);
                hits.push(Hit {
                    range: hit.range(),
                    at,
                    on: !self.left_out.contains(&key),
                    line: key.1,
                    within,
                    nth,
                });
            }
            if !hits.is_empty() {
                self.found.push(Script {
                    path: path.clone(),
                    text,
                    hits,
                });
            }
        }
    }

    /// `paths` are all scripts of the project.
    pub fn show(&mut self, ui: &mut Ui, paths: &[String], open: Open<'_>) -> Option<Found> {
        let mut wanted = None;
        let id = ui.make_persistent_id("search");
        ui.horizontal_wrapped(|ui| {
            let field = TextField::new("Find in scripts")
                .hint("Find in all scripts")
                .icon(Icon::Search)
                .width(WIDTH)
                .id(id.with("find"))
                .invalid(self.problem.as_deref())
                .code();
            let shown = field.show(ui, &mut self.wanted.text);
            if std::mem::take(&mut self.focus) {
                shown.response.request_focus();
                select_all(ui, id.with("find"), &self.wanted.text);
            }
            for (name, value) in [
                ("Match case", &mut self.wanted.exact),
                ("Whole words", &mut self.wanted.words),
                ("Pattern", &mut self.wanted.pattern),
            ] {
                let _ = checkbox(ui, name, std::slice::from_mut(value));
            }
        });
        let time = ui.input(|input| input.time);
        if self.seen.as_ref() != Some(&self.wanted) {
            self.left_out.clear();
            self.told = None;
            self.seen = Some(self.wanted.clone());
            self.looked = f64::NEG_INFINITY;
        }
        if time - self.looked > LOOK {
            self.looked = time;
            self.look(paths, open);
        }
        let any = self.count() > 0;
        ui.horizontal_wrapped(|ui| {
            let field = TextField::new("Replace in scripts with").hint("Replace with");
            let field = field.width(WIDTH).id(id.with("replace")).code();
            let _ = field.show(ui, &mut self.with);
            let all = Button::new("Replace in All Scripts");
            if ui.add_enabled(any && !self.more, all).clicked() {
                wanted = Some(Found::Replace(None));
            }
            if !self.done.is_empty() && ui.add(Button::new("Undo Replacing")).clicked() {
                wanted = Some(Found::Undo);
            }
            let p = Palette::of(ui);
            let text = match (&self.told, self.found.len()) {
                (Some(told), _) => told.clone(),
                (None, 0) if self.wanted.text.is_empty() => String::new(),
                (None, 0) => "Nothing found".to_owned(),
                (None, _) if self.more => format!("Only the first {MOST} places are listed"),
                (None, scripts) => {
                    let all = self.found.iter().map(|script| script.hits.len()).sum();
                    let ticked = match self.count() {
                        count if count == all => String::new(),
                        count => format!("{count} of "),
                    };
                    let scripts = match scripts {
                        1 => "1 script".to_owned(),
                        many => format!("{many} scripts"),
                    };
                    format!("{ticked}{} in {scripts}", places(all))
                }
            };
            ui.label(RichText::new(text).color(p.text_weak));
        });
        self.list(ui, id).or(wanted)
    }

    /// What a place says after it was replaced.
    fn replaced(&self, regex: &Regex, script: &Script, hit: &Hit) -> String {
        let mut new = String::new();
        let parts = regex.captures_at(&script.text, hit.range.start);
        match parts.filter(|_| self.wanted.pattern) {
            Some(parts) => parts.expand(&self.with, &mut new),
            None => new.push_str(&self.with),
        }
        new
    }

    fn list(&mut self, ui: &mut Ui, id: Id) -> Option<Found> {
        enum Row {
            Script,
            Place(usize),
            /// What the line of the place says afterwards.
            After(usize),
        }
        // Each script has a line of its own above its places.
        let regex = self.wanted.regex().ok().flatten();
        let regex = regex.filter(|_| !self.with.is_empty());
        let mut rows = Vec::new();
        for (at, script) in self.found.iter().enumerate() {
            rows.push((at, Row::Script));
            for (hit, one) in script.hits.iter().enumerate() {
                rows.push((at, Row::Place(hit)));
                if regex.is_some() && one.on {
                    rows.push((at, Row::After(hit)));
                }
            }
        }
        let p = Palette::of(ui);
        let mut wanted = None;
        let mut ticks: Option<(usize, Range<usize>, bool)> = None;
        ScrollArea::vertical()
            .id_salt(id.with("places"))
            .auto_shrink(false)
            .show_rows(ui, theme::size::CONTROL, rows.len(), |ui, shown| {
                for (at, row) in &rows[shown] {
                    let script = &self.found[*at];
                    let path = &script.path;
                    ui.horizontal(|ui| match *row {
                        Row::Script => {
                            let mut on: Vec<bool> = script.hits.iter().map(|hit| hit.on).collect();
                            let name = format!("Replace in {path}");
                            if checkbox_with(ui, &name, &mut on, false).edit.committed {
                                ticks = Some((*at, 0..on.len(), on[0]));
                            }
                            let any = on.contains(&true) && !self.more;
                            let replace = Button::new("Replace Here");
                            if ui.add_enabled(any, replace).clicked() {
                                wanted = Some(Found::Replace(Some(path.clone())));
                            }
                            let count = places(script.hits.len());
                            let line = parts::line(ui, Icon::Script, "Script", path, &count, false);
                            if line.clicked() {
                                let at = script.hits[0].at;
                                let path = path.clone();
                                wanted = Some(Found::Show { path, at });
                            }
                        }
                        Row::Place(hit) => {
                            let one = &script.hits[hit];
                            let line = (one.at.line + 1).to_string();
                            let mut on = [one.on];
                            let name = format!("Replace in line {line} of {path}");
                            if checkbox_with(ui, &name, &mut on, false).edit.committed {
                                ticks = Some((*at, hit..hit + 1, on[0]));
                            }
                            let icon = Icon::ChevronRight;
                            if parts::line(ui, icon, "Place", &one.line, &line, false).clicked() {
                                let path = path.clone();
                                wanted = Some(Found::Show { path, at: one.at });
                            }
                        }
                        Row::After(hit) => {
                            let one = &script.hits[hit];
                            let new = regex
                                .as_ref()
                                .map(|regex| self.replaced(regex, script, one));
                            let mut line = one.line.clone();
                            line.replace_range(one.within.clone(), &new.unwrap_or_default());
                            ui.add_space(theme::size::CONTROL * 2.0);
                            ui.label(RichText::new(format!("becomes  {line}")).color(p.success));
                        }
                    });
                }
            });
        if let Some((at, hits, on)) = ticks {
            let script = &mut self.found[at];
            for hit in &mut script.hits[hits] {
                hit.on = on;
                let key = (script.path.clone(), hit.line.clone(), hit.nth);
                match on {
                    true => _ = self.left_out.remove(&key),
                    false => _ = self.left_out.insert(key),
                }
            }
            ui.ctx().request_repaint();
        }
        wanted
    }

    /// Replaces the places that are ticked. Scripts that are open are changed in their editors,
    /// and saved if they had no other changes. Returns the paths of the files that were written.
    pub fn replace<'a>(
        &mut self,
        only: Option<&str>,
        mut open: impl FnMut(&str) -> Option<&'a mut ScriptScreen>,
    ) -> Vec<String> {
        let Ok(Some(regex)) = self.wanted.regex() else {
            return Vec::new();
        };
        let mut done = Vec::new();
        let mut written = Vec::new();
        let (mut count, mut unsaved) = (0, 0);
        let mut failed = Vec::new();
        for script in &self.found {
            if only.is_some_and(|only| only != script.path) {
                continue;
            }
            let ticked = script.hits.iter().filter(|hit| hit.on);
            let edits: Vec<Edit> = ticked
                .map(|hit| Edit::new(hit.range.clone(), self.replaced(&regex, script, hit)))
                .collect();
            if edits.is_empty() {
                continue;
            }
            let places = edits.len();
            let before = script.text.to_string();
            let mut after = Text::new(before.clone());
            after.apply(&edits);
            let after = after.as_str().to_owned();
            let result = match open(&script.path) {
                Some(editor) => editor.replace(&before, edits).inspect(|saved| {
                    unsaved += usize::from(!saved);
                }),
                None => self.write(&script.path, &before, &after).map(|()| true),
            };
            match result {
                Ok(saved) => {
                    count += places;
                    if saved {
                        written.push(script.path.clone());
                    }
                    done.push(Done {
                        path: script.path.clone(),
                        before,
                        after,
                    });
                }
                Err(problem) => failed.push(problem),
            }
        }
        let mut told = format!("Replaced {}", places(count));
        match unsaved {
            0 => {}
            1 => told += ". 1 script had other changes and is not saved",
            many => told += &format!(". {many} scripts had other changes and are not saved"),
        }
        self.finish(told, &failed);
        self.done = done;
        written
    }

    /// Takes back the last [`Self::replace`] in the scripts that did not change since. Returns the
    /// paths of the files that were written.
    pub fn undo<'a>(
        &mut self,
        mut open: impl FnMut(&str) -> Option<&'a mut ScriptScreen>,
    ) -> Vec<String> {
        let mut written = Vec::new();
        let mut failed = Vec::new();
        for one in std::mem::take(&mut self.done) {
            let result = match open(&one.path) {
                Some(editor) => editor.take_back(&one.after, &one.before),
                None => (self.write(&one.path, &one.after, &one.before)).map(|()| true),
            };
            match result {
                Ok(true) => written.push(one.path),
                Ok(false) => {}
                Err(problem) => failed.push(problem),
            }
        }
        self.finish("The scripts are as they were".to_owned(), &failed);
        written
    }

    fn finish(&mut self, mut told: String, failed: &[String]) {
        for problem in failed {
            told += &format!(". {problem}");
        }
        self.told = Some(told);
        self.looked = f64::NEG_INFINITY;
    }

    /// Writes a file that still says what it said before.
    fn write(&self, path: &str, before: &str, after: &str) -> Result<(), String> {
        let file = self.root.join(path);
        let now = std::fs::read_to_string(&file).map_err(|e| format!("{path}: {e}"))?;
        if plain(&now) != before {
            return Err(format!("{path} changed meanwhile and stays as it is"));
        }
        let after = match now.contains("\r\n") {
            true => after.replace('\n', "\r\n"),
            false => after.to_owned(),
        };
        studio_ui::document::write(&file, &after)
    }
}
