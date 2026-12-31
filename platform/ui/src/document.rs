//! A text file that is open in an editor: what it says, the steps that led
//! there, and the file itself. Editors for all kinds of files share this.
//!
//! Rows of a property grid that change the document are here too, so that one
//! drag is one step everywhere.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use foundation::json::{JsonValue, parse_json, to_json_compact};

use crate::controls::button::Button;
use crate::controls::number::NumberSpec;
use crate::controls::property::{AssetSpec, Rows};
use crate::{Context, Edit, Frame, Margin, Palette, RichText, Ui};

/// More steps than this are forgotten, the oldest first.
const STEPS: usize = 500;

/// A larger number with each call, for steps. No two steps of any files have the same, also if a
/// file was closed and opened again.
pub fn next_step() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A kind of file: what an editor works on, and how that is written.
pub trait Format {
    type Content: Clone + PartialEq;
    type Error;

    fn read(text: &str) -> Result<Self::Content, Self::Error>;
    fn write(content: &Self::Content) -> Result<String, Self::Error>;

    /// Refuses a change that would lead to something no file may say.
    fn check(_content: &Self::Content) -> Result<(), Self::Error> {
        Ok(())
    }

    /// What is wrong, for people.
    fn words(error: &Self::Error) -> String;

    /// What such a file can say, for scripts and for people.
    fn describe() -> String;

    /// What [`Format::write`] gave as plain values, as commands change them.
    fn values(text: &str) -> Result<JsonValue, String> {
        parse_json(text).map_err(|e| e.to_string())
    }

    /// The opposite of [`Format::values`], for [`Format::read`].
    fn text_of(values: &JsonValue) -> Result<String, String> {
        to_json_compact(values).map_err(|e| e.to_string())
    }

    /// What is on the disk now, for [`Format::read`]. A document of several files puts them
    /// together here.
    fn load(file: &Path) -> Result<String, String> {
        fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))
    }

    /// Puts what [`Format::write`] gave onto the disk. `before` was there last, as far as is known.
    fn store(file: &Path, text: &str, _before: &str) -> Result<(), String> {
        write(file, text)
    }
}

/// Seconds between looks at whether another program changed the file.
const LOOK: f64 = 1.0;

/// An open file for whoever knows nothing of its kind, such as scripts and agents: what it says as
/// plain values, with the checks and the steps of its editor.
pub trait Contents {
    fn values(&self) -> Result<JsonValue, String>;

    /// Lets it say something else, in the step `token`. An error if no such file can say that, and
    /// then nothing has changed.
    fn set_values(&mut self, label: &str, token: u64, values: &JsonValue) -> Result<(), String>;

    /// Begins something that becomes one step.
    fn new_step(&mut self) -> u64;

    /// A number for now, for [`Contents::back_to`].
    fn mark(&self) -> u64;

    /// Gives up all steps since then as if they had never been.
    fn back_to(&mut self, mark: u64);

    /// The number of the step that would be undone now. No other file has a step with it.
    fn last_step(&self) -> Option<u64>;

    /// The number of the step that would be done again now.
    fn undone_step(&self) -> Option<u64>;

    /// Reads the file again if another program changed it and nothing here would be lost.
    fn follow(&mut self) -> Result<(), String>;

    /// What such a file can say.
    fn describe(&self) -> String;
}

impl<F: Format> Contents for Document<F> {
    fn values(&self) -> Result<JsonValue, String> {
        F::values(&F::write(&self.now).map_err(|e| F::words(&e))?)
    }

    fn set_values(&mut self, label: &str, token: u64, values: &JsonValue) -> Result<(), String> {
        let next = F::read(&F::text_of(values)?).map_err(|e| F::words(&e))?;
        F::check(&next).map_err(|e| F::words(&e))?;
        // What it says can be the same in other words.
        if self.values().as_ref() == Ok(values) {
            return Ok(());
        }
        let done = self.change(label, token, |now| {
            *now = next;
            Ok(())
        });
        match (done, self.problem.take()) {
            (false, Some(problem)) => Err(problem),
            _ => Ok(()),
        }
    }

    fn new_step(&mut self) -> u64 {
        self.token()
    }

    fn mark(&self) -> u64 {
        self.last
    }

    fn back_to(&mut self, mark: u64) {
        while let Some(step) = self.undo.pop_if(|step| step.token > mark) {
            self.put(step.before);
        }
        self.redo.retain(|step| step.token <= mark);
        if self.before.0 > mark {
            self.redo = std::mem::take(&mut self.before.1);
        }
    }

    fn last_step(&self) -> Option<u64> {
        self.undo.last().map(|step| step.token)
    }

    fn undone_step(&self) -> Option<u64> {
        self.redo.last().map(|step| step.token)
    }

    fn follow(&mut self) -> Result<(), String> {
        match !self.is_dirty() && self.changed_outside() {
            true => self.reload(),
            false => Ok(()),
        }
    }

    fn describe(&self) -> String {
        F::describe()
    }
}

struct Step<T> {
    label: String,
    /// Changes with the same number are one step.
    token: u64,
    before: Arc<T>,
}

pub struct Document<F: Format> {
    /// From the project folder, with `/`.
    path: String,
    file: PathBuf,
    now: Arc<F::Content>,
    saved: Arc<F::Content>,
    /// The file as it was when it was last read or written here.
    text: String,
    undo: Vec<Step<F::Content>>,
    redo: Vec<Step<F::Content>>,
    /// What could be done again before the step with this token.
    before: (u64, Vec<Step<F::Content>>),
    revision: u64,
    last: u64,
    /// The change under way.
    open: Option<u64>,
    /// Why the last change was refused, until one works.
    pub problem: Option<String>,
    looked: f64,
    /// Another program changed the file, and nobody said yet what to do.
    changed: bool,
}

impl<F: Format> Document<F> {
    pub fn open(root: &Path, path: &str) -> Result<Self, String> {
        let file = root.join(path);
        let (text, now) = read::<F>(&file)?;
        let now = Arc::new(now);
        Ok(Self {
            path: path.to_owned(),
            file,
            saved: now.clone(),
            now,
            text,
            undo: Vec::new(),
            redo: Vec::new(),
            before: (0, Vec::new()),
            revision: 1,
            last: 0,
            open: None,
            problem: None,
            looked: 0.0,
            changed: false,
        })
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// The folder that the file is in.
    pub fn folder(&self) -> &Path {
        self.file.parent().unwrap_or(&self.file)
    }

    pub fn now(&self) -> &F::Content {
        &self.now
    }

    /// The same content to keep while the document changes. Costs nothing, unlike a copy.
    pub fn shared(&self) -> Arc<F::Content> {
        self.now.clone()
    }

    /// Changes with every change of the content.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn is_dirty(&self) -> bool {
        !Arc::ptr_eq(&self.now, &self.saved) && self.now != self.saved
    }

    pub fn undo_label(&self) -> Option<&str> {
        self.undo.last().map(|step| step.label.as_str())
    }

    pub fn redo_label(&self) -> Option<&str> {
        self.redo.last().map(|step| step.label.as_str())
    }

    fn put(&mut self, next: Arc<F::Content>) {
        if !Arc::ptr_eq(&next, &self.now) && next != self.now {
            self.now = next;
            self.revision += 1;
        }
    }

    /// Whether a drag or the like is under way.
    pub fn is_changing(&self) -> bool {
        self.open.is_some()
    }

    /// Begin something that becomes one step, such as a drag.
    pub fn token(&mut self) -> u64 {
        self.last = next_step();
        self.last
    }

    /// Change the content in the step `token`. Nothing happens if it is refused.
    pub fn change(
        &mut self,
        label: &str,
        token: u64,
        change: impl FnOnce(&mut F::Content) -> Result<(), F::Error>,
    ) -> bool {
        let mut next = F::Content::clone(&self.now);
        if let Err(error) = change(&mut next).and_then(|()| F::check(&next)) {
            self.problem = Some(F::words(&error));
            return false;
        }
        self.problem = None;
        if next == *self.now {
            return true;
        }
        let undone = std::mem::take(&mut self.redo);
        if self.undo.last().is_none_or(|step| step.token != token) {
            if !undone.is_empty() {
                self.before = (token, undone);
            }
            if self.undo.len() == STEPS {
                self.undo.remove(0);
            }
            self.undo.push(Step {
                label: label.to_owned(),
                token,
                before: self.now.clone(),
            });
        }
        self.put(Arc::new(next));
        if (self.undo.last()).is_some_and(|step| step.before == self.now) {
            // Dragged back to where it was.
            self.undo.pop();
        }
        true
    }

    /// Change the content in a step of its own.
    pub fn edit(
        &mut self,
        label: &str,
        change: impl FnOnce(&mut F::Content) -> Result<(), F::Error>,
    ) -> bool {
        let token = self.token();
        self.change(label, token, change)
    }

    /// Turn what a control reports into steps.
    pub fn apply(
        &mut self,
        label: &str,
        edit: Edit,
        change: impl FnOnce(&mut F::Content) -> Result<(), F::Error>,
    ) {
        if !edit.any() {
            return;
        }
        let token = match self.open.filter(|_| !edit.began) {
            Some(token) => token,
            None => self.token(),
        };
        self.open = Some(token);
        if edit.cancelled {
            self.take_back(token);
        } else if edit.live {
            self.change(label, token, change);
        }
        if edit.committed || edit.cancelled {
            self.open = None;
        }
    }

    /// Give up the step `token` as if it had never been.
    pub fn take_back(&mut self, token: u64) {
        self.problem = None;
        if self.undo.last().is_some_and(|step| step.token == token)
            && let Some(step) = self.undo.pop()
        {
            self.put(step.before);
            if self.before.0 == token {
                self.redo = std::mem::take(&mut self.before.1);
            }
        }
    }

    pub fn undo(&mut self) {
        self.open = None;
        self.problem = None;
        if let Some(mut step) = self.undo.pop() {
            let now = std::mem::replace(&mut step.before, self.now.clone());
            self.redo.push(step);
            self.put(now);
        }
    }

    pub fn redo(&mut self) {
        self.open = None;
        self.problem = None;
        if let Some(mut step) = self.redo.pop() {
            let now = std::mem::replace(&mut step.before, self.now.clone());
            self.undo.push(step);
            self.put(now);
        }
    }

    /// Whether another program changed or removed the file.
    pub fn changed_outside(&self) -> bool {
        F::load(&self.file).ok().as_ref() != Some(&self.text)
    }

    pub fn save(&mut self) -> Result<(), String> {
        let text = F::write(&self.now).map_err(|e| F::words(&e))?;
        F::store(&self.file, &text, &self.text)?;
        self.text = text;
        self.saved = self.now.clone();
        self.changed = false;
        Ok(())
    }

    /// Read the file again, as a step that can be undone.
    pub fn reload(&mut self) -> Result<(), String> {
        let (text, next) = read::<F>(&self.file)?;
        self.edit("Read Again", |now| {
            now.clone_from(&next);
            Ok(())
        });
        (self.text, self.saved) = (text, Arc::new(next));
        self.changed = false;
        Ok(())
    }

    /// Look at the file now and then. Call this in every frame.
    pub fn watch(&mut self, ctx: &Context) {
        let time = ctx.input(|input| input.time);
        if time - self.looked > LOOK {
            self.looked = time;
            self.changed = self.changed_outside();
        }
    }

    /// Look at the file again in the next frame.
    pub fn look_again(&mut self) {
        self.looked = f64::NEG_INFINITY;
    }

    /// Ask what to do if another program changed the file.
    pub fn banner(&mut self, ui: &mut Ui) {
        if !self.changed {
            return;
        }
        let p = Palette::of(ui);
        let bar = Frame::new()
            .fill(p.bar)
            .inner_margin(Margin::symmetric(8, 4));
        bar.show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Another program changed the file.").color(p.warning));
                if ui.add(Button::new("Read Again")).clicked() {
                    self.problem = self.reload().err();
                    self.changed = false;
                }
                if ui.add(Button::new("Keep Mine")).clicked() {
                    self.problem = self.save().err();
                    self.changed = false;
                }
            });
        });
    }

    // --- Rows --------------------------------------------------------------

    pub fn number(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        spec: NumberSpec,
        default: Option<f64>,
        now: f64,
        set: impl FnOnce(&mut F::Content, f64),
    ) {
        let mut values = [now];
        let edit = rows.number(name, &mut values, spec, default);
        self.apply(name, edit, |content| {
            set(content, values[0]);
            Ok(())
        });
    }

    pub fn toggle(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        now: bool,
        set: impl FnOnce(&mut F::Content, bool),
    ) {
        let mut values = [now];
        let edit = rows.toggle(name, &mut values, None);
        self.apply(name, edit, |content| {
            set(content, values[0]);
            Ok(())
        });
    }

    /// One of several options. Something that is not in the list shows as
    /// nothing.
    pub fn choice(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        options: &[&str],
        now: Option<usize>,
        set: impl FnOnce(&mut F::Content, usize) -> Result<(), F::Error>,
    ) {
        let mut all = options.to_vec();
        if now.is_none() {
            all.push("");
        }
        let mut values = [now.unwrap_or(options.len())];
        let edit = rows.choice(name, &mut values, &all, None);
        if values[0] < options.len() {
            self.apply(name, edit, |content| set(content, values[0]));
        }
    }

    /// One of several names, or none if `empty` says what that is called.
    pub fn named(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        names: &[String],
        empty: Option<&str>,
        now: Option<&str>,
        set: impl FnOnce(&mut F::Content, Option<String>),
    ) {
        let first = usize::from(empty.is_some());
        let options: Vec<&str> = (empty.into_iter())
            .chain(names.iter().map(String::as_str))
            .collect();
        let at = match now {
            Some(now) => names.iter().position(|name| name == now).map(|i| i + first),
            None => empty.map(|_| 0),
        };
        self.choice(rows, name, &options, at, |content, at| {
            let picked = at.checked_sub(first).map(|at| names[at].clone());
            set(content, picked);
            Ok(())
        });
    }

    /// Text that counts when it is typed in full.
    pub fn whole_text(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        now: &str,
        set: impl FnOnce(&mut F::Content, String) -> Result<(), F::Error>,
    ) {
        let mut values = [now.to_owned()];
        let edit = rows.whole_text(name, &mut values);
        let [to] = values;
        self.apply(name, edit, |content| set(content, to));
    }

    /// A slot for a file of the project.
    pub fn file(
        &mut self,
        rows: &mut Rows<'_, '_>,
        name: &str,
        spec: AssetSpec<'_>,
        now: Option<&str>,
        set: impl FnOnce(&mut F::Content, Option<String>) -> Result<(), F::Error>,
    ) {
        let mut values = [now.map(str::to_owned)];
        let edit = rows.asset(name, &mut values, spec);
        let [to] = values;
        self.apply(name, edit, |content| set(content, to));
    }
}

fn read<F: Format>(file: &Path) -> Result<(String, F::Content), String> {
    let text = F::load(file)?;
    let content = F::read(&text).map_err(|e| format!("{}: {}", file.display(), F::words(&e)))?;
    Ok((text, content))
}

/// Writes all of the file or nothing.
pub fn write(file: &Path, content: impl AsRef<[u8]>) -> Result<(), String> {
    let mut staged = file.as_os_str().to_owned();
    staged.push(format!(".{}.tmp", std::process::id()));
    let staged = Path::new(&staged);
    let written = fs::File::create(staged)
        .and_then(|mut out| {
            out.write_all(content.as_ref())?;
            out.sync_all()
        })
        .and_then(|()| fs::rename(staged, file));
    if written.is_err() {
        // The first error is the one to tell; the staged file may not exist.
        let _ = fs::remove_file(staged);
    }
    written.map_err(|e| format!("{}: {e}", file.display()))
}
