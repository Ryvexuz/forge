//! Things that hang on each other, move, appear and go, under real physics.

use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_runtime::world::{Game, STEP, SoundCommand};
use game_script::{GameHost as _, ScriptValue};

use crate::support::{Folder, position, start, step, wait};

const FLOOR: &str = "entity 100 \"Floor\"\n  position 0 -0.5 0\n  collider box 40 1 40 static\n";

fn game(name: &str, scripts: &[(&str, &str)], body: &str) -> (Folder, Game) {
    let folder = Folder::new(name);
    let mut assets = Vec::new();
    for (name, text) in scripts {
        folder.write(&format!("{name}.luau"), text.as_bytes());
        assets.push((*name, format!("{name}.luau")));
    }
    let assets: Vec<(&str, &str)> = assets.iter().map(|(n, p)| (*n, p.as_str())).collect();
    let level = folder.level(name, &assets, body);
    let game = start(&level);
    (folder, game)
}

/// Moves in steps, and frames turn it, scale it and shake it.
#[test]
fn what_frames_change_does_not_stop_what_steps_move() {
    let runner = r#"
        function fixed_update(dt) entity.position += vector.create(2 * dt, 0, 0) end
        function frame_update(dt)
            entity.rotation = vector.create(0, entity.rotation.y + 90 * dt, 0)
            entity.scale = vector.one * (1 + dt)
        end
    "#;
    let walker = r#"
        function fixed_update() entity.velocity = vector.create(2, entity.velocity.y, 0) end
        function frame_update() entity:look_at(entity.position + vector.create(0, 0, 1)) end
    "#;
    let body = format!(
        "{FLOOR}\
         entity 1 \"Runner\"\n  position 0 3 0\n  script runner\n\
         entity 2 \"Walker\"\n  position 0 0.92 5\n  collider capsule 0.4 1.8 character 70\n  \
         script walker\n"
    );
    let scripts = [("runner", runner), ("walker", walker)];
    for frames in [1_u32, 3] {
        let (_folder, mut game) = game("frames-move", &scripts, &body);
        let mut steps = 0;
        while steps < 60 {
            steps += game.frame(STEP / f64::from(frames)).unwrap();
            assert!(game.take_faults().is_empty());
        }
        let runner = position(&game, "Runner");
        assert!((runner.x - 2.0).abs() < 1e-3, "{frames} frames: {runner:?}");
        assert!((position(&game, "Walker").x - 2.0).abs() < 0.1);
        let world = game.world();
        let turn = world.entities().get(1).unwrap().world().rotation;
        // A quarter turn in a second, however many frames there were.
        let quarter = Quat::from_axis_angle(Vec3::Y, std::f32::consts::FRAC_PI_2);
        assert!(turn.dot(quarter).abs() > 0.999, "{frames} frames: {turn:?}");
        let ahead = world.entities().get(2).unwrap().world().rotation;
        assert!((ahead.rotate_vec(Vec3::Z) + Vec3::Z).length() < 1e-3);
    }
}

#[test]
fn a_platform_carries_what_stands_on_it_and_what_belongs_to_it() {
    let lift = "function start() entity.velocity = vector.create(1, 0, 0) end";
    let body = format!(
        "{FLOOR}\
         entity 1 \"Lift\"\n  position 0 0.5 0\n  collider box 4 1 4 kinematic\n  script lift\n\
         entity 2 \"Lamp\"\n  parent 1\n  position 1 2 0\n  light point 5\n\
         entity 3 \"Gate\"\n  parent 1\n  position -1 1.5 0\n  collider box 0.2 2 1 kinematic\n\
         entity 4 \"Rider\"\n  position 1 1.92 1\n  collider capsule 0.4 1.8 character 70\n\
         entity 5 \"Crate\"\n  position 1 1.51 -1\n  collider box 1 1 1 dynamic 10 friction 1\n"
    );
    let (_folder, mut game) = game("lift", &[("lift", lift)], &body);
    // The rider starts 2 cm above the lift and has landed after that.
    let ahead = |game: &Game| position(game, "Rider").x - position(game, "Lift").x;
    wait(&mut game, 20);
    let landed = ahead(&game);
    for _ in 20..121 {
        step(&mut game);
        let now = ahead(&game);
        assert!((now - landed).abs() < 1e-3, "{now} and {landed}");
    }
    let moved = position(&game, "Lift").x;
    assert!((1.9..=2.05).contains(&moved), "{moved}");
    let expect = |name: &str, from: f32, slack: f32| {
        let at = position(&game, name).x;
        assert!(
            (at - from - moved).abs() < slack,
            "{name} is at {at}, the lift at {moved}"
        );
    };
    expect("Lamp", 1.0, 1e-4);
    expect("Gate", -1.0, 1e-3);
    // Until it lands, the lift moves away below it for two or three steps.
    expect("Rider", 1.0, 0.055);
    expect("Crate", 1.0, 0.15);
}

#[test]
fn turning_a_thing_does_not_stop_it() {
    let walker = "local settings = parameters({ turn = true })\n\
                  function start() entity.velocity = vector.create(0, 0, -2) end\n\
                  function fixed_update(_dt)\n\
                    if settings.turn then\n\
                      entity:look_at(entity.position + vector.create(1, 0, 0))\n\
                    end\n\
                  end";
    let thing = |id, name: &str, x: f32, kind: &str, turn: bool| {
        format!(
            "entity {id} \"{name}\"\n  position {x} 0.92 0\n  collider capsule 0.4 1.8 {kind}\n  \
             script walker\n  param turn bool {turn}\n"
        )
    };
    let body = FLOOR.to_owned()
        + &thing(1, "Guard", 0.0, "kinematic", true)
        + &thing(2, "Hero", 5.0, "character 70", true)
        + &thing(3, "Straight guard", -5.0, "kinematic", false)
        + &thing(4, "Straight hero", 10.0, "character 70", false);
    let (_folder, mut game) = game("turning", &[("walker", walker)], &body);
    wait(&mut game, 61);
    let guard = position(&game, "Guard");
    assert!((guard.z + 2.0).abs() < 1e-3, "{guard:?}");
    for (name, other) in [("Guard", "Straight guard"), ("Hero", "Straight hero")] {
        let id = game.world().find_by_name(name).unwrap();
        let at = game.world().transform(id).unwrap();
        let ahead = at.rotation.rotate_vec(Vec3::new(0.0, 0.0, -1.0));
        assert!(ahead.distance(Vec3::X) < 1e-3, "{name} looks {ahead:?}");
        let other = position(&game, other).z;
        assert!(
            (at.translation.z - other).abs() < 1e-3,
            "{:?} and {other}",
            at.translation
        );
    }
}

#[test]
fn characters_notice_walls_guards_and_each_other_once() {
    let noisy = r#"
local settings = parameters({ go = vector.zero })
function start() entity:set("hits", "") end
function fixed_update(_dt)
	if entity.name ~= "Wall" then
		entity.velocity = settings.go + vector.create(0, entity.velocity.y, 0)
	end
end
function on_collision(other, hit)
	entity:set("hits", entity:get("hits") .. other.name .. " ")
	if other.name == "Wall" then
		entity:set("normal", hit.normal)
	end
end
"#;
    let person = |id, name: &str, x: f32, kind: &str, go: f32| {
        format!(
            "entity {id} \"{name}\"\n  position {x} 0.92 0\n  collider capsule 0.4 1.8 {kind}\n  \
             script noisy\n  param go vec3 {go} 0 0\n"
        )
    };
    let body = FLOOR.to_owned()
        + "entity 1 \"Wall\"\n  position 3 1.5 0\n  collider box 0.5 3 10 static\n  script noisy\n"
        + &person(2, "Walker", 1.0, "character 70", 2.0)
        + &person(3, "Friend", -3.0, "character 70", 0.0)
        + &person(4, "Guard", -6.0, "kinematic", 1.5);
    let (_folder, mut game) = game("noticing", &[("noisy", noisy)], &body);
    wait(&mut game, 180);
    let hits = |game: &Game, name: &str| {
        let world = game.world();
        let id = world.find_by_name(name).unwrap();
        match world.property(id, "hits") {
            Some(ScriptValue::Text(text)) => text,
            other => panic!("{name}: {other:?}"),
        }
    };
    assert_eq!(hits(&game, "Walker"), "Floor Wall ");
    assert_eq!(hits(&game, "Wall"), "Walker ");
    assert_eq!(hits(&game, "Friend"), "Floor Guard ");
    assert_eq!(hits(&game, "Guard"), "Friend ");
    let walker = game.world().find_by_name("Walker").unwrap();
    let Some(ScriptValue::Vec3(normal)) = game.world().property(walker, "normal") else {
        panic!("no normal");
    };
    let normal = Vec3::from_array(normal);
    assert!(
        normal.distance(Vec3::new(-1.0, 0.0, 0.0)) < 1e-3,
        "{normal:?}"
    );
    assert!(position(&game, "Walker").x > 2.3);
}

#[test]
fn spawned_things_fall_and_leave_with_their_children() {
    let spawner = r#"
local ball: Entity? = nil
function start()
	ball = world.spawn("ball", vector.create(0, 4, 0), { properties = { bounty = 5 } })
end
function on_event(name)
	if name == "pop" and ball then
		ball:destroy()
	end
end
"#;
    let ball = "function on_collision(other) entity:set(\"landed\", other.name) end\n\
                function on_destroy() world.broadcast(\"popped\") end";
    let body = format!(
        "prefab ball\n  node 1 \"Ball\"\n    collider sphere 0.5 dynamic 2\n    script ball\n    tags ball\n  \
         node 2 \"Tail\"\n    parent 1\n    position 0 1 0\n    sound hum volume 0.5 range 9 loop autoplay\n    tags tail\n\
         {FLOOR}entity 1 \"Spawner\"\n  script spawner\n"
    );
    let folder = Folder::new("spawning");
    folder.write("spawner.luau", spawner.as_bytes());
    folder.write("ball.luau", ball.as_bytes());
    folder.write(
        "hum.wav",
        &std::fs::read(crate::support::key_and_door().join("sounds/pickup.wav")).unwrap(),
    );
    let assets = [
        ("spawner", "spawner.luau"),
        ("ball", "ball.luau"),
        ("hum", "hum.wav"),
    ];
    let mut game = start(&folder.level("spawning", &assets, &body));
    step(&mut game);
    let id = game.world().find_by_name("Ball").unwrap();
    let tail = game.world().find_by_tag("tail")[0];
    assert_eq!(game.world().parent(tail), Some(id));
    assert_eq!(
        game.world().property(id, "bounty"),
        Some(ScriptValue::Number(5.0))
    );
    let started = game.take_sounds();
    let [SoundCommand::Start(hum, voice)] = started.as_slice() else {
        panic!("{started:?}");
    };
    assert!(voice.at.is_some_and(|at| (at.y - 5.0).abs() < 0.1) && voice.looping);
    let hum = *hum;

    wait(&mut game, 90);
    let landed = Some(ScriptValue::Text("Floor".into()));
    assert_eq!(game.world().property(id, "landed"), landed);
    assert!((position(&game, "Ball").y - 0.5).abs() < 0.05);
    let sounds = game.take_sounds();
    assert!(
        matches!(sounds.last(), Some(SoundCommand::Move(moved, at, _)) if *moved == hum && at.y < 1.6)
    );

    let before = game.world().entities().len();
    let spawner = game.world().find_by_name("Spawner");
    let pop = game_script::Event {
        name: "pop".into(),
        data: None,
        sender: None,
        everywhere: false,
    };
    game.send_event(spawner, pop);
    wait(&mut game, 2);
    assert_eq!(game.world().entities().len(), before - 2);
    assert!(!game.world().exists(id) && !game.world().exists(tail));
    assert_eq!(game.take_sounds(), [SoundCommand::Stop(hum)]);
}

#[test]
fn a_character_jumps_when_its_script_asks_for_more_height() {
    let jumper = r#"
function fixed_update(_dt)
	local up = entity.velocity.y
	if input.pressed("jump") then
		up = 5
	end
	entity.velocity = vector.create(0, up, 0)
end
"#;
    let body = format!(
        "{FLOOR}entity 1 \"Hero\"\n  position 0 0.92 0\n  collider capsule 0.4 1.8 character 70\n  script jumper\n"
    );
    let (_folder, mut game) = game("jumping", &[("jumper", jumper)], &body);
    wait(&mut game, 20);
    let floor = position(&game, "Hero").y;
    crate::support::tap(&mut game, window_input::events::GamepadButton::South);
    let mut top = floor;
    for _ in 0..90 {
        step(&mut game);
        top = top.max(position(&game, "Hero").y);
    }
    // 5 m/s against gravity reach 1.27 m.
    assert!((1.1..=1.35).contains(&(top - floor)), "{}", top - floor);
    assert!((position(&game, "Hero").y - floor).abs() < 0.02);
}

#[test]
fn a_character_that_grows_keeps_its_feet_on_the_ground() {
    let grower = r#"
function on_event(name)
	if name == "grow" then
		entity.scale = vector.create(2, 2, 2)
	end
end
"#;
    let body = format!(
        "{FLOOR}entity 1 \"Hero\"\n  position 0 0.92 0\n  collider capsule 0.4 1.8 character 70\n  script grower\n\
         entity 2 \"Hat\"\n  parent 1\n  position 0 1 0\n  collider box 0.4 0.1 0.4 kinematic\n"
    );
    let (_folder, mut game) = game("growing", &[("grower", grower)], &body);
    wait(&mut game, 20);
    let before = position(&game, "Hero").y;
    let grow = game_script::Event {
        name: "grow".into(),
        data: None,
        sender: None,
        everywhere: false,
    };
    let hero = game.world().find_by_name("Hero");
    game.send_event(hero, grow);
    for _ in 0..30 {
        step(&mut game);
        let at = position(&game, "Hero").y;
        assert!((at - before - 0.9).abs() < 0.02, "{at} from {before}");
        assert!((position(&game, "Hat").y - at - 2.0).abs() < 1e-4);
    }
}

#[test]
fn control_steers_before_physics_moves() {
    let steer = "function control() entity.velocity = vector.create(6, entity.velocity.y, 0) end";
    let body = format!(
        "{FLOOR}entity 1 \"Hero\"\n  position 0 0.92 0\n  collider capsule 0.4 1.8 character 70\n  script steer\n"
    );
    let (_folder, mut game) = game("steering", &[("steer", steer)], &body);
    // The script loads in the first step and steers from the second on.
    wait(&mut game, 11);
    let x = position(&game, "Hero").x;
    assert!((x - 1.0).abs() < 1e-3, "{x}");
}
