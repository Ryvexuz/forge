//! Colours of materials that take their time, as the others see them.

use super::*;
use crate::looks::say;
use crate::paint::{build, heat, look};

#[test]
fn everybody_sees_a_colour_come_also_who_comes_later() {
    let settings = NetSettings::default();
    let mut table = Table::build("paint", bad_line(), settings, None, build);
    let joined = |table: &Table| {
        let mut guests = table.guests.iter();
        guests.all(|game| game.connection() == Connection::Playing)
    };
    table.join(1);
    table.until(900, "one plays", joined);
    say(&mut table.server, "slowly");
    let mut seen = Vec::new();
    for _ in 0..120 {
        table.frame();
        seen.push(heat(&table.guests[0]));
    }
    // It gets there in steps no longer than it takes, and never back.
    assert!(seen.is_sorted(), "{seen:?}");
    let on_the_way = seen.iter().filter(|heat| (0.01..3.99).contains(*heat));
    assert!(on_the_way.count() > 40, "{seen:?}");
    assert_eq!(seen.last(), Some(&4.0));

    table.join(2);
    table.until(900, "two play", joined);
    table.until(120, "the second one sees the colour of now", |table| {
        look(&table.guests[1]) == look(&table.server)
    });
    // Longer ago than it took.
    say(&mut table.server, "back");
    table.wait(120);
    assert!(table.guests.iter().all(|guest| heat(guest) == 0.0));
}
