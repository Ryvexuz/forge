//! The editor for decals, as a panel of Studio.
//!
//! The decal lies on the ground in the middle, drawn as the game draws it, or
//! as the track of something that went round a bend. All changes are steps
//! that can be undone, and nothing is written before someone saves.

use std::path::Path;

use decals::{DecalDef, READY_MADE};
use studio_ui::controls::button::Button;
use studio_ui::controls::property::PropertyGrid;
use studio_ui::controls::property::section_heading;
use studio_ui::controls::sides::{Side, Sides};
use studio_ui::document::{Contents, Format};
use studio_ui::{
    CentralPanel, Command, CommandSet, Frame, Key, Margin, Palette, RichText, Shortcut, TextureId,
    Ui, theme, vec2,
};

mod inspector;
mod trial;

pub use trial::{Lies, Setting, Trial};

/// The ending of decal files.
pub const ENDING: &str = "bsdecal";

/// Decals as files that are open in an editor.
pub struct DecalFormat;

type Document = studio_ui::document::Document<DecalFormat>;

impl Format for DecalFormat {
    type Content = DecalDef;
    type Error = String;

    fn read(text: &str) -> Result<DecalDef, String> {
        DecalDef::from_json(text)
    }

    fn write(decal: &DecalDef) -> Result<String, String> {
        decal.to_json()
    }

    fn check(decal: &DecalDef) -> Result<(), String> {
        decal.check()
    }

    fn words(error: &String) -> String {
        error.clone()
    }

    fn describe() -> String {
        DecalDef::describe()
    }
}

/// Writes a new decal without a picture. An existing file is not replaced.
pub fn create(root: &Path, path: &str) -> Result<(), String> {
    let file = root.join(path);
    if file.symlink_metadata().is_ok() {
        return Err(format!("`{path}` is already there"));
    }
    studio_ui::document::write(&file, &DecalFormat::write(&DecalDef::default())?)
}

/// A decal that is open.
pub struct DecalScreen {
    document: Document,
    library: effect_screen::Pictures,
    trial: Trial,
    commands: CommandSet,
    /// The keyboard is on the picture.
    listens: bool,
    /// The list of ready-made decals is open.
    starts: bool,
}

impl DecalScreen {
    /// `path` starts at the project folder `root`.
    pub fn open(root: &Path, path: &str) -> Result<Self, String> {
        let new = |id, title: &str| Command::new(id, "Decal", title);
        Ok(Self {
            document: Document::open(root, path)?,
            library: effect_screen::Pictures::new(root, effect_screen::read_picture),
            trial: Trial::default(),
            commands: CommandSet::new([
                new("frame", "Show All of It").shortcut(Shortcut::plain(Key::F)),
                new("another", "Another One").shortcut(Shortcut::plain(Key::R)),
            ]),
            listens: false,
            starts: true,
        })
    }

    pub fn path(&self) -> &str {
        self.document.path()
    }

    pub fn decal(&self) -> &DecalDef {
        self.document.now()
    }

    /// Changes with every change of [`Self::decal`].
    pub fn revision(&self) -> u64 {
        self.document.revision()
    }

    /// The decal as it lies there.
    pub fn trial(&self) -> &Trial {
        &self.trial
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

    /// Writes the decal, in place of what is in the file now.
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
            "frame" => self.trial.look_at_all(),
            "another" => self.trial.another(),
            _ => {}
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
        self.document.watch(&ctx);
        self.trial.update(
            &ctx,
            &mut self.library,
            self.document.path(),
            self.document.now(),
            self.document.revision(),
        );
        let p = Palette::of(ui);
        Sides::new("decal")
            .properties(310.0, 240.0..=600.0)
            .show(ui, |ui, side| match side {
                Side::Parts => self.setting(ui),
                Side::Properties => inspector::show(ui, &mut self.document, pictures),
            });
        CentralPanel::default()
            .frame(Frame::new().fill(p.field))
            .show(ui, |ui| {
                self.banner(ui);
                let size = ui.available_size().max(vec2(1.0, 1.0));
                let response = self.trial.view.show(ui, "Decal", size, picture);
                if response.double_clicked() {
                    self.trial.look_at_all();
                }
                if response.clicked() || response.drag_started() {
                    response.request_focus();
                }
                self.listens = response.has_focus();
            });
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

    /// How the decal is tried. None of it is in the file.
    fn setting(&mut self, ui: &mut Ui) {
        let mut setting = self.trial.setting;
        PropertyGrid::new("Try It").show(ui, |rows| {
            let names = Lies::ALL.map(|(name, _)| name);
            let now = Lies::ALL.iter().position(|(_, lies)| *lies == setting.lies);
            let mut values = [now.unwrap_or(0)];
            if rows
                .choice("Shows", &mut values, &names, None)
                .value_changed()
            {
                setting.lies = Lies::ALL[values[0]].1;
            }
            let mut values = [setting.night];
            if rows.toggle("Night", &mut values, None).value_changed() {
                setting.night = values[0];
            }
        });
        ui.add_space(theme::space::S);
        self.trial.set(setting);
        // They take the place of what is there, in one step.
        self.starts = section_heading(ui, "Start From", self.starts);
        let mut taken = None;
        if self.starts {
            ui.horizontal_wrapped(|ui| {
                for ready in READY_MADE {
                    if ui.add(Button::new(ready.name)).clicked() {
                        taken = Some(ready);
                    }
                }
            });
        }
        let Some(ready) = taken else {
            return;
        };
        // Its pictures go into the folder of the decal.
        match ready.bring(self.document.folder()) {
            Ok(def) => {
                self.document.edit(ready.name, |decal| {
                    *decal = def;
                    Ok(())
                });
                self.library.refresh();
                self.trial.look_again();
            }
            Err(problem) => self.document.problem = Some(problem),
        }
    }
}
