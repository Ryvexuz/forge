//! The files of a project, used through mouse and keyboard only.

use std::path::PathBuf;

use project_screen::{By, OpenFile, Pick};
use studio_ui::accesskit::{Action, ActionData, Role};
use studio_ui::{Key, Modifiers, Pos2, vec2};

mod common;

use common::*;

/// The middle of the picture, not the name below it.
fn picture(h: &Screen, name: &str) -> Pos2 {
    file(h, name).rect.center_top() + vec2(0.0, 30.0)
}

#[test]
fn folders_and_files_show_and_every_control_has_a_name() {
    let folder = Folder::game("names");
    let mut h = open(&folder);
    assert_eq!(
        files(&h),
        [
            "levels",
            "materials",
            "models",
            "rehearsals",
            "scripts",
            "sounds",
            "words",
            "make_models.py"
        ]
    );
    assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());

    h.double_click_at(picture(&h, "scripts"));
    ready(&mut h);
    assert_eq!(files(&h)[..3], ["lib", "camera.luau", "door.luau"]);
    assert_eq!(
        h.find(Role::TreeItem, "scripts").selected,
        Some(true),
        "the tree goes along"
    );
    go(&mut h, "models");
    assert_eq!(files(&h).len(), 7);

    // Back, forward and up, as in a browser.
    let alt = Modifiers::ALT;
    h.key_with(alt, Key::ArrowLeft);
    ready(&mut h);
    assert_eq!(files(&h)[0], "lib");
    h.key_with(alt, Key::ArrowRight);
    ready(&mut h);
    assert_eq!(files(&h)[0], "door.glb");
    h.click(Role::Button, "Folder Above");
    ready(&mut h);
    assert_eq!(selected(&h), ["models"], "where it came from is selected");
    h.click(Role::Button, "Back");
    ready(&mut h);
    let crumbs = h.find(Role::Button, "models");
    assert!(crumbs.rect.top() < file(&h, "door.glb").rect.top());

    h.click(Role::Button, "List");
    let tree = h.tree_text();
    assert!(
        tree.contains("Cell \"door.glb\"") || tree.contains("door.glb"),
        "{tree}"
    );
    assert_eq!(h.unnamed_controls().len(), 0, "{:?}", h.unnamed_controls());
}

#[test]
fn searching_filtering_and_sorting() {
    let folder = Folder::game("search");
    let mut h = open(&folder);
    search(&mut h, "door");
    let found = files(&h);
    assert_eq!(found.len(), 4, "{found:?}");
    assert!(found.contains(&"door_open.wav".to_owned()));
    choose(&mut h, "Kind of file", "Script");
    assert_eq!(files(&h), ["door.luau"]);
    search(&mut h, "");
    assert_eq!(files(&h).len(), 8, "all scripts, in all folders");
    choose(&mut h, "Sort by", "Size");
    let sizes: Vec<u64> = (files(&h).iter())
        .map(|name| {
            let name = match name.as_str() {
                "steer.luau" => "lib/steer.luau",
                name => name,
            };
            let path = folder.0.join("scripts").join(name);
            path.metadata().unwrap().len()
        })
        .collect();
    assert!(sizes.is_sorted(), "{sizes:?}");
    h.click(Role::Button, "Ascending");
    ready(&mut h);
    assert_eq!(files(&h).len(), 8);
    assert!(h.state.files.wanted().descending);
    choose(&mut h, "Kind of file", "Any kind");
    // Only the files that nothing needs.
    choose(&mut h, "Show", "Unused");
    assert!(
        !files(&h).contains(&"door.glb".to_owned()),
        "{:?}",
        files(&h)
    );

    // The language of the catalogue works, too, and mistakes are explained.
    choose(&mut h, "Show", "All files");
    search(&mut h, "kind:sound -alarm");
    assert_eq!(files(&h).len(), 8, "{:?}", files(&h));
    search(&mut h, "kind:nonsense");
    let field = h.find(Role::TextInput, "Find a file");
    let why = field.description.unwrap_or_default();
    assert!(why.contains("is not a kind"), "{why}");
}

#[test]
fn the_list_sorts_by_its_headers_and_keeps_the_selection() {
    let folder = Folder::game("list");
    let mut h = open(&folder);
    go(&mut h, "models");
    h.click(Role::ListBoxOption, "key.glb");
    h.click(Role::Button, "List");
    let row = |h: &Screen, name: &str| {
        let rows = h.nodes().iter().filter(|node| node.role == Role::Row);
        let row = rows.clone().find(|node| node.name.contains(name));
        row.unwrap_or_else(|| panic!("no row {name}\n{}", h.tree_text()))
            .clone()
    };
    assert_eq!(row(&h, "key.glb").selected, Some(true));
    h.click(Role::ColumnHeader, "Size");
    ready(&mut h);
    assert_eq!(h.state.files.wanted().order, By::Size);
    assert!(row(&h, "door.glb").rect.top() > row(&h, "floor.glb").rect.top());
    h.click(Role::ColumnHeader, "Size");
    ready(&mut h);
    assert!(row(&h, "door.glb").rect.top() < row(&h, "floor.glb").rect.top());
    assert_eq!(row(&h, "key.glb").selected, Some(true));
}

#[test]
fn labels_are_ticked_typed_and_searched() {
    let folder = Folder::game("labels");
    let mut h = open(&folder);
    go(&mut h, "models");
    h.click(Role::ListBoxOption, "door.glb");
    h.click(Role::TextInput, "New label");
    h.type_text("wood");
    h.key(Key::Enter);
    ready(&mut h);
    assert!(folder.text(".broadsword/labels.json").contains("wood"));
    // Several files, of which only one has the label.
    h.hold(Modifiers::CTRL);
    h.click(Role::ListBoxOption, "key.glb");
    h.hold(Modifiers::NONE);
    h.settle();
    let tick = h.find(Role::CheckBox, "wood");
    assert_eq!(tick.toggled, Some(studio_ui::accesskit::Toggled::Mixed));
    h.click(Role::CheckBox, "wood");
    ready(&mut h);
    choose(&mut h, "Label", "wood");
    assert_eq!(files(&h), ["door.glb", "key.glb"]);

    h.click(Role::ListBoxOption, "door.glb");
    h.key_with(Modifiers::CTRL, Key::Z);
    ready(&mut h);
    assert_eq!(files(&h), ["door.glb"], "{:?}", said(&h));
    h.key_with(Modifiers::CTRL | Modifiers::SHIFT, Key::Z);
    ready(&mut h);
    assert_eq!(files(&h), ["door.glb", "key.glb"]);
}

#[test]
fn what_uses_what_is_a_click_away() {
    let folder = Folder::game("uses");
    let mut h = open(&folder);
    go(&mut h, "scripts");
    h.click(Role::ListBoxOption, "guard.luau");
    h.settle();
    h.click(Role::Button, "scripts/lib/steer.luau");
    ready(&mut h);
    assert_eq!(selected(&h), ["steer.luau"]);
    assert_eq!(h.state.files.wanted().folder, "scripts/lib");
    // Both scripts that need it.
    assert!(h.try_find(Role::Button, "scripts/player.luau").is_some());
    h.click(Role::Button, "scripts/guard.luau");
    ready(&mut h);
    assert_eq!(selected(&h), ["guard.luau"]);
    // In a folder that shows already, too.
    h.state.files.reveal("scripts/key.luau");
    h.settle();
    assert_eq!(selected(&h), ["key.luau"]);
    h.click(Role::ListBoxOption, "guard.luau");
    assert!(h.try_find(Role::Button, "levels/gate.bslevel").is_some());
}

#[test]
fn missing_files_are_listed_and_replaced() {
    let folder = Folder::game("missing");
    // Someone moved it without the catalogue.
    let from = folder.0.join("scripts/lib/steer.luau");
    std::fs::create_dir_all(folder.0.join("shared")).unwrap();
    std::fs::rename(from, folder.0.join("shared/steer.luau")).unwrap();
    let mut h = open(&folder);
    assert!(
        h.tree_text().contains("Missing files (1)"),
        "{}",
        h.tree_text()
    );
    h.click(Role::Button, "Show files that need them");
    ready(&mut h);
    assert!(
        files(&h).contains(&"guard.luau".to_owned()),
        "{:?}",
        files(&h)
    );
    h.click(Role::Button, "Use shared/steer.luau");
    until(&mut h, "the question", |h| h.state.files.is_asking());
    let tree = h.tree_text();
    assert!(
        tree.contains("scripts/guard.luau") && tree.contains("levels/gate.bslevel"),
        "{tree}"
    );
    h.click(Role::Button, "Use It");
    ready(&mut h);
    assert!(
        folder
            .text("scripts/guard.luau")
            .contains("require(\"../shared/steer\")")
    );
    assert!(h.tree_text().contains("Missing files (0)"));
}

#[test]
fn a_new_name_reaches_everything_that_uses_the_file() {
    let folder = Folder::game("rename");
    let mut h = open(&folder);
    let before = folder.text("levels/gate.bslevel");
    go(&mut h, "scripts");
    h.double_click_at(picture(&h, "lib"));
    ready(&mut h);
    h.click(Role::ListBoxOption, "steer.luau");
    h.key(Key::F2);
    h.type_text("walk");
    h.key(Key::Enter);
    until(&mut h, "the question", |h| h.state.files.is_asking());
    let tree = h.tree_text();
    for name in [
        "Rename steer.luau to walk.luau?",
        "scripts/guard.luau",
        "scripts/player.luau",
    ] {
        assert!(tree.contains(name), "no {name}\n{tree}");
    }
    assert!(
        folder.has("scripts/lib/steer.luau"),
        "nothing happens before the answer"
    );
    h.click(Role::Button, "Rename");
    ready(&mut h);
    assert!(folder.has("scripts/lib/walk.luau") && !folder.has("scripts/lib/steer.luau"));
    assert!(
        folder
            .text("scripts/guard.luau")
            .contains("require(\"./lib/walk\")")
    );
    // The level holds the check sums of its scripts.
    assert_ne!(folder.text("levels/gate.bslevel"), before);
    assert_eq!(selected(&h), ["walk.luau"]);
    let moved = h.state.moved.last().unwrap();
    assert_eq!(
        moved.moved,
        [(
            "scripts/lib/steer.luau".into(),
            "scripts/lib/walk.luau".into()
        )]
    );
    assert!(moved.changed.contains(&"levels/gate.bslevel".to_owned()));

    h.key_with(Modifiers::CTRL, Key::Z);
    ready(&mut h);
    assert!(folder.has("scripts/lib/steer.luau") && !folder.has("scripts/lib/walk.luau"));
    assert_eq!(folder.text("levels/gate.bslevel"), before);

    // Names that cannot be are refused where they are typed.
    h.click(Role::ListBoxOption, "steer.luau");
    h.key(Key::F2);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("a/b");
    let field = h.find(Role::TextInput, "Name");
    assert!(field.description.unwrap_or_default().contains("slash"));
}

/// Names sounds in every way there is: from its folder, from the project and by the name that a
/// level has for one.
const BANK: &str = r#"{
  "format": "sound-bank",
  "events": { "ring": { "sound": "alarm.wav" }, "take": { "sound": "take_it" } },
  "music": {
    "segments": { "a": { "sound": "sounds/pickup.wav", "bpm": 120 } },
    "transitions": [{ "from": "a", "to": "a", "sync": "beat", "stinger": "door_open.wav" }]
  }
}"#;

#[test]
fn every_sound_of_a_bank_keeps_its_place_in_it() {
    let folder = Folder::game("bank");
    folder.write("sounds/main.bsbank", BANK);
    let mut h = open(&folder);
    for (old, new) in [
        ("alarm.wav", "bell.wav"),
        ("pickup.wav", "take.wav"),
        ("door_open.wav", "creak.wav"),
    ] {
        go(&mut h, "sounds");
        h.click(Role::ListBoxOption, old);
        h.key(Key::F2);
        h.key_with(Modifiers::CTRL, Key::A);
        h.type_text(new);
        h.key(Key::Enter);
        until(&mut h, "the question", |h| h.state.files.is_asking());
        assert!(h.tree_text().contains("sounds/main.bsbank"), "{old}");
        h.click(Role::Button, "Rename");
        until(&mut h, "the new name", |_| {
            folder.has(&format!("sounds/{new}"))
        });
        ready(&mut h);
    }
    let bank = folder.text("sounds/main.bsbank");
    for part in [
        r#""sound": "bell.wav""#,
        r#""sound": "take_it""#,
        r#""sound": "sounds/take.wav""#,
        r#""stinger": "creak.wav""#,
    ] {
        assert!(bank.contains(part), "no {part}\n{bank}");
    }
}

#[test]
fn files_are_dragged_into_folders() {
    let folder = Folder::game("drag");
    let mut h = open(&folder);
    // Nothing needs this one, so there is nothing to ask.
    h.drag(picture(&h, "make_models.py"), picture(&h, "models"));
    ready(&mut h);
    assert!(folder.has("models/make_models.py"), "{:?}", said(&h));
    assert!(!h.state.files.is_asking());
    assert_eq!(said(&h), ["Moved make_models.py to models"]);

    // Two at once, onto a folder in the tree.
    go(&mut h, "sounds");
    h.click(Role::ListBoxOption, "alarm.wav");
    h.hold(Modifiers::CTRL);
    h.click(Role::ListBoxOption, "pickup.wav");
    h.hold(Modifiers::NONE);
    let to = h.find(Role::TreeItem, "levels").rect.center();
    h.drag(picture(&h, "alarm.wav"), to);
    until(&mut h, "the question", |h| h.state.files.is_asking());
    assert!(
        h.tree_text().contains("Move 2 items to levels?"),
        "{}",
        h.tree_text()
    );
    h.key(Key::Escape);
    assert!(folder.has("sounds/alarm.wav"), "given up");
    h.drag(picture(&h, "alarm.wav"), to);
    until(&mut h, "the question", |h| h.state.files.is_asking());
    h.click(Role::Button, "Move");
    ready(&mut h);
    assert!(folder.has("levels/alarm.wav") && folder.has("levels/pickup.wav"));

    // A whole folder inside the tree, and never into itself.
    let from = h.find(Role::TreeItem, "sounds").rect.center();
    let to = h.find(Role::TreeItem, "models").rect.center();
    h.drag(from, to);
    until(&mut h, "the question", |h| h.state.files.is_asking());
    h.click(Role::Button, "Move");
    ready(&mut h);
    assert!(folder.has("models/sounds/door_open.wav") && !folder.has("sounds"));
    h.state.files.undo();
    ready(&mut h);
    assert!(folder.has("sounds/door_open.wav") && !folder.has("models/sounds"));
}

#[test]
fn files_are_dragged_into_folders_in_the_list_too() {
    let folder = Folder::game("drag-list");
    let mut h = open(&folder);
    h.click(Role::Button, "List");
    let row = |h: &Screen, name: &str| {
        let cell = h.find(Role::GridCell, name).rect;
        cell.left_center() + vec2(40.0, 0.0)
    };
    h.drag(row(&h, "make_models.py"), row(&h, "sounds"));
    ready(&mut h);
    assert!(folder.has("sounds/make_models.py"), "{:?}", said(&h));
    // A file takes nothing.
    go(&mut h, "sounds");
    h.drag(row(&h, "alarm.wav"), row(&h, "pickup.wav"));
    ready(&mut h);
    assert!(folder.has("sounds/alarm.wav") && folder.has("sounds/pickup.wav"));
    assert_eq!(said(&h).len(), 1);
    // Names are changed in the list as well.
    let at = h.find(Role::GridCell, "pickup.wav");
    let text = ActionData::Value("ping.wav".into());
    h.accessibility_action(&at, Action::SetValue, Some(text));
    until(&mut h, "the plan", |h| !h.state.files.busy());
    if h.state.files.is_asking() {
        h.click(Role::Button, "Rename");
    }
    ready(&mut h);
    assert!(folder.has("sounds/ping.wav"), "{:?}", said(&h));
}

#[test]
fn files_are_moved_with_the_keyboard_alone() {
    let folder = Folder::game("keyboard");
    let mut h = open(&folder);
    while !h.focused().is_some_and(|node| node.name == "Project files") {
        h.key(Key::Tab);
    }
    h.key(Key::End);
    assert_eq!(selected(&h), ["make_models.py"]);
    h.key_with(Modifiers::CTRL, Key::X);
    h.key(Key::Home);
    h.key(Key::Enter);
    ready(&mut h);
    h.key_with(Modifiers::CTRL, Key::V);
    ready(&mut h);
    assert!(
        folder.has("levels/make_models.py"),
        "{:?}\n{}",
        said(&h),
        h.tree_text()
    );
    // Once is enough.
    h.key_with(Modifiers::CTRL, Key::V);
    ready(&mut h);
    assert_eq!(said(&h).len(), 1, "{:?}", said(&h));
}

#[test]
fn deleting_warns_and_can_be_taken_back() {
    let folder = Folder::game("delete");
    let mut h = open(&folder);
    go(&mut h, "models");
    h.click(Role::ListBoxOption, "door.glb");
    h.key(Key::Delete);
    until(&mut h, "the question", |h| h.state.files.is_asking());
    let tree = h.tree_text();
    assert!(
        tree.contains("Delete door.glb?") && tree.contains("needs door.glb"),
        "{tree}"
    );
    assert!(tree.contains("levels/gate.bslevel"), "{tree}");
    h.key(Key::Escape);
    ready(&mut h);
    assert!(folder.has("models/door.glb"));

    h.key(Key::Delete);
    until(&mut h, "the question", |h| h.state.files.is_asking());
    h.click(Role::Button, "Delete");
    ready(&mut h);
    assert!(!folder.has("models/door.glb") && !files(&h).contains(&"door.glb".to_owned()));
    h.state.files.undo();
    ready(&mut h);
    assert!(folder.has("models/door.glb"));
    assert_eq!(selected(&h), ["door.glb"]);

    // Also much later, from the list of what was deleted.
    h.click(Role::ListBoxOption, "door.glb");
    h.key(Key::Delete);
    until(&mut h, "the question", |h| h.state.files.is_asking());
    h.click(Role::Button, "Delete");
    ready(&mut h);
    let mut h = open(&folder);
    h.click(Role::Button, "More for files");
    h.click(Role::MenuItem, "Deleted Files…");
    h.click(Role::Button, "Restore door.glb");
    ready(&mut h);
    assert!(folder.has("models/door.glb"));
    h.click(Role::Button, "Close");

    // And for good, which asks once more.
    h.state.files.reveal("make_models.py");
    ready(&mut h);
    h.click(Role::ListBoxOption, "make_models.py");
    h.key(Key::Delete);
    until(&mut h, "the question", |h| h.state.files.is_asking());
    h.click(Role::Button, "Delete");
    ready(&mut h);
    h.click(Role::Button, "More for files");
    h.click(Role::MenuItem, "Deleted Files…");
    h.click(Role::Button, "Delete make_models.py forever");
    assert!(h.tree_text().contains("This cannot be undone"));
    h.click(Role::Button, "Delete Forever");
    ready(&mut h);
    assert!(
        h.tree_text().contains("Nothing is deleted"),
        "{}",
        h.tree_text()
    );
    assert!(!folder.has("make_models.py"));
}

#[test]
fn a_new_folder_is_named_right_away() {
    let folder = Folder::game("folder");
    let mut h = open(&folder);
    h.click(Role::ListBoxOption, "models");
    h.key_with(Modifiers::CTRL | Modifiers::SHIFT, Key::N);
    until(&mut h, "the name", |h| {
        h.try_find(Role::TextInput, "Name").is_some()
    });
    h.type_text("textures");
    h.key(Key::Enter);
    ready(&mut h);
    assert!(
        folder.has("textures") && !folder.has("New Folder"),
        "{:?}",
        said(&h)
    );
    assert!(h.try_find(Role::TreeItem, "textures").is_some());
    assert_eq!(selected(&h), ["textures"]);
    // An empty folder is deleted and comes back like anything else.
    h.key(Key::Delete);
    until(&mut h, "the question", |h| h.state.files.is_asking());
    h.click(Role::Button, "Delete");
    ready(&mut h);
    assert!(!folder.has("textures"));
    h.state.files.undo();
    ready(&mut h);
    assert!(folder.has("textures"));
}

#[test]
fn changes_from_outside_appear_by_themselves() {
    let folder = Folder::game("outside");
    let mut h = open(&folder);
    h.click(Role::ListBoxOption, "make_models.py");
    folder.write("a new file.txt", "new");
    // Without asking for it.
    until(&mut h, "the new file", |h| {
        files(h).contains(&"a new file.txt".to_owned())
    });
    assert_eq!(
        selected(&h),
        ["make_models.py"],
        "the same file stays selected"
    );
    std::fs::remove_file(folder.0.join("a new file.txt")).unwrap();
    until(&mut h, "it to go", |h| {
        !files(h).contains(&"a new file.txt".to_owned())
    });
}

#[test]
fn open_files_are_safe() {
    let folder = Folder::game("open");
    let mut h = open(&folder);
    h.state.files.open = vec![OpenFile {
        path: "levels/gate.bslevel".into(),
        unsaved: true,
        uses: vec!["models/key.glb".into()],
    }];
    go(&mut h, "models");
    h.click(Role::ListBoxOption, "key.glb");
    h.key(Key::F2);
    h.type_text("other");
    h.key(Key::Enter);
    until(&mut h, "the question", |h| h.state.files.is_asking());
    assert!(
        h.tree_text().contains("gate.bslevel has unsaved changes"),
        "{}",
        h.tree_text()
    );
    assert!(!h.find(Role::Button, "Rename").enabled);
    h.key(Key::Escape);

    go(&mut h, "levels");
    h.click(Role::ListBoxOption, "gate.bslevel");
    h.key(Key::Delete);
    until(&mut h, "the question", |h| h.state.files.is_asking());
    assert!(
        h.tree_text().contains("gate.bslevel is open"),
        "{}",
        h.tree_text()
    );
    assert!(!h.find(Role::Button, "Delete").enabled);
}

#[test]
fn undo_leaves_unsaved_files_alone() {
    let folder = Folder::game("undo-open");
    let mut h = open(&folder);
    go(&mut h, "models");
    h.click(Role::ListBoxOption, "key.glb");
    h.key(Key::F2);
    h.type_text("other");
    h.key(Key::Enter);
    until(&mut h, "the question", |h| h.state.files.is_asking());
    h.click(Role::Button, "Rename");
    ready(&mut h);
    let open = |path: &str, used: &str| OpenFile {
        path: path.into(),
        unsaved: true,
        uses: vec![used.into()],
    };
    h.state.files.open = vec![open("levels/gate.bslevel", "models/other.glb")];
    h.state.files.undo();
    ready(&mut h);
    assert!(folder.has("models/other.glb"));
    assert!(said(&h).last().unwrap().contains("unsaved changes"));
    // One that has nothing to do with it does not matter.
    h.state.files.open = vec![open("levels/new.bslevel", "models/door.glb")];
    h.state.files.undo();
    ready(&mut h);
    assert!(folder.has("models/key.glb"), "{:?}", said(&h));
}

#[test]
fn a_double_click_opens_what_can_be_opened() {
    let folder = Folder::game("activate");
    folder.write("models/walk.bsanim", r#"{"clips": []}"#);
    folder.write("sounds/main.bsbank", BANK);
    let mut h = open(&folder);
    go(&mut h, "levels");
    h.double_click_at(picture(&h, "vault.bslevel"));
    go(&mut h, "models");
    h.double_click_at(picture(&h, "key.glb"));
    h.double_click_at(picture(&h, "walk.bsanim"));
    go(&mut h, "sounds");
    h.double_click_at(picture(&h, "main.bsbank"));
    assert_eq!(
        h.state.picks,
        [
            Pick::Level("levels/vault.bslevel".into()),
            Pick::Place("models/key.glb".into()),
            Pick::Edit("models/walk.bsanim".into()),
            Pick::Edit("sounds/main.bsbank".into())
        ]
    );
}

#[test]
fn small_panels_keep_the_files() {
    let folder = Folder::game("small");
    for size in [[220.0, 300.0], [430.0, 220.0], [700.0, 240.0]] {
        let h = open_with(size, &folder);
        let first = file(&h, "levels");
        assert!(
            first.rect.right() <= size[0] && first.rect.bottom() <= size[1],
            "{size:?}"
        );
        let field = h.find(Role::TextInput, "Find a file");
        assert!(
            field.rect.right() <= size[0] && field.rect.left() >= 0.0,
            "{size:?} {field:?}"
        );
    }
}

fn drop_files(h: &mut Screen, paths: &[PathBuf], at: Pos2) {
    h.drop_files(paths, at);
    ready(h);
}

#[test]
fn copies_are_made_with_the_keyboard_alone() {
    let folder = Folder::game("copies");
    let mut h = open(&folder);
    while !h.focused().is_some_and(|node| node.name == "Project files") {
        h.key(Key::Tab);
    }
    h.key(Key::End);
    h.key_with(Modifiers::CTRL, Key::D);
    ready(&mut h);
    assert!(folder.has("make_models 2.py"), "{:?}", said(&h));
    assert_eq!(
        selected(&h),
        ["make_models 2.py"],
        "ready for the next step"
    );
    assert!(!h.state.files.is_asking(), "nothing to say about it");
    // A whole folder, and what is in the copy belongs together.
    h.key(Key::Home);
    h.key_with(Modifiers::CTRL, Key::C);
    h.key(Key::Enter);
    ready(&mut h);
    for copies in ["levels/levels", "levels/levels 2"] {
        h.key_with(Modifiers::CTRL, Key::V);
        ready(&mut h);
        assert!(folder.has(&format!("{copies}/gate.bslevel")), "{copies}");
    }
    assert_eq!(
        folder.text("levels/gate.bslevel"),
        folder.text("levels/levels/gate.bslevel")
    );
    for _ in 0..3 {
        h.key_with(Modifiers::CTRL, Key::Z);
        ready(&mut h);
    }
    assert!(!folder.has("levels/levels") && !folder.has("levels/levels 2"));
    assert!(!folder.has("make_models 2.py"), "{:?}", said(&h));
    h.key_with(Modifiers::CTRL | Modifiers::SHIFT, Key::Z);
    ready(&mut h);
    assert!(folder.has("make_models 2.py"), "{:?}", said(&h));
}

#[test]
fn files_from_a_file_manager_arrive_with_what_they_need() {
    let folder = Folder::game("arrive");
    let other = Folder::empty("elsewhere");
    let model = r#"{ "asset": { "version": "2.0" }, "buffers": [{ "byteLength": 4, "uri": "lamp.bin" }],
        "images": [{ "uri": "../pictures/lost.png" }] }"#;
    other.write("models/lamp.gltf", model);
    other.write("models/lamp.bin", "1234");
    let sound = std::fs::read(folder.0.join("sounds/pickup.wav")).unwrap();
    other.write("sounds/ping.wav", sound);
    other.write("door.glb", "not a door");
    let mut h = open(&folder);
    go(&mut h, "models");
    let at = h.find(Role::ListBox, "Project files").rect.center();
    let paths = ["models/lamp.gltf", "door.glb", "sounds", "gone.txt"].map(|it| other.0.join(it));
    drop_files(&mut h, &paths, at);
    for path in [
        "models/lamp.gltf",
        "models/lamp.bin",
        "models/door 2.glb",
        "models/sounds/ping.wav",
    ] {
        assert!(folder.has(path), "{path}: {:?}", said(&h));
    }
    assert!(other.has("models/lamp.gltf"), "they stay where they were");
    // All that is special is said.
    assert!(h.state.files.is_asking());
    let tree = h.tree_text();
    for text in [
        "Brought in 4 files to models",
        "gone.txt",
        "models/door 2.glb",
        "lost.png",
        "models/lamp.bin",
        "Something is wrong with these:",
    ] {
        assert!(tree.contains(text), "no {text}\n{tree}");
    }
    assert!(h.unnamed_controls().is_empty());
    h.click(Role::Button, "Take It Back");
    ready(&mut h);
    assert!(!folder.has("models/lamp.gltf") && !folder.has("models/sounds"));
    assert!(folder.has("models/door.glb"));

    // Without anything special there is only a short note.
    drop_files(&mut h, &[other.0.join("sounds/ping.wav")], at);
    assert!(folder.has("models/ping.wav"));
    assert!(!h.state.files.is_asking(), "{}", h.tree_text());
    let last = said(&h).last().map(|text| (*text).to_owned());
    assert_eq!(last.as_deref(), Some("Brought in ping.wav to models"));
    assert_eq!(selected(&h), ["ping.wav"]);
    // The same file again is there already.
    drop_files(&mut h, &[other.0.join("sounds/ping.wav")], at);
    assert!(
        h.tree_text().contains("Brought in nothing"),
        "{}",
        h.tree_text()
    );
    assert!(h.try_find(Role::Button, "Take It Back").is_none());
    h.key(Key::Escape);
    ready(&mut h);
    assert!(!folder.has("models/ping 2.wav"));

    // Without a mouse.
    h.click(Role::Button, "More for files");
    h.click(Role::MenuItem, "Bring In Files…");
    assert!(h.state.picks.contains(&Pick::BringIn));
    h.state
        .files
        .bring_in(vec![other.0.join("models/lamp.bin")]);
    ready(&mut h);
    assert!(folder.has("models/lamp.bin"));
}

#[test]
fn models_of_other_programs_become_ones_for_levels() {
    let folder = Folder::game("foreign");
    let other = Folder::empty("downloads");
    let square = "mtllib sign.mtl\nv 0 0 0\nv 1 0 0\nv 1 1 0\nusemtl red\nf 1 2 3\n";
    other.write("sign.obj", square);
    other.write("sign.mtl", "newmtl red\nKd 1 0 0\nmap_Kd lost.png\n");
    other.write("pack/deep/post.OBJ", square);
    other.write("pack/read me.txt", "A sign and a post.");
    other.write("letter.fbx", "Dear all");
    let mut h = open(&folder);
    go(&mut h, "models");
    let at = h.find(Role::ListBox, "Project files").rect.center();
    let paths = ["sign.obj", "pack", "letter.fbx"].map(|it| other.0.join(it));
    drop_files(&mut h, &paths, at);
    for path in ["sign.glb", "pack/deep/post.glb", "pack/read me.txt"] {
        assert!(
            folder.has(&format!("models/{path}")),
            "{path}: {:?}",
            said(&h)
        );
    }
    assert!(!folder.has("models/sign.obj") && !folder.has("models/pack/deep/post.OBJ"));
    assert!(other.has("sign.obj") && other.has("pack/deep/post.OBJ"));
    let bytes = std::fs::read(folder.0.join("models/sign.glb")).unwrap();
    assert!(bytes.starts_with(b"glTF"));
    let tree = h.tree_text();
    let letter = other.0.join("letter.fbx").display().to_string();
    for text in ["lost.png", "These cannot be added:", letter.as_str()] {
        assert!(tree.contains(text), "no {text}\n{tree}");
    }
    h.click(Role::Button, "Take It Back");
    ready(&mut h);
    assert!(!folder.has("models/sign.glb") && !folder.has("models/pack"));

    // Without anything special there is only a short note, and the second time the same file.
    other.write("sign.mtl", "newmtl red\nKd 1 0 0\n");
    drop_files(&mut h, &paths[..1], at);
    assert!(!h.state.files.is_asking(), "{}", h.tree_text());
    drop_files(&mut h, &paths[..1], at);
    let same = other.0.join("sign.glb").display().to_string();
    let tree = h.tree_text();
    assert!(
        tree.contains("These were in the project already:"),
        "{tree}"
    );
    assert!(!tree.contains("broadsword-models"), "{same}: {tree}");
    assert!(!folder.has("models/sign 2.glb"));
}

/// Somebody whose left arm is at `x`, and the file with the corners.
fn somebody(x: f32) -> (String, Vec<u8>) {
    let mut bin: Vec<u8> = Vec::new();
    for v in [0.0, 0.0, 0.0, x, 1.0, 0.0, -x, 1.0, 0.2_f32] {
        bin.extend(v.to_le_bytes());
    }
    bin.extend([0; 12]);
    for v in [1.0, 0.0, 0.0, 0.0_f32].repeat(3) {
        bin.extend(v.to_le_bytes());
    }
    let text = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0,3]}}],
        "buffers":[{{"uri":"body.bin","byteLength":96}}],
        "bufferViews":[{{"buffer":0,"byteLength":36}},{{"buffer":0,"byteOffset":36,"byteLength":12}},
            {{"buffer":0,"byteOffset":48,"byteLength":48}}],
        "accessors":[{{"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[-1,0,0],"max":[1,1,1]}},
            {{"bufferView":1,"componentType":5121,"count":3,"type":"VEC4"}},
            {{"bufferView":2,"componentType":5126,"count":3,"type":"VEC4"}}],
        "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"JOINTS_0":1,"WEIGHTS_0":2}}}}]}}],
        "skins":[{{"joints":[0,1,2]}}],
        "nodes":[{{"name":"Hips","children":[1,2]}},{{"name":"LeftArm","translation":[{x:?},1,0]}},
            {{"name":"RightArm","translation":[{:?},1,0]}},{{"mesh":0,"skin":0}}]}}"#,
        -x
    );
    (text, bin)
}

#[test]
fn figures_that_look_the_other_way_are_turned() {
    let folder = Folder::game("turned");
    let other = Folder::empty("figures");
    let (theirs, bin) = somebody(0.5);
    let (ours, _) = somebody(-0.5);
    other.write("theirs.gltf", &theirs);
    other.write("body.bin", &bin);
    other.write("pack/more/theirs.gltf", &theirs);
    other.write("pack/more/ours.gltf", &ours);
    other.write("pack/more/body.bin", &bin);
    let mut h = open(&folder);
    go(&mut h, "models");
    let at = h.find(Role::ListBox, "Project files").rect.center();
    let paths = ["theirs.gltf", "pack"].map(|it| other.0.join(it));
    drop_files(&mut h, &paths, at);
    for path in ["theirs.glb", "pack/more/theirs.glb", "pack/more/ours.gltf"] {
        assert!(
            folder.has(&format!("models/{path}")),
            "{path}: {:?}",
            said(&h)
        );
    }
    assert!(!folder.has("models/theirs.gltf") && !folder.has("models/body.bin"));
    assert!(!folder.has("models/pack/more/theirs.gltf"));
    let tree = h.tree_text();
    assert!(tree.contains("turned to look towards -Z"), "{tree}");
    let now = || {
        let path = folder.0.join("models/theirs.glb");
        assert_eq!(
            model_import::turned(&path),
            Ok(None),
            "it looks the right way"
        );
        std::fs::read(path).unwrap()
    };
    let first = now();
    h.key(Key::Escape);
    ready(&mut h);

    // It changes there, and then it looks the right way already. It stays one file.
    for x in [0.75, -0.75] {
        other.write("theirs.gltf", somebody(x).0);
        h.click_at(picture(&h, "theirs.glb"));
        ready(&mut h);
        h.click(Role::Button, "Bring In Again");
        ready(&mut h);
        let new = now();
        assert!(new.starts_with(b"glTF") && new != first, "{:?}", said(&h));
        assert!(!folder.has("models/theirs.gltf"));
        let empty = h.find(Role::ListBox, "Project files").rect;
        h.click_at(empty.right_bottom() - vec2(20.0, 20.0));
        ready(&mut h);
        assert!(
            !h.tree_text().contains("Changed outside"),
            "{}",
            h.tree_text()
        );
    }
}

#[test]
fn collections_hold_files_from_everywhere() {
    let folder = Folder::game("collections");
    let mut h = open_with([1100.0, 760.0], &folder);
    go(&mut h, "models");
    h.click(Role::ListBoxOption, "door.glb");
    h.click(Role::Button, "New Collection from the Selected Files");
    until(&mut h, "the question", |h| h.state.files.is_asking());
    h.click(Role::TextInput, "Name");
    h.type_text("Entrance");
    h.click(Role::Button, "Collect");
    ready(&mut h);
    assert!(folder.text(".broadsword/labels.json").contains("Entrance"));

    // More of them by dropping, also whole folders.
    go(&mut h, "sounds");
    let row = h.find(Role::Button, "Collection Entrance").rect.center();
    h.drag(picture(&h, "door_open.wav"), row);
    ready(&mut h);
    h.click(Role::Button, "Collection Entrance");
    ready(&mut h);
    assert_eq!(files(&h), ["door.glb", "door_open.wav"], "{:?}", said(&h));
    let row = h.find(Role::Button, "Collection Entrance");
    assert_eq!(row.selected, Some(true));

    // They stay in it wherever they go.
    h.click(Role::ListBoxOption, "door.glb");
    h.key(Key::F2);
    h.type_text("gate");
    h.key(Key::Enter);
    until(&mut h, "the question", |h| h.state.files.is_asking());
    h.click(Role::Button, "Rename");
    ready(&mut h);
    assert_eq!(files(&h), ["door_open.wav", "gate.glb"], "{:?}", said(&h));

    // Without the collection the files are still there.
    let at = h.find(Role::Button, "Collection Entrance").rect.center();
    h.secondary_click_at(at);
    h.click(Role::MenuItem, "Delete");
    ready(&mut h);
    assert!(h.try_find(Role::Button, "Collection Entrance").is_none());
    assert!(folder.has("models/gate.glb") && folder.has("sounds/door_open.wav"));
    h.state.files.undo();
    ready(&mut h);
    assert!(h.try_find(Role::Button, "Collection Entrance").is_some());
    assert!(h.unnamed_controls().is_empty());
}

#[test]
fn searches_are_saved_and_found_at_the_next_start() {
    let folder = Folder::game("searches");
    let mut h = open_with([1100.0, 760.0], &folder);
    h.click(Role::Button, "Save This Search");
    ready(&mut h);
    assert!(
        said(&h)
            .last()
            .unwrap()
            .contains("Search for something first")
    );

    go(&mut h, "scripts");
    choose(&mut h, "Kind of file", "Script");
    choose(&mut h, "Sort by", "Size");
    search(&mut h, "door");
    assert_eq!(files(&h), ["door.luau"]);
    h.click(Role::Button, "Save This Search");
    until(&mut h, "the question", |h| h.state.files.is_asking());
    // The words of the search are the first idea.
    let field = h.find(Role::TextInput, "Name");
    assert_eq!(field.value.as_deref(), Some("door"));
    h.click(Role::Button, "Save");
    ready(&mut h);
    let written = folder.text(".broadsword/searches.json");
    assert!(
        written.contains("\"version\": 1") && written.contains("scripts"),
        "{written}"
    );

    // The next start knows it, and its folder has moved in the meantime.
    let mut h = open_with([1100.0, 760.0], &folder);
    let at = h.find(Role::TreeItem, "scripts").rect.center();
    h.click_at(at);
    h.key(Key::F2);
    h.type_text("code");
    h.key(Key::Enter);
    until(&mut h, "an answer", |h| {
        h.state.files.is_asking() || folder.has("code")
    });
    if h.state.files.is_asking() {
        h.click(Role::Button, "Rename");
    }
    ready(&mut h);
    assert!(folder.has("code/door.luau"), "{:?}", said(&h));
    h.click(Role::Button, "Search door");
    ready(&mut h);
    let wanted = h.state.files.wanted();
    assert_eq!(
        (wanted.folder.as_str(), wanted.text.as_str()),
        ("code", "door")
    );
    assert_eq!(files(&h), ["door.luau"]);
    assert_eq!(h.find(Role::Button, "Search door").selected, Some(true));

    // Another name, and only once.
    let menu = |h: &mut Screen, name: &str, item: &str| {
        let at = h.find(Role::Button, name).rect.center();
        h.secondary_click_at(at);
        h.click(Role::MenuItem, item);
    };
    menu(&mut h, "Search door", "Rename…");
    until(&mut h, "the question", |h| h.state.files.is_asking());
    let at = h.find(Role::TextInput, "Name").rect.center();
    h.slow_click_at(at);
    h.key_with(Modifiers::CTRL, Key::A);
    h.type_text("All about doors");
    h.click(Role::Button, "Rename");
    ready(&mut h);
    assert!(h.try_find(Role::Button, "Search All about doors").is_some());

    // One from a colleague, and then a file that is not right. That stays as it is.
    let theirs = folder
        .text(".broadsword/searches.json")
        .replace("All about", "Our");
    folder.write(".broadsword/searches.json", &theirs);
    ready(&mut h);
    until(&mut h, "the other name", |h| {
        h.try_find(Role::Button, "Search Our doors").is_some()
    });
    folder.write(".broadsword/searches.json", "{ half");
    ready(&mut h);
    until(&mut h, "the problem", |h| {
        h.tree_text().contains("The saved searches")
    });
    menu(&mut h, "Search Our doors", "Delete");
    ready(&mut h);
    assert_eq!(folder.text(".broadsword/searches.json"), "{ half");
    folder.write(".broadsword/searches.json", &theirs);
    ready(&mut h);
    until(&mut h, "the end of the problem", |h| {
        !h.tree_text().contains("The saved searches")
    });
    menu(&mut h, "Search Our doors", "Delete");
    ready(&mut h);
    assert!(h.try_find(Role::Button, "Search Our doors").is_none());
    h.state.files.undo();
    ready(&mut h);
    assert!(
        h.try_find(Role::Button, "Search Our doors").is_some(),
        "{:?}",
        said(&h)
    );
}

#[test]
fn a_model_that_changed_elsewhere_comes_in_again() {
    let folder = Folder::game("again");
    let other = Folder::empty("workshop");
    // The door is made elsewhere, and the level holds its hash.
    let door = std::fs::read(folder.0.join("models/door.glb")).unwrap();
    let key = std::fs::read(folder.0.join("models/key.glb")).unwrap();
    other.write("door.glb", &door);
    std::fs::remove_file(folder.0.join("models/door.glb")).unwrap();
    let square = "v 0 0 0\nv 1 0 0\nv 1 1 0\nf 1 2 3\n";
    other.write("sign.obj", square);
    let mut h = open(&folder);
    go(&mut h, "models");
    let at = h.find(Role::ListBox, "Project files").rect.center();
    let paths = ["door.glb", "sign.obj"].map(|it| other.0.join(it));
    drop_files(&mut h, &paths, at);
    assert!(folder.has("models/sign.glb"), "{}", h.tree_text());
    h.click_at(picture(&h, "door.glb"));
    ready(&mut h);
    let tree = h.tree_text();
    assert!(tree.contains("Came from:"), "{tree}");
    assert!(!tree.contains("Bring In Again"), "{tree}");
    let level = folder.0.join("levels/gate.bslevel");
    let stale = || game_runtime::world::refresh(&level, false).unwrap();
    assert!(stale().is_empty());
    let small = folder.0.join("models/sign.glb").metadata().unwrap().len();

    // Both change there.
    other.write("door.glb", &key);
    other.write("sign.obj", format!("{square}v 0 1 0\nf 1 3 4\n"));
    ready(&mut h);
    let before = folder.text("levels/gate.bslevel");
    h.click(Role::Button, "Bring In Again");
    until(&mut h, "a question", |h| h.state.files.is_asking());
    let tree = h.tree_text();
    let asks = "2 files refer to it and will be changed:";
    assert!(
        tree.contains(asks) && tree.contains("levels/gate.bslevel"),
        "{tree}"
    );
    // A level with changes that are not saved is not touched.
    let open_level = |unsaved| {
        vec![OpenFile {
            path: "levels/gate.bslevel".to_owned(),
            unsaved,
            uses: vec!["models/door.glb".to_owned()],
        }]
    };
    h.state.files.open = open_level(true);
    h.frame();
    assert!(!h.find(Role::Button, "Bring In").enabled);
    h.state.files.open = open_level(false);
    h.frame();
    h.click(Role::Button, "Bring In");
    ready(&mut h);
    let read = |path: &str| std::fs::read(folder.0.join(path)).unwrap();
    assert!(read("models/door.glb") == key, "{:?}", said(&h));
    assert!(stale().is_empty(), "the level knows the new door");
    assert_ne!(folder.text("levels/gate.bslevel"), before);
    let changed = h.state.moved.last().unwrap().changed.clone();
    assert!(
        changed.contains(&"levels/gate.bslevel".to_owned()),
        "{changed:?}"
    );
    assert_eq!(said(&h).last(), Some(&"Brought in door.glb again"));
    assert_eq!(selected(&h), ["door.glb"]);

    // The sign is made anew, from the list of everything that changed.
    let empty = h.find(Role::ListBox, "Project files").rect;
    h.click_at(empty.right_bottom() - vec2(20.0, 20.0));
    ready(&mut h);
    let tree = h.tree_text();
    assert!(
        tree.contains("Changed outside of the project (1)"),
        "{tree}"
    );
    h.click(Role::Button, "Bring Them In Again");
    ready(&mut h);
    let bytes = read("models/sign.glb");
    assert!(bytes.starts_with(b"glTF") && bytes.len() as u64 > small);
    assert!(
        !h.tree_text().contains("Changed outside"),
        "{}",
        h.tree_text()
    );

    // Back, one after the other.
    h.state.files.undo();
    ready(&mut h);
    h.state.files.undo();
    ready(&mut h);
    assert!(read("models/door.glb") == door);
    assert_eq!(read("models/sign.glb").len() as u64, small);
    assert_eq!(folder.text("levels/gate.bslevel"), before);
    h.click_at(empty.right_bottom() - vec2(20.0, 20.0));
    ready(&mut h);
    let tree = h.tree_text();
    assert!(
        tree.contains("Changed outside of the project (2)"),
        "{tree}"
    );

    // What cannot be read stays as it is, and says why.
    other.write("sign.obj", "");
    h.click_at(picture(&h, "sign.glb"));
    ready(&mut h);
    h.click(Role::Button, "Bring In Again");
    ready(&mut h);
    let last = said(&h).last().map(|it| (*it).to_owned()).unwrap();
    assert!(last.contains("sign.obj: "), "{last}");
    assert_eq!(read("models/sign.glb").len() as u64, small);
}
