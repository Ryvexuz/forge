//! Doors, lifts, ropes and what hangs on them, and cars, in whole games.

use std::path::Path;

use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Project, Saves};
use game_script::{EntityId, GameHost as _, JointHost as _};

use crate::parts::{WALKER, plates, walk};
use crate::support::{Folder, position, start, step, wait};

const FLOOR: &str = "entity 100 \"Floor\"\n  position 0 -0.5 0\n  collider box 400 1 400 static\n";

/// A door that closes by itself, 90 cm wide, with its hinge on the left.
const DOOR: &str = "entity 1 \"Door\"\n  position 0.5 1.1 0\n  collider box 0.9 2 0.08 dynamic 30\n  \
                    joint hinge at -0.5 0 0 axis 0 1 0 limits -110 0 spring 0 1 1\n  script tell\n";

/// Does what it is told with events, and says what broke.
const TELL: &str = r#"
function on_event(name, data)
    if name == "open" then entity:set_spring(-100)
    elseif name == "far" then entity:set_spring(-170, { hertz = 2 })
    elseif name == "up" then entity:set_motor(1.5, 20000)
    elseif name == "loose" then entity:set_motor()
    elseif name == "cut" then entity:unjoin()
    elseif name == "hang" then
        world.find("Lamp"):join({ kind = "rope", to = world.find("Beam"), end_at = vector.create(0, 2, 0) })
    elseif name == "ask" then
        print(entity.joint_position, entity.joint_force)
    end
end

function on_joint_break(event)
    print("broke", event.joint.name, event.force > 0)
end
"#;

fn game(name: &str, scripts: &[(&str, &str)], body: &str) -> (Folder, Game) {
    let folder = Folder::new(&format!("joints-{name}"));
    let level = write(&folder, scripts, body);
    let game = start(&level);
    (folder, game)
}

fn write(folder: &Folder, scripts: &[(&str, &str)], body: &str) -> std::path::PathBuf {
    let mut assets = Vec::new();
    for (name, text) in [("tell", TELL)].iter().chain(scripts) {
        folder.write(&format!("{name}.luau"), text.as_bytes());
        assets.push((*name, format!("{name}.luau")));
    }
    let assets: Vec<(&str, &str)> = assets.iter().map(|(n, p)| (*n, p.as_str())).collect();
    folder.level("joints", &assets, body)
}

fn id(game: &Game, name: &str) -> EntityId {
    game.world().find_by_name(name).unwrap()
}

/// The angle or way of a joint, if it is there.
fn way(game: &Game, name: &str) -> Option<f32> {
    let report = game.world().joint(id(game, name))?;
    Some(report.position)
}

fn tell(game: &mut Game, to: &str, name: &str) {
    let to = Some(id(game, to));
    let event = game_script::Event {
        name: name.to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    };
    game.send_event(to, event);
}

fn said(game: &mut Game) -> Vec<String> {
    let log = game.world_mut().take_log();
    let text = |(_, line): (_, String)| match line.split_once(": ") {
        Some((script, text)) if script.contains(".luau") => text.to_owned(),
        _ => line,
    };
    log.into_iter().map(text).collect()
}

#[track_caller]
fn near(value: f32, expected: f32, slack: f32) {
    assert!(
        (value - expected).abs() <= slack,
        "{value} instead of {expected}"
    );
}

#[test]
fn a_door_opens_closes_and_stops_at_its_limit() {
    let (_folder, mut game) = game("door", &[], &format!("{FLOOR}{DOOR}"));
    wait(&mut game, 30);
    near(way(&game, "Door").unwrap(), 0.0, 0.2);
    tell(&mut game, "Door", "open");
    wait(&mut game, 120);
    near(way(&game, "Door").unwrap(), -100.0, 1.0);
    // Turning right about the axis that points up brings the far end towards the viewer.
    let at = position(&game, "Door");
    let angle = 100.0_f32.to_radians();
    near(at.x, 0.5 * angle.cos(), 0.02);
    near(at.z, 0.5 * angle.sin(), 0.02);
    near(at.y, 1.1, 0.01);
    tell(&mut game, "Door", "far");
    wait(&mut game, 120);
    near(way(&game, "Door").unwrap(), -110.0, 1.5);
    assert!(said(&mut game).is_empty());
}

#[test]
fn a_lift_carries_a_crate_up_and_holds_it() {
    let body = format!(
        "{FLOOR}entity 1 \"Lift\"\n  position 0 0.3 0\n  collider box 2 0.2 2 dynamic 200\n  \
         joint slider axis 0 1 0 limits 0 4\n  script tell\n\
         entity 2 \"Crate\"\n  position 0 0.9 0\n  collider box 1 1 1 dynamic 50\n"
    );
    let (_folder, mut game) = game("lift", &[], &body);
    wait(&mut game, 30);
    near(way(&game, "Lift").unwrap(), 0.0, 0.02);
    tell(&mut game, "Lift", "up");
    wait(&mut game, 62);
    near(way(&game, "Lift").unwrap(), 1.5, 0.1);
    wait(&mut game, 200);
    near(way(&game, "Lift").unwrap(), 4.0, 0.05);
    near(position(&game, "Crate").y, 4.9, 0.06);
    tell(&mut game, "Lift", "loose");
    wait(&mut game, 120);
    near(position(&game, "Crate").y, 0.9, 0.06);
}

#[test]
fn a_joint_gives_way_and_scripts_hear_about_it() {
    // Ten newtons per kilogram: the first one bears its load, the second does not.
    let load = |id: u32, name: &str, x: f32, kilograms: u32| {
        format!(
            "entity {id} \"{name}\"\n  position {x} 5 0\n  collider box 0.5 0.5 0.5 dynamic {kilograms}\n  \
             joint rope at 0 0.25 0 end 0 2 0 break 1000\n  script tell\n"
        )
    };
    let body = format!(
        "world\n  gravity 0 -10 0\n{FLOOR}{}{}",
        load(1, "Light", 0.0, 80),
        load(2, "Heavy", 4.0, 120)
    );
    let (_folder, mut game) = game("break", &[], &body);
    wait(&mut game, 120);
    near(position(&game, "Light").y, 5.0, 0.05);
    near(position(&game, "Heavy").y, 0.25, 0.05);
    let light = game.world().joint(id(&game, "Light")).unwrap();
    near(light.force, 800.0, 10.0);
    assert_eq!(way(&game, "Heavy"), None);
    assert_eq!(said(&mut game), ["broke Heavy true"]);
    tell(&mut game, "Light", "cut");
    wait(&mut game, 90);
    near(position(&game, "Light").y, 0.25, 0.05);
    // Whoever lets go knows it.
    assert!(said(&mut game).is_empty());
}

#[test]
fn one_thing_hangs_on_another_and_scripts_tie_ropes() {
    let body = format!(
        "{FLOOR}\
         entity 1 \"Beam\"\n  position 0 6 0\n  collider box 4 0.2 0.2 static\n\
         entity 2 \"Lamp\"\n  position 0 4 0\n  collider sphere 0.2 dynamic 5\n\
         entity 3 \"Rules\"\n  script tell\n\
         entity 4 \"Scale\"\n  position 2 4 0\n  collider box 0.4 0.4 0.4 dynamic 10\n  \
         joint spring to 1 end 0 2 0 hertz 1 damping 1\n\
         entity 5 \"Second\"\n  position 2 3 0\n  collider box 0.4 0.4 0.4 dynamic 10\n\
         entity 6 \"Between\"\n  joint fixed of 5 to 4\n"
    );
    let (_folder, mut game) = game("rope", &[], &body);
    tell(&mut game, "Rules", "hang");
    let lamp = id(&game, "Lamp");
    let push = Vec3::new(3.0, 0.0, 0.0);
    wait(&mut game, 2);
    game.world_mut().set_velocity(lamp, push).unwrap();
    let mut widest = 0.0_f32;
    for _ in 0..180 {
        step(&mut game);
        let at = position(&game, "Lamp") - Vec3::new(0.0, 6.0, 0.0);
        assert!(at.length() < 2.03, "{at:?}");
        widest = widest.max(at.x);
    }
    // v = sqrt(2 g h) for a swing from the bottom.
    let high = 9.0_f32 / (2.0 * 9.81);
    near(widest, (4.0 - (2.0 - high).powi(2)).sqrt(), 0.08);
    // What hangs on the spring pulls it down, and the second one keeps its place below it.
    let (scale, second) = (position(&game, "Scale"), position(&game, "Second"));
    assert!((3.0..3.9).contains(&scale.y), "{scale:?}");
    near((scale - second).length(), 1.0, 0.01);
    assert!(said(&mut game).is_empty());
}

#[test]
fn a_joint_that_cannot_hold_says_why() {
    let body = format!(
        "{FLOOR}\
         entity 1 \"Post\"\n  position 0 1 0\n  collider box 1 1 1 static\n\
         entity 2 \"Sign\"\n  position 0 3 0\n  collider box 1 1 1 dynamic 5\n  joint fixed to 1\n\
         entity 3 \"Breaks\"\n  script breaks\n\
         entity 4 \"Loose\"\n  position 5 0.5 0\n  collider box 1 1 1 static\n  joint fixed to 1\n"
    );
    let breaks = r#"function on_event()
        local post = world.find("Post")
        print(pcall(function() post:set_motor(1) end))
        print(pcall(function() post:join({ kind = "hinge" }) end))
        print(pcall(function() post:join({ kind = "glue" }) end))
        post:destroy()
    end"#;
    let (_folder, mut game) = game("why", &[("breaks", breaks)], &body);
    wait(&mut game, 30);
    near(position(&game, "Sign").y, 3.0, 0.01);
    tell(&mut game, "Breaks", "now");
    wait(&mut game, 90);
    near(position(&game, "Sign").y, 0.5, 0.02);
    let said = said(&mut game);
    let reasons = [
        "`Loose` holds nothing: one of the two has to be dynamic",
        "a new motor needs a force",
        "this joint needs an `axis`",
        "`kind` must be fixed",
    ];
    // That the sign lost its post is no mistake.
    assert_eq!(said.len(), reasons.len(), "{said:#?}");
    for (line, reason) in said.iter().zip(reasons) {
        assert!(line.contains(reason), "{line}");
    }
}

/// Loads a level with its saved game.
fn play(level: &Path, data: &Path) -> Game {
    let options = GameOptions {
        saves: Saves::open(data, "one").unwrap(),
        ..GameOptions::default()
    };
    Game::new(Project::open(level).unwrap(), options).unwrap()
}

#[test]
fn joints_are_as_they_were_left_when_they_sleep_and_in_the_saved_game() {
    let things = "entity 11 \"Door\"\n  position 24.5 1.1 4\n  collider box 0.9 2 0.08 dynamic 30\n  \
                  joint hinge at -0.5 0 0 axis 0 1 0 limits -110 0 spring 0 1 1\n  script tell\n\
                  entity 12 \"Beam\"\n  position 28 6 4\n  collider box 4 0.2 0.2 static\n\
                  entity 13 \"Lamp\"\n  position 28 4 4\n  collider sphere 0.2 dynamic 5\n\
                  entity 14 \"Sign\"\n  position 20 3 4\n  collider box 1 1 0.1 dynamic 5\n  \
                  joint fixed\n  script tell\n";
    let folder = Folder::new("joints-kept");
    let body = plates("parts 16 reach 48\n  remember", things);
    let level = write(&folder, &[("walker", WALKER)], &body);
    let data = folder.0.join("data");
    let as_left = |game: &Game| {
        near(way(game, "Door").unwrap(), -100.0, 1.5);
        // It fell a little before it was tied.
        near(position(game, "Lamp").y, 3.95, 0.03);
        assert!(way(game, "Lamp").is_some());
        near(position(game, "Sign").y, 0.5, 0.5);
        assert_eq!(way(game, "Sign"), None);
    };
    let mut game = play(&level, &data);
    wait(&mut game, 5);
    for (to, name) in [("Door", "open"), ("Sign", "cut"), ("Door", "hang")] {
        tell(&mut game, to, name);
    }
    wait(&mut game, 150);
    as_left(&game);
    walk(&mut game, 400.0);
    assert!(game.world().find_by_name("Door").is_none());
    walk(&mut game, -390.0);
    as_left(&game);
    game.save().unwrap();
    drop(game);
    let mut game = play(&level, &data);
    wait(&mut game, 60);
    as_left(&game);
    assert!(said(&mut game).is_empty());
}

#[test]
fn a_joint_waits_for_what_is_loaded_later() {
    // A gate across the border of two parts, so that one half is there before the other.
    let things = "entity 11 \"Post\"\n  position 100 2 4\n  collider box 0.4 4 0.4 static\n\
                  entity 12 \"Arm\"\n  position 130 3 4\n  collider box 58 0.2 0.2 dynamic 50\n  \
                  joint fixed to 11\n";
    let folder = Folder::new("joints-late");
    let body = plates("parts 16 reach 48", things);
    let level = write(&folder, &[("walker", WALKER)], &body);
    let mut game = start(&level);
    walk(&mut game, 400.0);
    walk(&mut game, -240.0);
    let there = |game: &Game, name| game.world().find_by_name(name).is_some();
    assert!(there(&game, "Arm") && !there(&game, "Post"));
    near(position(&game, "Arm").y, 3.0, 0.02);
    walk(&mut game, -60.0);
    assert!(there(&game, "Post"));
    wait(&mut game, 60);
    near(position(&game, "Arm").y, 3.0, 0.02);
    assert!(said(&mut game).is_empty());
}

/// A car of 1.2 t that is driven with events.
pub const CAR: &str = "entity 1 \"Car\"\n  position 0 0.75 0\n  collider box 1.8 0.6 4 dynamic 1200\n  \
     vehicle force 6000 top 40 brake 12000 steer 32 grip 1.2 drag 0.5\n  script driver\n\
     entity 2 \"Front left\"\n  parent 1\n  position -0.85 -0.4 -1.35\n  wheel radius 0.35 steered braked\n\
     entity 3 \"Front right\"\n  parent 1\n  position 0.85 -0.4 -1.35\n  wheel radius 0.35 steered braked\n\
     entity 4 \"Rear left\"\n  parent 1\n  position -0.85 -0.4 1.35\n  wheel radius 0.35 driven braked\n\
     entity 5 \"Rear right\"\n  parent 1\n  position 0.85 -0.4 1.35\n  wheel radius 0.35 driven braked\n";

pub const DRIVER: &str = r#"
function on_event(name)
    if name == "go" then entity:drive(1, 0, 0)
    elseif name == "left" then entity:drive(0.3, -1, 0)
    elseif name == "stop" then entity:drive(0, 0, 1)
    elseif name == "ask" then print(entity.vehicle_speed, entity.wheels_on_ground)
    end
end
"#;

const WHEELS: [&str; 4] = ["Front left", "Front right", "Rear left", "Rear right"];

#[test]
fn a_car_stands_drives_steers_and_brakes() {
    let (_folder, mut game) = game("car", &[("driver", DRIVER)], &format!("{FLOOR}{CAR}"));
    wait(&mut game, 120);
    // It stands as it was drawn.
    near(position(&game, "Car").y, 0.75, 0.02);
    for wheel in WHEELS {
        near(position(&game, wheel).y, 0.35, 0.01);
    }
    let report = |game: &Game| game.world().vehicle(id(game, "Car")).unwrap();
    assert_eq!(report(&game).wheels_on_ground, 4);
    near(report(&game).speed, 0.0, 0.02);
    tell(&mut game, "Car", "go");
    wait(&mut game, 120);
    let at = position(&game, "Car");
    let speed = report(&game).speed;
    assert!((7.0..10.0).contains(&speed), "{speed}");
    assert!(at.z < -7.0 && at.x.abs() < 0.05, "{at:?}");
    // A wheel that rolls has come as far as its circumference says. One that drives slips a bit.
    let rolled = |wheel| {
        let wheel = game.world().entities().get(wheel).unwrap();
        wheel.rolled().unwrap() * 0.35
    };
    near(rolled(2), -at.z, 0.1);
    let more = rolled(4) / -at.z;
    assert!((1.01..1.08).contains(&more), "{more}");
    tell(&mut game, "Car", "left");
    wait(&mut game, 60);
    let turned = game.world().transform(id(&game, "Car")).unwrap().rotation;
    let nose = turned.rotate_vec(Vec3::new(0.0, 0.0, -1.0));
    assert!(nose.x < -0.3, "{nose:?}");
    let wheel = game.world().transform(2).unwrap().rotation;
    let toe = wheel.rotate_vec(Vec3::new(0.0, 0.0, -1.0));
    assert!(toe.x < nose.x - 0.1, "{toe:?} {nose:?}");
    tell(&mut game, "Car", "stop");
    wait(&mut game, 180);
    near(report(&game).speed, 0.0, 0.05);
    for wheel in WHEELS {
        near(position(&game, wheel).y, 0.35, 0.02);
    }
    assert!(said(&mut game).is_empty());
}

#[test]
fn a_car_changes_gear_skids_and_says_so() {
    let driver = r#"
function on_event(name)
    if name == "go" then entity:drive(1)
    elseif name == "stop" then entity:drive(0, 0, 1)
    elseif name == "hold" then entity:drive(0, 0, 0, 1)
    elseif name == "back" then entity:drive(-1)
    elseif name == "second" then entity:drive(1, 0, 0, 0, 2)
    elseif name == "ask" then
        local ice, slides, load, stands = 0, 0, 0, 0
        for _, wheel in entity:wheels() do
            slides = math.max(slides, math.abs(wheel.slides_along))
            load += wheel.load
            if wheel.on_ground and wheel.normal.y > 0.99 and wheel.position.y < 0.1 then stands += 1 end
            if wheel.ground and wheel.ground.name == "Ice" and wheel.entity.parent == entity then ice += 1 end
        end
        print(entity.vehicle_gear, entity.vehicle_engine > 0.1, stands, ice, slides > 2, math.round(load / 1000))
    end
end
"#;
    let car = CAR.replace("drag 0.5", "drag 0.5 lock 1 gears 4");
    let ice = "entity 20 \"Ice\"\n  position 0 -0.49 -200\n  collider box 20 1 100 static friction 0.02\n";
    let body = format!("{FLOOR}{car}{ice}");
    let (_folder, mut game) = game("car-gears", &[("driver", driver)], &body);
    let ask = |game: &mut Game, tell_it: &str, steps: usize| {
        tell(game, "Car", tell_it);
        wait(game, steps);
        tell(game, "Car", "ask");
        wait(game, 1);
        said(game).pop().unwrap()
    };
    let speed = |game: &Game| game.world().vehicle(1).unwrap().speed;
    // It stands on all four without a gear being in, and weighs 1.2 tonnes.
    assert_eq!(ask(&mut game, "stop", 120), "1 true 4 0 false 12");
    assert_eq!(ask(&mut game, "go", 60), "1 true 4 0 false 12");
    let said = ask(&mut game, "go", 330);
    assert!(said.starts_with("3 true 4 0 false"), "{said}");
    // Its rear wheels stand still, so they slide.
    let before = speed(&game);
    let said = ask(&mut game, "hold", 30);
    assert!(said.contains(" 4 0 true "), "{said}");
    assert!(speed(&game) < before - 1.0);
    ask(&mut game, "stop", 240);
    near(speed(&game), 0.0, 0.05);
    let said = ask(&mut game, "back", 120);
    assert!(said.starts_with("-1 true 4 0 false"), "{said}");
    assert!(speed(&game) < -3.0);
    // The driver says which gear, whatever the speed.
    ask(&mut game, "stop", 180);
    let said = ask(&mut game, "second", 60);
    assert!(said.starts_with("2 true 4 0 false"), "{said}");
    // On ice they spin.
    let at = Transform::new(Vec3::new(0.0, 0.76, -170.0), Quat::IDENTITY, Vec3::ONE);
    game.world_mut().set_transform(1, at).unwrap();
    let said = ask(&mut game, "go", 60);
    assert!(said.contains(" 4 4 true "), "{said}");
}

#[test]
fn a_car_drives_on_in_the_saved_game() {
    // It faces along the plates.
    let at = "position 20 0.75 4\n  rotation-degrees 0 -90 0";
    let mut car = CAR.replacen("position 0 0.75 0", at, 1);
    car = car
        .replace("drag 0.5", "drag 0.5 gears 5")
        .replace("parent 1\n", "parent 31\n");
    for id in 1..6 {
        car = car.replace(&format!("entity {id} "), &format!("entity 3{id} "));
    }
    let folder = Folder::new("joints-drive");
    let top = "entity 40 \"Top\"\n  position 4 2 4\n  collider sphere 0.3 dynamic 5\n  \
               falling gravity 0\n  script top\n";
    let turn = "function start() entity.spin = vector.create(0, 7, 0) end";
    let body = plates("parts 16 reach 48\n  remember", &format!("{car}{top}"));
    let scripts = [("walker", WALKER), ("driver", DRIVER), ("top", turn)];
    let level = write(&folder, &scripts, &body);
    let data = folder.0.join("data");
    let mut game = play(&level, &data);
    wait(&mut game, 5);
    tell(&mut game, "Car", "go");
    wait(&mut game, 90);
    let speed = |game: &Game| game.world().vehicle(id(game, "Car")).unwrap().speed;
    let before = speed(&game);
    assert!(before > 4.0, "{before}");
    game.save().unwrap();
    drop(game);
    let mut game = play(&level, &data);
    wait(&mut game, 1);
    near(speed(&game), before, 0.2);
    let spin = |game: &Game| game.world().spin(id(game, "Top")).unwrap().y;
    near(spin(&game), 7.0, 0.01);
    wait(&mut game, 60);
    // Nobody said "go" again.
    assert!(speed(&game) > before + 1.5, "{} {before}", speed(&game));
    assert!(said(&mut game).is_empty());
}
