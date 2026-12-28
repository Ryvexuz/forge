//! A whole game is made again by scripts, from nothing but its models, pictures and sounds, and is
//! the same game as before.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use foundation::quat::Quat;
use foundation::sha256::sha256_hex;
use foundation::transform::Transform;
use game_editor::commands::making::calls_between;
use game_runtime::world::{Game, GameOptions, Project};
use game_script::{EntityId, Fault};
use live_link::level_document::{Content, LevelDocument};
use reflect::command::{Call, Loose};
use studio::headless::Headless;

/// Kinds of files that somebody makes in the editor, by their endings, as `file.create` calls them.
/// Saving makes those without a name.
const MADE: [(&str, &str); 11] = [
    ("bsseq", "cutscene"),
    ("bsmat", "material"),
    ("bsfx", "effect"),
    ("bsui", "menu"),
    ("bsmind", "mind"),
    ("bsanim", "animation_graph"),
    ("bsbank", "sound_bank"),
    ("bsdecal", "decal"),
    ("luau", "script"),
    ("toml", ""),
    ("bslevel", ""),
];

fn kind_of(path: &Path) -> Option<&'static str> {
    let ending = path.extension()?.to_str()?;
    let kind = MADE.iter().find(|(known, _)| *known == ending);
    kind.map(|(_, kind)| *kind)
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Every file of a project from its folder, without what the editor keeps for itself.
fn files(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            match entry.file_type().unwrap().is_dir() {
                true => folders.push(entry.path()),
                false => {
                    let path = entry.path();
                    found.push(
                        path.strip_prefix(root)
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .to_owned(),
                    );
                }
            }
        }
    }
    found.sort();
    found
}

/// The same turn in a level that is compared: a quaternion of a file is not always exactly 1 long.
fn like(turn: &mut Quat, wanted: Quat) {
    if turn.dot(wanted).abs() > 1.0 - 1e-6 {
        *turn = wanted;
    }
}

fn with_turns_of(mut level: LevelDocument, wanted: &LevelDocument) -> LevelDocument {
    for (id, entity) in &mut level.entities {
        let Some(other) = wanted.entities.get(id) else {
            continue;
        };
        like(&mut entity.transform.rotation, other.transform.rotation);
        if let (Content::Instance(copy), Content::Instance(other)) =
            (&mut entity.content, &other.content)
        {
            for (node, change) in &mut copy.overrides {
                let other = other.overrides.get(node).and_then(|other| other.rotation);
                if let (Some(turn), Some(other)) = (&mut change.rotation, other) {
                    like(turn, other);
                }
            }
        }
    }
    for (name, prefab) in &mut level.prefabs {
        for (id, node) in &mut prefab.nodes {
            let other = wanted.prefabs.get(name).and_then(|p| p.nodes.get(id));
            if let Some(other) = other {
                like(&mut node.transform.rotation, other.transform.rotation);
            }
        }
    }
    level
}

/// Says where two levels differ, if they do.
fn same(level: &LevelDocument, wanted: &LevelDocument, path: &str) {
    if level != wanted {
        let [new, old] = [level, wanted].map(|level| format!("{level:#?}"));
        let lines = new.lines().zip(old.lines()).enumerate();
        let first = lines.into_iter().find(|(_, (new, old))| new != old);
        let at = first.map_or(0, |(line, _)| line);
        let part = |text: &str| {
            let lines = text.lines().skip(at.saturating_sub(12)).take(20);
            lines.collect::<Vec<_>>().join("\n")
        };
        panic!("{path}: made\n{}\ninstead of\n{}", part(&new), part(&old));
    }
}

/// What a file says, as commands tell it.
fn contents(editor: &mut Headless, path: &str) -> Loose {
    let answer = editor.run("content.read", &[("path", path.into())].into());
    let answer = answer.unwrap_or_else(|why| panic!("{path}: {why}"));
    answer.get("value").cloned().unwrap_or_default()
}

/// Runs a script of the project in a process of its own, as somebody at a command line does.
fn run(script: &Path, level: &Path) {
    let done = Command::new(env!("CARGO_BIN_EXE_forge-studio"))
        .arg("--script")
        .args([script, level])
        .output()
        .unwrap();
    let wrong = String::from_utf8_lossy(&done.stderr).into_owned();
    assert!(done.status.success(), "{}: {wrong:.2000}", script.display());
    assert_eq!(wrong, "", "{}", script.display());
}

/// Where everything is after a while of playing, and what went wrong.
fn played(level: &Path) -> (BTreeMap<EntityId, Transform>, Vec<Fault>) {
    let project = Project::open(level).unwrap();
    let mut game = Game::new(project, GameOptions::default()).unwrap();
    for _ in 0..90 {
        game.frame(1.0 / 60.0).unwrap();
    }
    let all = game.world().entities().iter();
    let places = all.map(|(id, entity)| (id, entity.world())).collect();
    (places, game.take_faults())
}

fn made_again(example: &str) {
    let from =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../domains/game/game-runtime/examples");
    let from = from.join(example).canonicalize().unwrap();
    let to = std::env::temp_dir().join(format!("forge-again-{example}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&to);
    fs::create_dir_all(&to).unwrap();
    let folder = Folder(to.canonicalize().unwrap());
    let to = &folder.0;

    let all = files(&from);
    let (made, given): (Vec<_>, Vec<_>) = all
        .iter()
        .partition(|path| kind_of(Path::new(path)).is_some());
    for path in &given {
        let new = to.join(path);
        fs::create_dir_all(new.parent().unwrap()).unwrap();
        // Nobody writes to them.
        if fs::hard_link(from.join(path), &new).is_err() {
            fs::copy(from.join(path), &new).unwrap();
        }
    }
    let (levels, contained): (Vec<_>, Vec<_>) = made
        .into_iter()
        .partition(|path| path.ends_with(".bslevel"));
    assert!(!levels.is_empty() && contained.len() > 10, "{all:?}");

    // One script for the files, and one for each level.
    let first = from.join(levels[0]);
    let mut original = Headless::open(&first).unwrap();
    let mut script = String::new();
    for path in &contained {
        let kind = kind_of(Path::new(path)).unwrap();
        if !kind.is_empty() {
            let inputs = [("kind", kind.into()), ("path", path.as_str().into())];
            writeln!(script, "{}", Call::new("file.create", inputs)).unwrap();
        }
        let inputs = [
            ("path", path.as_str().into()),
            ("value", contents(&mut original, path)),
        ];
        writeln!(script, "{}", Call::new("content.put", inputs)).unwrap();
    }
    script += "file.save()\n";
    let scripts = to.join("made");
    fs::create_dir_all(&scripts).unwrap();
    let file = scripts.join("files.luau");
    fs::write(&file, &script).unwrap();
    run(&file, &to.join("levels/of_nothing.bslevel"));
    assert!(!to.join("levels/of_nothing.bslevel").exists());
    for path in &levels {
        let wanted = LevelDocument::load_from_path(&from.join(path)).unwrap();
        let making = calls_between(&LevelDocument::new("New"), &wanted).unwrap();
        assert_eq!(making.missing, Vec::<String>::new(), "{path}");
        let calls = making.calls.iter().map(|call| format!("{call}\n"));
        let script = calls.collect::<String>() + "level.save()\n";
        let name = Path::new(path).file_stem().unwrap().to_str().unwrap();
        let file = scripts.join(format!("{name}.luau"));
        fs::write(&file, script).unwrap();
        run(&file, &to.join(path));
    }

    // The same files, which say the same.
    fs::remove_dir_all(&scripts).unwrap();
    assert_eq!(files(to), all);
    let mut again = Headless::open(&to.join(levels[0])).unwrap();
    for path in &contained {
        let [new, old] = [&mut again, &mut original].map(|editor| contents(editor, path));
        assert_eq!(new, old, "{path}");
    }
    for path in &levels {
        let wanted = LevelDocument::load_from_path(&from.join(path)).unwrap();
        let level = LevelDocument::load_from_path(&to.join(path)).unwrap();
        let mut level = with_turns_of(level, &wanted);
        // A file that was made says the same with other spaces, and the level knows it as it is.
        for (name, asset) in &mut level.assets {
            if contained.contains(&&asset.path) {
                let file = fs::read(to.join(&asset.path)).unwrap();
                assert_eq!(asset.bytes, file.len() as u64, "{path}: {name}");
                assert_eq!(asset.sha256, sha256_hex(&file), "{path}: {name}");
                let old = wanted.assets.get(name).unwrap();
                (asset.bytes, asset.sha256) = (old.bytes, old.sha256.clone());
            }
        }
        same(&level, &wanted, path);
        // It is not only written the same, it also plays the same.
        let [(new, faults), (old, wanted)] = [to, &from].map(|root| played(&root.join(path)));
        assert_eq!(faults, wanted, "{path}");
        assert!(new.len() > 10 && new.keys().eq(old.keys()), "{path}");
        for (id, old) in &old {
            let new = new[id];
            let away = (new.translation - old.translation).length();
            // A turn and its opposite are the same.
            let turned = 1.0 - new.rotation.dot(old.rotation).abs();
            let near = away < 1e-3 && turned < 1e-5 && new.scale == old.scale;
            assert!(near, "{path}: {id:?} is at {new:?} and not at {old:?}");
        }
    }
    println!(
        "{example}: {} files and {} levels made by scripts, {} files given",
        contained.len(),
        levels.len(),
        given.len()
    );
}

#[test]
fn scripts_make_night_watch_again() {
    made_again("night_watch");
}

#[test]
fn scripts_make_the_ferry_again() {
    made_again("ferry");
}

#[test]
fn scripts_make_the_foundry_again() {
    made_again("foundry");
}
