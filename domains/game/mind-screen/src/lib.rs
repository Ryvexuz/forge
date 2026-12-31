//! The editor for minds, as a panel of Studio: what a character does and when.
//!
//! The tree is in the middle, with what a node does and when it goes on in each row, and its values
//! on the right. While a game runs, the tree shows what a character is at, and the left side what it
//! knows. All changes are steps that can be undone, and nothing is written before someone saves.

use std::path::Path;

use minds::{Does, MindDef, NodeDef, Taken};
use studio_ui::controls::button::Button;
use studio_ui::controls::choice::choice;
use studio_ui::controls::property::section_heading;
use studio_ui::controls::sides::{Side, Sides};
use studio_ui::document::{Contents, Format};
use studio_ui::egui::{Id, Label};
use studio_ui::{
    CentralPanel, Command, CommandSet, Context, Frame, Icon, Key, Margin, Palette, RichText,
    ScrollArea, Shortcut, Ui, theme,
};

mod document;
mod inspector;
mod outline;
mod ready;
mod watch;
mod words;

use document::{Document, MindFormat};
use outline::Outline;
pub use ready::READY_MADE;
pub use watch::Watch;
use watch::Watched;

/// The ending of the files of minds.
pub const ENDING: &str = "bsmind";

/// Writes a new mind that only has its root. An existing file is not replaced.
pub fn create(root: &Path, path: &str) -> Result<(), String> {
    let file = root.join(path);
    if file.symlink_metadata().is_ok() {
        return Err(format!("`{path}` is already there"));
    }
    studio_ui::document::write(&file, &MindFormat::write(&MindDef::default())?)
}

/// What a mind can name, as far as that is known.
#[derive(Clone, Copy, Debug, Default)]
pub struct Available<'a> {
    /// Paths of the minds in the project.
    pub minds: &'a [String],
    /// Of the figure that has this mind.
    pub clips: &'a [String],
    /// Of the level.
    pub sounds: &'a [String],
    /// Functions of the script that goes with this mind.
    pub tasks: &'a [String],
}

/// Copied nodes, for all minds that are open.
#[derive(Clone)]
struct Copied(Vec<Taken>);

/// A mind that is open.
pub struct MindScreen {
    document: Document,
    outline: Outline,
    /// The first is the one whose values show.
    chosen: Vec<u32>,
    commands: CommandSet,
    /// The keyboard is on the tree.
    listens: bool,
    /// The nodes in the order of the file as it was read or saved.
    order: Vec<u32>,
    watched: Option<Watched>,
    /// The character that is to be shown.
    wanted: Option<String>,
    /// The list of ready-made minds is open.
    starts: bool,
}

fn order(mind: &MindDef) -> Vec<u32> {
    let mut out = Vec::new();
    mind.root.walk(&mut |node| out.push(node.id));
    out
}

/// Takes nodes away and chooses what is next to them.
fn delete(document: &mut Document, chosen: &mut Vec<u32>, ids: &[u32]) {
    let mind = document.now();
    let ids = mind.outermost(ids);
    let next = ids.first().and_then(|id| {
        let (parent, at) = mind.parent_of(*id)?;
        let left = |node: &&NodeDef| !ids.contains(&node.id);
        let after = parent.children().iter().skip(at).find(left);
        let before = || parent.children().iter().take(at).rfind(left);
        Some(after.or_else(before).unwrap_or(parent).id)
    });
    if ids.is_empty() {
        return;
    }
    let done = document.edit("Delete", |mind| {
        mind.take(&ids);
        Ok(())
    });
    if let Some(next) = next.filter(|_| done) {
        *chosen = vec![next];
    }
}

impl MindScreen {
    /// `path` starts at the project folder `root`.
    pub fn open(root: &Path, path: &str) -> Result<Self, String> {
        let document = Document::open(root, path)?;
        let new = |id, title: &str| Command::new(id, "Mind", title);
        let shift = Shortcut::ctrl_shift;
        Ok(Self {
            order: order(document.now()),
            chosen: vec![document.now().root.id],
            document,
            outline: Outline::default(),
            commands: CommandSet::new([
                new("parent", "Choose What It Is Below").shortcut(Shortcut::plain(Key::U)),
                new("duplicate", "Duplicate")
                    .icon(Icon::Copy)
                    .shortcut(Shortcut::ctrl(Key::D)),
                new("copy_nodes", "Copy").shortcut(shift(Key::C)),
                new("paste_nodes", "Paste").shortcut(shift(Key::V)),
                new("wrap_first", "Put below First That Can").shortcut(Shortcut::ctrl(Key::R)),
                new("wrap_all", "Put below One After the Other").shortcut(Shortcut::ctrl(Key::L)),
                new("delete", "Delete").icon(Icon::Trash),
            ]),
            listens: false,
            watched: None,
            wanted: None,
            starts: true,
        })
    }

    pub fn path(&self) -> &str {
        self.document.path()
    }

    pub fn mind(&self) -> &MindDef {
        self.document.now()
    }

    /// The ids of the chosen nodes. The values of the first show.
    pub fn chosen(&self) -> &[u32] {
        &self.chosen
    }

    pub fn choose(&mut self, ids: Vec<u32>) {
        self.chosen = ids;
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

    /// Writes the mind, in place of what is in the file now.
    pub fn save(&mut self) -> Result<(), String> {
        self.document.save()?;
        self.order = order(self.document.now());
        Ok(())
    }

    /// Files may have changed while another program had the keyboard.
    pub fn refresh(&mut self) {
        self.document.look_again();
    }

    /// The character that somebody asked to see, by its name.
    pub fn wanted(&self) -> Option<&str> {
        self.wanted.as_deref()
    }

    /// Shows what a character of a running game is at, or nothing. Call this in every frame.
    pub fn watch(&mut self, watch: Option<Watch>) {
        self.watched = watch.map(|watch| Watched::new(watch, &self.order));
    }

    /// Whether a node goes on in the character that is shown.
    pub fn is_running(&self, id: u32) -> bool {
        (self.watched.as_ref()).is_some_and(|watched| watched.is_running(id))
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
        let ids = self.chosen.clone();
        match id {
            "undo" => self.document.undo(),
            "redo" => self.document.redo(),
            "parent" => {
                let parent = ids.first().and_then(|id| self.mind().parent_of(*id));
                if let Some((parent, _)) = parent {
                    self.chosen = vec![parent.id];
                }
            }
            "duplicate" => self.duplicate(&ids),
            "delete" => delete(&mut self.document, &mut self.chosen, &ids),
            "wrap_first" => self.wrap(&ids, "first"),
            "wrap_all" => self.wrap(&ids, "all"),
            _ => {}
        }
    }

    fn duplicate(&mut self, ids: &[u32]) {
        let mut new = Vec::new();
        let done = self.document.edit("Duplicate", |mind| {
            let ids = mind.outermost(ids);
            let last = *ids.last().ok_or("the root cannot be doubled")?;
            let copies = mind.copy(&ids);
            let (parent, at) = mind.parent_of(last).ok_or("the node is gone")?;
            let parent = parent.id;
            new = mind.insert(parent, at + 1, copies)?;
            Ok(())
        });
        if done {
            self.chosen = new;
        }
    }

    fn wrap(&mut self, ids: &[u32], word: &str) {
        let mut new = 0;
        let done = self.document.edit("Put Below", |mind| {
            new = mind.wrap(ids, Does::usual(word).ok_or("unknown")?)?;
            Ok(())
        });
        if done {
            self.chosen = vec![new];
        }
    }

    /// Copies go to other minds, too, so the interface keeps them.
    fn clipboard(&mut self, ctx: &Context, id: &str) {
        let key = Id::unique("copied nodes of minds");
        match id {
            "copy_nodes" => {
                let mind = self.document.now();
                let mut all = mind.copy(&self.chosen);
                if all.is_empty() && self.chosen.contains(&mind.root.id) {
                    all = vec![mind.root.clone().into()];
                }
                ctx.data_mut(|data| data.insert_temp(key, Copied(all)));
            }
            "paste_nodes" => {
                let copied = ctx.data(|data| data.get_temp::<Copied>(key));
                if let Some(Copied(new)) = copied.filter(|copied| !copied.0.is_empty()) {
                    outline::add(&mut self.document, &mut self.chosen, "Paste", new);
                }
            }
            _ => {}
        }
    }

    /// What was chosen may be gone after a step was undone.
    fn check(&mut self) {
        let mind = self.document.now();
        self.chosen.retain(|id| mind.get(*id).is_some());
    }

    /// Show the editor in all the space of `ui`. `characters` are the names of those in a running
    /// game that have this mind.
    pub fn show(&mut self, ui: &mut Ui, available: Available<'_>, characters: &[String]) {
        let ctx = ui.ctx().clone();
        if self.listens {
            for id in self.commands.take_shortcuts(&ctx) {
                self.command(id);
                self.clipboard(&ctx, id);
            }
        }
        self.check();
        self.document.watch(&ctx);
        // Values that are still being typed belong to what was chosen before, so a new choice counts
        // afterwards.
        let before = self.chosen.clone();
        let mut next = before.clone();
        Sides::new("mind")
            .properties(330.0, 250.0..=600.0)
            .show(ui, |ui, side| match side {
                Side::Parts => self.left(ui, characters),
                Side::Properties => {
                    let first = self.chosen.first().copied();
                    if !inspector::show(ui, &mut self.document, available, first) {
                        let weak = Palette::of(ui).text_weak;
                        ui.label(RichText::new("Choose a node to see its values.").color(weak));
                    }
                }
            });
        let p = Palette::of(ui);
        CentralPanel::default()
            .frame(Frame::new().fill(p.panel))
            .show(ui, |ui| {
                self.banner(ui);
                self.bar(ui, &mut next);
                let mut run = None;
                self.listens = self.outline.show(
                    ui,
                    &mut self.document,
                    &mut next,
                    self.watched.as_ref(),
                    &mut self.commands,
                    &mut run,
                );
                if let Some(id) = run {
                    self.chosen.clone_from(&next);
                    self.command(id);
                    self.clipboard(ui.ctx(), id);
                    next.clone_from(&self.chosen);
                }
            });
        if next != before {
            self.chosen = next;
            ctx.request_repaint();
        }
        self.check();
    }

    /// What is wrong, over the tree.
    fn banner(&mut self, ui: &mut Ui) {
        self.document.banner(ui);
        let p = Palette::of(ui);
        let outdated = (self.watched.as_ref()).is_some_and(|watched| watched.outdated);
        let (text, ink) = match &self.document.problem {
            Some(problem) => (problem.as_str(), p.error),
            None if outdated => (
                "The game that runs has another version of this mind.",
                p.text_weak,
            ),
            None => return,
        };
        let bar = Frame::new()
            .fill(p.bar)
            .inner_margin(Margin::symmetric(8, 4));
        bar.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).color(ink));
        });
    }

    fn bar(&mut self, ui: &mut Ui, next: &mut Vec<u32>) {
        let p = Palette::of(ui);
        let bar = Frame::new()
            .fill(p.bar)
            .inner_margin(Margin::symmetric(4, 2));
        bar.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let add = ui.add(Button::new("Add").icon(Icon::Plus));
                if let Some(word) = outline::kinds(&add, "Add")
                    && let Some(new) = words::new_node(word)
                {
                    outline::add(&mut self.document, next, "Add", vec![new.into()]);
                }
                let text = match next.len() {
                    0 | 1 => "It goes below the chosen one, or after it.".to_owned(),
                    many => format!("{many} are chosen."),
                };
                ui.label(RichText::new(text).color(p.text_weak));
            });
        });
    }

    fn left(&mut self, ui: &mut Ui, characters: &[String]) {
        ScrollArea::vertical()
            .id_salt("mind left")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if !characters.is_empty() {
                    self.life(ui, characters);
                    return;
                }
                // They take the place of what is there, in one step.
                self.starts = section_heading(ui, "Start From", self.starts);
                let mut taken = None;
                if self.starts {
                    ui.horizontal_wrapped(|ui| {
                        for (name, says, text) in &READY_MADE {
                            if ui.add(Button::new(name)).on_hover_text(*says).clicked() {
                                taken = Some((name, text));
                            }
                        }
                    });
                }
                if let Some((name, text)) = taken {
                    self.document.edit(name, |mind| {
                        *mind = MindDef::from_json(text)?;
                        Ok(())
                    });
                    self.outline = Outline::default();
                    self.chosen = vec![self.document.now().root.id];
                }
                ui.add_space(theme::space::M);
                let weak = Palette::of(ui).text_weak;
                let text = "Give this file to objects as their mind. While the level is played, what \
                            they do and know shows here.";
                ui.label(RichText::new(text).color(weak));
            });
    }

    /// What somebody in the running game knows.
    fn life(&mut self, ui: &mut Ui, characters: &[String]) {
        let p = Palette::of(ui);
        let names: Vec<&str> = characters.iter().map(String::as_str).collect();
        let shown = self.watched.as_ref().map(|watched| watched.name.clone());
        let shown = shown.or_else(|| self.wanted.clone());
        let at = names
            .iter()
            .position(|name| Some(*name) == shown.as_deref());
        let mut at = [at.unwrap_or(0)];
        let width = ui.available_width();
        if choice(ui, "Character", &names, &mut at, width)
            .edit
            .value_changed()
        {
            self.wanted = Some(names[at[0]].to_owned());
        }
        ui.add_space(theme::space::S);
        section_heading(ui, "Knows", true);
        let Some(watched) = &self.watched else {
            return;
        };
        for (name, value) in &watched.known {
            ui.horizontal(|ui| {
                ui.label(RichText::new(name).color(p.text_weak));
                ui.add(Label::new(value).truncate());
            });
        }
        if watched.known.is_empty() {
            ui.label(RichText::new("Nothing yet").color(p.text_weak));
        }
    }
}
