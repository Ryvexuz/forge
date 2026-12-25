//! Levels that are loaded in parts: what comes, what goes, and what is still so afterwards.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Project, STEP, Saves};
use game_script::{GameHost as _, GraphValue, ScriptValue};

use crate::effects;
use crate::graphs::{self, GRAPH, MODEL, MOVES};
use crate::support::{Folder, key_and_door, position, start, step, wait};

/// Goes where the property `way` says.
pub const WALKER: &str = r#"
function control(dt)
    local way = entity:get("way") or vector.zero
    entity.velocity = way + vector.create(0, entity.velocity.y, 0)
end
"#;

/// The ground is made of plates that are a square each, along x. A walker stands on it.
pub fn plates(world: &str, rest: &str) -> String {
    let mut text = format!(
        "world\n  size 4000 100 100\n  {world}\n\
         entity 1 \"Walker\"\n  position 8 0 8\n  always\n  \
         collider capsule 0.4 1.8 character 70 offset 0 0.9 0\n  script walker\n\
         entity 2 \"Eye\"\n  parent 1\n  position 0 2 0\n  camera fov 60 near 0.1 far 500 active\n"
    );
    for n in 0..100 {
        let _ = writeln!(
            text,
            "entity {} \"Plate {n}\"\n  position {} -0.5 8\n  collider box 16 1 16 static",
            100 + n,
            n * 16 + 8
        );
    }
    text + rest
}

struct Case {
    folder: Folder,
    level: PathBuf,
}

impl Case {
    fn new(name: &str, scripts: &[(&str, &str)], body: &str) -> Self {
        let folder = Folder::new(name);
        let mut assets = Vec::new();
        let files: Vec<_> = [("walker", WALKER)]
            .iter()
            .chain(scripts)
            .map(|(name, text)| (*name, format!("{name}.luau"), *text))
            .collect();
        for (name, path, text) in &files {
            folder.write(path, text.as_bytes());
            assets.push((*name, path.as_str()));
        }
        let level = folder.level("world", &assets, body);
        Self { folder, level }
    }

    fn start(&self) -> Game {
        start(&self.level)
    }
}

pub fn walk(game: &mut Game, metres: f32) {
    let speed = 40.0;
    let id = game.world().find_by_name("Walker").unwrap();
    let from = position(game, "Walker").x;
    let way = |x: f32| ScriptValue::Vec3([x, 0.0, 0.0]);
    let world = game.world_mut();
    let toward = way(speed * metres.signum());
    world.set_property(id, "way", Some(toward)).unwrap();
    let most = (metres.abs() / speed * 60.0) as usize + 60;
    for steps in 0.. {
        if (position(game, "Walker").x - from).abs() >= metres.abs() {
            break;
        }
        assert!(steps < most, "it does not get on");
        step(game);
        let at = position(game, "Walker");
        assert!(at.y > -0.1, "it fell at {at:?}");
    }
    let world = game.world_mut();
    world.set_property(id, "way", Some(way(0.0))).unwrap();
    wait(game, 20);
}

fn has(game: &Game, name: &str) -> bool {
    game.world().find_by_name(name).is_some()
}

#[test]
fn only_what_is_near_is_loaded() {
    let case = Case::new("near", &[], &plates("parts 16 reach 48", ""));
    let mut game = case.start();
    step(&mut game);
    assert!(has(&game, "Plate 0") && has(&game, "Plate 3") && !has(&game, "Plate 6"));
    let few = game.world().entities().len();
    assert!(few < 10, "{few}");
    walk(&mut game, 800.0);
    assert!(has(&game, "Plate 50") && !has(&game, "Plate 0") && !has(&game, "Plate 60"));
    assert!(game.world().entities().len() < 20);
    let report = game.world().parts_report();
    assert_eq!(report.awake + report.asleep, 100);
    assert_eq!(report.kept, 0, "nothing changed");
    assert_eq!(report.held, 0);
    walk(&mut game, -790.0);
    assert!(has(&game, "Plate 0") && !has(&game, "Plate 50"));
}

#[test]
fn the_same_input_gives_the_same_game() {
    let case = Case::new("same", &[], &plates("parts 16 reach 48", ""));
    let run = || {
        let mut game = case.start();
        walk(&mut game, 300.0);
        walk(&mut game, -100.0);
        game.checksum()
    };
    assert_eq!(run(), run());
}

#[test]
fn whoever_is_put_somewhere_else_lands_on_the_ground() {
    let case = Case::new("jump", &[], &plates("parts 16 reach 48", ""));
    let mut game = Game::new(
        Project::open(&case.level).unwrap(),
        GameOptions {
            smooth: true,
            ..GameOptions::default()
        },
    )
    .unwrap();
    // In a game that goes on, a step may be left out while something is read.
    let run = |game: &mut Game, frames: usize| {
        for _ in 0..frames {
            game.frame(STEP).unwrap();
        }
    };
    run(&mut game, 60);
    let id = game.world().find_by_name("Walker").unwrap();
    let mut there = game.world().transform(id).unwrap();
    there.translation = Vec3::new(1200.0, 0.0, 8.0);
    game.world_mut().set_transform(id, there).unwrap();
    run(&mut game, 60);
    let at = position(&game, "Walker");
    assert!(at.y.abs() < 0.1 && (at.x - 1200.0).abs() < 0.1, "{at:?}");
    assert!(has(&game, "Plate 75") && !has(&game, "Plate 0"));
}

/// A chest that opens, a crate that was pushed, a coin that was taken, a lamp with a part broken
/// off, and something that was spawned.
#[test]
fn what_was_changed_stays_so() {
    let keeper = r#"
        local state = persist({ opened = 0, rolls = 0 })
        function start() print("start") end
        function on_return() print("return", state.opened, entity:get("lid")) end
        function on_event(name)
            state.opened += 1
            entity:set("lid", name)
            entity.position += vector.create(0, 0, 3)
        end
    "#;
    let ruler = r#"
        local chest = world.find("Chest")
        function start()
            local chest, coin = world.find("Chest"), world.find("Coin")
            chest:send("open")
            coin:destroy()
            world.find("Bulb"):destroy()
            world.spawn("sack", vector.create(28, 1, 3), { properties = { coins = 7 } })
            task.spawn(function()
                while chest.valid do task.wait() end
                print("asleep", chest.asleep, coin.valid, coin.asleep, world.find("Chest"))
                chest:send("knock")
                while not chest.valid do task.wait() end
                print("back", chest:get("lid"), world.find("Sack"):get("coins"))
            end)
        end
    "#;
    let case = Case::new(
        "changed",
        &[("keeper", keeper), ("ruler", ruler)],
        &format!(
            "prefab sack\n  node 1 \"Sack\"\n    collider box 1 1 1 static\n  node 2 \"String\"\n    parent 1\n    position 0 1 0\n{}",
            plates(
                "parts 16 reach 48",
                "entity 10 \"Ruler\"\n  always\n  script ruler\n\
                 entity 11 \"Chest\"\n  position 20 0 0\n  script keeper\n\
                 entity 12 \"Coin\"\n  position 24 0 0\n\
                 entity 13 \"Lamp\"\n  position 28 0 0\n\
                 entity 14 \"Bulb\"\n  parent 13\n  position 0 2 0\n\
                 entity 15 \"Crate\"\n  position 20 0.5 4\n  collider box 1 1 1 dynamic 20\n"
            )
        ),
    );
    let mut game = case.start();
    wait(&mut game, 3);
    let crate_id = game.world().find_by_name("Crate").unwrap();
    let push = Vec3::new(3.0, 0.0, 0.0);
    game.world_mut().set_velocity(crate_id, push).unwrap();
    wait(&mut game, 120);
    let pushed = position(&game, "Crate");
    assert!(pushed.x > 20.3, "{pushed:?}");
    walk(&mut game, 400.0);
    for name in ["Chest", "Crate", "Lamp", "Sack", "String"] {
        assert!(!has(&game, name), "{name}");
    }
    walk(&mut game, -390.0);
    for name in ["Coin", "Bulb"] {
        assert!(!has(&game, name), "{name}");
    }
    assert!(has(&game, "Lamp") && has(&game, "String"));
    assert!((position(&game, "Crate") - pushed).length() < 0.02);
    // Moved by both events, the second of which came while it slept.
    assert_eq!(position(&game, "Chest"), Vec3::new(20.0, 0.0, 6.0));
    let log = game.world_mut().take_log();
    let lines: Vec<_> = log
        .iter()
        .map(|(_, l)| l.split_once(": ").unwrap().1)
        .collect();
    let expected = [
        "start",
        "asleep true false false nil",
        "return 1 open",
        // What waited for the chest reaches it before others see it again.
        "back knock 7",
    ];
    assert_eq!(lines, expected);
    assert_eq!(
        game.world().property(11, "lid"),
        Some(ScriptValue::Text("knock".to_owned()))
    );
}

/// Plays, ends and goes on, with and without parts.
#[test]
fn a_level_that_remembers_goes_on_where_it_was() {
    let keeper = r#"
        local state = persist({ visits = 0 })
        function start() print("start") end
        function on_return() state.visits += 1 print("return", state.visits) end
        function on_event(name)
            if name == "away" then game.load_level("other") return end
            if name == "again" then game.restart() return end
            entity:set("open", true)
            local coin = world.find("Coin")
            if coin then coin:destroy() end
            world.set_layer("night", true)
            world.spawn("sack", vector.create(28, 1, 3), { properties = { coins = 7 } })
            save.set("coins", 1)
        end
    "#;
    for parts in ["parts 16 reach 48", "gravity 0 -9.81 0"] {
        let case = Case::new(
            "remember",
            &[("keeper", keeper)],
            &format!(
                "prefab sack\n  node 1 \"Sack\"\n{}",
                plates(
                    &format!("{parts}\n  remember\n  layer night off"),
                    "entity 11 \"Chest\"\n  always\n  script keeper\n\
                     entity 12 \"Coin\"\n  position 24 0 0\n\
                     entity 13 \"Ghost\"\n  position 24 0 0\n  layer night\n"
                )
            ),
        );
        let keeper = [("keeper", "keeper.luau")];
        let back = "entity 11 \"Chest\"\n  script keeper\n";
        case.folder.level("other", &keeper, back);
        let data = case.folder.0.join("data");
        let play = || {
            let options = GameOptions {
                saves: Saves::open(&data, "one").unwrap(),
                ..GameOptions::default()
            };
            let mut game = Game::new(Project::open(&case.level).unwrap(), options).unwrap();
            wait(&mut game, 12);
            game
        };
        let tell = |game: &mut Game, name: &str| {
            let event = game_script::Event {
                name: name.to_owned(),
                data: None,
                sender: None,
                everywhere: false,
            };
            game.send_event(Some(11), event);
            wait(game, 12);
        };
        let said = |game: &mut Game| {
            let log = game.world_mut().take_log();
            let lines = log
                .iter()
                .map(|(_, l)| l.split_once(": ").unwrap().1.to_owned());
            lines.collect::<Vec<_>>()
        };
        let as_left = |game: &Game, far: bool| {
            assert_eq!(
                game.world().property(11, "open"),
                Some(ScriptValue::Bool(true))
            );
            assert!(!has(game, "Coin") && has(game, "Walker"));
            assert_eq!(has(game, "Sack"), !far || parts.starts_with("gravity"));
            assert_eq!(has(game, "Ghost"), !far || parts.starts_with("gravity"));
        };

        let mut game = play();
        assert!(has(&game, "Coin") && !has(&game, "Ghost"));
        tell(&mut game, "open");
        as_left(&game, false);
        walk(&mut game, 400.0);
        let at = position(&game, "Walker");
        game.save().unwrap();
        drop(game);

        let mut game = play();
        assert_eq!(said(&mut game), ["return 1"]);
        assert!((position(&game, "Walker") - at).length() < 0.01);
        as_left(&game, true);
        walk(&mut game, -390.0);
        as_left(&game, false);
        let sack = game.world().find_by_name("Sack").unwrap();
        assert_eq!(
            game.world().property(sack, "coins"),
            Some(ScriptValue::Number(7.0))
        );
        // Something new gets a number of its own.
        tell(&mut game, "open");
        let entities = game.world().entities().iter();
        let sacks = entities.filter(|(_, entity)| entity.name == "Sack").count();
        assert_eq!(sacks, 2);

        // Another level in between, and a crash right after.
        tell(&mut game, "away");
        assert_eq!(game.level_name(), "other");
        drop(game);
        let mut game = play();
        as_left(&game, false);
        assert_eq!(game.level_name(), "world");
        assert_eq!(said(&mut game), ["return 2"]);

        // To start over is to forget.
        tell(&mut game, "again");
        assert_eq!(said(&mut game), ["start"]);
        assert!(has(&game, "Coin") && !has(&game, "Sack") && !has(&game, "Ghost"));
        assert_eq!(game.world().saved("coins"), Some(&ScriptValue::Number(1.0)));
        drop(game);
        assert!(has(&play(), "Coin"));
    }
}

#[test]
fn layers_and_points_load_what_scripts_ask_for() {
    let ruler = r#"
        function on_event(name)
            if name == "night" then world.set_layer("night", not world.layer("night")) end
            if name == "far" then world.load_around("far", vector.create(1500, 0, 8), 20) end
            if name == "enough" then world.load_around("far", nil) end
            if name == "stay" then world.find("Plate 93"):keep_loaded(true) end
        end
    "#;
    let case = Case::new(
        "layers",
        &[("ruler", ruler)],
        &plates(
            "parts 16 reach 48\n  layer night off\n  layer day",
            "entity 10 \"Ruler\"\n  always\n  script ruler\n\
             entity 11 \"Ghost\"\n  position 10 0 0\n  layer night\n\
             entity 12 \"Moon\"\n  always\n  layer night\n\
             entity 13 \"Sun\"\n  always\n  layer day\n\
             entity 14 \"Far ghost\"\n  position 900 0 0\n  layer night\n",
        ),
    );
    let mut game = case.start();
    let tell = |game: &mut Game, name: &str| {
        let event = game_script::Event {
            name: name.to_owned(),
            data: None,
            sender: None,
            everywhere: false,
        };
        game.send_event(Some(10), event);
        wait(game, 15);
    };
    wait(&mut game, 2);
    assert!(has(&game, "Sun") && !has(&game, "Moon") && !has(&game, "Ghost"));
    tell(&mut game, "night");
    assert!(has(&game, "Moon") && has(&game, "Ghost") && !has(&game, "Far ghost"));
    tell(&mut game, "night");
    assert!(!has(&game, "Moon") && !has(&game, "Ghost"));

    let far = Vec3::new(1500.0, 0.0, 8.0);
    assert!(!has(&game, "Plate 93") && !game.world().is_loaded(far, 10.0));
    tell(&mut game, "far");
    assert!(has(&game, "Plate 93") && !has(&game, "Plate 90"));
    assert!(game.world().is_loaded(far, 10.0));
    tell(&mut game, "stay");
    tell(&mut game, "enough");
    assert!(has(&game, "Plate 93") && !has(&game, "Plate 94"));
}

#[test]
fn a_level_without_parts_is_there_as_a_whole() {
    let case = Case::new("whole", &[], &plates("gravity 0 -9.81 0", ""));
    let mut game = case.start();
    walk(&mut game, 200.0);
    assert_eq!(game.world().entities().len(), 102);
    assert_eq!(game.world().parts_report().woken, 0);
}

#[test]
fn a_model_that_cannot_be_read_is_reported_and_left_out() {
    let folder = Folder::new("broken");
    let model = std::fs::read(key_and_door().join("models/wall.glb")).unwrap();
    for name in ["good.glb", "bad.glb"] {
        folder.write(name, &model);
    }
    folder.write("walker.luau", WALKER.as_bytes());
    let walls = "entity 20 \"Good\"\n  position 200 2 30\n  model good\n  collider mesh good static\n\
                 entity 21 \"Bad\"\n  position 204 2 30\n  model bad\n";
    let level = folder.level(
        "world",
        &[
            ("walker", "walker.luau"),
            ("good", "good.glb"),
            ("bad", "bad.glb"),
        ],
        &plates("parts 16 reach 48", walls),
    );
    folder.write("bad.glb", &vec![0; model.len()]);
    let mut game = start(&level);
    wait(&mut game, 10);
    assert_eq!(game.world().parts_report().models, 0);
    walk(&mut game, 180.0);
    assert!(has(&game, "Good") && !has(&game, "Bad"));
    assert_eq!(game.world().parts_report().models, 1);
    let log = game.world_mut().take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].1.contains("model `bad`"), "{}", log[0].1);
}

#[test]
fn far_things_have_stand_ins_until_somebody_is_near() {
    let folder = Folder::new("far");
    let model = std::fs::read(key_and_door().join("models/wall.glb")).unwrap();
    folder.write("wall.glb", &model);
    folder.write("walker.luau", WALKER.as_bytes());
    folder.write(
        "ruler.luau",
        br#"
        function on_event(name)
            if name == "ghosts" then world.set_layer("ghosts", true) end
            if name == "break" then world.find("Wall"):destroy() end
        end
        "#,
    );
    let walls = "entity 10 \"Ruler\"\n  always\n  script ruler\n\
                 entity 20 \"Wall\"\n  position 200 2 30\n  model wall\n\
                 entity 21 \"Ghost\"\n  position 260 2 30\n  scale 0.2 0.2 0.2\n  model wall\n  layer ghosts\n\
                 entity 22 \"Further\"\n  position 700 2 30\n  model wall\n";
    let assets = [
        ("walker", "walker.luau"),
        ("ruler", "ruler.luau"),
        ("wall", "wall.glb"),
    ];
    let world = "parts 16 reach 48 far 300\n  layer ghosts off";
    let level = folder.level("world", &assets, &plates(world, walls));
    let mut game = start(&level);
    // They are made beside the game, so it takes as long as it takes.
    let becomes = |game: &mut Game, expected: &[f32]| {
        for _ in 0..500 {
            step(game);
            let picture = game.picture();
            let at: Vec<f32> = picture.far.iter().map(|(_, place)| place[0][3]).collect();
            if at == expected {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let picture = game.picture();
        panic!("{:?} instead of {expected:?}", picture.far);
    };
    let tell = |game: &mut Game, name: &str| {
        let event = game_script::Event {
            name: name.to_owned(),
            data: None,
            sender: None,
            everywhere: false,
        };
        game.send_event(Some(10), event);
        wait(game, 5);
    };
    // The wall is larger than a square, so that it has a stand-in of its own.
    becomes(&mut game, &[200.0]);
    assert!(!has(&game, "Wall"));
    tell(&mut game, "ghosts");
    // That of a square is at its corner.
    becomes(&mut game, &[256.0, 200.0]);
    walk(&mut game, 180.0);
    assert!(has(&game, "Wall"));
    becomes(&mut game, &[256.0]);
    tell(&mut game, "break");
    walk(&mut game, -180.0);
    wait(&mut game, 60);
    becomes(&mut game, &[256.0]);
}

/// How exact the game is so many metres from the origin: by which part a slow walk is too
/// long or too short, at the worst of some speeds, how much the walker's height changes on level ground, and how far the top
/// of a stack of boxes that fell a little is from where it belongs.
fn exactness(at: f32) -> [f32; 3] {
    let mut body = format!(
        "world\n  size 400000 100 400000\n  parts 128\n\
         entity 1 \"Walker\"\n  position {at} 0 {at}\n  always\n  \
         collider capsule 0.4 1.8 character 70 offset 0 0.9 0\n  script walker\n\
         entity 2 \"Floor\"\n  position {at} -0.5 {at}\n  collider box 600 1 600 static\n"
    );
    let aside = Vec3::new(at + 0.37, 0.0, at + 8.21);
    for n in 0..5 {
        let _ = write!(
            body,
            "entity {} \"Box {n}\"\n  position {} {} {}\n  collider box 1 1 1 dynamic 20\n",
            10 + n,
            aside.x,
            n as f32 * 1.05 + 0.6,
            aside.z
        );
    }
    let case = Case::new(&format!("exact{at}"), &[], &body);
    let mut game = case.start();
    wait(&mut game, 60);
    let id = game.world().find_by_name("Walker").unwrap();
    let (mut low, mut high, mut wrong) = (f32::MAX, f32::MIN, 0.0_f32);
    for speed in [0.7, 1.0, 1.7, 2.2, 3.1] {
        let way = ScriptValue::Vec3([speed, 0.0, 0.0]);
        game.world_mut().set_property(id, "way", Some(way)).unwrap();
        step(&mut game);
        let start = position(&game, "Walker");
        for _ in 0..120 {
            step(&mut game);
            let y = position(&game, "Walker").y;
            (low, high) = (low.min(y), high.max(y));
        }
        let gone = position(&game, "Walker").x - start.x;
        wrong = wrong.max((gone / (2.0 * speed) - 1.0).abs());
    }
    let top = position(&game, "Box 4") - Vec3::new(aside.x, 4.5, aside.z);
    [wrong, high - low, top.length()]
}

/// Up to 16 km from the origin. docs/STREAMING.md says what happens beyond.
#[test]
fn far_from_the_origin_the_game_is_exact_enough() {
    for at in [0.0, 4_100.0, 8_200.0, 16_000.0] {
        let [walk, height, stack] = exactness(at);
        assert!(walk < 0.02, "{at} m: {walk}");
        assert!(height < 0.001, "{at} m: {height}");
        assert!(stack < 0.01, "{at} m: {stack}");
    }
}

/// The clip of the graph is in a file of its own, which nothing else needs.
#[test]
fn graphs_and_effects_come_and_go_with_what_has_them() {
    let graph = GRAPH.replace(
        "\"walk\", \"events\"",
        "\"walk\", \"file\": \"others/guard.glb\", \"events\"",
    );
    let folder = Folder::new("dancer");
    graphs::files(&folder, &graph, &graphs::player(), &[("walker", WALKER)]);
    effects::files(&folder);
    let guard = std::fs::read(key_and_door().join("models/guard.glb")).unwrap();
    folder.write("others/guard.glb", &guard);
    let mut assets = vec![
        ("walker", "walker.luau"),
        MODEL,
        MOVES,
        ("guard", "others/guard.glb"),
    ];
    assets.extend(effects::FILES);
    let dancer = "prefab dancer\n  node 1 \"Copy\"\n    model figure graph moves\n\
                  entity 20 \"Dancer\"\n  position 200 0 8\n  model figure graph moves\n  effect fire\n";
    let level = folder.level("world", &assets, &plates("parts 16 reach 48", dancer));
    for smooth in [false, true] {
        let options = GameOptions {
            smooth,
            ..GameOptions::default()
        };
        let mut game = Game::new(Project::open(&level).unwrap(), options).unwrap();
        let go = |game: &mut Game, x: f32| {
            let id = game.world().find_by_name("Walker").unwrap();
            let mut there = game.world().transform(id).unwrap();
            there.translation = Vec3::new(x, 0.0, 8.0);
            game.world_mut().set_transform(id, there).unwrap();
        };
        // What is read beside the game takes as long as it takes.
        let becomes = |game: &mut Game, what: &str, right: &dyn Fn(&Game) -> bool| {
            for _ in 0..1000 {
                game.frame(STEP).unwrap();
                if right(game) {
                    return;
                }
                if smooth {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
            panic!(
                "not so (smooth: {smooth}): {what}, {:?}",
                game.world_mut().take_log()
            );
        };
        wait_for(&mut game, 5);
        assert_eq!(game.world().parts_report().models, 0);
        assert!(game.picture().effects.is_empty());
        go(&mut game, 190.0);
        becomes(&mut game, "it stands and burns", &|game| {
            has(game, "Dancer")
                && graphs::state(game, 20).as_deref() == Some("stand")
                && effects::count(game, "sparks") > 10
        });
        let tired = GraphValue::Switch(true);
        let world = game.world_mut();
        world.set_graph_value(20, "tired", tired, true).unwrap();
        becomes(&mut game, "it sleeps", &|game| {
            graphs::state(game, 20).as_deref() == Some("sleep")
        });
        go(&mut game, 600.0);
        becomes(&mut game, "the fire is out", &|game| {
            !has(game, "Dancer") && game.picture().effects.is_empty()
        });
        go(&mut game, 190.0);
        becomes(&mut game, "it still sleeps", &|game| {
            has(game, "Dancer") && graphs::state(game, 20).as_deref() == Some("sleep")
        });
        // A copy that nobody has read ahead.
        let at = Transform {
            translation: Vec3::new(195.0, 0.0, 8.0),
            ..Transform::IDENTITY
        };
        let copy = game
            .world_mut()
            .spawn("dancer", at, BTreeMap::new(), true)
            .unwrap();
        assert_eq!(graphs::state(&game, copy.root).as_deref(), Some("stand"));
        assert!(game.world_mut().take_log().is_empty());
    }
}

fn wait_for(game: &mut Game, frames: usize) {
    for _ in 0..frames {
        game.frame(STEP).unwrap();
    }
}

#[test]
fn the_screen_of_a_part_goes_and_comes_with_it() {
    let sign = r#"
        local function show()
            ui.show("sign", ui.button { key = "go", "Here", on_press = function() end }, { on = entity })
        end
        function start() show() end
        function on_return() show() end
    "#;
    let own = "function start() ui.show('own', ui.label 'Everywhere') end";
    let rest = "entity 900 \"Sign\"\n  position 24 0 8\n  script sign\n\
                entity 901 \"Own\"\n  always\n  script own\n";
    let body = plates("parts 16 reach 48", rest);
    let case = Case::new("signs", &[("sign", sign), ("own", own)], &body);
    let mut game = case.start();
    wait(&mut game, 2);
    let open = |game: &Game| ["sign", "own"].map(|name| game.world().screen().is_open(name));
    assert_eq!(open(&game), [true, true]);
    walk(&mut game, 300.0);
    assert!(!has(&game, "Sign"));
    assert_eq!(open(&game), [false, true]);
    walk(&mut game, -300.0);
    assert!(has(&game, "Sign"));
    assert_eq!(open(&game), [true, true]);
}
