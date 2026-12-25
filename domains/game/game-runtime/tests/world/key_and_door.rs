//! Plays the example game to its ends with real physics and a gamepad.

use foundation::vec::Vec3;
use game_runtime::world::{Game, Outcome, SoundCommand};
use game_script::{GameHost as _, ScriptValue};
use window_input::events::GamepadButton;

use crate::support::{key, key_and_door, position, start, step, stick, tap, wait};

fn new_game() -> Game {
    start(&key_and_door().join("levels/gate.bslevel"))
}

/// Plays a step and notes the state, to compare whole games.
fn noted(game: &mut Game, sums: &mut Vec<u64>, steps: usize) {
    for _ in 0..steps {
        step(game);
        sums.push(game.checksum());
    }
}

/// Walks the player to a place on the ground, or until the level or the outcome changes.
fn walk(game: &mut Game, x: f32, z: f32, sums: &mut Vec<u64>) {
    let level = game.level_name().to_owned();
    for _ in 0..1200 {
        let at = position(game, "Player");
        let way = Vec3::new(x - at.x, 0.0, z - at.z);
        if way.length() < 0.1 {
            break;
        }
        let way = way.normalize();
        stick(game, way.x, way.z);
        noted(game, sums, 1);
        if game.outcome() != Outcome::Playing || game.level_name() != level {
            break;
        }
    }
    stick(game, 0.0, 0.0);
}

/// Leans against whatever is there.
fn push_north(game: &mut Game, steps: usize, sums: &mut Vec<u64>) {
    stick(game, 0.0, -1.0);
    noted(game, sums, steps);
    stick(game, 0.0, 0.0);
}

fn pickups(game: &Game) -> Vec<String> {
    let world = game.world();
    let keys = world.find_by_tag("pickup").into_iter();
    keys.filter_map(|id| world.name(id)).collect()
}

fn play_to_the_win() -> (Game, Vec<u64>) {
    let mut game = new_game();
    let mut sums = Vec::new();
    let s = &mut sums;
    // Without the key the door stays shut.
    walk(&mut game, 0.0, -2.0, s);
    push_north(&mut game, 40, s);
    let shut = position(&game, "Door");
    let hint = game
        .world()
        .screen()
        .text("hint")
        .expect("the door explains itself");
    assert!(hint.text.contains("locked"));
    noted(&mut game, s, 10);
    assert_eq!(position(&game, "Door"), shut);
    // The wall and the door hold the player back.
    assert!(
        position(&game, "Player").z > -3.45,
        "{:?}",
        position(&game, "Player")
    );

    walk(&mut game, -9.0, 2.0, s);
    assert_eq!(pickups(&game), [""; 0]);
    walk(&mut game, 0.0, -2.0, s);
    push_north(&mut game, 40, s);
    noted(&mut game, s, 80);
    assert!((position(&game, "Door").y - shut.y - 3.0).abs() < 1e-4);
    walk(&mut game, 0.0, -10.0, s);

    assert_eq!(game.level_name(), "vault");
    walk(&mut game, 9.0, 9.0, s);
    assert_eq!(pickups(&game), ["Red key"]);
    walk(&mut game, -9.0, 9.0, s);
    walk(&mut game, -9.0, 2.0, s);
    walk(&mut game, 0.0, -2.0, s);
    push_north(&mut game, 40, s);
    noted(&mut game, s, 80);
    walk(&mut game, 0.0, -10.0, s);
    (game, sums)
}

#[test]
fn the_player_can_leave() {
    let mut game = new_game();
    step(&mut game);
    assert!(!game.wants_to_quit());
    // Pressed and let go between two frames, on a slow computer.
    game.event(&key(0x1B, true));
    game.event(&key(0x1B, false));
    game.frame(4.0 * game_runtime::world::STEP).unwrap();
    assert!(game.wants_to_quit());
}

#[test]
fn a_careful_player_wins_and_the_same_input_plays_the_same_game() {
    let (game, sums) = play_to_the_win();
    let Outcome::Won(message) = game.outcome() else {
        panic!("{:?} in {}", game.outcome(), game.level_name());
    };
    assert!(message.starts_with("You escaped with "), "{message}");
    assert_eq!(game.world().saved("wins"), Some(&ScriptValue::Number(1.0)));

    let (_, again) = play_to_the_win();
    assert!(sums.len() > 1_000);
    let first = sums.iter().zip(&again).position(|(a, b)| a != b);
    assert_eq!(
        (first, sums.len()),
        (None, again.len()),
        "the first step that differs"
    );
}

#[test]
fn a_guard_catches_the_player_who_can_then_try_again() {
    let play = || {
        let mut game = new_game();
        let mut sums = Vec::new();
        walk(&mut game, 6.0, 0.0, &mut sums);
        assert_eq!(game.outcome(), Outcome::Lost("A guard caught you.".into()));
        let alarm = |command: &SoundCommand| matches!(command, SoundCommand::Start(_, voice) if voice.sound == "alarm");
        assert!(game.take_sounds().iter().any(alarm));
        assert_eq!(game.world().screen().menu().unwrap().0, "lost");

        // The player cannot walk on after that.
        let at = position(&game, "Player");
        stick(&mut game, 0.0, 1.0);
        noted(&mut game, &mut sums, 30);
        let moved = position(&game, "Player") - at;
        assert!(Vec3::new(moved.x, 0.0, moved.z).length() < 0.2, "{moved:?}");
        stick(&mut game, 0.0, 0.0);

        tap(&mut game, GamepadButton::South);
        noted(&mut game, &mut sums, 3);
        assert_eq!(game.outcome(), Outcome::Playing);
        assert_eq!(game.world().screen().menu(), None);
        assert!(position(&game, "Player").z > 8.9);
        (game, sums)
    };
    let (mut game, sums) = play();
    assert_eq!(play().1, sums);

    // The keyboard works as well as the gamepad.
    game.event(&key(0x57, true));
    wait(&mut game, 60);
    game.event(&key(0x57, false));
    let at = position(&game, "Player");
    assert!((at.z - 5.0).abs() < 0.3, "{at:?}");
}

#[test]
fn a_slow_player_runs_out_of_time() {
    let play = || {
        let mut game = new_game();
        let mut sums = Vec::new();
        // The clock starts in the first step.
        noted(&mut game, &mut sums, 39 * 60 + 1);
        assert_eq!(game.outcome(), Outcome::Playing);
        assert_eq!(game.world().screen().text("clock").unwrap().text, "1");
        noted(&mut game, &mut sums, 2 * 60);
        assert_eq!(game.outcome(), Outcome::Lost("Time is up.".into()));
        sums
    };
    assert_eq!(play(), play());
}

#[test]
fn the_frame_rate_changes_nothing_in_the_game() {
    let play = |frames_per_step: u32| {
        let mut game = new_game();
        stick(&mut game, 0.3, -0.8);
        let mut steps = 0;
        while steps < 200 {
            steps += game.frame(1.0 / 60.0 / f64::from(frames_per_step)).unwrap();
        }
        assert_eq!(game.take_faults().len(), 0);
        (steps, game.checksum(), position(&game, "Player"))
    };
    let once = play(1);
    assert!(once.2.z < 0.0, "{once:?}");
    assert_eq!(play(3), once);
    assert_eq!(play(7), once);
}
