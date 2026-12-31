//! Six screens with a lot in them, and what a person does there.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::channel;

use animation_core::graph_def::GraphDef;
use game_editor::session::Session;
use graph_screen::GraphScreen;
use live_link::level_document::Entity;
use project_screen::ProjectScreen;
use script_screen::{ScriptScreen, Scripts};
use sequence::{ClipDef, Curve, CutDef, Key as CurveKey, RoleDef, SequenceDef, SoundDef};
use sequence_screen::{Around, Files, Rehearsal, SequenceScreen, Thing};
use sound_screen::{SoundScreen, Sounds};
use studio::Studio;
use studio::settings::Store;
use studio_ui::accesskit::Role;
use studio_ui::egui::Event;
use studio_ui::{Key, Modifiers, PointerButton, Rect, pos2, vec2};

use crate::memory;
use crate::window::{Case, Window, emptied, head, key};

#[path = "../../../../domains/game/project-screen/tests/common/large.rs"]
mod large;

pub const NAMES: [&str; 6] = ["level", "sequence", "graph", "script", "project", "sound"];

/// The example game, from here.
pub const GAME: &str = "../../platform/game-script/examples/key_and_door";
const PROJECT_FILES: usize = 100_000;

pub fn measure(folder: &Path, screen: &str, only: Option<&str>, card: bool) {
    head(screen);
    let case = |name| Case::new(name, only);
    let before = memory::held()[0];
    match screen {
        "level" => level(folder, &case, card),
        "sequence" => sequence(folder, &case, card),
        "graph" => graph(folder, &case, card),
        "script" => script(folder, &case, card),
        "project" => project(folder, &case, card),
        "sound" => sound(folder, &case, card),
        _ => panic!("no screen {screen}, only {NAMES:?}"),
    }
    let [now, most] = memory::held();
    println!("memory: {before} MB before, {now} MB in the end, at most {most} MB");
}

type Cases<'a> = &'a dyn Fn(&'static str) -> Case;

pub fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("a folder");
    for entry in fs::read_dir(from).expect("a folder to copy") {
        let entry = entry.expect("readable");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("readable").is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copied");
        }
    }
}

/// A copy of the example game.
pub fn game(folder: &Path, name: &str) -> PathBuf {
    let to = emptied(folder, name);
    copy(&Path::new(env!("CARGO_MANIFEST_DIR")).join(GAME), &to);
    to
}

// --- the level ---------------------------------------------------------------

/// The example level with 3,000 more objects in 30 groups.
pub fn large_level(root: &Path) -> PathBuf {
    let session = Session::open(&root.join("levels/gate.bslevel")).expect("the level");
    let mut level = session.editor.level().clone();
    drop(session);
    let first = level.entities.keys().max().map_or(1, |last| last + 1);
    for group in 0..30 {
        let id = first + group * 101;
        let at = [
            (group % 6) as f32 * 4.0 - 10.0,
            0.0,
            (group / 6) as f32 * 4.0 - 8.0,
        ];
        let parent = Entity::new(format!("House {group}"), Default::default());
        level.entities.insert(id, parent.at(at));
        for one in 0..100 {
            let at = [(one % 10) as f32 * 0.3, (one / 10) as f32 * 0.3, 0.0];
            let mut entity = Entity::new(format!("Stone {group}-{one}"), Default::default()).at(at);
            entity.parent = Some(id);
            level.entities.insert(id + 1 + one, entity);
        }
    }
    let path = root.join("levels/large.bslevel");
    let mut session = Session::create(&path, level).expect("a new level");
    session.save(false).expect("the level is written");
    path
}

pub fn studio_with(level: Option<&Path>) -> Studio {
    let mut studio = Studio::new(Store::none(), Box::new(|_, _| channel().1));
    if let Some(level) = level {
        studio.open(level);
        assert!(studio.level().is_some(), "the level did not open");
    }
    studio
}

pub fn studio_rests(studio: &Studio) -> bool {
    let level = studio.level().expect("a level is open");
    let busy = level.session().loading() > 0 || level.session().laying();
    let files = level.files();
    !busy && !files.scanning() && !files.drawing()
}

fn level(folder: &Path, case: Cases, card: bool) {
    let root = game(folder, "level");
    let studio = Rc::new(RefCell::new(studio_with(Some(&large_level(&root)))));
    let shown = studio.clone();
    // The picture of the level itself would be another measurement. It shows as lines.
    let mut window = Window::new(card, move |ui| shown.borrow_mut().show(ui, None));
    window.until("the level is read", || studio_rests(&studio.borrow()));

    let rest = |window: &mut Window, _| window.frame(Vec::new());
    window.point(pos2(900.0, 400.0));
    window.case(&case("at rest"), 200, rest);
    let tree = window.find(Role::Tree, "Objects");
    let files = window.find(Role::ListBox, "Project files");
    window.case(&case("pointer over objects"), 200, |window, i| {
        window.point(tree.lerp_inside(vec2(0.4, 0.05 + i as f32 / 250.0)))
    });
    window.scroll(&case("scroll objects"), tree.center(), 3.0);
    window.scroll(&case("scroll files"), files.center(), 1.0);

    let one = {
        let studio = studio.borrow();
        let editor = &studio.level().expect("open").session().editor;
        let named = |id: &u64| editor.level().entities[id].name == "Stone 3-7";
        *editor
            .level()
            .entities
            .keys()
            .find(|id| named(id))
            .expect("a stone")
    };
    studio
        .borrow_mut()
        .level_mut()
        .expect("open")
        .session_mut()
        .editor
        .select([one]);
    window.frames(30);
    window.case(&case("an object is chosen"), 200, rest);
    if case("drag a number").wants() {
        let field = window.find(Role::SpinButton, "Position X").center();
        let to = field + vec2(120.0, 0.0);
        window.drag(&case("drag a number"), PointerButton::Primary, field, to);
    }
    if case("type a filter").wants() {
        let search = window.find(Role::TextInput, "Filter properties").center();
        window.click(search);
        window.case(&case("type a filter"), 60, |window, i| {
            let text = "position".as_bytes()[i / 4 % 8] as char;
            match i % 4 {
                0 if i < 32 => window.frame(vec![Event::Text(text.to_string())]),
                0 => window.frame(key(Key::Backspace, Modifiers::NONE)),
                _ => window.frame(Vec::new()),
            }
        });
        window.frame(key(Key::Escape, Modifiers::NONE));
        window.frames(5);
    }
    if case("drag a panel edge").wants() {
        // Between the objects and the view.
        let edge = pos2(tree.right() + 3.0, tree.center().y);
        let to = edge + vec2(140.0, 0.0);
        window.drag(&case("drag a panel edge"), PointerButton::Primary, edge, to);
    }
    if case("a menu is open").wants() {
        let menu = window.find(Role::MenuItem, "Edit").center();
        window.click(menu);
        window.case(&case("a menu is open"), 120, |window, i| {
            window.point(menu + vec2(20.0, 30.0 + i as f32 * 2.0))
        });
        window.frame(key(Key::Escape, Modifiers::NONE));
    }
    window.resize(&case("resize"));
    window.ctx.enable_accesskit();
    window.case(&case("at rest, read aloud"), 100, rest);
    window.ctx.disable_accesskit();
}

// --- a cutscene --------------------------------------------------------------

const LENGTH: f32 = 300.0;

/// Roles that all go about, with the keys spread evenly over their nine curves, five clips for
/// each, and cuts and sounds.
pub fn cutscene(roles: usize, keys: usize) -> SequenceDef {
    let each = keys / roles / 9;
    let curve = |of: usize| {
        let key = |at: usize| {
            let value = ((at * 7 + of * 13) % 23) as f32 / 4.0;
            CurveKey::new(LENGTH * at as f32 / each as f32, value)
        };
        Curve::new((0..each).map(key).collect())
    };
    let role = |number: usize| {
        let mut role = RoleDef {
            name: format!("Role {number}"),
            ..RoleDef::default()
        };
        for (axis, one) in role.moves.curves_mut().enumerate() {
            *one = curve(number + axis);
        }
        let clip = |at: usize| ClipDef {
            at: LENGTH * at as f32 / 5.0,
            length: LENGTH / 5.0 + 1.0,
            clip: "walk".to_owned(),
            ..ClipDef::default()
        };
        role.clips = (0..5).map(clip).collect();
        role
    };
    let cut = |at: usize| CutDef {
        at: at as f32 * 5.0,
        camera: Some(format!("Role {}", at % roles)),
        blend: 0.0,
    };
    let sound = |at: usize| SoundDef {
        at: at as f32 * 3.0,
        sound: "bell.wav".to_owned(),
        ..SoundDef::default()
    };
    SequenceDef {
        length: LENGTH,
        roles: (0..roles).map(role).collect(),
        cuts: (0..60).map(cut).collect(),
        sounds: (0..100).map(sound).collect(),
        ..SequenceDef::default()
    }
}

fn sequence(folder: &Path, case: Cases, card: bool) {
    let root = emptied(folder, "sequence");
    let text = cutscene(200, 50_000).to_json().expect("it can be written");
    fs::write(root.join("large.bsseq"), text).expect("the file");
    let mut stage = Rehearsal::default();
    for role in 0..200 {
        stage
            .things
            .insert(format!("Role {role}"), Thing::default());
    }
    let screen = SequenceScreen::open(&root, "large.bsseq").expect("the cutscene");
    let screen = Rc::new(RefCell::new(screen));
    let shown = screen.clone();
    let mut window = Window::new(card, move |ui| {
        let mut around = Around {
            stage: &mut stage,
            files: Files::default(),
            active: true,
        };
        shown.borrow_mut().show(ui, &mut around);
    });
    window.frames(30);
    let lanes = window.find(Role::Canvas, "Timeline");
    let rest = |window: &mut Window, _| window.frame(Vec::new());
    let middle = lanes.center();
    window.point(middle);
    window.case(&case("at rest"), 200, rest);
    window.case(&case("pointer over tracks"), 200, |window, i| {
        let by = i as f32;
        window.point(middle + vec2(by * 3.0 - 300.0, by - 100.0))
    });
    window.scroll(&case("scroll tracks"), middle, 3.0);
    window.case(&case("zoom"), 120, |window, i| {
        window.wheel(if i < 60 { 0.5 } else { -0.5 }, Modifiers::CTRL)
    });
    screen.borrow_mut().command("open_all");
    window.frames(5);
    window.scroll(&case("scroll, all open"), middle, 3.0);
    let ruler = window
        .find(Role::Slider, "Playhead")
        .lerp_inside(vec2(0.3, 0.8));
    let to = ruler + vec2(500.0, 0.0);
    let before = screen.borrow().time();
    window.point(ruler);
    window.drag(
        &case("drag the playhead"),
        PointerButton::Primary,
        ruler,
        to,
    );
    let after = screen.borrow().time();
    assert!(
        after != before || !case("drag the playhead").wants(),
        "the playhead stood still"
    );
    screen.borrow_mut().command("run");
    window.case(&case("playing"), 200, rest);
    screen.borrow_mut().command("run");
    window.frames(3);
    // Any role that is in sight, but not one of its parts.
    let is_role = |name: &str| {
        let number = name.strip_prefix("Role ");
        number.is_some_and(|number| number.parse::<u32>().is_ok())
    };
    let role = window.find_by(Role::TreeItem, "Role …", is_role);
    window.click(role.lerp_inside(vec2(0.3, 0.5)));
    screen.borrow_mut().command("curves");
    window.frames(5);
    window.case(&case("curves of a role"), 120, rest);
    window.resize(&case("resize"));
}

// --- an animation graph ------------------------------------------------------

/// Sixty states in ten columns, each with ways to the next two and back to the first.
pub fn large_graph() -> GraphDef {
    let states: Vec<String> = (0..60)
        .map(|i| {
            let clip = if i % 2 == 0 { "idle" } else { "walk" };
            let at = format!("[{}, {}]", i % 10 * 230, i / 10 * 110);
            format!(r#"{{ "name": "state {i}", "clip": "{clip}", "at": {at} }}"#)
        })
        .collect();
    let ways: Vec<String> = (0..60)
        .flat_map(|i| [(i, (i + 1) % 60), (i, (i + 10) % 60), ((i + 7) % 60, i)])
        .map(|(from, to)| {
            let when = r#"[{ "param": "speed", "op": ">", "value": 0.5 }]"#;
            format!(r#"{{ "from": "state {from}", "to": "state {to}", "when": {when} }}"#)
        })
        .collect();
    let text = format!(
        r#"{{ "format": "animation-graph", "version": 1,
        "parameters": [{{ "name": "speed", "type": "float" }}, {{ "name": "hit", "type": "trigger" }}],
        "clips": [{{ "name": "idle" }}, {{ "name": "walk" }}],
        "machines": [{{ "name": "body", "entry": "state 0",
          "states": [{}], "transitions": [{}] }}],
        "layers": [{{ "name": "base", "machine": "body" }}] }}"#,
        states.join(","),
        ways.join(",")
    );
    GraphDef::from_json(&text).expect("a graph")
}

fn graph(folder: &Path, case: Cases, card: bool) {
    let root = game(folder, "graph");
    let path = "models/large.bsanim";
    let text = large_graph().to_json().expect("it can be written");
    fs::write(root.join(path), text).expect("the file");
    let screen = GraphScreen::open(&root, path).expect("the graph");
    let screen = Rc::new(RefCell::new(screen));
    let shown = screen.clone();
    let models = ["models/guard.glb".to_owned()];
    screen.borrow_mut().try_on(Some(models[0].clone()));
    let mut window = Window::new(card, move |ui| shown.borrow_mut().show(ui, &models, None));
    let waits = screen.clone();
    window.until("the figure", move || !waits.borrow().trial().waiting());
    let state = window.find(Role::Button, "State state 24");
    let free = state.left_bottom() + vec2(-20.0, 25.0);
    window.point(free);
    let rest = |window: &mut Window, _| window.frame(Vec::new());
    window.case(&case("at rest"), 200, rest);
    window.case(&case("pointer over states"), 200, |window, i| {
        window.point(free + vec2(i as f32 * 2.0 - 200.0, i as f32 - 100.0))
    });
    window.drag(
        &case("drag a state"),
        PointerButton::Primary,
        state.center(),
        state.center() + vec2(120.0, 60.0),
    );
    window.drag(
        &case("move the board"),
        PointerButton::Middle,
        free,
        free + vec2(200.0, 100.0),
    );
    window.point(free);
    window.case(&case("zoom"), 120, |window, i| {
        window.wheel(if i < 60 { 0.3 } else { -0.3 }, Modifiers::NONE)
    });
    window.resize(&case("resize"));
}

// --- a script ----------------------------------------------------------------

/// Two thousand lines like those in the example game.
pub fn large_script() -> String {
    let guard = Path::new(env!("CARGO_MANIFEST_DIR")).join(GAME);
    let guard = fs::read_to_string(guard.join("scripts/rules.luau")).expect("the script");
    let mut text = String::from("--!nonstrict\n");
    let mut number = 0;
    while text.lines().count() < 2000 {
        for line in guard.lines() {
            // Each block has names of its own, or the checker finds nothing but repetitions.
            text.push_str(&line.replace("function ", &format!("function f{number}_")));
            text.push('\n');
        }
        number += 1;
    }
    text
}

fn script(folder: &Path, case: Cases, card: bool) {
    let root = emptied(folder, "script");
    let path = "scripts/large.luau";
    fs::create_dir_all(root.join("scripts")).expect("a folder");
    fs::write(root.join(path), large_script()).expect("the file");
    let screen = ScriptScreen::open(&root, path).expect("the script");
    let screen = Rc::new(RefCell::new(screen));
    let scripts = Rc::new(RefCell::new(Scripts::new(&root, String::new)));
    let (shown, all) = (screen.clone(), scripts.clone());
    let paths = [path.to_owned()];
    let mut window = Window::new(card, move |ui| {
        let mut all = all.borrow_mut();
        all.update(ui.ctx(), &paths);
        shown.borrow_mut().show(ui, &mut all);
    });
    window.until("the checker", || {
        let scripts = scripts.borrow();
        !scripts.problems().is_empty() && !scripts.is_busy()
    });
    let area = window.find(Role::MultilineTextInput, path);
    let middle = area.center();
    window.click(middle - vec2(300.0, 0.0));
    let rest = |window: &mut Window, _| window.frame(Vec::new());
    window.case(&case("at rest"), 200, rest);
    window.scroll(&case("scroll"), middle, 3.0);
    let line = "local speed = vector.magnitude(entity.velocity) * 2 ";
    window.frame(key(Key::End, Modifiers::NONE));
    let before = screen.borrow().text().len();
    window.case(&case("typing"), 208, |window, i| {
        let letter = line.as_bytes()[i / 4 % line.len()] as char;
        match i % 4 {
            0 => window.frame(vec![Event::Text(letter.to_string())]),
            _ => window.frame(Vec::new()),
        }
    });
    assert!(
        screen.borrow().text().len() > before || !case("typing").wants(),
        "nothing was written"
    );
    window.frame(key(Key::Escape, Modifiers::NONE));
    window.case(&case("walking with the keys"), 120, |window, i| {
        let down = if i < 60 { Key::PageDown } else { Key::PageUp };
        window.frame(key(down, Modifiers::NONE))
    });
    window.drag(
        &case("choose text"),
        PointerButton::Primary,
        middle - vec2(300.0, 200.0),
        middle + vec2(100.0, 200.0),
    );
    window.resize(&case("resize"));
}

// --- the files of a project --------------------------------------------------

fn project(folder: &Path, case: Cases, card: bool) {
    let root = folder.join(format!("project-{PROJECT_FILES}"));
    if !root.is_dir() {
        // Under another name first, so that one that was not finished is not taken for a whole one.
        let begun = emptied(folder, "project-begun");
        large::write(&begun, PROJECT_FILES);
        fs::rename(begun, &root).expect("renamed");
    }
    let files = Rc::new(RefCell::new(ProjectScreen::default()));
    let shown = files.clone();
    let mut window = Window::new(card, move |ui| {
        let mut files = shown.borrow_mut();
        files.update(ui.ctx());
        let _ = files.show(ui);
    });
    files.borrow_mut().rescan(&window.ctx, &root);
    window.until("the files are found", || !files.borrow().scanning());
    files.borrow_mut().reveal(&large::path(0, PROJECT_FILES));
    window.frames(5);
    window.until("the pictures are there", || !files.borrow().drawing());
    let grid = window.find(Role::ListBox, "Project files");
    let rest = |window: &mut Window, _| window.frame(Vec::new());
    window.point(grid.center());
    window.case(&case("at rest"), 200, rest);
    window.case(&case("pointer over files"), 200, |window, i| {
        window.point(grid.lerp_inside(vec2(0.1 + i as f32 / 260.0, 0.5)))
    });
    window.scroll(&case("scroll"), grid.center(), 1.0);
    window.scroll(&case("scroll fast"), grid.center(), 20.0);
    files.borrow_mut().search_for("_");
    window.until("everything is found", || !files.borrow().scanning());
    window.scroll(&case("scroll all as a grid"), grid.center(), 20.0);
    files.borrow_mut().as_list = true;
    window.frames(10);
    window.scroll(&case("scroll all as a list"), grid.center(), 20.0);
    files.borrow_mut().search_for("");
    let search = window.find(Role::TextInput, "Find a file").center();
    window.click(search);
    window.case(&case("type a search"), 60, |window, i| match i % 10 {
        0 => window.frame(vec![Event::Text(
            ["o", "a", "k", "_", "1", "2"][i / 10].to_owned(),
        )]),
        _ => window.frame(Vec::new()),
    });
    window.frame(key(Key::Escape, Modifiers::NONE));
    window.resize(&case("resize"));
}

// --- a sound bank ------------------------------------------------------------

/// A tone of two seconds as a file, 16 bits, one channel.
pub fn tone(hertz: f64) -> Vec<u8> {
    const RATE: u32 = 48_000;
    let mut out = Vec::new();
    out.extend(b"RIFF");
    out.extend((36 + RATE * 4).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16_u32.to_le_bytes());
    out.extend(1_u16.to_le_bytes());
    out.extend(1_u16.to_le_bytes());
    out.extend(RATE.to_le_bytes());
    out.extend((RATE * 2).to_le_bytes());
    out.extend(2_u16.to_le_bytes());
    out.extend(16_u16.to_le_bytes());
    out.extend(b"data");
    out.extend((RATE * 4).to_le_bytes());
    for frame in 0..RATE * 2 {
        let turn = f64::from(frame) * hertz / f64::from(RATE) * std::f64::consts::TAU;
        out.extend(((turn.sin() * 6000.0) as i16).to_le_bytes());
    }
    out
}

pub fn large_bank() -> String {
    let events: Vec<String> = (0..80)
        .map(|i| {
            format!(
                r#""event {i}": {{ "container": {{ "type": "layered", "layers": [
                {{ "name": "soft", "sound": "low.wav" }}, {{ "name": "hard", "sound": "high.wav" }}
                ] }}, "bindings": [{{ "param": "danger", "target": "layer_blend", "layer": "hard",
                "curve": [[0, 0], [4, 0.2], [10, 1]] }}], "loop": true }}"#
            )
        })
        .collect();
    format!(
        r#"{{ "format": "sound-bank", "version": 1,
        "params": [{{ "name": "danger", "min": 0, "max": 10 }}],
        "events": {{ {} }},
        "music": {{ "segments": {{
          "calm": {{ "sound": "low.wav", "bpm": 120, "length_frames": 48000 }},
          "fight": {{ "sound": "high.wav", "bpm": 120, "length_frames": 48000 }} }},
          "transitions": [{{ "from": "calm", "to": "fight", "sync": "beat" }}] }},
        "snapshots": {{ "underwater": {{ "buses": {{ "effects": {{ "volume": 0 }} }} }} }} }}"#,
        events.join(",")
    )
}

fn sound(folder: &Path, case: Cases, card: bool) {
    let root = emptied(folder, "sound");
    fs::create_dir_all(root.join("sounds")).expect("a folder");
    fs::write(root.join("sounds/low.wav"), tone(200.0)).expect("the file");
    fs::write(root.join("sounds/high.wav"), tone(2000.0)).expect("the file");
    let path = "sounds/large.bsbank";
    fs::write(root.join(path), large_bank()).expect("the file");
    let mut screen = SoundScreen::open(&root, path).expect("the sound bank");
    screen.play_through(Box::new(|| {
        let config = game_audio::EngineConfig::default();
        game_audio::AudioEngine::try_new_offline(config).map_err(|e| e.to_string())
    }));
    let files = ["sounds/high.wav", "sounds/low.wav"].map(str::to_owned);
    let names = BTreeMap::new();
    let mut window = Window::new(card, move |ui| {
        let sounds = Sounds {
            files: &files,
            names: &names,
        };
        screen.show(ui, sounds);
    });
    window.frames(30);
    let first = window.find(Role::Button, "Event event 0");
    window.click(first.center());
    window.frames(60);
    let rest = |window: &mut Window, _| window.frame(Vec::new());
    window.case(&case("at rest"), 200, rest);
    let column = Rect::from_min_size(first.min, vec2(first.width(), 500.0));
    window.case(&case("pointer over events"), 200, |window, i| {
        window.point(column.lerp_inside(vec2(0.5, i as f32 / 200.0)))
    });
    window.scroll(&case("scroll events"), column.center(), 3.0);
    if case("drag a number").wants() {
        let field = window.find(Role::SpinButton, "Volume").center();
        let to = field + vec2(100.0, 0.0);
        window.drag(&case("drag a number"), PointerButton::Primary, field, to);
    }
    let play = window.find(Role::Button, "Play").center();
    window.click(play);
    window.case(&case("playing"), 200, rest);
    window.resize(&case("resize"));
}
