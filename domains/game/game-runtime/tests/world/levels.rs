//! What happens when files are missing, changed or wrong, and what stays between levels.

use std::fs;

use game_runtime::world::{Game, GameOptions, Project, STEP, Saves, is_level};
use game_script::{GameHost as _, ScriptValue};
use window_input::events::GamepadButton;

use crate::support::{Folder, copy_folder, key, key_and_door, start, step, tap, wait};

const COUNTER: &str = r#"
function fixed_update(_dt)
	if input.pressed("jump") then
		save.set("jumps", save.get("jumps", 0) + 1)
	end
	if input.pressed("pause") then
		game.load_level("second")
	end
end
"#;

#[test]
fn a_missing_or_changed_asset_is_named() {
    let folder = Folder::new("assets");
    copy_folder(&key_and_door(), &folder.0);
    let level = folder.0.join("levels/gate.bslevel");
    let sound = folder.0.join("sounds/pickup.wav");
    let script = folder.0.join("scripts/lib/steer.luau");
    assert!(is_level(&level) && !is_level(&sound));
    let begin = || {
        let game = Project::open(&level).and_then(|p| Game::new(p, GameOptions::default()));
        game.map(|_| ()).unwrap_err()
    };
    let names = |error: &str, parts: &[&str]| {
        for part in parts {
            assert!(error.contains(part), "`{part}` is not in: {error}");
        }
    };

    // Every problem at once.
    let good = fs::read(&sound).unwrap();
    fs::remove_file(&sound).unwrap();
    let text = fs::read_to_string(&script).unwrap();
    fs::write(&script, text.clone() + "-- longer").unwrap();
    names(
        &begin(),
        &[
            "gate.bslevel",
            "`pickup`",
            "sounds/pickup.wav",
            "`steer`",
            "scripts/lib/steer.luau",
        ],
    );

    // Same size, another content.
    fs::write(&script, text.replacen("walk", "talk", 1)).unwrap();
    fs::write(&sound, &good).unwrap();
    let error = begin();
    names(&error, &["`steer`", "scripts/lib/steer.luau", "SHA-256"]);
    assert!(!error.contains("pickup"), "{error}");

    fs::write(&script, text).unwrap();
    start(&level);
}

#[test]
fn a_broken_neighbour_only_stops_those_who_go_there() {
    let folder = Folder::new("neighbour");
    folder.write("counter.luau", COUNTER.as_bytes());
    let assets = [("counter", "counter.luau")];
    let first = folder.level("first", &assets, "entity 1 \"Counter\"\n  script counter\n");
    folder.write(
        "levels/second.bslevel",
        b"BSLEVEL 2\nlevel \"Second\"\nentity\n",
    );
    let mut game = start(&first);
    wait(&mut game, 5);
    tap(&mut game, GamepadButton::Start);
    game.step().unwrap();
    let faults = game.take_faults();
    assert_eq!(faults.len(), 1);
    let text = faults[0].to_string();
    assert!(
        text.contains("second") && text.contains("counter.luau:7"),
        "{text}"
    );
    assert_eq!(game.level_name(), "first");
}

#[test]
fn saved_values_outlive_levels_and_sessions() {
    let folder = Folder::new("saves");
    folder.write("counter.luau", COUNTER.as_bytes());
    let assets = [("counter", "counter.luau")];
    let body = "entity 1 \"Counter\"\n  script counter\n";
    let first = folder.level("first", &assets, body);
    folder.level("second", &assets, body);
    // One button for both of this game's actions would not do, so the project says otherwise.
    folder.write("levels/input.toml", b"[actions]\npause = [\"pad:north\"]\n");
    let data = folder.0.join("data");
    let play = |slot: &str| {
        let options = GameOptions {
            saves: Saves::open(&data, slot).unwrap(),
            ..GameOptions::default()
        };
        let mut game = Game::new(Project::open(&first).unwrap(), options).unwrap();
        for _ in 0..2 {
            tap(&mut game, GamepadButton::South);
            step(&mut game);
            step(&mut game);
        }
        tap(&mut game, GamepadButton::North);
        step(&mut game);
        assert_eq!(game.level_name(), "second");
        // Going to another level writes, so a crash after this loses nothing.
        let saved = Saves::open(&data, slot).unwrap();
        assert_eq!(saved.get("jumps"), game.world().saved("jumps"));
        tap(&mut game, GamepadButton::South);
        step(&mut game);
        game.save().unwrap();
        game.world().saved("jumps").cloned()
    };
    assert_eq!(play("one"), Some(ScriptValue::Number(3.0)));
    assert_eq!(play("one"), Some(ScriptValue::Number(6.0)));
    assert_eq!(play("two"), Some(ScriptValue::Number(3.0)));

    let file = data.join("saves/one.bssave");
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, text.replace('6', "7")).unwrap();
    let error = Saves::open(&data, "one").unwrap_err();
    assert!(
        error.contains("one.bssave") && error.contains("damaged"),
        "{error}"
    );
}

#[test]
fn a_full_disk_does_not_end_the_game() {
    let folder = Folder::new("unwritable");
    folder.write("counter.luau", COUNTER.as_bytes());
    let assets = [("counter", "counter.luau")];
    let level = folder.level("first", &assets, "entity 1 \"Counter\"\n  script counter\n");
    let data = folder.0.join("data");
    let options = GameOptions {
        saves: Saves::open(&data, "one").unwrap(),
        ..GameOptions::default()
    };
    let mut game = Game::new(Project::open(&level).unwrap(), options).unwrap();
    // Not full, but nothing can be written either while a file has the name of the folder.
    folder.write("data/saves", b"in the way");
    tap(&mut game, GamepadButton::South);
    wait(&mut game, 70);
    let log = game.world_mut().take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].1.contains("saves"), "{log:?}");
    fs::remove_file(data.join("saves")).unwrap();
    wait(&mut game, 60);
    assert_eq!(game.world_mut().take_log().len(), 0);
    let saved = Saves::open(&data, "one").unwrap();
    assert_eq!(saved.get("jumps"), Some(&ScriptValue::Number(1.0)));
}

#[test]
fn the_example_has_no_script_that_waits_for_a_player() {
    // Left alone, the game runs its time out without a fault.
    let mut game = start(&key_and_door().join("levels/vault.bslevel"));
    wait(&mut game, 300);
    assert!(game.world().find_by_name("Vault guard").is_some());
}

#[test]
fn escape_ends_the_game_however_short_the_press() {
    let mut game = start(&key_and_door().join("levels/gate.bslevel"));
    wait(&mut game, 2);
    assert!(!game.wants_to_quit());
    game.event(&key(0x1B, true));
    game.event(&key(0x1B, false));
    // Two steps in one frame.
    assert_eq!(game.frame(2.0 * STEP).unwrap(), 2);
    assert!(game.wants_to_quit());
}
