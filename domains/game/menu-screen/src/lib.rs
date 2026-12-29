//! The editor for menus and displays inside games, as a panel of Studio.
//!
//! The screen shows in the middle as a game draws it, and its parts are
//! chosen, moved and sized right there. All parts are in a tree, and
//! everything about them is beside it. In a trial the mouse and the keys go to
//! the screen. All changes are steps that can be undone, and nothing is
//! written before someone saves.

use std::path::Path;
use std::sync::Arc;

use game_ui::{Part, PartDef, ScreenDef};
use preview_stage::Sheet;
use studio_ui::controls::button::Button;
use studio_ui::controls::choice::choice;
use studio_ui::controls::sides::{Side, Sides};
use studio_ui::document::{Contents, Format as _};
use studio_ui::{
    CentralPanel, Command, CommandSet, Context, Frame, Icon, Id, Key, Margin, Palette, Panel,
    RichText, ScrollArea, Shortcut, TextureId, Ui, theme,
};
use words::Book;

mod canvas;
mod document;
mod inspector;
mod outline;
mod parts;
mod trial;

pub use trial::{Backdrop, DEVICES, Device, Trial};

use canvas::Canvas;
use document::{Document, ScreenFormat};
use outline::Outline;
use trial::{Files, Now};

/// The ending of screen files.
pub const ENDING: &str = "bsui";

/// What the properties show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Chosen {
    #[default]
    Screen,
    /// Parts by their ids. The values that show are those of the first one.
    Parts(Vec<u32>),
    Look(String),
}

impl Chosen {
    /// The first part.
    fn part(&self) -> Option<u32> {
        match self {
            Self::Parts(ids) => ids.first().copied(),
            _ => None,
        }
    }
}

/// A name that no look has yet.
fn free_look(screen: &ScreenDef, wanted: &str) -> String {
    let taken = screen.looks.keys().cloned().collect();
    parts::free_name(&taken, wanted)
}

/// Gives a look another name everywhere.
fn rename_look(screen: &mut ScreenDef, from: &str, to: &str) -> Result<(), String> {
    if to.is_empty() {
        return Err("a look needs a name".to_owned());
    }
    if from != to && screen.looks.contains_key(to) {
        return Err(format!("there is a look `{to}` already"));
    }
    if let Some(look) = screen.looks.remove(from) {
        screen.looks.insert(to.to_owned(), look);
    }
    screen.root.walk_mut(&mut |part| {
        if part.look == from {
            to.clone_into(&mut part.look);
        }
    });
    Ok(())
}

/// Takes parts away and chooses what is next to them.
fn delete(document: &mut Document, chosen: &mut Chosen, ids: &[u32]) {
    let screen = document.now();
    let ids = parts::outermost(screen, ids);
    let next = ids.first().and_then(|id| {
        let (parent, at) = parts::parent_of(screen, *id)?;
        let left = |part: &&PartDef| !ids.contains(&part.id);
        let after = parent.children.iter().skip(at).find(left);
        let before = || parent.children.iter().take(at).rfind(left);
        Some(after.or_else(before).unwrap_or(parent).id)
    });
    let done = document.edit("Delete", |screen| {
        parts::take(screen, &ids);
        Ok(())
    });
    if let Some(next) = next.filter(|_| done) {
        *chosen = Chosen::Parts(vec![next]);
    }
}

/// Writes a new screen that is still empty. An existing file is not replaced.
pub fn create(root: &Path, path: &str) -> Result<(), String> {
    let screen = ScreenDef {
        root: PartDef::new(Part::Stack),
        ..ScreenDef::default()
    };
    write_new(root, path, &screen)
}

/// The same with one of the ready-made screens.
pub fn create_ready(root: &Path, path: &str, ready: &str) -> Result<(), String> {
    let known = game_ui::READY_MADE.iter().map(|(name, _)| *name);
    let known: Vec<&str> = known.collect();
    if !known.contains(&ready) {
        let known = known.join("`, `");
        return Err(format!(
            "there is no ready-made menu `{ready}`, only `{known}`"
        ));
    }
    write_new(root, path, &ScreenDef::ready_made(ready)?)
}

fn write_new(root: &Path, path: &str, screen: &ScreenDef) -> Result<(), String> {
    let file = root.join(path);
    if file.symlink_metadata().is_ok() {
        return Err(format!("`{path}` is already there"));
    }
    studio_ui::document::write(&file, &ScreenFormat::write(screen)?)
}

/// Files of the project that a screen can use, by their paths.
#[derive(Clone, Copy, Debug, Default)]
pub struct Available<'a> {
    pub pictures: &'a [String],
    pub fonts: &'a [String],
    /// The texts of the game in all its languages, if it has some.
    pub words: Option<&'a Arc<Book>>,
}

/// A screen that is open.
pub struct MenuScreen {
    document: Document,
    files: Files,
    trial: Trial,
    canvas: Canvas,
    outline: Outline,
    chosen: Chosen,
    /// The state whose looks are being changed, or nothing for the usual one.
    state: String,
    commands: CommandSet,
    /// The keyboard is on the picture or on the tree.
    listens: bool,
    /// The texts of the game as they were last shown.
    words: Arc<Book>,
}

/// Copied parts, for all screens that are open.
#[derive(Clone)]
struct Copied(Vec<PartDef>);

impl MenuScreen {
    /// `path` starts at the project folder `root`.
    pub fn open(root: &Path, path: &str) -> Result<Self, String> {
        let document = Document::open(root, path)?;
        let new = |id, title: &str| Command::new(id, "Screen", title);
        let shift = Shortcut::ctrl_shift;
        Ok(Self {
            document,
            files: Files::new(root),
            trial: Trial::default(),
            canvas: Canvas::default(),
            outline: Outline::default(),
            chosen: Chosen::Screen,
            state: String::new(),
            commands: CommandSet::new([
                new("try", "Try It or Stop")
                    .icon(Icon::Play)
                    .shortcut(Shortcut::plain(Key::T)),
                new("frame", "Show All of It").shortcut(Shortcut::plain(Key::F)),
                new("parent", "Choose What It Is In").shortcut(Shortcut::plain(Key::U)),
                new("duplicate", "Duplicate")
                    .icon(Icon::Copy)
                    .shortcut(Shortcut::ctrl(Key::D)),
                new("copy_parts", "Copy").shortcut(shift(Key::C)),
                new("paste_parts", "Paste").shortcut(shift(Key::V)),
                new("row", "Put into a Row").shortcut(Shortcut::ctrl(Key::R)),
                new("column", "Put into a Column").shortcut(Shortcut::ctrl(Key::L)),
                new("delete", "Delete")
                    .icon(Icon::Trash)
                    .shortcut(Shortcut::plain(Key::Delete)),
            ]),
            listens: false,
            words: Arc::default(),
        })
    }

    pub fn path(&self) -> &str {
        self.document.path()
    }

    pub fn screen(&self) -> &ScreenDef {
        self.document.now()
    }

    pub fn chosen(&self) -> &Chosen {
        &self.chosen
    }

    pub fn choose(&mut self, chosen: Chosen) {
        self.chosen = chosen;
    }

    /// The screen as it looks in a game.
    pub fn trial(&self) -> &Trial {
        &self.trial
    }

    pub fn trial_mut(&mut self) -> &mut Trial {
        &mut self.trial
    }

    /// What there is to draw.
    pub fn sheet(&self) -> Option<Sheet<'_>> {
        self.trial.sheet()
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

    /// Writes the screen, in place of what is in the file now.
    pub fn save(&mut self) -> Result<(), String> {
        self.document.save()
    }

    /// Files may have changed while another program had the keyboard.
    pub fn refresh(&mut self) {
        self.files.refresh();
        self.document.look_again();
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
            "try" => self.trial.playing ^= true,
            "frame" => self.trial.fit(),
            _ => {}
        }
        let Chosen::Parts(ids) = &self.chosen else {
            return;
        };
        let ids = ids.clone();
        match id {
            "parent" => {
                let parent = ids
                    .first()
                    .and_then(|id| parts::parent_of(self.screen(), *id));
                if let Some((parent, _)) = parent {
                    self.chosen = Chosen::Parts(vec![parent.id]);
                }
            }
            "duplicate" => self.duplicate(&ids),
            "delete" => delete(&mut self.document, &mut self.chosen, &ids),
            "row" => self.wrap(&ids, Part::Row),
            "column" => self.wrap(&ids, Part::Column),
            _ => {}
        }
    }

    fn duplicate(&mut self, ids: &[u32]) {
        let mut new = Vec::new();
        let done = self.document.edit("Duplicate", |screen| {
            let ids = parts::outermost(screen, ids);
            let last = *ids.last().ok_or("the outermost part cannot be doubled")?;
            let copies = ids.iter().filter_map(|id| parts::get(screen, *id)).cloned();
            let copies = copies.collect();
            let (parent, at) = parts::parent_of(screen, last).ok_or("the part is gone")?;
            let parent = parent.id;
            new = parts::insert(screen, parent, at + 1, copies)?;
            Ok(())
        });
        if done {
            self.chosen = Chosen::Parts(new);
        }
    }

    fn wrap(&mut self, ids: &[u32], part: Part) {
        let mut new = 0;
        let done = self.document.edit("Put Together", |screen| {
            new = parts::wrap(screen, ids, part)?;
            Ok(())
        });
        if done {
            self.chosen = Chosen::Parts(vec![new]);
        }
    }

    /// Copies go to other screens, too, so the interface keeps them.
    fn clipboard(&mut self, ctx: &Context, id: &str) {
        let key = Id::unique("copied screen parts");
        match id {
            "copy_parts" => {
                if let Chosen::Parts(ids) = &self.chosen {
                    let screen = self.document.now();
                    let ids = parts::outermost(screen, ids);
                    let all = ids.iter().filter_map(|id| parts::get(screen, *id));
                    let all = Copied(all.cloned().collect());
                    ctx.data_mut(|data| data.insert_temp(key, all));
                }
            }
            "paste_parts" => {
                let copied = ctx.data(|data| data.get_temp::<Copied>(key));
                if let Some(Copied(mut new)) = copied.filter(|copied| !copied.0.is_empty()) {
                    // Another screen may not have their looks.
                    let looks = &self.document.now().looks;
                    for part in &mut new {
                        part.walk_mut(&mut |part| {
                            if !looks.contains_key(&part.look) {
                                part.look.clear();
                            }
                        });
                    }
                    outline::add(&mut self.document, &mut self.chosen, new);
                }
            }
            _ => {}
        }
    }

    /// What was chosen may be gone after a step was undone.
    fn check(&mut self) {
        let screen = self.document.now();
        match &mut self.chosen {
            Chosen::Screen => {}
            Chosen::Look(name) if screen.looks.contains_key(name) => {}
            Chosen::Look(_) => self.chosen = Chosen::Screen,
            Chosen::Parts(ids) => {
                ids.retain(|id| parts::get(screen, *id).is_some());
                if ids.is_empty() {
                    self.chosen = Chosen::Screen;
                }
            }
        }
    }

    /// Show the editor in all the space of `ui`. `picture` is of
    /// [`Self::sheet`].
    pub fn show(&mut self, ui: &mut Ui, available: Available<'_>, picture: Option<TextureId>) {
        let ctx = ui.ctx().clone();
        if self.listens && !(self.trial.playing && self.trial.is_typing()) {
            for id in self.commands.take_shortcuts(&ctx) {
                self.command(id);
                self.clipboard(&ctx, id);
            }
        }
        self.check();
        self.document.watch(&ctx);
        self.words = available.words.cloned().unwrap_or_default();

        let p = Palette::of(ui);
        // A name that is still being typed among the properties belongs to
        // what was chosen before, so the new choice counts afterwards.
        let before = self.chosen.clone();
        let mut next = before.clone();
        Sides::new("screen")
            .properties(310.0, 240.0..=600.0)
            .show(ui, |ui, side| match side {
                Side::Parts => self.parts(ui, &mut next),
                Side::Properties => self.properties(ui, available),
            });
        CentralPanel::default()
            .frame(Frame::new().fill(p.field))
            .show(ui, |ui| {
                self.banner(ui);
                self.bar(ui);
                self.way(ui);
                self.picture(ui, picture);
            });
        if next != before {
            self.chosen = next;
            ctx.request_repaint();
        }
        self.check();
    }

    fn parts(&mut self, ui: &mut Ui, next: &mut Chosen) {
        self.listens = self.outline.show(ui, &mut self.document, next);
    }

    fn properties(&mut self, ui: &mut Ui, available: Available<'_>) {
        let place = self.place();
        let mut work = inspector::Work {
            document: &mut self.document,
            chosen: &mut self.chosen,
            state: &mut self.state,
            pictures: available.pictures,
            fonts: available.fonts,
            words: &self.words,
            place,
        };
        inspector::show(ui, &mut work);
    }

    /// Where the chosen part is in its parent, and how large that is, in units.
    fn place(&self) -> Option<([f32; 4], [f32; 2])> {
        let id = self.chosen.part()?;
        let (parent, _) = parts::parent_of(self.document.now(), id)?;
        let (seen, parent) = (self.trial.place(id)?, self.trial.place(parent.id)?);
        let units = |v: f32| v / self.trial.scale();
        let [left, top, width, height] = seen.rect;
        let [x, y, across, down] = parent.rect;
        let place = [left - x, top - y, width, height].map(units);
        Some((place, [across, down].map(units)))
    }

    fn picture(&mut self, ui: &mut Ui, picture: Option<TextureId>) {
        let size = ui.available_size() * ui.pixels_per_point();
        let seconds = ui.input(|input| input.stable_dt);
        let ids = match &self.chosen {
            Chosen::Parts(ids) => &ids[..],
            _ => &[],
        };
        let state = (!self.state.is_empty()).then_some((&*self.state, ids));
        let now = Now {
            path: self.document.path(),
            revision: self.document.revision(),
            screen: self.document.now(),
            state: state.filter(|_| !self.trial.playing),
            words: &self.words,
        };
        let ctx = ui.ctx().clone();
        (self.trial).update(&ctx, &mut self.files, now, size.into(), seconds);
        let mut work = canvas::Work {
            document: &mut self.document,
            trial: &mut self.trial,
            chosen: &mut self.chosen,
        };
        let before = work.document.revision();
        let response = self.canvas.show(ui, &mut work, picture);
        if (response.clicked() || response.drag_started()) && !self.canvas.is_writing() {
            response.request_focus();
        }
        if self.document.revision() != before {
            // The handles are where the parts were before this change.
            ctx.request_repaint();
        }
        self.listens |= response.has_focus() && !self.canvas.is_busy();
    }

    /// What is wrong, over the picture.
    fn banner(&mut self, ui: &mut Ui) {
        self.document.banner(ui);
        let p = Palette::of(ui);
        let text = match (&self.document.problem, &self.trial.problem) {
            (Some(problem), _) | (None, Some(problem)) => (problem.as_str(), p.error),
            _ if self.trial.waiting() => ("Reading files…", p.text_weak),
            _ => return,
        };
        let bar = Frame::new()
            .fill(p.bar)
            .inner_margin(Margin::symmetric(8, 4));
        bar.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text.0).color(text.1));
        });
    }

    /// The language that the player would have, or one for finding texts that are cut off.
    fn language(&mut self, ui: &mut Ui) {
        if self.words.is_empty() {
            return;
        }
        let all = self.words.shown_languages();
        let names: Vec<String> = (all.iter())
            .map(|language| format!("{} ({language})", self.words.name(language)))
            .collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let now = self.trial.language.as_ref().unwrap_or(self.words.source());
        let mut at = [all.iter().position(|l| l == now).unwrap_or(0)];
        let edit = choice(ui, "Language", &names, &mut at, 130.0).edit;
        if edit.value_changed() {
            self.trial.language = Some(all[at[0]].clone());
        }
    }

    /// How the screen is looked at. None of it is in the file.
    fn bar(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui);
        let bar = Frame::new()
            .fill(p.bar)
            .inner_margin(Margin::symmetric(4, 2));
        bar.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                let (icon, name) = match self.trial.playing {
                    true => (Icon::Stop, "Stop"),
                    false => (Icon::Play, "Try It"),
                };
                let playing = self.trial.playing;
                if ui
                    .add(Button::new(name).icon(icon).selected(playing))
                    .clicked()
                {
                    self.command("try");
                }
                let names: Vec<&str> = DEVICES.iter().map(|device| device.name).collect();
                let mut at = [self.trial.device];
                if choice(ui, "Display", &names, &mut at, 130.0)
                    .edit
                    .value_changed()
                {
                    self.trial.device = at[0];
                    self.trial.fit();
                }
                let names = Backdrop::ALL.map(|(name, _)| name);
                let now = Backdrop::ALL
                    .iter()
                    .position(|(_, b)| *b == self.trial.backdrop);
                let mut at = [now.unwrap_or(0)];
                if choice(ui, "Behind It", &names, &mut at, 90.0)
                    .edit
                    .value_changed()
                {
                    self.trial.backdrop = Backdrop::ALL[at[0]].1;
                }
                self.language(ui);
                let fits = self.trial.fits();
                if ui.add(Button::new("Fit").selected(fits)).clicked() {
                    self.trial.fit();
                }
                let zoom = format!("{:.0} %", self.trial.zoom() * 100.0);
                ui.label(RichText::new(zoom).color(p.text_weak));
                if playing {
                    let heard = self.trial.heard.join("   ");
                    let heard = match &*heard {
                        "" => "Use it like a player: what a script would hear shows here.",
                        heard => heard,
                    };
                    ui.add_space(theme::space::M);
                    ui.label(RichText::new(heard).color(p.text_weak));
                }
            });
        });
    }

    /// The parts that the chosen one is in, to choose them.
    fn way(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui);
        let bar = Frame::new()
            .fill(p.bar)
            .inner_margin(Margin::symmetric(4, 1));
        Panel::bottom("screen way").frame(bar).show(ui, |ui| {
            ScrollArea::horizontal().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.set_height(theme::size::CONTROL);
                    let Some(id) = self.chosen.part() else {
                        let text = "Click a part to choose it. Double-click a text to write.";
                        ui.label(RichText::new(text).color(p.text_weak));
                        return;
                    };
                    for (at, (step, name)) in inspector::way_to(self.document.now(), id)
                        .into_iter()
                        .enumerate()
                    {
                        if at > 0 {
                            ui.label(RichText::new("›").color(p.text_weak));
                        }
                        if ui.add(Button::new(&name).selected(step == id)).clicked() {
                            self.chosen = Chosen::Parts(vec![step]);
                        }
                    }
                });
            });
        });
    }
}
