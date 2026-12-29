//! What is in cutscenes, materials, effects, menus, minds, graphs, sound banks, decals, texts and
//! scripts goes through the same commands as the level.

use std::fs;

use game_editor::commands::Step;
use game_editor::session::Session;
use level_screen::LevelScreen;
use reflect::command::{Loose, Refusal};

mod common;

use common::Folder;

/// Each kind that `file.create` makes, with a name for one.
const KINDS: [(&str, &str); 8] = [
    ("cutscene", "a.bsseq"),
    ("material", "a.bsmat"),
    ("effect", "a.bsfx"),
    ("menu", "a.bsui"),
    ("mind", "a.bsmind"),
    ("animation_graph", "a.bsanim"),
    ("sound_bank", "a.bsbank"),
    ("decal", "a.bsdecal"),
];

fn open(folder: &Folder) -> LevelScreen {
    let mut screen = LevelScreen::new(Session::open(&folder.level()).unwrap());
    screen.sound = false;
    screen.session_mut().set_patient(true);
    screen
}

fn json(text: &str) -> Loose {
    Loose::from_json(&foundation::json::parse_json(text).unwrap())
}

fn call(screen: &mut LevelScreen, name: &str, inputs: &str) -> Result<Loose, Refusal> {
    screen.run_command(name, &json(inputs), Step::default())
}

fn done(screen: &mut LevelScreen, name: &str, inputs: &str) -> Loose {
    call(screen, name, inputs).unwrap_or_else(|why| panic!("{name} {inputs}: {why}"))
}

fn read(screen: &mut LevelScreen, path: &str, at: &str) -> Loose {
    let inputs = format!(r#"{{ "path": "{path}", "at": "{at}" }}"#);
    let answer = done(screen, "content.read", &inputs);
    answer.get("value").cloned().unwrap_or_default()
}

fn script(screen: &mut LevelScreen, text: &str) -> Result<Loose, Refusal> {
    let inputs = Loose::from([("text", text.into())]);
    screen.run_command("script.run", &inputs, Step::default())
}

/// The path of a new file as `file.create` says it.
fn create(screen: &mut LevelScreen, kind: &str, path: &str) -> String {
    let inputs = format!(r#"{{ "kind": "{kind}", "path": "{path}" }}"#);
    let made = done(screen, "file.create", &inputs);
    made.get("path").and_then(Loose::text).unwrap().to_owned()
}

#[test]
fn every_kind_of_file_is_described_read_and_put_back() {
    let folder = Folder::new("contents-kinds");
    let mut screen = open(&folder);
    for (kind, path) in KINDS {
        let stem = path.split('.').next().unwrap();
        let path = create(&mut screen, kind, stem);
        let inputs = format!(r#"{{ "path": "{path}" }}"#);
        let about = done(&mut screen, "content.describe", &inputs);
        let about = about.get("text").and_then(Loose::text).unwrap();
        assert!(about.len() > 500, "{kind}: {about}");
        let all = read(&mut screen, &path, "");
        assert!(all.get("format").is_some(), "{kind}: {all}");
        // The same again is no change, and does not even have to say what file it is.
        let Loose::Map(mut without) = all.clone() else {
            panic!("{kind}: {all}");
        };
        without.remove("format");
        without.remove("version");
        let put = Loose::from([
            ("path", path.as_str().into()),
            ("value", Loose::Map(without)),
        ]);
        let put = screen.run_command("content.put", &put, Step::default());
        put.unwrap_or_else(|why| panic!("{kind}: {why}"));
        assert!(screen.unsaved().is_empty(), "{kind}");
        // A field that is in no such file.
        let wrong = format!(r#"{{ "path": "{path}", "to": {{ "wrong_field": 1 }} }}"#);
        let why = call(&mut screen, "content.change", &wrong).unwrap_err();
        assert!(why.to_string().contains("wrong_field"), "{kind}: {why}");
        assert_eq!(read(&mut screen, &path, ""), all, "{kind}");
        assert!(screen.unsaved().is_empty(), "{kind}");
    }
}

#[test]
fn an_effect_is_changed_piece_by_piece_and_saved() {
    let folder = Folder::new("contents-effect");
    let mut screen = open(&folder);
    let path = create(&mut screen, "effect", "effects/fire");
    let first = read(&mut screen, &path, "emitters.1");
    let name = first.get("name").and_then(Loose::text).unwrap().to_owned();
    done(
        &mut screen,
        "content.change",
        &format!(
            r#"{{ "path": "{path}", "at": "emitters.{name}",
                 "to": {{ "life": [1, 2], "shape": {{ "kind": "ring", "radius": 3 }} }} }}"#
        ),
    );
    let shape = read(&mut screen, &path, &format!("emitters.{name}.shape"));
    assert_eq!(shape, json(r#"{ "kind": "ring", "radius": 3 }"#));
    // All that is not named stays.
    assert_eq!(
        read(&mut screen, &path, "emitters.1.look"),
        *first.get("look").unwrap_or(&Loose::None)
    );
    let added = done(
        &mut screen,
        "content.add",
        &format!(
            r#"{{ "path": "{path}", "at": "emitters", "value": {{ "name": "Smoke" }}, "before": 1 }}"#
        ),
    );
    assert_eq!(added, json(r#"{ "at": "emitters.1" }"#));
    // The checks of the editor hold here as well.
    let twice =
        format!(r#"{{ "path": "{path}", "at": "emitters", "value": {{ "name": "Smoke" }} }}"#);
    assert!(call(&mut screen, "content.add", &twice).is_err());
    let far =
        format!(r#"{{ "path": "{path}", "at": "emitters.Smoke", "to": {{ "life": "long" }} }}"#);
    let why = call(&mut screen, "content.change", &far)
        .unwrap_err()
        .to_string();
    assert!(why.contains("life"), "{why}");
    // A field that is taken away has its usual value.
    let gone = format!(r#"{{ "path": "{path}", "at": "emitters.{name}.shape" }}"#);
    done(&mut screen, "content.remove", &gone);
    assert_eq!(read(&mut screen, &path, "emitters.2.shape"), Loose::None);

    let before = fs::read_to_string(folder.0.join(&path)).unwrap();
    assert!(!before.contains("Smoke"));
    let saved = done(&mut screen, "file.save", "{}");
    assert_eq!(
        saved,
        Loose::from([("paths", Loose::List(vec![path.as_str().into()]))])
    );
    let after = fs::read_to_string(folder.0.join(&path)).unwrap();
    assert!(vfx::EffectDef::from_json(&after).unwrap().emitters[0].name == "Smoke");

    // Each was a step of its own in the panel.
    let undo = format!(r#"{{ "path": "{path}", "command": "undo" }}"#);
    done(&mut screen, "panel.run", &undo);
    done(&mut screen, "panel.run", &undo);
    assert_eq!(
        read(&mut screen, &path, "emitters.1.name"),
        name.as_str().into()
    );
}

#[test]
fn a_script_that_fails_leaves_files_as_they_were() {
    let folder = Folder::new("contents-fails");
    let mut screen = open(&folder);
    let path = create(&mut screen, "effect", "fire");
    let change = format!(
        r#"content.change({{ path = "{path}", to = {{ warm_up = 2 }} }})
           content.add({{ path = "{path}", at = "emitters", value = {{ name = "Smoke" }} }})"#
    );
    done(
        &mut screen,
        "content.change",
        &format!(r#"{{ "path": "{path}", "to": {{ "warm_up": 1 }} }}"#),
    );
    let undo = format!(r#"{{ "path": "{path}", "command": "undo" }}"#);
    done(&mut screen, "panel.run", &undo);
    let level = screen.session().editor.level().clone();
    let object = "object.create({ name = \"New\" })";
    let why = script(&mut screen, &format!("{object}\n{change}\nerror(\"no\")")).unwrap_err();
    assert!(why.to_string().contains("no"), "{why}");
    assert_eq!(read(&mut screen, &path, "warm_up"), Loose::None);
    let added = format!(r#"{{ "path": "{path}", "at": "emitters.Smoke" }}"#);
    assert!(call(&mut screen, "content.read", &added).is_err());
    assert_eq!(*screen.session().editor.level(), level);
    // Even what could be done again still can.
    let redo = format!(r#"{{ "path": "{path}", "command": "redo" }}"#);
    done(&mut screen, "panel.run", &redo);
    assert_eq!(read(&mut screen, &path, "warm_up"), Loose::Number(1.0));

    // What works is one step.
    script(&mut screen, &change).unwrap();
    assert_eq!(read(&mut screen, &path, "warm_up"), Loose::Number(2.0));
    done(&mut screen, "panel.run", &undo);
    assert_eq!(read(&mut screen, &path, "warm_up"), Loose::Number(1.0));
    // One that is caught inside of a script takes nothing else with it.
    let caught = format!(
        r#"content.change({{ path = "{path}", to = {{ warm_up = 3 }} }})
           print(pcall(function() content.change({{ path = "{path}", to = {{ wrong = 3 }} }}) end))"#
    );
    script(&mut screen, &caught).unwrap();
    assert_eq!(read(&mut screen, &path, "warm_up"), Loose::Number(3.0));
}

#[test]
fn texts_and_scripts_are_files_like_the_others() {
    let folder = Folder::new("contents-texts");
    let mut screen = open(&folder);
    let door = "scripts/door.luau";
    let text = read(&mut screen, door, "");
    assert_eq!(
        text.text(),
        fs::read_to_string(folder.0.join(door)).ok().as_deref()
    );
    let new = Loose::from([("path", door.into()), ("value", "print(1)\n".into())]);
    screen
        .run_command("content.put", &new, Step::default())
        .unwrap();
    done(
        &mut screen,
        "file.save",
        &format!(r#"{{ "path": "{door}" }}"#),
    );
    assert_eq!(
        fs::read_to_string(folder.0.join(door)).unwrap(),
        "print(1)\n"
    );

    let add = r#"
        content.add({ path = "words", at = "", name = "eo", value = {
            format = "game-words", version = 1, language = "eo", name = "Esperanto",
        } })
        content.change({ path = "words/en.bswords", at = "en.texts", to = { ["menu.end"] = "End" } })
        content.change({ path = "words", at = "eo.texts", to = { ["menu.end"] = "Fino" } })"#;
    script(&mut screen, add).unwrap();
    assert_eq!(
        read(&mut screen, "words", "eo.texts.menu.end").text(),
        Some("Fino")
    );
    done(&mut screen, "file.save", "{}");
    for (language, word) in [("en", "End"), ("eo", "Fino")] {
        let file = folder.0.join(format!("words/{language}.bswords"));
        let table = words::Table::open(&file).unwrap();
        assert_eq!(table.texts.get("menu.end").unwrap().text, word);
        assert_eq!(table.texts.get("door.locked").is_some(), language == "en");
    }
    // Nobody gets out of the project.
    let out = r#"{ "path": "../../secret.luau" }"#;
    assert!(call(&mut screen, "content.read", out).is_err());
}

#[test]
fn every_command_of_a_panel_can_be_called_by_its_name() {
    let folder = Folder::new("contents-panels");
    let mut screen = open(&folder);
    let mut count = 0;
    let mut paths: Vec<String> = KINDS
        .iter()
        .map(|(kind, path)| create(&mut screen, kind, path.split('.').next().unwrap()))
        .collect();
    paths.push("words".to_owned());
    paths.push("scripts/door.luau".to_owned());
    for path in paths {
        let listed = done(
            &mut screen,
            "panel.commands",
            &format!(r#"{{ "path": "{path}" }}"#),
        );
        let listed = listed
            .get("commands")
            .and_then(Loose::list)
            .unwrap()
            .to_vec();
        // Every button, menu entry and key of a panel is one of these.
        screen.open_file(&path);
        let own = screen.editor_of(&path).unwrap().commands();
        let own: Vec<&str> = own.iter().map(|command| command.id).collect();
        assert!(!own.is_empty(), "{path}");
        for id in own {
            let there = |known: &Loose| known.get("command").and_then(Loose::text) == Some(id);
            assert!(listed.iter().any(there), "{path}: {id}");
        }
        for known in &listed {
            let id = known.get("command").and_then(Loose::text).unwrap();
            let inputs = format!(r#"{{ "path": "{path}", "command": "{id}" }}"#);
            done(&mut screen, "panel.run", &inputs);
            count += 1;
        }
        let wrong = format!(r#"{{ "path": "{path}", "command": "no_such_thing" }}"#);
        assert!(call(&mut screen, "panel.run", &wrong).is_err());
    }
    assert!(count > 100, "{count}");
}

#[test]
fn what_somebody_does_in_files_is_in_the_script_that_is_recorded() {
    let folder = Folder::new("contents-record");
    let mut screen = open(&folder);
    let old = create(&mut screen, "effect", "old");
    done(&mut screen, "script.record", r#"{ "on": true }"#);
    let new = create(&mut screen, "mind", "minds/dog");
    let change = format!(r#"{{ "path": "{old}", "to": {{ "warm_up": 4 }} }}"#);
    done(&mut screen, "content.change", &change);
    // By hand, as in its panel.
    screen.open_file(&new);
    let node = r#"{ "do": "wait", "seconds": 3 }"#;
    let add = format!(r#"{{ "path": "{new}", "at": "root.children", "value": {node} }}"#);
    done(&mut screen, "content.add", &add);
    done(&mut screen, "file.save", "{}");
    done(&mut screen, "object.create", r#"{ "name": "Dog" }"#);
    let wanted = [&old, &new].map(|path| read(&mut screen, path, ""));
    let level = screen.session().editor.level().clone();
    let recorded = done(&mut screen, "script.record", r#"{ "on": false }"#);
    let text = recorded
        .get("text")
        .and_then(Loose::text)
        .unwrap()
        .to_owned();
    assert!(text.contains("file.create"), "{text}");

    let other = Folder::new("contents-record-again");
    let mut again = open(&other);
    create(&mut again, "effect", "old");
    script(&mut again, &text).unwrap_or_else(|why| panic!("{why}\n{text}"));
    assert_eq!(
        [&old, &new].map(|path| read(&mut again, path, "")),
        wanted,
        "{text}"
    );
    assert_eq!(*again.session().editor.level(), level);
}

#[test]
fn the_controls_and_the_network_of_a_game_are_files_like_the_others() {
    let folder = Folder::new("contents-settings");
    let mut screen = open(&folder);
    let path = "levels/input.toml";
    let about = done(
        &mut screen,
        "content.describe",
        &format!(r#"{{ "path": "{path}" }}"#),
    );
    let about = about.get("text").and_then(Loose::text).unwrap();
    assert!(about.contains("menu_accept = ["), "{about}");
    let before = read(&mut screen, path, "actions");
    assert!(before.get("language").is_some(), "{before}");
    // A new action, other controls for an old one, and mistakes.
    let change = |to: &str| format!(r#"{{ "path": "{path}", "at": "actions", "to": {to} }}"#);
    let to = change(r#"{ "whistle": ["q", "pad:north"], "language": [] }"#);
    done(&mut screen, "content.change", &to);
    for (wrong, word) in [
        (r#"{ "jump": ["no_such_key"] }"#, "no_such_key"),
        (r#"{ "jump": ["a\"]\nrun = [\"b"] }"#, "jump"),
        (r#"{ "Jump high": ["a"] }"#, "Jump high"),
        (r#"{ "jump": "space" }"#, "jump"),
    ] {
        let why = call(&mut screen, "content.change", &change(wrong)).unwrap_err();
        assert!(why.to_string().contains(word), "{wrong}: {why}");
    }
    assert_eq!(screen.unsaved(), [path]);
    done(&mut screen, "file.save", "{}");
    let text = fs::read_to_string(folder.0.join(path)).unwrap();
    assert!(
        text.contains("whistle = [\"q\", \"pad:north\"]\n"),
        "{text}"
    );
    assert!(text.contains("language = []\n"), "{text}");
    let gone = format!(r#"{{ "path": "{path}", "at": "actions.whistle" }}"#);
    done(&mut screen, "content.remove", &gone);
    done(
        &mut screen,
        "content.remove",
        &gone.replace("whistle", "language"),
    );
    let mut without = before.clone();
    if let Loose::Map(map) = &mut without {
        map.remove("language");
    }
    assert_eq!(read(&mut screen, path, "actions"), without);

    // This game has no file for the network. Asking does not make one, and saving does.
    let path = "levels/network.toml";
    assert_eq!(
        read(&mut screen, path, "max_players"),
        json("16"),
        "as usual"
    );
    assert!(!folder.0.join(path).exists());
    let to = format!(r#"{{ "path": "{path}", "to": {{ "max_players": 4, "distance": 80.5 }} }}"#);
    done(&mut screen, "content.change", &to);
    let wrong = format!(r#"{{ "path": "{path}", "to": {{ "snapshots_per_second": 25 }} }}"#);
    assert!(call(&mut screen, "content.change", &wrong).is_err());
    done(&mut screen, "file.save", "{}");
    let project = game_runtime::world::Project::open(&folder.level()).unwrap();
    assert_eq!(project.network.max_players, 4);
    assert_eq!(project.network.distance, 80.5);
    // Only those beside the levels are settings.
    let far = r#"{ "path": "scripts/input.toml" }"#;
    assert!(call(&mut screen, "content.read", far).is_err());
}
