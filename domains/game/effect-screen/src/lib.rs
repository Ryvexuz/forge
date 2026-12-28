//! The editor for particle effects, as a panel of Studio.
//!
//! The effect burns in the middle, drawn as the game draws it, and follows
//! every change without starting over. Its emitters are in a list, and
//! everything about them is beside it. All changes are steps that can be
//! undone, and nothing is written before someone saves.

use std::path::Path;

use studio_ui::controls::button::Button;
use studio_ui::controls::number::NumberSpec;
use studio_ui::controls::property::PropertyGrid;
use studio_ui::controls::sides::{Side, Sides};
use studio_ui::document::Contents;
use studio_ui::document::Format as _;
use studio_ui::units::Unit;
use studio_ui::{
    CentralPanel, Command, CommandSet, Frame, Icon, Key, Margin, Palette, RichText, Shortcut,
    TextureId, Ui, theme, vec2,
};
use vfx::{EffectDef, EmitterDef};

mod document;
mod inspector;
mod outline;
mod trial;

pub use trial::{
    Library as Pictures, Light, Moves, Setting, Trial, picture_paths, read as read_picture,
};

use document::{Document, EffectFormat};
use inspector::Work;
use trial::{Library, Now};

/// The ending of effect files.
pub const ENDING: &str = "bsfx";

/// What the properties show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Chosen {
    #[default]
    Effect,
    Emitter(String),
}

/// A name that no emitter has yet: `smoke`, `smoke_2` and so on.
fn free_name(effect: &EffectDef, wanted: &str) -> String {
    let free = |name: &String| effect.emitters.iter().all(|e| e.name != *name);
    let mut names =
        std::iter::once(wanted.to_owned()).chain((2..).map(|number| format!("{wanted}_{number}")));
    names.find(free).unwrap_or_default()
}

/// Gives an emitter another name everywhere.
fn rename(effect: &mut EffectDef, from: &str, to: &str) -> Result<(), String> {
    if to.is_empty() {
        return Err("an emitter needs a name".to_owned());
    }
    for emitter in &mut effect.emitters {
        if emitter.name == from {
            emitter.name = to.to_owned();
        }
        if let Some(after) = &mut emitter.after
            && after.emitter == from
        {
            after.emitter = to.to_owned();
        }
    }
    Ok(())
}

fn remove(effect: &mut EffectDef, name: &str) -> Result<(), String> {
    let mut others = effect.emitters.iter();
    let after = others.find(|e| (e.after.as_ref()).is_some_and(|after| after.emitter == name));
    if let Some(other) = after {
        return Err(format!("`{}` appears after `{name}`", other.name));
    }
    effect.emitters.retain(|emitter| emitter.name != name);
    if effect.emitters.is_empty() {
        return Err("an effect needs an emitter".to_owned());
    }
    Ok(())
}

/// Writes a new effect of soft puffs. An existing file is not replaced.
pub fn create(root: &Path, path: &str) -> Result<(), String> {
    let file = root.join(path);
    if file.symlink_metadata().is_ok() {
        return Err(format!("`{path}` is already there"));
    }
    let effect = EffectDef {
        warm_up: 0.0,
        emitters: vec![EmitterDef::new("puffs")],
    };
    studio_ui::document::write(&file, &EffectFormat::write(&effect)?)
}

/// An effect that is open.
pub struct EffectScreen {
    document: Document,
    library: Library,
    trial: Trial,
    chosen: Chosen,
    commands: CommandSet,
    /// The keyboard is on the picture or on an emitter.
    listens: bool,
}

impl EffectScreen {
    /// `path` starts at the project folder `root`.
    pub fn open(root: &Path, path: &str) -> Result<Self, String> {
        let document = Document::open(root, path)?;
        let first = document.now().emitters.first();
        let chosen = first.map_or(Chosen::Effect, |e| Chosen::Emitter(e.name.clone()));
        let new = |id, title: &str| Command::new(id, "Effect", title);
        Ok(Self {
            document,
            library: Library::new(root, trial::read),
            trial: Trial::default(),
            chosen,
            commands: CommandSet::new([
                new("pause", "Pause or Go On")
                    .icon(Icon::Pause)
                    .shortcut(Shortcut::plain(Key::Space)),
                new("restart", "Start Over")
                    .icon(Icon::SkipBack)
                    .shortcut(Shortcut::plain(Key::R)),
                new("let_end", "Let It End").icon(Icon::Stop),
                new("frame", "Show All of It").shortcut(Shortcut::plain(Key::F)),
                new("hide", "Hide or Show")
                    .icon(Icon::Visible)
                    .shortcut(Shortcut::plain(Key::H)),
                new("alone", "Show Only This"),
                new("duplicate", "Duplicate")
                    .icon(Icon::Copy)
                    .shortcut(Shortcut::ctrl(Key::D)),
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

    pub fn effect(&self) -> &EffectDef {
        self.document.now()
    }

    /// Changes with every change of [`Self::effect`].
    pub fn revision(&self) -> u64 {
        self.document.revision()
    }

    pub fn chosen(&self) -> &Chosen {
        &self.chosen
    }

    pub fn choose(&mut self, chosen: Chosen) {
        self.chosen = chosen;
    }

    /// The effect as it burns.
    pub fn trial(&self) -> &Trial {
        &self.trial
    }

    pub fn trial_mut(&mut self) -> &mut Trial {
        &mut self.trial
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

    /// Writes the effect, in place of what is in the file now.
    pub fn save(&mut self) -> Result<(), String> {
        self.document.save()
    }

    /// Files may have changed while another program had the keyboard.
    pub fn refresh(&mut self) {
        self.library.refresh();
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
            "pause" => self.trial.paused ^= true,
            "restart" => self.trial.restart(),
            "let_end" => self.trial.let_end(),
            "frame" => self.trial.look_at_all(),
            _ => {
                if let Chosen::Emitter(name) = &self.chosen {
                    let name = name.clone();
                    self.command_emitter(id, &name);
                }
            }
        }
    }

    fn command_emitter(&mut self, id: &str, name: &str) {
        match id {
            "hide" => {
                if !self.trial.hidden.remove(name) {
                    self.trial.hidden.insert(name.to_owned());
                }
            }
            "alone" => {
                let others = self.document.now().emitters.iter();
                let others = others.map(|e| e.name.clone()).filter(|e| e != name);
                let others = others.collect();
                // Once more shows all of them again.
                self.trial.hidden = if self.trial.hidden == others {
                    Default::default()
                } else {
                    others
                };
            }
            "duplicate" => {
                let mut to = String::new();
                let done = self.document.edit("Duplicate", |effect| {
                    to = free_name(effect, name);
                    let at = effect.emitters.iter().position(|e| e.name == name);
                    if let Some(at) = at {
                        let mut copy = effect.emitters[at].clone();
                        copy.name.clone_from(&to);
                        effect.emitters.insert(at + 1, copy);
                    }
                    Ok(())
                });
                if done {
                    self.chosen = Chosen::Emitter(to);
                }
            }
            "delete" => {
                let emitters = &self.document.now().emitters;
                let at = emitters.iter().position(|e| e.name == name).unwrap_or(0);
                let done = self.document.edit("Delete", |effect| remove(effect, name));
                if done {
                    let emitters = &self.document.now().emitters;
                    let next = emitters.get(at).or(emitters.last());
                    self.chosen = next.map_or(Chosen::Effect, |e| Chosen::Emitter(e.name.clone()));
                }
            }
            _ => {}
        }
    }

    /// What was chosen may be gone after a step was undone.
    fn check(&mut self) {
        if let Chosen::Emitter(name) = &self.chosen
            && !self.document.now().emitters.iter().any(|e| e.name == *name)
        {
            self.chosen = Chosen::Effect;
        }
    }

    /// Show the editor in all the space of `ui`. `pictures` are the paths of
    /// the textures in the project, and `picture` is of [`Trial::scene`].
    pub fn show(&mut self, ui: &mut Ui, pictures: &[String], picture: Option<TextureId>) {
        let ctx = ui.ctx().clone();
        if self.listens {
            for id in self.commands.take_shortcuts(&ctx) {
                self.command(id);
            }
        }
        self.check();
        let passed = ctx.input(|input| f64::from(input.stable_dt));
        self.document.watch(&ctx);
        let now = Now {
            path: self.document.path(),
            revision: self.document.revision(),
        };
        let effect = self.document.now();
        self.trial.update(&ctx, &mut self.library, effect, now);
        self.trial.advance(&ctx, passed);

        let p = Palette::of(ui);
        // What is chosen here shows in the next frame. A name that is still
        // being typed among the properties belongs to what was chosen before.
        let before = self.chosen.clone();
        let mut next = before.clone();
        Sides::new("effect")
            .properties(310.0, 240.0..=600.0)
            .show(ui, |ui, side| match side {
                Side::Parts => {
                    self.setting(ui);
                    ui.add_space(theme::space::S);
                    self.listens =
                        outline::show(ui, &mut self.document, &mut self.trial, &mut next);
                }
                Side::Properties => {
                    let mut work = Work {
                        document: &mut self.document,
                        chosen: &mut self.chosen,
                        pictures,
                    };
                    inspector::show(ui, &mut work);
                }
            });
        CentralPanel::default()
            .frame(Frame::new().fill(p.field))
            .show(ui, |ui| {
                self.banner(ui);
                self.transport(ui);
                let size = ui.available_size().max(vec2(1.0, 1.0));
                let response = self.trial.view.show(ui, "Effect", size, picture);
                if response.double_clicked() {
                    self.trial.look_at_all();
                }
                if response.clicked() || response.drag_started() {
                    response.request_focus();
                }
                self.listens |= response.has_focus();
            });
        if next != before {
            self.chosen = next;
            ctx.request_repaint();
        }
        self.check();
    }

    /// What is wrong, over the picture.
    fn banner(&mut self, ui: &mut Ui) {
        self.document.banner(ui);
        let p = Palette::of(ui);
        let text = match (&self.document.problem, &self.trial.problem) {
            (Some(problem), _) | (None, Some(problem)) => (problem.as_str(), p.error),
            _ if self.trial.waiting() => ("Reading pictures…", p.text_weak),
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

    fn transport(&mut self, ui: &mut Ui) {
        let p = Palette::of(ui);
        let bar = Frame::new()
            .fill(p.bar)
            .inner_margin(Margin::symmetric(4, 2));
        let mut picked = None;
        bar.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (icon, name) = if self.trial.paused {
                    (Icon::Play, "Go On")
                } else {
                    (Icon::Pause, "Pause")
                };
                for (id, icon, name) in [
                    ("pause", icon, name),
                    ("restart", Icon::SkipBack, "Start Over"),
                    ("let_end", Icon::Stop, "Let It End"),
                ] {
                    if ui.add(Button::icon_only(icon, name)).clicked() {
                        picked = Some(id);
                    }
                }
                let paused = self.trial.paused;
                ui.add_enabled_ui(paused, |ui| {
                    if ui
                        .add(Button::icon_only(Icon::StepForward, "One Step"))
                        .clicked()
                    {
                        self.trial.step();
                    }
                });
                ui.add_space(theme::space::S);
                let count = self.trial.running().map_or(0, vfx::Running::count);
                let text = format!("{count} particles, {:.2} ms", self.trial.took());
                ui.label(RichText::new(text).color(p.text_weak));
            });
        });
        if let Some(id) = picked {
            self.command(id);
        }
    }

    /// How the effect is tried. None of it is in the file.
    fn setting(&mut self, ui: &mut Ui) {
        let setting = &mut self.trial.setting;
        let before = setting.clone();
        PropertyGrid::new("Try It").show(ui, |rows| {
            let names = Moves::ALL.map(|(name, _)| name);
            let now = Moves::ALL.iter().position(|(_, m)| *m == setting.moves);
            let mut values = [now.unwrap_or(0)];
            if rows
                .choice("Moves", &mut values, &names, None)
                .value_changed()
            {
                setting.moves = Moves::ALL[values[0]].1;
            }
            let names = Light::ALL.map(|(name, _)| name);
            let now = Light::ALL.iter().position(|(_, l)| *l == setting.light);
            let mut values = [now.unwrap_or(0)];
            if rows
                .choice("Light", &mut values, &names, None)
                .value_changed()
            {
                setting.light = Light::ALL[values[0]].1;
            }
            let metres = NumberSpec::length().decimals(0, 2);
            let mut values = [f64::from(setting.height)];
            let spec = metres.range(0.0, 50.0);
            if rows
                .number("Height", &mut values, spec, Some(0.0))
                .value_changed()
            {
                setting.height = values[0] as f32;
            }
            let mut values = [f64::from(setting.wind)];
            let spec = metres.unit(Unit::SPEED).range(-50.0, 50.0);
            if rows
                .number("Wind", &mut values, spec, Some(0.0))
                .value_changed()
            {
                setting.wind = values[0] as f32;
            }
            let mut values = [setting.speed];
            let spec = NumberSpec::percent().range(0.05, 4.0);
            if rows
                .number("Speed", &mut values, spec, Some(1.0))
                .value_changed()
            {
                setting.speed = values[0];
            }
            let mut values = [setting.ground];
            if rows.toggle("Ground", &mut values, None).value_changed() {
                setting.ground = values[0];
            }
        });
        if *setting != before {
            self.trial.view.changes += 1;
        }
    }
}
