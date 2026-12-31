//! The own character ahead of the server, the others behind it, and shots at what was seen.

use game_runtime::world::NetSettings;
use game_script::GameHost as _;
use window_input::events::GamepadButton;

use super::*;
use crate::support::{stick, tap};

/// A course with a step, a wall, a lift that goes up and down, a platform that goes to and fro, a
/// crate to push and somebody who walks about.
const COURSE: &str = "entity 1 \"Step\"\n  position 0 0.1 -6\n  collider box 8 0.2 3 static\nentity 2 \"Wall\"\n  position 9 1 0\n  collider box 0.5 2 20 static\nentity 3 \"Lift\"\n  position -4 0 5\n  collider box 4 0.3 4 kinematic\n  script lift\nentity 4 \"Ferry\"\n  position 3 0 7\n  collider box 4 0.3 4 kinematic\n  script lift\n  param way vec3 3 0 0\nentity 5 \"Crate\"\n  position 3 0.5 -2\n  collider box 1 1 1 dynamic 20 friction 0.5 bounce 0\n";

const LIFT: &str = r#"
local settings = parameters({ way = vector.create(0, 0.8, 0) })
local from
function start() from = entity.position end
function fixed_update()
    entity.position = from + settings.way * math.sin(world.time())
end
"#;

fn course(name: &str, line: &str) -> Table {
    let scripts = [("rules", RULES), ("hero", HERO), ("lift", LIFT)];
    let line = line.parse().unwrap();
    let settings = NetSettings::default();
    Table::new(name, line, settings, None, &scripts, &arena(COURSE))
}

/// Runs about in ways that are the same every time.
fn wander(table: &mut Table, frames: std::ops::Range<usize>) {
    for frame in frames {
        for (index, guest) in table.guests.iter_mut().enumerate() {
            let turn = frame as f32 * 0.021 * (1.0 + 0.4 * index as f32) + index as f32;
            stick(guest, turn.sin(), (turn * 0.77).cos());
            if (frame + 40 * index) % 130 == 60 {
                tap(guest, GamepadButton::South);
            }
        }
        table.frame();
    }
    for guest in &mut table.guests {
        stick(guest, 0.0, 0.0);
    }
}

/// Three players run into each other, a crate, and platforms that they see 0.6 s late. That the
/// server has something else in the way than the player saw cannot be foreseen, but it has to be
/// rare, no worse than a jump that did not happen, and over at once.
#[test]
fn what_nobody_could_foresee_is_put_right_at_once() {
    let mut rides = Vec::new();
    std::thread::scope(|all| {
        let starts = [0, 4, 8, 12].map(|start| all.spawn(move || ride(start)));
        for start in starts {
            rides.extend(start.join().unwrap());
        }
    });
    // Whom one meets, and when, is different in each ride. Of 48 rides from 16 starts 41 stayed below 2 m
    // with Rapier and 40 with our engine, and the middle was 0.97 and 1.02 m. With less than one in
    // twenty put right there were 33 and 37.
    println!("{rides:.3?}");
    let small = rides.iter().filter(|(worst, _)| *worst < 2.0).count();
    let rare = rides.iter().filter(|(_, part)| *part < 0.05).count();
    assert!(small >= 9 && rare >= 7, "{small} {rare} of {}", rides.len());
}

/// Three rides from another start: the worst that was put right, and how often.
fn ride(start: usize) -> Vec<(f64, f64)> {
    let mut table = course(&format!("course-{start}"), "delay=100,jitter=20,loss=5");
    for who in 1..=3 {
        table.join(who);
    }
    table.all_playing();
    table.wait(120 + 7 * start);
    wander(&mut table, 13 * start..13 * start + 1800);
    table.wait(200);
    let ride = |guest: &Game| {
        let report = guest.net_report().unwrap();
        println!("{report:?}");
        assert!(report.compared > 800, "{report:?}");
        let me = guest.world().local_player().unwrap();
        let hero = own(guest, me).unwrap();
        let steps = number(guest, hero, "steps");
        assert!(steps > Some(5.0));
        assert_eq!(steps, number(&table.server, hero, "steps"));
        let off = (at(guest, hero) - at(&table.server, hero)).length();
        assert!(off < 0.008, "{off}");
        (
            report.worst,
            report.corrections as f64 / report.compared as f64,
        )
    };
    table.guests.iter().map(ride).collect()
}

/// Whoever stands or walks on a platform moves with it, although it is elsewhere at the server.
#[test]
fn nothing_to_correct_on_a_moving_platform() {
    let scripts = [("rules", RULES), ("hero", HERO), ("lift", LIFT)];
    let body = "entity 1 \"Raft\"\n  position 0 0.02 0\n  collider box 60 0.04 60 kinematic\n  script lift\n  param way vec3 3 0 0\n";
    let settings = NetSettings::default();
    let mut table = Table::new("raft", bad_line(), settings, None, &scripts, &arena(body));
    table.join(1);
    table.all_playing();
    table.wait(200);
    let before = table.guests[0].net_report().unwrap();
    table.wait(300);
    for frame in 0..600 {
        let turn = frame as f32 * 0.03;
        stick(&mut table.guests[0], turn.sin(), turn.cos());
        table.frame();
    }
    let report = table.guests[0].net_report().unwrap();
    println!("{before:?} {report:?}");
    assert_eq!(report.corrections, before.corrections);
    assert!(report.compared > before.compared + 350);
}

#[test]
fn nothing_to_correct_where_nothing_else_moves() {
    let scripts = [("rules", RULES), ("hero", HERO)];
    let settings = NetSettings::default();
    let body = arena(COURSE.split("entity 3").next().unwrap());
    let mut table = Table::new("still", bad_line(), settings, None, &scripts, &body);
    table.join(1);
    table.all_playing();
    table.wait(120);
    wander(&mut table, 0..1800);
    table.wait(100);
    let report = table.guests[0].net_report().unwrap();
    println!("{report:?}");
    assert!(report.compared > 800, "{report:?}");
    // The one before that is when the hero appears.
    assert_eq!(report.corrections, 0, "{report:?}");
    same_world(&table.server, &table.guests[0]);
}

#[test]
fn others_move_evenly_over_a_bad_line() {
    let scripts = [
        ("rules", RULES),
        ("hero", HERO),
        (
            "walk",
            "function start() entity.velocity = vector.create(3, 0, 0) end",
        ),
    ];
    let body = arena(
        "entity 1 \"Walker\"\n  position -30 1 0\n  collider box 1 1 1 kinematic\n  script walk\n",
    );
    let settings = NetSettings::default();
    let mut table = Table::new("even", bad_line(), settings, None, &scripts, &body);
    table.join(1);
    table.all_playing();
    table.wait(200);
    let mut last = at(&table.guests[0], 1).x;
    let (mut least, mut most) = (f32::MAX, 0.0_f32);
    for _ in 0..600 {
        table.frame();
        let now = at(&table.guests[0], 1).x;
        // Drawn frames without a step in between are not a stumble.
        if now != last {
            least = least.min(now - last);
            most = most.max(now - last);
        }
        last = now;
    }
    println!("{least} {most}");
    // 5 cm in every step, give or take the pace of the clock and rounding.
    assert!(least > 0.03 && most < 0.07 + 0.05, "{least} {most}");
}
