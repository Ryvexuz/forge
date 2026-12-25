//! Ground of its own file, that comes in tiles around whoever needs it.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, Project, STEP};
use game_script::{GameHost as _, NavHost as _, Ray, ScriptValue, Walking};
use live_link::land::Land;

use crate::breaking::pieces;
use crate::limp::{around, corners};
use crate::support::{Folder, cube, key_and_door, position, start, step, wait};

const TILES: usize = 16;
/// Metres and cells along a side.
const SIDE: f32 = 2048.0;

const WALKER: &str = r#"
function control(dt)
    local way = entity:get("way") or vector.zero
    entity.velocity = way + vector.create(0, entity.velocity.y, 0)
end
"#;

/// Something that comes apart after a second.
const FALLS: &str = "function start() task.delay(1, function() entity:shatter() end) end";

/// Somebody who loses all strength after a second.
const DROPS: &str = "function start() task.delay(1, function() entity:go_limp() end) end";

pub fn height(x: f32, z: f32) -> f32 {
    8.0 * (x / 60.0).sin() * (z / 45.0).cos() + 0.01 * x
}

/// Where the ground has a square hole.
pub fn hole(x: f32, z: f32) -> bool {
    (400.0..404.0).contains(&x) && (0.0..4.0).contains(&z)
}

/// A level of 2 by 2 km on such ground.
fn level(folder: &Folder, body: &str) -> PathBuf {
    level_with(folder, "", &[], body)
}

pub fn level_with(folder: &Folder, world: &str, files: &[(&str, &str)], body: &str) -> PathBuf {
    folder.write("walker.luau", WALKER.as_bytes());
    let place = |point: usize| point as f32 - SIDE / 2.0;
    Land::build(
        &folder.0.join("wide.land"),
        TILES,
        2,
        2,
        |column, row, to| {
            let (x, z) = (place(column), place(row));
            *to.height = height(x, z);
            *to.hole = hole(x, z);
            if x > 0.0 {
                to.shares.copy_from_slice(&[55, 200]);
            }
        },
    )
    .unwrap();
    folder.write("falls.luau", FALLS.as_bytes());
    folder.write("cube.glb", &cube(6));
    folder.write("drops.luau", DROPS.as_bytes());
    let model = std::fs::read(key_and_door().join("models/player.glb")).unwrap();
    folder.write("figure.glb", &model);
    let own = [
        ("drops", "drops.luau"),
        ("figure", "figure.glb"),
        ("walker", "walker.luau"),
        ("falls", "falls.luau"),
        ("cube", "cube.glb"),
        ("wide", "wide.land"),
    ];
    let assets = [&own, files].concat();
    let text = format!(
        "world\n  size {SIDE} 200 {SIDE}\n  {world}\n\
         terrain\n  size {SIDE}\n  file wide\n  layer Grass\n  layer Rock\n{body}"
    );
    folder.level("world", &assets, &text)
}

fn walker(x: f32, z: f32) -> String {
    let y = height(x, z) + 0.1;
    format!(
        "entity 1 \"Walker\"\n  position {x} {y} {z}\n  \
         collider capsule 0.4 1.8 character 70 offset 0 0.9 0\n  script walker\n\
         entity 2 \"Eye\"\n  parent 1\n  position 0 2 0\n  camera fov 60 near 0.1 far 500 active\n"
    )
}

fn go(game: &mut Game, way: [f32; 3]) {
    let id = game.world().find_by_name("Walker").unwrap();
    let world = game.world_mut();
    world
        .set_property(id, "way", Some(ScriptValue::Vec3(way)))
        .unwrap();
}

#[test]
fn a_walker_stays_on_the_ground_from_tile_to_tile() {
    let folder = Folder::new("land-walk");
    let mut game = start(&level(&folder, &walker(-600.0, 20.0)));
    wait(&mut game, 30);
    go(&mut game, [30.0, 0.0, 0.0]);
    let mut most = 0;
    for _ in 0..60 * 25 {
        step(&mut game);
        let at = position(&game, "Walker");
        let off = at.y - height(at.x, at.z);
        assert!(off.abs() < 0.5, "{off} m above the ground at {at:?}");
        most = most.max(game.world().parts_report().ground);
    }
    let end = position(&game, "Walker");
    assert!(end.x > 100.0, "{end:?}");
    assert!(most < 30, "{most} of {} tiles at once", TILES * TILES);
}

#[test]
fn the_same_input_gives_the_same_game_on_large_ground() {
    let folder = Folder::new("land-same");
    let level = level(&folder, &walker(-300.0, 0.0));
    let run = || {
        let mut game = start(&level);
        go(&mut game, [40.0, 0.0, 12.0]);
        wait(&mut game, 400);
        game.checksum()
    };
    assert_eq!(run(), run());
}

/// Far from any player, things lie on ground that is there for them alone.
#[test]
fn what_can_fall_has_ground_wherever_it_is() {
    let folder = Folder::new("land-far");
    let mut body = walker(-900.0, -900.0);
    let places = [[700.0, 640.0], [-128.0, 512.0], [900.0, -900.0]];
    for (n, [x, z]) in places.into_iter().enumerate() {
        let y = height(x, z) + 3.0;
        body += &format!(
            "entity {} \"Crate {n}\"\n  position {x} {y} {z}\n  collider box 1 1 1 dynamic 20\n",
            10 + n
        );
    }
    let mut game = start(&level(&folder, &body));
    wait(&mut game, 240);
    for (n, _) in places.iter().enumerate() {
        let at = position(&game, &format!("Crate {n}"));
        let off = at.y - height(at.x, at.z);
        assert!((0.3..1.0).contains(&off), "crate {n} is {off} m high");
    }
}

/// So do bodies of which nothing stood on the ground before.
#[test]
fn a_figure_has_ground_wherever_it_falls() {
    let folder = Folder::new("land-limp");
    let [x, z] = [700.0, 640.0];
    let ground = height(x, z);
    let figure = format!(
        "entity 9 \"Guy\"\n  position {x} {} {z}\n  model figure animation \"idle\"\n  script drops\n",
        ground + 1.0
    );
    let mut game = start(&level(&folder, &(walker(-900.0, -900.0) + &figure)));
    wait(&mut game, 400);
    let (low, high) = around(&corners(&game, 9));
    let ground = height(low.x, low.z).min(height(high.x, high.z));
    assert!(
        low.y > ground - 0.5 && high.y < ground + 1.5,
        "{low:?} {high:?} {ground}"
    );
}

/// So do the pieces of what stood there without any ground, because nothing could fall.
#[test]
fn pieces_have_ground_wherever_something_breaks() {
    let folder = Folder::new("land-pieces");
    let [x, z] = [700.0, 640.0];
    let ground = height(x, z);
    let wall = format!(
        "entity 9 \"Wall\"\n  position {x} {} {z}\n  scale 4 3 0.3\n  model cube\n  \
         collider box 1 1 1 static\n  script falls\n  breakable chunks 12 held bottom\n",
        ground + 2.0
    );
    let body = walker(-900.0, -900.0) + &wall;
    let mut game = start(&level(&folder, &body));
    wait(&mut game, 30);
    assert_eq!(pieces(&game, "Wall"), None);
    let before = game.world().parts_report().ground;
    wait(&mut game, 330);
    assert!(game.world().parts_report().ground > before);
    let places = pieces(&game, "Wall").unwrap();
    assert!(places.len() >= 10, "{}", places.len());
    // Some are still held where they were. The others lie on the ground, and those that turned are
    // drawn from up to half the wall away. Without ground they would be 60 m further down by now.
    let home = Vec3::new(x, ground + 2.0, z);
    let moved = places.iter().filter(|at| (**at - home).length() > 0.1);
    assert!(moved.count() >= 4, "{places:?}");
    for at in places {
        assert!(at.y > ground - 4.0, "{at:?}");
    }
}

#[test]
fn things_fall_through_holes_and_nowhere_else() {
    let folder = Folder::new("land-hole");
    let crates = [[402.0, 2.0], [398.0, 2.0]];
    let mut body = walker(390.0, 20.0);
    for (n, [x, z]) in crates.into_iter().enumerate() {
        let y = height(x, z) + 2.0;
        body += &format!(
            "entity {} \"Ball {n}\"\n  position {x} {y} {z}\n  collider sphere 0.4 dynamic 20\n",
            10 + n
        );
    }
    let mut game = start(&level(&folder, &body));
    // The ball over the hole is in the way.
    let above = game.world().find_by_name("Ball 0");
    let down = |x: f32, z: f32| Ray {
        origin: Vec3::new(x, 60.0, z),
        direction: Vec3::new(0.0, -1.0, 0.0),
        max_distance: 200.0,
        ignore: above,
    };
    step(&mut game);
    assert!(game.world().raycast(down(402.0, 2.0)).is_none());
    assert!(game.world().raycast(down(405.0, 2.0)).is_some());
    wait(&mut game, 90);
    let ball = |game: &Game, n: usize| position(game, &format!("Ball {n}")).y;
    assert!(ball(&game, 0) < height(402.0, 2.0) - 5.0, "it fell through");
    assert!(ball(&game, 1) > height(398.0, 2.0) - 3.0, "it lies there");
}

#[test]
fn a_land_that_does_not_fit_is_refused() {
    let folder = Folder::new("land-wrong");
    let good = level(&folder, "");
    let text = std::fs::read_to_string(&good).unwrap();
    let problems = |text: &str| {
        folder.write("levels/other.bslevel", text.as_bytes());
        let project =
            game_runtime::world::Project::open(&folder.0.join("levels/other.bslevel")).unwrap();
        let game = Game::new(project, game_runtime::world::GameOptions::default());
        game.err().unwrap_or_default()
    };
    let error = problems(&text.replace("  layer Rock\n", ""));
    assert!(error.contains("2") && error.contains("layers"), "{error}");
    let file = folder.0.join("wide.land");
    let mut bytes = std::fs::read(&file).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    folder.write("wide.land", &bytes);
    assert!(problems(&text).contains("SHA-256"));
}

pub const NAVIGATION: &str = "navigation radius 0.4 height 1.8 climb 0.35 slope 50";
pub const GOER: &str = r#"
    local P = parameters({ to = vector.zero })
    function start() entity:walk_to(P.to, { speed = 10 }) end
"#;

/// One that walks by itself, as a character or as something that only the walk moves.
pub fn goer(id: u64, name: &str, body: &str, from: [f32; 2], to: [f32; 2]) -> String {
    let [from, to] = [from, to].map(|[x, z]| format!("{x} {} {z}", height(x, z) + 0.05));
    format!(
        "entity {id} \"{name}\"\n  position {from}\n  \
         collider capsule 0.3 1.8 {body} offset 0 0.9 0\n  walker speed 10\n  \
         script goer\n  param to vec3 {to}\n"
    )
}

/// The player stands in a corner. Two walkers have to find their own ways, one of them around the
/// hole, on ground that is there for them alone.
fn walks(folder: &Folder) -> PathBuf {
    folder.write("goer.luau", GOER.as_bytes());
    let body = walker(-900.0, -900.0)
        + &goer(10, "Around", "character 70", [290.0, 2.0], [470.0, 2.0])
        + &goer(11, "Gliding", "kinematic", [200.0, -300.0], [170.0, -90.0]);
    level_with(folder, NAVIGATION, &[("goer", "goer.luau")], &body)
}

/// Looks at both walkers. Returns whether they are there.
#[track_caller]
fn look_after(game: &Game) -> bool {
    let mut there = true;
    for (name, to) in [("Around", [470.0, 2.0]), ("Gliding", [170.0, -90.0])] {
        let at = position(game, name);
        let off = at.y - height(at.x, at.z);
        assert!(
            off.abs() < 0.6,
            "{name} is {off} m above the ground at {at:?}"
        );
        assert!(!hole(at.x, at.z), "{name} is over the hole at {at:?}");
        let id = game.world().find_by_name(name).unwrap();
        let state = game.world().walking(id);
        assert_ne!(state, Walking::Unreachable, "{name} gives up at {at:?}");
        let far = (at.x - to[0]).hypot(at.z - to[1]);
        assert!(
            state != Walking::Arrived || far < 0.5,
            "{name} stops at {at:?}"
        );
        there &= state == Walking::Arrived;
    }
    there
}

#[test]
fn walkers_find_their_way_on_large_ground_where_nobody_looks() {
    let folder = Folder::new("land-walkers");
    let mut game = start(&walks(&folder));
    let mut steps = 0;
    while !look_after(&game) {
        step(&mut game);
        steps += 1;
        assert!(steps < 60 * 40, "{:?}", position(&game, "Around"));
    }
    println!("{steps} steps");
    // The longer way is 212 m, which take 1273 steps at 10 m/s in a straight line. Neither the
    // hills nor waiting for ground may add much.
    assert!(steps < 1273 * 11 / 10, "{steps} steps");
    let said = game.world_mut().take_log();
    assert!(said.is_empty(), "{said:?}");
}

#[test]
fn walkers_find_their_way_beside_the_steps_of_a_played_game() {
    let folder = Folder::new("land-played");
    let options = GameOptions {
        smooth: true,
        ..GameOptions::default()
    };
    let mut game = Game::new(Project::open(&walks(&folder)).unwrap(), options).unwrap();
    let begin = Instant::now();
    let mut steps = 0;
    while !look_after(&game) {
        assert!(begin.elapsed() < Duration::from_secs(120), "{steps} steps");
        match game.frame(STEP).unwrap() {
            0 => std::thread::sleep(Duration::from_millis(1)),
            more => steps += more,
        }
        let faults = game.take_faults();
        assert!(faults.is_empty(), "{}", faults[0]);
    }
    println!("{steps} steps");
}

#[test]
fn walks_on_large_ground_are_the_same_every_time() {
    let folder = Folder::new("land-walks-same");
    let level = walks(&folder);
    let run = |walk_threads: usize| {
        let options = GameOptions {
            walk_threads,
            ..GameOptions::default()
        };
        let mut game = Game::new(Project::open(&level).unwrap(), options).unwrap();
        wait(&mut game, 300);
        (game.checksum(), position(&game, "Around"))
    };
    let one = run(1);
    assert!(one.1.x > 310.0, "{one:?}");
    assert_eq!(one, run(3));
}

/// Sparks that fall lie on large ground as on any other.
#[test]
fn particles_lie_on_large_ground() {
    let folder = Folder::new("land-sparks");
    crate::effects::files(&folder);
    let [x, z] = [-590.0, 24.0];
    let y = height(x, z) + 3.0;
    let mut body = walker(-600.0, 20.0);
    body += &format!("entity 9 \"Torch\"\n  position {x} {y} {z}\n  effect fire amount 0.5\n");
    let mut game = start(&level_with(&folder, "", &crate::effects::FILES, &body));
    wait(&mut game, 120);
    let places = crate::effects::places(&game);
    assert!(places.len() > 20, "{places:?}");
    // A spark is 0.05 above the ground when it lies there. The ground is flat between its points,
    // which are a metre apart.
    let above = places.iter().map(|at| at.y - height(at.x, at.z));
    let above: Vec<f32> = above.collect();
    assert!(above.iter().all(|&up| up > 0.0), "{above:?}");
    let lying = above.iter().filter(|&&up| up < 0.1).count();
    assert!(lying >= 5, "{above:?}");
}
