//! Lights, colours and effects that the server changes, as the others see them.

use super::*;
use crate::effects::count;
use crate::looks::{PLAIN, RED, TINTED, USUAL, build, colors, lamp, say};

fn greens(game: &Game) -> usize {
    let picture = game.picture();
    let tints = picture.effects.iter().map(|shown| shown.running.tuning);
    tints
        .filter(|now| now.tint == [0.0, 1.0, 0.0, 1.0] && (now.amount - 1.0).abs() < 1e-6)
        .count()
}

/// Nobody has anything to steer here.
fn joined(table: &Table) -> bool {
    let mut guests = table.guests.iter();
    guests.all(|game| game.connection() == Connection::Playing)
}

#[test]
fn everybody_sees_changed_looks_also_who_comes_later() {
    let mut table = Table::build("looks", bad_line(), NetSettings::default(), None, build);
    table.join(1);
    table.until(900, "one plays", joined);
    for what in ["red", "play"] {
        say(&mut table.server, what);
    }
    table.until(120, "the first one sees it", |table| {
        let guest = &table.guests[0];
        lamp(guest) == Some(RED) && colors(guest) == Some(TINTED)
    });
    table.wait(90);
    let guest = &table.guests[0];
    assert_eq!((guest.picture().effects.len(), greens(guest)), (2, 0));

    say(&mut table.server, "more");
    table.until(120, "the effect changes", |table| {
        greens(&table.guests[0]) == 1
    });
    // Changed, not started once more.
    assert_eq!(table.guests[0].picture().effects.len(), 2);

    table.join(2);
    table.until(900, "two play", joined);
    table.until(120, "the second one sees all of it", |table| {
        let guest = &table.guests[1];
        lamp(guest) == Some(RED) && colors(guest) == Some(TINTED) && greens(guest) == 1
    });

    say(&mut table.server, "usual");
    say(&mut table.server, "hide");
    table.until(120, "nothing but the free fire is seen", |table| {
        let seen = |guest: &Game| {
            let picture = guest.picture();
            (picture.models.len(), picture.effects.len()) == (0, 1) && lamp(guest).is_none()
        };
        table.guests.iter().all(seen)
    });
    say(&mut table.server, "show");
    table.until(120, "all is as it was", |table| {
        let usual = |guest: &Game| lamp(guest) == Some(USUAL) && colors(guest) == Some(PLAIN);
        table.guests.iter().all(usual)
    });
    table.wait(90);
    assert!(table.guests.iter().all(|guest| count(guest, "sparks") > 70));
}
