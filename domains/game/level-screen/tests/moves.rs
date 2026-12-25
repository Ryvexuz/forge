//! Files that a game is made of are moved, and the game goes on as before.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use asset_db::catalog::Catalog;
use effect_screen::EffectScreen;
use game_editor::session::Session;
use game_runtime::world::{Game, GameOptions, Project, SoundCommand};
use graph_screen::GraphScreen;
use live_link::level_document::AssetKind;
use menu_screen::MenuScreen;
use sound_screen::SoundScreen;

mod common;

use common::Folder;

/// Walks with clips of its own model and stands with a clip of another file.
const GRAPH: &str = r#"{
  "format": "animation-graph", "version": 1,
  "clips": [{ "name": "stand", "file": "guard.glb", "clip": "idle" }],
  "machines": [{ "name": "body", "entry": "still", "states": [{ "name": "still", "clip": "stand" }] }],
  "layers": [{ "name": "base", "machine": "body" }]
}"#;

/// Names a sound from its folder, from the project and as the sound between two pieces of music.
const BANK: &str = r#"{
  "format": "sound-bank", "version": 1,
  "events": { "ring": { "sound": "alarm.wav" }, "take": { "sound": "sounds/pickup.wav" } },
  "music": {
    "segments": { "a": { "sound": "alarm.wav", "bpm": 120, "length_frames": 24000 } },
    "transitions": [{ "from": "a", "to": "a", "sync": "beat", "stinger": "door_open.wav" }]
  }
}"#;

const MENU: &str = r##"{
  "format": "game-screen",
  "version": 1,
  "root": { "kind": "column", "children": [
    { "kind": "image", "name": "logo", "picture": "../pictures/logo.png", "width": 64, "height": 64 },
    { "kind": "label", "name": "title", "text": "Key and Door", "font": "../fonts/title.ttf" }
  ] }
}"##;

/// Uses files by the names that the level has for them, some of which nothing else knows.
const SCRIPT: &str = r#"
function start()
    ui.open("start")
    ui.show("hint", ui.image { key = "picture", "alone", width = 40, height = 40 })
    audio.post("ring")
    audio.post("take")
end
"#;

fn game(name: &str) -> Folder {
    let folder = Folder::new(name);
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let write = |path: &str, data: &[u8]| {
        let path = folder.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    };
    let real = |path: &str| fs::read(repo.join(path)).unwrap();
    for file in ["campfire.bsfx", "flame.png", "smoke.png"] {
        let data = real(&format!("platform/vfx/examples/effects/{file}"));
        write(&format!("effects/{file}"), &data);
    }
    let picture = real("platform/vfx/examples/effects/smoke.png");
    write("pictures/logo.png", &picture);
    write("pictures/alone.png", &picture);
    let font = real("platform/text/assets/fonts/Inter-SemiBold.ttf");
    write("fonts/title.ttf", &font);
    write("models/figure.bsanim", GRAPH.as_bytes());
    write("sounds/main.bsbank", BANK.as_bytes());
    write("menus/start.bsui", MENU.as_bytes());
    write("scripts/stage.luau", SCRIPT.as_bytes());

    let mut session = Session::open(&folder.level()).unwrap();
    for (token, file) in [
        "effects/campfire.bsfx",
        "models/figure.bsanim",
        "sounds/main.bsbank",
        "menus/start.bsui",
        "pictures/alone.png",
        "scripts/stage.luau",
    ]
    .into_iter()
    .enumerate()
    {
        session.use_file(file, "Add File", token as u64).unwrap();
    }
    session.save(false).unwrap();
    let mut level = fs::read_to_string(folder.level()).unwrap();
    level += "\nentity 900 \"Stage\"\n  script stage\n  effect campfire\n\
              \nentity 901 \"Figure\"\n  model player_model graph figure\n";
    fs::write(folder.level(), level).unwrap();
    // What the table says about the files, and that everything can be read.
    Session::open(&folder.level()).unwrap().save(false).unwrap();
    folder
}

/// Reads the level from the disk again and plays it. Everything in it has to be found.
fn play(folder: &Folder, when: &str) {
    let project = Project::open(&the_level(folder)).unwrap_or_else(|e| panic!("{when}: {e}"));
    let game = Game::new(project, GameOptions::default());
    let mut game = game.unwrap_or_else(|e| panic!("{when}: {e}"));
    game.set_window(1280, 720);
    let mut heard = 0;
    for _ in 0..30 {
        game.frame(1.0 / 60.0)
            .unwrap_or_else(|e| panic!("{when}: {e}"));
        let sounds = game.take_sounds().into_iter();
        heard += (sounds.filter(|sound| matches!(sound, SoundCommand::Start(..)))).count();
    }
    let faults = game.take_faults();
    assert!(faults.is_empty(), "{when}: {faults:?}");
    assert!(heard >= 2, "{when}: {heard} sounds");
    let world = game.world();
    for (screen, part) in [("start", "logo"), ("start", "title"), ("hint", "picture")] {
        let rect = world.screen().ui().rect(screen, part);
        assert!(rect.is_some_and(|rect| rect[2] > 10.0), "{when}: {part}");
    }
    use game_script::GameHost as _;
    let state = world.graph_state(901, "body").unwrap();
    assert_eq!(state.as_deref(), Some("still"), "{when}");
    let picture = game.picture();
    assert!(!picture.effects.is_empty(), "{when}: the fire burns");
}

/// Opens everything with an editor of its own, which reads all the files that it names.
fn edit(folder: &Folder, when: &str) {
    let mut session = Session::open(&the_level(folder)).unwrap();
    let start = std::time::Instant::now();
    while session.update() || session.loading() > 0 {
        assert!(start.elapsed().as_secs() < 60, "{when}: still reading");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert_eq!(session.problems(), [], "{when}");
    for asset in session.editor.level().assets.values() {
        assert!(
            folder.0.join(&asset.path).is_file(),
            "{when}: {}",
            asset.path
        );
        let (root, path) = (&*folder.0, asset.path.as_str());
        let opened = match asset.kind {
            AssetKind::Animation => GraphScreen::open(root, path).map(drop),
            AssetKind::SoundBank => SoundScreen::open(root, path).map(drop),
            AssetKind::Effect => EffectScreen::open(root, path).map(drop),
            AssetKind::Screen => MenuScreen::open(root, path).map(drop),
            _ => Ok(()),
        };
        opened.unwrap_or_else(|e| panic!("{when}: {path}: {e}"));
    }
}

/// The level with everything in it, whatever its file is called. There is another one beside it.
fn the_level(folder: &Folder) -> std::path::PathBuf {
    let levels = fs::read_dir(folder.0.join("levels")).unwrap();
    let mut levels = levels.map(|entry| entry.unwrap().path());
    let gate = |path: &std::path::PathBuf| {
        fs::read_to_string(path).is_ok_and(|text| text.contains("level \"The gate\""))
    };
    levels.find(gate).unwrap()
}

fn contents(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut all = BTreeMap::new();
    let mut open = vec![folder.to_owned()];
    while let Some(at) = open.pop() {
        for entry in fs::read_dir(at).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(folder).unwrap().to_str().unwrap();
            if name.starts_with(".broadsword") {
            } else if path.is_dir() {
                open.push(path);
            } else {
                all.insert(name.to_owned(), fs::read(&path).unwrap());
            }
        }
    }
    all
}

#[test]
fn a_game_goes_on_wherever_its_files_are_moved() {
    let folder = game("moves");
    play(&folder, "before");
    edit(&folder, "before");
    let first = contents(&folder.0);
    let names = |folder: &Folder| {
        let session = Session::open(&the_level(folder)).unwrap();
        let assets = session.editor.level().assets.clone();
        (assets.into_iter())
            .map(|(name, asset)| (name, asset.path))
            .collect::<BTreeMap<_, _>>()
    };
    let before = names(&folder);

    let mut catalog = Catalog::open(&folder.0, project_screen::formats(&folder.0)).unwrap();
    catalog.refresh().unwrap();
    assert_eq!(catalog.missing(), []);
    let mut undos = Vec::new();
    // First what a file names, then the file that names it, then both and more at once.
    for moves in [
        &[("effects/flame.png", "art/particles/fire.png")][..],
        &[("effects/campfire.bsfx", "campfire.bsfx")],
        &[("models/guard.glb", "models/people/watch.glb")],
        &[("models/figure.bsanim", "moves/stand.bsanim")],
        &[("sounds/alarm.wav", "sounds/loud/bell.wav")],
        &[("sounds/pickup.wav", "take.wav")],
        &[("sounds/door_open.wav", "music/creak.wav")],
        &[("sounds/main.bsbank", "music/all.bsbank")],
        &[("pictures/logo.png", "art/logo.png")],
        &[("fonts/title.ttf", "menus/fonts/title font.ttf")],
        &[("menus/start.bsui", "screens/begin.bsui")],
        // Only scripts use this one.
        &[("pictures/alone.png", "art/hint.png")],
        &[("scripts/stage.luau", "scripts/play/show.luau")],
        &[("levels/gate.bslevel", "levels/first.bslevel")],
        &[("art", "assets/pictures"), ("music", "assets/music")],
    ] {
        let when = format!("{moves:?}");
        let plan = catalog
            .plan_move(moves)
            .unwrap_or_else(|e| panic!("{when}: {e}"));
        assert_eq!(plan.refused, [], "{when}");
        let undo = catalog.carry_out(plan);
        undos.push(undo.unwrap_or_else(|e| panic!("{when}: {e}")));
        assert_eq!(catalog.missing(), [], "{when}");
        play(&folder, &when);
        edit(&folder, &when);
    }

    let after = names(&folder);
    assert!(before.keys().eq(after.keys()), "scripts know these names");
    let at = |name: &str| after[name].as_str();
    assert_eq!(at("alone"), "assets/pictures/hint.png");
    assert_eq!(at("flame"), "assets/pictures/particles/fire.png");
    assert_eq!(at("start"), "screens/begin.bsui");
    assert_eq!(at("title"), "menus/fonts/title font.ttf");
    assert_eq!(at("main"), "assets/music/all.bsbank");
    let menu = fs::read_to_string(folder.0.join("screens/begin.bsui")).unwrap();
    assert!(menu.contains("../assets/pictures/logo.png"), "{menu}");

    while let Some(undo) = undos.pop() {
        catalog.carry_out(undo).unwrap();
    }
    assert!(contents(&folder.0) == first, "every byte is as it was");
}
