//! Roads that the server builds or moves are where everybody stands on them.

use super::*;
use crate::paths::{PIER, hit, level, stands};

#[test]
fn a_bridge_that_the_server_builds_and_moves_is_there_for_everybody() {
    let settings = NetSettings::default();
    let mut table = Table::build("paths", bad_line(), settings, None, |folder| {
        let bridge = "entity 1 \"Bridge\"\n  position 0 30 0\n  path width 4\n  \
                      point -10 0 30\n  point 10 0 30\n  road free\n";
        level(folder, &[], &format!("{PIER}{bridge}"))
    });
    table.join(1);
    let playing = |table: &Table| {
        let mut guests = table.guests.iter();
        guests.all(|game| game.connection() == Connection::Playing)
    };
    table.until(900, "one plays", playing);
    let world = table.server.world_mut();
    let made = world.spawn("pier", stands(Vec3::new(20.0, 30.0, 0.0)), [].into(), true);
    let pier = made.unwrap().root;
    world
        .set_transform(1, stands(Vec3::new(0.0, 40.0, 0.0)))
        .unwrap();
    let name = |game: &Game, at: [f32; 3]| hit(game, at[0], at[1], at[2]).map(|(name, _)| name);
    let both = |table: &Table, deck: f32| {
        table.guests.iter().all(|game| {
            name(game, [20.0, deck + 4.0, -10.0]).as_deref() == Some("Deck road")
                && name(game, [0.0, 43.0, 29.0]).as_deref() == Some("Bridge road")
        })
    };
    table.until(300, "it is there", |table| both(table, 30.0));
    table.join(2);
    table.until(900, "two play", playing);
    let world = table.server.world_mut();
    world
        .set_transform(pier, stands(Vec3::new(20.0, 50.0, 0.0)))
        .unwrap();
    table.until(300, "it has moved", |table| both(table, 50.0));
    table.wait(60);
    for guest in &table.guests {
        same_world(&table.server, guest);
    }
}
