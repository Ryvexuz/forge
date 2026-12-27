//! Heads that look at somebody, hands on weapons and handles, in whole games.

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Project, STEP, Saves};
use game_script::{CarryHost as _, EntityId, GameHost as _, LimpHost as _};

use crate::carry::{drawn, near};
use crate::limp::tell;
use crate::support::{Folder, cube, glb, start, step, wait};

const FRONT: Vec3 = Vec3::new(0.0, 0.0, -1.0);

/// Somebody with a neck and with arms that bend, 1.65 m high up to the head, who looks along -z and
/// whose origin is between the feet. The clip `sway` swings the chest to both sides.
pub fn figure() -> Vec<u8> {
    let turn = |angle: f32| [0.0, 0.0, (angle * 0.5).sin(), (angle * 0.5).cos()];
    let times: Vec<f32> = (0..5).map(|i| i as f32 * 0.25).collect();
    let turns = [0.0, 0.35, 0.0, -0.35, 0.0].map(turn).concat();
    let triangle = [0.0, 0.0, 0.0, 0.02, 0.0, 0.0, 0.0, 0.02, 0.0_f32];
    let numbers = [times, turns, triangle.to_vec()].concat();
    let data: Vec<u8> = numbers.iter().flat_map(|v| v.to_le_bytes()).collect();
    let node = |name: &str, [x, y, z]: [f32; 3], children: &[usize]| {
        let children = match children {
            [] => String::new(),
            _ => format!(r#","children":{children:?}"#),
        };
        format!(r#"{{"name":"{name}","translation":[{x},{y},{z}],"mesh":0{children}}}"#)
    };
    let nodes = [
        node("hips", [0.0, 1.0, 0.0], &[1]),
        node("chest", [0.0, 0.3, 0.0], &[2, 4, 7]),
        node("neck", [0.0, 0.25, 0.0], &[3]),
        node("head", [0.0, 0.1, 0.0], &[]),
        node("upper.r", [0.2, 0.2, 0.0], &[5]),
        node("lower.r", [0.04, -0.3, 0.0], &[6]),
        node("hand.r", [0.0, -0.26, -0.06], &[]),
        node("upper.l", [-0.2, 0.2, 0.0], &[8]),
        node("lower.l", [-0.04, -0.3, 0.0], &[9]),
        node("hand.l", [0.0, -0.26, -0.06], &[]),
    ];
    let json = format!(
        r#"{{"asset":{{"version":"2.0"}},"scene":0,"scenes":[{{"nodes":[0]}}],
        "buffers":[{{"byteLength":{}}}],
        "bufferViews":[{{"buffer":0,"byteLength":20}},
            {{"buffer":0,"byteOffset":20,"byteLength":80}},
            {{"buffer":0,"byteOffset":100,"byteLength":36}}],
        "accessors":[{{"bufferView":0,"componentType":5126,"count":5,"type":"SCALAR"}},
            {{"bufferView":1,"componentType":5126,"count":5,"type":"VEC4"}},
            {{"bufferView":2,"componentType":5126,"count":3,"type":"VEC3"}}],
        "meshes":[{{"primitives":[{{"attributes":{{"POSITION":2}}}}]}}],
        "nodes":[{}],
        "animations":[{{"name":"sway","samplers":[{{"input":0,"output":1}}],
            "channels":[{{"sampler":0,"target":{{"node":1,"path":"rotation"}}}}]}}]}}"#,
        data.len(),
        nodes.join(",")
    );
    glb(&json, &data)
}

/// Does what it is told with events, and says how it goes.
pub const AIMS: &str = r#"
local neck = { "neck", "head" }
function on_event(name, data)
    if name == "look" then entity:aim(neck, world.find("Bird"))
    elseif name == "look there" then entity:aim(neck, world.find("Bird").position)
    elseif name == "aim" then
        entity:aim({ "chest", "upper.r" }, world.find("Bird"),
            { front = vector.create(0, -1, 0), limit = 180, seconds = 0 })
    elseif name == "look away" then entity:aim("head", nil)
    elseif name == "hold" then
        world.find("Sword"):attach_to(entity, { joint = "hand.r" })
        entity:reach("hand.l", world.find("Sword"), { position = vector.create(-0.3, 0.2, -0.15) })
    elseif name == "handle" then
        entity:reach("hand.l", world.find("Handle"), { rotation = vector.create(90, 0, 0), seconds = 0.5 })
    elseif name == "other handle" then
        entity:reach("hand.l", world.find("Other"), { rotation = vector.create(90, 0, 0), seconds = 0.5 })
    elseif name == "let go" then entity:reach("hand.l", nil)
    elseif name == "drop" then entity:go_limp()
    elseif name == "up" then entity:get_up(0.3)
    elseif name == "wrong" then
        local function try(...) print(select(2, pcall(...))) end
        local bird = world.find("Bird")
        try(entity.aim, entity, "nose", bird)
        try(entity.aim, entity, { "head", "neck" }, bird)
        try(entity.aim, entity, {}, bird)
        try(entity.aim, entity, "head", "Bird")
        try(entity.aim, entity, "head", bird, { limit = 200 })
        try(entity.aim, entity, "head", bird.position, { joint = "beak" })
        try(entity.aim, entity, "head", bird, { joint = "beak" })
        try(entity.reach, entity, "chest", bird)
        try(entity.reach, entity, "hand.l", bird, { limit = 3 })
        try(entity.reach, entity, "hand.l", bird, { seconds = -1 })
        try(bird.reach, bird, "hand.l", entity)
        entity:reach("hand.l", nil)
    end
end
"#;

const TURNS: &str = r#"
local angle = 0
function fixed_update(dt)
    angle += 60 * dt
    entity.rotation = vector.create(0, angle, 0)
    entity.position += vector.create(1.5 * dt, 0, 0)
end
"#;

fn write(folder: &Folder, body: &str) -> std::path::PathBuf {
    folder.write("figure.glb", &figure());
    folder.write("cube.glb", &cube(6));
    folder.write("aims.luau", AIMS.as_bytes());
    folder.write("turns.luau", TURNS.as_bytes());
    let assets = [
        ("figure", "figure.glb"),
        ("cube", "cube.glb"),
        ("aims", "aims.luau"),
        ("turns", "turns.luau"),
    ];
    folder.level("aim", &assets, body)
}

fn game(name: &str, body: &str) -> (Folder, Game) {
    let folder = Folder::new(&format!("aim-{name}"));
    let game = start(&write(&folder, body));
    (folder, game)
}

fn body(rest: &str) -> String {
    format!(
        "entity 1 \"Guy\"\n  model figure animation \"sway\"\n  script aims\n\
         entity 2 \"Bird\"\n  position 3 2.5 -4\n  model cube\n{rest}"
    )
}

fn joint(game: &Game, joint: &str) -> Transform {
    game.world().joint_place(1, joint).unwrap()
}

/// A point in the space of a joint, where the picture has it. The joints count in the order of the
/// file, without the hips, which never move.
const RIGHT: usize = 5;
const LEFT: usize = 8;

fn shown(game: &Game, joint: usize, point: Vec3) -> Vec3 {
    let picture = game.picture();
    let guy = picture.models.iter().find(|m| m.entity == 1).unwrap();
    let apply = |rows: &[[f32; 4]; 3], v: Vec3| {
        let row = |r: &[f32; 4]| r[0] * v.x + r[1] * v.y + r[2] * v.z + r[3];
        Vec3::new(row(&rows[0]), row(&rows[1]), row(&rows[2]))
    };
    apply(
        &guy.place,
        apply(&guy.pose.as_ref().unwrap().joints[joint], point),
    )
}

fn way(from: Vec3, to: Vec3) -> Vec3 {
    (to - from).normalize()
}

/// How far the head looks past a place, in degrees.
fn off(game: &Game, to: Vec3) -> f32 {
    let head = joint(game, "head");
    let front = head.rotation.rotate_vec(FRONT);
    angle(front, way(head.translation, to))
}

fn angle(a: Vec3, b: Vec3) -> f32 {
    a.cross(b).length().atan2(a.dot(b)).to_degrees()
}

pub fn said(game: &mut Game) -> Vec<String> {
    let log = game.world_mut().take_log().into_iter();
    log.map(|(_, line)| line).collect()
}

fn go(game: &mut Game, id: EntityId, to: Vec3) {
    let at = game.world().transform(id).unwrap();
    let to = Transform::new(to, at.rotation, at.scale);
    game.world_mut().set_transform(id, to).unwrap();
}

#[test]
fn a_head_follows_somebody_as_far_as_it_can_turn() {
    let (_folder, mut game) = game("head", &body(""));
    wait(&mut game, 10);
    let before = off(&game, Vec3::new(3.0, 2.5, -4.0));
    assert!(before > 30.0, "{before}");
    tell(&mut game, "Guy", "look");
    // It takes its time to look there.
    let mut last = joint(&game, "head").rotation.rotate_vec(FRONT);
    let mut most = 0.0_f32;
    let mut turn = |game: &Game| {
        let now = joint(game, "head").rotation.rotate_vec(FRONT);
        most = most.max(angle(last, now));
        last = now;
        most
    };
    for _ in 0..20 {
        step(&mut game);
        turn(&game);
    }
    // The bird flies to the other side, and the chest sways all the time.
    for i in 0..180 {
        let at = Vec3::new(3.0 - i as f32 * 0.04, 2.5 + i as f32 * 0.01, -4.0);
        go(&mut game, 2, at);
        step(&mut game);
        let off = off(&game, at);
        assert!(off < 1.0, "it looks {off} degrees past it in step {i}");
        let most = turn(&game);
        assert!(most < 6.0, "the head jumps by {most} degrees");
    }
    // Behind it, it looks over the shoulder.
    go(&mut game, 2, Vec3::new(-0.3, 1.6, 5.0));
    wait(&mut game, 60);
    let front = joint(&game, "head").rotation.rotate_vec(FRONT);
    let turned = front.x.atan2(-front.z).to_degrees();
    assert!((turned + 75.0).abs() < 4.0, "{turned}");
    // On the other side it goes over the other one, by the front and not at once.
    go(&mut game, 2, Vec3::new(0.3, 1.6, 5.0));
    let mut by_the_front = false;
    let mut last = front;
    for _ in 0..60 {
        step(&mut game);
        let now = joint(&game, "head").rotation.rotate_vec(FRONT);
        by_the_front |= now.z < -0.95;
        assert!(angle(last, now) < 20.0, "{}", angle(last, now));
        last = now;
    }
    assert!(by_the_front);
    assert!(last.x > 0.9, "{last:?}");

    tell(&mut game, "Guy", "look away");
    wait(&mut game, 30);
    let front = joint(&game, "head").rotation.rotate_vec(FRONT);
    assert!(angle(front, FRONT) < 1.0, "{front:?}");
}

#[test]
fn an_arm_aims_with_what_points_in_it() {
    let (_folder, mut game) = game("arm", &body(""));
    tell(&mut game, "Guy", "aim");
    wait(&mut game, 5);
    for _ in 0..90 {
        step(&mut game);
        let arm = joint(&game, "upper.r");
        let points = arm.rotation.rotate_vec(Vec3::new(0.0, -1.0, 0.0));
        let to = way(arm.translation, Vec3::new(3.0, 2.5, -4.0));
        assert!(angle(points, to) < 0.5, "{}", angle(points, to));
    }
}

/// Both hands are on the sword in every picture, also between two steps.
#[test]
fn both_hands_hold_a_sword_while_its_owner_turns_and_sways() {
    let sword = "entity 3 \"Sword\"\n  position 5 0 0\n  model cube\n";
    // The cart turns and drives with who stands on it.
    let guy = "entity 1 \"Guy\"\n  parent 9\n";
    let start = format!(
        "entity 9 \"Cart\"\n  script turns\n{}",
        body(sword).replace("entity 1 \"Guy\"\n", guy)
    );
    let (_folder, mut game) = game("sword", &start);
    tell(&mut game, "Guy", "hold");
    wait(&mut game, 40);
    let mut far = 0.0_f32;
    for _ in 0..200 {
        game.frame(STEP * 0.37).unwrap();
        near(drawn(&game, 3), shown(&game, RIGHT, Vec3::ZERO), 1e-3);
        let left = shown(&game, LEFT, Vec3::ZERO);
        near(left, shown(&game, RIGHT, Vec3::new(-0.3, 0.2, -0.15)), 1e-3);
        far = far.max((left - game.world().transform(1).unwrap().translation).length());
    }
    assert!(far > 0.5);
}

#[test]
fn a_hand_goes_from_one_handle_to_the_next_and_comes_back() {
    let handles = "entity 3 \"Handle\"\n  position -0.3 1.3 -0.35\n\
                   entity 4 \"Other\"\n  position 0.05 1.6 -0.3\n";
    let (_folder, mut game) = game("handle", &body(handles));
    let mut last = joint(&game, "hand.l").translation;
    let mut leap = |game: &mut Game, steps: usize| {
        let mut most = 0.0_f32;
        for _ in 0..steps {
            step(game);
            let now = joint(game, "hand.l").translation;
            most = most.max((now - last).length());
            last = now;
        }
        most
    };
    for (event, to) in [
        ("handle", Vec3::new(-0.3, 1.3, -0.35)),
        ("other handle", Vec3::new(0.05, 1.6, -0.3)),
        ("handle", Vec3::new(-0.3, 1.3, -0.35)),
    ] {
        tell(&mut game, "Guy", event);
        let most = leap(&mut game, 32);
        assert!(most < 0.05, "it leaps by {most} m on the way to {event}");
        for _ in 0..30 {
            step(&mut game);
            let hand = joint(&game, "hand.l");
            near(hand.translation, to, 1e-3);
            // Turned like the handle, and by 90 degrees about x more.
            near(hand.rotation.rotate_vec(Vec3::Y), Vec3::Z, 2e-3);
        }
        leap(&mut game, 1);
    }
    tell(&mut game, "Guy", "let go");
    let most = leap(&mut game, 32);
    assert!(most < 0.05, "it leaps by {most} m when it lets go");
    let chest = joint(&game, "chest");
    let usual = Vec3::new(-0.24, 0.2 - 0.3 - 0.26, -0.06);
    let usual = chest.translation + chest.rotation.rotate_vec(usual);
    near(joint(&game, "hand.l").translation, usual, 1e-3);
}

#[test]
fn a_goal_that_is_gone_lets_go_and_who_lies_does_not_look() {
    let handle = "entity 3 \"Handle\"\n  position -0.3 1.3 -0.35\n\
                  entity 100 \"Floor\"\n  position 0 -0.5 0\n  collider box 50 1 50 static\n";
    let walks = "script aims\n  collider capsule 0.3 1.7 character 70 offset 0 0.85 0\n";
    let body = body(handle).replace("script aims\n", walks);
    let (_folder, mut game) = game("gone", &body);
    tell(&mut game, "Guy", "handle");
    tell(&mut game, "Guy", "look");
    wait(&mut game, 60);
    let bird = Vec3::new(3.0, 2.5, -4.0);
    assert!(off(&game, bird) < 1.0);
    game.world_mut().destroy(3);
    wait(&mut game, 40);
    let hand = joint(&game, "hand.l").translation;
    assert!(hand.y < 1.1, "{hand:?}");
    assert!(off(&game, bird) < 1.0);
    // Somebody on the ground follows nothing, and goes on with it afterwards.
    tell(&mut game, "Guy", "drop");
    wait(&mut game, 120);
    assert!(game.world().is_limp(1));
    assert!(off(&game, bird) > 5.0);
    tell(&mut game, "Guy", "up");
    wait(&mut game, 60);
    let up = game.world().transform(1).unwrap();
    let bird = up.translation + up.rotation.rotate_vec(Vec3::new(1.0, 2.0, -3.0));
    go(&mut game, 2, bird);
    wait(&mut game, 30);
    assert!(off(&game, bird) < 1.0);
    assert_eq!(said(&mut game), Vec::<String>::new());
}

#[test]
fn what_cannot_be_aimed_or_reached_is_said_plainly() {
    let (_folder, mut game) = game("wrong", &body(""));
    tell(&mut game, "Guy", "wrong");
    step(&mut game);
    let said = said(&mut game);
    let expected = [
        "there is no joint `nose`, only `chest`, `neck`",
        "the joint `neck` does not hang on `head`",
        "between 1 and 16 joints can aim together, not 0",
        "the target is an entity, a place or nil, not a string",
        "`limit` goes from 0 to 180 degrees, not 200",
        "`joint` and `position` are next to an entity",
        "`Bird` has no model with joints",
        "`chest` cannot reach for anything",
        "there is no option `limit`",
        "`seconds` cannot be less than 0",
        "`Bird` has no model with joints",
    ];
    assert_eq!(said.len(), expected.len(), "{said:#?}");
    for (line, part) in said.iter().zip(expected) {
        assert!(line.contains(part), "`{line}` does not say `{part}`");
    }
}

#[test]
fn who_looked_and_held_on_does_so_in_the_saved_game() {
    let folder = Folder::new("aim-saved");
    let handle = "entity 3 \"Handle\"\n  position -0.3 1.3 -0.35\n";
    let level = write(&folder, &format!("world\n  remember\n{}", body(handle)));
    let data = folder.0.join("data");
    let play = || {
        let options = GameOptions {
            saves: Saves::open(&data, "one").unwrap(),
            ..GameOptions::default()
        };
        Game::new(Project::open(&level).unwrap(), options).unwrap()
    };
    let mut game = play();
    step(&mut game);
    tell(&mut game, "Guy", "handle");
    tell(&mut game, "Guy", "look there");
    wait(&mut game, 60);
    game.save().unwrap();
    drop(game);

    let mut game = play();
    // It has been at it for a while.
    wait(&mut game, 2);
    let hand = joint(&game, "hand.l");
    near(hand.translation, Vec3::new(-0.3, 1.3, -0.35), 1e-3);
    near(hand.rotation.rotate_vec(Vec3::Y), Vec3::Z, 2e-3);
    let off = off(&game, Vec3::new(3.0, 2.5, -4.0));
    assert!(off < 1.0, "{off}");
}
