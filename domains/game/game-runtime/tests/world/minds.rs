//! Characters that see, hear and decide, in whole levels.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, NetSettings, Project, STEP, Saves, Source, rehearse};
use game_script::{GameHost as _, MindHost as _, NavHost as _, ScriptValue, Walking};
use threads::Pool;

use crate::net::{self, Table, no_line, printed};
use crate::support::{Folder, position, start, step, wait};

/// Tells what its senses find out.
const TELLS: &str = r#"
    function on_event(name, data)
        if name == "hears" then
            print(`hears {data.by and data.by.name}`)
        else
            print(`{name} {data and data.name}`)
        end
    end
"#;
/// Has a few things that a mind can have it do.
const WORKER: &str = r#"
    local P = parameters({ health = 100 })
    local strikes = 0
    function strike(times)
        for i = 1, times do
            task.wait(0.2)
            strikes += 1
        end
        print(`struck {strikes}`)
    end
    function cannot() return false end
    function aim() print("aims") end
    function long()
        print("long")
        task.wait(100)
    end
    function on_event(name, data, sender)
        if name == "done" then print(`done {data} {sender == entity}`) end
    end
"#;
/// Makes a noise in the fifth step.
const NOISY: &str = r#"
    local P = parameters({ far = 10 })
    function start()
        task.delay(0.1, function() entity:make_noise(P.far) end)
    end
"#;
/// Goes over to another mind after a while.
const TURNCOAT: &str = r#"
    local function says() print(table.concat(entity:doing(), " ")) end
    function start()
        task.spawn(function()
            task.wait(0.5)
            says()
            entity:use_mind("rest")
            task.wait(0.1)
            says()
            entity:use_mind(nil)
            task.wait(0.1)
            says()
        end)
    end
"#;
const SCRIPTS: [(&str, &str); 4] = [
    ("tells", TELLS),
    ("worker", WORKER),
    ("noisy", NOISY),
    ("turncoat", TURNCOAT),
];

/// Runs after what it sees, looks where it last was, and else goes about.
const GUARD: &str = r#"{ "do": "first", "children": [
    { "do": "go", "name": "Chase", "to": "target", "near": 1.2, "speed": 4, "when": ["target_seen"] },
    { "do": "all", "when": ["target"], "children": [
        { "do": "go", "name": "Search", "to": "target_at" },
        { "do": "wait", "name": "Look", "seconds": 30 } ] },
    { "do": "wait", "name": "Watch", "seconds": 1, "again": "always" } ] }"#;

/// A box that nothing moves.
fn solid(id: u64, name: &str, at: [f32; 3], size: [f32; 3]) -> String {
    let ([x, y, z], [w, h, d]) = (at, size);
    format!("entity {id} \"{name}\"\n  position {x} {y} {z}\n  collider box {w} {h} {d} static\n")
}

/// A character that stands with its feet where its position is, and looks along -Z.
fn walker(id: u64, name: &str, at: [f32; 3], rest: &str) -> String {
    let [x, y, z] = at;
    format!(
        "entity {id} \"{name}\"\n  position {x} {y} {z}\n  collider capsule 0.3 1.8 character 70 offset 0 0.9 0\n  walker speed 4\n{rest}"
    )
}

/// A floor of 40 m by 40 m around the origin.
fn floor() -> String {
    solid(1, "Floor", [0.0, -0.5, 0.0], [40.0, 1.0, 40.0])
}

fn body(entities: &str) -> String {
    format!(
        "world\n  remember\n  size 400 60 400\n  navigation radius 0.4 height 1.8 climb 0.35 slope 50\n{}{entities}",
        floor()
    )
}

/// Writes the scripts and minds, each of its name and its root.
fn files(folder: &Folder, minds: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut assets = net::write_scripts(folder, &SCRIPTS);
    for (name, root) in minds {
        let path = format!("{name}.bsmind");
        let text = format!(r#"{{ "format": "mind", "version": 1, "root": {root} }}"#);
        folder.write(&path, text.as_bytes());
        assets.push(((*name).to_owned(), path));
    }
    assets
}

struct Case {
    folder: Folder,
    level: PathBuf,
}

impl Case {
    fn new(name: &str, minds: &[(&str, &str)], entities: &str) -> Self {
        let folder = Folder::new(&format!("minds-{name}"));
        let assets = files(&folder, minds);
        let level = folder.level("minds", &net::pairs(&assets), &body(entities));
        Self { folder, level }
    }
}

fn play(name: &str, minds: &[(&str, &str)], entities: &str) -> (Case, Game) {
    let case = Case::new(name, minds, entities);
    let game = start(&case.level);
    (case, game)
}

fn id(game: &Game, name: &str) -> u64 {
    game.world().find_by_name(name).unwrap()
}

fn known(game: &Game, name: &str, key: &str) -> Option<ScriptValue> {
    game.world().property(id(game, name), key)
}

fn doing(game: &Game, name: &str) -> String {
    game.world().doing(id(game, name)).join(" ")
}

fn distance(game: &Game, a: &str, b: &str) -> f32 {
    position(game, a).distance(position(game, b))
}

fn move_to(game: &mut Game, name: &str, at: [f32; 3]) {
    let id = id(game, name);
    let mut place = game.world().transform(id).unwrap();
    place.translation = Vec3::from_array(at);
    game.world_mut().set_transform(id, place).unwrap();
}

/// Goes on until `done`, and says how many steps that took.
#[track_caller]
fn until(game: &mut Game, steps: usize, what: &str, mut done: impl FnMut(&Game) -> bool) -> usize {
    for now in 0..steps {
        if done(game) {
            return now;
        }
        step(game);
    }
    let log = game.world_mut().take_log();
    panic!("not after {steps} steps: {what}; {log:?}");
}

#[test]
fn a_guard_sees_chases_loses_and_searches() {
    let (_case, mut game) = play(
        "guard",
        &[("guard", GUARD)],
        &(solid(2, "Wall", [0.0, 1.5, -10.0], [12.0, 3.0, 0.4])
            + &walker(
                10,
                "Guard",
                [0.0, 0.0, 5.0],
                "  mind guard\n  senses sight 14 angle 100 notice 0.3 remember 6 of thief\n  script tells\n",
            )
            // Behind its back, but out of what it notices there.
            + &walker(11, "Thief", [0.0, 0.0, 12.0], "  tags thief\n")),
    );
    wait(&mut game, 120);
    assert_eq!(known(&game, "Guard", "target"), None);
    assert_eq!(doing(&game, "Guard"), "Watch");
    assert_eq!(printed(&mut game), Vec::<String>::new());

    // In front of it, it is noticed after a moment and followed.
    move_to(&mut game, "Thief", [0.0, 0.0, -6.0]);
    let noticed = until(&mut game, 60, "sees", |game| {
        known(game, "Guard", "target").is_some()
    });
    assert!(noticed >= 5, "a glimpse is not enough: {noticed}");
    let thief = id(&game, "Thief");
    assert_eq!(
        known(&game, "Guard", "target"),
        Some(ScriptValue::Entity(thief))
    );
    until(&mut game, 5, "runs", |game| {
        doing(game, "Guard").contains("Chase")
    });
    until(&mut game, 240, "is there", |game| {
        distance(game, "Guard", "Thief") < 1.6
    });
    let ScriptValue::Vec3(at) = known(&game, "Guard", "target_at").unwrap() else {
        panic!("a place");
    };
    assert!(Vec3::from_array(at).distance(position(&game, "Thief")) < 0.1);

    // Behind the wall it is gone: the guard goes to where it was, and forgets it in the end.
    let last = position(&game, "Thief");
    move_to(&mut game, "Thief", [0.0, 0.0, -14.0]);
    until(&mut game, 30, "loses it", |game| {
        known(game, "Guard", "target_seen").is_none()
    });
    until(&mut game, 10, "searches", |game| {
        doing(game, "Guard").contains("Search")
    });
    until(&mut game, 240, "is where it was", |game| {
        position(game, "Guard").distance(last) < 0.7
    });
    assert!(known(&game, "Guard", "target").is_some());
    let left = until(&mut game, 600, "forgets", |game| {
        known(game, "Guard", "target").is_none()
    });
    assert!(left > 120, "it was remembered for {left} steps");
    until(&mut game, 5, "watches", |game| {
        doing(game, "Guard").contains("Watch")
    });
    assert_eq!(
        printed(&mut game),
        ["sees Thief", "loses Thief", "forgets Thief"]
    );
}

#[test]
fn a_noise_is_heard_as_far_as_it_carries_and_less_through_a_wall() {
    let listener = |id, name: &str, at, more: &str| {
        walker(
            id,
            name,
            at,
            &format!("  senses sight 0 {more}of thief\n  script tells\n"),
        )
    };
    let (_case, mut game) = play(
        "noise",
        &[],
        &(solid(2, "Wall", [7.0, 1.5, 0.0], [0.4, 3.0, 20.0])
            + &walker(
                9,
                "Thief",
                [0.0, 0.0, 0.0],
                "  tags thief\n  script noisy\n  param far number 10\n",
            )
            + &listener(10, "Near", [0.0, 0.0, 8.0], "")
            + &listener(11, "Far", [0.0, 0.0, 12.0], "")
            + &listener(12, "Walled", [8.0, 0.0, 0.0], "")
            + &listener(13, "Sharp", [0.0, 0.0, -12.0], "hearing 1.5 ")),
    );
    wait(&mut game, 30);
    let heard = |name| known(&game, name, "heard_at").is_some();
    assert_eq!(
        ["Near", "Far", "Walled", "Sharp"].map(heard),
        [true, false, false, true]
    );
    // It knows whose that was, as that is one it listens for, but has not seen it.
    let thief = ScriptValue::Entity(id(&game, "Thief"));
    assert_eq!(known(&game, "Near", "target"), Some(thief));
    assert_eq!(known(&game, "Near", "target_seen"), None);
    assert_eq!(known(&game, "Far", "target"), None);
    assert_eq!(printed(&mut game), ["hears Thief", "hears Thief"]);
    let sensed = game.world().sensed(id(&game, "Near"));
    assert_eq!(sensed.len(), 1);
    assert!(!sensed[0].seen && sensed[0].ago < 1.0, "{sensed:?}");
}

#[test]
fn who_has_little_health_flees_into_cover() {
    let mind = r#"{ "do": "first", "children": [
        { "do": "all", "when": ["target", "health < 20"], "keep": true, "children": [
            { "do": "find", "key": "cover", "within": [1, 14], "hidden_from": "target" },
            { "do": "go", "name": "Hide", "to": "cover", "speed": 5 },
            { "do": "wait", "seconds": 60 } ] },
        { "do": "wait", "name": "Stand", "seconds": 1, "again": "always" } ] }"#;
    // A block to hide behind on the side.
    let (_case, mut game) = play(
        "cover",
        &[("coward", mind)],
        &(solid(2, "Block", [5.0, 1.5, 0.0], [3.0, 3.0, 3.0])
            + &walker(
                10,
                "Coward",
                [0.0, 0.0, 6.0],
                "  mind coward\n  senses sight 20 angle 360 of wolf\n  property health number 100\n",
            )
            + &walker(11, "Wolf", [0.0, 0.0, -6.0], "  tags wolf\n")),
    );
    wait(&mut game, 90);
    assert_eq!(doing(&game, "Coward"), "Stand");
    let coward = id(&game, "Coward");
    let health = Some(ScriptValue::Number(10.0));
    game.world_mut()
        .set_property(coward, "health", health)
        .unwrap();
    until(&mut game, 30, "goes to hide", |game| {
        doing(game, "Coward") == "Hide"
    });
    until(&mut game, 600, "is there", |game| {
        let Some(ScriptValue::Vec3(cover)) = known(game, "Coward", "cover") else {
            return false;
        };
        position(game, "Coward").distance(Vec3::from_array(cover)) < 0.6
    });
    // From there nothing leads straight to the wolf.
    let (from, to) = (position(&game, "Coward"), position(&game, "Wolf"));
    let sees = |up: f32| {
        let (from, to) = (from + Vec3::Y * up, to + Vec3::Y * up);
        let ray = game_script::Ray {
            origin: from,
            direction: (to - from).normalize(),
            max_distance: from.distance(to),
            ignore: Some(coward),
        };
        let hit = game.world().raycast(ray);
        hit.is_some_and(|hit| hit.entity == id(&game, "Wolf"))
    };
    assert!(!sees(0.9) && !sees(1.6), "seen at {from:?}");
}

#[test]
fn one_that_goes_away_keeps_its_distance() {
    let mind = r#"{ "do": "first", "children": [
        { "do": "go", "name": "Away", "to": "target", "away": 12, "speed": 5, "when": ["target", "distance target < 7"], "keep": true },
        { "do": "nothing" } ] }"#;
    let (_case, mut game) = play(
        "away",
        &[("deer", mind)],
        &(walker(
            10,
            "Deer",
            [0.0, 0.0, 6.0],
            "  mind deer\n  senses sight 20 angle 360 of wolf\n",
        ) + &walker(11, "Wolf", [0.0, 0.0, -6.0], "  tags wolf\n")),
    );
    wait(&mut game, 120);
    assert!(
        position(&game, "Deer").distance(Vec3::new(0.0, 0.0, 6.0)) < 0.1,
        "it stays"
    );
    move_to(&mut game, "Wolf", [0.0, 0.0, 2.0]);
    let mut nearest = f32::MAX;
    until(&mut game, 600, "is away", |game| {
        nearest = nearest.min(distance(game, "Deer", "Wolf"));
        distance(game, "Deer", "Wolf") >= 12.0
    });
    assert!(nearest > 2.5, "it ran past the wolf: {nearest}");
}

#[test]
fn a_mind_has_the_script_do_things() {
    let mind = r#"{ "do": "all", "children": [
        { "do": "task", "task": "cannot", "counts": "inverted" },
        { "do": "task", "task": "strike", "with": 3, "during": [{ "task": "aim", "every": 0.25 }] },
        { "do": "set", "key": "tired", "value": true },
        { "do": "tell", "event": "done", "value": 7 },
        { "do": "task", "task": "long", "limit": 0.3, "counts": "success" },
        { "do": "wait", "name": "Rest", "seconds": 100 } ] }"#;
    let (_case, mut game) = play(
        "tasks",
        &[("work", mind)],
        &walker(
            10,
            "Worker",
            [0.0, 0.0, 0.0],
            "  mind work\n  script worker\n",
        ),
    );
    until(&mut game, 240, "is tired", |game| {
        known(game, "Worker", "tired").is_some()
    });
    assert_eq!(
        known(&game, "Worker", "tired"),
        Some(ScriptValue::Bool(true))
    );
    wait(&mut game, 90);
    let said = printed(&mut game);
    let aims = said.iter().filter(|line| *line == "aims").count();
    assert!((2..=4).contains(&aims), "{said:?}");
    let rest: Vec<&String> = said.iter().filter(|line| *line != "aims").collect();
    assert_eq!(rest, ["struck 3", "long", "done 7 true"]);
    // What is told is heard in the next step. The last one waits, and the long one was stopped by its limit.
    assert_eq!(doing(&game, "Worker"), "Rest");
}

#[test]
fn a_mind_that_asks_for_what_is_not_there_says_so_once() {
    let mind = r#"{ "do": "first", "children": [
        { "do": "task", "task": "dance" },
        { "do": "play", "clip": "wave" },
        { "do": "wait", "seconds": 0.1 } ] }"#;
    let (_case, mut game) = play(
        "missing",
        &[("work", mind)],
        &walker(
            10,
            "Worker",
            [0.0, 0.0, 0.0],
            "  mind work\n  script worker\n",
        ),
    );
    wait(&mut game, 120);
    let log = game.world_mut().take_log();
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(log[0].1.contains("mind of `Worker`") && log[0].1.contains("`dance`"));
}

#[test]
fn a_mind_of_several_files_and_one_that_is_exchanged() {
    let outer = r#"{ "do": "all", "children": [
        { "do": "mind", "name": "Inner", "file": "sit.bsmind" } ] }"#;
    let sit = r#"{ "do": "wait", "name": "Sit", "seconds": 1000 }"#;
    let rest = r#"{ "do": "wait", "name": "Rest", "seconds": 1000 }"#;
    let (_case, mut game) = play(
        "several",
        &[("outer", outer), ("sit", sit), ("rest", rest)],
        &walker(
            10,
            "One",
            [0.0, 0.0, 0.0],
            "  mind outer\n  script turncoat\n",
        ),
    );
    wait(&mut game, 60);
    let said = printed(&mut game);
    assert_eq!(said, ["Sit", "Rest", ""]);
}

#[test]
fn a_level_with_a_wrong_mind_says_what_is_wrong() {
    for (name, mind, says) in [
        ("loop", r#"{ "do": "mind", "file": "one.bsmind" }"#, "one"),
        (
            "file",
            r#"{ "do": "mind", "file": "two.bsmind" }"#,
            "two.bsmind",
        ),
        ("sound", r#"{ "do": "sound", "sound": "bang" }"#, "bang"),
        ("word", r#"{ "do": "fly" }"#, "fly"),
    ] {
        let one = walker(10, "One", [0.0, 0.0, 0.0], "  mind one\n");
        let case = Case::new(&format!("wrong-{name}"), &[("one", mind)], &one);
        let error = match Project::open(&case.level) {
            Ok(project) => Game::new(project, GameOptions::default())
                .err()
                .map(|error| error.to_string()),
            Err(error) => Some(error.to_string()),
        };
        let error = error.unwrap_or_else(|| panic!("{name} is wrong"));
        assert!(error.contains(says), "{name}: {error}");
    }
}

#[test]
fn what_is_known_lives_in_the_saved_game_and_the_mind_begins_anew() {
    let entities = walker(
        10,
        "Guard",
        [0.0, 0.0, 6.0],
        "  mind guard\n  senses sight 14 angle 100 of thief\n",
    ) + &walker(11, "Thief", [0.0, 0.0, -6.0], "  tags thief\n");
    let case = Case::new("saved", &[("guard", GUARD)], &entities);
    let data = case.folder.0.join("data");
    let load = || {
        let options = GameOptions {
            saves: Saves::open(&data, "one").unwrap(),
            ..GameOptions::default()
        };
        Game::new(Project::open(&case.level).unwrap(), options).unwrap()
    };
    let mut game = load();
    until(&mut game, 120, "runs", |game| {
        doing(game, "Guard").contains("Chase") && distance(game, "Guard", "Thief") < 9.0
    });
    let target = known(&game, "Guard", "target");
    let there = position(&game, "Guard");
    game.save().unwrap();
    drop(game);
    let mut game = load();
    assert!(position(&game, "Guard").distance(there) < 0.1);
    assert_eq!(known(&game, "Guard", "target"), target);
    until(&mut game, 300, "arrives", |game| {
        distance(game, "Guard", "Thief") < 1.6
    });
}

#[test]
fn only_the_server_thinks_and_guests_see_it() {
    let entities = walker(
        10,
        "Guard",
        [0.0, 0.0, 6.0],
        "  mind guard\n  senses sight 14 angle 100 of thief\n",
    ) + &walker(11, "Thief", [0.0, 0.0, -5.0], "  tags thief\n");
    let settings = NetSettings::default();
    let mut table = Table::build("minds", no_line(), settings, None, |folder| {
        let assets = files(folder, &[("guard", GUARD)]);
        folder.level("arena", &net::pairs(&assets), &body(&entities))
    });
    table.join(1);
    table.until(900, "the guest plays", |table| {
        table.guests[0].world().find_by_name("Guard").is_some()
    });
    table.until(300, "runs", |table| {
        assert_eq!(doing(&table.guests[0], "Guard"), "");
        doing(&table.server, "Guard") == "Chase"
    });
    table.until(900, "is there", |table| {
        distance(&table.server, "Guard", "Thief") < 1.6
    });
    table.wait(60);
    let (server, guest) = (&table.server, &table.guests[0]);
    assert!(position(server, "Guard").distance(position(guest, "Guard")) < 0.1);
    assert_eq!(guest.world().walking(id(guest, "Guard")), Walking::Idle);
}

/// Many guards of two sides, who all look out for each other.
#[test]
fn a_crowd_thinks_within_half_a_step_without_optimization() {
    let mut entities = String::new();
    for i in 0..400u64 {
        let side = i % 2;
        let (x, z) = ((i % 20) as f32 * 1.9 - 18.0, (i / 20) as f32 * 1.9 - 18.0);
        let (own, other) = (
            ["red", "blue"][side as usize],
            ["blue", "red"][side as usize],
        );
        entities += &walker(
            10 + i,
            &format!("G{i}"),
            [x, 0.0, z],
            &format!("  mind guard\n  senses sight 14 angle 120 of {other}\n  tags {own}\n"),
        );
    }
    // They stand and look: what counts here is what thinking costs, not walking.
    let mind = r#"{ "do": "first", "children": [
        { "do": "wait", "name": "Far", "seconds": 1, "when": ["target", "distance target > 5"] },
        { "do": "wait", "name": "Near", "seconds": 1, "when": ["target", "sees target"] },
        { "do": "wait", "seconds": 1 } ] }"#;
    let case = Case::new("crowd", &[("guard", mind)], &entities);
    // All on this thread, whose own time can be told from that of the others on this computer.
    let options = GameOptions {
        pool: Pool::one(),
        ..GameOptions::default()
    };
    let mut game = Game::new(Project::open(&case.level).unwrap(), options).unwrap();
    wait(&mut game, 60);
    let targets = (0..400).filter(|i| known(&game, &format!("G{i}"), "target").is_some());
    assert!(targets.count() > 300);
    game.count_own_costs();
    // Everything comes round once a second. Other programs still slow down memory and share the
    // processor's cores, so the second that they disturbed least is the closest to what minds cost.
    let second = |game: &mut Game| {
        game.take_costs();
        wait(game, 60);
        let costs = game.take_costs();
        let minds = costs.parts.iter().find(|part| part.0 == "minds");
        minds.unwrap().1.as_secs_f64() / 60.0
    };
    let seconds: [f64; 4] = std::array::from_fn(|_| second(&mut game));
    let each = seconds.into_iter().fold(f64::MAX, f64::min);
    println!("400 minds take {:.2} ms of a step", each * 1e3);
    assert!(each < STEP / 2.0, "{each} s");
}

/// The example: a pebble brings a watchman, and whoever runs into the yard is caught.
#[test]
fn the_night_watch_catches_a_loud_thief() {
    let yard = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/night_watch");
    let level = yard.join("levels/yard.bslevel");
    rehearse(Source::Level(&level), &yard.join("rehearsals/caught.txt")).unwrap();

    // While nobody comes, they go about, and what they are at can be watched.
    let mut game = start(&level);
    wait(&mut game, 120);
    let mind = "watchman";
    let world = game.world();
    let all = world.who_thinks(mind);
    assert_eq!(all.len(), 3);
    let names: BTreeSet<&String> = all.iter().map(|(_, name)| name).collect();
    assert_eq!(names.len(), 3, "{names:?}");
    for (id, _) in &all {
        let report = world.watch_mind(*id, mind).unwrap();
        assert!(report.nodes[0].running, "{:?}", world.doing(*id));
        assert!(report.known.iter().any(|(name, _)| name == "post"));
        assert!(report.nodes.iter().filter(|node| node.running).count() > 2);
    }
    assert!(world.who_thinks("nothing").is_empty());
}
