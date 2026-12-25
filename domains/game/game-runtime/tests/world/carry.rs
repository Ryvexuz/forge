//! Swords in hands, crates that are picked up and thrown, riders and what lies on carts, in whole
//! games.

use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Project, STEP, Saves};
use game_script::{CarryHost as _, EntityId, GameHost as _, LimpHost as _, Ray};

use crate::limp::{FALLS, GUY, around, corners, tell};
use crate::parts::{WALKER, plates, walk};
use crate::support::{Folder, cube, key_and_door, position, start, step, wait};

const FLOOR: &str = "entity 100 \"Floor\"\n  position 0 -0.5 0\n  collider box 200 1 200 static\n";

/// The right arm of the figure as it stands: which joint, and where.
const ARM: (usize, Vec3) = (4, Vec3::new(0.29, 0.42, 0.0));

/// Does what it is told with events, and says how it goes.
pub const HANDS: &str = r#"
local function crate() return world.find("Crate") end
function on_event(name, data)
    if name == "take" then
        crate():attach_to(entity, { joint = "arm.r", position = vector.create(0, -0.4, 0) })
    elseif name == "reach" then
        crate():attach_to(entity, { joint = "arm.r", position = vector.create(0, -0.4, 0), seconds = 0.5 })
    elseif name == "keep" then crate():attach_to(entity, { joint = "arm.r", keep = true })
    elseif name == "let go" then crate():detach()
    elseif name == "throw" then
        crate():detach()
        crate().velocity = vector.create(0, 5, -10)
    elseif name == "who" then
        local carrier = crate().carrier
        print(carrier and carrier.name, crate().parent)
    elseif name == "loop" then
        crate():attach_to(entity)
        print(pcall(entity.attach_to, entity, crate()))
    elseif name == "wrong" then
        print(pcall(crate().attach_to, crate(), entity, { joint = "tail" }))
        print(pcall(entity.attach_to, entity, crate(), { joint = "arm.r" }))
        print(pcall(entity.attach_to, entity, entity))
        print(pcall(crate().attach_to, crate(), entity, { keep = true, position = vector.zero }))
        print(pcall(entity.joint_place, entity, "nose"))
        print(pcall(crate().attach_to, crate(), entity, { seconds = -1 }))
    elseif name == "gone" then entity:destroy()
    end
end
"#;

const RUNS: &str = r#"
local angle = 0
function fixed_update(dt)
    angle += 90 * dt
    entity.velocity = vector.create(3, entity.velocity.y, 0)
    entity.rotation = vector.create(0, angle, 0)
end
"#;

pub const CRATE: &str = "  collider box 0.4 0.4 0.4 dynamic 4\n";

fn write(folder: &Folder, scripts: &[(&str, &str)], body: &str) -> std::path::PathBuf {
    let model = std::fs::read(key_and_door().join("models/player.glb")).unwrap();
    folder.write("figure.glb", &model);
    folder.write("cube.glb", &cube(6));
    let mut assets = vec![
        ("figure", "figure.glb".to_owned()),
        ("cube", "cube.glb".to_owned()),
    ];
    let own = [("hands", HANDS), ("falls", FALLS), ("runs", RUNS)];
    for (name, text) in own.iter().chain(scripts) {
        folder.write(&format!("{name}.luau"), text.as_bytes());
        assets.push((*name, format!("{name}.luau")));
    }
    let assets: Vec<(&str, &str)> = assets.iter().map(|(n, p)| (*n, p.as_str())).collect();
    folder.level("carry", &assets, body)
}

fn game(name: &str, scripts: &[(&str, &str)], body: &str) -> (Folder, Game) {
    let folder = Folder::new(&format!("carry-{name}"));
    let game = start(&write(&folder, scripts, body));
    (folder, game)
}

fn id(game: &Game, name: &str) -> EntityId {
    game.world().find_by_name(name).unwrap()
}

fn said(game: &mut Game) -> Vec<String> {
    let log = game.world_mut().take_log().into_iter();
    let text = |(_, line): (_, String)| line.split_once(": ").map(|(_, text)| text.to_owned());
    log.filter_map(text).collect()
}

fn person(number: u32, name: &str, at: &str, script: &str) -> String {
    format!("entity {number} \"{name}\"\n  position {at}\n{GUY}  script {script}\n")
}

fn crate_at(at: &str) -> String {
    format!("entity 2 \"Crate\"\n  position {at}\n{CRATE}")
}

/// A point in the space of the right arm, where the picture has it.
pub fn at_arm(game: &Game, who: EntityId, point: Vec3) -> Vec3 {
    let picture = game.picture();
    let shown = picture.models.iter().find(|m| m.entity == who).unwrap();
    let apply = |rows: &[[f32; 4]; 3], v: Vec3| {
        let row = |r: &[f32; 4]| r[0] * v.x + r[1] * v.y + r[2] * v.z + r[3];
        Vec3::new(row(&rows[0]), row(&rows[1]), row(&rows[2]))
    };
    let arm = &shown.pose.as_ref().unwrap().joints[ARM.0];
    apply(&shown.place, apply(arm, ARM.1 + point))
}

/// Where the model of an entity is in the picture.
pub fn drawn(game: &Game, who: EntityId) -> Vec3 {
    let picture = game.picture();
    let shown = picture.models.iter().find(|m| m.entity == who).unwrap();
    let rows = shown.place;
    Vec3::new(rows[0][3], rows[1][3], rows[2][3])
}

#[track_caller]
pub fn near(a: Vec3, b: Vec3, most: f32) {
    assert!((a - b).length() < most, "{a:?} is not {b:?}");
}

#[test]
fn a_sword_is_in_the_hand_in_every_picture() {
    let sword = "entity 2 \"Sword\"\n  parent 1\n  parent-joint \"arm.r\"\n  \
                 position 0.1 -0.4 0.2\n  model cube\n";
    let body = format!("{FLOOR}{}{sword}", person(1, "Guy", "0 0.9 0", "runs"));
    let body = body.replace("\"idle\"", "\"walk\"");
    let (_folder, mut game) = game("sword", &[], &body);
    let (guy, sword) = (id(&game, "Guy"), id(&game, "Sword"));
    let (mut swing, mut jump, mut before) = ((f32::MAX, f32::MIN), 0.0_f32, None);
    // Pictures that fall anywhere between the steps, at 97 frames per second.
    for _ in 0..200 {
        game.frame(1.0 / 97.0).unwrap();
        assert!(game.take_faults().is_empty());
        let there = drawn(&game, sword);
        near(there, at_arm(&game, guy, Vec3::new(0.1, -0.4, 0.2)), 1e-3);
        jump = jump.max(before.map_or(0.0, |b: Vec3| (there - b).length()));
        before = Some(there);
        let at = game.world().transform(guy).unwrap();
        let local = at
            .rotation
            .conjugate()
            .rotate_vec(there - drawn(&game, guy));
        swing = (swing.0.min(local.z), swing.1.max(local.z));
    }
    assert!(swing.1 - swing.0 > 0.15, "the arm swings it: {swing:?}");
    assert!(jump < 0.12, "it jumps by {jump} m");
}

#[test]
fn a_crate_is_picked_up_carried_and_thrown() {
    let body = format!(
        "{FLOOR}{}{}",
        person(1, "Guy", "0 0.9 0", "hands"),
        crate_at("0 0.2 -1.5")
    );
    let run = || {
        let (_folder, mut game) = game("crate", &[], &body);
        wait(&mut game, 30);
        tell(&mut game, "Guy", "take");
        step(&mut game);
        let guy = id(&game, "Guy");
        let hand = Vec3::new(0.29, 0.9 + 0.42 - 0.4, 0.0);
        near(position(&game, "Crate"), hand, 0.05);
        // It weighs nothing in the hand, pushes nobody and is not in the way.
        wait(&mut game, 60);
        near(position(&game, "Crate"), hand, 0.05);
        near(position(&game, "Guy"), Vec3::new(0.0, 0.9, 0.0), 0.02);
        tell(&mut game, "Guy", "who");
        step(&mut game);
        assert_eq!(said(&mut game), ["Guy nil"]);
        let ray = |game: &Game, ignore| {
            let hit = game.world().raycast(Ray {
                origin: Vec3::new(0.29, 0.92, 5.0),
                direction: Vec3::Z * -1.0,
                max_distance: 10.0,
                ignore,
            });
            hit.map(|hit| hit.entity)
        };
        assert_eq!(ray(&game, Some(guy)), None);

        tell(&mut game, "Guy", "throw");
        let mut top = 0.0_f32;
        for _ in 0..180 {
            step(&mut game);
            top = top.max(position(&game, "Crate").y);
        }
        let at = position(&game, "Crate");
        assert!(top > 1.8 && at.z < -5.0, "it flies: {top} {at:?}");
        assert!((at.y - 0.2).abs() < 0.02, "it lies: {at:?}");
        tell(&mut game, "Guy", "who");
        step(&mut game);
        assert_eq!(said(&mut game), ["nil nil"]);
        game.checksum()
    };
    assert_eq!(run(), run());
}

#[test]
fn what_is_picked_up_can_take_its_time() {
    let folder = Folder::new("carry-reach");
    let body = plates(
        "parts 16 reach 48\n  remember",
        &format!(
            "{}entity 12 \"Crate\"\n  position 25 0.2 10\n{CRATE}",
            // The hand moves away meanwhile.
            person(11, "Guy", "24 0.9 13", "hands").replace("\"idle\"", "\"walk\""),
        ),
    );
    let level = write(&folder, &[("walker", WALKER)], &body);
    let data = folder.0.join("data");
    let play = || {
        let options = GameOptions {
            saves: Saves::open(&data, "one").unwrap(),
            ..GameOptions::default()
        };
        let mut game = Game::new(Project::open(&level).unwrap(), options).unwrap();
        step(&mut game);
        game
    };
    let mut game = play();
    wait(&mut game, 30);
    let start = position(&game, "Crate");
    tell(&mut game, "Guy", "reach");
    let hand = |game: &Game| {
        let hand = game.world().joint_place(id(game, "Guy"), "arm.r").unwrap();
        hand.translation + hand.rotation.rotate_vec(Vec3::new(0.0, -0.4, 0.0))
    };
    let whole = (hand(&game) - start).length();
    let (mut before, mut leap) = (start, 0.0_f32);
    for n in 0..45 {
        step(&mut game);
        let at = position(&game, "Crate");
        leap = leap.max((at - before).length());
        before = at;
        let far = (at - hand(&game)).length();
        if n == 14 {
            assert!((0.3..0.7).contains(&(far / whole)), "{far} of {whole}");
            game.save().unwrap();
        }
        if n >= 32 {
            assert!(far < 2e-3, "it is there: {far}");
        }
    }
    assert!(leap < 0.25, "it leaps {leap} m");
    drop(game);
    // A saved game has it in the hand.
    let mut game = play();
    wait(&mut game, 5);
    near(position(&game, "Crate"), hand(&game), 2e-3);
}

#[test]
fn what_is_let_go_flies_on_as_it_was_carried() {
    let both = "function start() world.find('Crate'):attach_to(entity, { joint = 'arm.r', \
                position = vector.create(1.5, 0.5, 0) }) end\nfunction on_event() \
                world.find('Crate'):detach() end\n";
    let runs = format!("{RUNS}{both}");
    let body = format!(
        "{FLOOR}{}{}",
        person(1, "Guy", "0 0.9 0", "both"),
        crate_at("0 0.2 -5")
    );
    let (_folder, mut game) = game("pace", &[("both", &runs)], &body);
    wait(&mut game, 30);
    let crate_ = id(&game, "Crate");
    let a = position(&game, "Crate");
    step(&mut game);
    let b = position(&game, "Crate");
    let carried = (b - a) * (1.0 / STEP as f32);
    // Three metres per second, and a quarter turn per second at the end of an arm.
    assert!(carried.length() > 1.0, "{carried:?}");
    let told = game.world().velocity(crate_).unwrap();
    // It turns a little from step to step.
    near(told, carried, 0.15);
    // Scripts let go of it at the end of a step.
    tell(&mut game, "Guy", "now");
    step(&mut game);
    let b = position(&game, "Crate");
    step(&mut game);
    let c = position(&game, "Crate");
    near((c - b) * (1.0 / STEP as f32), carried, 0.5);
}

#[test]
fn it_stays_where_it_is_with_keep_and_falls_when_who_has_it_goes() {
    let body = format!(
        "{FLOOR}{}{}",
        person(1, "Guy", "0 0.9 0", "hands"),
        crate_at("0 0.2 -1.5")
    );
    let (_folder, mut game) = game("keep", &[], &body);
    wait(&mut game, 30);
    let before = position(&game, "Crate");
    tell(&mut game, "Guy", "keep");
    step(&mut game);
    near(position(&game, "Crate"), before, 0.01);
    // It is carried from there on.
    let guy = id(&game, "Guy");
    let mut there = game.world().transform(guy).unwrap();
    there.translation = Vec3::new(3.0, 2.5, 0.0);
    game.world_mut().set_transform(guy, there).unwrap();
    near(
        position(&game, "Crate"),
        before + Vec3::new(3.0, 1.6, 0.0),
        0.05,
    );
    tell(&mut game, "Guy", "gone");
    wait(&mut game, 90);
    assert_eq!(game.world().find_by_name("Guy"), None);
    let at = position(&game, "Crate");
    assert!(
        (at.y - 0.2).abs() < 0.02 && (at.x - 3.0).abs() < 0.3,
        "{at:?}"
    );
}

#[test]
fn what_cannot_be_carried_is_said_plainly() {
    let body = format!(
        "{FLOOR}{}{}",
        person(1, "Guy", "0 0.9 0", "hands"),
        crate_at("0 0.2 -1.5")
    );
    let (folder, mut game) = game("wrong", &[], &body);
    tell(&mut game, "Guy", "wrong");
    step(&mut game);
    let lines = said(&mut game);
    let expected = [
        "model `figure`: there is no joint `tail`, only `hips`",
        "`Crate` has no model with joints",
        "`Guy` carries it already",
        "with `keep` it stays where it is",
        "there is no joint `nose`",
        "`seconds` cannot be less than 0",
    ];
    assert_eq!(lines.len(), expected.len(), "{lines:?}");
    for (line, expected) in lines.iter().zip(expected) {
        assert!(
            line.starts_with("false") && line.contains(expected),
            "{line}"
        );
    }
    tell(&mut game, "Guy", "loop");
    step(&mut game);
    let line = said(&mut game).remove(0);
    assert!(line.contains("`Guy` carries it already"), "{line}");

    // A level says the same before it begins.
    let sword =
        "entity 2 \"Sword\"\n  parent 1\n  parent-joint \"arm.x\"\n  model cube\n".to_owned();
    let body = format!("{FLOOR}{}{sword}", person(1, "Guy", "0 0.9 0", "falls"));
    let level = write(&folder, &[], &body);
    let error = Project::open(&level)
        .and_then(|project| Game::new(project, GameOptions::default()))
        .err()
        .unwrap();
    assert!(error.contains("there is no joint `arm.x`"), "{error}");
}

#[test]
fn who_falls_down_keeps_what_they_hold() {
    let sword = "entity 2 \"Sword\"\n  parent 1\n  parent-joint \"arm.r\"\n  \
                 position 0 -0.4 0\n  model cube\n";
    let body = format!("{FLOOR}{}{sword}", person(1, "Guy", "0 0.9 0", "falls"));
    let (_folder, mut game) = game("limp", &[], &body);
    wait(&mut game, 30);
    let (guy, sword) = (id(&game, "Guy"), id(&game, "Sword"));
    tell(&mut game, "Guy", "shot");
    for _ in 0..180 {
        step(&mut game);
        near(
            drawn(&game, sword),
            at_arm(&game, guy, Vec3::new(0.0, -0.4, 0.0)),
            2e-3,
        );
    }
    assert!(game.world().is_limp(guy) && around(&corners(&game, guy)).1.y < 0.75);
    assert!(position(&game, "Sword").y < 0.8);
    tell(&mut game, "Guy", "up");
    wait(&mut game, 90);
    near(
        drawn(&game, sword),
        at_arm(&game, guy, Vec3::new(0.0, -0.4, 0.0)),
        2e-3,
    );
    assert!(position(&game, "Sword").y > 0.8);
}

#[test]
fn a_rider_goes_along_and_walks_away_afterwards() {
    let rides = r#"
        local riding = false
        function on_event(name)
            riding = name == "on"
            if riding then entity:attach_to(world.find("Horse"), { position = vector.create(0, 1.9, 0) })
            else entity:detach() end
        end
        function fixed_update()
            if not riding then entity.velocity = vector.create(0, entity.velocity.y, 2) end
        end
    "#;
    let trots = "function fixed_update(dt) entity.position = entity.position + vector.create(4 * dt, 0, 0) end";
    let body = format!(
        "{FLOOR}{}entity 3 \"Horse\"\n  position 0 0.5 -5\n  collider box 2 1 0.6 kinematic\n  script trots\n",
        person(1, "Rider", "0 0.9 0", "rides"),
    );
    let (_folder, mut game) = game("rider", &[("rides", rides), ("trots", trots)], &body);
    wait(&mut game, 10);
    tell(&mut game, "Rider", "on");
    wait(&mut game, 2);
    let on = |game: &Game| position(game, "Rider") - position(game, "Horse");
    for _ in 0..60 {
        step(&mut game);
        near(on(&game), Vec3::new(0.0, 1.9, 0.0), 1e-3);
    }
    let left = position(&game, "Rider");
    tell(&mut game, "Rider", "off");
    wait(&mut game, 90);
    let at = position(&game, "Rider");
    assert!((at.y - 0.9).abs() < 0.03, "back on the ground: {at:?}");
    assert!(at.z > left.z + 2.0, "and walks: {left:?} {at:?}");
}

#[test]
fn what_is_carried_is_so_in_the_saved_game_and_after_a_sleep() {
    let folder = Folder::new("carry-saved");
    let body = plates(
        "parts 16 reach 48\n  remember",
        &format!(
            "{}entity 12 \"Crate\"\n  position 25 0.2 10\n{CRATE}",
            person(11, "Guy", "24 0.9 13", "hands"),
        ),
    );
    let level = write(&folder, &[("walker", WALKER)], &body);
    let data = folder.0.join("data");
    let play = || {
        let options = GameOptions {
            saves: Saves::open(&data, "one").unwrap(),
            ..GameOptions::default()
        };
        let mut game = Game::new(Project::open(&level).unwrap(), options).unwrap();
        step(&mut game);
        game
    };
    let mut game = play();
    wait(&mut game, 30);
    tell(&mut game, "Guy", "take");
    wait(&mut game, 5);
    let held = |game: &Game| {
        let (guy, crate_) = (id(game, "Guy"), id(game, "Crate"));
        assert_eq!(game.world().carrier(crate_), Some(guy));
        let hand = game.world().joint_place(guy, "arm.r").unwrap();
        let there = hand.translation + hand.rotation.rotate_vec(Vec3::new(0.0, -0.4, 0.0));
        near(position(game, "Crate"), there, 2e-3);
    };
    held(&game);
    walk(&mut game, 400.0);
    assert_eq!(game.world().find_by_name("Guy"), None);
    assert_eq!(game.world().find_by_name("Crate"), None);
    walk(&mut game, -390.0);
    held(&game);
    game.save().unwrap();
    drop(game);

    let mut game = play();
    held(&game);
    tell(&mut game, "Guy", "let go");
    wait(&mut game, 90);
    let at = position(&game, "Crate");
    assert!((at.y - 0.2).abs() < 0.02, "{at:?}");
    game.save().unwrap();
    drop(game);
    let game = play();
    assert_eq!(game.world().carrier(id(&game, "Crate")), None);
    near(position(&game, "Crate"), at, 0.01);
}

#[test]
fn a_carried_thing_leaves_the_part_it_came_from() {
    let takes = format!(
        "{WALKER}function on_event(name) if name == 'take' then \
         world.find('Crate'):attach_to(entity, {{ position = vector.create(0.8, 1, 0) }}) else \
         world.find('Crate'):detach() end end\n"
    );
    let folder = Folder::new("carry-away");
    let body = plates(
        "parts 16 reach 48",
        &format!("entity 12 \"Crate\"\n  position 10 0.2 10\n{CRATE}"),
    );
    let level = write(&folder, &[("walker", &takes)], &body);
    let mut game = start(&level);
    wait(&mut game, 10);
    tell(&mut game, "Walker", "take");
    step(&mut game);
    walk(&mut game, 400.0);
    let there = position(&game, "Walker") + Vec3::new(0.8, 1.0, 0.0);
    near(position(&game, "Crate"), there, 0.01);
    tell(&mut game, "Walker", "let go");
    wait(&mut game, 60);
    let lies = position(&game, "Crate");
    assert!((lies.y - 0.2).abs() < 0.02, "{lies:?}");
    walk(&mut game, -300.0);
    assert_eq!(game.world().find_by_name("Crate"), None);
    walk(&mut game, 290.0);
    near(position(&game, "Crate"), lies, 0.02);
}

#[test]
fn a_crate_that_was_carried_breaks_when_it_falls_from_high_up() {
    let holds = "function start() world.find('Crate'):attach_to(entity) end\n\
                 function on_event() world.find('Crate'):detach() end\n";
    let body = format!(
        "{FLOOR}entity 1 \"Crane\"\n  position 0 8 0\n  script holds\n\
         entity 2 \"Crate\"\n  position 0 0.5 0\n  model cube\n  \
         collider box 1 1 1 dynamic 40\n  breakable chunks 20 strength 1500\n"
    );
    let (_folder, mut game) = game("breaks", &[("holds", holds)], &body);
    wait(&mut game, 60);
    near(position(&game, "Crate"), Vec3::new(0.0, 8.0, 0.0), 1e-3);
    let whole = |game: &Game| {
        let picture = game.picture();
        let shown = picture.models.iter().find(|m| m.entity == 2).unwrap();
        shown.pose.is_none()
    };
    assert!(whole(&game));
    tell(&mut game, "Crane", "now");
    wait(&mut game, 120);
    assert!(!whole(&game), "it lies in pieces");
    assert!(position(&game, "Crate").y < 1.5);
}
