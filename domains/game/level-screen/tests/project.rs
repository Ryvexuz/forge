//! Scripts and agents find files, bring some in and make models, as people do in the Files panel.

use std::fs;

use game_editor::commands::Step;
use game_editor::level_edit::Shapes as _;
use game_editor::session::Session;
use level_screen::{LevelScreen, Outside};
use reflect::command::{Loose, Refusal};

mod common;

use common::Folder;

fn open(folder: &Folder) -> LevelScreen {
    let mut screen = LevelScreen::new(Session::open(&folder.level()).unwrap());
    screen.sound = false;
    screen.session_mut().set_patient(true);
    screen
}

fn call(screen: &mut LevelScreen, name: &str, inputs: &str) -> Result<Loose, Refusal> {
    let inputs = Loose::from_json(&foundation::json::parse_json(inputs).unwrap());
    screen.run_command(name, &inputs, Step::default())
}

fn done(screen: &mut LevelScreen, name: &str, inputs: &str) -> Loose {
    call(screen, name, inputs).unwrap_or_else(|why| panic!("{name} {inputs}: {why}"))
}

fn fails(screen: &mut LevelScreen, name: &str, inputs: &str, why: &str) {
    let problem = call(screen, name, inputs).unwrap_err().to_string();
    assert!(problem.contains(why), "{name} {inputs}: {problem}");
}

fn paths(answer: &Loose) -> Vec<String> {
    let files = answer.get("files").and_then(Loose::list).unwrap();
    let path = |file: &Loose| file.get("path").unwrap_or(file).text().unwrap().to_owned();
    files.iter().map(path).collect()
}

fn numbers(answer: &Loose, name: &str) -> Vec<f64> {
    let list = answer.get(name).and_then(Loose::list).unwrap();
    list.iter().map(|value| value.number().unwrap()).collect()
}

#[test]
fn files_of_the_project_are_found_by_their_words() {
    let folder = Folder::new("project-find");
    let mut screen = open(&folder);
    let all = done(&mut screen, "file.find", "{}");
    let found = paths(&all);
    assert!(
        found.iter().any(|path| path == "models/player.glb"),
        "{found:?}"
    );
    let models = done(&mut screen, "file.find", r#"{ "words": "ext:glb play" }"#);
    assert_eq!(paths(&models), ["models/player.glb"]);
    let one = models.get("files").and_then(Loose::list).unwrap()[0].clone();
    assert_eq!(one.get("kind").and_then(Loose::text), Some("model"));
    let about = one.get("about").and_then(Loose::text).unwrap();
    assert!(
        about.contains("triangles") && about.contains("animations"),
        "{about}"
    );
    let few = done(&mut screen, "file.find", r#"{ "most": 1 }"#);
    assert_eq!(paths(&few).len(), 1);
    assert_eq!(few.get("all"), all.get("all"));
}

#[test]
fn files_come_only_from_folders_that_were_named() {
    let folder = Folder::new("project-bring");
    let mut screen = open(&folder);
    let bring = r#"{ "files": ["shelf/props/lamp.wav"], "into": "sounds/new" }"#;
    fails(&mut screen, "file.bring_in", bring, "--from");
    fails(&mut screen, "file.find", r#"{ "outside": true }"#, "--from");
    fails(&mut screen, "game.export", "{}", "--to");

    let outside = Folder::new("project-shelf");
    let shelf = outside.0.join("shelf");
    fs::create_dir_all(shelf.join("props")).unwrap();
    let sound = folder.0.join("sounds/pickup.wav");
    fs::copy(&sound, outside.0.join("secret.wav")).unwrap();
    fs::copy(&sound, shelf.join("props/lamp.wav")).unwrap();
    screen.outside = Outside {
        from: vec![shelf.canonicalize().unwrap()],
        to: None,
    };
    let found = done(
        &mut screen,
        "file.find",
        r#"{ "outside": true, "words": "LAMP wav" }"#,
    );
    assert_eq!(paths(&found), ["shelf/props/lamp.wav"]);
    for path in [
        "shelf/../secret.wav",
        "secret.wav",
        "shelf/none.wav",
        "/etc/hosts",
    ] {
        let inputs = format!(r#"{{ "files": ["{path}"] }}"#);
        assert!(
            call(&mut screen, "file.bring_in", &inputs).is_err(),
            "{path}"
        );
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(outside.0.join("secret.wav"), shelf.join("way.wav")).unwrap();
        let inputs = r#"{ "files": ["shelf/way.wav"] }"#;
        fails(&mut screen, "file.bring_in", inputs, "leads out");
    }
    fails(
        &mut screen,
        "file.bring_in",
        r#"{ "files": ["shelf/props/lamp.wav"], "into": "../sounds" }"#,
        "..",
    );
    let brought = done(&mut screen, "file.bring_in", bring);
    assert_eq!(paths(&brought), ["sounds/new/lamp.wav"]);
    assert!(folder.0.join("sounds/new/lamp.wav").is_file());
    // Once is enough.
    let same = done(&mut screen, "file.bring_in", bring);
    let notes = same.get("notes").and_then(Loose::list).unwrap();
    let note = notes[0].text().unwrap();
    assert!(paths(&same).is_empty(), "{same}");
    assert!(
        note.contains("is there already as sounds/new/lamp.wav"),
        "{note}"
    );
    // A level can use it at once.
    let made = r#"{ "name": "Lamp", "sound": { "file": "sounds/new/lamp.wav" } }"#;
    done(&mut screen, "object.create", made);
}

#[test]
fn only_what_nothing_needs_is_deleted() {
    let folder = Folder::new("project-delete");
    let mut screen = open(&folder);
    let planks = r#"{ "kind": "material", "path": "looks/deck", "ready": "planks" }"#;
    done(&mut screen, "file.create", planks);
    // The material on the disk needs them, and the level, which nobody has saved, the sound.
    let pictures = r#"{ "paths": ["looks/pictures"] }"#;
    fails(
        &mut screen,
        "file.delete",
        pictures,
        "is needed by looks/deck.bsmat",
    );
    let sound = r#"{ "kind": "sound_bank", "path": "banks/steps" }"#;
    done(&mut screen, "file.create", sound);
    done(
        &mut screen,
        "file.add",
        r#"{ "path": "banks/steps.bsbank" }"#,
    );
    let bank = r#"{ "paths": ["banks/steps.bsbank"] }"#;
    fails(&mut screen, "file.delete", bank, "is needed by");
    fails(
        &mut screen,
        "file.delete",
        r#"{ "paths": ["../else"] }"#,
        "..",
    );
    assert!(folder.0.join("banks/steps.bsbank").is_file());

    let gone = done(&mut screen, "file.delete", r#"{ "paths": ["looks"] }"#);
    assert!(
        gone.get("files").and_then(Loose::number).unwrap() > 1.0,
        "{gone}"
    );
    assert!(!folder.0.join("looks").exists());
    let found = done(&mut screen, "file.find", r#"{ "words": "deck" }"#);
    assert!(paths(&found).is_empty(), "{found}");
}

#[test]
fn ready_made_materials_come_with_their_pictures() {
    let folder = Folder::new("project-ready");
    let mut screen = open(&folder);
    let planks = r#"{ "kind": "material", "path": "looks/deck", "ready": "planks" }"#;
    done(&mut screen, "file.create", planks);
    assert!(folder.0.join("looks/pictures/planks_color.jpg").is_file());
    let dark = r#"{ "kind": "material", "path": "looks/dark", "of": "looks/deck.bsmat" }"#;
    done(&mut screen, "file.create", dark);
    let text = fs::read_to_string(folder.0.join("looks/dark.bsmat")).unwrap();
    assert!(text.contains("\"deck.bsmat\""), "{text}");
    let none = r#"{ "kind": "material", "path": "looks/gold", "ready": "gold" }"#;
    fails(&mut screen, "file.create", none, "planks: ");
    assert!(!folder.0.join("looks/gold.bsmat").exists());
    let effect = r#"{ "kind": "effect", "path": "looks/fire", "ready": "planks" }"#;
    fails(&mut screen, "file.create", effect, "only a material");
}

#[test]
fn a_house_is_made_of_simple_shapes() {
    let folder = Folder::new("project-house");
    let mut screen = open(&folder);
    let house = r#"{ "path": "models/house", "parts": [
        { "size": [4, 3, 0.3], "at": [0, 1.5, 0], "look": "wall", "bevel": 0.02, "openings": [
            { "at": [0, 0], "size": [1, 2.1] },
            { "at": [1.4, 1], "size": [0.8, 1], "arch": true } ] },
        { "form": "outline", "outline": [[-2.2, 0], [2.2, 0], [0, 1.5]], "size": [1, 1, 0.3],
          "at": [0, 3, 0], "look": "wall" },
        { "form": "cylinder", "size": [0.3, 1, 0.3], "at": [1, 4, 0], "narrow": 0.7 },
        { "size": [0.5, 0.5, 0.5], "at": [0, 5, 0], "narrow": 0, "look": "lamp" } ],
        "looks": [{ "name": "lamp", "glow": [8, 6, 3] }] }"#;
    let made = done(&mut screen, "model.make", house);
    assert_eq!(
        made.get("path").and_then(Loose::text),
        Some("models/house.glb")
    );
    assert_eq!(numbers(&made, "low"), [-2.2, 0.0, -0.25]);
    assert_eq!(numbers(&made, "high"), [2.2, 5.25, 0.25]);
    fails(&mut screen, "model.make", house, "is there already");

    // It can be placed at once, wears what the level says, and stops whoever walks into it.
    let place = r#"{ "name": "House", "model": { "file": "models/house.glb", "materials": [
        { "on": "wall", "file": "looks/stones.bsmat" } ] }, "collider": { "shape": "mesh" } }"#;
    let stones = r#"{ "kind": "material", "path": "looks/stones", "ready": "stones" }"#;
    done(&mut screen, "file.create", stones);
    done(&mut screen, "object.create", place);
    let problems = done(&mut screen, "level.check", "{}");
    let problems = problems.get("problems").and_then(Loose::list).unwrap();
    assert!(problems.is_empty(), "{problems:?}");

    // A gable with a door and a window, whichever way its outline goes around: two times its shape
    // without them, and the four sides of each outline.
    let mut gable = |points: &str| {
        let inputs = format!(
            r#"{{ "path": "models/gable", "replace": true, "parts": [{{ "form": "outline",
            "outline": {points}, "size": [1, 1, 0.2], "openings": [
            {{ "at": [1, 0], "size": [1, 2] }}, {{ "at": [0, 3], "size": [0.5, 0.5] }} ] }}] }}"#
        );
        let made = done(&mut screen, "model.make", &inputs);
        made.get("triangles").and_then(Loose::number).unwrap()
    };
    let one = gable("[[-2, 0], [2, 0], [2, 3], [0, 5], [-2, 3]]");
    let other = gable("[[-2, 3], [0, 5], [2, 3], [2, 0], [-2, 0]]");
    // Nine points around, four around the window: 13 triangles on each side and two for each edge.
    assert_eq!((one, other), (52.0, 52.0));

    // A boat with a bow, and a window that one sees through.
    let boat = r#"{ "path": "models/boat", "looks": [{ "name": "pane", "clear": 0.8 }], "parts": [
        { "form": "body", "sections": [
            { "at": -2, "outline": [[0, 0.6], [0, 0.6], [0, -0.2]] },
            { "at": 0, "outline": [[-0.7, 0.5], [0.7, 0.5], [0, -0.3]] },
            { "at": 2, "outline": [[-0.5, 0.5], [0.5, 0.5], [0, -0.2]] } ] },
        { "size": [0.5, 0.5, 0.02], "at": [0, 1, 0], "look": "pane" } ] }"#;
    let made = done(&mut screen, "model.make", boat);
    assert_eq!(numbers(&made, "low"), [-0.7, -0.3, -2.0]);
    assert_eq!(
        made.get("triangles").and_then(Loose::number),
        Some(11.0 + 1.0 + 12.0)
    );
    let glb = fs::read(folder.0.join("models/boat.glb")).unwrap();
    assert!(String::from_utf8_lossy(&glb).contains("BLEND"));

    let wrong = |part: &str| format!(r#"{{ "path": "models/w", "parts": [{{}}, {part}] }}"#);
    for (part, why) in [
        (r#"{ "size": [1, 0, 1] }"#, "part 2: `size`"),
        (r#"{ "form": "outline" }"#, "part 2: `outline` is missing"),
        (r#"{ "form": "body" }"#, "part 2: `sections` is missing"),
        (r#"{ "sections": [] }"#, "only the form `body`"),
        (
            r#"{ "form": "body", "sections": [] }"#,
            "two sections or more",
        ),
        (
            r#"{ "openings": [{ "at": [0, 0], "size": [2, 0.5] }] }"#,
            "over the edge",
        ),
        (
            r#"{ "openings": [{ "at": [0, 0], "size": [0.5, 1] }] }"#,
            "as high as the wall",
        ),
        (
            r#"{ "form": "outline", "outline": [[-1, 0], [1, 0], [0, 2]], "openings": [{ "at": [0.6, 0], "size": [0.5, 1] }] }"#,
            "as high as the wall",
        ),
        (
            r#"{ "narrow": 0.5, "openings": [{ "at": [0, 0], "size": [0.1, 0.1] }] }"#,
            "openings",
        ),
        (r#"{ "look": "a", "bevel": -1 }"#, "bevel"),
    ] {
        fails(&mut screen, "model.make", &wrong(part), why);
    }
    assert!(!folder.0.join("models/w.glb").exists());
    fails(
        &mut screen,
        "model.make",
        r#"{ "path": "../w", "parts": [{}] }"#,
        "..",
    );
}

#[test]
fn a_model_that_is_made_again_is_seen_at_once() {
    let folder = Folder::new("project-again");
    let mut screen = open(&folder);
    let tall = |screen: &mut LevelScreen, tall: f64, then: &str| {
        let text = format!(
            "model.make({{ path = 'models/post', replace = true, \
                parts = {{ {{ size = {{ 1, {tall}, 1 }} }} }} }}) {then}"
        );
        let text = foundation::json::escape_json_string(&text);
        call(screen, "script.run", &format!(r#"{{ "text": "{text}" }}"#))
    };
    let seen = |screen: &LevelScreen| {
        let session = screen.session();
        let assets = &session.editor.level().assets;
        let (name, _) = (assets.iter())
            .find(|(_, asset)| asset.path == "models/post.glb")
            .unwrap();
        let bounds = session.shapes().model_bounds(name).unwrap();
        bounds.max.y - bounds.min.y
    };
    let place = "object.create({ name = 'Post', model = { file = 'models/post.glb' } })";
    tall(&mut screen, 1.0, place).unwrap();
    assert_eq!(seen(&screen), 1.0);
    // Inside a script, for what the next command reads.
    tall(&mut screen, 3.0, place).unwrap();
    assert_eq!(seen(&screen), 3.0);
    // For the next picture.
    tall(&mut screen, 5.0, "").unwrap();
    assert!(screen.session_mut().read_all());
    assert_eq!(seen(&screen), 5.0);
    // And the old one, when the script that replaced it failed.
    tall(&mut screen, 7.0, "error('enough')").unwrap_err();
    assert!(screen.session_mut().read_all());
    assert_eq!(seen(&screen), 5.0);
}

#[test]
fn a_script_that_fails_leaves_no_new_files() {
    let folder = Folder::new("project-fails");
    let outside = Folder::new("project-fails-shelf");
    let shelf = outside.0.join("shelf");
    fs::create_dir_all(&shelf).unwrap();
    fs::copy(folder.0.join("sounds/pickup.wav"), shelf.join("lamp.wav")).unwrap();
    let mut screen = open(&folder);
    screen.outside = Outside {
        from: vec![shelf.canonicalize().unwrap()],
        to: None,
    };
    let old = r#"{ "path": "models/crate", "parts": [{ "size": [1, 1, 1] }] }"#;
    done(&mut screen, "model.make", old);
    let before = fs::read(folder.0.join("models/crate.glb")).unwrap();
    let make = |end: &str| {
        let text = format!(
            r#"
            file.create({{ kind = "material", path = "looks/planks", ready = "planks" }})
            file.create({{ kind = "material", path = "looks/wall", of = "looks/planks.bsmat" }})
            content.change({{ path = "looks/wall.bsmat", at = "values.tint", to = {{ 1, 0, 0, 1 }} }})
            file.save({{ path = "looks/wall.bsmat" }})
            file.bring_in({{ files = {{ "shelf/lamp.wav" }}, into = "sounds/new" }})
            model.make({{ path = "models/post", parts = {{ {{ size = {{ 1, 3, 1 }} }} }} }})
            model.make({{ path = "models/crate", replace = true,
                parts = {{ {{ size = {{ 2, 2, 2 }} }} }} }})
            {end}"#
        );
        format!(
            r#"{{ "text": "{}" }}"#,
            foundation::json::escape_json_string(&text)
        )
    };
    let new = [
        "looks/planks.bsmat",
        "looks/wall.bsmat",
        "sounds/new/lamp.wav",
        "models/post.glb",
    ];
    fails(
        &mut screen,
        "script.run",
        &make("error('enough')"),
        "enough",
    );
    for file in new {
        assert!(!folder.0.join(file).exists(), "{file}");
    }
    let now = fs::read(folder.0.join("models/crate.glb")).unwrap();
    assert!(now == before, "the old model is there again");
    // So that it can simply be run again.
    done(&mut screen, "script.run", &make(""));
    for file in new {
        assert!(folder.0.join(file).is_file(), "{file}");
    }
    assert!(fs::read(folder.0.join("models/crate.glb")).unwrap() != before);
}

#[test]
fn the_check_says_what_the_game_would_say() {
    let folder = Folder::new("project-check");
    let mut screen = open(&folder);
    let problems = |screen: &mut LevelScreen| -> Vec<String> {
        let answer = done(screen, "level.check", "{}");
        let list = answer.get("problems").and_then(Loose::list).unwrap();
        let text = |problem: &Loose| problem.text().unwrap().to_owned();
        list.iter().map(text).collect()
    };
    assert_eq!(problems(&mut screen), [""; 0]);
    let stones = r#"{ "kind": "material", "path": "looks/stones", "ready": "stones" }"#;
    done(&mut screen, "file.create", stones);
    // Every file is all right by itself.
    let made = done(
        &mut screen,
        "object.create",
        r#"{ "model": { "file": "models/player.glb", "materials": [
            { "on": "hat", "file": "looks/stones.bsmat" } ] } }"#,
    );
    let said = problems(&mut screen);
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("has no material `hat`"), "{said:?}");
    let id = made.get("id").and_then(Loose::number).unwrap();
    let change = format!(
        r#"{{ "ids": [{id}], "name": "Hatless", "at": [1, 2, 3], "turn": [0, 90, 0],
            "model": {{ "materials": [{{ "on": "hat" }}] }} }}"#
    );
    done(&mut screen, "object.change", &change);
    assert_eq!(problems(&mut screen), [""; 0]);
    let now = done(&mut screen, "object.read", &format!(r#"{{ "id": {id} }}"#));
    assert_eq!(now.get("name").and_then(Loose::text), Some("Hatless"));
    assert_eq!(numbers(&now, "at"), [1.0, 2.0, 3.0]);
    assert!((numbers(&now, "turn")[1] - 90.0).abs() < 1e-3, "{now}");

    // Only one light shines like the sun.
    assert!(screen.session().editor.level().world.sun.is_some());
    let light = r#"{ "light": { "kind": "directional" } }"#;
    let light = done(&mut screen, "object.create", light);
    let id = light.get("id").and_then(Loose::number).unwrap();
    let said = problems(&mut screen);
    let end = format!("the level has a sun and only one is drawn: {id}");
    assert!(said.len() == 1 && said[0].ends_with(&end), "{said:?}");
}

#[test]
fn ready_made_menus_can_be_opened_at_once() {
    let folder = Folder::new("project-menus");
    let mut screen = open(&folder);
    let pause = r#"{ "kind": "menu", "path": "menus/pause", "ready": "Pause Menu" }"#;
    done(&mut screen, "file.create", pause);
    let read = done(
        &mut screen,
        "content.read",
        r#"{ "path": "menus/pause.bsui" }"#,
    );
    assert!(read.to_string().contains("button"), "{read}");
    let other = r#"{ "kind": "menu", "path": "menus/other", "ready": "Shop" }"#;
    fails(&mut screen, "file.create", other, "`Conversation`");
    let effect = r#"{ "kind": "effect", "path": "fx/smoke", "ready": "smoke" }"#;
    fails(&mut screen, "file.create", effect, "only a material");
}

#[test]
fn mistakes_in_scripts_show_without_a_game() {
    let folder = Folder::new("project-scripts");
    let mut screen = open(&folder);
    let root = folder.level().ancestors().nth(2).unwrap().to_owned();
    let write = |path: &str, text: &str| {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    };
    write(
        "scripts/right.luau",
        "function start()\n\tprint(entity.position)\nend\n",
    );
    write(
        "scripts/wrong.luau",
        "--!strict\nfunction start()\n\tfor _, thing in entity.children do\n\t\tprint(thing)\n\tend\nend\n",
    );
    // What tools can use is not what the scripts of a game can use.
    write("tools/make.luau", "object.create({ name = \"Post\" })\n");
    write(
        "tools/typo.luau",
        "--!strict\nobject.crate({ name = \"Post\" })\n",
    );
    let mut wrong = |inputs: &str| {
        let answer = done(&mut screen, "script.check", inputs);
        let all = answer.get("problems").and_then(Loose::list).unwrap();
        let errors = all
            .iter()
            .filter(|one| one.get("weight").and_then(Loose::text) == Some("error"));
        errors
            .map(|one| {
                let text = |name| one.get(name).and_then(Loose::text).unwrap().to_owned();
                (
                    text("path"),
                    one.get("line").and_then(Loose::number),
                    text("text"),
                )
            })
            .collect::<Vec<_>>()
    };
    let all = wrong("{}");
    let places: Vec<_> = all
        .iter()
        .map(|(path, line, _)| (path.as_str(), *line))
        .collect();
    assert_eq!(
        places,
        [
            ("scripts/wrong.luau", Some(3.0)),
            ("tools/typo.luau", Some(2.0))
        ],
        "{all:?}"
    );
    assert!(all[0].2.contains("children"), "{all:?}");
    assert!(all[1].2.contains("crate"), "{all:?}");
    assert_eq!(wrong(r#"{"path": "scripts/right.luau"}"#), []);
    assert_eq!(wrong(r#"{"path": "tools/typo.luau"}"#).len(), 1);
    let missing = r#"{"path": "scripts/none.luau"}"#;
    fails(&mut screen, "script.check", missing, "there is no script");
}
