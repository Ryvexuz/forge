//! Plays the example game to its ends through the input actions a person would use.

use std::path::Path;

use foundation::vec::Vec3;
use game_script::headless::{HeadlessGame, Outcome};
use game_script::{GameHost, ScriptLimits, ScriptValue};

fn new_game() -> HeadlessGame {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/key_and_door");
    let actions = ["move_x", "move_z", "language"];
    HeadlessGame::from_folder(&root, "gate", &actions, ScriptLimits::default(), 1).unwrap()
}

fn position(game: &HeadlessGame, name: &str) -> Vec3 {
    let world = game.world();
    let id = world
        .find_by_name(name)
        .unwrap_or_else(|| panic!("no {name}"));
    world.transform(id).unwrap().translation
}

fn step(game: &mut HeadlessGame, sums: &mut Vec<u64>) {
    game.step().unwrap();
    let faults = game.scripts_mut().take_faults();
    assert!(faults.is_empty(), "{}", faults[0]);
    sums.push(game.checksum());
}

/// Walks the player to a place on the ground, or until the level or the outcome changes.
fn walk(game: &mut HeadlessGame, x: f32, z: f32, sums: &mut Vec<u64>) {
    let level = game.level_name().to_owned();
    for _ in 0..1200 {
        let at = position(game, "Player");
        let way = Vec3::new(x - at.x, 0.0, z - at.z);
        if way.length() < 0.1 {
            break;
        }
        let way = way.normalize();
        game.set_action("move_x", way.x);
        game.set_action("move_z", way.z);
        step(game, sums);
        if game.outcome() != Outcome::Playing || game.level_name() != level {
            break;
        }
    }
    game.set_action("move_x", 0.0);
    game.set_action("move_z", 0.0);
}

fn wait(game: &mut HeadlessGame, count: usize, sums: &mut Vec<u64>) {
    for _ in 0..count {
        step(game, sums);
    }
}

/// Leans against whatever is there.
fn push_north(game: &mut HeadlessGame, count: usize, sums: &mut Vec<u64>) {
    game.set_action("move_z", -1.0);
    wait(game, count, sums);
    game.set_action("move_z", 0.0);
}

fn play_to_the_win() -> (HeadlessGame, Vec<u64>) {
    let mut game = new_game();
    let mut sums = Vec::new();
    let s = &mut sums;
    // Without the key the door stays shut.
    walk(&mut game, 0.0, -2.0, s);
    push_north(&mut game, 40, s);
    let shut = position(&game, "Door");
    assert!(game.world().texts["hint"].text.contains("locked"));
    wait(&mut game, 10, s);
    assert_eq!(position(&game, "Door"), shut);

    walk(&mut game, -9.0, 2.0, s);
    assert_eq!(game.world().names_with_tag("pickup"), [""; 0]);
    walk(&mut game, 0.0, -2.0, s);
    push_north(&mut game, 40, s);
    wait(&mut game, 80, s);
    assert!((position(&game, "Door").y - shut.y - 3.0).abs() < 1e-4);
    walk(&mut game, 0.0, -10.0, s);

    assert_eq!(game.level_name(), "vault");
    walk(&mut game, 9.0, 9.0, s);
    assert_eq!(game.world().names_with_tag("pickup"), ["Red key"]);
    walk(&mut game, -9.0, 9.0, s);
    walk(&mut game, -9.0, 2.0, s);
    walk(&mut game, 0.0, -2.0, s);
    push_north(&mut game, 40, s);
    wait(&mut game, 80, s);
    walk(&mut game, 0.0, -10.0, s);
    (game, sums)
}

#[test]
fn a_careful_player_wins() {
    let (game, sums) = play_to_the_win();
    let Outcome::Won(message) = game.outcome() else {
        panic!("{:?} in {}", game.outcome(), game.level_name());
    };
    assert!(message.starts_with("You escaped with "), "{message}");
    assert_eq!(game.world().saved["wins"], ScriptValue::Number(1.0));

    // The same input gives the same game, step by step.
    let (_, again) = play_to_the_win();
    assert_eq!(sums, again);
}

#[test]
fn a_guard_catches_the_player_who_can_then_try_again() {
    let mut game = new_game();
    let mut sums = Vec::new();
    walk(&mut game, 6.0, 0.0, &mut sums);
    assert_eq!(game.outcome(), Outcome::Lost("A guard caught you.".into()));
    assert!(
        game.world()
            .sounds
            .values()
            .any(|sound| sound.sound == "alarm")
    );

    // The player cannot walk on after that.
    let at = position(&game, "Player");
    game.set_action("move_z", 1.0);
    wait(&mut game, 30, &mut sums);
    let moved = position(&game, "Player") - at;
    assert!(moved.length() < 0.2, "{moved:?}");
    game.set_action("move_z", 0.0);

    game.choose("lost", 1).unwrap();
    wait(&mut game, 2, &mut sums);
    assert_eq!(game.outcome(), Outcome::Playing);
    assert!(game.world().menus.is_empty());
    assert!(position(&game, "Player").z > 8.9);
}

#[test]
fn a_slow_player_runs_out_of_time() {
    let mut game = new_game();
    let mut sums = Vec::new();
    // The clock starts in the first step.
    wait(&mut game, 39 * 60 + 1, &mut sums);
    assert_eq!(game.outcome(), Outcome::Playing);
    assert_eq!(game.world().texts["clock"].text, "1");
    wait(&mut game, 2 * 60, &mut sums);
    assert_eq!(game.outcome(), Outcome::Lost("Time is up.".into()));
}
