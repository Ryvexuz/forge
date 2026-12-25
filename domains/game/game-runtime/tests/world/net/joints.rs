//! Doors and cars in a game of several players: the server moves them, everybody sees it.

use foundation::vec::Vec3;
use game_runtime::world::NetSettings;
use game_script::JointHost as _;

use super::*;
use crate::joints::{CAR, DRIVER};

const DOOR: &str = "entity 20 \"Door\"\n  position 6.5 1.1 -4\n  collider box 0.9 2 0.08 dynamic 30\n  \
                    joint hinge at -0.5 0 0 axis 0 1 0 limits -110 0 spring 0 1 1\n  script door\n";
const OPENS: &str = "function on_event() entity:set_spring(-100) end";

fn tell(table: &mut Table, name: &str) {
    let event = game_script::Event {
        name: name.to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    };
    table.server.send_event(None, event);
}

#[test]
fn everybody_sees_the_door_open_and_the_wheels_turn() {
    let scripts = [
        ("rules", RULES),
        ("hero", HERO),
        ("door", OPENS),
        ("driver", DRIVER),
    ];
    let settings = NetSettings::default();
    let body = arena(&format!("{DOOR}{CAR}"));
    let mut table = Table::new("doors", bad_line(), settings, None, &scripts, &body);
    table.join(1);
    table.all_playing();
    table.wait(120);
    tell(&mut table, "go");
    let speed = |game: &Game| game.world().vehicle(1).unwrap().speed;
    let mut fastest = 0.0_f32;
    for _ in 0..90 {
        table.frame();
        fastest = fastest.max(speed(&table.guests[0]));
    }
    // The guest sees it a little later.
    let there = speed(&table.server);
    assert!(
        fastest > 0.6 * there && fastest < 1.3 * there,
        "{fastest} {there}"
    );
    tell(&mut table, "stop");
    table.wait(240);
    let guest = &table.guests[0];
    same_world(&table.server, guest);
    let car = at(guest, 1);
    assert!(car.z < -5.0, "{car:?}");
    for (wheel, x, z) in [
        (2, -0.85, -1.35),
        (3, 0.85, -1.35),
        (4, -0.85, 1.35),
        (5, 0.85, 1.35),
    ] {
        let off = at(guest, wheel) - Vec3::new(car.x + x, 0.35, car.z + z);
        assert!(off.length() < 0.05, "wheel {wheel} is off by {off:?}");
        let rolled = guest.world().entities().get(wheel).unwrap().rolled();
        let way = rolled.unwrap() * 0.35;
        assert!((way + car.z).abs() < 0.5, "{way} {car:?}");
    }
    let door = at(guest, 20);
    assert!(door.z > -3.6 && door.x < 6.1, "{door:?}");
}
