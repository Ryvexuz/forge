//! Walkers in whole levels: real files, scripts and physics.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use foundation::vec::Vec3;
use game_runtime::world::{
    Game, GameOptions, NetSettings, PACKAGE_MANIFEST, Player, Project, STEP, Source, export, smoke,
};
use game_script::{GameHost as _, NavHost as _, Walking};
use threads::Pool;

use crate::net::{self, Table, no_line};
use crate::support::{Folder, position, start, step, wait};

/// Walks where its parameter says and tells how it went.
const GOER: &str = r#"
    local P = parameters({ to = vector.zero, speed = 4 })
    function start() entity:walk_to(P.to, { speed = P.speed }) end
    function on_arrived() print("arrived") end
    function on_unreachable() print("unreachable") end
"#;
/// The same, and takes itself across links.
const JUMPER: &str = r#"
    local P = parameters({ to = vector.zero })
    function start() entity:walk_to(P.to) end
    function on_link(from, to)
        print("link")
        entity.position = to
    end
    function on_arrived() print("arrived") end
"#;
/// Sends everybody with the tag `flock` to one side.
const FLOCK: &str = r#"
    function start()
        assert(nav.group(world.find_all("flock"), vector.create(10, 0, 0)))
    end
"#;
/// Asks for one way twice, once without holding up the step.
const ASKER: &str = r#"
    function start()
        task.spawn(function()
            local from, to = vector.create(-6, 0, 0), vector.create(6, 0, 0)
            local now, reaches = nav.path(from, to)
            local later, also = nav.path_async(from, to)
            local same = #now == #later
            for i, point in now do same = same and later[i] == point end
            print(`asked {same} {reaches} {also} {#later > 2}`)
        end)
    end
"#;
/// Says in every step where to go, to a place that sways, as one that chases does.
const CHASER: &str = r#"
    local P = parameters({ to = vector.zero })
    local t = 0
    function fixed_update(dt)
        t += dt
        entity:walk_to(P.to + vector.create(0, 0, math.sin(t * 3) * 0.6))
    end
    function on_unreachable() print(`no way, {entity.walking}`) end
"#;
const SCRIPTS: [(&str, &str); 5] = [
    ("goer", GOER),
    ("jumper", JUMPER),
    ("flock", FLOCK),
    ("asker", ASKER),
    ("chaser", CHASER),
];

const NAVIGATION: &str = "navigation radius 0.4 height 1.8 climb 0.35 slope 50";

/// A box that nothing moves.
fn solid(id: u64, name: &str, at: [f32; 3], size: [f32; 3]) -> String {
    format!(
        "entity {id} \"{name}\"\n  position {} {} {}\n  collider box {} {} {} static\n",
        at[0], at[1], at[2], size[0], size[1], size[2]
    )
}

/// A character that stands with its feet where its position is.
fn walker(id: u64, name: &str, at: [f32; 3], rest: &str) -> String {
    format!(
        "entity {id} \"{name}\"\n  position {} {} {}\n  \
         collider capsule 0.3 1.8 character 70 offset 0 0.9 0\n  walker speed 4\n{rest}",
        at[0], at[1], at[2]
    )
}

fn goer(to: [f32; 3]) -> String {
    format!(
        "  script goer\n  param to vec3 {} {} {}\n",
        to[0], to[1], to[2]
    )
}

/// A floor of 30 m by 22 m around the origin.
fn floor() -> String {
    solid(1, "Floor", [0.0, -0.5, 0.0], [30.0, 1.0, 22.0])
}

struct Case {
    _folder: Folder,
    level: PathBuf,
}

impl Case {
    fn new(name: &str, world: &str, body: &str) -> Self {
        let folder = Folder::new(&format!("walk-{name}"));
        let assets = net::write_scripts(&folder, &SCRIPTS);
        let body = format!("world\n  size 400 60 400\n  {NAVIGATION}\n  {world}\n{body}");
        let level = folder.level("walk", &net::pairs(&assets), &body);
        Self {
            _folder: folder,
            level,
        }
    }

    fn start(&self) -> Game {
        start(&self.level)
    }

    fn start_with(&self, threads: usize) -> Game {
        let options = GameOptions {
            pool: Pool::new(threads),
            ..GameOptions::default()
        };
        Game::new(Project::open(&self.level).unwrap(), options).unwrap()
    }
}

fn id(game: &Game, name: &str) -> u64 {
    game.world().find_by_name(name).unwrap()
}

fn walking(game: &Game, name: &str) -> Walking {
    game.world().walking(id(game, name))
}

/// Goes on until `done`, watching every step.
#[track_caller]
fn until(game: &mut Game, steps: usize, what: &str, mut done: impl FnMut(&Game) -> bool) {
    for _ in 0..steps {
        if done(game) {
            return;
        }
        step(game);
    }
    panic!("not after {steps} steps: {what}");
}

fn move_to(game: &mut Game, name: &str, at: [f32; 3]) {
    let id = id(game, name);
    let mut place = game.world().transform(id).unwrap();
    place.translation = Vec3::from_array(at);
    game.world_mut().set_transform(id, place).unwrap();
}

fn near(game: &Game, name: &str, x: f32, z: f32, within: f32) -> bool {
    let at = position(game, name);
    (at.x - x).hypot(at.z - z) < within
}

#[test]
fn a_walker_goes_around_a_wall() {
    let wall = solid(2, "Wall", [0.0, 1.0, 0.0], [0.5, 2.0, 10.0]);
    let body = floor() + &wall + &walker(10, "W", [-6.0, 0.0, 0.0], &goer([6.0, 0.0, 0.0]));
    let case = Case::new("wall", "", &body);
    let mut game = case.start();
    let mut widest = 0.0f32;
    until(&mut game, 600, "arrives", |game| {
        let at = position(game, "W");
        assert!(at.y.abs() < 0.3, "{at:?}");
        // Never inside the wall.
        assert!(!(at.x.abs() < 0.5 && at.z.abs() < 5.2), "{at:?}");
        widest = widest.max(at.z.abs());
        walking(game, "W") == Walking::Arrived
    });
    assert!(widest > 5.3, "it went around the end: {widest}");
    assert!(
        near(&game, "W", 6.0, 0.0, 0.3),
        "{:?}",
        position(&game, "W")
    );
    step(&mut game);
    assert_eq!(net::printed(&mut game), ["arrived"]);
    // It faces where it went and stands still.
    let at = position(&game, "W");
    wait(&mut game, 30);
    assert!(at.distance(position(&game, "W")) < 0.05);
}

#[test]
fn a_door_that_opens_lets_a_waiting_walker_through() {
    let walls = solid(2, "North", [0.0, 1.0, -6.0], [0.5, 2.0, 10.0])
        + &solid(3, "South", [0.0, 1.0, 6.0], [0.5, 2.0, 10.0]);
    let door = "entity 4 \"Door\"\n  position 0 1 0\n  collider box 0.5 2 2 kinematic\n";
    let body = floor() + &walls + door + &walker(10, "W", [-6.0, 0.0, 0.0], &goer([6.0, 0.0, 0.0]));
    let case = Case::new("door", "", &body);
    let mut game = case.start();
    until(&mut game, 600, "gives up at the door", |game| {
        walking(game, "W") == Walking::Unreachable && near(game, "W", -0.7, 0.0, 0.8)
    });
    wait(&mut game, 60);
    assert!(position(&game, "W").x < 0.0);
    assert_eq!(net::printed(&mut game), ["unreachable"]);
    // The door slides into the wall.
    move_to(&mut game, "Door", [0.0, 1.0, 2.2]);
    until(&mut game, 600, "gets through", |game| {
        walking(game, "W") == Walking::Arrived
    });
    assert!(
        near(&game, "W", 6.0, 0.0, 0.3),
        "{:?}",
        position(&game, "W")
    );
    step(&mut game);
    assert_eq!(net::printed(&mut game), ["arrived"]);
}

/// Two floors with a gap of 4 m between them and a link across it.
fn islands(script: &str) -> String {
    solid(1, "West", [-7.0, -0.5, 0.0], [10.0, 1.0, 8.0])
        + &solid(2, "East", [7.0, -0.5, 0.0], [10.0, 1.0, 8.0])
        + "entity 3 \"Jump\"\n  position -2.6 0 0\n  nav-link end 5.2 0 0\n"
        + &walker(10, "W", [-8.0, 0.0, 0.0], script)
}

#[test]
fn a_walker_takes_a_link() {
    let case = Case::new("link", "", &islands(&goer([8.0, 0.0, 0.0])));
    let mut game = case.start();
    let mut highest = 0.0f32;
    let mut crossed = false;
    until(&mut game, 600, "arrives", |game| {
        let at = position(game, "W");
        assert!(at.y > -0.2, "it fell at {at:?}");
        if at.x.abs() < 1.5 {
            highest = highest.max(at.y);
            crossed |= walking(game, "W") == Walking::OnLink;
        }
        walking(game, "W") == Walking::Arrived
    });
    assert!(crossed && highest > 0.5, "it jumped: {highest}");
    assert!(near(&game, "W", 8.0, 0.0, 0.3));
}

#[test]
fn a_script_can_cross_a_link_itself() {
    let script = "  script jumper\n  param to vec3 8 0 0\n";
    let case = Case::new("jumper", "", &islands(script));
    let mut game = case.start();
    until(&mut game, 600, "arrives", |game| {
        assert!(position(game, "W").y > -0.2);
        walking(game, "W") == Walking::Arrived
    });
    step(&mut game);
    assert_eq!(net::printed(&mut game), ["link", "arrived"]);
}

/// Fifty walkers on the west side of a wall with one doorway, 2 m wide.
fn crowd() -> String {
    let mut body = floor()
        + &solid(2, "North", [0.0, 1.0, -6.0], [0.5, 2.0, 10.0])
        + &solid(3, "South", [0.0, 1.0, 6.0], [0.5, 2.0, 10.0])
        + "entity 4 \"Herd\"\n  script flock\n";
    for n in 0..50u32 {
        let at = [-4.0 - (n % 10) as f32, 0.0, (n / 10) as f32 * 1.2 - 2.4];
        let _ = writeln!(
            body,
            "{}  tags flock",
            walker(100 + u64::from(n), &format!("W{n}"), at, "")
        );
    }
    body
}

fn through(game: &Game) -> usize {
    (0..50)
        .filter(|n| position(game, &format!("W{n}")).x > 0.5)
        .count()
}

#[test]
fn fifty_walkers_get_through_a_doorway() {
    let case = Case::new("flock", "", &crowd());
    let mut game = case.start();
    until(&mut game, 2400, "all are through", |game| {
        through(game) == 50
    });
    until(&mut game, 1200, "all arrive", |game| {
        (0..50).all(|n| walking(game, &format!("W{n}")) == Walking::Arrived)
    });
    // Around the point, not on top of each other.
    for n in 0..50 {
        let at = position(&game, &format!("W{n}"));
        assert!(at.x > 0.5 && (at.x - 10.0).hypot(at.z) < 6.0, "{n}: {at:?}");
        for other in n + 1..50 {
            let gap = at.distance(position(&game, &format!("W{other}")));
            assert!(gap > 0.45, "{n} and {other}: {gap}");
        }
    }
}

#[test]
fn the_number_of_threads_changes_nothing() {
    let case = Case::new("threads", "", &crowd());
    let run = |threads| {
        let mut game = case.start_with(threads);
        wait(&mut game, 400);
        game.checksum()
    };
    let one = run(1);
    assert_eq!(one, run(4));
    assert_eq!(one, run(1));
}

#[test]
fn what_cannot_be_reached_is_said_and_the_walker_comes_close() {
    let mut body = floor() + &walker(10, "W", [-6.0, 0.0, 0.0], &goer([6.0, 0.0, 0.0]));
    // A closed room around the goal.
    for (n, (at, size)) in [
        ([4.0, 1.0, 0.0], [0.5, 2.0, 4.5]),
        ([8.0, 1.0, 0.0], [0.5, 2.0, 4.5]),
        ([6.0, 1.0, -2.0], [4.5, 2.0, 0.5]),
        ([6.0, 1.0, 2.0], [4.5, 2.0, 0.5]),
    ]
    .into_iter()
    .enumerate()
    {
        body += &solid(20 + n as u64, &format!("Room {n}"), at, size);
    }
    let case = Case::new("closed", "", &body);
    let mut game = case.start();
    // The room is the same on every side, so any of them is as close as it gets.
    until(&mut game, 600, "stands at a wall", |game| {
        walking(game, "W") == Walking::Unreachable && near(game, "W", 6.0, 0.0, 3.6)
    });
    wait(&mut game, 30);
    assert_eq!(net::printed(&mut game), ["unreachable"]);
    let w = id(&game, "W");
    game.world_mut().stop_walking(w).unwrap();
    assert_eq!(walking(&game, "W"), Walking::Idle);
}

#[test]
fn a_follower_stays_with_what_moves() {
    let target = "entity 2 \"Target\"\n  position -4 0.5 -6\n  collider box 1 1 1 kinematic\n";
    let body = floor() + target + &walker(10, "W", [-8.0, 0.0, 0.0], "");
    let case = Case::new("follow", "", &body);
    let mut game = case.start();
    let (w, target) = (id(&game, "W"), id(&game, "Target"));
    assert!(
        game.world_mut()
            .follow(w, target, 1.5, Default::default())
            .unwrap()
    );
    for n in 0..360 {
        let x = -4.0 + 12.0 * n as f32 / 360.0;
        move_to(&mut game, "Target", [x, 0.5, -6.0]);
        step(&mut game);
    }
    until(&mut game, 300, "catches up", |game| {
        walking(game, "W") == Walking::Arrived
    });
    let gap = position(&game, "W") - position(&game, "Target");
    assert!(gap.x.hypot(gap.z) < 3.0, "{gap:?}");
    // It sets off again when the target goes on.
    move_to(&mut game, "Target", [-8.0, 0.5, 6.0]);
    until(&mut game, 600, "follows back", |game| {
        near(game, "W", -8.0, 6.0, 3.0) && walking(game, "W") == Walking::Arrived
    });
}

const EYE: &str = "entity 2 \"Eye\"\n  always\n  camera fov 60 near 0.1 far 500 active\n";

/// Plates of 16 m along x in a world that is loaded in parts, and a camera that keeps its
/// surroundings loaded.
fn plates(rest: &str) -> String {
    let mut body = format!("{EYE}  position 8 4 8\n");
    for n in 0..40 {
        body += &solid(
            100 + n,
            &format!("Plate {n}"),
            [n as f32 * 16.0 + 8.0, -0.5, 8.0],
            [16.0, 1.0, 16.0],
        );
    }
    body + rest
}

#[test]
fn a_walker_crosses_parts_that_load_as_it_goes() {
    let script = "  script goer\n  param to vec3 300 0 8\n  param speed number 10\n";
    let body = plates(&walker(
        10,
        "W",
        [8.0, 0.0, 8.0],
        &format!("  always\n{script}"),
    ));
    // The camera goes with the walker, so that parts load ahead of it.
    let body = body.replace(EYE, &format!("{EYE}  parent 10\n"));
    let case = Case::new("parts", "parts 16 reach 48", &body);
    let mut game = case.start();
    step(&mut game);
    // The goal is beyond what is loaded.
    assert!(game.world().find_by_name("Plate 18").is_none());
    until(&mut game, 3000, "arrives", |game| {
        let at = position(game, "W");
        assert!(at.y.abs() < 0.3, "it fell at {at:?}");
        walking(game, "W") == Walking::Arrived
    });
    assert!(
        near(&game, "W", 300.0, 8.0, 0.3),
        "{:?}",
        position(&game, "W")
    );
    step(&mut game);
    assert_eq!(net::printed(&mut game), ["arrived"]);
}

#[test]
fn a_walk_is_remembered_while_the_walker_sleeps() {
    let script = "  script goer\n  param to vec3 60 0 8\n  param speed number 8\n";
    let body = plates(&walker(10, "W", [8.0, 0.0, 8.0], script));
    let case = Case::new("sleep", "parts 16 reach 48", &body);
    let mut game = case.start();
    step(&mut game);
    until(&mut game, 300, "sets off", |game| {
        position(game, "W").x > 20.0
    });
    move_to(&mut game, "Eye", [600.0, 4.0, 8.0]);
    until(&mut game, 300, "sleeps", |game| {
        game.world().find_by_name("W").is_none()
    });
    wait(&mut game, 120);
    move_to(&mut game, "Eye", [40.0, 4.0, 8.0]);
    until(&mut game, 300, "wakes", |game| {
        game.world().find_by_name("W").is_some()
    });
    let back = position(&game, "W");
    assert!(back.x > 20.0 && back.x < 55.0, "{back:?}");
    until(&mut game, 600, "arrives", |game| {
        walking(game, "W") == Walking::Arrived
    });
    assert!(
        near(&game, "W", 60.0, 8.0, 0.3),
        "{:?}",
        position(&game, "W")
    );
}

/// Runs a game as one that is played: surfaces and terrain are built beside the step, and a frame
/// may pass without one.
#[track_caller]
fn play_until(game: &mut Game, what: &str, mut done: impl FnMut(&Game) -> bool) {
    let start = Instant::now();
    while !done(game) {
        assert!(start.elapsed() < Duration::from_secs(60), "{what}");
        if game.frame(STEP).unwrap() == 0 {
            std::thread::sleep(Duration::from_millis(1));
        }
        let faults = game.take_faults();
        assert!(faults.is_empty(), "{}", faults[0]);
    }
}

#[test]
fn a_played_game_builds_surfaces_beside_the_step() {
    let played = |case: &Case| {
        let options = GameOptions {
            smooth: true,
            ..GameOptions::default()
        };
        Game::new(Project::open(&case.level).unwrap(), options).unwrap()
    };
    let arrived = |game: &Game| {
        let w = game.world().find_by_name("W");
        w.is_some_and(|w| game.world().walking(w) == Walking::Arrived)
    };
    // A whole level.
    let wall = solid(2, "Wall", [0.0, 1.0, 0.0], [0.5, 2.0, 10.0]);
    let body = floor() + &wall + &walker(10, "W", [-6.0, 0.0, 0.0], &goer([6.0, 0.0, 0.0]));
    let mut game = played(&Case::new("played", "", &body));
    play_until(&mut game, "goes around the wall", arrived);
    assert!(near(&game, "W", 6.0, 0.0, 0.3));

    // Terrain that is cut square by square as the walker goes.
    let mut terrain = "terrain\n  size 400\n  heights 65 65\n".to_owned();
    for row in 0..65 {
        let _ = writeln!(terrain, "  row {row}{}", " 0".repeat(65));
    }
    let script = "  always\n  script goer\n  param to vec3 150 0 8\n  param speed number 10\n";
    let eye = format!("{EYE}  parent 10\n");
    let body = terrain + &walker(10, "W", [8.0, 0.0, 8.0], script) + &eye;
    let case = Case::new("played-parts", "parts 16 reach 48", &body);
    let mut game = played(&case);
    play_until(&mut game, "crosses the parts", |game| {
        if game.world().find_by_name("W").is_some() {
            let at = position(game, "W");
            assert!(at.y.abs() < 0.3, "it fell at {at:?}");
        }
        arrived(game)
    });
    assert!(
        near(&game, "W", 150.0, 8.0, 0.3),
        "{:?}",
        position(&game, "W")
    );
}

#[test]
fn players_see_the_server_walk() {
    let body = format!(
        "world\n  size 100 20 100\n  {NAVIGATION}\n{}{}",
        floor(),
        walker(10, "W", [-6.0, 0.0, 0.0], &goer([6.0, 0.0, 4.0]))
    );
    let settings = NetSettings::default();
    let mut table = Table::new("walk", no_line(), settings, None, &SCRIPTS, &body);
    table.join(1);
    table.until(900, "the guest plays", |table| {
        table.guests[0].world().find_by_name("W").is_some()
    });
    table.until(900, "arrives", |table| {
        walking(&table.server, "W") == Walking::Arrived
    });
    table.wait(60);
    let there = position(&table.server, "W");
    let seen = position(&table.guests[0], "W");
    assert!(there.distance(seen) < 0.1, "{there:?} {seen:?}");
    assert!(near(&table.guests[0], "W", 6.0, 4.0, 0.3));
    // The guest does not think for it.
    assert_eq!(walking(&table.guests[0], "W"), Walking::Idle);
}

#[test]
fn a_walker_told_in_every_step_to_go_where_it_cannot_stands_still() {
    let body = floor()
        + &solid(2, "Wall", [0.0, 1.0, 0.0], [0.5, 2.0, 22.0])
        + &walker(
            10,
            "W",
            [-6.0, 0.0, 0.0],
            "  script chaser\n  param to vec3 6 0 0\n",
        );
    let case = Case::new("chaser", "", &body);
    let mut game = case.start();
    wait(&mut game, 300);
    assert_eq!(walking(&game, "W"), Walking::Unreachable);
    let stood = position(&game, "W");
    assert!(stood.x < -0.5 && stood.x > -2.0, "{stood:?}");
    for _ in 0..300 {
        step(&mut game);
        assert_eq!(walking(&game, "W"), Walking::Unreachable);
    }
    assert!(position(&game, "W").distance(stood) < 0.05);
    assert_eq!(net::printed(&mut game), ["no way, unreachable"]);
}

#[test]
fn a_script_can_wait_for_a_way_without_holding_up_the_step() {
    let body = floor()
        + &solid(2, "Wall", [0.0, 1.0, 0.0], [0.5, 2.0, 12.0])
        + "entity 3 \"Asker\"\n  script asker\n";
    let case = Case::new("asked", "", &body);
    let mut game = case.start();
    wait(&mut game, 30);
    assert_eq!(net::printed(&mut game), ["asked true true true true"]);
}

#[test]
fn a_walk_lives_in_the_saved_game_and_the_drawing_shows_it() {
    let body = floor()
        + "entity 3 \"Jump\"\n  position -2 0 8\n  nav-link end 4 0 0\n"
        + &walker(10, "W", [-6.0, 0.0, 0.0], &goer([6.0, 0.0, 0.0]));
    let case = Case::new("drawing", "", &body);
    let mut game = case.start();
    wait(&mut game, 30);
    let drawing = game.world().navigation_drawing(0).unwrap();
    assert!(!drawing.triangles.is_empty());
    assert_eq!(drawing.links.len(), 1);
    assert!(drawing.links[0].2, "the link has ground at both ends");
    let (walker, path) = &drawing.paths[0];
    assert_eq!(*walker, id(&game, "W"));
    assert!(path.len() >= 2 && path.last().unwrap().distance(Vec3::new(6.0, 0.0, 0.0)) < 0.5);
    assert!(game.world().navigation_drawing(1).is_none());
}

/// The built tiles in a folder, by the names of their files.
fn tiles(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    let entries = fs::read_dir(folder).into_iter().flatten();
    let files = entries.map(|entry| {
        let entry = entry.unwrap();
        (entry.file_name().into_string().unwrap(), entry.path())
    });
    let tiles = files.filter(|(name, _)| name.ends_with(".made"));
    tiles
        .map(|(name, path)| (name, fs::read(path).unwrap()))
        .collect()
}

/// Where a walker goes around a wall of this length, step by step.
fn around(name: &str, wall: f32) -> Case {
    let wall = solid(2, "Wall", [0.0, 1.0, 0.0], [0.5, 2.0, wall]);
    let body = floor() + &wall + &walker(10, "W", [-6.0, 0.0, 0.0], &goer([6.0, 0.0, 0.0]));
    Case::new(name, "", &body)
}

fn way_of(case: &Case) -> Vec<Vec3> {
    let mut game = case.start();
    (0..240)
        .map(|_| {
            step(&mut game);
            position(&game, "W")
        })
        .collect()
}

/// The surfaces are kept with the compressed pictures of the project, and the next start takes
/// them from there.
#[test]
fn surfaces_are_built_once_and_taken_from_then_on() {
    let case = around("kept", 10.0);
    let root = case.level.parent().unwrap().parent().unwrap().to_path_buf();
    let (own, brought) = (root.join(".broadsword/pictures"), root.join("packed"));
    let first = way_of(&case);
    let kept = tiles(&own);
    assert!(kept.len() > 2, "{}", kept.len());

    // Where a game brings them, nothing has to be built, and so nothing is written.
    fs::rename(&own, &brought).unwrap();
    assert_eq!(way_of(&case), first);
    assert_eq!(tiles(&own), BTreeMap::new());

    // Damaged ones are built again, as they were.
    for name in kept.keys() {
        fs::write(brought.join(name), b"something else").unwrap();
    }
    assert_eq!(way_of(&case), first);
    assert_eq!(tiles(&own), kept);

    // A longer wall gives new tiles where it lies.
    let level = fs::read_to_string(&case.level).unwrap();
    let longer = level.replace(
        "collider box 0.5 2 10 static",
        "collider box 0.5 2 12 static",
    );
    assert_ne!(level, longer);
    fs::write(&case.level, longer).unwrap();
    assert_ne!(way_of(&case), first);
    let now = tiles(&own);
    assert!(now.len() > kept.len(), "{} and {}", now.len(), kept.len());
}

/// What a script pushes around is not written down.
#[test]
fn what_moves_in_a_game_leaves_no_tiles_behind() {
    let door = "entity 4 \"Door\"\n  position 0 1 0\n  collider box 0.5 2 2 kinematic\n";
    let body = floor() + door + &walker(10, "W", [-6.0, 0.0, 0.0], &goer([6.0, 0.0, 0.0]));
    let case = Case::new("pushed", "", &body);
    let root = case.level.parent().unwrap().parent().unwrap().to_path_buf();
    let mut game = case.start();
    wait(&mut game, 5);
    drop(game);
    let at_start = tiles(&root.join(".broadsword/pictures"));
    assert!(!at_start.is_empty());

    game = case.start();
    for place in 1..6 {
        move_to(&mut game, "Door", [0.0, 1.0, place as f32]);
        // It has rested, and is ground again where it is now.
        wait(&mut game, 30);
    }
    drop(game);
    assert_eq!(tiles(&root.join(".broadsword/pictures")), at_start);
}

#[test]
fn an_exported_game_brings_its_surfaces() {
    let case = around("brought", 10.0);
    let target = case._folder.0.join("out/game");
    let project = Project::open(&case.level).unwrap();
    let player = Player {
        program: PathBuf::from(env!("CARGO_BIN_EXE_broadsword-game")),
        sdl3: None,
        pictures: false,
    };
    let package = export(&project, &target, "walk", &player).unwrap();
    let brought = tiles(&target.join("packed"));
    assert!(brought.len() > 2, "{}", brought.len());
    assert!(package.paths().any(|path| path.ends_with(".made")));
    let manifest = target.join(PACKAGE_MANIFEST);
    smoke(Source::Package(&manifest), 30).unwrap();
    // It built none of its own.
    assert_eq!(tiles(&target.join(".broadsword/pictures")), BTreeMap::new());
}
