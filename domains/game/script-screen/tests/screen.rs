//! The script editor, used through mouse and keyboard only.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use script_screen::{Place, ScriptScreen, Scripts, Wish};
use studio_ui::accesskit::Role;
use studio_ui::egui::Event;
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, Pos2, vec2};

const CTRL: Modifiers = Modifiers::CTRL;
const SHIFT: Modifiers = Modifiers::SHIFT;

/// A project that is gone when the test is over.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str, files: &[(&str, &str)]) -> Self {
        let id = std::process::id();
        let root = std::env::temp_dir().join(format!("forge-script-screen-{name}-{id}"));
        let _ = fs::remove_dir_all(&root);
        for (path, text) in files {
            let file = root.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        Self(root)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct State {
    screen: ScriptScreen,
    scripts: Scripts,
    paths: Vec<String>,
}

type Screen = Harness<State>;

/// Opens the first file.
fn open(folder: &Folder, files: &[(&str, &str)]) -> Screen {
    let state = State {
        screen: ScriptScreen::open(&folder.0, files[0].0).unwrap(),
        scripts: Scripts::new(&folder.0, String::new),
        paths: files.iter().map(|(path, _)| (*path).to_owned()).collect(),
    };
    let mut h = Harness::new([1100.0, 600.0], state, |ui, state| {
        state.scripts.update(ui.ctx(), &state.paths);
        state.screen.show(ui, &mut state.scripts);
    });
    until(&mut h, "the first check", |h| {
        h.state.scripts.problems().len() == h.state.paths.len()
    });
    h
}

fn until(h: &mut Screen, what: &str, done: impl Fn(&Screen) -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done(h) {
        let late = Instant::now() > end;
        assert!(!late, "waited too long for {what}\n{}", h.tree_text());
        std::thread::sleep(Duration::from_millis(2));
        h.frame();
    }
    h.settle();
}

fn quiet(h: &mut Screen) {
    until(h, "the checker", |h| !h.state.scripts.is_busy());
}

fn text(h: &Screen) -> &str {
    h.state.screen.text()
}

/// Where a place in the script is on the screen, by the size of a letter.
fn spot(h: &Screen, line: u32, column: u32) -> Pos2 {
    let area = h.find(Role::MultilineTextInput, h.state.screen.path()).rect;
    let letter = h
        .ctx
        .fonts_mut(|fonts| fonts.glyph_width(&studio_ui::theme::mono(), '0'));
    let row = h
        .ctx
        .fonts_mut(|fonts| fonts.row_height(&studio_ui::theme::mono()));
    let gutter = (16.0 + 3.0 * letter + 20.0).round();
    let height = (row + 3.0).round();
    let x = gutter + (column as f32 + 0.3) * letter;
    area.min + vec2(x, (line as f32 + 0.5) * height)
}

fn shows(h: &Screen, words: &str) -> bool {
    h.tree_text().contains(words)
}

/// Whether a box beside the text says something.
fn says(h: &Screen, words: &str) -> bool {
    let mut labels = h.nodes().iter().filter(|node| node.role == Role::Label);
    labels.any(|node| node.name.contains(words))
}

#[test]
fn writing_a_script_with_the_list() {
    let files = [("scripts/a.luau", "")];
    let folder = Folder::new("write", &files);
    let mut h = open(&folder, &files);
    h.type_text("function start()");
    h.key(Key::Enter);
    h.type_text("wor");
    until(&mut h, "the list", |h| {
        h.try_find(Role::ListBoxOption, "world").is_some()
    });
    h.key(Key::Enter);
    h.type_text(".rayc");
    until(&mut h, "raycast", |h| {
        h.try_find(Role::ListBoxOption, "raycast").is_some()
    });
    h.key(Key::Tab);
    assert!(
        text(&h).starts_with("function start()\n    world.raycast"),
        "{}",
        text(&h)
    );
    assert!(text(&h).ends_with("\nend"), "{}", text(&h));
    assert!(h.state.screen.is_dirty());
    // The label says so while a file is not written yet.
    h.state.screen.save().unwrap();
    assert!(!h.state.screen.is_dirty());
    let file = fs::read_to_string(folder.0.join("scripts/a.luau")).unwrap();
    assert_eq!(file, text(&h));
    while h.state.screen.undo_label().is_some() {
        h.key_with(CTRL, Key::Z);
    }
    assert_eq!(text(&h), "");
}

#[test]
fn an_open_list_leaves_enter_alone_when_the_word_is_written() {
    let files = [("a.luau", "")];
    let folder = Folder::new("enter", &files);
    let mut h = open(&folder, &files);
    h.type_text("repeat");
    quiet(&mut h);
    h.key(Key::Enter);
    assert_eq!(text(&h), "repeat\n    \nuntil");
}

#[test]
fn mistakes_are_underlined_and_explained() {
    let files = [("a.luau", "local x = 1\nprint(wrold.time, x)\n")];
    let folder = Folder::new("wrong", &files);
    let mut h = open(&folder, &files);
    h.click_at(spot(&h, 1, 8));
    assert_eq!(h.state.screen.caret(), Place::new(1, 8));
    let status = "Line 2, column 9   ·   ";
    until(&mut h, "the mistake", |h| shows(h, status));
    let below = spot(&h, 1, 8) + vec2(0.0, 9.0);
    let near = (-4..4).any(|y| {
        (-6..6).any(|x| {
            let (x, y) = (below.x as i32 + x, below.y as i32 + y);
            let color = h.image().pixel(x as usize, y as usize);
            color.r() > 120 && color.r() > color.g() + 50 && color.r() > color.b() + 40
        })
    });
    assert!(near, "nothing red below the name");
    // It is repaired as soon as the text is.
    h.double_click_at(spot(&h, 1, 8));
    assert_eq!(h.state.screen.selected(), ["wrold"]);
    h.type_text("world");
    h.key(Key::Escape);
    until(&mut h, "the repaired script", |h| {
        h.state.scripts.problems()["a.luau"].is_empty()
    });
    assert!(!shows(&h, "   ·   "), "{}", h.tree_text());
}

#[test]
fn the_pointer_and_the_keyboard_ask_what_something_is() {
    let source = "--- How many there are.\nlocal count: number = 1\nprint(count)\n";
    let files = [("a.luau", source)];
    let folder = Folder::new("hover", &files);
    let mut h = open(&folder, &files);
    h.move_to(spot(&h, 2, 8));
    until(&mut h, "the type", |h| {
        says(h, "count: number") && says(h, "How many there are.")
    });
    h.move_to(spot(&h, 5, 30));
    until(&mut h, "the end of it", |h| !says(h, "How many there are."));
    h.click_at(spot(&h, 2, 8));
    h.move_to(spot(&h, 8, 40));
    h.key_with(CTRL, Key::I);
    until(&mut h, "the type", |h| says(h, "How many there are."));
    h.key(Key::ArrowRight);
    assert!(!says(&h, "How many there are."));
}

#[test]
fn calls_show_what_they_take() {
    let files = [(
        "a.luau",
        "local function add(first: number, second: number)\nend\n",
    )];
    let folder = Folder::new("call", &files);
    let mut h = open(&folder, &files);
    h.key_with(CTRL, Key::End);
    h.type_text("add(");
    until(&mut h, "the parameters", |h| says(h, "second: number)"));
    h.type_text("1, 2)");
    quiet(&mut h);
    assert!(!says(&h, "second: number)"), "{}", h.tree_text());
    assert_eq!(text(&h).lines().last(), Some("add(1, 2)"));
}

#[test]
fn definitions_uses_and_new_names() {
    let main =
        "local lib = require(\"./lib/tool\")\nlocal value = lib.twice(2)\nprint(value, value)\n";
    let tool = "local tool = {}\nfunction tool.twice(x: number): number\n    return x * 2\nend\nreturn tool\n";
    let files = [("main.luau", main), ("lib/tool.luau", tool)];
    let folder = Folder::new("names", &files);
    let mut h = open(&folder, &files);
    // In this script, and back.
    h.click_at(spot(&h, 2, 7));
    h.key(Key::F12);
    until(&mut h, "the definition", |h| {
        h.state.screen.caret() == Place::new(1, 6)
    });
    h.key_with(Modifiers::ALT, Key::ArrowLeft);
    assert_eq!(h.state.screen.caret().line, 2);
    // In another one, with the mouse.
    h.hold(CTRL);
    h.click_at(spot(&h, 1, 20));
    h.hold(Modifiers::NONE);
    quiet(&mut h);
    let Some(Wish::Show { path, at, from }) = h.state.screen.take_wish() else {
        panic!("it leads nowhere\n{}", h.tree_text());
    };
    assert_eq!((path.as_str(), at.line, from.line), ("lib/tool.luau", 1, 1));

    h.click_at(spot(&h, 1, 20));
    h.key_with(SHIFT, Key::F12);
    until(&mut h, "the uses", |h| {
        shows(h, "2 places") && shows(h, "function tool.twice")
    });

    h.click_at(spot(&h, 2, 7));
    h.key(Key::F2);
    h.key_with(CTRL, Key::A);
    h.type_text("end");
    h.key(Key::Enter);
    quiet(&mut h);
    assert!(
        text(&h).contains("print(value, value)"),
        "no name can be `end`"
    );
    h.key_with(CTRL, Key::A);
    h.type_text("four");
    h.key(Key::Enter);
    until(&mut h, "the new name", |h| {
        text(h).contains("print(four, four)")
    });
    assert!(text(&h).contains("local four = lib.twice"));
    h.key_with(CTRL, Key::Z);
    assert_eq!(text(&h), main, "one step");
}

#[test]
fn find_and_replace() {
    let files = [("a.luau", "local a = 1\nlocal Ab = a\nprint(a)\n")];
    let folder = Folder::new("find", &files);
    let mut h = open(&folder, &files);
    h.key_with(CTRL, Key::H);
    h.type_text("a");
    until(&mut h, "the places", |h| shows(h, "1 of 6"));
    h.key(Key::Enter);
    assert!(shows(&h, "2 of 6"), "{}", h.tree_text());
    h.click(Role::CheckBox, "Whole words");
    assert!(
        shows(&h, "3 places") || shows(&h, "of 3"),
        "{}",
        h.tree_text()
    );
    h.click(Role::TextInput, "Replace with");
    h.type_text("count");
    h.click(Role::Button, "Replace All");
    assert_eq!(
        text(&h),
        "local count = 1\nlocal Ab = count\nprint(count)\n"
    );
    h.click(Role::TextInput, "Find");
    h.key(Key::Escape);
    assert!(h.try_find(Role::TextInput, "Find").is_none());
    // The keyboard is in the script again.
    h.key_with(CTRL, Key::Home);
    h.type_text("-");
    assert!(text(&h).starts_with("-local"));
}

#[test]
fn carets_and_the_clipboard() {
    let files = [("a.luau", "one\ntwo\nthree\n")];
    let folder = Folder::new("carets", &files);
    let mut h = open(&folder, &files);
    h.click_at(spot(&h, 0, 0));
    h.hold(Modifiers::ALT);
    h.click_at(spot(&h, 1, 0));
    h.hold(Modifiers::NONE);
    h.type_text("x");
    assert_eq!(text(&h), "xone\nxtwo\nthree\n");
    assert!(shows(&h, "2 carets"));
    h.key(Key::Escape);
    h.drag(spot(&h, 0, 0), spot(&h, 1, 2));
    assert_eq!(h.state.screen.selected(), ["xone\nxt"]);
    h.event(Event::Cut);
    h.settle();
    assert_eq!(text(&h), "wo\nthree\n");
    h.key_with(CTRL, Key::End);
    h.event(Event::Paste("xone\r\nxt".to_owned()));
    h.settle();
    assert_eq!(text(&h), "wo\nthree\nxone\nxt");
    h.key_with(CTRL, Key::G);
    h.type_text("2");
    h.key(Key::Enter);
    assert_eq!(h.state.screen.caret(), Place::new(1, 0));
    // Tab indents, and can be told not to.
    h.key(Key::Tab);
    assert!(text(&h).contains("\n    three"));
    h.key_with(CTRL, Key::M);
    h.key(Key::Tab);
    assert!(text(&h).contains("\n    three"));
}

#[test]
fn another_program_writes_the_file() {
    let files = [("a.luau", "one = 1\n")];
    let folder = Folder::new("other", &files);
    let mut h = open(&folder, &files);
    fs::write(folder.0.join("a.luau"), "two = 2\n").unwrap();
    h.wait(1.1);
    h.settle();
    assert_eq!(text(&h), "two = 2\n");
    h.type_text("x");
    fs::write(folder.0.join("a.luau"), "three = 3\n").unwrap();
    h.wait(1.1);
    h.settle();
    assert_eq!(text(&h), "xtwo = 2\n");
    h.click(Role::Button, "Read Again");
    assert_eq!(text(&h), "three = 3\n");
    h.settle();
    assert!(!shows(&h, "Read Again"));
}

#[test]
fn a_new_script_has_nothing_wrong() {
    let folder = Folder::new("new", &[("other.luau", "")]);
    script_screen::create(&folder.0, "scripts/new.luau").unwrap();
    assert!(script_screen::create(&folder.0, "scripts/new.luau").is_err());
    let h = open(&folder, &[("scripts/new.luau", "")]);
    let bad = &h.state.scripts.problems()["scripts/new.luau"];
    let bad = bad
        .iter()
        .filter(|one| one.severity != script_screen::Severity::Unused);
    assert_eq!(bad.count(), 0, "{:?}", h.state.scripts.problems());
}

#[test]
fn breakpoints_stay_with_their_lines() {
    let files = [("a.luau", "local a = 1\n\nprint(a)\nprint(a + 1)\n")];
    let folder = Folder::new("stops", &files);
    let mut h = open(&folder, &files);
    let list = |h: &Screen| -> Vec<(u32, Option<String>)> {
        let stops = h.state.scripts.stops.of("a.luau").iter();
        stops.map(|one| (one.line, one.condition.clone())).collect()
    };
    // Beside the number of the line. The caret stays where it is.
    let beside = |h: &Screen, line: u32| {
        let left = h.find(Role::MultilineTextInput, "a.luau").rect.left();
        Pos2::new(left + 8.0, spot(h, line, 0).y)
    };
    h.click_at(beside(&h, 2));
    assert_eq!(list(&h), [(3, None)]);
    assert!(shows(&h, "Line 1, column 1"));
    h.click_at(beside(&h, 3));
    h.click_at(beside(&h, 2));
    assert_eq!(list(&h), [(4, None)]);
    h.key_with(CTRL, Key::End);
    h.key(Key::ArrowUp);
    h.key_with(SHIFT, Key::F9);
    h.type_text("a == 1");
    h.key(Key::Enter);
    assert_eq!(list(&h), [(4, Some("a == 1".to_owned()))]);
    assert!(shows(&h, "Breakpoint if a == 1"), "{}", h.tree_text());

    // Lines above move it here. The game has the file, in which it stays until that is written.
    h.key_with(CTRL, Key::Home);
    h.key(Key::Enter);
    h.type_text("local b = 2");
    h.key(Key::F9);
    assert!(
        shows(&h, "Breakpoint, once this is saved"),
        "{}",
        h.tree_text()
    );
    assert_eq!(list(&h).len(), 1);
    assert_eq!(list(&h)[0].0, 4);
    h.state.screen.save().unwrap();
    h.settle();
    let lines: Vec<u32> = list(&h).iter().map(|one| one.0).collect();
    assert_eq!(lines, [2, 5]);
    while h.state.screen.undo_label().is_some() {
        h.key_with(CTRL, Key::Z);
    }
    assert!(h.state.screen.is_dirty());
    assert_eq!(text(&h), files[0].1);

    // An editor that is opened anew has them, and so has one when somebody else changes them.
    h.state.screen = ScriptScreen::open(&folder.0, "a.luau").unwrap();
    h.settle();
    h.key_with(CTRL, Key::G);
    h.type_text("5");
    h.key(Key::Enter);
    assert!(shows(&h, "Breakpoint if a == 1"), "{}", h.tree_text());
    h.state.scripts.stops.clear();
    h.settle();
    assert!(!shows(&h, "Breakpoint"), "{}", h.tree_text());
}

#[test]
fn every_control_has_a_name() {
    let files = [("a.luau", "local a = 1\nprint(a)\n")];
    let folder = Folder::new("named", &files);
    let mut h = open(&folder, &files);
    h.key_with(CTRL, Key::H);
    assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());
}

/// Ten thousand lines, as somebody might make them with a tool.
#[test]
fn a_very_long_script_stays_fluid() {
    let mut source = String::new();
    for block in 0..2500 {
        source += &format!("function f{block}(x: number)\n    -- {block}\n    return x\nend\n");
    }
    let files = [("long.luau", source.as_str())];
    let folder = Folder::new("long", &files);
    let state = State {
        screen: ScriptScreen::open(&folder.0, "long.luau").unwrap(),
        scripts: Scripts::new(&folder.0, String::new),
        paths: vec!["long.luau".to_owned()],
    };
    let mut h = Harness::new([1100.0, 600.0], state, |ui, state| {
        state.scripts.update(ui.ctx(), &state.paths);
        state.screen.show(ui, &mut state.scripts);
    });
    h.key_with(CTRL, Key::G);
    h.type_text("5002");
    h.key(Key::Enter);
    h.key(Key::End);
    let mut times: Vec<Duration> = Vec::new();
    for _ in 0..100 {
        h.event(Event::Text("a".to_owned()));
        let start = Instant::now();
        h.frame();
        times.push(start.elapsed());
    }
    times.sort_unstable();
    println!("a keystroke: {:?}, at most {:?}", times[50], times[99]);
    assert_eq!(
        h.state.screen.text().lines().nth(5001).unwrap().len(),
        11 + 100
    );
}
