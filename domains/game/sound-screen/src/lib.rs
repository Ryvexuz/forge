//! The editor for sound banks, as a panel of Studio.
//!
//! Events, music and mixer settings are in a list, the sounds of an event are
//! a tree, and music is drawn bar by bar. Everything can be heard while it is
//! made, and what plays follows each change. All changes are steps that can be
//! undone, and nothing is written before someone saves.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use game_audio::{EventBank, EventDef, VirtualizeMode};
use game_runtime::world::{BankPart, MusicBank, SoundBank};
use studio_ui::controls::sides::{Side, Sides};
use studio_ui::document::{Contents, Format as _};
use studio_ui::{
    CentralPanel, Command, CommandSet, Context, Frame, Icon, Key, Margin, Modifiers, Palette,
    RichText, Shortcut, Ui, theme,
};

mod document;
mod inspector;
mod library;
mod listen;
mod nodes;
mod outline;
mod sounds;
mod strip;
mod timeline;
mod trial;

pub use library::{Library, Sound, Sounds};
pub use trial::{Open, Trial, Tune};

use document::{BankFormat, Document};
use inspector::Work;
use sounds::SoundsView;
use timeline::Timeline;

/// The ending of sound bank files.
pub const ENDING: &str = "bsbank";

/// What the properties show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Chosen {
    #[default]
    Nothing,
    Event(String),
    Parameter(String),
    Limit(String),
    Segment(String),
    Playlist(String),
    State(String),
    Snapshot(String),
    /// By its place in the bank.
    Transition(usize),
}

impl Chosen {
    fn part(&self) -> Option<BankPart<'_>> {
        Some(match self {
            Self::Nothing | Self::Transition(_) => return None,
            Self::Event(name) => BankPart::Event(name),
            Self::Parameter(name) => BankPart::Parameter(name),
            Self::Limit(name) => BankPart::Limit(name),
            Self::Segment(name) => BankPart::Segment(name),
            Self::Playlist(name) => BankPart::Playlist(name),
            Self::State(name) => BankPart::State(name),
            Self::Snapshot(name) => BankPart::Snapshot(name),
        })
    }

    fn renamed(part: BankPart<'_>, to: &str) -> Self {
        let to = to.to_owned();
        match part {
            BankPart::Event(_) => Self::Event(to),
            BankPart::Parameter(_) => Self::Parameter(to),
            BankPart::Limit(_) => Self::Limit(to),
            BankPart::Segment(_) => Self::Segment(to),
            BankPart::Playlist(_) => Self::Playlist(to),
            BankPart::State(_) => Self::State(to),
            BankPart::Snapshot(_) => Self::Snapshot(to),
        }
    }

    /// What is heard when this is played.
    fn tune(&self) -> Option<Tune> {
        Some(match self {
            Self::Event(name) => Tune::Event(name.clone()),
            Self::Segment(name) | Self::Playlist(name) | Self::State(name) => {
                Tune::Music(name.clone())
            }
            _ => return None,
        })
    }
}

/// An event that plays one of these files at random, or the only one.
fn event_of(name: &str, paths: &[String]) -> Option<EventDef> {
    let mut root = nodes::clip(paths.first()?);
    if paths.len() > 1 {
        nodes::add(&mut root, nodes::ROOT, None, &paths[1..]);
    }
    Some(EventDef {
        name: name.to_owned(),
        bus_name: "effects".to_owned(),
        priority: 128,
        concurrency_group: None,
        virtualize: VirtualizeMode::Disabled,
        volume_db: (0.0, 0.0),
        pitch_st: (0.0, 0.0),
        delay_ms: (0.0, 0.0),
        loop_region: None,
        attenuation: None,
        cone: None,
        reverb_send: 0.0,
        bindings: Vec::new(),
        root,
    })
}

/// Writes a new bank without anything in it. An existing file is not replaced.
pub fn create(root: &Path, path: &str) -> Result<(), String> {
    let file = root.join(path);
    if file.symlink_metadata().is_ok() {
        return Err(format!("`{path}` is already there"));
    }
    let bank = SoundBank {
        events: EventBank {
            version: game_audio::EVENT_FORMAT_VERSION,
            params: BTreeMap::new(),
            concurrency_groups: BTreeMap::new(),
            events: BTreeMap::new(),
        },
        loop_whole_events: Default::default(),
        music: MusicBank::default(),
        snapshots: BTreeMap::new(),
    };
    studio_ui::document::write(&file, &BankFormat::write(&bank)?)
}

/// A bank that is open.
pub struct SoundScreen {
    document: Document,
    library: Library,
    trial: Trial,
    chosen: Chosen,
    commands: CommandSet,
    /// What is typed above the list.
    query: String,
    sounds: SoundsView,
    timeline: Timeline,
    /// The keyboard is on something that Space plays.
    listens: bool,
}

impl SoundScreen {
    /// `path` starts at the project folder `root`.
    pub fn open(root: &Path, path: &str) -> Result<Self, String> {
        let document = Document::open(root, path)?;
        let first = document.now().events.events.keys().next();
        let chosen = first.map_or(Chosen::Nothing, |name| Chosen::Event(name.clone()));
        let new = |id, title: &str| Command::new(id, "Sound", title);
        Ok(Self {
            library: Library::new(root),
            document,
            trial: Trial::default(),
            chosen,
            commands: CommandSet::new([
                new("listen", "Play or Stop")
                    .icon(Icon::Play)
                    .shortcut(Shortcut::plain(Key::Space)),
                new("group", "Put in a Group")
                    .icon(Icon::Folder)
                    .shortcut(Shortcut::ctrl(Key::G)),
                new("make_default", "Play When No Other Fits"),
                new("duplicate", "Duplicate")
                    .icon(Icon::Copy)
                    .shortcut(Shortcut::ctrl(Key::D)),
                new("delete", "Delete")
                    .icon(Icon::Trash)
                    .shortcut(Shortcut::plain(Key::Delete)),
            ]),
            query: String::new(),
            sounds: SoundsView::default(),
            timeline: Timeline::default(),
            listens: false,
        })
    }

    /// Plays through another engine than the computer's output.
    pub fn play_through(&mut self, open: Open) {
        self.trial = Trial::new(open);
    }

    pub fn path(&self) -> &str {
        self.document.path()
    }

    pub fn bank(&self) -> &SoundBank {
        self.document.now()
    }

    pub fn chosen(&self) -> &Chosen {
        &self.chosen
    }

    pub fn choose(&mut self, chosen: Chosen) {
        self.chosen = chosen;
    }

    pub fn trial(&mut self) -> &mut Trial {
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

    /// Writes the bank, in place of what is in the file now.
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
            "listen" => self.play_or_stop(),
            "duplicate" | "delete" if self.sounds.focused => self.command_sounds(id),
            "group" | "make_default" => self.command_sounds(id),
            "delete" => self.delete(),
            "duplicate" => self.duplicate(),
            _ => {}
        }
    }

    fn command_sounds(&mut self, id: &str) {
        if let Chosen::Event(name) = &self.chosen {
            self.sounds.command(id, &mut self.document, name);
        }
    }

    fn play_or_stop(&mut self) {
        let wanted = self.chosen.tune();
        let on = match &wanted {
            Some(Tune::Event(name)) => self.trial.event() == Some(name),
            Some(Tune::Music(name)) => self.trial.music() == Some(name),
            None => true,
        };
        match wanted.filter(|_| !on) {
            Some(tune) => self.trial.play(tune),
            None => self.trial.stop(),
        }
    }

    fn delete(&mut self) {
        let done = match &self.chosen {
            Chosen::Nothing => false,
            Chosen::Transition(index) => {
                let index = *index;
                self.document.edit("Delete Transition", |bank| {
                    if index < bank.music.transitions.len() {
                        bank.music.transitions.remove(index);
                    }
                    Ok(())
                })
            }
            other => {
                let Some(part) = other.part() else {
                    return;
                };
                self.document.edit("Delete", |bank| bank.remove(part))
            }
        };
        if done {
            self.chosen = Chosen::Nothing;
        }
    }

    fn duplicate(&mut self) {
        let Some(part) = self.chosen.part() else {
            return;
        };
        let (from, mut to) = (part.name().to_owned(), String::new());
        let done = self.document.edit("Duplicate", |bank| {
            to = bank.free_name(part);
            match part {
                BankPart::Event(_) => {
                    if let Some(mut copy) = bank.event(&from).cloned() {
                        copy.name.clone_from(&to);
                        bank.events.events.insert(to.clone(), Arc::new(copy));
                        if bank.loop_whole_events.contains(&from) {
                            bank.loop_whole_events.insert(to.clone());
                        }
                    }
                }
                BankPart::Parameter(_) => {
                    if let Some(mut copy) = bank.events.params.get(&from).cloned() {
                        copy.name.clone_from(&to);
                        bank.events.params.insert(to.clone(), copy);
                    }
                }
                BankPart::Limit(_) => {
                    let groups = &mut bank.events.concurrency_groups;
                    if let Some(mut copy) = groups.get(&from).cloned() {
                        copy.name.clone_from(&to);
                        groups.insert(to.clone(), copy);
                    }
                }
                BankPart::Segment(_) => {
                    if let Some(mut copy) = bank.music.segments.get(&from).cloned() {
                        copy.id.clone_from(&to);
                        bank.music.segments.insert(to.clone(), copy);
                    }
                }
                BankPart::Playlist(_) => copy(&mut bank.music.playlists, &from, &to),
                BankPart::State(_) => copy(&mut bank.music.states, &from, &to),
                BankPart::Snapshot(_) => copy(&mut bank.snapshots, &from, &to),
            }
            Ok(())
        });
        if done {
            self.chosen = Chosen::renamed(part, &to);
        }
    }

    /// What was chosen may be gone after a step was undone.
    fn check(&mut self) {
        let bank = self.document.now();
        let there = match &self.chosen {
            Chosen::Transition(at) => *at < bank.music.transitions.len(),
            other => other.part().is_none_or(|part| bank.has(part)),
        };
        if !there {
            self.chosen = Chosen::Nothing;
        }
    }

    /// Show the editor in all the space of `ui`.
    pub fn show(&mut self, ui: &mut Ui, sounds: Sounds<'_>) {
        self.check();
        let ctx = ui.ctx().clone();
        let space =
            |ctx: &Context| ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Space));
        if self.listens && space(&ctx) {
            self.play_or_stop();
        }
        self.document.watch(&ctx);
        self.library.update();
        self.trial.update(trial::Now {
            ctx: &ctx,
            library: &mut self.library,
            sounds,
            bank: self.document.now(),
            path: self.document.path(),
            revision: self.document.revision(),
            changing: self.document.is_changing(),
        });

        // What is chosen here shows in the next frame. A name that is still
        // being typed among the properties belongs to what was chosen before.
        let before = self.chosen.clone();
        let mut next = before.clone();
        let p = Palette::of(ui);
        Sides::new("bank")
            .parts(250.0, 190.0..=460.0)
            .properties(290.0, 230.0..=560.0)
            .show(ui, |ui, side| match side {
                Side::Parts => {
                    if listen::show(ui, &self.document, &mut self.trial, &self.chosen) {
                        self.play_or_stop();
                    }
                    ui.add_space(theme::space::S);
                    let Self {
                        document,
                        trial,
                        query,
                        ..
                    } = self;
                    self.listens = outline::show(ui, document, trial, &mut next, query, sounds);
                }
                Side::Properties => {
                    let mut work = Work {
                        document: &mut self.document,
                        chosen: &mut self.chosen,
                        trial: &mut self.trial,
                        selected: self.sounds.selected(),
                        sounds,
                    };
                    inspector::show(ui, &mut work);
                }
            });
        self.check();
        let mut picked = None;
        CentralPanel::default()
            .frame(Frame::new().fill(p.field))
            .show(ui, |ui| {
                self.banner(ui);
                let mut shown = sounds::Shown {
                    document: &mut self.document,
                    library: &mut self.library,
                    trial: &mut self.trial,
                    sounds,
                };
                match &self.chosen {
                    Chosen::Event(name) => {
                        let (view, commands) = (&mut self.sounds, &mut self.commands);
                        picked = view.show(ui, &mut shown, commands, name);
                    }
                    Chosen::Segment(name) => self.timeline.show(ui, &mut shown, name),
                    _ => hint(ui, "Choose an event or a piece of music on the left."),
                }
            });
        self.listens |= match &self.chosen {
            Chosen::Event(_) => self.sounds.focused,
            Chosen::Segment(_) => self.timeline.focused,
            _ => false,
        };
        if next != before {
            self.chosen = next;
            ctx.request_repaint();
        }
        if let Some(id) = picked {
            self.command(id);
        }
    }

    /// What is wrong, over the sounds.
    fn banner(&mut self, ui: &mut Ui) {
        self.document.banner(ui);
        let p = Palette::of(ui);
        let text = match (&self.document.problem, &self.trial.problem) {
            (Some(problem), _) | (None, Some(problem)) => (problem.as_str(), p.error),
            _ if self.trial.opens() => ("Opening the sound output…", p.text_weak),
            _ if self.trial.waits() => ("Reading files…", p.text_weak),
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
}

fn copy<T: Clone>(map: &mut BTreeMap<String, T>, from: &str, to: &str) {
    if let Some(value) = map.get(from).cloned() {
        map.insert(to.to_owned(), value);
    }
}

fn hint(ui: &mut Ui, text: &str) {
    let weak = Palette::of(ui).text_weak;
    ui.centered_and_justified(|ui| ui.label(RichText::new(text).color(weak)));
}
