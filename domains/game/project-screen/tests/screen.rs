//! The files of a project, used through mouse and keyboard only.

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
        ["levels", "models", "scripts", "sounds", "make_models.py"]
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
    assert_eq!(found.len(), 3, "{found:?}");
    assert!(found.contains(&"door_open.wav".to_owned()));
    choose(&mut h, "Kind", "Script");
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
    choose(&mut h, "Kind", "Any kind");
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
    assert_eq!(files(&h).len(), 2, "{:?}", files(&h));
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
    assert!(row(&h, "door.glb").rect.top() < row(&h, "floor.glb").rect.top());
    h.click(Role::ColumnHeader, "Size");
    ready(&mut h);
    assert!(row(&h, "door.glb").rect.top() > row(&h, "floor.glb").rect.top());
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
