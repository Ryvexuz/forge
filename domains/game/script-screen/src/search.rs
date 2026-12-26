//! Find and replace in all scripts of a project.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use script_check::Place;
use studio_ui::controls::button::{Button, checkbox};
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
    /// Places that stay as they are.
    left_out: BTreeSet<(String, usize)>,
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

    /// How many places there are.
    pub fn count(&self) -> usize {
        self.found.iter().map(|script| script.hits.len()).sum()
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
                if self.left_out.contains(&(path.clone(), hit.start())) {
                    continue;
                }
                if left == 0 {
                    self.more = true;
                    break;
                }
                left -= 1;
                let lines = lines.get_or_insert_with(|| Text::new(text.to_string()));
                let at = lines.place(hit.start());
                hits.push(Hit {
                    range: hit.range(),
                    at,
                    line: lines.line(at.line as usize).trim().to_owned(),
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
        let any = !self.found.is_empty();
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
                (None, 1) => format!("{} in 1 script", places(self.count())),
                (None, many) => format!("{} in {many} scripts", places(self.count())),
            };
            ui.label(RichText::new(text).color(p.text_weak));
        });
        self.list(ui, id).or(wanted)
    }

    fn list(&mut self, ui: &mut Ui, id: Id) -> Option<Found> {
        // Each script has a line of its own above its places.
        let mut rows = Vec::new();
        for (at, script) in self.found.iter().enumerate() {
            rows.push((at, None));
            rows.extend((0..script.hits.len()).map(|hit| (at, Some(hit))));
        }
        let mut wanted = None;
        let mut leave = None;
        ScrollArea::vertical()
            .id_salt(id.with("places"))
            .auto_shrink(false)
            .show_rows(ui, theme::size::CONTROL, rows.len(), |ui, shown| {
                for &(at, hit) in &rows[shown] {
                    let script = &self.found[at];
                    ui.push_id((&script.path, hit), |ui| {
                        ui.horizontal(|ui| match hit {
                            None => {
                                let replace = Button::new("Replace Here");
                                if ui.add_enabled(!self.more, replace).clicked() {
                                    wanted = Some(Found::Replace(Some(script.path.clone())));
                                }
                                let count = places(script.hits.len());
                                let icon = Icon::Script;
                                let line =
                                    parts::line(ui, icon, "Script", &script.path, &count, false);
                                if line.clicked() {
                                    wanted = Some(Found::Show {
                                        path: script.path.clone(),
                                        at: script.hits[0].at,
                                    });
                                }
                            }
                            Some(hit) => {
                                let one = &script.hits[hit];
                                let skip = Button::icon_only(Icon::Close, "Leave this place out");
                                if ui.add(skip).clicked() {
                                    leave = Some((script.path.clone(), one.range.start));
                                }
                                let line = (one.at.line + 1).to_string();
                                let icon = Icon::ChevronRight;
                                if parts::line(ui, icon, "Place", &one.line, &line, false).clicked()
                                {
                                    wanted = Some(Found::Show {
                                        path: script.path.clone(),
                                        at: one.at,
                                    });
                                }
                            }
                        });
                    });
                }
            });
        if let Some(place) = leave {
            self.left_out.insert(place);
            self.looked = f64::NEG_INFINITY;
            ui.ctx().request_repaint();
        }
        wanted
    }

    /// Replaces the places that are listed. Scripts that are open are changed in their editors,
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
            let edits = script.hits.iter().map(|hit| {
                let mut new = String::new();
                let parts = regex.captures_at(&script.text, hit.range.start);
                match parts.filter(|_| self.wanted.pattern) {
                    Some(parts) => parts.expand(&self.with, &mut new),
                    None => new.push_str(&self.with),
                }
                Edit::new(hit.range.clone(), new)
            });
            let edits: Vec<Edit> = edits.collect();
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
                    count += script.hits.len();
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
