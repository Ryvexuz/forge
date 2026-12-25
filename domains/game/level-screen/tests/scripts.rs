//! Scripts in the level editor: what is wrong with them shows before anybody plays, and they are
//! written beside the level.

use std::fs;
use std::time::{Duration, Instant};

use game_editor::session::Session;
use level_screen::LevelScreen;
use studio_ui::Key;
use studio_ui::accesskit::Role;
use studio_ui::harness::Harness;

mod common;

use common::Folder;

type Screen = Harness<LevelScreen>;

const DOOR: &str = "scripts/door.luau";

fn open(folder: &Folder) -> Screen {
    let session = Session::open(&folder.level()).unwrap();
    let mut screen = LevelScreen::new(session);
    screen.sound = false;
    let mut h = Harness::new([1440.0, 860.0], screen, |ui, screen| {
        screen.show(ui, None);
    });
    until(&mut h, "the files", |h| {
        h.state.session().loading() == 0 && !h.tree_text().contains("looking for files")
    });
    h
}

fn until(h: &mut Screen, what: &str, done: impl Fn(&Screen) -> bool) {
    let end = Instant::now() + Duration::from_secs(40);
    while !done(h) {
        let late = Instant::now() > end;
        assert!(!late, "waited too long for {what}\n{}", h.tree_text());
        std::thread::sleep(Duration::from_millis(5));
        h.frame();
    }
    h.settle();
}

fn shows(h: &Screen, text: &str) -> bool {
    h.tree_text().contains(text)
}

fn change(folder: &Folder, path: &str, from: &str, to: &str) {
    let file = folder.0.join(path);
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.contains(from), "{path} has no {from}");
    fs::write(file, text.replacen(from, to, 1)).unwrap();
}

fn messages(h: &mut Screen) {
    h.click(Role::MenuItem, "View");
    h.click(Role::MenuItem, "Panels");
    h.click(Role::MenuItem, "Messages");
}

#[test]
fn mistakes_in_scripts_show_before_anybody_plays() {
    let folder = Folder::new("mistakes");
    let text = fs::read_to_string(folder.0.join(DOOR)).unwrap();
    let line = text.lines().count() + 1;
    fs::write(folder.0.join(DOOR), format!("{text}wrold.log(\"open\")\n")).unwrap();
    let mut h = open(&folder);
    messages(&mut h);
    until(&mut h, "the mistake", |h| shows(h, "wrold"));
    let tree = h.tree_text();
    assert!(tree.contains(&format!("{DOOR}:{line}")), "{tree}");
    assert!(tree.contains("Messages (1)"), "{tree}");
    assert!(tree.contains("1 mistake in scripts"), "{tree}");

    // Playing is still allowed, and does not take the mistake away.
    h.key(Key::F5);
    until(&mut h, "the game", |h| h.state.game().is_some());
    messages(&mut h);
    assert!(shows(&h, "Messages (1)"), "{}", h.tree_text());

    // Another program repairs it, and the game that runs has the new version.
    fs::write(folder.0.join(DOOR), &text).unwrap();
    until(&mut h, "the repaired script", |h| {
        !shows(h, "wrold") && shows(h, "the new version")
    });
    assert!(!shows(&h, "Messages (1)"), "{}", h.tree_text());
}

#[test]
fn a_script_that_does_not_parse_is_no_reason_to_stop_the_game() {
    let folder = Folder::new("half");
    let mut h = open(&folder);
    h.key(Key::F5);
    until(&mut h, "the game", |h| h.state.game().is_some());
    change(&folder, DOOR, "local", "locl");
    until(&mut h, "what is wrong", |h| {
        shows(h, "The game goes on with the version before") && shows(h, "Messages (")
    });
    assert!(h.state.game().is_some());
}
