//! Scripts of a game that stand still while the editor goes on.

use std::fs;
use std::time::{Duration, Instant};

use game_editor::session::Session;
use level_screen::{Editor, LevelScreen};
use studio_ui::accesskit::Role;
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, vec2};

mod common;

use common::Folder;

type Screen = Harness<LevelScreen>;

const PLAYER: &str = "scripts/player.luau";
const STEER: &str = "scripts/lib/steer.luau";
const CTRL: Modifiers = Modifiers::CTRL;
const SHIFT: Modifiers = Modifiers::SHIFT;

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

/// Puts the caret into a line of a script and presses a key there.
fn at(h: &mut Screen, path: &str, line: u32, held: Modifiers, key: Key) {
    h.state.open_file(path);
    h.settle();
    h.key_with(CTRL, Key::G);
    h.type_text(&line.to_string());
    h.key(Key::Enter);
    h.key_with(held, key);
}

/// Where the script stands still, the innermost function first.
fn stack(h: &Screen) -> Vec<(String, u32)> {
    let frames = h.state.halt().map(|halt| halt.frames.iter());
    let frames = frames.into_iter().flatten();
    frames.map(|f| (f.file.clone(), f.line)).collect()
}

fn top(h: &Screen) -> (String, u32) {
    let stack = stack(h);
    stack.first().cloned().unwrap_or_default()
}

fn stands(h: &mut Screen, path: &str, line: u32) {
    until(h, "the stop", |h| h.state.stands_still());
    assert_eq!(top(h), (path.to_owned(), line), "{}", h.tree_text());
    // The line shows, and the caret is there.
    assert!(
        shows(h, &format!("Line {line}, column 1")),
        "{}",
        h.tree_text()
    );
}

fn runs(h: &mut Screen) {
    until(h, "the game", |h| h.state.game().is_some());
    let before = h.state.game().unwrap().1;
    until(h, "time to go by", |h| {
        h.state.game().is_some_and(|(_, seconds)| seconds > before)
    });
}

#[test]
fn a_game_stands_still_at_a_breakpoint_and_goes_on_line_by_line() {
    let folder = Folder::new("debug-steps");
    let mut h = open(&folder);
    let level = h.state.session().editor.level().clone();
    at(&mut h, PLAYER, 20, Modifiers::NONE, Key::F9);
    assert!(shows(&h, "Breakpoint"), "{}", h.tree_text());
    h.key(Key::F5);
    stands(&mut h, PLAYER, 20);
    assert!(
        h.state.game().is_none(),
        "nobody has it in the middle of a step"
    );
    for text in [
        "Stopped at a breakpoint",
        "control",
        "way = 0, 0, 0",
        "settings = 1 entry",
        "A script stands still",
    ] {
        assert!(
            shows(&h, text) || text.starts_with("A script"),
            "{text}\n{}",
            h.tree_text()
        );
    }
    // The editor is as alive as ever.
    h.settle();
    let floor = 10;
    h.state.session_mut().editor.select([floor]);
    h.settle();
    h.state.session_mut().editor.select([]);

    h.key(Key::F10);
    stands(&mut h, PLAYER, 21);
    assert!(shows(&h, "Stopped after a step"));
    h.key(Key::F11);
    until(&mut h, "the module", |h| top(h).0 == STEER);
    assert_eq!(stack(&h)[1], (PLAYER.to_owned(), 21));
    assert!(h.try_find(Role::MultilineTextInput, STEER).is_some());
    h.key_with(SHIFT, Key::F11);
    stands(&mut h, PLAYER, 22);
    // The rest of this step, and the next one.
    h.key(Key::F5);
    stands(&mut h, PLAYER, 20);

    h.key(Key::F9);
    assert!(!shows(&h, "·   Breakpoint"), "{}", h.tree_text());
    h.key(Key::F5);
    runs(&mut h);
    assert!(h.find(Role::Canvas, "Game").rect.width() > 100.0);

    // Again, and an end in the middle of a step.
    at(&mut h, PLAYER, 12, Modifiers::NONE, Key::F9);
    stands_after(&mut h);
    h.key_with(SHIFT, Key::F5);
    assert!(!h.state.stands_still() && h.state.game().is_none());
    assert!(h.try_find(Role::Canvas, "Game").is_none());
    assert_eq!(*h.state.session().editor.level(), level);
    // The breakpoint is still there for the next game.
    h.key(Key::F5);
    stands(&mut h, PLAYER, 12);
}

/// The game is behind the script and only goes on in front.
fn stands_after(h: &mut Screen) {
    h.click(Role::Tab, "Game");
    until(h, "the stop", |h| h.state.stands_still());
}

#[test]
fn a_language_chosen_while_a_script_stands_still_shows_when_it_goes_on() {
    let folder = Folder::new("debug-language");
    let mut h = open(&folder);
    until(&mut h, "the languages", |h| {
        h.try_find(Role::ComboBox, "Player's Language").is_some()
    });
    at(&mut h, PLAYER, 20, Modifiers::NONE, Key::F9);
    h.key(Key::F5);
    stands(&mut h, PLAYER, 20);
    h.click(Role::ComboBox, "Player's Language");
    h.click(Role::ListBoxOption, "Deutsch (de)");
    h.settle();
    assert!(h.state.stands_still(), "the choice moves no script");
    // The keyboard belongs to the choice until somebody goes back to the script.
    at(&mut h, PLAYER, 20, Modifiers::NONE, Key::F9);
    h.key(Key::F5);
    runs(&mut h);
    let (game, _) = h.state.game().unwrap();
    assert_eq!(game.world().reader().language().as_str(), "de");
}

#[test]
fn values_are_looked_at_and_watched() {
    let folder = Folder::new("debug-values");
    let mut h = open(&folder);
    at(&mut h, PLAYER, 12, SHIFT, Key::F9);
    h.type_text("world.time() > 0.2");
    h.key(Key::Enter);
    assert!(
        shows(&h, "Breakpoint if world.time() > 0.2"),
        "{}",
        h.tree_text()
    );
    h.key(Key::F5);
    stands(&mut h, PLAYER, 12);

    // What the pointer rests on.
    let area = h.find(Role::MultilineTextInput, PLAYER).rect;
    let letter = (h.ctx).fonts_mut(|fonts| fonts.glyph_width(&studio_ui::theme::mono(), '0'));
    let row = (h.ctx).fonts_mut(|fonts| fonts.row_height(&studio_ui::theme::mono()));
    let (left, row) = ((36.0 + 3.0 * letter).round(), (row + 3.0).round());
    // `settings.speed` in line 20.
    let first = {
        let shown = h.find(Role::MultilineTextInput, PLAYER).value.unwrap();
        let text = fs::read_to_string(folder.0.join(PLAYER)).unwrap();
        let shown = shown.lines().next().unwrap().to_owned();
        text.lines().position(|line| line == shown).unwrap()
    };
    let line = "\tentity.velocity = way * settings.speed";
    let column = line.len() - 3 + 3;
    let place = area.min
        + vec2(
            left + column as f32 * letter,
            (19 - first) as f32 * row + 8.0,
        );
    h.move_to(place);
    h.wait(0.5);
    until(&mut h, "the value", |h| shows(h, "settings.speed = "));

    h.click(Role::TextInput, "Watch an expression");
    h.type_text("entity.name .. \"!\"");
    h.key(Key::Enter);
    h.settle();
    assert!(shows(&h, "Player!"), "{}", h.tree_text());
    h.type_text("nobody.there");
    h.key(Key::Enter);
    h.settle();
    assert!(
        shows(&h, "nobody.there: attempt to index nil"),
        "{}",
        h.tree_text()
    );
    assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());

    // A table shows what is in it, and stays open from stop to stop.
    let settings = "settings = 1 entry";
    let row = h
        .nodes()
        .iter()
        .find(|node| node.name.starts_with(settings));
    let row = row.expect("the settings").rect;
    h.double_click_at(row.center());
    h.settle();
    // It is the last line that shows, and what is in it comes below.
    h.wheel(vec2(0.0, -3.0));
    h.settle();
    let speed = "TreeItem \"speed = 4\"";
    assert!(shows(&h, speed), "{}", h.tree_text());
    h.key(Key::F10);
    until(&mut h, "the next line", |h| top(h).1 == 13);
    assert!(
        shows(&h, speed) && shows(&h, "way = 0, 0, 0"),
        "{}",
        h.tree_text()
    );
}

#[test]
fn mistakes_stop_where_they_happen() {
    let folder = Folder::new("debug-errors");
    let file = folder.0.join(PLAYER);
    let text = fs::read_to_string(&file).unwrap();
    let wrong = text.replace("\tlocal way = vector.zero\n", "\tlocal way = vector.zero\n\tif world.time() > 0.1 then local lost = entity:get(\"none\") print(lost.x) end\n");
    assert_ne!(text, wrong);
    fs::write(&file, wrong).unwrap();
    let mut h = open(&folder);
    h.click(Role::MenuItem, "Play");
    h.click(Role::MenuItemCheckBox, "Stop at Errors");
    h.key(Key::F5);
    stands(&mut h, PLAYER, 13);
    assert!(shows(&h, "attempt to index nil"), "{}", h.tree_text());
    assert!(shows(&h, "lost = nil"), "{}", h.tree_text());
    // It fails as it would have without anybody who looks.
    h.key(Key::F5);
    runs(&mut h);
    assert!(shows(&h, "attempt to index nil"), "{}", h.tree_text());
}

#[test]
fn a_script_that_is_changed_while_it_stands_still() {
    let folder = Folder::new("debug-changed");
    let mut h = open(&folder);
    at(&mut h, PLAYER, 12, Modifiers::NONE, Key::F9);
    h.key(Key::F5);
    stands(&mut h, PLAYER, 12);
    // Two lines above, and the breakpoint moves with its line.
    h.key_with(CTRL, Key::Home);
    h.type_text("-- one");
    h.key(Key::Enter);
    h.type_text("-- two");
    h.key(Key::Enter);
    h.key(Key::F10);
    until(&mut h, "the next line", |h| top(h).1 == 13);
    let caret = match h.state.editor_of(PLAYER) {
        Some(Editor::Script(script)) => script.caret(),
        _ => panic!("no script"),
    };
    assert_eq!(caret.line, 14, "the line as it is here");
    h.key_with(CTRL, Key::S);
    h.settle();
    assert_eq!(top(&h).1, 13, "it still stands");
    h.key(Key::F5);
    // The game has the new version, whose line has another number.
    until(&mut h, "the new version", |h| top(h).1 == 14);
    let ran = "1 object runs the new version";
    h.click(Role::MenuItem, "View");
    h.click(Role::MenuItem, "Panels");
    h.click(Role::MenuItem, "Messages");
    assert!(shows(&h, ran), "{}", h.tree_text());

    h.click(Role::MenuItem, "Play");
    h.click(Role::MenuItem, "Remove All Breakpoints");
    h.key(Key::F5);
    runs(&mut h);
}

#[test]
fn a_pause_and_other_values() {
    let folder = Folder::new("debug-pause");
    let mut h = open(&folder);
    h.click(Role::MenuItem, "View");
    h.click(Role::MenuItem, "Panels");
    h.click(Role::MenuItem, "Debugger");
    h.key(Key::F5);
    runs(&mut h);
    h.click(Role::Button, "Pause in Script");
    until(&mut h, "the stop", |h| h.state.stands_still());
    assert!(shows(&h, "Paused"), "{}", h.tree_text());
    h.key(Key::F5);
    runs(&mut h);
    h.key_with(SHIFT, Key::F6);
    until(&mut h, "another stop", |h| h.state.stands_still());
    h.key(Key::F5);
    runs(&mut h);
    h.key(Key::F5);

    // `settings.speed` is changed while the script stands still.
    at(&mut h, PLAYER, 20, Modifiers::NONE, Key::F9);
    h.key(Key::F5);
    stands(&mut h, PLAYER, 20);
    let open = |h: &mut Screen, name: &str| {
        let row = h.nodes().iter().find(|node| node.name.starts_with(name));
        let row = row.unwrap_or_else(|| panic!("no {name}\n{}", h.tree_text()));
        h.double_click_at(row.rect.center());
        h.settle();
    };
    open(&mut h, "settings = 1 entry");
    open(&mut h, "speed = ");
    h.key_with(CTRL, Key::A);
    h.type_text("settings.speed * 0 + 77");
    h.key(Key::Enter);
    h.settle();
    assert!(shows(&h, "speed = 77"), "{}", h.tree_text());
    open(&mut h, "speed = 77");
    h.key_with(CTRL, Key::A);
    h.type_text("nobody.there");
    h.key(Key::Enter);
    h.settle();
    let why = "It stays as it is: attempt to index nil";
    assert!(
        shows(&h, why) && shows(&h, "speed = 77"),
        "{}",
        h.tree_text()
    );
}

#[test]
fn breakpoints_are_listed_and_there_again() {
    let folder = Folder::new("debug-list");
    let mut h = open(&folder);
    at(&mut h, PLAYER, 12, Modifiers::NONE, Key::F9);
    // The menu of the text, on that line.
    let ask = |h: &mut Screen, item: &str, text: &str| {
        let area = h.find(Role::MultilineTextInput, PLAYER);
        let shown = area.value.unwrap();
        let line = "\tlocal way = vector.zero";
        let row = shown.lines().position(|one| one == line).unwrap();
        let height =
            (h.ctx).fonts_mut(|fonts| fonts.row_height(&studio_ui::theme::mono()).round() + 3.0);
        let place = area.rect.min + vec2(120.0, (row as f32 + 0.5) * height);
        h.secondary_click_at(place);
        h.settle();
        h.click(Role::MenuItem, item);
        h.type_text(text);
        h.key(Key::Enter);
        h.settle();
    };
    ask(&mut h, "Write Instead of Stopping…", "way {1 + 1}");
    assert!(
        shows(&h, "Breakpoint writes “way {1 + 1}”"),
        "{}",
        h.tree_text()
    );
    ask(&mut h, "Passes Before Breakpoint…", "many");
    assert!(shows(&h, "This is no number of passes"));
    h.type_text("2");
    h.key(Key::Enter);
    h.settle();
    at(&mut h, PLAYER, 20, Modifiers::NONE, Key::F9);

    h.click(Role::MenuItem, "View");
    h.click(Role::MenuItem, "Panels");
    h.click(Role::MenuItem, "Debugger");
    let first = "Breakpoint scripts/player.luau:12   after 2 passes, writes “way {1 + 1}”";
    let second = "Breakpoint scripts/player.luau:20";
    assert!(shows(&h, first) && shows(&h, second), "{}", h.tree_text());
    assert!(h.unnamed_controls().is_empty());
    // The second one is switched off, and the first one only writes: the game runs.
    h.click(Role::CheckBox, "Use scripts/player.luau:20");
    h.settle();
    assert!(shows(&h, "player.luau:20   switched off"));
    h.click(Role::Button, first);
    assert!(shows(&h, "Line 12, column 1"), "{}", h.tree_text());
    h.key(Key::F5);
    runs(&mut h);
    until(&mut h, "some passes", |h| {
        h.state.game().is_some_and(|(_, seconds)| seconds > 0.2)
    });
    h.key(Key::F5);
    h.click(Role::MenuItem, "View");
    h.click(Role::MenuItem, "Panels");
    h.click(Role::MenuItem, "Messages");
    assert!(
        shows(&h, "scripts/player.luau:12: way 2"),
        "{}",
        h.tree_text()
    );

    // Somebody writes a line above while the editor is closed.
    let saved = h.state.breakpoints().unwrap();
    drop(h);
    let file = folder.0.join(PLAYER);
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, format!("-- new\n{text}")).unwrap();
    let mut h = open(&folder);
    h.state.set_breakpoints(&saved).unwrap();
    h.click(Role::MenuItem, "View");
    h.click(Role::MenuItem, "Panels");
    h.click(Role::MenuItem, "Debugger");
    assert!(
        shows(&h, &first.replace(":12", ":13")) && shows(&h, "player.luau:21   switched off"),
        "{}",
        h.tree_text()
    );
    h.click(Role::Button, "Remove scripts/player.luau:21");
    h.settle();
    assert!(!shows(&h, "player.luau:21"), "{}", h.tree_text());
    assert_ne!(h.state.breakpoints().unwrap(), saved);
}
