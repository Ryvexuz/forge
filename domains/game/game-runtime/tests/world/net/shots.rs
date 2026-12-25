//! Shots at what the shooter saw.

use std::time::Duration;

use game_runtime::world::NetSettings;
use window_input::events::GamepadButton;

use super::*;
use crate::support::tap;

/// Something half a metre wide that flies to and fro at 6 m/s.
const TARGET: &str = r#"
function fixed_update()
    local at = (world.time() * 6) % 40
    entity.position = vector.create(if at < 20 then at - 10 else 30 - at, 1, -10)
end
"#;

/// Aims at the middle of the target on the screen and shoots by a call. The server tells what was there for the shooter, and what is
/// there now.
const GUN: &str = r#"
calls({ shoot = { to = "server", args = { "vector" }, per_second = 60, run = function(from, way)
    local function count(key, yes)
        entity:set(key, (entity:get(key) or 0) + (if yes then 1 else 0))
    end
    count("shots", true)
    count("hits", net.raycast(entity.position, way, 50, entity))
    count("plain", world.raycast(entity.position, way, 50, entity))
end } })
function control() end
function frame_update()
    if input.pressed("jump") then
        entity:call("shoot", world.find("Target").position - entity.position)
    end
end
"#;

/// How many of 100 shots hit, as the shooter saw it and as the server would see it without looking
/// back. Pictures are made at another pace than steps.
fn range(name: &str, line: Conditions, rewind: u64) -> (f64, f64) {
    let settings = NetSettings {
        rewind: Duration::from_millis(rewind),
        ..NetSettings::default()
    };
    let scripts = [("rules", RULES), ("hero", GUN), ("target", TARGET)];
    let target = "entity 1 \"Target\"\n  position 0 1 -10\n  collider box 0.5 1 0.5 kinematic\n  script target\n";
    let mut table = Table::new(name, line, settings, None, &scripts, &arena(target));
    table.join(1);
    table.all_playing();
    table.wait(200);
    let hero = own(&table.server, 2).unwrap();
    let mut rest = 0.0;
    for shot in 0..2700 {
        table.server.frame(STEP).unwrap();
        // 60 steps and 47 pictures a second.
        let guest = &mut table.guests[0];
        rest += STEP;
        if rest >= 1.0 / 47.0 {
            rest -= 1.0 / 47.0;
            guest.frame(1.0 / 47.0).unwrap();
        }
        if shot % 27 == 0 {
            tap(guest, GamepadButton::South);
        }
    }
    table.wait(60);
    let count = |key| number(&table.server, hero, key).unwrap_or(0.0);
    let (shots, hits, plain) = (count("shots"), count("hits"), count("plain"));
    println!("{name}: {hits} of {shots} hit, {plain} without looking back");
    assert_eq!(shots, 100.0);
    (hits, plain)
}

#[test]
fn a_shot_hits_what_the_shooter_saw() {
    let line = "delay=50,jitter=10,loss=5".parse().unwrap();
    let (hits, plain) = range("shots", line, 400);
    assert!(hits >= 98.0, "{hits}");
    assert!(plain < 20.0, "{plain}");
    let far = "delay=100,jitter=20,loss=5".parse().unwrap();
    let (hits, _) = range("far", far, 400);
    assert!(hits >= 90.0, "{hits}");
}

#[test]
fn nobody_shoots_further_back_than_the_limit() {
    // 300 ms and more behind the server, of which the server makes up for 100.
    let (hits, _) = range("limit", "delay=150".parse().unwrap(), 100);
    assert!(hits < 20.0, "{hits}");
}
