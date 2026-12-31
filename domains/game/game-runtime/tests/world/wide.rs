//! Walkers that are sent far over large ground, past what is loaded.

use std::path::{Path, PathBuf};

use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_runtime::world::{Game, GameOptions, NetSettings, Project, Saves};
use game_script::{GameHost as _, NavHost as _, WalkOptions, WalkTarget, Walking};
use live_link::land::Land;

use crate::land::{GOER, NAVIGATION};
use crate::net::{HERO, HERO_PREFAB, Table, no_line, own, pairs, write_scripts};
use crate::support::{Folder, position, start, step};

/// A second size, for something like a cart.
const CART: &str = "navigation Cart radius 1.2 height 2.6 climb 0.35 slope 50";

/// A trench runs from the low edge of the ground up to z = 200, between x = 0 and 8.
fn trench(x: f32, z: f32) -> bool {
    (0.0..8.0).contains(&x) && z < 200.0
}

/// The same trench with a way across that is 2 m wide.
fn trench_with_a_gap(x: f32, z: f32) -> bool {
    trench(x, z) && !(0.0..2.0).contains(&z)
}

/// A moat all around (300, 0), 6 m wide.
fn moat(x: f32, z: f32) -> bool {
    (30.0..36.0).contains(&(x - 100.0).abs().max(z.abs()))
}

/// Flat ground of `tiles` by `tiles` tiles of 128 m with the holes that `hole` says.
fn ground(folder: &Folder, tiles: usize, hole: fn(f32, f32) -> bool) {
    let half = (tiles * 64) as f32;
    let place = |point: usize| point as f32 - half;
    Land::build(&folder.0.join("wide.land"), tiles, 1, |column, row, to| {
        *to.hole = hole(place(column), place(row));
        to.shares.copy_from_slice(&[255]);
    })
    .unwrap();
}

/// The text of the world and its ground. A camera stands in a corner, far from the walkers.
fn text(tiles: usize, world: &str, body: &str) -> String {
    let side = tiles * 128;
    let corner = 24 - side as i32 / 2;
    format!(
        "world\n  size {side} 200 {side}\n  {NAVIGATION}\n  {world}\n\
         terrain\n  size {side}\n  file wide\n  layer Grass\n\
         entity 1 \"Eye\"\n  position {corner} 5 {corner}\n  \
         camera fov 60 near 0.1 far 500 active\n{body}"
    )
}

fn level(
    folder: &Folder,
    tiles: usize,
    hole: fn(f32, f32) -> bool,
    world: &str,
    body: &str,
) -> PathBuf {
    folder.write("goer.luau", GOER.as_bytes());
    ground(folder, tiles, hole);
    let assets = [("goer", "goer.luau"), ("wide", "wide.land")];
    folder.level("wide", &assets, &text(tiles, world, body))
}

/// A walker that goes to `to`. `more` are further lines of its own.
fn goer(id: u64, name: &str, radius: f32, more: &str, from: [f32; 2], to: [f32; 2]) -> String {
    let [from, to] = [from, to].map(|[x, z]| format!("{x} 0.05 {z}"));
    // A capsule is at least as high as it is wide.
    let height = (2.0 * radius + 0.2).max(1.8);
    let middle = height * 0.5;
    format!(
        "entity {id} \"{name}\"\n  position {from}\n  \
         collider capsule {radius} {height} character 70 offset 0 {middle} 0\n  \
         walker speed 10{more}\n  script goer\n  param to vec3 {to}\n"
    )
}

/// Steps until each of the walkers is where it goes. Panics if one gives up, falls, or takes more
/// than `most`.
#[track_caller]
fn arrive(game: &mut Game, walkers: &[(&str, [f32; 2])], most: usize) -> Vec<usize> {
    let mut taken = vec![None; walkers.len()];
    let mut seen = Vec::new();
    for steps in 0..=most {
        for (n, &(name, to)) in walkers.iter().enumerate() {
            let at = position(game, name);
            assert!(at.y > -1.0, "{name} fell at {at:?}");
            let id = game.world().find_by_name(name).unwrap();
            let state = game.world().walking(id);
            if steps % 300 == 0 {
                seen.push((steps, name, at.x.round(), at.z.round(), state));
            }
            if state == Walking::Arrived && taken[n].is_none() {
                let off = Vec3::new(to[0], at.y, to[1]).distance(at);
                assert!(off < 0.5, "{name} stops at {at:?}");
                taken[n] = Some(steps);
            }
        }
        if let Some(all) = taken.iter().copied().collect() {
            return all;
        }
        step(game);
    }
    panic!("not all get there: {seen:?}");
}

#[test]
fn a_walker_goes_around_what_lies_across_many_tiles() {
    let folder = Folder::new("wide-trench");
    let body = goer(10, "Far", 0.4, "", [-200.0, 0.0], [200.0, 0.0]);
    let mut game = start(&level(&folder, 16, trench, "", &body));
    // Around the end of the trench it is about 570 m, at 10 m/s.
    let steps = arrive(&mut game, &[("Far", [200.0, 0.0])], 60 * 80);
    println!("{steps:?} steps");
}

#[test]
fn narrow_and_wide_walkers_each_take_their_own_way() {
    let folder = Folder::new("wide-sizes");
    let body = [
        goer(10, "Thin", 0.3, "", [-200.0, 1.0], [200.0, 1.0]),
        goer(11, "Cart", 1.2, " size Cart", [-200.0, 8.0], [200.0, 8.0]),
    ]
    .concat();
    let mut game = start(&level(&folder, 16, trench_with_a_gap, CART, &body));
    let all = [("Thin", [200.0, 1.0]), ("Cart", [200.0, 8.0])];
    let steps = arrive(&mut game, &all, 60 * 80);
    println!("{steps:?} steps");
    // Straight through the gap is 400 m, around the trench about 560.
    assert!(steps[0] < 2800, "the thin one takes {} steps", steps[0]);
    assert!(steps[1] > 3200, "the cart takes {} steps", steps[1]);
}

#[test]
fn a_walker_is_told_when_there_is_no_way_on_large_ground() {
    let folder = Folder::new("wide-moat");
    let body = goer(10, "Out", 0.4, "", [-150.0, 0.0], [100.0, 0.0]);
    let mut game = start(&level(&folder, 4, moat, "", &body));
    let id = game.world().find_by_name("Out").unwrap();
    for _ in 0..60 * 60 {
        step(&mut game);
        if game.world().walking(id) == Walking::Unreachable {
            break;
        }
    }
    let at = position(&game, "Out");
    assert_eq!(game.world().walking(id), Walking::Unreachable, "at {at:?}");
    // It went as near as there is ground.
    let away = (at.x - 100.0).abs().max(at.z.abs());
    assert!((35.0..52.0).contains(&away), "it gave up at {at:?}");
}

/// A nav link. `more` is what its line says after the end, which is counted from its start.
fn link(id: u64, from: [f32; 2], end: [f32; 2], more: &str) -> String {
    let ([x, z], [across, along]) = (from, end);
    format!(
        "entity {id} \"Link {id}\"\n  position {x} 0 {z}\n  nav-link end {across} 0 {along}{more}\n"
    )
}

/// The only way over the moat is on the far side, out of sight of where the walker begins.
#[test]
fn a_long_way_leads_over_a_nav_link() {
    let folder = Folder::new("wide-bridge");
    let body = goer(10, "In", 0.4, "", [-150.0, 0.0], [100.0, 0.0])
        + &link(20, [139.0, 0.0], [-12.0, 0.0], "")
        // Neither this one nor that leads in.
        + &link(21, [-100.0, 40.0], [0.0, 12.0], "")
        + &link(22, [73.0, 0.0], [-12.0, 0.0], " one-way");
    let mut game = start(&level(&folder, 4, moat, "", &body));
    // Around the moat and over the link it is about 340 m, at 10 m/s.
    let steps = arrive(&mut game, &[("In", [100.0, 0.0])], 60 * 60);
    println!("{steps:?} steps");
}

/// With links that do not help it is told so as well, and a new one that does is used.
#[test]
fn a_walker_is_told_that_no_nav_link_leads_there() {
    let folder = Folder::new("wide-no-bridge");
    let body = goer(10, "In", 0.4, "", [-60.0, 0.0], [100.0, 0.0])
        + &link(21, [-100.0, 40.0], [0.0, 12.0], "")
        + &link(22, [73.0, 0.0], [-12.0, 0.0], " one-way");
    let mut game = start(&level(&folder, 4, moat, "", &body));
    let id = game.world().find_by_name("In").unwrap();
    for _ in 0..60 * 60 {
        step(&mut game);
        if game.world().walking(id) == Walking::Unreachable {
            break;
        }
    }
    assert_eq!(game.world().walking(id), Walking::Unreachable);
    let at = position(&game, "In");
    assert!((50.0..67.0).contains(&at.x), "it gave up at {at:?}");
    // The link the other way round now.
    let link = game.world().find_by_name("Link 22").unwrap();
    let mut place = game.world().transform(link).unwrap();
    place.translation = Vec3::new(61.0, 0.0, 0.0);
    place.rotation = Quat::from_axis_angle(Vec3::Y, std::f32::consts::PI);
    game.world_mut().set_transform(link, place).unwrap();
    let to = WalkTarget::Point(Vec3::new(100.0, 0.05, 0.0));
    let options = WalkOptions::default();
    game.world_mut().walk_to(id, to, options).unwrap();
    arrive(&mut game, &[("In", [100.0, 0.0])], 60 * 30);
}

/// A game of the level whose saves are in `data`.
fn saved(level: &Path, data: &Path) -> Game {
    let options = GameOptions {
        saves: Saves::open(data, "one").unwrap(),
        ..GameOptions::default()
    };
    Game::new(Project::open(level).unwrap(), options).unwrap()
}

#[test]
fn a_walker_goes_on_with_its_long_way_after_a_load() {
    let folder = Folder::new("wide-saved");
    let body = goer(10, "Far", 0.4, "", [-200.0, 0.0], [200.0, 0.0]);
    let level = level(&folder, 16, trench, "remember", &body);
    let data = folder.0.join("data");
    let mut game = saved(&level, &data);
    // On its way along the trench.
    for _ in 0..60 * 20 {
        step(&mut game);
    }
    let left = position(&game, "Far");
    assert!(left.z > 80.0 && left.x < 0.0, "it is at {left:?}");
    game.save().unwrap();
    drop(game);
    let mut game = saved(&level, &data);
    step(&mut game);
    let at = position(&game, "Far");
    assert!(at.distance(left) < 0.5, "from {left:?} to {at:?}");
    let steps = arrive(&mut game, &[("Far", [200.0, 0.0])], 60 * 60);
    println!("{steps:?} steps after the load");
}

/// How many files there are under a folder.
fn files(folder: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return 0;
    };
    let entries = entries.map(|entry| entry.unwrap().path());
    entries
        .map(|path| if path.is_dir() { files(&path) } else { 1 })
        .sum()
}

#[test]
fn the_surfaces_of_large_ground_are_kept_for_the_next_start() {
    let folder = Folder::new("wide-kept");
    let body = goer(10, "Near", 0.4, "", [-200.0, 0.0], [-170.0, 0.0]);
    let level = level(&folder, 4, |_, _| false, "", &body);
    let kept = folder.0.join(".broadsword/pictures");
    let played = || {
        let mut game = start(&level);
        arrive(&mut game, &[("Near", [-170.0, 0.0])], 600);
        drop(game);
        files(&kept)
    };
    let first = played();
    assert!(first > 0, "nothing was kept");
    // The same ground is found there, and nothing new is written.
    assert_eq!(played(), first);
}

/// Gives a guest somebody of their own who has a long way to go.
const HOSTS: &str = r#"
local came = 0
function on_player_joined(player)
    came += 1
    local hero = world.spawn("hero", vector.create(-900 - came * 3, 1, -900))
    net.set_owner(hero, player)
end
function client_start()
    task.every(0.1, function()
        for _, hero in world.find_all("hero") do
            if net.is_mine(hero) then
                local scout = world.spawn("scout", vector.create(-200, 0.05, 0))
                scout:walk_to(vector.create(200, 0.05, 0), { speed = 10 })
                return false
            end
        end
        return true
    end)
end
"#;

#[test]
fn a_guests_own_walker_finds_the_long_way() {
    let body = format!(
        "{HERO_PREFAB}prefab scout\n  node 1 \"Scout\"\n    \
         collider capsule 0.4 1.8 character 70 offset 0 0.9 0\n    walker speed 10\n    tags scout\n\
         entity 99 \"Rules\"\n  always\n  script hosts\n"
    );
    let mut table = Table::build(
        "wide-guest",
        no_line(),
        NetSettings::default(),
        None,
        |folder| {
            ground(folder, 16, trench);
            let scripts = [("hosts", HOSTS), ("hero", HERO)];
            let files = write_scripts(folder, &scripts);
            let mut assets = pairs(&files);
            assets.push(("wide", "wide.land"));
            folder.level("arena", &assets, &text(16, "", &body))
        },
    );
    table.join(1);
    table.until(900, "the guest has a scout", |table| {
        let game = &table.guests[0];
        let me = game.world().local_player();
        me.is_some_and(|me| own(game, me).is_some())
            && !game.world().find_by_tag("scout").is_empty()
    });
    table.until(60 * 80, "the scout is there", |table| {
        let world = table.guests[0].world();
        let scout = world.find_by_tag("scout")[0];
        let at = world.transform(scout).unwrap().translation;
        assert!(at.y > -1.0, "it fell at {at:?}");
        world.walking(scout) == Walking::Arrived
    });
}
