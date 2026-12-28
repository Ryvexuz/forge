//! Scripts that call the commands of the level editor, without a window.

use std::fs;
use std::path::{Path, PathBuf};

use game_editor::commands::{Desk, Step, call, definitions};
use game_editor::session::Session;
use game_runtime::world::{Source, smoke};
use live_link::level_document::{Content, LevelDocument};
use reflect::command::{Loose, Refusal};

/// A project that is gone when the test is over.
struct Folder(PathBuf);

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

impl Folder {
    /// The project that Studio begins with, but without its level.
    fn new(name: &str) -> Self {
        let to = std::env::temp_dir().join(format!("forge-tools-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&to);
        let forge = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let template = forge.join("host/studio/templates/first_level");
        for part in ["scripts", "tools"] {
            copy(&template.join(part), &to.join(part));
        }
        let models = forge.join("platform/game-script/examples/key_and_door/models");
        fs::create_dir_all(to.join("models")).unwrap();
        for model in ["floor.glb", "player.glb"] {
            fs::copy(models.join(model), to.join("models").join(model)).unwrap();
        }
        fs::create_dir_all(to.join("levels")).unwrap();
        Self(to.canonicalize().unwrap())
    }

    fn session(&self) -> Session {
        let level = LevelDocument::new("New");
        Session::create(&self.0.join("levels/camp.bslevel"), level).unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(session: &mut Session, name: &str, inputs: impl Into<Loose>) -> Result<Loose, Refusal> {
    call(
        Session::table(),
        session,
        name,
        &inputs.into(),
        Step::default(),
    )
}

fn text(session: &mut Session, text: &str) -> Result<Loose, Refusal> {
    run(session, "script.run", [("text", text.into())])
}

fn why(done: Result<Loose, Refusal>) -> String {
    match done.unwrap_err() {
        Refusal::Failed(why) => why,
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_script_makes_a_level_out_of_nothing_and_the_game_plays_it() {
    let folder = Folder::new("camp");
    let mut session = folder.session();
    let empty = session.editor.level().clone();
    let tool = [
        ("path", "tools/camp.luau".into()),
        ("arguments", Loose::List(vec!["18".into()])),
    ];
    let answer = run(&mut session, "script.run", tool).unwrap();
    let printed = answer.get("printed").and_then(Loose::list).unwrap();
    assert_eq!(printed, ["18 objects, 3 walls of 18 m, player 9".into()]);

    let made = session.editor.level().clone();
    assert_eq!(made.name, "Camp");
    let ground = made.terrain.as_ref().unwrap();
    assert_eq!((ground.layers.len(), ground.plants.len()), (2, 1));
    let count =
        |what: fn(&Content) -> bool| made.entities.values().filter(|e| what(&e.content)).count();
    assert_eq!(count(|content| matches!(content, Content::Instance(_))), 4);
    let has = |what: fn(&live_link::level_document::Components) -> bool| {
        let nodes = made
            .entities
            .values()
            .filter_map(|entity| match &entity.content {
                Content::Own(parts) => Some(&**parts),
                Content::Instance(_) => None,
            });
        nodes.filter(|parts| what(parts)).count()
    };
    assert_eq!(has(|parts| parts.script.is_some()), 2);
    assert_eq!(has(|parts| parts.camera.is_some()), 1);

    // All of it is one step.
    assert_eq!(session.editor.undo_label(), Some("Run Script"));
    run(&mut session, "level.undo", Loose::None).unwrap();
    assert_eq!(*session.editor.level(), empty);
    assert_eq!(session.editor.undo_label(), None);
    run(&mut session, "level.redo", Loose::None).unwrap();
    assert_eq!(*session.editor.level(), made);

    run(&mut session, "level.save", Loose::None).unwrap();
    let played = run(&mut session, "level.play", [("seconds", 2.0.into())]).unwrap();
    assert_eq!(played.get("errors"), Some(&Loose::List(Vec::new())));
    assert_eq!(played.get("seconds"), Some(&2.0.into()));
    // And so does the game, from the file.
    let file = folder.0.join("levels/camp.bslevel");
    let report = smoke(Source::Level(&file), 120).unwrap();
    assert_eq!(report.frames, 120);
}

#[test]
fn a_script_that_fails_changes_nothing() {
    let folder = Folder::new("fails");
    let mut session = folder.session();
    run(&mut session, "object.create", [("name", "Old".into())]).unwrap();
    let before = session.editor.level().clone();
    let problem = why(text(
        &mut session,
        "print('one')\nobject.create({ name = 'A' })\nobject.remove({ ids = { 1 } })\nobject.create({ nmae = 'B' })",
    ));
    assert!(
        problem.starts_with(
            "tools/script.luau:4: object.create: there is no `nmae`. Did you mean `name`?"
        ),
        "{problem}"
    );
    assert!(
        problem.ends_with("Before that it said:\n    one"),
        "{problem}"
    );
    assert_eq!(*session.editor.level(), before);
    assert_eq!(session.editor.undo_label(), Some("Create Object"));

    // What a command did that failed inside of a `pcall` is gone, and the rest stays.
    let caught = "object.create({ name = 'A' })
        local ok = pcall(object.create, { name = 'B', model = { path = '../secret.glb' } })
        local listed = object.list({}).objects
        return { ok = ok, count = #listed, last = listed[2].name }";
    let answer = text(&mut session, caught).unwrap();
    let returned = answer.get("returned").and_then(Loose::text);
    assert_eq!(returned, Some(r#"{"count":2,"last":"A","ok":false}"#));
    // The limits are those of games, and what was done until then is taken back.
    let before = session.editor.level().clone();
    let problem = why(text(&mut session, "object.create({}) while true do end"));
    assert!(problem.contains("a loop that never ends"), "{problem}");
    assert_eq!(*session.editor.level(), before);
}

#[test]
fn a_script_stays_in_its_project_and_is_one_step() {
    let folder = Folder::new("inside");
    let mut session = folder.session();
    text(&mut session, "object.create({})").unwrap();
    for (code, expected) in [
        ("level.undo({})", "a script is one step itself"),
        ("level.reload()", "cannot throw away the level"),
        (
            "command('script.run', { text = '' })",
            "cannot start another one",
        ),
        (
            "level.save_as({ path = '../../elsewhere.bslevel' })",
            "traversal is not allowed",
        ),
        (
            "ground.from_picture({ path = '/etc/passwd' })",
            "/etc/passwd",
        ),
        (
            "return require('../../elsewhere')",
            "leads out of the project",
        ),
        (
            "return require('./missing')",
            "there is no script `tools/missing.luau`",
        ),
    ] {
        let problem = match text(&mut session, code).unwrap_err() {
            Refusal::Failed(why) => why,
            other => panic!("{code}: {other:?}"),
        };
        println!("{code}\n    {problem}");
        assert!(problem.contains(expected), "{code}: {problem}");
    }
    let outside = why(run(
        &mut session,
        "script.run",
        [("path", "scripts/player.luau".into())],
    ));
    assert!(
        outside.contains("is not in the folder `tools/`"),
        "{outside}"
    );
    let outside = why(run(
        &mut session,
        "script.run",
        [("path", "tools/../../x.luau".into())],
    ));
    println!("{outside}");
    assert_eq!(session.tools(), ["tools/camp.luau"]);
    // It can start again after all of that.
    text(&mut session, "object.create({})").unwrap();
}

/// What the checker and completion know is made from the table.
#[test]
fn every_command_is_defined_for_the_checker() {
    let all = Session::table();
    let text = definitions(all);
    if let Some(file) = std::env::var_os("DEFINITIONS") {
        fs::write(file, &text).unwrap();
    }
    for command in all.iter() {
        let desc = command.desc();
        if desc.name == "script.run" {
            continue;
        }
        let (area, name) = desc.name.split_once('.').unwrap();
        let start = text.find(&format!("declare {area}: {{\n")).unwrap();
        let own = &text[start..];
        let own = &own[..own.find("\n}\n").unwrap()];
        let there = own.contains(&format!("\n\t{name}: ("));
        assert!(there, "{}", desc.name);
    }
}

/// How long scripts take that make a lot. Run it with `--ignored --nocapture` in a release build.
#[test]
#[ignore = "a measurement"]
fn many_objects() {
    let folder = Folder::new("many");
    for count in [250, 500, 1000, 2000, 4000] {
        let mut session = folder.session();
        let code = format!(
            "for i = 1, {count} do object.create({{ at = vector.create(i % 90 - 45, 0, i // 90), model = {{ file = 'models/floor.glb' }}, collider = true }}) end"
        );
        let begin = std::time::Instant::now();
        let done = text(&mut session, &code);
        println!(
            "{count} objects: {:.2} s, {:?}",
            begin.elapsed().as_secs_f64(),
            done.err()
        );
    }
}
