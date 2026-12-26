//! Hands on what people carry, by the `grip` lines of the level.

use std::path::PathBuf;

use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Project, Saves};
use game_script::{CarryHost as _, GameHost as _, LimpHost as _};

use crate::aim::{figure, said};
use crate::carry::near;
use crate::limp::tell;
use crate::support::{Folder, cube, start, wait};

/// Takes things and lets them go again.
pub const TAKES: &str = r#"
local function take(name, seconds)
    world.find(name):attach_to(entity, { joint = "chest", position = vector.create(0, 0, -0.35), seconds = seconds })
end
function on_event(name)
    if name == "take rifle" then take("Rifle", 0.3)
    elseif name == "take box" then take("Box")
    elseif name == "put away" then world.find("Box"):destroy()
    elseif name == "let go" then world.find("Rifle"):detach()
    elseif name == "wave" then entity:reach("hand.l", entity.position + vector.create(-0.3, 1.8, -0.2))
    elseif name == "in hand" then
        -- Up to where the other hand gets at it.
        world.find("Rifle"):attach_to(entity, { joint = "hand.r", position = vector.create(-0.1, 0.25, -0.1) })
    elseif name == "too far" then
        world.find("Rifle"):attach_to(entity, { joint = "hand.r", position = vector.create(1, 0, 0) })
    elseif name == "drop" then entity:go_limp()
    elseif name == "up" then entity:get_up(0.3)
    end
end
"#;

pub const RIFLE: Vec3 = Vec3::new(0.1, 0.02, 0.0);
const BOX: Vec3 = Vec3::new(0.2, -0.05, 0.05);

/// Somebody at the origin. `at` is what the lines of the rifle say about its place.
pub fn body(at: &str) -> String {
    let grips = |Vec3 { x, y, z }: Vec3| {
        format!(
            "  grip \"hand.r\" at {x} {y} {z}\n  grip \"hand.l\" at -{x} {y} {z} degrees 90 0 0\n  \
             grip \"tail\" at 0 0 0\n"
        )
    };
    format!(
        "entity 1 \"Guy\"\n  model figure animation \"sway\"\n  script takes\n  \
         collider capsule 0.3 1.7 character 70 offset 0 0.85 0\n\
         entity 3 \"Rifle\"\n{at}  model cube\n  collider box 0.2 0.2 0.2 dynamic 4\n{}\
         entity 4 \"Box\"\n  position 6 1 0\n  model cube\n{}\
         entity 100 \"Floor\"\n  position 0 -0.5 0\n  collider box 50 1 50 static\n",
        grips(RIFLE),
        grips(BOX)
    )
}

pub fn write(folder: &Folder, body: &str) -> PathBuf {
    folder.write("figure.glb", &figure());
    folder.write("cube.glb", &cube(6));
    folder.write("takes.luau", TAKES.as_bytes());
    let assets = [
        ("figure", "figure.glb"),
        ("cube", "cube.glb"),
        ("takes", "takes.luau"),
    ];
    folder.level("grips", &assets, body)
}

const FAR: &str = "  position 1.2 1 0\n";
const HANGS: &str = "  parent 1\n  parent-joint \"chest\"\n  position 0 0 -0.35\n";

/// How far both hands are from the grips of something.
pub fn off(game: &Game, thing: &str, grip: Vec3) -> [f32; 2] {
    let world = game.world();
    let id = world.find_by_name(thing).unwrap();
    let thing = world.transform(id).unwrap();
    [("hand.r", 1.0), ("hand.l", -1.0)].map(|(joint, side)| {
        let grip = Vec3::new(grip.x * side, grip.y, grip.z);
        let to = thing.translation + thing.rotation.rotate_vec(grip);
        (world.joint_place(1, joint).unwrap().translation - to).length()
    })
}

#[track_caller]
fn holds(game: &Game, thing: &str, grip: Vec3) {
    let off = off(game, thing, grip);
    assert!(off.iter().all(|off| *off < 2e-3), "{thing}: {off:?}");
}

#[track_caller]
fn is_free(game: &Game, thing: &str, grip: Vec3) {
    let off = off(game, thing, grip);
    assert!(off.iter().all(|off| *off > 0.1), "{thing}: {off:?}");
}

#[test]
fn hands_hold_what_is_taken_last_and_then_what_is_left() {
    let folder = Folder::new("grips");
    let mut game = start(&write(&folder, &body(FAR)));
    wait(&mut game, 5);
    is_free(&game, "Rifle", RIFLE);
    tell(&mut game, "Guy", "take rifle");
    wait(&mut game, 10);
    // They are on their way, like the rifle.
    assert!(off(&game, "Rifle", RIFLE)[0] > 0.02);
    wait(&mut game, 15);
    for _ in 0..60 {
        wait(&mut game, 1);
        holds(&game, "Rifle", RIFLE);
    }
    let hand = game.world().joint_place(1, "hand.l").unwrap();
    let rifle = game.world().transform(3).unwrap();
    let up = rifle.rotation.rotate_vec(Vec3::Z);
    near(hand.rotation.rotate_vec(Vec3::Y), up, 2e-3);

    tell(&mut game, "Guy", "take box");
    wait(&mut game, 30);
    holds(&game, "Box", BOX);
    tell(&mut game, "Guy", "put away");
    wait(&mut game, 30);
    holds(&game, "Rifle", RIFLE);

    // What a script says about a hand counts, also when the rifle goes.
    tell(&mut game, "Guy", "wave");
    wait(&mut game, 30);
    let guy = game.world().transform(1).unwrap().translation;
    let waving = guy + Vec3::new(-0.3, 1.8, -0.2);
    let [right, left] = off(&game, "Rifle", RIFLE);
    assert!(right < 2e-3 && left > 0.1, "{right} {left}");
    tell(&mut game, "Guy", "let go");
    wait(&mut game, 60);
    is_free(&game, "Rifle", RIFLE);
    let hand = game.world().joint_place(1, "hand.l").unwrap();
    near(hand.translation, waving, 1e-3);
}

#[test]
fn who_gets_up_holds_it_again() {
    let folder = Folder::new("grips-fall");
    let mut game = start(&write(&folder, &body(HANGS)));
    // The level begins like this.
    wait(&mut game, 1);
    holds(&game, "Rifle", RIFLE);
    tell(&mut game, "Guy", "drop");
    wait(&mut game, 120);
    assert!(game.world().is_limp(1));
    tell(&mut game, "Guy", "up");
    wait(&mut game, 60);
    assert!(!game.world().is_limp(1));
    holds(&game, "Rifle", RIFLE);
}

#[test]
fn a_hand_does_not_go_after_what_hangs_on_it() {
    let folder = Folder::new("grips-hand");
    let mut game = start(&write(&folder, &body(FAR)));
    keeps_its_hand(&mut game);
    // Also when it held it by a grip before.
    tell(&mut game, "Guy", "let go");
    wait(&mut game, 60);
    tell(&mut game, "Guy", "take rifle");
    wait(&mut game, 60);
    holds(&game, "Rifle", RIFLE);
    keeps_its_hand(&mut game);
}

#[track_caller]
fn keeps_its_hand(game: &mut Game) {
    tell(game, "Guy", "in hand");
    wait(game, 30);
    let [_, left] = off(game, "Rifle", RIFLE);
    assert!(left < 2e-3, "{left}");
    // The other hand is where its clip has it.
    let world = game.world();
    let chest = world.joint_place(1, "chest").unwrap();
    let usual = Vec3::new(0.24, 0.2 - 0.3 - 0.26, -0.06);
    let usual = chest.translation + chest.rotation.rotate_vec(usual);
    near(
        world.joint_place(1, "hand.r").unwrap().translation,
        usual,
        1e-3,
    );
}

#[test]
fn a_grip_out_of_reach_is_told_once() {
    let folder = Folder::new("grips-far");
    let mut game = start(&write(&folder, &body(FAR)));
    tell(&mut game, "Guy", "take rifle");
    wait(&mut game, 120);
    assert!(said(&mut game).is_empty());
    for _ in 0..2 {
        tell(&mut game, "Guy", "too far");
        wait(&mut game, 120);
        tell(&mut game, "Guy", "let go");
        wait(&mut game, 60);
    }
    assert_eq!(
        said(&mut game),
        ["the grip of `Rifle` for `hand.l` is out of reach of the arm"]
    );
}

#[test]
fn saved_games_know_what_hands_hold() {
    let folder = Folder::new("grips-saved");
    let body = format!("world\n  gravity 0 -9.81 0\n  remember\n{}", body(HANGS));
    let level = write(&folder, &body);
    let data = folder.0.join("data");
    let play = || {
        let options = GameOptions {
            saves: Saves::open(&data, "one").unwrap(),
            ..GameOptions::default()
        };
        let mut game = Game::new(Project::open(&level).unwrap(), options).unwrap();
        wait(&mut game, 2);
        game
    };
    let mut game = play();
    tell(&mut game, "Guy", "let go");
    wait(&mut game, 60);
    game.save().unwrap();
    drop(game);
    // They do not go back to what they had at the beginning.
    let mut game = play();
    is_free(&game, "Rifle", RIFLE);
    tell(&mut game, "Guy", "take rifle");
    wait(&mut game, 30);
    game.save().unwrap();
    drop(game);
    let mut game = play();
    holds(&game, "Rifle", RIFLE);
    tell(&mut game, "Guy", "let go");
    wait(&mut game, 60);
    is_free(&game, "Rifle", RIFLE);
}
