//! The menu editor, used through mouse and keyboard only.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use game_ui::{PartDef, READY_MADE, ScreenDef, Value};
use menu_screen::{Available, Chosen, MenuScreen};
use studio_ui::accesskit::Role;
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, Pos2, Vec2, pos2, vec2};
use words::{Book, Language, Table};

const PATH: &str = "menus/start.bsui";

/// Two parts that lie freely, and a column with three buttons.
const START: &str = r##"{
  "format": "game-screen",
  "version": 1,
  "modal": true,
  "looks": { "choice": { "width": 300, "height": 60, "background": "#334" } },
  "root": {
    "kind": "stack",
    "children": [
      { "kind": "label", "name": "title", "text": "Name", "left": 100, "top": 100, "width": 400, "height": 100 },
      { "kind": "image", "name": "badge", "right": 100, "bottom": 100, "width": 200, "height": 100 },
      { "kind": "column", "name": "list", "left": 800, "top": 400, "gap": 20, "children": [
        { "kind": "button", "name": "first", "look": "choice", "children": [{ "kind": "label", "text": "First" }] },
        { "kind": "button", "name": "second", "look": "choice", "children": [{ "kind": "label", "text": "Second" }] },
        { "kind": "toggle", "name": "third" }
      ] }
    ]
  }
}"##;

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn folder(name: &str, text: &str) -> Folder {
    let id = std::process::id();
    let to = std::env::temp_dir().join(format!("forge-menu-screen-{name}-{id}"));
    let _ = fs::remove_dir_all(&to);
    fs::create_dir_all(to.join("menus")).unwrap();
    fs::create_dir_all(to.join("art")).unwrap();
    fs::write(to.join(PATH), text).unwrap();
    fs::write(to.join("art/broken one.png"), b"no picture").unwrap();
    Folder(to.canonicalize().unwrap())
}

type Screen = Harness<MenuScreen>;

fn open_in(folder: &Folder, size: [f32; 2]) -> Screen {
    let screen = MenuScreen::open(&folder.0, PATH).unwrap();
    let pictures = ["art/broken one.png".to_owned()];
    let mut h = Harness::new(size, screen, move |ui, screen| {
        let fonts = &[];
        let pictures = &pictures;
        let words = None;
        screen.show(
            ui,
            Available {
                pictures,
                fonts,
                words,
            },
            None,
        );
    });
    h.settle();
    h
}

fn open(folder: &Folder) -> Screen {
    open_in(folder, [1600.0, 1700.0])
}

fn part<'a>(h: &'a Screen, name: &str) -> &'a PartDef {
    fn go<'a>(part: &'a PartDef, name: &str) -> Option<&'a PartDef> {
        if part.name == name {
            return Some(part);
        }
        part.children.iter().find_map(|child| go(child, name))
    }
    go(&h.state.screen().root, name).unwrap_or_else(|| panic!("no {name}"))
}

fn number(h: &Screen, name: &str, value: &str) -> f32 {
    match part(h, name).values.get(value) {
        Some(Value::Number(v)) => *v,
        other => panic!("{name} has {value} {other:?}"),
    }
}

/// A place in a part on the picture. The middle is `[0.5, 0.5]`.
fn spot(h: &Screen, name: &str, [x, y]: [f32; 2]) -> Pos2 {
    let seen = h.state.trial().place(part(h, name).id).unwrap();
    let [left, top, width, height] = seen.rect;
    let [x, y] = seen.place.at([left + width * x, top + height * y]);
    h.find(Role::Canvas, "Screen").rect.min + vec2(x, y)
}

fn middle(h: &Screen, name: &str) -> Pos2 {
    spot(h, name, [0.5, 0.5])
}

/// Units of the screen as points of the panel.
fn units(h: &Screen, x: f32, y: f32) -> Vec2 {
    vec2(x, y) * h.state.trial().scale()
}

fn names(part: &PartDef) -> Vec<&str> {
    part.children.iter().map(|child| &*child.name).collect()
}

fn choose(h: &mut Screen, name: &str) {
    let id = part(h, name).id;
    h.state.choose(Chosen::Parts(vec![id]));
    h.settle();
}

fn fill(h: &mut Screen, role: Role, name: &str, value: &str) {
    let at = h.find(role, name).rect.center();
    h.double_click_at(at);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text(value);
    h.key(Key::Enter);
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() <= 3.0
}

#[test]
fn everything_shows_and_has_a_name() {
    for (at, (name, text)) in READY_MADE.iter().enumerate() {
        let folder = folder(&format!("names-{at}"), text);
        let mut h = open(&folder);
        assert!(h.state.trial().problem.is_none(), "{name}");
        let mut ids = Vec::new();
        h.state.screen().root.walk(&mut |_, part| ids.push(part.id));
        for id in ids {
            assert!(h.state.trial().place(id).is_some(), "{name}: {id}");
            h.state.choose(Chosen::Parts(vec![id]));
            h.settle();
            let unnamed = h.unnamed_controls();
            assert!(unnamed.is_empty(), "{name}: {unnamed:?}");
        }
        let looks: Vec<String> = h.state.screen().looks.keys().cloned().collect();
        for look in looks {
            h.state.choose(Chosen::Look(look));
            h.settle();
            assert!(h.unnamed_controls().is_empty(), "{name}");
        }
        assert!(!h.state.is_dirty(), "{name}: looking changes nothing");
    }
}

#[test]
fn a_click_chooses_and_a_drag_moves() {
    let folder = folder("move", START);
    let mut h = open(&folder);
    let title = part(&h, "title").id;
    let at = middle(&h, "title");
    h.click_at(at);
    assert_eq!(*h.state.chosen(), Chosen::Parts(vec![title]));

    // Ctrl keeps it from jumping to edges.
    let by = units(&h, 150.0, 90.0);
    h.hold(Modifiers::CTRL);
    h.drag(at, at + by);
    h.hold(Modifiers::NONE);
    let place = [number(&h, "title", "left"), number(&h, "title", "top")];
    assert!(near(place[0], 250.0) && near(place[1], 190.0), "{place:?}");
    assert_eq!(h.state.undo_label(), Some("Move"));

    // What holds on to the right and the bottom goes on doing that.
    let at = middle(&h, "badge");
    let by = units(&h, -200.0, -150.0);
    h.hold(Modifiers::CTRL);
    h.drag(at, at + by);
    h.hold(Modifiers::NONE);
    let place = [number(&h, "badge", "right"), number(&h, "badge", "bottom")];
    assert!(near(place[0], 300.0) && near(place[1], 250.0), "{place:?}");
    assert!(!part(&h, "badge").values.contains_key("left"));

    // Each drag is one step.
    h.state.command("undo");
    h.state.command("undo");
    h.settle();
    assert!(!h.state.is_dirty());
    assert_eq!(number(&h, "title", "left"), 100.0);
}

#[test]
fn a_moved_part_jumps_to_the_middle_and_escape_takes_it_back() {
    let folder = folder("snap", START);
    let mut h = open(&folder);
    let at = middle(&h, "title");
    // The middle of the display is at 960; this is four units beside it.
    let to = at + units(&h, 960.0 - 300.0 - 4.0, 40.0);
    h.drag(at, to);
    assert_eq!(number(&h, "title", "left"), 760.0);
    let at = middle(&h, "title");
    h.drag_hold(at, at + units(&h, -300.0, 0.0));
    assert!(number(&h, "title", "left") < 600.0);
    h.key(Key::Escape);
    h.release();
    h.settle();
    assert_eq!(number(&h, "title", "left"), 760.0);
}

#[test]
fn handles_change_the_size() {
    let folder = folder("size", START);
    let mut h = open(&folder);
    choose(&mut h, "title");
    let corner = spot(&h, "title", [1.0, 1.0]);
    let by = units(&h, 100.0, 60.0);
    h.drag(corner, corner + by);
    let size = [number(&h, "title", "width"), number(&h, "title", "height")];
    assert!(near(size[0], 500.0) && near(size[1], 160.0), "{size:?}");
    assert_eq!(number(&h, "title", "left"), 100.0);

    // The other side stays where it is.
    let side = spot(&h, "title", [0.0, 0.5]);
    let by = units(&h, 60.0, 0.0);
    h.drag(side, side + by);
    let place = [number(&h, "title", "left"), number(&h, "title", "width")];
    assert!(near(place[0], 160.0) && near(place[1], 440.0), "{place:?}");

    // On the right it is the distance from there.
    choose(&mut h, "badge");
    let side = spot(&h, "badge", [1.0, 0.5]);
    h.drag(side, side - units(&h, 50.0, 0.0));
    let place = [number(&h, "badge", "right"), number(&h, "badge", "width")];
    assert!(near(place[0], 150.0) && near(place[1], 150.0), "{place:?}");
}

#[test]
fn parts_of_a_column_change_places() {
    let folder = folder("order", START);
    let mut h = open(&folder);
    assert_eq!(names(part(&h, "list")), ["first", "second", "third"]);
    let from = spot(&h, "first", [0.1, 0.5]);
    choose(&mut h, "first");
    h.drag(from, spot(&h, "third", [0.5, 0.95]));
    assert_eq!(names(part(&h, "list")), ["second", "third", "first"]);
    // Out of the column and into the stack around it.
    let from = middle(&h, "third");
    h.drag(from, spot(&h, "title", [0.5, 3.0]));
    assert_eq!(names(part(&h, "list")), ["second", "first"]);
    assert!(names(&h.state.screen().root).contains(&"third"));
}

#[test]
fn texts_are_written_where_they_are() {
    let folder = folder("write", START);
    let mut h = open(&folder);
    let at = middle(&h, "title");
    h.double_click_at(at);
    // All of it is selected, so typing replaces it.
    h.type_text("The Old Bridge");
    h.key(Key::Enter);
    assert_eq!(part(&h, "title").text[0].text, "The Old Bridge");
    // Letters that are commands elsewhere were only letters.
    assert!(!h.state.trial().playing);
    assert_eq!(h.state.undo_label(), Some("Text"));
}

#[test]
fn keys_move_copy_and_delete() {
    let folder = folder("keys", START);
    let mut h = open(&folder);
    h.click_at(middle(&h, "title"));
    h.key(Key::ArrowRight);
    h.key_with(Modifiers::SHIFT, Key::ArrowDown);
    assert_eq!(number(&h, "title", "left"), 101.0);
    assert_eq!(number(&h, "title", "top"), 110.0);
    let all = h.state.screen().root.children.len();
    h.key_with(Modifiers::CTRL, Key::D);
    assert_eq!(h.state.screen().root.children.len(), all + 1);
    let ctrl_shift = Modifiers::CTRL | Modifiers::SHIFT;
    h.key_with(ctrl_shift, Key::C);
    h.key_with(ctrl_shift, Key::V);
    assert_eq!(h.state.screen().root.children.len(), all + 2);
    h.key(Key::Delete);
    assert_eq!(h.state.screen().root.children.len(), all + 1);
    // The word on the button, then the button, then the list.
    let at = middle(&h, "first");
    h.click_at(at);
    h.key(Key::U);
    assert_eq!(*h.state.chosen(), Chosen::Parts(vec![part(&h, "first").id]));
    h.key(Key::U);
    assert_eq!(*h.state.chosen(), Chosen::Parts(vec![part(&h, "list").id]));
}

#[test]
fn several_parts_are_put_together() {
    let folder = folder("wrap", START);
    let mut h = open(&folder);
    let ids = vec![part(&h, "first").id, part(&h, "second").id];
    h.click_at(middle(&h, "title"));
    h.state.choose(Chosen::Parts(ids));
    h.key_with(Modifiers::CTRL, Key::R);
    let list = part(&h, "list");
    assert_eq!(list.children.len(), 2);
    assert_eq!(names(&list.children[0]), ["first", "second"]);
}

#[test]
fn looks_are_shared_and_states_change_them() {
    let folder = folder("looks", START);
    let mut h = open(&folder);
    let width = |h: &Screen, name: &str| {
        let seen = h.state.trial().place(part(h, name).id).unwrap();
        (seen.rect[2] / h.state.trial().scale()).round()
    };
    assert_eq!(width(&h, "first"), 300.0);
    h.click(Role::Button, "Look choice");
    assert_eq!(*h.state.chosen(), Chosen::Look("choice".to_owned()));
    fill(&mut h, Role::SpinButton, "Width", "420");
    h.settle();
    assert_eq!(width(&h, "first"), 420.0);
    assert_eq!(width(&h, "second"), 420.0);

    // Only this part, and only while the mouse is over it.
    choose(&mut h, "first");
    h.click(Role::Button, "Hover");
    fill(&mut h, Role::SpinButton, "Width", "500");
    h.settle();
    let hover = &part(&h, "first").states["hover"];
    assert_eq!(hover["width"], Value::Number(500.0));
    assert_eq!(width(&h, "first"), 500.0, "the chosen state shows");
    h.click(Role::Button, "Usual");
    h.settle();
    assert_eq!(width(&h, "first"), 420.0);

    // Its own things become a look that others can have.
    h.click(Role::Button, "Make a Look of This");
    let screen = h.state.screen();
    assert_eq!(screen.looks.len(), 2);
    let look = &part(&h, "first").look;
    assert_ne!(look, "choice");
    assert!(part(&h, "first").states.is_empty());
    assert_eq!(
        screen.looks[look].states["hover"]["width"],
        Value::Number(500.0)
    );
    assert_eq!(screen.looks[look].values["width"], Value::Number(420.0));
}

#[test]
fn parts_and_ready_made_screens_are_added() {
    let folder = folder("add", START);
    let mut h = open(&folder);
    choose(&mut h, "list");
    h.click(Role::Button, "Add Part");
    h.click(Role::Button, "Slider");
    let list = part(&h, "list");
    assert_eq!(list.children.len(), 4);
    assert_eq!(*h.state.chosen(), Chosen::Parts(vec![list.children[3].id]));
    h.state.choose(Chosen::Screen);
    h.click(Role::Button, "Add Part");
    h.click(Role::Button, "Pause Menu");
    h.settle();
    let screen = h.state.screen();
    let pause = ScreenDef::ready_made("Pause Menu").unwrap();
    // Another look has that name already.
    assert_eq!(screen.looks["choice"].values["width"], Value::Number(300.0));
    assert_eq!(screen.looks.len(), 1 + pause.looks.len());
    assert_ne!(part(&h, "resume").look, "choice");
    assert!(h.state.trial().place(part(&h, "resume").id).is_some());
}

#[test]
fn a_trial_goes_as_in_a_game() {
    let folder = folder("trial", START);
    let mut h = open(&folder);
    h.click(Role::Button, "Try It");
    assert!(h.state.trial().playing);
    h.click_at(middle(&h, "first"));
    h.settle();
    assert_eq!(h.state.trial().heard, ["first: pressed"]);
    h.click_at(middle(&h, "third"));
    h.settle();
    assert_eq!(h.state.trial().heard, ["first: pressed", "third: on"]);
    // Letters are not commands now, and nothing was changed.
    h.click(Role::Button, "Stop");
    assert!(!h.state.trial().playing);
    assert!(!h.state.is_dirty());
}

#[test]
fn it_is_saved_and_read_again() {
    let folder = folder("save", START);
    let mut h = open(&folder);
    choose(&mut h, "title");
    fill(&mut h, Role::TextInput, "Name", "headline");
    assert!(h.state.is_dirty());
    h.state.command("undo");
    h.settle();
    assert!(!h.state.is_dirty());
    h.state.command("redo");
    h.state.save().unwrap();
    assert!(!h.state.is_dirty());
    let text = fs::read_to_string(folder.0.join(PATH)).unwrap();
    assert!(text.contains("headline"));
    let mut wanted = h.state.screen().clone();
    wanted.root.walk_mut(&mut |part| part.id = 0);
    assert_eq!(ScreenDef::from_json(&text).unwrap(), wanted);
    let error = menu_screen::create(&folder.0, PATH).unwrap_err();
    assert!(error.contains("already there"), "{error}");
}

#[test]
fn a_picture_that_cannot_be_read_is_named() {
    let folder = folder("broken", START);
    let mut h = open(&folder);
    choose(&mut h, "badge");
    h.click(Role::ComboBox, "Picture");
    h.click(Role::ListBoxOption, "broken one.png");
    let until = Instant::now() + Duration::from_secs(10);
    while h.state.trial().problem.is_none() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
        h.frame();
    }
    let problem = h.state.trial().problem.clone().unwrap();
    assert!(problem.contains("art/broken one.png"), "{problem}");
    let picture = part(&h, "badge").values["picture"].clone();
    assert_eq!(picture, Value::from("../art/broken%20one.png"));
}

/// The picture stays usable in the little room beside a level.
#[test]
fn little_room_is_enough() {
    let folder = folder("narrow", START);
    let mut h = open_in(&folder, [800.0, 760.0]);
    let canvas = h.find(Role::Canvas, "Screen").rect;
    assert!(
        canvas.width() > 480.0 && canvas.right() <= 800.0,
        "{canvas}"
    );
    h.click_at(middle(&h, "title"));
    assert_eq!(*h.state.chosen(), Chosen::Parts(vec![part(&h, "title").id]));
    assert!(h.try_find(Role::TextInput, "Name").is_some());
    assert!(canvas.contains(pos2(700.0, 400.0)));
}

/// The same start screen with the texts of a game in two languages.
fn open_with_words(folder: &Folder) -> Screen {
    let mut english = Table::new(Language::new("en").unwrap());
    english.source = true;
    english.set("title", "Harbour", None).unwrap();
    english
        .set("coins", "{n, plural, one {# coin} other {# coins}}", None)
        .unwrap();
    let mut arabic = Table::new(Language::new("ar").unwrap());
    arabic.set("title", "الميناء", Some("Harbour")).unwrap();
    let book = Arc::new(Book::new([english, arabic]).unwrap());
    let screen = MenuScreen::open(&folder.0, PATH).unwrap();
    let mut h = Harness::new([1600.0, 1700.0], screen, move |ui, screen| {
        let available = Available {
            words: Some(&book),
            ..Available::default()
        };
        screen.show(ui, available, None);
    });
    h.settle();
    h
}

#[test]
fn words_can_come_from_the_languages_of_the_game() {
    let folder = folder("languages", START);
    let mut h = open_with_words(&folder);
    choose(&mut h, "title");
    h.click(Role::ComboBox, "Words key");
    h.frame();
    h.type_text("coin");
    h.key(Key::Enter);
    h.settle();
    let words = |h: &Screen| part(h, "title").text[0].text.clone();
    assert_eq!(words(&h), words::live("coins", &Default::default()));
    // Its values are for trying it, and for a text that never changes.
    fill(&mut h, Role::TextInput, "Words {n}", "3");
    let three = [("n".to_owned(), words::Value::Number(3.0))].into();
    assert_eq!(words(&h), words::live("coins", &three));
    h.state.save().unwrap();
    let file = fs::read_to_string(folder.0.join(PATH)).unwrap();
    assert!(file.contains(r#""key": "coins""#), "{file}");
    // Without the key, the words stay.
    h.click(Role::Button, "Clear Words key");
    h.frame();
    assert_eq!(words(&h), "3 coins");
    h.state.command("undo");
    assert_eq!(words(&h), words::live("coins", &three));
}

#[test]
fn a_screen_shows_in_the_language_of_a_player() {
    let folder = folder("player", START);
    let mut h = open_with_words(&folder);
    let list = |h: &Screen| h.state.trial().place(part(h, "list").id).unwrap().rect;
    let frame = h.state.trial().frame();
    let before = list(&h);
    h.click(Role::ComboBox, "Language");
    h.click(Role::ListBoxOption, "العربية (ar)");
    h.settle();
    assert_eq!(h.state.trial().language, Some(Language::new("ar").unwrap()));
    // What was so far from the left is so far from the right now.
    let after = list(&h);
    let right = |rect: [f32; 4]| frame[2] - (rect[0] + rect[2]);
    assert!(
        (right(after) - before[0]).abs() < 2.0,
        "{before:?} {after:?} {frame:?}"
    );

    // Longer words show which ones are cut off.
    h.click(Role::ComboBox, "Language");
    h.click(Role::ListBoxOption, "[Ļöñğ ~~~] (en-XA)");
    h.settle();
    assert!((list(&h)[0] - before[0]).abs() < 2.0);
    assert!(!h.state.is_dirty(), "none of it is in the file");
}
