//! Things that come apart in a game of several players: everybody sees the same hole.

use game_runtime::world::{NetSettings, SoundCommand};
use game_script::GameHost as _;

use super::*;
use crate::breaking::{hits, pieces, wav};
use crate::support::{cube, stick};

/// Breaks things when it is told to.
const BREAKS: &str = r#"
function on_event(name)
    if name == "high" then world.blast(vector.create(-0.8, 2.2, 0.5), 1.2, 6000, 7) end
    if name == "low" then world.blast(vector.create(0, 0.8, 0.6), 1.9, 9000, 12) end
    if name == "all" then world.find("Wall"):shatter() end
    -- The same two, so many centimetres to the right and further up.
    local kind, right, up = string.match(name, "^(%a+) (%-?%d+) (%-?%d+)$")
    if not kind then return end
    local off = vector.create(tonumber(right) / 100, tonumber(up) / 100, 0)
    if kind == "high" then world.blast(vector.create(-0.8, 2.2, 0.5) + off, 1.2, 6000, 7) end
    if kind == "low" then world.blast(vector.create(0, 0.8, 0.6) + off, 1.9, 9000, 12) end
end
"#;

/// Hits what is in front of it, which only the server can do.
const FIST: &str = r#"
function control(dt)
    entity.velocity = vector.create(input.value("move_x") * 5, entity.velocity.y, input.value("move_z") * 5)
    if input.pressed("jump") then
        if net.is_server() then
            world.blast(entity.position + vector.create(0, 0, -0.8), 2, 900, 9)
        end
    end
end
"#;

fn wall(rest: &str) -> String {
    format!(
        "entity 1 \"Wall\"\n  position 0 1.5 0\n  scale 6 3 0.3\n  model cube\n  \
         collider box 1 1 1 static\n  breakable {rest} sound crack\n"
    )
}

pub(super) fn table(name: &str, hero: &str, body: &str, guests: u8) -> Table {
    let settings = NetSettings::default();
    let mut table = Table::build(name, bad_line(), settings, None, |folder| {
        folder.write("cube.glb", &cube(6));
        folder.write("crack.wav", &wav());
        let scripts = [("rules", RULES), ("hero", hero), ("breaks", BREAKS)];
        let mut assets = write_scripts(folder, &scripts);
        for (name, file) in [("cube", "cube.glb"), ("crack", "crack.wav")] {
            assets.push((name.to_owned(), file.to_owned()));
        }
        // Away from the wall.
        let body = arena(&format!("entity 98 \"Breaks\"\n  script breaks\n{body}"));
        folder.level("arena", &pairs(&assets), &body)
    });
    for who in 1..=guests {
        table.join(who);
    }
    table.all_playing();
    table.wait(60);
    for guest in &mut table.guests {
        guest.take_sounds();
    }
    table
}

pub(super) fn tell(table: &mut Table, name: &str) {
    let event = game_script::Event {
        name: name.to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    };
    table.server.send_event(None, event);
}

fn cracks(game: &mut Game) -> usize {
    let sounds = game.take_sounds().into_iter();
    sounds
        .filter(|c| matches!(c, SoundCommand::Start(_, v) if v.sound == "crack"))
        .count()
}

/// How many pieces two games show in the same place, and how many are held. What is held has not moved at all. A
/// loose shard that fits its hole moves by as little as 0.05 mm before it jams, which a guest has to
/// the next millimetre: of 24 holes such a shard was within 0.1 mm of home in 9 with our engine, and in none with
/// Rapier, which lets go of them. In all 24 the same pieces were held for everybody, with both.
#[track_caller]
fn compare(server: &Game, guest: &Game, home: Vec3) -> (usize, usize, usize) {
    let (a, b) = (
        pieces(server, "Wall").unwrap(),
        pieces(guest, "Wall").unwrap(),
    );
    assert_eq!(a.len(), b.len());
    let mut held = 0;
    let mut same = 0;
    for (a, b) in a.iter().zip(&b) {
        let still = |at: &Vec3| *at == home;
        assert_eq!(still(a), still(b), "{a:?} {b:?}");
        held += usize::from(still(a));
        let near = (*a - *b).length() < 0.03;
        if !near {
            println!("{a:?} is at {b:?} for the guest");
        }
        same += usize::from(near);
    }
    (same, held, a.len())
}

const HOME: Vec3 = Vec3::new(0.0, 1.5, 0.0);

#[test]
fn everybody_sees_the_same_hole_and_the_same_rubble() {
    // Large enough that every piece matters.
    let mut table = table("hole", HERO, &wall("chunks 24 held bottom"), 2);
    assert_eq!(pieces(&table.guests[0], "Wall"), None);
    tell(&mut table, "high");
    table.wait(60);
    tell(&mut table, "low");
    table.wait(400);
    let id = table.server.world().find_by_name("Wall").unwrap();
    let share = game_script::BreakHost::broken(table.server.world(), id);
    assert!(share > Some(0.1), "{share:?}");
    for guest in &mut table.guests {
        assert_eq!(game_script::BreakHost::broken(guest.world(), id), share);
        let (same, held, all) = compare(&table.server, guest, HOME);
        println!("{same} the same, {held} held, {all} pieces");
        assert!(held > 3 && held < all - 3);
        // A splinter may lie elsewhere.
        assert!(same + 1 >= all, "{same} of {all}");
        for step in 0..12 {
            let x = step as f32 * 0.4 - 2.2;
            let ray = |game: &Game| hits(game, Vec3::new(x, 2.0, 3.0), Vec3::new(x, 2.0, -3.0));
            assert_eq!(ray(&table.server), ray(guest), "at {x}");
        }
        assert!((2..=6).contains(&cracks(guest)));
    }
    // Whoever comes later finds it like that, and hears nothing.
    let late = table.join(3);
    table.all_playing();
    table.wait(120);
    let guest = &mut table.guests[late];
    let (same, _, all) = compare(&table.server, guest, HOME);
    assert!(same + 1 >= all, "{same} of {all}");
    assert_eq!(cracks(guest), 0);
}

#[test]
fn everybody_agrees_which_pieces_hold_wherever_it_is_hit() {
    std::thread::scope(|all| {
        for (right, up) in [(10, -14), (32, -14), (10, -5), (32, -5), (32, 4), (32, 13)] {
            all.spawn(move || {
                let name = format!("hole-{right}{up}");
                let mut table = table(&name, HERO, &wall("chunks 24 held bottom"), 1);
                tell(&mut table, &format!("high {right} {up}"));
                table.wait(60);
                tell(&mut table, &format!("low {right} {up}"));
                table.wait(400);
                let (same, held, all) = compare(&table.server, &table.guests[0], HOME);
                assert!(held > 3 && held < all - 3, "{held} of {all}");
                assert!(same + 1 >= all, "{same} of {all}");
            });
        }
    });
}

#[test]
fn crumbs_fall_everywhere_and_are_not_there_for_who_comes_later() {
    let mut table = table("crumbs", HERO, &wall("chunks 40 again 4 held bottom"), 1);
    tell(&mut table, "high");
    // Until it breaks here, too.
    table.until(120, "a hole", |table| {
        pieces(&table.guests[0], "Wall").is_some()
    });
    table.wait(30);
    let loose = |game: &Game| {
        let all = pieces(game, "Wall").unwrap().into_iter();
        all.filter(|at| (*at - HOME).length() > 0.05 && at.length() > 1e-6)
            .count()
    };
    let (here, there) = (loose(&table.server), loose(&table.guests[0]));
    assert!(here > 5 && there > 5, "{here} {there}");
    let late = table.join(2);
    table.all_playing();
    table.wait(30);
    let (_, held, all) = compare(&table.server, &table.guests[late], HOME);
    assert!(held > all / 3, "{held} of {all}");
    // Everything goes that is small, and the guests agree about it.
    table.wait(900);
    let guest = &table.guests[0];
    let (same, _, all) = compare(&table.server, guest, HOME);
    println!("{same} of {all}");
    assert!(same * 20 > all * 19, "{same} of {all}");
}

#[test]
fn a_crate_that_falls_apart_goes_on_as_its_largest_part() {
    let crate_ = "entity 1 \"Wall\"\n  position 3 9 -4\n  model cube\n  \
                  collider box 1 1 1 dynamic 40\n  breakable chunks 8 strength 300\n";
    let mut table = table("crate", HERO, crate_, 1);
    table.wait(300);
    let id = table.server.world().find_by_name("Wall").unwrap();
    let share = game_script::BreakHost::broken(table.server.world(), id);
    assert!(share > Some(0.1), "{share:?}");
    let (here, there) = (at(&table.server, id), at(&table.guests[0], id));
    assert!((here - there).length() < 0.01, "{here:?} {there:?}");
    assert!(here.y < 1.5);
    let (server, guest) = (&table.server, &table.guests[0]);
    let (same, _, all) = compare(server, guest, HOME);
    assert_eq!(same, all);
}

#[test]
fn only_the_server_breaks_things_and_players_walk_through_the_hole() {
    let pane = wall("shards 40 strength 200 held top").replace("6 3 0.3", "6 3 0.06");
    let mut table = table("fist", FIST, &pane, 1);
    let me = table.guests[0].world().local_player().unwrap();
    let hero = own(&table.guests[0], me).unwrap();
    let id = table.server.world().find_by_name("Wall").unwrap();
    let broken = |game: &Game| game_script::BreakHost::broken(game.world(), id);
    // Up to the wall, which stops everybody.
    let aim = |table: &mut Table, z: f32| {
        let off = Vec3::new(0.0, 0.0, z) - at(&table.guests[0], hero);
        let way = Vec3::new(off.x, 0.0, off.z);
        let way = way * (1.0 / way.length().max(1.0));
        stick(&mut table.guests[0], way.x, way.z);
        table.frame();
    };
    for _ in 0..150 {
        aim(&mut table, 1.5);
    }
    crate::support::tap(
        &mut table.guests[0],
        window_input::events::GamepadButton::South,
    );
    table.frame();
    assert_eq!(broken(&table.guests[0]), Some(0.0));
    table.until(120, "the blow arrives", |table| {
        broken(&table.guests[0]) > Some(0.0)
    });
    assert!(broken(&table.server) >= broken(&table.guests[0]));
    table.wait(120);
    let before = table.guests[0].net_report().unwrap();
    for _ in 0..200 {
        aim(&mut table, -3.0);
    }
    stick(&mut table.guests[0], 0.0, 0.0);
    table.wait(90);
    let report = table.guests[0].net_report().unwrap();
    println!("{before:?}\n{report:?}");
    let (here, there) = (at(&table.server, hero), at(&table.guests[0], hero));
    assert!(here.z < -2.0, "{here:?}");
    assert!((here - there).length() < 0.01, "{here:?} {there:?}");
    // On the way are loose shards that move under the feet, here a little later than there. So
    // while they are walked on nearly every word of the server's differs, but by very little.
    let corrected = report.corrected - before.corrected;
    let corrections = report.corrections - before.corrections;
    assert!(corrections < 16, "{corrections}");
    assert!(corrected < 0.45, "{corrected}");
}
