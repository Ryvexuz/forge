//! A script that runs a little at a time does what it does in one go.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use game_editor::commands::{Desk as _, Script, Step, call};
use game_editor::session::Session;
use live_link::level_document::LevelDocument;
use reflect::command::{Loose, Refusal};

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("forge-slices-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("models")).unwrap();
        let model = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../platform/game-script/examples/key_and_door/models/floor.glb"
        );
        fs::copy(model, path.join("models/floor.glb")).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn session(&self) -> Session {
        let path = self.0.join("levels/new.bslevel");
        Session::create(&path, LevelDocument::new("New")).unwrap()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn inputs(text: &str) -> Loose {
    [("text", text.into())].into()
}

/// How it went, and in how many slices of the shortest kind.
fn slowly(session: &mut Session, text: &str) -> (Result<Loose, Refusal>, usize) {
    let mut script = Script::start(session, &inputs(text), "Run Slowly").unwrap();
    for slices in 1.. {
        if let Some(done) = script.go_on(session, Instant::now()) {
            return (done, slices);
        }
        // What a window does between two of them.
        session.update();
        assert!(session.editor.grouping());
        assert!(slices < 100_000, "it never ends");
    }
    unreachable!()
}

#[test]
fn a_script_in_slices_does_the_same_as_in_one_go() {
    let folder = Folder::new("same");
    // It needs a model at once, asks what is there, makes mistakes and catches them, and plays.
    let text = "
        local floor = object.from_file({ path = 'models/floor.glb', at = {0, 0, 0} })
        for n = 1, 20 do
            object.create({ name = 'Post ' .. n, at = {math.random() * 9, 0, n} })
        end
        local ok, why = pcall(object.create, { colour = 1 })
        assert(not ok and string.find(tostring(why), 'colour'))
        local played = level.play({ seconds = 1 })
        print(played.seconds, #object.list({}).objects)
        return { floor = floor, played = played }";
    let mut whole = folder.session();
    let table = Session::table();
    let step = Step::once("Run Slowly");
    let wanted = call(table, &mut whole, "script.run", &inputs(text), step).unwrap();
    let mut session = folder.session();
    let (done, slices) = slowly(&mut session, text);
    assert_eq!(done.unwrap(), wanted);
    assert!(slices > 80, "each step of the game may be one: {slices}");
    assert_eq!(session.editor.level(), whole.editor.level());
    assert_eq!(session.editor.undo_label(), Some("Run Slowly"));
    assert!(session.editor.undo());
    assert_eq!(session.editor.undo_label(), None);
    assert!(session.editor.level().entities.is_empty());
}

#[test]
fn a_script_in_slices_that_fails_or_is_stopped_has_done_nothing() {
    let folder = Folder::new("fails");
    let mut session = folder.session();
    let level = session.editor.level().clone();
    let (done, _) = slowly(
        &mut session,
        "print('so far') object.create({}) error('no')",
    );
    let why = done.unwrap_err().to_string();
    assert!(why.contains("no") && why.contains("so far"), "{why}");
    assert_eq!(*session.editor.level(), level);

    // One that does not want to end.
    let text = "while true do pcall(object.create, { name = 'More' }) end";
    let mut script = Script::start(&mut session, &inputs(text), "Endless").unwrap();
    for _ in 0..50 {
        assert!(script.go_on(&mut session, Instant::now()).is_none());
    }
    // Another one cannot begin inside of it.
    assert!(Script::start(&mut session, &inputs("return 1"), "Second").is_err());
    assert!(!session.editor.level().entities.is_empty());
    script.stop();
    let begin = Instant::now();
    let done = script.go_on(&mut session, begin).unwrap();
    assert!(begin.elapsed() < Duration::from_secs(5));
    let why = done.unwrap_err().to_string();
    assert!(why.contains("was stopped"), "{why}");
    assert_eq!(*session.editor.level(), level);
    assert!(!session.editor.grouping());

    // A level that is closed takes its script with it.
    let mut script = Script::start(&mut session, &inputs(text), "Endless").unwrap();
    assert!(script.go_on(&mut session, Instant::now()).is_none());
    drop(session);
    drop(script);
}
