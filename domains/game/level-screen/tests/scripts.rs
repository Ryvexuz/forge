//! Scripts in the level editor: what is wrong with them shows before anybody plays, and they are
//! written beside the level.

use std::fs;
use std::time::{Duration, Instant};

use game_editor::session::Session;
use level_screen::{Editor, LevelScreen};
use studio_ui::accesskit::Role;
use studio_ui::egui::Event;
use studio_ui::harness::Harness;
use studio_ui::{Key, Modifiers, vec2};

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

const RIGHT: &str = "
function fixed_update(dt)
    if world.time() > 0.2 then
        world.broadcast(\"late\", {})
    end
end
";

#[test]
fn a_new_script_for_an_object_and_its_way_into_the_game() {
    let folder = Folder::new("new-script");
    let mut h = open(&folder);
    let bare = {
        let editor = &h.state.session().editor;
        let mut all = editor.objects();
        let bare = |id: &u64| {
            editor
                .components(*id)
                .is_some_and(|parts| parts.script.is_none())
        };
        all.find(bare).unwrap()
    };
    h.state.session_mut().editor.select([bare]);
    h.settle();
    h.click(Role::MenuItem, "Create");
    h.click(Role::MenuItem, "Script…");
    h.click(Role::TextInput, "File in the project");
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("scripts/bell");
    h.click(Role::Button, "Make Script");
    let path = "scripts/bell.luau";
    until(&mut h, "the script", |h| {
        h.try_find(Role::MultilineTextInput, path).is_some()
    });
    let given = |h: &Screen| {
        let editor = &h.state.session().editor;
        editor
            .components(bare)
            .unwrap()
            .script
            .as_ref()
            .map(|script| editor.level().assets[&script.asset].path.clone())
    };
    assert_eq!(given(&h).as_deref(), Some(path));
    // The step is one of the level, and typing is one of the script.
    h.key_with(Modifiers::CTRL, Key::A);
    h.event(Event::Paste("print('one')\n".to_owned()));
    h.settle();
    assert!(shows(&h, "print('one')"));
    h.key_with(Modifiers::CTRL, Key::S);
    let file = folder.0.join(path);
    assert_eq!(fs::read_to_string(&file).unwrap(), "print('one')\n");

    h.key(Key::F5);
    until(&mut h, "the game", |h| h.state.game().is_some());
    h.state.open_file(path);
    h.settle();
    h.key_with(Modifiers::CTRL, Key::End);
    h.event(Event::Paste(RIGHT.to_owned()));
    h.settle();
    h.key_with(Modifiers::CTRL, Key::S);
    messages(&mut h);
    until(&mut h, "the new version", |h| {
        shows(h, "1 object runs the new version")
    });
    assert!(h.state.game().is_some());
}

#[test]
fn a_click_on_a_mistake_goes_there() {
    let folder = Folder::new("click");
    let text = fs::read_to_string(folder.0.join(DOOR)).unwrap();
    let line = text.lines().count() + 1;
    fs::write(folder.0.join(DOOR), format!("{text}print(wrold.time)\n")).unwrap();
    let mut h = open(&folder);
    messages(&mut h);
    until(&mut h, "the mistake", |h| shows(h, "wrold"));
    let row =
        (h.nodes().iter()).find(|node| node.name.contains("`wrold`") && node.role != Role::Label);
    let at = row.expect("a row").rect.left_center() + vec2(40.0, 0.0);
    h.click_at(at);
    until(&mut h, "the script", |h| {
        shows(h, &format!("Line {line}, column 7"))
    });
    // What is written counts at once, and no longer once the panel is closed without saving.
    h.key_with(Modifiers::CTRL, Key::A);
    h.key(Key::Delete);
    until(&mut h, "the empty script", |h| !shows(h, "Messages (1)"));
    let tab = h.find(Role::Tab, "door.luau").rect;
    h.click_at(tab.right_center() - vec2(12.0, 0.0));
    h.click(Role::Button, "Don't Save");
    until(&mut h, "the file as it is", |h| shows(h, "Messages (1)"));
}

#[test]
fn undo_and_the_other_keys_belong_to_the_script() {
    let folder = Folder::new("keys");
    let mut h = open(&folder);
    let before = h.state.session().editor.revision();
    let all: Vec<u64> = h.state.session().editor.objects().take(1).collect();
    h.state.session_mut().editor.select(all);
    h.state.open_file(DOOR);
    h.settle();
    let text = |h: &mut Screen| match h.state.editor_of(DOOR) {
        Some(Editor::Script(script)) => script.text().to_owned(),
        _ => panic!("no script"),
    };
    let start = text(&mut h);
    h.type_text("wer");
    h.key(Key::Escape);
    assert!(text(&mut h).starts_with("wer"));
    h.key_with(Modifiers::CTRL, Key::G);
    h.key(Key::Escape);
    h.key_with(Modifiers::CTRL, Key::D);
    h.key(Key::Delete);
    assert_eq!(text(&mut h), start, "the word is gone, and no object");
    assert_eq!(h.state.session().editor.revision(), before);
    while h.state.editor_of(DOOR).unwrap().is_dirty() {
        h.key_with(Modifiers::CTRL, Key::Z);
    }
    assert_eq!(text(&mut h), start);
    assert_eq!(
        h.state.session().editor.revision(),
        before,
        "the level is as it was"
    );
}

#[test]
fn all_scripts_are_searched_and_changed_at_once() {
    let folder = Folder::new("search");
    let read = |path: &str| fs::read_to_string(folder.0.join(path)).unwrap();
    let (player, door) = ("scripts/player.luau", read(DOOR));
    let before = read(player);
    let mut h = open(&folder);
    // One script is open, and has a change that is not saved.
    h.state.open_file(DOOR);
    h.settle();
    h.type_text("-- settings here");
    h.key(Key::Enter);
    h.key_with(
        Modifiers {
            shift: true,
            ..Modifiers::CTRL
        },
        Key::F,
    );
    h.type_text("settings");
    h.settle();
    let count = |text: &str| text.matches("settings").count();
    let all = |h: &Screen| {
        let rows = h.nodes().iter().filter(|node| node.role == Role::Button);
        rows.filter(|node| node.name.starts_with("Place ")).count()
    };
    // The list shows the first of them, and says how many there are.
    assert!(shows(&h, "Script scripts/camera.luau"));
    assert!(shows(&h, " places in 6 scripts"), "{}", h.tree_text());
    assert!(shows(&h, "-- settings here"), "what is not saved counts");
    assert!(all(&h) > 0);
    assert!(h.unnamed_controls().is_empty());

    h.click(Role::TextInput, "Replace in scripts with");
    h.type_text("options");
    h.click(Role::Button, "Replace in All Scripts");
    h.settle();
    assert!(shows(&h, "1 script had other changes"), "{}", h.tree_text());
    assert_eq!(count(&read(player)), 0);
    assert_eq!(read(player), before.replace("settings", "options"));
    assert_eq!(read(DOOR), door, "it is not saved");
    let text = |h: &mut Screen| match h.state.editor_of(DOOR) {
        Some(Editor::Script(script)) => script.text().to_owned(),
        _ => panic!("no script"),
    };
    assert!(text(&mut h).starts_with("-- options here"));
    assert_eq!(count(&text(&mut h)), 0);
    assert!(!h.state.session().editor.is_dirty());
    // The level knows what is in the files now, so it can be played.
    h.key(Key::F5);
    until(&mut h, "the game", |h| h.state.game().is_some());
    h.key(Key::F5);

    h.click(Role::Button, "Undo Replacing");
    h.settle();
    assert_eq!(read(player), before);
    assert!(text(&mut h).starts_with("-- settings here"));
    assert!(shows(&h, "The scripts are as they were"));

    // By a pattern, without the one place that is left out.
    h.key_with(
        Modifiers {
            shift: true,
            ..Modifiers::CTRL
        },
        Key::F,
    );
    h.type_text(r"local (settings) = (\w+)");
    h.click(Role::CheckBox, "Pattern");
    h.settle();
    assert!(shows(&h, "6 places in 6 scripts"), "{}", h.tree_text());
    h.click(Role::TextInput, "Replace in scripts with");
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("local $1 = own.$2");
    h.settle();
    // What comes of it shows below each place that is ticked.
    let after = "becomes  local settings = own.parameters({ offset";
    assert!(shows(&h, after), "{}", h.tree_text());
    h.click(Role::CheckBox, "Replace in line 3 of scripts/camera.luau");
    h.settle();
    assert!(!shows(&h, after), "{}", h.tree_text());
    assert!(shows(&h, "5 of 6 places in 6 scripts"), "{}", h.tree_text());
    assert!(h.unnamed_controls().is_empty());
    let camera = read("scripts/camera.luau");
    h.click(Role::Button, "Replace in All Scripts");
    h.settle();
    assert_eq!(read("scripts/camera.luau"), camera);
    let new = read(player);
    assert!(
        new.contains("local settings = own.parameters({"),
        "{}",
        h.tree_text()
    );
}

const LAMPS: &str = "
for i = 1, tonumber(arguments[1]) or 2 do
    object.create({ name = 'Tool Lamp', at = { i, 2, 0 }, light = true })
end
view.show({ what = 'grid', on = false })
print(object.list({ name = 'Tool Lamp' }).count, 'lamps')
";

#[test]
fn a_tool_script_runs_from_the_menu_and_is_one_step() {
    let folder = Folder::new("run-tool");
    fs::create_dir_all(folder.0.join("tools")).unwrap();
    fs::write(folder.0.join("tools/lamps.luau"), LAMPS).unwrap();
    let mut h = open(&folder);
    let before = h.state.session().editor.level().clone();
    h.click(Role::MenuItem, "Tools");
    h.click(Role::MenuItem, "Run Tool Script…");
    assert!(shows(&h, "lamps.luau"), "{}", h.tree_text());
    h.click(Role::TextInput, "Words for it, with spaces between them");
    h.type_text("3");
    h.click(Role::Button, "Run");
    until(&mut h, "its words", |h| {
        shows(h, "tools/lamps.luau: 3 lamps")
    });
    let editor = &h.state.session().editor;
    assert_eq!(editor.undo_label(), Some("Run lamps"));
    assert_eq!(editor.level().entities.len(), before.entities.len() + 3);
    h.key_with(Modifiers::CTRL, Key::Z);
    assert_eq!(*h.state.session().editor.level(), before);

    // One that fails says where, and leaves the level alone.
    let wrong = "object.create({})\nobject.create({ colour = 1 })";
    fs::write(folder.0.join("tools/lamps.luau"), wrong).unwrap();
    h.key_with(Modifiers::CTRL | Modifiers::SHIFT, Key::R);
    h.click(Role::Button, "Run");
    until(&mut h, "what is wrong", |h| {
        shows(h, "tools/lamps.luau:2: object.create: there is no `colour`")
    });
    assert_eq!(*h.state.session().editor.level(), before);
}

#[test]
fn a_new_tool_script_is_checked_against_the_commands() {
    let folder = Folder::new("new-tool");
    // The example that new projects have is right as well.
    let camp = "../../../host/studio/templates/first_level/tools/camp.luau";
    let camp = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(camp);
    fs::create_dir_all(folder.0.join("tools")).unwrap();
    fs::copy(camp, folder.0.join("tools/camp.luau")).unwrap();
    let mut h = open(&folder);
    h.click(Role::MenuItem, "Tools");
    h.click(Role::MenuItem, "New Tool Script…");
    h.click(Role::Button, "Make Script");
    let path = "tools/tool.luau";
    until(&mut h, "the script", |h| {
        h.try_find(Role::MultilineTextInput, path).is_some()
    });
    messages(&mut h);
    let checked = |h: &Screen| {
        let all = h.state.scripts();
        !all.is_busy() && all.problems().contains_key(path)
    };
    until(&mut h, "the checker", checked);
    let problems = |h: &Screen| {
        let all = h.state.scripts().problems();
        let of = |path: &str| all.get(path).cloned().unwrap_or_else(|| panic!("{path}"));
        (of(path), of("tools/camp.luau"))
    };
    let (new, camp) = problems(&h);
    assert_eq!((new, camp), (Vec::new(), Vec::new()));

    change(
        &folder,
        "tools/camp.luau",
        "level.rename({ name",
        "level.rename({ nmae",
    );
    until(&mut h, "the mistake", |h| shows(h, "tools/camp.luau:"));
    // What it made can be run at once.
    h.key_with(Modifiers::CTRL | Modifiers::SHIFT, Key::R);
    h.click(Role::Button, "Run");
    until(&mut h, "the lamps", |h| shows(h, "10 lamps are there"));
}
