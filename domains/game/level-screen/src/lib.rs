//! The level editor as a screen: the list of objects, the 3D view, properties,
//! the files of the project and ground brushes, in panels that can be moved.
//!
//! All changes go through [`game_editor::session::Session`], so everything done
//! here can be undone, and an agent that uses the session sees the same level.
//! [`Stage`] draws the picture of the level, and of the game while it is played.

use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::Arc;

use foundation::vec::DVec3;
use game_editor::commands::{Step, changes};
use game_editor::level_edit::{EditError, Viewport};
use game_editor::session::{NavShown, Session};
use game_runtime::world::{Cover, Cuts, Game, View};
use game_script::debug::Go;
use game_script::{LogLevel, TOOL_FOLDER, is_tool};
use live_link::level_document::{AssetKind, Components, MAX_AUTHORED_ENTITY_ID, Script};
use reflect::command::{Loose, Refusal};
use studio_ui::controls::choice::choice;
use studio_ui::controls::dialog::{Answer, Dialog};
use studio_ui::controls::dock::{Dock, DockContent, Layout};
use studio_ui::controls::menu::{Menu, menu_bar};
use studio_ui::controls::palette::CommandPalette;
use studio_ui::controls::text::TextField;
use studio_ui::controls::toast::{ToastKind, Toasts};
use studio_ui::controls::toolbar::toolbar;
use studio_ui::egui;
use studio_ui::{
    CentralPanel, CommandSet, Context, Frame, Icon, Key, Margin, Modifiers, Palette, Panel,
    RichText, Shortcut, TextureId, Ui, theme, vec2,
};
use viewport_tools::{Mode, Space};

mod beside;
mod breaking;
mod burning;
mod commands;
mod cutscene;
mod doing;
mod files;
mod graphs;
mod ground;
mod growth;
pub mod guests;
mod hanging;
mod heights;
mod inspector;
mod messages;
mod navigation;
mod outline;
mod playing;
mod project;
mod settings;
mod stage;
mod stepping;
mod texts;
mod thinking;
mod view;
mod wearing;
pub mod working;

pub use doing::table;
pub use project::Outside;
pub use stage::Stage;

pub use beside::Editor;
use beside::{Beside, Level};
pub use burning::Burning;
use cutscene::Staging;
use ground::Ground;
pub use hanging::Hanging;
use inspector::Inspector;
use messages::Messages;
use outline::Outline;
use playing::Playing;
use project_screen::{Pick, ProjectScreen};
pub use script_screen::Halt;
use script_screen::{DebugPanel, Found, Place, Scripts, Search, Standing, Wanted, Wish};
use texts::Texts;
use view::{Seen, ViewPanel};
pub use wearing::Wearing;

const OBJECTS: &str = "objects";
const VIEW: &str = "view";
const FILES: &str = "files";
const PROPERTIES: &str = "properties";
const GROUND: &str = "ground";
const MESSAGES: &str = "messages";
const DEBUGGER: &str = "debugger";
const SEARCH: &str = "search";
const PANELS: [&str; 8] = [
    OBJECTS, VIEW, FILES, PROPERTIES, GROUND, MESSAGES, DEBUGGER, SEARCH,
];

/// Seconds between looks at whether another program changed the level file.
const LOOK: f64 = 1.0;
/// Between looks at whether the level is on the disk.
const SAVING: std::time::Duration = std::time::Duration::from_millis(30);

fn arrangement() -> Layout {
    Layout::row([
        (0.17, Layout::tabs([OBJECTS])),
        (
            0.6,
            Layout::column([
                (0.64, Layout::tabs([VIEW])),
                (0.36, Layout::tabs([FILES, MESSAGES])),
            ]),
        ),
        (0.23, Layout::tabs([PROPERTIES, GROUND])),
    ])
}

/// Something that the application around the screen has to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Show another level instead. Everything here is saved or given up.
    Open(PathBuf),
    /// Ask the person for another level. This one stays open until then.
    Choose,
    /// Ask the person for files to bring into the project, and give them to
    /// [`LevelScreen::bring_in`].
    Files,
    /// Ask the person for a picture of heights to read, for [`LevelScreen::heights_from`], or for
    /// where to write one, for [`LevelScreen::heights_to`].
    HeightsFrom,
    HeightsTo,
    /// Ask the person for a folder, and give it to [`LevelScreen::export_to`].
    ExportTo,
    /// Close the screen. Everything here is saved or given up.
    Close,
    /// End the application. Everything here is saved or given up.
    Quit,
}

/// What a frame of the screen needs from outside.
#[derive(Debug, Default)]
pub struct ScreenOutput {
    pub request: Option<Request>,
    /// Size in pixels that the picture of the level should have next time.
    pub picture: [u32; 2],
    /// The part of the ground that a brush changed in this frame: its least
    /// and greatest X and Z.
    pub ground: Option<[[f64; 2]; 2]>,
}

/// A question that has to be answered before anything else.
enum Question {
    /// Changes would be lost by what comes next.
    Unsaved(Next),
    /// Another program changed the file.
    Changed,
    /// It did, and now the level is to be saved.
    Replace(Option<Next>),
    SaveAs {
        name: String,
        problem: Option<String>,
    },
    Prefab {
        name: String,
        problem: Option<String>,
    },
    /// The panel of a file was closed.
    UnsavedFile(String),
    NewGraph {
        name: String,
        problem: Option<String>,
    },
    /// Which tool script is to run, and with what.
    Tool {
        paths: Vec<String>,
        chosen: usize,
        arguments: String,
    },
    New {
        new: NewFile,
        name: String,
        problem: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Next {
    Reload,
    Leave(Request),
}

pub struct LevelScreen {
    session: Session,
    /// The interface that it shows in.
    ctx: Context,
    viewport: Viewport,
    commands: CommandSet,
    menus: Vec<Menu>,
    palette: CommandPalette,
    toasts: Toasts,
    dock: Dock,
    view: ViewPanel,
    outline: Outline,
    inspector: Inspector,
    ground: Ground,
    heights: Option<heights::Work>,
    exporting: Option<project::Exporting>,
    files: ProjectScreen,
    told_files: files::Told,
    question: Option<Question>,
    /// Whether the change of the file by another program was already shown.
    told: bool,
    looked: f64,
    /// Whether the camera has looked at the level once.
    framed: bool,
    started: bool,
    /// Whether the level is saved once more when it is on the disk.
    saves_again: bool,
    /// The place under the mouse, for the line at the bottom.
    under: Option<DVec3>,
    request: Option<Request>,
    playing: Option<Playing>,
    messages: Messages,
    view_only: bool,
    /// What the last tool script was started with.
    arguments: String,
    scripts: Scripts,
    debug: DebugPanel,
    search: Search,
    /// Counts how often scripts stood still.
    halts: u64,
    /// Whether the game was in front in the last frame.
    game_seen: bool,
    /// Scripts and places in them that the person came from.
    trail: Vec<(String, Place)>,
    beside: Beside,
    texts: Texts,
    staging: Staging,
    burning: Burning,
    hanging: Hanging,
    wearing: Wearing,
    /// Whether games may be heard.
    pub sound: bool,
    /// Counts what [`Stage`] has to know besides the editor's revision.
    changes: u64,
    /// Whether the mouse was changing the level in the last frame.
    live: bool,
    /// The same for the mouse that drags objects, and how many frames it did.
    dragged: bool,
    drags: u64,
    /// Whether what runs now was asked for by somebody outside of this window.
    guest: bool,
    told_ground: guests::Told,
    /// A script that has more to do.
    working: Option<working::Working>,
    /// How often the level was read again, which gives its steps other numbers.
    readings: u64,
    /// What commands may read and write outside of the project.
    pub outside: Outside,
    /// Whether agents and scripts outside of this window may work on the level in it.
    pub shares: bool,
    /// Those that do now.
    pub guests: usize,
}

/// The panels, with what they show and change.
struct Panels<'a> {
    /// A script works on the level, so the person can only look.
    locked: bool,
    session: &'a mut Session,
    viewport: &'a mut Viewport,
    wearing: &'a Wearing,
    commands: &'a mut CommandSet,
    view: &'a mut ViewPanel,
    outline: &'a mut Outline,
    inspector: &'a mut Inspector,
    ground: &'a mut Ground,
    files: &'a mut ProjectScreen,
    picture: Option<TextureId>,
    picked: Vec<&'static str>,
    file: Option<Pick>,
    problems: Vec<EditError>,
    /// The brush was changed, so it is wanted in the view.
    brush: bool,
    seen: Option<Seen>,
    playing: &'a mut Option<Playing>,
    messages: &'a mut Messages,
    /// Where in a file the person wants to be.
    place: Option<(String, Place)>,
    beside: &'a mut Beside,
    texts: &'a Texts,
    scripts: &'a mut Scripts,
    debug: &'a mut DebugPanel,
    search: &'a mut Search,
    /// What the person wants of places in the scripts.
    found: Option<Found>,
    /// What the person wants of a script that stands still.
    wanted: Option<Wanted>,
    staging: &'a mut Staging,
    /// The file whose panel somebody works in.
    active: Option<String>,
    /// Whether the game goes on after this frame.
    game: Result<bool, String>,
    /// Whether the game was in front in this frame.
    game_seen: bool,
}

impl DockContent for Panels<'_> {
    fn title(&self, panel: &str) -> String {
        if let Some(path) = beside::path_of(panel) {
            if path == words_screen::FOLDER {
                return "Texts".into();
            }
            return file_name(Path::new(path));
        }
        match panel {
            OBJECTS => "Objects".into(),
            FILES => "Project Files".into(),
            PROPERTIES => "Properties".into(),
            GROUND => "Ground".into(),
            DEBUGGER => "Debugger".into(),
            SEARCH => "Find in Scripts".into(),
            MESSAGES => match self.messages.mistakes() {
                0 => "Messages".into(),
                many => format!("Messages ({many})"),
            },
            VIEW if self.playing.is_some() => "Game".into(),
            _ => self.session.editor.level().name.clone(),
        }
    }

    fn icon(&self, panel: &str) -> Option<Icon> {
        if let Some(path) = beside::path_of(panel) {
            return Some(beside::icon_of(path));
        }
        Some(match panel {
            OBJECTS => Icon::Object,
            FILES => Icon::Folder,
            PROPERTIES => Icon::Settings,
            GROUND => Icon::Curve,
            DEBUGGER => Icon::Script,
            SEARCH => Icon::Search,
            MESSAGES if self.messages.mistakes() > 0 => Icon::Error,
            MESSAGES => Icon::Info,
            VIEW if self.playing.is_some() => Icon::Play,
            _ => Icon::Grid,
        })
    }

    fn can_close(&self, panel: &str) -> bool {
        panel != VIEW
    }

    fn is_modified(&self, panel: &str) -> bool {
        match beside::path_of(panel).and_then(|path| self.beside.get(path)) {
            Some(editor) => editor.is_dirty(),
            None => panel == VIEW && self.session.editor.is_dirty(),
        }
    }

    fn show(&mut self, ui: &mut Ui, panel: &str) {
        if panel == VIEW
            && let Some(playing) = self.playing
        {
            let id = ui.make_persistent_id("game");
            self.view.measure(ui, ui.available_rect_before_wrap());
            self.game = playing.show(ui, id, self.picture, self.messages);
            self.game_seen = true;
            return;
        }
        if panel == VIEW {
            let show = view::Picture {
                level: self.picture,
                staging: self.staging,
            };
            let seen = self
                .view
                .show(ui, self.session, self.viewport, self.commands, show);
            self.seen = Some(seen);
            return;
        }
        if self.locked && panel != MESSAGES {
            ui.disable();
        }
        if let Some(path) = beside::path_of(panel) {
            let files = self.files.by_kind();
            let mut level = Level {
                session: self.session,
                viewport: self.viewport,
                staging: self.staging,
                wearing: self.wearing,
                scripts: self.scripts,
                words: self.texts.book(),
                game: (self.playing.as_ref()).and_then(|playing| Some(playing.game()?.0)),
            };
            let active = self.active.as_deref() == Some(path);
            self.beside.show(ui, path, &mut level, files, active);
            return;
        }
        Frame::new().inner_margin(Margin::same(4)).show(ui, |ui| {
            match panel {
                OBJECTS => {
                    let shown = self.outline.show(ui, self.session, self.commands);
                    match shown {
                        Ok(picked) => self.picked.extend(picked),
                        Err(error) => self.problems.push(error),
                    }
                }
                FILES => self.file = self.files.show(ui),
                PROPERTIES => {
                    let files = self.files.by_kind();
                    let picked = {
                        let (session, viewport) = (&mut *self.session, &mut *self.viewport);
                        (self.inspector).show(ui, session, viewport, self.commands, files)
                    };
                    self.picked.extend(picked);
                }
                GROUND => {
                    let steps = &mut self.inspector.steps;
                    let files = self.files.by_kind();
                    match self.ground.show(ui, self.session, steps, files) {
                        Ok(used) => self.brush |= used,
                        Err(error) => self.problems.push(error),
                    }
                }
                MESSAGES => self.place = self.messages.show(ui),
                SEARCH => {
                    let files = self.files.by_kind().get(&AssetKind::Script);
                    let files = files.map_or(&[][..], Vec::as_slice);
                    let beside = &*self.beside;
                    let open = |path: &str| match beside.get(path) {
                        Some(Editor::Script(script)) => Some(&**script),
                        _ => None,
                    };
                    self.found = self.search.show(ui, files, &open);
                }
                DEBUGGER => {
                    let stops = &mut self.scripts.stops;
                    self.wanted = match self.playing {
                        Some(playing) => {
                            let debugger = playing.debugger().clone();
                            let passes = |path: &str, line| debugger.passes(path, line);
                            let (halt, mut tell) = playing.standing();
                            (self.debug).show(ui, halt, Some(&passes), stops, &mut tell)
                        }
                        None => {
                            let mut nobody = |_| Err("no game runs".to_owned());
                            self.debug.show(ui, None, None, stops, &mut nobody)
                        }
                    };
                }
                _ => {}
            };
        });
    }
}

impl LevelScreen {
    pub fn new(mut session: Session) -> Self {
        // A window must not stand still. Files are read while it goes on.
        session.set_patient(false);
        Self {
            ctx: Context::default(),
            burning: Burning::new(session.root()),
            texts: Texts::new(session.root()),
            scripts: Scripts::new(session.root(), || {
                game_editor::commands::definitions(doing::table())
            }),
            debug: DebugPanel::default(),
            search: Search::new(session.root()),
            halts: 0,
            game_seen: false,
            trail: Vec::new(),
            hanging: Hanging::new(session.root()),
            wearing: Wearing::new(session.root()),
            staging: Staging::new(session.root()),
            session,
            viewport: Viewport::default(),
            commands: commands::all(),
            menus: commands::menus(),
            palette: CommandPalette::default(),
            toasts: Toasts::default(),
            dock: Dock::new("level editor", arrangement()),
            view: ViewPanel::default(),
            outline: Outline::default(),
            inspector: Inspector::default(),
            ground: Ground::default(),
            heights: None,
            exporting: None,
            files: ProjectScreen::default(),
            told_files: files::Told::default(),
            question: None,
            told: false,
            looked: 0.0,
            framed: false,
            started: false,
            saves_again: false,
            under: None,
            request: None,
            playing: None,
            messages: Messages::default(),
            view_only: false,
            guest: false,
            told_ground: None,
            working: None,
            readings: 0,
            outside: Outside::default(),
            shares: true,
            guests: 0,
            arguments: String::new(),
            beside: Beside::default(),
            sound: true,
            changes: 0,
            live: false,
            dragged: false,
            drags: 0,
        }
    }

    /// The files of the project, as their panel shows them.
    pub fn files(&self) -> &ProjectScreen {
        &self.files
    }

    /// Shows nothing but the view of the level, or of the game while one runs. For pictures.
    pub fn show_view_only(&mut self, only: bool) {
        self.view_only = only;
    }

    /// Files beside the level with changes that are not saved.
    pub fn unsaved(&self) -> Vec<String> {
        self.beside.unsaved().map(str::to_owned).collect()
    }

    /// The scripts of the project, and what is wrong with them.
    pub fn scripts(&self) -> &Scripts {
        &self.scripts
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// For work on the level that does not come from the screen, such as an
    /// agent's. Its steps can be undone here too.
    pub fn session_mut(&mut self) -> &mut Session {
        &mut self.session
    }

    /// The camera and the handles, for making the picture.
    pub fn viewport(&self) -> &Viewport {
        &self.viewport
    }

    pub fn viewport_mut(&mut self) -> &mut Viewport {
        &mut self.viewport
    }

    /// The game that runs in the place of the 3D view, and for how many
    /// seconds it has.
    pub fn game(&self) -> Option<(&Game, f32)> {
        self.playing.as_ref().and_then(Playing::game)
    }

    /// Whether a script of the game stands still, and with it the game. Then [`Self::game`] has
    /// nothing.
    pub fn stands_still(&self) -> bool {
        self.halt().is_some()
    }

    /// Where a script of the game stands still.
    pub fn halt(&self) -> Option<&Halt> {
        self.playing.as_ref()?.halt()
    }

    /// Where the selected object breaks, or why it cannot.
    pub fn cuts(&self) -> Option<&Result<Arc<Cuts>, String>> {
        self.view.cuts.shown()
    }

    /// The materials of nodes of the level.
    pub fn wearing(&self) -> &Wearing {
        &self.wearing
    }

    /// The decals of the level.
    pub fn hanging(&self) -> &Hanging {
        &self.hanging
    }

    /// The particle effects of the level as they go on in the 3D view.
    pub fn burning(&self) -> &Burning {
        &self.burning
    }

    /// What the camera of the cutscene sees at its time, while one is open and has a camera.
    pub fn scene_view(&self) -> Option<View> {
        self.staging.seen()
    }

    /// What the cutscene puts over the picture of that camera.
    pub fn scene_cover(&self) -> Option<&Cover> {
        self.staging.cover()
    }

    /// What of a cutscene the level shows now, if anything.
    fn staging(&self) -> &Staging {
        &self.staging
    }

    /// The cutscene that the level shows now, as somebody works on it.
    pub fn cutscene(&self) -> Option<&sequence_screen::SequenceScreen> {
        let path = self.staging.leader().filter(|_| self.staging.shows())?;
        self.beside.sequence(path)
    }

    fn changes(&self) -> u64 {
        self.changes
    }

    /// The walkable surfaces that show over the 3D view, and whether they are older than the
    /// level.
    pub fn navigation(&self) -> Option<(&NavShown, bool)> {
        self.view.navigation.shown()
    }

    /// The animation graph that shows.
    pub fn graph(&self) -> Option<&graph_screen::GraphScreen> {
        self.beside.showing.iter().find_map(|path| {
            let Editor::Graph(graph) = self.beside.get(path)? else {
                return None;
            };
            Some(&**graph)
        })
    }

    /// The editor of an open file, for work on it that does not come from the
    /// screen.
    pub fn editor_of(&mut self, path: &str) -> Option<&mut Editor> {
        self.beside.get_mut(path)
    }

    /// Open an animation graph, a sound bank, a cutscene, the texts or another file of the project that
    /// has an editor in a panel.
    pub fn open_file(&mut self, path: &str) {
        let path = texts::opened_as(path);
        match self.beside.open(&self.session, path) {
            Ok(()) => {
                // New panels go beside the active one, and this one is large.
                let panel = beside::panel_of(path);
                if !self.dock.is_open(&panel) {
                    // A cutscene is about the level, so both have to be seen.
                    let below = self.beside.sequence(path).is_some();
                    self.dock.open(if below { FILES } else { VIEW });
                }
                self.dock.open(&panel);
                // Whoever opens a script wants to write, even while a game has the keyboard.
                if let Some(Editor::Script(script)) = self.beside.get_mut(path) {
                    script.focus();
                }
            }
            Err(error) => self.toasts.push(ToastKind::Error, error),
        }
    }

    /// Show a place in a file.
    fn go_to(&mut self, path: &str, at: Place) {
        if !path.ends_with(&format!(".{}", script_screen::ENDING)) {
            // Settings, for example.
            self.files.reveal(path);
            self.dock.open(FILES);
            return;
        }
        self.open_file(path);
        if let Some(Editor::Script(script)) = self.beside.get_mut(path) {
            script.go_to(at);
        }
    }

    /// The file whose panel the person works in.
    fn active_file(&self) -> Option<&str> {
        let path = beside::path_of(self.dock.active_panel()?)?;
        self.beside.get(path).map(|_| path)
    }

    /// The file that undoing is about: what somebody moves in the 3D view may have become keys of
    /// a cutscene.
    fn undo_file(&self) -> Option<&str> {
        let cutscene = || {
            let path = self.staging.leader().filter(|_| self.staging.was_last())?;
            let file = self.beside.get(path)?;
            (file.undo_label().is_some() || file.redo_label().is_some()).then_some(path)
        };
        self.active_file().or_else(cutscene)
    }

    /// Says which cutscene the level shows: the one that somebody works on, or worked on last.
    fn choose_cutscene(&mut self) {
        let shown = |path: &&str| {
            let there = self.beside.sequence(path).is_some();
            there && self.beside.showing.contains(*path)
        };
        let active = self.active_file();
        let active = active.filter(|path| self.beside.sequence(path).is_some());
        let showing = || self.beside.showing.iter().map(String::as_str);
        let next = active
            .or_else(|| self.staging.leader().filter(shown))
            .or_else(|| showing().find(shown));
        // A game shows the level by itself.
        let next = next.filter(|_| self.playing.is_none()).map(str::to_owned);
        (self.staging).follow(&mut self.session, &mut self.viewport, next.as_deref());
    }

    /// Show the person that something outside of the screen went wrong.
    pub fn warn(&mut self, problem: impl Into<String>) {
        self.toasts.push(ToastKind::Warning, problem.into());
    }

    /// The breakpoints of the project, to keep for the next time, if there are any.
    pub fn breakpoints(&self) -> Option<String> {
        let stops = &self.scripts.stops;
        (!stops.is_empty()).then(|| stops.save(self.session.root()))
    }

    /// Another number whenever they change.
    pub fn breakpoints_revision(&self) -> u64 {
        self.scripts.stops.revision()
    }

    pub fn set_breakpoints(&mut self, saved: &str) -> Result<(), String> {
        self.scripts.stops.restore(self.session.root(), saved)
    }

    /// The arrangement of the panels, to keep for the next time.
    pub fn arrangement(&self) -> String {
        self.dock.save()
    }

    pub fn arrange(&mut self, saved: &str) -> Result<(), String> {
        self.dock.restore(saved, |panel| PANELS.contains(&panel))
    }

    /// Leave the level, as when the window is closed. Asks about changes
    /// first. The answer comes as a [`Request`] in a later frame.
    pub fn leave(&mut self, request: Request) {
        self.next(Next::Leave(request));
    }

    /// Whether icons stand for what has no look of its own, and what is chosen has handles.
    pub fn show_marks(&mut self, on: bool) {
        self.view.marks = on;
        self.view.handles = on;
    }

    /// Bring files and folders from anywhere on the disk into the folder that
    /// shows among the files.
    pub fn bring_in(&mut self, paths: Vec<PathBuf>) {
        self.files.bring_in(paths);
    }

    /// Show the screen in all the space of `ui`. `picture` comes from a
    /// [`Stage`]. Without one, the level shows as lines.
    pub fn show(&mut self, ui: &mut Ui, picture: Option<TextureId>) -> ScreenOutput {
        let ctx = ui.ctx().clone();
        self.ctx = ctx.clone();
        self.go_on_with_own_script();
        self.watch(&ctx);
        self.texts.update(&ctx, self.beside.words());
        self.choose_cutscene();
        self.refresh();
        let led = (self.session.editor.act_changes(), self.viewport.through);
        let mut picked = self.shortcuts(&ctx);

        let p = Palette::of(ui);
        if !self.view_only {
            picked.extend(self.bars(ui));
            self.script_bar(ui);
        }
        let active = self.active_file().map(str::to_owned);
        self.view.locked = self.working.is_some();
        let mut panels = Panels {
            locked: self.working.is_some(),
            session: &mut self.session,
            wearing: &self.wearing,
            viewport: &mut self.viewport,
            commands: &mut self.commands,
            view: &mut self.view,
            outline: &mut self.outline,
            inspector: &mut self.inspector,
            ground: &mut self.ground,
            files: &mut self.files,
            picture,
            picked,
            file: None,
            problems: Vec::new(),
            brush: false,
            seen: None,
            playing: &mut self.playing,
            messages: &mut self.messages,
            place: None,
            beside: &mut self.beside,
            texts: &self.texts,
            scripts: &mut self.scripts,
            debug: &mut self.debug,
            search: &mut self.search,
            found: None,
            wanted: None,
            staging: &mut self.staging,
            active,
            game: Ok(true),
            game_seen: false,
        };
        panels.beside.showing.clear();
        let closed = CentralPanel::default()
            .frame(Frame::new().fill(p.window))
            .show(ui, |ui| match self.view_only {
                true => {
                    panels.show(ui, VIEW);
                    Vec::new()
                }
                false => self.dock.show(ui, &mut panels).closed,
            })
            .inner;
        let Panels {
            mut picked,
            file,
            problems,
            brush,
            seen,
            game,
            game_seen,
            place,
            wanted: steps,
            found,
            ..
        } = panels;
        self.game_seen = game_seen;
        if let Some(playing) = self.playing.as_mut().filter(|_| !game_seen) {
            // Another panel lies in front of it.
            playing.lose_keyboard();
        }
        let wanted = self.beside.after(&mut Level {
            session: &mut self.session,
            viewport: &mut self.viewport,
            staging: &mut self.staging,
            wearing: &self.wearing,
            scripts: &mut self.scripts,
            words: self.texts.book(),
            game: None,
        });
        for path in wanted {
            self.open_file(&path);
        }
        for problem in self.staging.take_problems() {
            self.complain(&problem);
        }
        let known = self
            .staging
            .leader()
            .and_then(|path| self.beside.sequence(path));
        let revision = known.map_or(0, sequence_screen::SequenceScreen::revision);
        self.staging.note(self.session.editor.revision(), revision);
        if led != (self.session.editor.act_changes(), self.viewport.through) {
            // The 3D view may have been drawn before the cutscene said where things are.
            ctx.request_repaint();
        }
        match game {
            Ok(true) => {}
            Ok(false) => self.stop(),
            Err(error) => self.give_up(error),
        }
        match steps {
            Some(Wanted::Go(go)) => self.go_on(go),
            Some(Wanted::See) => self.show_halt(),
            Some(Wanted::Pause) => self.pause_scripts(),
            Some(Wanted::Line(path, line)) => self.go_to_line(&path, line),
            None => {}
        }
        self.watch_halt(&ctx);
        match found {
            Some(Found::Show { path, at }) => self.go_to(&path, at),
            Some(Found::Replace(only)) => self.replace_in_scripts(Some(only)),
            Some(Found::Undo) => self.replace_in_scripts(None),
            None => {}
        }
        for path in closed.iter().filter_map(|panel| beside::path_of(panel)) {
            if self.beside.get(path).is_some_and(Editor::is_dirty) {
                self.dock.open(&beside::panel_of(path));
                self.question = Some(Question::UnsavedFile(path.to_owned()));
            } else {
                self.beside.close(path);
                self.burning.refresh();
                self.hanging.refresh();
                self.wearing.refresh();
            }
        }
        if let Some(first) = self.messages.take_errors().first() {
            let line = first.lines().next().unwrap_or_default();
            self.toasts.push(ToastKind::Error, line);
            self.dock.open(MESSAGES);
        }
        let live = self.session.editor.stroking();
        if std::mem::replace(&mut self.live, live) || live {
            self.changes += 1;
        }
        let dragged = self.session.editor.dragging();
        if std::mem::replace(&mut self.dragged, dragged) || dragged {
            self.drags += 1;
        }
        for problem in problems {
            self.complain(&problem);
        }
        let mut out = ScreenOutput {
            picture: self.view.pixels,
            ..ScreenOutput::default()
        };
        let plays = self.playing.is_some();
        if seen.is_some() || plays {
            (self.wearing).update(&ctx, &self.session, &self.beside, plays);
            for problem in self.wearing.take_problems() {
                self.messages.add(LogLevel::Error, problem);
            }
        }
        if let Some(seen) = seen {
            // Nobody sees them while a game runs or the view is behind others.
            if self.playing.is_none() {
                let changes = self.changes + self.drags;
                let eye = (self.viewport.view(), self.staging.seen());
                (self.burning).update(&ctx, &self.session, &self.beside, changes, eye);
                self.hanging.update(&ctx, &self.session, &self.beside);
                let decals = self.hanging.take_problems();
                for problem in self.burning.take_problems().into_iter().chain(decals) {
                    self.messages.add(LogLevel::Error, problem);
                }
            }
            picked.extend(seen.picked);
            for problem in &seen.problems {
                self.complain(problem);
            }
            out.ground = seen.ground;
            self.under = seen.under;
            if !self.framed && self.session.loading() == 0 {
                self.framed = true;
                self.viewport
                    .frame(&self.session.editor, self.session.shapes());
            }
        }
        if brush {
            self.viewport.drawing = None;
            self.viewport.sculpt = Some(self.ground.brush());
        }
        if let Some(wish) = self.ground.take_wish() {
            self.request = Some(wish);
        }
        self.follow_heights(&ctx);
        self.follow_export(&ctx);
        if let Some(file) = file {
            self.pick(file, &ctx);
        }

        if let Some((path, at)) = place {
            self.go_to(&path, at);
        }
        for wish in self.beside.take_wishes() {
            match wish {
                (path, Wish::Show { path: to, at, from }) => {
                    self.trail.push((path, from));
                    self.go_to(&to, at);
                }
                (_, Wish::Back) => {
                    if let Some((path, at)) = self.trail.pop() {
                        self.go_to(&path, at);
                    }
                }
            }
        }

        picked.extend(self.palette.show(&ctx, &mut self.commands));
        if !self.view_only {
            picked.extend(self.toasts.show(&ctx));
        }
        for id in picked {
            self.run(id);
        }
        self.ask(&ctx);
        out.request = self.request.take();
        out
    }

    /// The menus, the tools and the line at the bottom.
    fn bars(&mut self, ui: &mut Ui) -> Vec<&'static str> {
        let p = Palette::of(ui);
        let mut picked = Vec::new();
        let bar = |y| {
            Frame::new()
                .fill(p.bar)
                .inner_margin(Margin::symmetric(4, y))
        };
        Panel::top("level menu").frame(bar(2)).show(ui, |ui| {
            picked.extend(menu_bar(ui, &mut self.commands, &self.menus));
        });
        Panel::top("level tools").frame(bar(1)).show(ui, |ui| {
            let items = &commands::TOOLBAR;
            ui.horizontal(|ui| {
                let room = (ui.available_width() - self.texts.room()).max(0.0);
                let size = vec2(room, theme::size::BAR - 2.0);
                let layout = egui::Layout::left_to_right(egui::Align::Center);
                ui.allocate_ui_with_layout(size, layout, |ui| {
                    ui.set_width((room - theme::space::S).max(0.0));
                    picked.extend(toolbar(ui, "Tools", &mut self.commands, items));
                });
                if self.texts.show(ui)
                    && let (Some(game), Some(language)) = (&mut self.playing, self.texts.language())
                {
                    game.set_language(language);
                }
            });
        });
        let status = RichText::new(self.status()).color(p.text_weak);
        let status = egui::WidgetText::from(status).into_galley(
            ui,
            None,
            ui.available_width() - 2.0 * 4.0,
            egui::TextStyle::Body,
        );
        // A panel at the bottom gets its place before its content. Without its height, 3 points for
        // each margin and 1 for the line above it, the first frame would have other heights than all
        // later ones, and panels that begin with a share of the height would keep a wrong one.
        let height = status.size().y + 2.0 * 3.0 + 1.0;
        let line = Panel::bottom("level status").frame(bar(3));
        line.default_size(height).show(ui, |ui| ui.label(status));
        picked
    }

    /// Notice what happened outside: files that finished loading, new files
    /// and changes of the level by other programs.
    fn watch(&mut self, ctx: &Context) {
        if !std::mem::replace(&mut self.started, true) {
            self.files.rescan(ctx, self.session.root());
        }
        self.watch_saving(ctx);
        if self.session.update() {
            self.changes += 1;
        }
        self.staging.update(ctx, &mut self.session);
        self.watch_files(ctx);
        self.watch_scripts(ctx);
        if self.session.loading() > 0 || self.session.laying() {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        let (time, focused, came_back) = ctx.input(|input| {
            let came_back = input
                .events
                .contains(&studio_ui::egui::Event::WindowFocused(true));
            (input.time, input.focused, came_back)
        });
        if came_back {
            self.beside.refresh();
            self.texts.refresh();
            self.staging.refresh();
            self.files.rescan(ctx, self.session.root());
        }
        // The files change the level themselves when something in it moves.
        let moving = self.files.busy() || self.request.is_some();
        if focused && !moving && (came_back || time - self.looked > LOOK) {
            self.looked = time;
            self.burning.refresh();
            self.hanging.refresh();
            self.wearing.refresh();
            if !self.told
                && self.question.is_none()
                && self.working.is_none()
                && self.session.changed_outside()
            {
                self.told = true;
                self.question = Some(Question::Changed);
            }
        }
    }

    /// Check scripts that changed, and give them to the game that runs.
    fn watch_scripts(&mut self, ctx: &Context) {
        let files = self.files.by_kind().get(&AssetKind::Script);
        let files = files.map_or(&[][..], Vec::as_slice);
        // Closed panels are the end of what was written there and not saved.
        let open = |path: &str| self.beside.get(path).is_some();
        self.scripts.close_others(open);
        self.scripts.update(ctx, files);
        let changed = self.scripts.take_changed();
        if let Some(playing) = &mut self.playing {
            let root = self.session.root();
            playing.changed(root, &changed);
            playing.set_stops(&self.scripts.stops, self.debug.at_errors);
            let done = playing.reload(root, &mut self.messages);
            if let Err(error) = done {
                self.give_up(error);
            }
        }
        if self.messages.follow(&self.scripts) {
            let wrong = self.scripts.problems().keys().filter_map(|path| {
                let text = self.scripts.in_short(path)?;
                Some((path.clone(), text))
            });
            self.files.wrong = Arc::new(wrong.collect());
            self.inspector.wrong = self.files.wrong.clone();
        }
    }

    /// Make the commands say what they would do now.
    fn refresh(&mut self) {
        let file = self.active_file().map(str::to_owned);
        let undone = self.undo_file().map(str::to_owned);
        let Self {
            session,
            viewport,
            commands,
            view,
            playing,
            beside,
            burning,
            scripts,
            debug,
            shares,
            ..
        } = self;
        let shares = *shares;
        let editor = &session.editor;
        let halted = (playing.as_ref()).is_some_and(|playing| playing.halt().is_some());
        let mut set = |id: &str, enabled: bool, checked: Option<bool>| {
            if let Some(command) = commands.get_mut(id) {
                command.enabled = enabled;
                command.checked = checked.or(command.checked);
            }
        };
        let chosen = editor.selection();
        let any = !chosen.is_empty();
        let own = any && chosen.iter().all(|&id| id <= MAX_AUTHORED_ENTITY_ID);
        let one = chosen.iter().next().copied().filter(|_| chosen.len() == 1);
        let copy = one.is_some_and(|id| editor.prefab_of(id).is_some());
        for (id, enabled) in [
            ("group", own),
            ("to_top", own),
            ("prefab_make", one.is_some() && own && !copy),
            ("prefab_reset", copy),
            ("prefab_unpack", copy),
            ("reload", session.path().exists()),
            ("add_ground", editor.level().terrain.is_none()),
            ("edit_graph", graphs::of_selection(session).is_some()),
            ("new_graph", graphs::figure_of_selection(session).is_some()),
            ("edit_bank", bank_of_selection(session).is_some()),
            ("edit_effect", effect_of_selection(session).is_some()),
            ("edit_script", script_of_selection(session).is_some()),
            ("edit_decal", decal_of_selection(session).is_some()),
            ("edit_material", material_of_selection(session).is_some()),
            ("edit_mind", thinking::of_selection(session).is_some()),
            ("edit_sequence", cutscene::of_selection(session).is_some()),
            (
                "step",
                !halted && playing.as_ref().is_some_and(|game| game.paused),
            ),
            ("pause_script", playing.is_some() && !halted),
            ("go_on", halted),
            ("step_over", halted),
            ("step_into", halted),
            ("step_out", halted),
            ("clear_stops", !scripts.stops.is_empty()),
        ] {
            set(id, enabled, None);
        }
        let (brush, draws) = (viewport.sculpt.is_some(), viewport.drawing.is_some());
        let mode = |mode| Some(!brush && !draws && viewport.gizmo.mode == mode);
        for (id, checked) in [
            ("move", mode(Mode::Move)),
            ("rotate", mode(Mode::Rotate)),
            ("scale", mode(Mode::Scale)),
            ("ground", Some(brush)),
            ("draw_path", Some(draws)),
            ("local", Some(viewport.gizmo.space == Space::Local)),
            ("snap", Some(viewport.snapping)),
            ("flat", Some(viewport.camera.orthographic)),
            ("grid", Some(view.grid)),
            ("marks", Some(view.marks)),
            ("colliders", Some(view.all_colliders)),
            ("effects", Some(burning.moves)),
            ("navigation", Some(view.navigation.on)),
            ("cuts", Some(view.cuts.on)),
            ("record", Some(session.records())),
            ("share", Some(shares)),
        ] {
            set(id, true, checked);
        }
        let paused = playing.as_ref().is_some_and(|game| game.paused);
        set("pause", playing.is_some() && !halted, Some(paused));
        set("stop_at_errors", true, Some(debug.at_errors));
        if let Some(command) = commands.get_mut("play") {
            (command.title, command.icon) = match playing {
                Some(_) => ("Stop".to_owned(), Some(Icon::Stop)),
                None => ("Play".to_owned(), Some(Icon::Play)),
            };
            // As elsewhere, the key goes on while a script stands still.
            command.shortcut = Some(match halted {
                true => Shortcut::new(Modifiers::SHIFT, Key::F5),
                false => Shortcut::plain(Key::F5),
            });
        }
        if let Some(command) = commands.get_mut("go_on") {
            command.shortcut = halted.then_some(Shortcut::plain(Key::F5));
        }
        let points = viewport.held_points(editor).is_some();
        let file = file.and_then(|path| beside.get(&path));
        let (undo, redo) = match undone.and_then(|path| beside.get(&path)) {
            Some(file) => (file.undo_label(), file.redo_label()),
            None => (editor.undo_label(), editor.redo_label()),
        };
        for (id, enabled) in [
            ("delete", own || points || file.is_some()),
            ("duplicate", any || file.is_some()),
            ("undo", undo.is_some()),
            ("redo", redo.is_some()),
        ] {
            if let Some(command) = commands.get_mut(id) {
                command.enabled = enabled;
            }
        }
        for (id, name, step) in [("undo", "Undo", undo), ("redo", "Redo", redo)] {
            if let Some(command) = commands.get_mut(id) {
                command.title = step.map_or(name.to_owned(), |step| format!("{name} {step}"));
            }
        }
    }

    /// Commands whose keys were pressed. Letters belong to the camera while
    /// it flies, and to a list that is searched by typing.
    fn shortcuts(&mut self, ctx: &Context) -> Vec<&'static str> {
        if self.question.is_some() || self.palette.is_open() || self.files.is_asking() {
            return Vec::new();
        }
        let focus = ctx.memory(|memory| memory.focused());
        let on = |id: Option<studio_ui::Id>| id.is_some() && focus == id;
        let files = self.files.has_keyboard(ctx);
        let flying = self.view.takes_letters(&self.viewport);
        let letters = !flying && !on(self.outline.id) && !files;
        // The game has the keyboard, apart from what stops it.
        let game = self.playing.as_ref().is_some_and(|game| game.focused);
        // Letters that another editor does not know must not change the level.
        let file = self.active_file().and_then(|path| self.beside.get(path));
        let mut off = Vec::new();
        let plain: Vec<&'static str> = (self.commands.iter())
            .filter(|command| {
                let Some(shortcut) = command.shortcut.filter(|_| command.enabled) else {
                    return false;
                };
                let held = shortcut.modifiers;
                let typed = shortcut.key.name().chars().count() == 1;
                let types = typed && !(held.ctrl || held.command || held.alt);
                (game && !commands::PLAY.contains(&command.id))
                    || (types && !letters)
                    || (types && file.is_some_and(|file| !file.takes(command.id)))
                    // Delete and undo in the files must not change the level.
                    || (command.category == "Edit" && files)
            })
            .map(|command| command.id)
            .collect();
        for id in plain {
            if let Some(command) = self.commands.get_mut(id) {
                command.enabled = false;
                off.push(id);
            }
        }
        let pressed = self.commands.take_shortcuts(ctx);
        for id in off {
            if let Some(command) = self.commands.get_mut(id) {
                command.enabled = true;
            }
        }
        pressed
    }

    fn status(&self) -> String {
        let editor = &self.session.editor;
        let chosen = editor.selection();
        let mut parts = vec![match (chosen.len(), chosen.first()) {
            (1, Some(&id)) => editor.name(id).unwrap_or("Unnamed").to_owned(),
            (0, _) => format!("{} objects", editor.level().entities.len()),
            (many, _) => format!("{many} selected"),
        }];
        if let Some(at) = self.under {
            parts.push(format!("{:.2}, {:.2}, {:.2} m", at.x, at.y, at.z));
        }
        if let Some(path) = self.staging.leader().filter(|_| self.staging.shows()) {
            let name = file_name(Path::new(path));
            parts.push(match self.staging.recording {
                true => format!("keys what is moved in {name}"),
                false => format!("shows {name}"),
            });
        }
        match self.session.loading() {
            0 => {}
            1 => parts.push("reading 1 file".to_owned()),
            many => parts.push(format!("reading {many} files")),
        }
        match self.session.problems().len() {
            0 => {}
            1 => parts.push("1 file has a problem".to_owned()),
            many => parts.push(format!("{many} files have problems")),
        }
        if self.viewport.drawing.is_some() {
            parts.push("click to put points, on the first one to close, Escape to end".to_owned());
        }
        parts.extend(self.session.path_problems().iter().cloned());
        match self.messages.mistakes() {
            0 => {}
            1 => parts.push("1 mistake in scripts".to_owned()),
            many => parts.push(format!("{many} mistakes in scripts")),
        }
        if self.files.scanning() {
            parts.push("looking for files".to_owned());
        }
        if self.session.records() {
            parts.push("writes down a script".to_owned());
        }
        match self.guests {
            0 => {}
            1 => parts.push("an agent works here too".to_owned()),
            many => parts.push(format!("{many} agents work here too")),
        }
        parts.join("   ·   ")
    }

    fn complain(&mut self, error: &EditError) {
        self.toasts.push(ToastKind::Error, error.to_string());
    }

    fn report(&mut self, done: Result<(), EditError>) {
        if let Err(error) = done {
            self.complain(&error);
        }
    }

    // --- Commands ----------------------------------------------------------

    fn run(&mut self, id: &'static str) {
        let file = match id {
            "undo" | "redo" => self.undo_file(),
            _ => self.active_file(),
        };
        if let Some(path) = file.map(str::to_owned)
            && let Some(file) = self.beside.get_mut(&path)
            && file.takes(id)
            && self.working.is_none()
        {
            if id == "save" {
                self.save_file(&path);
            } else {
                file.command(id);
            }
            return;
        }
        let Some((name, inputs)) = commands::call_of(&self.commands, id) else {
            return;
        };
        let title = self.commands.get(id).map(|command| command.title.clone());
        let step = Step {
            label: title.as_deref().map(|title| title.trim_end_matches('…')),
            token: None,
        };
        let done = self.act(&name, inputs, step).map(drop);
        self.report(done);
    }

    /// Run the level as it is now, saved or not.
    fn play(&mut self) {
        self.viewport.cancel(&mut self.session.editor);
        self.messages.clear();
        // The game begins with the level as it is, and shows cutscenes itself.
        self.beside.quiet(&mut Level {
            session: &mut self.session,
            viewport: &mut self.viewport,
            staging: &mut self.staging,
            wearing: &self.wearing,
            scripts: &mut self.scripts,
            words: self.texts.book(),
            game: None,
        });
        let session = &mut self.session;
        let stops = (&self.scripts.stops, self.debug.at_errors);
        let language = self.texts.language();
        match Playing::start(session, self.sound, language, stops, &mut self.messages) {
            Ok(game) => {
                let unsaved: Vec<_> = (self.beside.unsaved())
                    .map(|path| file_name(Path::new(path)))
                    .collect();
                if !unsaved.is_empty() {
                    let text = format!("The game uses {} as last saved", unsaved.join(", "));
                    self.toasts.push(ToastKind::Info, text);
                }
                self.playing = Some(game);
                self.dock.open(VIEW);
            }
            Err(error) => self.messages.add(LogLevel::Error, error),
        }
    }

    /// The game cannot go on.
    fn give_up(&mut self, error: String) {
        self.messages.add(LogLevel::Error, error);
        self.stop();
    }

    /// Stops at the next line that any script runs.
    fn pause_scripts(&mut self) {
        if let Some(playing) = &self.playing {
            playing.pause_scripts();
            self.debug.set_pausing(true);
        }
    }

    /// Shows a line of a script, counted from 1 in its file.
    fn go_to_line(&mut self, path: &str, line: u32) {
        self.open_file(path);
        if let Some(Editor::Script(script)) = self.beside.get_mut(path) {
            script.go_to(script.place_of(line.saturating_sub(1)));
        }
    }

    /// Lets the script go on that stands still.
    fn go_on(&mut self, go: Go) {
        let Some(playing) = &mut self.playing else {
            return;
        };
        let done = playing.go(go, &mut self.messages);
        if done.is_ok() && playing.halt().is_none() && !self.game_seen {
            // The game goes on only where somebody can see it.
            self.dock.open(VIEW);
        }
        if let Err(error) = done {
            self.give_up(error);
        }
    }

    /// Shows where a script stands still, and finds out what somebody points at there.
    fn watch_halt(&mut self, ctx: &Context) {
        let Some(playing) = &mut self.playing else {
            self.scripts.standing = None;
            return;
        };
        if playing.take_halted() {
            self.debug.halted();
            self.halts += 1;
            if !self.dock.is_showing(DEBUGGER) {
                // It is about as wide as the messages, and nobody needs both at once.
                self.dock.open(MESSAGES);
                self.dock.open(DEBUGGER);
            }
            self.show_halt();
            ctx.request_repaint();
            return;
        }
        let (halt, mut tell) = playing.standing();
        let Some(halt) = halt else {
            self.scripts.standing = None;
            return;
        };
        if let Some(standing) = &mut self.scripts.standing
            && let Some(text) = standing.wanted().map(str::to_owned)
        {
            let chosen = (self.debug.frame(halt)).filter(|frame| frame.file == standing.path);
            let worth = chosen.and_then(|frame| {
                let question = script_screen::Question::Value(frame.clone(), text);
                Some(tell(question).ok()?.first()?.text.clone())
            });
            standing.answer(worth);
            ctx.request_repaint();
        }
    }

    /// Shows the line of the chosen function of the script that stands still.
    fn show_halt(&mut self) {
        let halt = self.playing.as_ref().and_then(Playing::halt);
        let Some(frame) = halt.and_then(|halt| self.debug.frame(halt)).cloned() else {
            return;
        };
        // The same stop can show at another function.
        self.halts += 1;
        self.scripts.standing = Some(Standing::new(frame.file.clone(), frame.line, self.halts));
        self.go_to_line(&frame.file, frame.line);
    }

    fn stop(&mut self) {
        self.playing = None;
        self.debug.set_pausing(false);
        self.scripts.standing = None;
        // The renderer has the game's level now.
        self.changes += 1;
    }

    fn save_file(&mut self, path: &str) {
        match self.store_files(&[path.to_owned()]) {
            Ok(()) => self.toasts.push(ToastKind::Success, "Saved"),
            Err(error) => self.toasts.push(ToastKind::Error, error),
        }
    }

    /// Writes files of panels, and the level if only its table changes with that: it says what is in
    /// the files, and the game would refuse others.
    fn store_files(&mut self, paths: &[String]) -> Result<(), String> {
        self.session.finish_saving();
        let clean = !self.session.editor.is_dirty() && !self.session.changed_outside();
        for path in paths {
            let file = self.beside.get_mut(path);
            let file = file.ok_or_else(|| format!("`{path}` is not open, so it has no changes"))?;
            file.save()?;
            if path == words_screen::FOLDER {
                self.texts.refresh();
            }
            if let Editor::Script(script) = file {
                // Before the game has the new lines.
                script.keep_stops(&mut self.scripts);
            }
        }
        // The game that runs takes a script over in the next frame.
        self.scripts.look_again();
        let assets = &self.session.editor.level().assets;
        if clean && assets.values().any(|asset| paths.contains(&asset.path)) {
            self.act("level.save", Loose::None, Step::default())
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Replaces what was found, in one script or in all, or takes that back.
    fn replace_in_scripts(&mut self, what: Option<Option<String>>) {
        self.session.finish_saving();
        let clean = !self.session.editor.is_dirty() && !self.session.changed_outside();
        let mut editors = self.beside.scripts();
        let open = |path: &str| editors.remove(path);
        let written = match what {
            Some(only) => self.search.replace(only.as_deref(), open),
            None => self.search.undo(open),
        };
        for script in self.beside.scripts().into_values() {
            script.keep_stops(&mut self.scripts);
        }
        self.scripts.look_again();
        let assets = &self.session.editor.level().assets;
        let known = |path: &String| assets.values().any(|asset| asset.path == *path);
        if clean && written.iter().any(known) {
            // As when a script is saved, for the level says what is in it.
            self.write(false, None);
        }
    }

    fn save(&mut self, next: Option<Next>) {
        if self.session.is_saving() {
            if next.is_none() {
                self.saves_again = true;
                return;
            }
            self.session.finish_saving();
        }
        if self.session.changed_outside() && self.session.path().exists() {
            self.question = Some(Question::Replace(next));
        } else {
            self.write(false, next);
        }
    }

    fn write(&mut self, replace: bool, next: Option<Next>) {
        let inputs = [("replace", replace.into())];
        // What comes next can only begin when the file is there.
        self.session.save_beside(next.is_none());
        let done = self.act("level.save", inputs, Step::default());
        self.session.save_beside(false);
        match (done, next) {
            (Ok(_), Some(next)) => self.go(next),
            (Ok(_), None) if self.session.is_saving() => self.ctx.request_repaint_after(SAVING),
            (Ok(_), None) => self.toasts.push(ToastKind::Success, "Saved"),
            (Err(error), _) => self.complain(&error),
        }
    }

    /// Tells what became of the level that was saved beside the window.
    fn watch_saving(&mut self, ctx: &Context) {
        match self.session.take_saved() {
            Some(Ok(())) => self.toasts.push(ToastKind::Success, "Saved"),
            Some(Err(error)) => self.complain(&error),
            None => {}
        }
        if self.session.is_saving() {
            ctx.request_repaint_after(SAVING);
        } else if std::mem::take(&mut self.saves_again) {
            self.save(None);
        }
    }

    /// Do something that forgets the level, after asking about changes.
    fn next(&mut self, next: Next) {
        self.session.finish_saving();
        let leaves = matches!(next, Next::Leave(_));
        let files = leaves && self.beside.unsaved().next().is_some();
        if self.session.editor.is_dirty() || files {
            self.question = Some(Question::Unsaved(next));
        } else {
            self.go(next);
        }
    }

    fn go(&mut self, next: Next) {
        self.stop();
        self.session.finish_saving();
        match next {
            Next::Leave(request) => self.request = Some(request),
            Next::Reload => {
                self.viewport.cancel(&mut self.session.editor);
                let done = self.act("level.reload", Loose::None, Step::default());
                self.report(done.map(drop));
            }
        }
    }

    /// Open a file that was just made.
    fn open_new(&mut self, ctx: &Context, path: &str) {
        self.open_file(path);
        self.files.rescan(ctx, self.session.root());
    }

    // --- Questions ---------------------------------------------------------

    fn ask(&mut self, ctx: &Context) {
        let Some(question) = self.question.take() else {
            return;
        };
        let level = file_name(self.session.path());
        match question {
            Question::Unsaved(next) => {
                let mut files: Vec<String> = Vec::new();
                if self.session.editor.is_dirty() {
                    files.push(level);
                }
                if matches!(next, Next::Leave(_)) {
                    let unsaved = self.beside.unsaved();
                    files.extend(unsaved.map(|path| file_name(Path::new(path))));
                }
                let title = format!("Save the changes to {}?", files.join(", "));
                let answer = Dialog::new(&title, &["Cancel", "Don't Save", "Save"])
                    .show(ctx, |ui| ui_text(ui, "They are lost otherwise."));
                match answer {
                    None => self.question = Some(Question::Unsaved(next)),
                    Some(Answer::Button(2)) => match self.beside.save_all() {
                        // The level last, because it says what is in the others.
                        Ok(()) => self.save(Some(next)),
                        Err(error) => self.toasts.push(ToastKind::Error, error),
                    },
                    Some(Answer::Button(1)) => self.go(next),
                    Some(_) => {}
                }
            }
            Question::Changed => {
                let title = format!("{level} was changed by another program");
                let lost = if self.session.editor.is_dirty() {
                    "Reading it again gives up your own unsaved changes."
                } else {
                    "Read it again to see the changes."
                };
                let answer = Dialog::new(&title, &["Keep Mine", "Read Again"])
                    .show(ctx, |ui| ui_text(ui, lost));
                match answer {
                    None => self.question = Some(Question::Changed),
                    Some(Answer::Button(1)) => self.go(Next::Reload),
                    Some(_) => {}
                }
            }
            Question::Replace(next) => {
                let title = format!("Replace {level}?");
                let answer = Dialog::new(&title, &["Cancel", "Replace"]).show(ctx, |ui| {
                    let text = "Another program changed the file since it was opened. \
                                Saving now gives up those changes.";
                    ui_text(ui, text);
                });
                match answer {
                    None => self.question = Some(Question::Replace(next)),
                    Some(Answer::Button(1)) => self.write(true, next),
                    Some(_) => {}
                }
            }
            Question::UnsavedFile(path) => {
                let title = format!("Save the changes to {}?", file_name(Path::new(&path)));
                let answer = Dialog::new(&title, &["Cancel", "Don't Save", "Save"])
                    .show(ctx, |ui| ui_text(ui, "They are lost otherwise."));
                match answer {
                    None => self.question = Some(Question::UnsavedFile(path)),
                    Some(Answer::Button(choice @ 1..)) => {
                        if choice == 2 {
                            self.save_file(&path);
                        }
                        let saved = (self.beside.get(&path)).is_none_or(|file| !file.is_dirty());
                        if choice == 1 || saved {
                            self.dock.close(&beside::panel_of(&path));
                            self.beside.close(&path);
                        }
                    }
                    Some(_) => {}
                }
            }
            Question::NewGraph { name, problem } => {
                let about = "It begins with the first clip of the model, and the object \
                             follows it.";
                let what = ("Make Animation Graph", "Make Graph", about);
                let ending = graph_screen::ENDING;
                match new_file(ctx, what, ending, name, problem.as_deref()) {
                    Named::Open(name) => self.question = Some(Question::NewGraph { name, problem }),
                    Named::Done(name, path) => {
                        let step = Step::once("Make Animation Graph");
                        let inputs = [("path", path.as_str().into())];
                        match self.act("file.create_graph", inputs, step) {
                            Ok(_) => self.open_new(ctx, &path),
                            Err(error) => {
                                let problem = Some(error.to_string());
                                self.question = Some(Question::NewGraph { name, problem });
                            }
                        }
                    }
                    Named::Cancelled => {}
                }
            }
            Question::New { new, name, problem } => {
                let words = (new.title, new.button, new.about);
                match new_file(ctx, words, new.ending, name, problem.as_deref()) {
                    Named::Open(name) => self.question = Some(Question::New { new, name, problem }),
                    Named::Done(name, path) => {
                        let kind = doing::Kind::of(&new);
                        let inputs = [("kind", kind.into()), ("path", path.as_str().into())];
                        match self.act("file.create", inputs, Step::default()) {
                            Ok(_) => {
                                self.open_new(ctx, &path);
                                if new.ending == script_screen::ENDING && !is_tool(&path) {
                                    let done = give_script(&mut self.session, &path);
                                    self.report(done);
                                }
                            }
                            Err(error) => {
                                let problem = Some(error.to_string());
                                self.question = Some(Question::New { new, name, problem });
                            }
                        }
                    }
                    Named::Cancelled => {}
                }
            }
            Question::Tool {
                paths,
                mut chosen,
                mut arguments,
            } => {
                let names: Vec<&str> = paths
                    .iter()
                    .map(|path| path.strip_prefix(TOOL_FOLDER).unwrap_or(path))
                    .collect();
                let answer = Dialog::new("Run Tool Script", &["Cancel", "Run"])
                    .main_enabled(!paths.is_empty())
                    .show(ctx, |ui| {
                        if paths.is_empty() {
                            let text = "The project has no scripts in its folder `tools` yet. \
                                        New Tool Script in the menu Tools makes one.";
                            return ui_text(ui, text);
                        }
                        ui_text(ui, "All that it does is one step to undo.");
                        let mut values = [chosen];
                        let width = ui.available_width();
                        let _ = choice(ui, "Script", &names, &mut values, width);
                        chosen = values[0];
                        let _ = TextField::new("Words for it, with spaces between them")
                            .show(ui, &mut arguments);
                    });
                match answer {
                    None => {
                        self.question = Some(Question::Tool {
                            paths,
                            chosen,
                            arguments,
                        });
                    }
                    Some(Answer::Button(1)) => {
                        self.arguments = arguments;
                        self.run_tool(&paths[chosen]);
                    }
                    _ => {}
                }
            }
            Question::SaveAs { mut name, problem } => {
                let there = self.beside(&name).exists();
                let main = if there { "Replace" } else { "Save" };
                let answer = Dialog::new("Save Level As", &["Cancel", main])
                    .main_enabled(!name.trim().is_empty())
                    .show(ctx, |ui| {
                        let _ = TextField::new("File name").show(ui, &mut name);
                        if there {
                            ui_text(ui, "There is already a file with this name.");
                        }
                        complaint(ui, problem.as_deref());
                    });
                match answer {
                    None => self.question = Some(Question::SaveAs { name, problem }),
                    Some(Answer::Button(1)) => {
                        let path = self.beside(&name);
                        let path = path.strip_prefix(self.session.root()).unwrap_or(&path);
                        let path = path.to_string_lossy().replace(MAIN_SEPARATOR, "/");
                        let inputs = [("path", path.as_str().into()), ("replace", there.into())];
                        match self.act("level.save_as", inputs, Step::default()) {
                            Ok(_) => {
                                self.toasts.push(ToastKind::Success, "Saved");
                                self.files.rescan(ctx, self.session.root());
                            }
                            Err(error) => {
                                let problem = Some(error.to_string());
                                self.question = Some(Question::SaveAs { name, problem });
                            }
                        }
                    }
                    Some(_) => {}
                }
            }
            Question::Prefab { mut name, problem } => {
                let answer = Dialog::new("Make Prefab", &["Cancel", "Make Prefab"])
                    .main_enabled(!name.trim().is_empty())
                    .show(ctx, |ui| {
                        let text = "The selection becomes a prefab, and a copy of it takes \
                                    its place.";
                        ui_text(ui, text);
                        let _ = TextField::new("Prefab name").show(ui, &mut name);
                        complaint(ui, problem.as_deref());
                    });
                match answer {
                    None => self.question = Some(Question::Prefab { name, problem }),
                    Some(Answer::Button(1)) => {
                        let inputs = [("name", name.trim().into())];
                        let step = Step::once("Make Prefab");
                        if let Err(error) = self.act("prefab.make", inputs, step) {
                            let problem = Some(error.to_string());
                            self.question = Some(Question::Prefab { name, problem });
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// Runs a script for the person at the screen, who sees what it says.
    fn run_tool(&mut self, path: &str) {
        let words = self.arguments.split_whitespace().map(Loose::from).collect();
        let inputs = [("path", path.into()), ("arguments", Loose::List(words))];
        let name = path.rsplit('/').next().unwrap_or(path);
        let step = format!("Run {}", name.trim_end_matches(".luau"));
        let owner = working::Owner::Person(path.to_owned());
        if let Err(problem) = self.start_script(&inputs.into(), &step, owner) {
            self.tool_is_over(path, Err(problem));
        }
    }

    fn tool_is_over(&mut self, path: &str, done: Result<Loose, Refusal>) {
        let name = path.rsplit('/').next().unwrap_or(path);
        match done {
            Ok(answer) => {
                let printed = answer.get("printed").and_then(Loose::list);
                let returned = answer.get("returned");
                let lines: Vec<&str> = (printed.unwrap_or_default().iter())
                    .chain(returned)
                    .filter_map(Loose::text)
                    .collect();
                if !lines.is_empty() {
                    self.dock.open(MESSAGES);
                }
                for line in lines {
                    self.messages.add(LogLevel::Info, format!("{path}: {line}"));
                }
                self.toasts.push(ToastKind::Success, format!("Ran {name}"));
            }
            Err(problem) => {
                self.dock.open(MESSAGES);
                self.messages.add(LogLevel::Error, problem.to_string());
            }
        }
    }

    /// The path of a level file in the same folder as this one.
    fn beside(&self, name: &str) -> PathBuf {
        let mut path = self.session.path().with_file_name(name.trim());
        if path.extension().is_none() {
            path.set_extension("bslevel");
        }
        path
    }
}

fn ui_text(ui: &mut Ui, text: &str) {
    ui.label(text);
}

fn complaint(ui: &mut Ui, problem: Option<&str>) {
    if let Some(problem) = problem {
        let color = Palette::of(ui).error;
        ui.label(RichText::new(problem).color(color));
    }
}

fn file_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    name.to_string_lossy().into_owned()
}

/// The sound bank that the selected object plays from.
fn bank_of_selection(session: &Session) -> Option<String> {
    let editor = &session.editor;
    let parts = editor.components(*editor.selection().first()?)?;
    let sound = parts.sound.as_ref().filter(|sound| sound.event.is_some())?;
    Some(inspector::asset_path(editor.level(), &sound.asset))
}

/// The particle effect of the selected object.
fn effect_of_selection(session: &Session) -> Option<String> {
    let editor = &session.editor;
    let parts = editor.components(*editor.selection().first()?)?;
    let effect = parts.effect.as_ref()?;
    Some(inspector::asset_path(editor.level(), &effect.asset))
}

/// The script of the selected object.
fn script_of_selection(session: &Session) -> Option<String> {
    let editor = &session.editor;
    let parts = editor.components(*editor.selection().first()?)?;
    let script = parts.script.as_ref()?;
    Some(inspector::asset_path(editor.level(), &script.asset))
}

/// Gives a new script to the selected objects that have none.
fn give_script(session: &mut Session, path: &str) -> Result<(), EditError> {
    let editor = &session.editor;
    let free = |id: &u64| {
        editor
            .components(*id)
            .is_some_and(|parts| parts.script.is_none())
    };
    let ids: Vec<u64> = editor.selection().iter().copied().filter(free).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let give = |_: u64, parts: &mut Components| {
        parts.script = Some(Script {
            asset: path.to_owned(),
            ..Script::default()
        });
    };
    changes::change_components(session, Step::once("New Script"), &ids, give)
}

/// The decal of the selected object.
fn decal_of_selection(session: &Session) -> Option<String> {
    let editor = &session.editor;
    let parts = editor.components(*editor.selection().first()?)?;
    let decal = parts.decal.as_ref()?;
    Some(inspector::asset_path(editor.level(), &decal.asset))
}

/// The first material of nodes that the selected object wears.
fn material_of_selection(session: &Session) -> Option<String> {
    let editor = &session.editor;
    let parts = editor.components(*editor.selection().first()?)?;
    let material = parts.model.as_ref()?.materials.values().next()?;
    Some(inspector::asset_path(editor.level(), material))
}

/// A kind of file that can be made here.
#[derive(Clone, Copy)]
struct NewFile {
    title: &'static str,
    button: &'static str,
    about: &'static str,
    ending: &'static str,
    /// What it is called if nobody says otherwise.
    stem: &'static str,
    /// It goes into the folder of the first file of these kinds.
    near: &'static [AssetKind],
    create: fn(&Path, &str) -> Result<(), String>,
}

const NEW_BANK: NewFile = NewFile {
    title: "New Sound Bank",
    button: "Make Bank",
    about: "It holds sound events, music and mixer settings. Objects play its events, and \
            scripts play all of it.",
    ending: sound_screen::ENDING,
    stem: "sounds",
    near: &[AssetKind::Sound],
    create: sound_screen::create,
};

const NEW_EFFECT: NewFile = NewFile {
    title: "New Particle Effect",
    button: "Make Effect",
    about: "Fire, smoke, sparks, rain and the like. Objects have effects, and scripts start them.",
    ending: effect_screen::ENDING,
    stem: "effect",
    near: &[AssetKind::Effect],
    create: effect_screen::create,
};

const NEW_SCRIPT: NewFile = NewFile {
    title: "New Script",
    button: "Make Script",
    about: "It says what an object does. The selected object gets it, unless it has one already.",
    ending: script_screen::ENDING,
    stem: "script",
    near: &[AssetKind::Script],
    create: script_screen::create,
};

const NEW_TOOL: NewFile = NewFile {
    title: "New Tool Script",
    button: "Make Script",
    about: "It works on the level that is open, with all that the menus can do. Run Tool Script in \
            the menu Tools starts it.",
    ending: script_screen::ENDING,
    stem: "tool",
    near: &[],
    create: script_screen::create_tool,
};

const NEW_DECAL: NewFile = NewFile {
    title: "New Decal",
    button: "Make Decal",
    about: "A mark that lies on whatever is there: bullet holes, posters, puddles, the tracks of \
            tyres. Objects have decals, and scripts leave them.",
    ending: decal_screen::ENDING,
    stem: "decal",
    near: &[AssetKind::Decal],
    create: decal_screen::create,
};

const NEW_MATERIAL: NewFile = NewFile {
    title: "New Material",
    button: "Make Material",
    about: "What a surface looks like, from nodes with wires between them: rust, wet stone, \
            lines of light, water. Models wear materials, and scripts change their parameters.",
    ending: material_screen::ENDING,
    stem: "material",
    near: &[AssetKind::Material],
    create: material_screen::create,
};

const NEW_MIND: NewFile = NewFile {
    title: "New Mind",
    button: "Make Mind",
    about: "What a character does and when: guards on patrol, enemies that chase and take cover, \
            shy animals. Objects have minds, and senses to see and hear with.",
    ending: mind_screen::ENDING,
    stem: "mind",
    near: &[AssetKind::Mind],
    create: mind_screen::create,
};

const NEW_MENU: NewFile = NewFile {
    title: "New Menu or Display",
    button: "Make Screen",
    about: "What players see over the game: menus, health bars, conversations. Scripts open it \
            with ui.open and fill in its parts by their names.",
    ending: menu_screen::ENDING,
    stem: "menu",
    near: &[AssetKind::Screen],
    create: menu_screen::create,
};

const NEW_GRAPH: NewFile = NewFile {
    title: "New Animation Graph",
    button: "Make Graph",
    about: "Which movements a figure has, how they blend, and when it goes from one to the next.",
    ending: graph_screen::ENDING,
    stem: "graph",
    near: &[AssetKind::Animation],
    create: graph_screen::create_empty,
};

const NEW_SEQUENCE: NewFile = NewFile {
    title: "New Cutscene",
    button: "Make Cutscene",
    about: "Who moves where, what the camera sees and what is heard, over time. An object in the \
            level has it and says who plays the roles.",
    ending: sequence_screen::ENDING,
    stem: "cutscene",
    near: &[AssetKind::Sequence],
    create: sequence_screen::create,
};

/// What came of the question for the name of a new file.
enum Named {
    Open(String),
    /// What was typed, and the path with its ending.
    Done(String, String),
    Cancelled,
}

fn new_file(
    ctx: &Context,
    (title, button, about): (&str, &str, &str),
    ending: &str,
    mut name: String,
    problem: Option<&str>,
) -> Named {
    let answer = Dialog::new(title, &["Cancel", button])
        .main_enabled(!name.trim().is_empty())
        .show(ctx, |ui| {
            ui_text(ui, about);
            let _ = TextField::new("File in the project").show(ui, &mut name);
            complaint(ui, problem);
        });
    match answer {
        None => Named::Open(name),
        Some(Answer::Button(1)) => {
            let mut path = name.trim().to_owned();
            let ending = format!(".{ending}");
            if !path.ends_with(&ending) {
                path += &ending;
            }
            Named::Done(name, path)
        }
        Some(_) => Named::Cancelled,
    }
}
