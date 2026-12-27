//! Playing a level inside the editor.

use std::cell::Cell;
use std::fs;
use std::rc::Rc;

use foundation::vec::Vec3;
use game_editor::session::Session;
use game_script::{BreakHost as _, GameHost as _};
use level_screen::{Editor, LevelScreen};
use studio_ui::accesskit::Role;
use studio_ui::egui::{CursorGrab, ViewportCommand};
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, vec2};
use window_input::events::{EventKind, MouseButton};

mod common;

use common::Folder;

type Screen = Harness<LevelScreen>;

const W: u32 = 0x57;
const ESCAPE: u32 = 0x1b;
const PLAYER: u64 = 3;

fn open(folder: &Folder) -> Screen {
    let mut screen = LevelScreen::new(Session::open(&folder.level()).unwrap());
    screen.sound = false;
    let mut h = Harness::new([1200.0, 800.0], screen, |ui, screen| {
        screen.show(ui, None);
    });
    while h.state.session().loading() > 0 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        h.frame();
    }
    h
}

fn place(h: &Screen, id: u64) -> Vec3 {
    let (game, _) = h.state.game().expect("the game runs");
    game.world().entities().get(id).unwrap().world().translation
}

fn key(h: &mut Screen, code: u32, down: bool) {
    h.window_event(EventKind::Key { code, down });
}

#[test]
fn a_level_is_played_in_the_view_and_stays_as_it_was() {
    let folder = Folder::new("play");
    let mut h = open(&folder);
    let before = h.state.session().editor.level().clone();
    h.key(Key::F5);
    assert!(h.find(Role::Canvas, "Game").focused, "{}", h.tree_text());
    assert!(h.try_find(Role::Canvas, "3D view").is_none());

    let start = place(&h, PLAYER);
    key(&mut h, W, true);
    for _ in 0..30 {
        h.frame();
    }
    key(&mut h, W, false);
    h.settle();
    let after = place(&h, PLAYER);
    let way = start.z - after.z;
    assert!((1.2..=2.8).contains(&way), "went {way} m in half a second");
    h.settle();
    assert_eq!(place(&h, PLAYER).z, after.z, "it stops with the key");

    h.key(Key::F5);
    assert!(h.state.game().is_none());
    assert!(h.try_find(Role::Canvas, "3D view").is_some());
    let editor = &h.state.session().editor;
    assert_eq!(*editor.level(), before);
    assert!(!editor.is_dirty());
    assert_eq!(editor.undo_label(), None);
}

#[test]
fn letters_belong_to_the_game_and_not_to_the_tools() {
    let folder = Folder::new("play-letters");
    let mut h = open(&folder);
    let floor = 10;
    h.state.session_mut().editor.select([floor]);
    h.key(Key::F5);
    for (held, pressed) in [
        (Modifiers::NONE, Key::Delete),
        (Modifiers::NONE, Key::B),
        (Modifiers::CTRL, Key::D),
        (Modifiers::NONE, Key::Tab),
    ] {
        h.key_with(held, pressed);
    }
    assert!(h.find(Role::Canvas, "Game").focused);
    assert!(h.state.viewport().sculpt.is_none());
    assert!(!h.state.session().editor.is_dirty());

    // After a click elsewhere they work as always, and the game hears nothing.
    let start = place(&h, PLAYER);
    h.click(Role::TreeItem, "Floor");
    key(&mut h, W, true);
    h.settle();
    assert_eq!(place(&h, PLAYER).z, start.z);
    h.key(Key::Delete);
    assert!(h.state.session().editor.is_dirty());
    assert!(h.state.game().is_some(), "the copy goes on");
}

#[test]
fn a_game_waits_and_goes_on_step_by_step() {
    let folder = Folder::new("play-pause");
    let mut h = open(&folder);
    let step = |h: &Screen| h.find(Role::Button, "One Step").enabled;
    assert!(!step(&h));
    h.key(Key::F5);
    h.key(Key::F6);
    assert!(step(&h));
    key(&mut h, W, true);
    let start = place(&h, PLAYER);
    h.settle();
    assert_eq!(place(&h, PLAYER), start);
    let seconds = h.state.game().unwrap().1;
    for _ in 0..6 {
        h.key_frame(Modifiers::NONE, Key::F7);
    }
    let passed = h.state.game().unwrap().1 - seconds;
    let steps = (passed / game_runtime::world::STEP as f32).round();
    assert_eq!(steps, 6.0);
    assert!(place(&h, PLAYER).z < start.z);
    h.key(Key::F6);
    let there = place(&h, PLAYER);
    h.settle();
    assert!(place(&h, PLAYER).z < there.z);
}

#[test]
fn the_player_can_quit() {
    let folder = Folder::new("play-quit");
    let mut h = open(&folder);
    h.click(Role::Button, "Play");
    assert!(h.state.game().is_some());
    key(&mut h, ESCAPE, true);
    h.settle();
    assert!(h.state.game().is_none());
}

#[test]
fn a_mistake_in_a_script_is_shown() {
    let folder = Folder::new("play-mistake");
    let script = folder.0.join("scripts/key.luau");
    let text = fs::read_to_string(&script).unwrap();
    fs::write(&script, format!("{text}\nlocal broken = nil + 1\n")).unwrap();
    let mut h = open(&folder);
    h.click(Role::Button, "Play");
    let tree = h.tree_text();
    assert!(tree.contains("key.luau"), "{tree}");
    assert!(h.try_find(Role::Grid, "Messages").is_some(), "{tree}");
    h.click(Role::Button, "Clear");
    assert!(!h.find(Role::Button, "Clear").enabled);
}

#[test]
fn the_pointer_works_where_the_game_is() {
    let folder = Folder::new("play-pointer");
    let mut h = open(&folder);
    h.click(Role::Button, "Play");
    let view = h.find(Role::Canvas, "Game").rect;
    // Beside the view it is not for the game.
    let press = |h: &mut Screen, x: f32, y: f32| {
        h.move_to(studio_ui::pos2(x, y));
        h.frame();
        let (x, y) = (x as i32, y as i32);
        let button = MouseButton::Left;
        for down in [true, false] {
            h.window_event(EventKind::MouseButton { button, down, x, y });
        }
        h.frame();
    };
    press(&mut h, view.left() - 40.0, view.center().y);
    press(&mut h, view.center().x, view.center().y);
    assert!(h.state.game().is_some());
    // A closed level takes its game along.
    h.key_with(Modifiers::CTRL, Key::W);
    h.state.leave(level_screen::Request::Close);
    h.frame();
    assert!(h.state.game().is_none());
}

const HOLDS: &str = "
local start_before = start
function start()
    if start_before then start_before() end
    input.hold_mouse(true)
end
";

#[test]
fn a_game_holds_the_mouse_until_escape_a_pause_or_its_end() {
    let folder = Folder::new("play-mouse");
    let script = folder.0.join("scripts/key.luau");
    let text = fs::read_to_string(&script).unwrap();
    fs::write(&script, format!("{text}{HOLDS}")).unwrap();
    // The window is told in the frame after the one that ended the game.
    let held = Rc::new(Cell::new(false));
    let told = held.clone();
    let mut screen = LevelScreen::new(Session::open(&folder.level()).unwrap());
    screen.sound = false;
    let mut h = Harness::new([1200.0, 800.0], screen, move |ui, screen| {
        screen.show(ui, None);
        for command in ui.ctx().viewport(|viewport| viewport.commands.clone()) {
            if let ViewportCommand::CursorGrab(grab) = command {
                told.set(grab == CursorGrab::Locked);
            }
        }
    });
    while h.state.session().loading() > 0 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        h.frame();
    }
    let click = |h: &mut Screen| h.click(Role::Canvas, "Game");
    h.key(Key::F5);
    assert!(held.get());
    h.key(Key::F6);
    assert!(!held.get(), "a pause gives it back");
    h.key(Key::F6);
    assert!(held.get());
    h.click(Role::TreeItem, "Floor");
    assert!(!held.get(), "somebody works elsewhere");
    click(&mut h);
    assert!(held.get());
    h.key(Key::F5);
    assert!(h.state.game().is_none());
    assert!(!held.get(), "the game is over");
}

#[test]
fn a_wall_that_was_made_to_break_can_break_when_played() {
    let folder = Folder::new("play-breaking");
    let mut h = open(&folder);
    h.click(Role::TreeItem, "North wall");
    // Below its materials, at the end of its properties.
    let properties = h.find(Role::TextInput, "Name").rect.center();
    h.move_to(properties);
    h.wheel(vec2(0.0, -30.0));
    h.click(Role::Button, "Add part");
    h.click(Role::MenuItem, "Breaking");
    h.key(Key::F5);
    let (game, _) = h.state.game().expect("the game runs");
    let world = game.world();
    let wall = world.find_by_name("North wall").unwrap();
    assert_eq!(world.broken(wall), Some(0.0));
    let other = world.find_by_name("South wall").unwrap();
    assert_eq!(world.broken(other), None);
}

/// What can be read on the screen of the game.
fn read(h: &Screen) -> String {
    let (game, _) = h.state.game().expect("the game runs");
    let shown = game.world().screen().ui().shown();
    let texts: Vec<String> = shown.into_iter().map(|shown| shown.text).collect();
    texts.join("\n")
}

#[test]
fn a_level_is_played_in_the_language_of_a_player() {
    let folder = Folder::new("play-language");
    let mut h = open(&folder);
    // The texts are read on another thread.
    while h.try_find(Role::ComboBox, "Player's Language").is_none() {
        std::thread::sleep(std::time::Duration::from_millis(5));
        h.frame();
    }
    let choose = |h: &mut Screen, language: &str| {
        h.click(Role::ComboBox, "Player's Language");
        h.click(Role::ListBoxOption, language);
    };
    choose(&mut h, "Deutsch (de)");
    h.key(Key::F5);
    key(&mut h, W, true);
    let mut frames = 0;
    while !read(&h).contains("Die Tür ist verschlossen.") {
        frames += 1;
        assert!(frames < 2000, "the player never comes to the door");
        h.frame();
    }
    key(&mut h, W, false);
    // While it runs, too.
    choose(&mut h, "English (en)");
    h.frame();
    assert!(read(&h).contains("The door is locked."), "{}", read(&h));
}

#[test]
fn texts_are_changed_beside_the_level() {
    let folder = Folder::new("play-texts");
    let mut h = open(&folder);
    // Any of the languages opens all of them.
    h.state.open_file("words/de.bswords");
    h.settle();
    let cell = "The door is locked. Find the key.";
    let at = h.find(Role::GridCell, cell).rect.center();
    h.click_at(at);
    h.key(Key::F2);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("Locked!");
    h.key(Key::Enter);
    h.settle();
    let file = folder.0.join("words/en.bswords");
    assert!(!fs::read_to_string(&file).unwrap().contains("Locked!"));
    h.key_with(Modifiers::CTRL, Key::S);
    h.settle();
    assert!(fs::read_to_string(&file).unwrap().contains("Locked!"));
    assert!(
        !h.state.session().editor.is_dirty(),
        "the level is as it was"
    );
}

#[test]
fn what_a_character_does_and_knows_shows_beside_the_game() {
    let folder = Folder::new("play-mind");
    let mind = r#"{ "format": "mind", "version": 1, "root": { "do": "all", "children": [
        { "do": "set", "key": "mood", "value": "calm" },
        { "do": "wait", "name": "Stand", "seconds": 60 },
        { "do": "wait", "name": "Later", "seconds": 1 } ] } }"#;
    fs::write(folder.0.join("calm.bsmind"), mind).unwrap();
    let mut h = open(&folder);
    let session = h.state.session_mut();
    let asset = session.use_file("calm.bsmind", "Mind", 1).unwrap();
    let editor = &mut session.editor;
    let ids: Vec<u64> = editor
        .objects()
        .filter(|id| *id != PLAYER)
        .take(2)
        .collect();
    let done = editor.change_components("Mind", None, &ids, |_, parts| {
        parts.mind = Some(asset.clone());
    });
    done.unwrap();
    let names: Vec<String> = (ids.iter())
        .map(|id| editor.name(*id).unwrap().to_owned())
        .collect();
    h.key(Key::F5);
    for _ in 0..10 {
        h.frame();
    }
    h.state.open_file("calm.bsmind");
    h.settle();
    let running = |h: &mut Screen| -> Vec<bool> {
        let Some(Editor::Mind(screen)) = h.state.editor_of("calm.bsmind") else {
            panic!("the mind is open");
        };
        let nodes = screen.mind().root.children();
        nodes
            .iter()
            .map(|node| screen.is_running(node.id))
            .collect()
    };
    assert_eq!(running(&mut h), [false, true, false], "{}", h.tree_text());
    assert!(h.tree_text().contains("calm"), "{}", h.tree_text());
    h.click(Role::ComboBox, "Character");
    for name in &names {
        assert!(h.try_find(Role::ListBoxOption, name).is_some(), "{name}");
    }
    h.key(Key::Escape);
    // Without a game there is nobody to show.
    h.key(Key::F5);
    h.settle();
    assert_eq!(running(&mut h), [false; 3]);
}
