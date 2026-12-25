//! Walkers on large ground in a game of several players. Every computer has the ground around what
//! it calculates itself, so the ground under somebody is there at one time for the server and at
//! another, or never, for the others.

use std::collections::VecDeque;

use game_runtime::world::NetSettings;
use game_script::{NavHost as _, Walking};

use super::*;
use crate::land::{GOER, NAVIGATION, goer, height, hole, level_with};
use crate::support::stick;

/// Players start far from each other, each near a walker, and each has somebody of their own who
/// walks ahead of them.
const HOSTS: &str = r#"
local function ground(x, z)
    return vector.create(x, 8 * math.sin(x / 60) * math.cos(z / 45) + 0.01 * x + 0.1, z)
end
local PLACES = { vector.create(X1, Y1, Z1), vector.create(X2, Y2, Z2) }
local came = 0
function on_player_joined(player)
    came += 1
    local hero = world.spawn("hero", PLACES[came])
    net.set_owner(hero, player)
end
function client_start()
    task.every(0.1, function()
        for _, hero in world.find_all("hero") do
            if net.is_mine(hero) then
                local at = hero.position
                local scout = world.spawn("scout", ground(at.x, at.z + 3))
                scout:walk_to(ground(at.x + 60, at.z + 3), { speed = 6 })
                return false
            end
        end
        return true
    end)
end
"#;

/// Goes after the hero who came last.
const HOUND: &str = r#"
function fixed_update()
    if entity:get("after") then return end
    local heroes = world.find_all("hero")
    if #heroes == 2 then
        local last = if heroes[1].id > heroes[2].id then heroes[1] else heroes[2]
        entity:set("after", last.id)
        entity:follow(last, 3, { speed = 8 })
    end
end
"#;

const HEROES: [[f32; 2]; 2] = [[300.0, 12.0], [150.0, -260.0]];

fn walkers(world: &str, name: &str) -> Table {
    let mut hosts = HOSTS.to_owned();
    for (n, [x, z]) in HEROES.into_iter().enumerate() {
        for (axis, value) in [("X", x), ("Y", height(x, z) + 1.0), ("Z", z)] {
            hosts = hosts.replace(&format!("{axis}{}", n + 1), &value.to_string());
        }
    }
    let [x, z] = [240.0, -200.0];
    let body = format!(
        "{HERO_PREFAB}prefab scout\n  node 1 \"Scout\"\n    \
         collider capsule 0.3 1.8 character 70 offset 0 0.9 0\n    walker speed 6\n    tags scout\n\
         entity 99 \"Rules\"\n  always\n  script hosts\n{}{}\
         entity 12 \"Hound\"\n  position {x} {} {z}\n  \
         collider capsule 0.3 1.8 character 70 offset 0 0.9 0\n  walker speed 8\n  script hound\n",
        goer(10, "Around", "character 70", [290.0, 2.0], [470.0, 2.0]),
        goer(11, "Gliding", "kinematic", [200.0, -300.0], [170.0, -90.0]),
        height(x, z) + 0.05,
    );
    let world = format!("{NAVIGATION}\n  {world}");
    Table::build(name, bad_line(), NetSettings::default(), None, |folder| {
        let scripts = [
            ("hosts", hosts.as_str()),
            ("hero", HERO),
            ("goer", GOER),
            ("hound", HOUND),
        ];
        let files = write_scripts(folder, &scripts);
        level_with(folder, &world, &pairs(&files), &body)
    })
}

/// Everything that stands on the ground in one game has to stand on it.
#[track_caller]
fn on_the_ground(game: &Game, who: &str) {
    for (id, entity) in game.world().entities().iter() {
        // The middle of a hero is 0.9 m above their feet.
        let feet = match entity.name.as_str() {
            "Hero" => 0.9,
            "Around" | "Gliding" | "Hound" | "Scout" => 0.0,
            _ => continue,
        };
        let at = entity.world().translation;
        let off = at.y - feet - height(at.x, at.z);
        let name = &entity.name;
        assert!(
            off > -0.6 && off < 1.2,
            "{who}: {name} {id} is {off} m above the ground at {at:?}"
        );
        assert!(
            name == "Hero" || !hole(at.x, at.z),
            "{who}: {name} is over the hole at {at:?}"
        );
    }
}

/// Plays until everybody has arrived. Returns how many frames each guest saw each walker in.
fn play(table: &mut Table) -> [usize; 2] {
    table.join(1);
    table.until(600, "the first one plays", |table| {
        let game = &table.guests[0];
        let me = game.world().local_player();
        me.is_some_and(|me| own(game, me).is_some())
    });
    let mut seen = [0; 2];
    let mut before: VecDeque<Vec<(EntityId, Vec3)>> = VecDeque::new();
    let mut worst = (0.0_f32, 0, 0, 0);
    let mut before_that = [0; 2];
    for frame in 0..60 * 50 {
        if frame == 240 {
            table.join(2);
        }
        for (guest, way) in table.guests.iter_mut().zip([[1.0, 0.0], [0.5, 0.86]]) {
            let on = (300..1500).contains(&frame);
            stick(
                guest,
                if on { way[0] } else { 0.0 },
                if on { way[1] } else { 0.0 },
            );
        }
        table.frame();
        on_the_ground(&table.server, "server");
        let now = [10, 11, 12].map(|id| {
            table
                .server
                .world()
                .transform(id)
                .map(|at| (id, at.translation))
        });
        before.push_front(now.into_iter().flatten().collect());
        before.truncate(60);
        for (n, guest) in table.guests.iter().enumerate() {
            on_the_ground(guest, &format!("guest {n}"));
            let me = guest.world().local_player();
            if me.is_none_or(|me| own(guest, me).is_none()) {
                // They are still coming in, and have the level as it starts.
                before_that[n] += usize::from(guest.connection() == Connection::Playing);
                assert!(guest.notice().is_some(), "frame {frame}: nothing says so");
                continue;
            }
            for id in [10, 11, 12] {
                let Some(at) = guest.world().transform(id) else {
                    continue;
                };
                // Everybody sees a walker on the way that it went at the server within the last
                // second.
                let were = before.iter().flatten().filter(|(other, _)| *other == id);
                let off = were
                    .map(|(_, was)| (*was - at.translation).length())
                    .fold(f32::MAX, f32::min);
                if off < f32::MAX && frame > 60 {
                    if off > worst.0 {
                        worst = (off, frame, n, id);
                    }
                    seen[n] += 1;
                }
            }
        }
    }
    println!("(metres beside its way, frame, guest, walker) {worst:?}, in {seen:?} frames");
    println!("connected but not there yet: {before_that:?} frames");
    assert!(worst.0 < 0.15, "{worst:?}");
    for guest in &table.guests {
        let report = guest.net_report().unwrap();
        println!("{report:?}");
        // The guest's own ground is the server's.
        assert!(report.corrections * 50 < report.compared, "{report:?}");
        assert!(report.worst < 0.5, "{report:?}");
        let world = guest.world();
        let scout = world.find_by_tag("scout");
        assert_eq!(scout.len(), 1);
        assert_eq!(
            world.walking(scout[0]),
            Walking::Arrived,
            "{:?}",
            at(guest, scout[0])
        );
    }
    assert_eq!(
        table.server.world().find_by_tag("scout"),
        Vec::<EntityId>::new()
    );
    seen
}

#[test]
fn everybody_sees_walkers_on_large_ground_that_loads_at_different_times() {
    let mut table = walkers("", "land");
    let seen = play(&mut table);
    assert!(seen.iter().all(|seen| *seen > 7000), "{seen:?}");
    for id in [10, 11] {
        assert_eq!(table.server.world().walking(id), Walking::Arrived);
    }
    for guest in &mut table.guests {
        assert_eq!(guest.world_mut().take_log(), []);
        for id in [10, 11, 12] {
            assert!((at(&table.server, id) - at(guest, id)).length() < 0.01);
        }
    }
    let last = table.guests[1].world().local_player().unwrap();
    let hunted = own(&table.server, last).unwrap();
    let away = (at(&table.server, 12) - at(&table.server, hunted)).length();
    assert!(away < 4.5, "the hound is {away} m away");
}

/// The same in a level that comes in parts, where walkers rest while nobody is near.
#[test]
fn everybody_sees_walkers_on_large_ground_in_parts() {
    let mut table = walkers("parts 128 far 0", "land-parts");
    let seen = play(&mut table);
    assert!(seen.iter().all(|seen| *seen > 500), "{seen:?}");
}
