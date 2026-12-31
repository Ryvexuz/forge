//! The editor for cutscenes, as a panel of Studio.
//!
//! Tracks are on the left and what lies on them is on a timeline beside them,
//! with curves below it. A [`Stage`] shows every time of it, in the level or
//! anywhere else, and says where things are when they become keys. All changes
//! are steps that can be undone, and nothing is written before someone saves.
//!
//! `docs/CUTSCENES.md` says how it is used, and `docs/PROFESSIONALS.md` how it
//! compares to other tools.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use sequence::{Curve, Ends, Playhead, Sequence, SequenceDef};
use sound_screen::{Library, Sounds};
use studio_ui::controls::menu::menu_button;
use studio_ui::controls::ruler::TimeView;
use studio_ui::controls::toolbar::toolbar;
use studio_ui::document::Contents;
use studio_ui::{
    CentralPanel, Command, CommandSet, Context, Frame, Icon, Margin, Palette, Panel, RichText, Ui,
    theme,
};
use words::Book;

mod commands;
mod curves;
mod doing;
mod film;
mod heard;
mod inspector;
mod lanes;
mod list;
mod ops;
mod others;
mod paths;
mod questions;
mod rows;
mod ruler;
mod shots;
mod stage;
mod time;

pub use film::{Chosen, CurveId, Film, Item, Keys, Kind};
pub use rows::RowId;
pub use stage::{Ear, Moved, Now, Place, Rehearsal, Stage, Thing, ValueKind};
pub use time::{Shown, Snap};

use curves::CurvePane;
use film::Document;
use heard::Heard;
pub use heard::Open as OpenEngine;
use lanes::Lanes;
use list::List;
use others::Others;
use questions::Question;
use rows::{Filter, Row};
use shots::Shots;
use time::Clock;

/// The ending of sequence files.
pub const ENDING: &str = "bsseq";

/// Paths in the project, for what a sequence can name.
#[derive(Clone, Copy, Debug, Default)]
pub struct Files<'a> {
    pub sequences: &'a [String],
    pub sounds: &'a [String],
    pub banks: &'a [String],
    pub models: &'a [String],
    /// The names of the prefabs that the level has, not paths.
    pub prefabs: &'a [String],
    /// The paths of the sounds that the level has names for. Sound banks may
    /// use them.
    pub sound_names: Option<&'a BTreeMap<String, String>>,
    /// The texts of the game in all its languages.
    pub words: Option<&'a Arc<Book>>,
}

/// What the editor needs from around it.
pub struct Around<'a> {
    pub stage: &'a mut dyn Stage,
    pub files: Files<'a>,
    /// Whether keys without Ctrl and Alt are for this editor.
    pub active: bool,
}

/// Writes a new sequence. An existing file is not replaced.
pub fn create(root: &Path, path: &str) -> Result<(), String> {
    let file = root.join(path);
    if file.symlink_metadata().is_ok() {
        return Err(format!("`{path}` is already there"));
    }
    studio_ui::document::write(&file, &SequenceDef::default().to_json()?)
}

/// The playhead while it moves on its own.
struct Run {
    head: Playhead,
    /// The part that it plays, in seconds.
    range: (f64, f64),
}

/// Lengths of clips by role, model and name.
type ClipLengths = BTreeMap<(String, Option<String>), Vec<(String, f32)>>;

/// A sequence that is open.
pub struct SequenceScreen {
    document: Document,
    chosen: Chosen,
    /// The tracks that are chosen, if nothing on them is.
    tracks: BTreeSet<RowId>,
    /// The track that the keyboard is on.
    cursor: Option<RowId>,
    /// The curves in the lower part, until others are chosen above it.
    pinned: Vec<CurveId>,
    /// Curves as they were when somebody wanted to compare, by the names of
    /// their tracks.
    kept: BTreeMap<String, Curve>,
    open: BTreeSet<String>,
    filter: Filter,
    /// Roles that are the only ones to be seen and heard for a while.
    only: BTreeSet<String>,

    /// Seconds from the beginning.
    time: f64,
    run: Option<Run>,
    /// How fast it plays when it does.
    speed: f64,
    /// The ways that the playhead went in this frame.
    ways: Vec<(f64, f64, bool)>,
    range: Option<(f64, f64)>,
    again: bool,
    preview: bool,
    through_camera: bool,
    record: bool,
    /// The last movement that became keys, and the step that it is.
    recording: Option<(u64, u64)>,
    shown: Shown,
    snap: Snap,
    /// What happens to the things beside those that are moved.
    others: Others,
    follow: bool,
    /// Where something snapped to, to be shown while it is dragged.
    guide: Option<f64>,

    /// In frames.
    view: TimeView,
    framed: bool,
    lanes: Lanes,
    list: List,
    curves: Option<CurvePane>,
    details: bool,
    question: Option<Question>,
    /// How everything was before a number in the properties was dragged.
    before: Option<(Film, Chosen)>,

    shots: Shots,
    library: Library,
    heard: Heard,
    clips: ClipLengths,
    /// The revision whose clips are all among them.
    learnt: u64,
    /// The sequence as the stage shows it: the last one that made sense.
    made: Option<Arc<Sequence>>,
    /// What it was made from.
    made_of: (u64, BTreeSet<String>),
    /// Why the newest one makes no sense.
    broken: Option<String>,
    looked: f64,
    layout: Layout,
    commands: CommandSet,
    /// The clock of the interface when the last frame began.
    clock: Option<f64>,
    /// A sequence that somebody wants to see.
    wanted: Option<String>,
    /// Whether the stage shows this sequence.
    staged: bool,
    /// Who is to play which role from now on.
    casting: Vec<Casting>,
}

/// A change of who plays a role.
enum Casting {
    /// The role, and what is to play it.
    Give(String, Option<String>),
    /// A role has another name now.
    Renamed(String, String),
}

/// The tracks as they are shown, until something changes.
#[derive(Default)]
struct Layout {
    rows: Arc<Vec<Row>>,
    /// The lane of items that are not on the first one.
    lane_of: BTreeMap<Item, usize>,
    /// The times of the keys on a track, rising.
    times: BTreeMap<RowId, Arc<Vec<f32>>>,
    made_of: Option<(u64, u64, u64, Filter, BTreeSet<String>)>,
    /// The path in the project of each sound file that the sequence names, for the revision
    /// `heard_of`. `None` for one outside the project.
    heard: BTreeMap<String, Option<String>>,
    heard_of: u64,
}

impl SequenceScreen {
    /// `path` starts at the project folder `root`.
    pub fn open(root: &Path, path: &str) -> Result<Self, String> {
        let document = Document::open(root, path)?;
        let mut screen = Self {
            chosen: Chosen::default(),
            tracks: BTreeSet::new(),
            cursor: None,
            pinned: Vec::new(),
            kept: BTreeMap::new(),
            open: BTreeSet::new(),
            filter: Filter::default(),
            only: BTreeSet::new(),
            time: 0.0,
            run: None,
            speed: 1.0,
            ways: Vec::new(),
            range: None,
            again: false,
            preview: true,
            through_camera: false,
            record: false,
            recording: None,
            shown: Shown::default(),
            snap: Snap::default(),
            others: Others::default(),
            follow: true,
            guide: None,
            view: TimeView::default(),
            framed: false,
            lanes: Lanes::default(),
            list: List::default(),
            curves: None,
            details: true,
            question: None,
            before: None,
            shots: Shots::new(root),
            library: Library::new(root),
            heard: Heard::new(root),
            clips: ClipLengths::new(),
            learnt: 0,
            made: None,
            made_of: (0, BTreeSet::new()),
            broken: None,
            looked: 0.0,
            layout: Layout::default(),
            commands: commands::all(),
            clock: None,
            wanted: None,
            staged: false,
            casting: Vec::new(),
            document,
        };
        // A few roles can show what is in them at once.
        if screen.film().roles.len() <= 4 {
            let film = screen.document.now();
            let roles = (0..film.roles.len()).map(|role| RowId::Role(role).key(film));
            screen.open = roles.collect();
        }
        screen.make();
        Ok(screen)
    }

    pub fn path(&self) -> &str {
        self.document.path()
    }

    pub fn film(&self) -> &Film {
        self.document.now()
    }

    /// Grows with every change of it, also with those that are taken back.
    pub fn revision(&self) -> u64 {
        self.document.revision()
    }

    /// The sequence as its file would have it.
    pub fn def(&self) -> SequenceDef {
        self.film().def()
    }

    pub fn chosen(&self) -> &Chosen {
        &self.chosen
    }

    pub fn tracks(&self) -> &BTreeSet<RowId> {
        &self.tracks
    }

    /// The playhead, in seconds.
    pub fn time(&self) -> f64 {
        self.time
    }

    pub fn is_playing(&self) -> bool {
        self.run.is_some()
    }

    /// The part that is played again and again.
    pub fn range(&self) -> Option<(f64, f64)> {
        self.range
    }

    /// The sequence that the stage shows.
    pub fn sequence(&self) -> Option<&Arc<Sequence>> {
        self.made.as_ref()
    }

    /// What is wrong with the last change or with the sequence.
    pub fn problem(&self) -> Option<&str> {
        let refused = self.document.problem.as_deref();
        refused.or(self.broken.as_deref())
    }

    /// The path of a shot that somebody opened, once.
    pub fn take_wanted(&mut self) -> Option<String> {
        self.wanted.take()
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

    /// Writes the sequence, in place of what is in the file now.
    pub fn save(&mut self) -> Result<(), String> {
        self.document.save()
    }

    /// Files may have changed while another program had the keyboard.
    pub fn refresh(&mut self) {
        self.document.look_again();
        self.library.refresh();
        self.heard.refresh();
        self.clips.clear();
        self.learnt = 0;
        self.looked = f64::NEG_INFINITY;
    }

    /// What it says as plain values, for commands.
    pub fn contents(&mut self) -> &mut dyn Contents {
        &mut self.document
    }

    /// Everything that it can be asked to do.
    pub fn commands(&self) -> &CommandSet {
        &self.commands
    }

    /// Whether this command means something here.
    pub fn takes(&self, command: &str) -> bool {
        self.commands.get(command).is_some() || command == "save"
    }

    /// Stops playing, and nothing of the sequence shows in the level any more.
    pub fn quiet(&mut self, stage: &mut dyn Stage) {
        self.run = None;
        self.heard.stop();
        if std::mem::replace(&mut self.staged, false) {
            stage.show(None);
        }
    }

    fn times(&self) -> Clock {
        Clock {
            rate: self.film().own.frames.into(),
            shown: self.shown,
        }
    }

    fn length(&self) -> f64 {
        self.film().own.length.into()
    }

    /// The folder of the file, from the project folder.
    fn folder(&self) -> &str {
        paths::folder(self.document.path())
    }

    /// Makes the sequence that the stage shows.
    fn make(&mut self) {
        let made_of = (self.document.revision(), self.only.clone());
        if self.made_of == made_of {
            return;
        }
        let mut def = self.film().def();
        if !self.only.is_empty() {
            use sequence::RoleTrack::All;
            for role in &mut def.roles {
                if !self.only.contains(&role.name) && !role.off.contains(&All) {
                    role.off.push(All);
                }
            }
        }
        let file = self.document.folder().join("this");
        let name = self.document.path().rsplit('/').next().unwrap_or_default();
        match self.shots.make(&file.with_file_name(name), def) {
            Ok(made) => {
                self.made = Some(Arc::new(made));
                self.broken = None;
            }
            Err(error) => self.broken = Some(error),
        }
        self.made_of = made_of;
    }

    /// How long a sound of this sequence is, as soon as it was read.
    fn lasts(&self, sound: &str) -> Option<f64> {
        match self.layout.heard.get(sound) {
            Some(path) => self.library.length(path.as_deref()?),
            // It came in this very frame.
            None => self.library.length(&paths::place(self.folder(), sound)?),
        }
    }

    /// When an item ends that does not say so itself, in seconds.
    fn until(&self, item: Item) -> Option<f64> {
        until(self.film(), |sound| self.lasts(sound), item)
    }

    fn end_of(&self, item: Item) -> Option<f64> {
        ops::end(self.film(), item, |item| self.until(item))
    }

    // --- One frame ---------------------------------------------------------

    /// Shows the editor in all the space of `ui`.
    pub fn show(&mut self, ui: &mut Ui, around: &mut Around<'_>) {
        let ctx = ui.ctx().clone();
        self.update(&ctx, around);
        self.run_waiting(around);
        let pressed = self.shortcuts(&ctx, around.active);
        for id in pressed {
            self.run_command(id, around);
        }
        let p = Palette::of(ui);
        let mut picked = None;
        Panel::top("cutscene toolbar")
            .frame(
                Frame::new()
                    .fill(p.bar)
                    .inner_margin(Margin::symmetric(4, 1)),
            )
            .resizable(false)
            .show(ui, |ui| picked = self.toolbar(ui));
        self.banners(ui);
        // Beside a level there may be little room, and time comes first.
        let room = ui.available_width();
        if self.details && room > 560.0 {
            Panel::right("cutscene properties")
                .frame(Frame::new().fill(p.panel).inner_margin(Margin::same(4)))
                .default_size((room * 0.26).clamp(230.0, 320.0))
                .size_range(210.0..=(room * 0.5).max(211.0))
                .show(ui, |ui| self.properties(ui, around));
        }
        CentralPanel::default()
            .frame(Frame::new().fill(p.field))
            .show(ui, |ui| {
                let found = self.timeline(ui, around);
                picked = picked.or(found);
            });
        if let Some(id) = picked {
            if id == "paste" {
                self.lanes.pasted = ctx.data(|data| data.get_temp(doing::clipboard()));
            }
            self.run_command(id, around);
        }
        self.hand_out(&ctx);
        self.ask(&ctx, around);
        self.make();
        self.give_roles(around.stage);
        self.record(around.stage);
        self.make();
        self.stage(around.stage);
        self.sound(&ctx, around);
        if self.run.is_some() {
            ctx.request_repaint();
        }
    }

    /// Everything that goes on by itself.
    fn update(&mut self, ctx: &Context, around: &mut Around<'_>) {
        let now = ctx.input(|input| input.time);
        let passed = self.clock.replace(now).map_or(0.0, |before| now - before);
        self.document.watch(ctx);
        self.library.update();
        if now - self.looked > 1.0 {
            self.looked = now;
            if self.shots.refresh() {
                self.made_of.0 = 0;
            }
            // Models that were still being read may be there now.
            let before = self.clips.len();
            self.clips.retain(|_, clips| !clips.is_empty());
            if self.clips.len() != before {
                self.learnt = 0;
            }
        }
        self.guide = None;
        self.learn_clips(around.stage);
        self.make();
        self.tidy();
        self.lay_out(ctx);
        self.advance(passed);
        self.enable(around.stage);
    }

    /// Asks once how long the clips of each figure are.
    fn learn_clips(&mut self, stage: &mut dyn Stage) {
        let revision = self.document.revision();
        if std::mem::replace(&mut self.learnt, revision) == revision {
            return;
        }
        let film = self.document.now();
        for role in film.roles.iter().filter(|role| !role.clips.is_empty()) {
            for clip in &role.clips {
                let file = clip.file.as_deref();
                let folder = paths::folder(self.document.path());
                let file = file.map(|file| paths::place(folder, file).unwrap_or(file.to_owned()));
                let key = (role.name.clone(), file);
                if let Entry::Vacant(place) = self.clips.entry(key) {
                    let (role, file) = place.key();
                    let found = stage.clips(role, file.as_deref());
                    place.insert(found);
                }
            }
        }
    }

    /// The length of a clip of a figure, in seconds.
    fn clip_length(&self, role: &str, clip: &sequence::ClipDef) -> Option<f32> {
        let file = clip.file.as_deref();
        let file = file.map(|file| paths::place(self.folder(), file).unwrap_or(file.to_owned()));
        let clips = self.clips.get(&(role.to_owned(), file))?;
        let found = clips.iter().find(|(name, _)| *name == clip.clip)?;
        Some(found.1).filter(|length| *length > 0.0)
    }

    /// What was chosen may be gone after a step was undone.
    fn tidy(&mut self) {
        let film = self.document.now();
        self.chosen.keep(film);
        let there = |row: &RowId| match row {
            RowId::Own(_) => true,
            RowId::Folder(folder) => !rows::roles_in(film, folder).is_empty(),
            RowId::Curve(curve) => film.curve(*curve).is_some(),
            RowId::Value(role, value) => {
                let role = film.roles.get(*role);
                role.is_some_and(|role| *value < role.values.len())
            }
            row => row.role().is_some_and(|role| role < film.roles.len()),
        };
        self.tracks.retain(there);
        self.cursor = self.cursor.take().filter(there);
        self.pinned.retain(|curve| film.curve(*curve).is_some());
        if !self.only.is_empty() {
            self.only.retain(|name| film.role(name).is_some());
        }
    }

    fn lay_out(&mut self, ctx: &Context) {
        let film = self.document.now();
        let folder = paths::folder(self.document.path());
        // Sounds say how long they are once they were read.
        let revision = self.document.revision();
        if self.layout.heard_of != revision {
            let sounds = film.own.sounds.iter().map(|sound| &sound.sound);
            let places = sounds.map(|sound| (sound.clone(), paths::place(folder, sound)));
            (self.layout.heard, self.layout.heard_of) = (places.collect(), revision);
        }
        for sound in film.own.sounds.iter().filter(|sound| sound.event.is_none()) {
            if let Some(Some(path)) = self.layout.heard.get(&sound.sound) {
                let _ = self.library.get(ctx, path);
            }
        }
        let (read, made) = (self.library.version(), self.made_of.0);
        let same = |before: &(u64, u64, u64, Filter, BTreeSet<String>)| {
            (before.0, before.1, before.2) == (revision, read, made)
                && before.3 == self.filter
                && before.4 == self.open
        };
        if self.layout.made_of.as_ref().is_some_and(same) {
            return;
        }
        let made_of = (revision, read, made, self.filter.clone(), self.open.clone());
        let mut layout = Layout {
            made_of: Some(made_of),
            ..Layout::default()
        };
        let mut counts = BTreeMap::new();
        for (kind, track) in [
            (Kind::Sound, sequence::Track::Sounds),
            (Kind::Line, sequence::Track::Lines),
        ] {
            let kinds = [kind];
            let ends: Vec<(f64, f64)> = (film.items(&kinds))
                .filter_map(|item| {
                    let at = film.at(item)?.into();
                    let end = ops::end(film, item, |i| until(film, |sound| self.lasts(sound), i));
                    Some((at, end.unwrap_or(at + 0.5)))
                })
                .collect();
            let (places, count) = rows::lanes(&ends);
            counts.insert(RowId::Own(track), count);
            let below = places.into_iter().enumerate().filter(|(_, lane)| *lane > 0);
            let below = below.map(|(at, lane)| (Item { kind, role: 0, at }, lane));
            layout.lane_of.extend(below);
        }
        let rows = rows::build(film, &self.open, &self.filter, |id| {
            counts.get(id).copied().unwrap_or(1)
        });
        layout.rows = Arc::new(rows);
        layout.heard = std::mem::take(&mut self.layout.heard);
        layout.heard_of = revision;
        self.layout = layout;
    }

    /// The times of the keys on a track.
    fn key_times(&mut self, row: &RowId) -> Arc<Vec<f32>> {
        if let Some(times) = self.layout.times.get(row) {
            return times.clone();
        }
        let film = self.document.now();
        let curves = row.curves(film);
        let mut times: Vec<f32> = (curves.iter())
            .filter_map(|id| film.curve(*id))
            .flat_map(|curve| curve.0.iter().map(|key| key.at))
            .collect();
        if curves.len() > 1 {
            times.sort_by(f32::total_cmp);
            times.dedup();
        }
        let times = Arc::new(times);
        self.layout.times.insert(row.clone(), times.clone());
        times
    }

    // --- Playing -----------------------------------------------------------

    /// The part that is played: the range if it is played again and again, or
    /// everything.
    fn stretch(&self) -> (f64, f64) {
        let all = (0.0, self.length());
        let range = self.range.filter(|_| self.again);
        let range = range.map(|(from, to)| (from.min(all.1), to.min(all.1)));
        range.filter(|(from, to)| to > from).unwrap_or(all)
    }

    fn start(&mut self, speed: f64) {
        let range = self.stretch();
        let (from, to) = range;
        let at_end = if speed > 0.0 {
            self.time >= to - 1e-9
        } else {
            self.time <= from + 1e-9
        };
        let outside = self.time < from || self.time > to;
        if outside || at_end {
            self.time = if speed > 0.0 { from } else { to };
        }
        self.run = Some(Run {
            head: Playhead::new(self.time - from, speed),
            range,
        });
        self.preview = true;
    }

    /// Lets the playhead stand still, on a frame if times snap to them.
    fn stand(&mut self) {
        if self.run.take().is_some() && self.snap.on && self.snap.frames {
            self.time = self.times().on_frame(self.time).min(self.length());
        }
    }

    /// Puts the playhead somewhere. It plays on from there if it did.
    fn put(&mut self, time: f64) {
        self.time = time.clamp(0.0, self.length());
        if let Some(run) = &self.run {
            let speed = run.head.speed;
            self.run = None;
            self.start(speed);
        }
    }

    fn advance(&mut self, passed: f64) {
        self.ways.clear();
        let range = self.stretch();
        let Some(run) = &mut self.run else {
            self.time = self.time.min(self.document.now().own.length.into());
            return;
        };
        if run.range != range {
            // The loop was changed on the way.
            run.head.time = (self.time - range.0).clamp(0.0, range.1 - range.0);
            run.range = range;
        }
        let (from, to) = range;
        let ends = if self.again { Ends::Again } else { Ends::Stay };
        let (ways, over) = run.head.step(passed, to - from, ends);
        let ways = ways.into_iter().filter(|(a, b, first)| a != b || *first);
        self.ways
            .extend(ways.map(|(a, b, first)| (a + from, b + from, first)));
        self.time = from + run.head.time;
        if over {
            self.stand();
        }
    }

    /// Tells the stage who plays what, if that changed.
    fn give_roles(&mut self, stage: &mut dyn Stage) {
        for change in std::mem::take(&mut self.casting) {
            match change {
                Casting::Give(role, object) => stage.set_player(&role, object.as_deref()),
                // The old name keeps its player, for when this is undone.
                Casting::Renamed(from, to) => {
                    if let Some(object) = stage.players().get(&from) {
                        stage.set_player(&to, Some(object));
                    }
                }
            }
        }
    }

    /// Tells the stage what to show.
    fn stage(&mut self, stage: &mut dyn Stage) {
        let made = self.made.clone().filter(|_| self.preview);
        let Some(sequence) = made else {
            if std::mem::replace(&mut self.staged, false) {
                stage.show(None);
            }
            return;
        };
        self.staged = true;
        stage.show(Some(Now {
            sequence: &sequence,
            time: self.time,
            ways: &self.ways,
            speed: self.run.as_ref().map_or(0.0, |run| run.head.speed),
            through_camera: self.through_camera,
            recording: self.record && self.run.is_none(),
        }));
    }

    /// Lets it be heard while it plays.
    fn sound(&mut self, ctx: &Context, around: &mut Around<'_>) {
        let files = around.files;
        let Some(sequence) = &self.made else {
            return;
        };
        let none = BTreeMap::new();
        let sounds = Sounds {
            files: files.sounds,
            names: files.sound_names.unwrap_or(&none),
        };
        self.heard.update(heard::Now {
            ctx,
            sequence,
            time: self.time,
            speed: self.run.as_ref().map_or(0.0, |run| run.head.speed),
            scrubs: self.list.grab == Some(ruler::Grab::Playhead),
            library: &mut self.library,
            sounds,
            stage: around.stage,
        });
        if let Some(problem) = self.heard.problem.take() {
            self.document.problem = Some(problem);
        }
    }

    /// Plays its sounds through another engine, such as one without a device.
    pub fn play_through(&mut self, open: OpenEngine) {
        self.heard.play_through(open);
    }

    /// What its sounds are played with, once one was.
    pub fn engine(&mut self) -> Option<&mut game_audio::AudioEngine> {
        self.heard.engine()
    }

    /// How many sounds are heard now.
    pub fn heard(&self) -> usize {
        self.heard.count()
    }

    // --- Around the timeline -----------------------------------------------

    fn toolbar(&mut self, ui: &mut Ui) -> Option<&'static str> {
        let mut picked = None;
        // As high as its highest part from the beginning, so that all are in the middle of it.
        let usual = ui.spacing().interact_size.y;
        ui.spacing_mut().interact_size.y = theme::size::BAR - 2.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().interact_size.y = usual;
            ui.spacing_mut().item_spacing.x = theme::space::S;
            let all = ui.available_width();
            picked = menu_button(ui, Icon::Plus, "Add", &mut self.commands, &commands::add());
            // The fields beside it are worth more than the last buttons.
            let fields = 216.0;
            let room = (all - fields - 40.0).max(120.0);
            ui.scope(|ui| {
                ui.set_max_width(room);
                let found = toolbar(ui, "Cutscene", &mut self.commands, &commands::TOOLBAR);
                picked = picked.or(found);
            });
            let more = commands::more();
            let found = menu_button(ui, Icon::More, "More", &mut self.commands, &more);
            picked = picked.or(found);
            self.time_field(ui);
        });
        ui.spacing_mut().interact_size.y = usual;
        picked
    }

    fn banners(&mut self, ui: &mut Ui) {
        self.document.banner(ui);
        let p = Palette::of(ui);
        let text = self.problem().map(str::to_owned);
        let solo = (!self.only.is_empty()).then(|| {
            let names: Vec<&str> = self.only.iter().map(String::as_str).collect();
            format!("Only {} plays here.", names.join(", "))
        });
        for (text, color) in [(text, p.error), (solo, p.warning)] {
            let Some(text) = text else {
                continue;
            };
            let bar = Frame::new()
                .fill(p.bar)
                .inner_margin(Margin::symmetric(8, 3));
            bar.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(text).color(color));
            });
        }
    }

    fn command_mut(&mut self, id: &str, set: impl FnOnce(&mut Command)) {
        if let Some(command) = self.commands.get_mut(id) {
            set(command);
        }
    }

    /// Which commands can be used now, and which are on.
    fn enable(&mut self, stage: &mut dyn Stage) {
        let film = self.document.now();
        let items = !self.chosen.items.is_empty();
        let keys = !self.chosen.keys.is_empty();
        let any = items || keys;
        let role = self.role_at_hand();
        let has_roles = !film.roles.is_empty();
        let playing = self.run.is_some();
        let switches = self.tracks.iter().any(|track| track.is_off(film).is_some());
        let shot = self.chosen.items.iter().any(|item| item.kind == Kind::Shot);
        let removable = self
            .tracks
            .iter()
            .any(|track| matches!(track, RowId::Role(_) | RowId::Folder(_) | RowId::Value(..)));
        let is_place = |track: &RowId| matches!(track, RowId::Role(_) | RowId::Folder(_));
        let has_role_track = self.tracks.iter().any(is_place);
        let selected = !stage.selected().is_empty();
        let (undo, redo) = (
            self.document.undo_label().map(str::to_owned),
            self.document.redo_label().map(str::to_owned),
        );
        for (id, on) in [
            ("copy", any),
            ("cut", any),
            ("delete", any || removable),
            (
                "duplicate",
                any || self.tracks.iter().any(|t| matches!(t, RowId::Role(_))),
            ),
            ("move_by", any),
            ("nudge_back", any),
            ("nudge_on", any),
            ("push_back", any),
            ("push_on", any),
            ("trim_start", items),
            ("trim_end", items),
            ("range_chosen", any),
            ("smooth", keys),
            ("linear", keys),
            ("hold", keys),
            ("by_hand", keys),
            ("level", keys),
            ("straighten", keys),
            ("thin_out", keys),
            ("bake", keys),
            ("soften", keys),
            ("unwind", keys),
            ("keep_curves", keys || !self.pinned.is_empty()),
            ("swap_curves", !self.kept.is_empty()),
            ("forget_curves", !self.kept.is_empty()),
            ("close_gap", items),
            ("open_shot", shot),
            ("turn_off", switches),
            ("lock", switches),
            ("group", has_role_track),
            ("rename", has_role_track),
            ("only", role.is_some() || !self.only.is_empty()),
            ("select_object", role.is_some()),
            ("add_clip", role.is_some()),
            ("add_hold", role.is_some() && film.roles.len() > 1),
            ("add_selected", selected),
            ("add_cut", true),
            ("key", has_roles),
            ("range_none", self.range.is_some()),
            ("undo", undo.is_some()),
            ("redo", redo.is_some()),
        ] {
            self.command_mut(id, |command| command.enabled = on);
        }
        for (id, on) in [
            ("again", self.again),
            ("preview", self.preview),
            ("camera", self.through_camera),
            ("record", self.record),
            ("sounds", !self.heard.muted),
            ("snap", self.snap.on),
            ("snap_frames", self.snap.frames),
            ("snap_things", self.snap.things),
            ("snap_playhead", self.snap.playhead),
            ("others_stay", self.others == Others::Stay),
            ("others_pushed", self.others == Others::Push),
            ("others_replaced", self.others == Others::Replace),
            ("only", !self.only.is_empty()),
            ("used", self.filter.used),
            ("follow", self.follow),
            ("curves", self.curves.is_some()),
            (
                "own_size",
                self.curves.as_ref().is_some_and(|pane| pane.own_size),
            ),
            ("details", self.details),
        ] {
            self.command_mut(id, |command| command.checked = Some(on));
        }
        self.command_mut("run", |command| {
            (command.title, command.icon) = match playing {
                true => ("Pause".to_owned(), Some(Icon::Pause)),
                false => ("Play".to_owned(), Some(Icon::Play)),
            };
        });
        for (id, name, step) in [("undo", "Undo", undo), ("redo", "Redo", redo)] {
            self.command_mut(id, |command| {
                command.title = step.map_or(name.to_owned(), |step| format!("{name} {step}"));
            });
        }
    }

    /// The role that new things are for: of the chosen track or item.
    fn role_at_hand(&self) -> Option<usize> {
        let track = self.tracks.iter().chain(&self.cursor).find_map(RowId::role);
        let items = self.chosen.items.iter();
        let item = items.filter(|i| i.kind.is_of_role()).map(|i| i.role).next();
        let key = self
            .chosen
            .keys
            .curves()
            .find_map(|(curve, _)| curve.role());
        item.or(key).or(track)
    }
}

/// When an item ends that does not say so itself.
/// `lasts` says how long a sound is, if that is known.
fn until(film: &Film, lasts: impl Fn(&str) -> Option<f64>, item: Item) -> Option<f64> {
    let length = f64::from(film.own.length);
    match item.kind {
        Kind::Sound => {
            let sound = film.own.sounds.get(item.at)?;
            if sound.event.is_some() {
                return None;
            }
            let all = lasts(&sound.sound)?;
            Some(f64::from(sound.at) + (all - f64::from(sound.start)).max(0.05))
        }
        Kind::Hold => {
            let at = film.at(item)?;
            Some(length.max(f64::from(at) + 0.05))
        }
        Kind::Cut => {
            let next = film.own.cuts.get(item.at + 1).map(|cut| f64::from(cut.at));
            let at = film.at(item)?;
            Some(next.unwrap_or(length.max(f64::from(at))))
        }
        _ => None,
    }
}
