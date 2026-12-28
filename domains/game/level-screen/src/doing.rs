//! The commands of the level editor, for its menus, buttons and keys, and for scripts and agents:
//! all that [`game_editor::commands`] has for a level, and what only the screen can do.
//!
//! Those that begin with `ask.` open a dialog, so they are of use only to somebody who sits at the
//! screen. Everything else is there for all.

use std::sync::LazyLock;

use foundation::json::JsonValue;
use game_editor::commands::changes::ask;
use game_editor::commands::{Desk, Step, call, in_project, level_commands};
use game_editor::level_edit::{Drawing, EditError, NewPath};
use game_editor::session::Session;
use game_script::debug::Go;
use game_script::{TOOL_FOLDER, is_tool};
use reflect::command::{
    Call, Command, CommandDesc, Commands, Effect, Loose, Nothing, Record, Refusal,
};
use reflect::reflect;
use viewport_tools::{Camera, Mode, Side, Space};

use crate::{
    DEBUGGER, Editor, FILES, GROUND, LevelScreen, MESSAGES, NewFile, Next, OBJECTS, PROPERTIES,
    Question, Request, SEARCH, arrangement, bank_of_selection, beside, cutscene,
    decal_of_selection, effect_of_selection, graphs, material_of_selection, script_of_selection,
    settings, thinking,
};

impl Desk for LevelScreen {
    fn table() -> &'static Commands<Self> {
        table()
    }

    fn text(&self, path: &str) -> Option<String> {
        match self.beside.get(path)? {
            Editor::Script(script) => Some(script.text().to_owned()),
            _ => None,
        }
    }

    fn session(&self) -> &Session {
        &self.session
    }

    fn session_mut(&mut self) -> &mut Session {
        &mut self.session
    }

    fn here(&self) -> [f32; 3] {
        self.viewport.camera.pivot.to_array().map(|v| v as f32)
    }

    fn saved(&mut self) {
        self.told = false;
    }

    fn made_file(&mut self, path: &str) {
        self.files_changed();
        self.open_file(path);
    }

    fn content(&mut self, path: &str) -> Result<JsonValue, String> {
        let path = self.file_at(path)?;
        let values = self.beside.contents(&self.session, &path)?.values();
        self.close_unused();
        values
    }

    fn set_content(&mut self, path: &str, label: &str, to: &JsonValue) -> Result<(), String> {
        let path = self.file_at(path)?;
        let (step, editor) = self.beside.change(&self.session, &path)?;
        editor.contents().set_values(label, step, to)?;
        self.show_changed(&path);
        Ok(())
    }

    fn describe_content(&mut self, path: &str) -> Result<String, String> {
        let path = self.file_at(path)?;
        let text = self.beside.contents(&self.session, &path)?.describe();
        self.close_unused();
        Ok(text)
    }

    fn begins(&mut self) {
        self.beside.begins();
    }

    fn ends(&mut self, failed: bool) {
        self.beside.ends(failed);
        if failed {
            self.files_changed();
        }
        self.close_unused();
    }

    fn note_files(&mut self, on: bool) {
        self.beside.note(on);
    }

    fn noted_files(&mut self) -> Vec<Call> {
        self.beside.noted()
    }

    fn may(&self, command: &CommandDesc, _: &Loose) -> Result<(), Refusal> {
        self.waits_for_script(command)?;
        self.guest_may(command)
    }

    fn reloaded(&mut self) {
        self.readings += 1;
        self.told = false;
        self.outline.reset();
        self.inspector.reset();
        self.view.navigation.reset();
    }
}

/// All that the editor can be asked to do.
pub fn table() -> &'static Commands<LevelScreen> {
    static TABLE: LazyLock<Commands<LevelScreen>> = LazyLock::new(|| {
        let mut all = level_commands();
        add(&mut all);
        all
    });
    &TABLE
}

reflect! {
    #[reflect(version = 1)]
    pub struct Switch {
        #[reflect(help = "Without it, the other way around.")]
        on: Option<bool>
    }
}

impl Switch {
    fn turn(&self, what: &mut bool) {
        *what = self.on.unwrap_or(!*what);
    }
}

reflect! {
    pub enum Tool { Move, Rotate, Scale }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Choose {
        tool: Tool
    }
}

reflect! {
    pub enum Way { Plain, Road, River }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Draw {
        #[reflect(help = "Begins a new one. Without it, the path that is chosen goes on, and the \
                          tool is put away if it is out.")]
        kind: Option<Way>
    }
}

reflect! {
    pub enum Shown { Grid, Marks, Colliders, Effects, Navigation, BreakLines, Flat }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Show {
        #[reflect(help = "`marks` are the icons and lines of lamps, sounds and the like, \
                          `colliders` all shapes for physics, `effects` move, `flat` is without \
                          perspective.")]
        what: Shown,
        #[reflect(help = "Without it, the other way around.")]
        on: Option<bool>
    }
}

reflect! {
    pub enum From { Front, Back, Left, Right, Top, Bottom }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Stand {
        from: From
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Look {
        #[reflect(unit = "m", help = "What the camera looks at.")]
        at: Option<[f64; 3]>,
        #[reflect(unit = "m", help = "Where the camera stands.")]
        from: Option<[f64; 3]>,
        #[reflect(unit = "degrees", min = 1.0, max = 150.0, help = "How much it sees from top to bottom, such as 20 for something far away. Without this, as much as usual.")]
        fov: Option<f64>
    }
}

reflect! {
    pub enum Window {
        Objects, Files, Properties, Ground, Messages, Debugger, Texts, Controls, Network
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Open {
        panel: Window
    }
}

reflect! {
    pub enum Kind {
        SoundBank, Effect, Script, Decal, Material, Mind, Menu, Cutscene, Tool, AnimationGraph
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Create {
        kind: Kind,
        #[reflect(help = "A new file in the project, with the ending of its kind or without one.")]
        path: String,
        #[reflect(help = "Of a material: one of the ready-made ones, such as `planks`, `plaster`, \
                          `stones` or `roof`. Its pictures and sounds come along. Of a menu: \
                          `Main Menu`, `Pause Menu`, `Settings`, `Display` or `Conversation`. Any \
                          other name lists them all.")]
        ready: Option<String>,
        #[reflect(help = "Of a material: another one of the project. The new one is like it, but \
                          with values of its own.")]
        of: Option<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct AskNew {
        kind: Kind
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Path {
        #[reflect(help = "In the project.")]
        path: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Save {
        #[reflect(help = "In the project. Without it, every file that was changed and not saved.")]
        path: Option<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct SavedFiles {
        paths: Vec<String>
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Do {
        #[reflect(help = "A file of the project that has a panel.")]
        path: String,
        #[reflect(help = "What the panel is asked to do, such as `undo` or `duplicate`. \
                          `panel.commands` lists it.")]
        command: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Ability {
        command: String,
        title: String
    }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Abilities {
        commands: Vec<Ability>
    }
}

reflect! {
    pub enum Beside { SoundBank, Effect, Script, Decal, Material, Mind, Cutscene, Graph }
}

reflect! {
    #[reflect(version = 1)]
    pub struct Edit {
        #[reflect(help = "The file of this kind that the chosen object has.")]
        kind: Beside
    }
}

reflect! {
    pub enum How { On, Over, Into, Out }
}

reflect! {
    #[reflect(version = 1)]
    pub struct GoOn {
        #[reflect(default = How::On)]
        how: How
    }
}

impl Kind {
    fn new_file(&self) -> NewFile {
        match self {
            Self::SoundBank => crate::NEW_BANK,
            Self::Effect => crate::NEW_EFFECT,
            Self::Script => crate::NEW_SCRIPT,
            Self::Decal => crate::NEW_DECAL,
            Self::Material => crate::NEW_MATERIAL,
            Self::Mind => crate::NEW_MIND,
            Self::Menu => crate::NEW_MENU,
            Self::Cutscene => crate::NEW_SEQUENCE,
            Self::Tool => crate::NEW_TOOL,
            Self::AnimationGraph => crate::NEW_GRAPH,
        }
    }

    /// The word for it.
    pub fn of(new: &NewFile) -> &'static str {
        match new.ending {
            _ if new.title == crate::NEW_TOOL.title => "tool",
            sound_screen::ENDING => "sound_bank",
            effect_screen::ENDING => "effect",
            script_screen::ENDING => "script",
            decal_screen::ENDING => "decal",
            material_screen::ENDING => "material",
            mind_screen::ENDING => "mind",
            menu_screen::ENDING => "menu",
            graph_screen::ENDING => "animation_graph",
            _ => "cutscene",
        }
    }
}

/// The file of a kind that the chosen object has.
pub fn beside_of(session: &Session, kind: &Beside) -> Option<String> {
    match kind {
        Beside::SoundBank => bank_of_selection(session),
        Beside::Effect => effect_of_selection(session),
        Beside::Script => script_of_selection(session),
        Beside::Decal => decal_of_selection(session),
        Beside::Material => material_of_selection(session),
        Beside::Mind => thinking::of_selection(session),
        Beside::Cutscene => cutscene::of_selection(session),
        Beside::Graph => graphs::of_selection(session),
    }
}

const NOTHING: Nothing = Nothing {};

/// What panels of files know beside their own commands.
const ALL_PANELS: [(&str, &str); 9] = [
    ("undo", "Undo"),
    ("redo", "Redo"),
    ("save", "Save"),
    ("duplicate", "Duplicate"),
    ("delete", "Delete"),
    ("select_all", "Select All"),
    ("select_none", "Select Nothing"),
    ("group", "Group"),
    ("to_top", "To the Top"),
];

/// A command that cannot go wrong.
fn new<I: Record>(
    (name, title, help): (&str, &str, &str),
    effect: Effect,
    run: impl Fn(&mut LevelScreen, I) + Send + Sync + 'static,
) -> Command<LevelScreen> {
    Command::new(
        name,
        title,
        help,
        effect,
        move |screen: &mut LevelScreen, inputs| {
            run(screen, inputs);
            Ok(NOTHING)
        },
    )
}

/// One without inputs.
fn plain(
    words: (&str, &str, &str),
    effect: Effect,
    run: impl Fn(&mut LevelScreen) + Send + Sync + 'static,
) -> Command<LevelScreen> {
    new(words, effect, move |screen, _: Nothing| run(screen))
}

fn plays(screen: &LevelScreen) -> Result<(), String> {
    match screen.playing {
        Some(_) => Ok(()),
        None => Err("no game runs".to_owned()),
    }
}

fn stands_still(screen: &LevelScreen) -> Result<(), String> {
    match screen.stands_still() {
        true => Ok(()),
        false => Err("no script stands still".to_owned()),
    }
}

/// A path of the project with the ending of its kind.
fn new_path(session: &Session, path: &str, ending: &str) -> Result<String, String> {
    let ending = format!(".{ending}");
    let mut path = path.trim().to_owned();
    if !path.ends_with(&ending) {
        path += &ending;
    }
    match in_project(session, &path)?.symlink_metadata() {
        Ok(_) => Err(format!("`{path}` is there already")),
        Err(_) => Ok(path),
    }
}

/// The folder for a new file, if it is not there yet.
pub(crate) fn make_folder(session: &Session, path: &str) -> Result<(), String> {
    let file = in_project(session, path)?;
    let folder = file.parent().unwrap_or(&file);
    std::fs::create_dir_all(folder).map_err(|e| format!("`{path}` cannot be made: {e}"))
}

fn add(all: &mut Commands<LevelScreen>) {
    tools(all);
    views(all);
    files(all);
    games(all);
    questions(all);
    crate::project::add(all);
}

fn tools(all: &mut Commands<LevelScreen>) {
    use Effect::{Changes, Shows};
    let help = "Chooses what the handles in the view do.";
    all.add(new(
        ("tool.choose", "Choose Tool", help),
        Shows,
        |screen, what: Choose| {
            screen.viewport.sculpt = None;
            screen.viewport.drawing = None;
            screen.viewport.gizmo.mode = match what.tool {
                Tool::Move => Mode::Move,
                Tool::Rotate => Mode::Rotate,
                Tool::Scale => Mode::Scale,
            };
        },
    ));
    let help = "Takes the brush for the ground in hand, or puts it away.";
    all.add(new(
        ("tool.brush", "Shape Ground", help),
        Shows,
        |screen, what: Switch| {
            screen.viewport.drawing = None;
            let mut out = screen.viewport.sculpt.is_some();
            what.turn(&mut out);
            screen.viewport.sculpt = out.then(|| screen.ground.brush());
            if out {
                screen.dock.open(GROUND);
            }
        },
    ));
    let help = "Takes the tool in hand that puts points of paths where somebody clicks.";
    all.add(new(
        ("tool.draw", "Draw Path", help),
        Shows,
        |screen, what: Draw| {
            screen.viewport.sculpt = None;
            let begin = |kind| Some(Drawing::new(kind));
            // Without a kind it goes on with the path that is chosen, and puts itself away again.
            let editor = &screen.session.editor;
            let mut chosen = editor.selection().iter().copied();
            let chosen = chosen.next().filter(|_| chosen.next().is_none());
            let open = |id: &u64| editor.path(*id).is_some_and(|path| !path.closed);
            screen.viewport.drawing = match (what.kind, chosen.filter(open)) {
                (Some(Way::Plain), _) => begin(NewPath::Plain),
                (Some(Way::Road), _) => begin(NewPath::Road),
                (Some(Way::River), _) => begin(NewPath::River),
                (None, _) if screen.viewport.drawing.is_some() => None,
                (None, Some(path)) => Some(Drawing::onwards(path)),
                (None, None) => begin(NewPath::Plain),
            };
        },
    ));
    let help = "Lets the handles follow the axes of the object, or those of the level.";
    all.add(new(
        ("tool.own_axes", "Use Own Axes", help),
        Shows,
        |screen, what: Switch| {
            let space = &mut screen.viewport.gizmo.space;
            let mut own = *space == Space::Local;
            what.turn(&mut own);
            *space = if own { Space::Local } else { Space::World };
        },
    ));
    let help = "Lets the handles go in steps.";
    all.add(new(
        ("tool.snap", "Snap to Steps", help),
        Shows,
        |screen, what: Switch| {
            what.turn(&mut screen.viewport.snapping);
        },
    ));
    let help = "Removes the points of a path that are held in the view, or else what is chosen.";
    let delete = |screen: &mut LevelScreen, _: Nothing| {
        let session = &mut screen.session;
        let shown = |e: EditError| e.to_string();
        let held = screen.viewport.remove_held_points(&mut session.editor);
        if held.map_err(shown)? {
            session.note_deeds(screen.viewport.take_deeds());
        } else {
            ask(session, "object.remove", Loose::None, Step::default()).map_err(shown)?;
        }
        Ok(NOTHING)
    };
    all.add(Command::new("tool.delete", "Delete", help, Changes, delete));
}

fn views(all: &mut Commands<LevelScreen>) {
    use Effect::Shows;
    let help = "Says what the view shows besides the level.";
    all.add(new(
        ("view.show", "Show in View", help),
        Shows,
        |screen, what: Show| {
            let on = match what.what {
                Shown::Grid => &mut screen.view.grid,
                Shown::Marks => &mut screen.view.marks,
                Shown::Colliders => &mut screen.view.all_colliders,
                Shown::Effects => &mut screen.burning.moves,
                Shown::Navigation => &mut screen.view.navigation.on,
                Shown::BreakLines => &mut screen.view.cuts.on,
                Shown::Flat => &mut screen.viewport.camera.orthographic,
            };
            *on = what.on.unwrap_or(!*on);
        },
    ));
    let help = "Lets the camera look at what is chosen, or else at the whole level.";
    all.add(plain(
        ("view.frame", "Show Selection", help),
        Shows,
        |screen| {
            let shapes = screen.session.shapes();
            screen.viewport.frame(&screen.session.editor, shapes);
            screen.framed = true;
        },
    ));
    let help = "Lets the camera look along an axis.";
    all.add(new(
        ("view.stand", "Look Along Axis", help),
        Shows,
        |screen, what: Stand| {
            screen.framed = true;
            screen.viewport.camera.stand(match what.from {
                From::Front => Side::Front,
                From::Back => Side::Back,
                From::Left => Side::Left,
                From::Right => Side::Right,
                From::Top => Side::Top,
                From::Bottom => Side::Bottom,
            });
        },
    ));
    let help = "Puts the camera somewhere, or lets it look at something else from there.";
    let look = |screen: &mut LevelScreen, what: Look| {
        let camera = &mut screen.viewport.camera;
        let vector = foundation::vec::DVec3::from_array;
        let at = what.at.map_or(camera.pivot, vector);
        let from = what.from.map_or_else(|| camera.eye(), vector);
        let far = (at - from).length();
        if far < 1e-3 {
            return Err("the camera cannot look at where it stands".to_owned());
        }
        let orthographic = camera.orthographic;
        *camera = Camera::standing(camera.up, from, (at - from) / far, far);
        camera.orthographic = orthographic;
        if let Some(fov) = what.fov {
            camera.fov_y = fov.to_radians();
        }
        // It is where somebody wants it now.
        screen.framed = true;
        Ok(NOTHING)
    };
    all.add(Command::new("view.look", "Place Camera", help, Shows, look));
    let help = "Brings a panel to the front.";
    all.add(new(
        ("panel.open", "Open Panel", help),
        Shows,
        |screen, what: Open| {
            screen.dock.open(match what.panel {
                Window::Objects => OBJECTS,
                Window::Files => FILES,
                Window::Properties => PROPERTIES,
                Window::Ground => GROUND,
                Window::Messages => MESSAGES,
                Window::Debugger => DEBUGGER,
                Window::Texts => return screen.open_file(words_screen::FOLDER),
                Window::Controls | Window::Network => {
                    let [input, network] = settings::paths(&screen.session);
                    let controls = what.panel == Window::Controls;
                    return screen.open_file(if controls { &input } else { &network });
                }
            });
        },
    ));
    let help = "Puts all panels where they were at first.";
    all.add(plain(
        ("panel.reset", "Reset Panels", help),
        Shows,
        |screen| {
            screen.dock.set_layout(arrangement());
        },
    ));
    let help = "Opens the panel that finds texts in all scripts.";
    all.add(plain(
        ("script.find", "Find in Scripts", help),
        Shows,
        |screen| {
            let chosen = match screen
                .active_file()
                .and_then(|path| screen.beside.get(path))
            {
                Some(Editor::Script(script)) => script.selected().concat(),
                _ => String::new(),
            };
            screen.search.start(&chosen);
            if !screen.dock.is_open(SEARCH) {
                screen.dock.open(MESSAGES);
            }
            screen.dock.open(SEARCH);
        },
    ));
}

fn files(all: &mut Commands<LevelScreen>) {
    use Effect::{Changes, Files, Shows};
    let help = "Looks for files that other programs have put into the project.";
    all.add(plain(
        ("file.look_for_new", "Look for New Files", help),
        Shows,
        LevelScreen::files_changed,
    ));
    let help = "Takes back what was last moved, renamed or removed among the files.";
    all.add(plain(
        ("file.undo", "Undo in Files", help),
        Files,
        |screen| screen.files.undo(),
    ));
    let help = "Opens a file of the project in a panel.";
    let open = |screen: &mut LevelScreen, what: Path| {
        in_project(&screen.session, &what.path)?;
        screen.open_file(&what.path);
        Ok(what)
    };
    all.add(Command::new("file.open", "Open File", help, Shows, open));
    let help = "Writes changed files with an editor of their own: cutscenes, materials, effects, \
                menus, minds, animation graphs, sound banks, decals, texts, scripts and settings. \
                `level.save` writes the level.";
    let save = |screen: &mut LevelScreen, what: Save| {
        let paths = match what.path {
            Some(path) => vec![screen.file_at(&path)?],
            None => screen.beside.unsaved().map(str::to_owned).collect(),
        };
        screen.store_files(&paths)?;
        Ok(SavedFiles { paths })
    };
    all.add(Command::new("file.save", "Save Files", help, Files, save));
    let help = "Lists what the panel of a file can be asked to do.";
    let list = |screen: &mut LevelScreen, what: Path| {
        let path = screen.file_at(&what.path)?;
        screen.beside.contents(&screen.session, &path)?;
        let editor = screen.beside.get(&path).ok_or("the file is closed")?;
        let own = editor.commands().iter().map(|command| Ability {
            command: command.id.to_owned(),
            title: command.title.clone(),
        });
        let own: Vec<Ability> = own.collect();
        let more = ALL_PANELS
            .iter()
            .filter(|(id, _)| editor.takes(id) && !own.iter().any(|known| known.command == *id));
        let more: Vec<Ability> = more
            .map(|(id, title)| Ability {
                command: (*id).to_owned(),
                title: (*title).to_owned(),
            })
            .collect();
        let commands = more.into_iter().chain(own).collect();
        screen.close_unused();
        Ok(Abilities { commands })
    };
    let words = ("panel.commands", "List Commands of Panel");
    all.add(Command::new(words.0, words.1, help, Effect::Looks, list));
    let help = "Lets the panel of a file do what its buttons, menus and keys do, to what is chosen \
                there. `content.change` and the like say themselves what they are for.";
    let act = |screen: &mut LevelScreen, what: Do| {
        let path = screen.file_at(&what.path)?;
        let id = what.command.as_str();
        let steps = matches!(id, "undo" | "redo");
        if steps && !screen.beside.is_alone() {
            return Err(format!("a script cannot {id} what others did"));
        }
        let (_, editor) = screen.beside.change(&screen.session, &path)?;
        if !editor.takes(id) {
            return Err(format!("the panel of `{path}` knows no `{id}`"));
        }
        if id == "save" {
            screen.store_files(std::slice::from_ref(&path))?;
        } else {
            editor.command(id);
            screen.show_changed(&path);
        }
        Ok(NOTHING)
    };
    all.add(Command::new(
        "panel.run",
        "Run in Panel",
        help,
        Changes,
        act,
    ));
    let help = "Opens a file of the chosen object in a panel.";
    let edit = |screen: &mut LevelScreen, what: Edit| {
        let path = beside_of(&screen.session, &what.kind);
        let path = path.ok_or("what is chosen has no such file")?;
        screen.open_file(&path);
        Ok(Path { path })
    };
    all.add(Command::new("file.edit", "Edit File", help, Shows, edit));
    let help = "Makes a new file in the project. Undoing a script leaves it there.";
    let create = |screen: &mut LevelScreen, what: Create| {
        let new = what.kind.new_file();
        let path = new_path(&screen.session, &what.path, new.ending)?;
        if what.kind == Kind::Tool && !is_tool(&path) {
            return Err(format!("a tool script is in the folder `{TOOL_FOLDER}`"));
        }
        make_folder(&screen.session, &path)?;
        let root = screen.session.root();
        match (what.kind, what.ready, what.of) {
            (_, None, None) => (new.create)(root, &path)?,
            (Kind::Material, Some(ready), None) => {
                material_screen::create_ready(root, &path, &ready)?
            }
            (Kind::Material, None, Some(of)) => {
                in_project(&screen.session, &of)?;
                material_screen::create_instance(root, &path, &of)?;
            }
            (Kind::Material, ..) => {
                return Err("`ready` and `of` do not go together".to_owned());
            }
            (Kind::Menu, Some(ready), None) => menu_screen::create_ready(root, &path, &ready)?,
            _ => {
                return Err(
                    "only a material has `of`, and only a material or a menu has `ready`"
                        .to_owned(),
                );
            }
        }
        (screen.beside).made(&screen.session, Kind::of(&new), &path);
        screen.files_changed();
        Ok(Path { path })
    };
    all.add(Command::new(
        "file.create",
        "Create File",
        help,
        Files,
        create,
    ));
    let help = "Makes an animation graph with the first clip of the chosen figure, which follows \
                it from then on.";
    let graph = |screen: &mut LevelScreen, what: Path| {
        let path = new_path(&screen.session, &what.path, graph_screen::ENDING)?;
        make_folder(&screen.session, &path)?;
        graphs::create(&mut screen.session, &path)?;
        (screen.beside).made(&screen.session, Kind::of(&crate::NEW_GRAPH), &path);
        screen.files_changed();
        Ok(Path { path })
    };
    let graph = Command::new(
        "file.create_graph",
        "Make Animation Graph",
        help,
        Changes,
        graph,
    );
    all.add(graph.when(|screen: &LevelScreen| {
        let figure = graphs::figure_of_selection(&screen.session);
        figure
            .map(|_| ())
            .ok_or_else(|| "what is chosen has no clips".to_owned())
    }));
}

fn games(all: &mut Commands<LevelScreen>) {
    use Effect::Shows;
    let help = "Lets the level run as a game in the place of the view, or ends that.";
    all.add(new(
        ("play.run", "Play", help),
        Shows,
        |screen, what: Switch| match (
            what.on.unwrap_or(screen.playing.is_none()),
            screen.playing.is_some(),
        ) {
            (true, false) => screen.play(),
            (false, true) => screen.stop(),
            _ => {}
        },
    ));
    let help = "Lets the game stand still, or go on.";
    let pause = new(
        ("play.pause", "Pause", help),
        Shows,
        |screen, what: Switch| {
            if let Some(game) = &mut screen.playing {
                what.turn(&mut game.paused);
            }
        },
    );
    all.add(pause.when(plays));
    let help = "Lets a game that stands still go one step.";
    let step = plain(("play.step", "One Step", help), Shows, |screen| {
        if let Some(game) = &mut screen.playing {
            game.one_step = true;
        }
    });
    all.add(step.when(plays));
    let help = "Stops the game at the next line that any script runs.";
    let pause = plain(("script.pause", "Pause in Script", help), Shows, |screen| {
        screen.pause_scripts();
    });
    all.add(pause.when(plays));
    let help = "Lets a script that stands still go on: `on`, `over` calls, `into` them or `out` of \
                the function.";
    let go = new(
        ("script.go", "Continue", help),
        Shows,
        |screen, what: GoOn| {
            screen.go_on(match what.how {
                How::On => Go::On,
                How::Over => Go::Over,
                How::Into => Go::Into,
                How::Out => Go::Out,
            });
        },
    );
    all.add(go.when(stands_still));
    let help = "Lets the game stand still where a script goes wrong.";
    all.add(new(
        ("script.stop_at_errors", "Stop at Errors", help),
        Shows,
        |screen, what: Switch| {
            what.turn(&mut screen.debug.at_errors);
        },
    ));
    let help = "Removes all places where scripts stand still.";
    all.add(plain(
        ("script.clear_stops", "Remove All Breakpoints", help),
        Shows,
        |screen| {
            screen.scripts.stops.clear();
        },
    ));
}

fn questions(all: &mut Commands<LevelScreen>) {
    use Effect::Asks;
    let mut ask = |name, title, help, run: fn(&mut LevelScreen)| {
        all.add(plain((name, title, help), Asks, run));
    };
    let help = "Saves the level, and asks first if another program has changed its file.";
    ask("ask.save", "Save", help, |screen| screen.save(None));
    ask(
        "ask.save_as",
        "Save As",
        "Asks for another file for the level.",
        |screen| {
            let name = screen.session.path().file_name().unwrap_or_default();
            let name = name.to_string_lossy().into_owned();
            let problem = None;
            screen.question = Some(Question::SaveAs { name, problem });
        },
    );
    let help = "Reads the level again, and asks first if changes would be lost.";
    ask("ask.reload", "Reload From Disk", help, |screen| {
        screen.next(Next::Reload)
    });
    ask("ask.open", "Open", "Asks for another level.", |screen| {
        screen.request = Some(Request::Choose);
    });
    let help = "Asks for a folder, and writes the game into a new one there.";
    ask("ask.export", "Export Game", help, |screen| {
        screen.request = Some(Request::ExportTo);
    });
    let help = "Closes the level, and asks first if changes would be lost.";
    ask("ask.close", "Close Level", help, |screen| {
        screen.next(Next::Leave(Request::Close));
    });
    let help = "Ends the program, and asks first if changes would be lost.";
    ask("ask.quit", "Quit", help, |screen| {
        screen.next(Next::Leave(Request::Quit))
    });
    let help =
        "Lets agents and scripts outside of this window work on the level in it, or no longer.";
    ask("ask.share", "Let Agents Work Here", help, |screen| {
        screen.shares = !screen.shares;
    });
    let help = "Lists all commands, to be found by typing.";
    ask("ask.command", "Find Command", help, |screen| {
        screen.palette.open()
    });
    let help = "Asks which script of the folder `tools` should run.";
    ask("ask.script", "Run Tool Script", help, |screen| {
        let paths = screen.session.tools();
        // The one that is open is probably meant.
        let open = |path: &String| screen.beside.get(path).is_some();
        let chosen = paths.iter().position(open).unwrap_or(0);
        screen.question = Some(Question::Tool {
            paths,
            chosen,
            arguments: screen.arguments.clone(),
        });
    });
    let help = "Asks what a prefab of the chosen object should be called.";
    ask("ask.prefab", "Make Prefab", help, |screen| {
        let editor = &screen.session.editor;
        let id = editor.selection().first().copied().unwrap_or(0);
        let own = editor.name(id).unwrap_or_default();
        let name = game_editor::commands::prefab_name(&screen.session, own);
        let problem = None;
        screen.question = Some(Question::Prefab { name, problem });
    });
    let help = "Asks for the file of an animation graph for the chosen figure.";
    ask(
        "ask.new_graph",
        "Animation Graph for Object",
        help,
        |screen| {
            if let Some((model, _)) = graphs::figure_of_selection(&screen.session) {
                screen.question = Some(Question::NewGraph {
                    name: graphs::name_beside(screen.session.root(), &model),
                    problem: None,
                });
            }
        },
    );
    let help = "Asks what a new file of a kind should be called.";
    all.add(new(
        ("ask.new_file", "New File", help),
        Asks,
        |screen, what: AskNew| {
            let new = what.kind.new_file();
            // Beside others of its kind, or what it is made of. Those that lie deep in the folders
            // belong to something else, such as the sounds of a material.
            let by_kind = screen.files.by_kind();
            let mut others = new.near.iter().filter_map(|kind| by_kind.get(kind));
            let folder = others.find_map(|files| {
                let near = files.iter().min_by_key(|file| file.matches('/').count());
                near?.rsplit_once('/')
            });
            let stem = match folder {
                _ if what.kind == Kind::Tool => format!("{TOOL_FOLDER}{}", new.stem),
                Some((folder, _)) => format!("{folder}/{}", new.stem),
                None if new.ending == script_screen::ENDING => format!("scripts/{}", new.stem),
                None => new.stem.to_owned(),
            };
            screen.question = Some(Question::New {
                name: beside::free_path(screen.session.root(), &stem, new.ending),
                new,
                problem: None,
            });
        },
    ));
}

impl LevelScreen {
    /// The path of a file with an editor of its own. The texts are one file.
    pub(crate) fn file_at(&self, path: &str) -> Result<String, String> {
        in_project(&self.session, path)?;
        Ok(crate::texts::opened_as(path).to_owned())
    }

    /// Lets the person see what a command has changed, without taking them away from their work.
    fn show_changed(&mut self, path: &str) {
        let panel = beside::panel_of(path);
        let dirty = self.beside.get(path).is_some_and(Editor::is_dirty);
        if self.view_only || !dirty || self.dock.is_open(&panel) {
            return;
        }
        let active = self.dock.active_panel().map(str::to_owned);
        self.dock.open(crate::VIEW);
        self.dock.open(&panel);
        self.dock.open(crate::VIEW);
        if let Some(active) = active {
            self.dock.open(&active);
        }
    }

    /// Closes files that a command has only looked at.
    fn close_unused(&mut self) {
        if !self.beside.is_idle() {
            return;
        }
        let unused = self.beside.all().filter(|(path, editor)| {
            let changed = editor.undo_label().is_some() || editor.redo_label().is_some();
            !changed && !editor.is_dirty() && !self.dock.is_open(&beside::panel_of(path))
        });
        let unused: Vec<String> = unused.map(|(path, _)| path.to_owned()).collect();
        for path in unused {
            self.beside.close(&path);
        }
    }

    /// Does what a command says, as a button would. What it changes is one step to undo.
    pub fn run_command(
        &mut self,
        name: &str,
        inputs: &Loose,
        step: Step<'_>,
    ) -> Result<Loose, Refusal> {
        call(table(), self, name, inputs, step)
    }

    /// [`Self::run_command`] for the screen itself.
    pub(crate) fn act(
        &mut self,
        name: &str,
        inputs: impl Into<Loose>,
        step: Step<'_>,
    ) -> Result<Loose, EditError> {
        let done = self.run_command(name, &inputs.into(), step);
        done.map_err(|problem| EditError::Refused(problem.why().to_owned()))
    }
}
