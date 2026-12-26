//! Tags that the server changes, as the others see them.

use super::*;
use crate::tags::{BODY, SCRIPTS, say, with};

#[test]
fn everybody_sees_changed_tags_also_who_comes_later() {
    let settings = NetSettings::default();
    let mut table = Table::new("tags", bad_line(), settings, None, &SCRIPTS, BODY);
    let joined = |table: &Table| {
        let mut guests = table.guests.iter();
        guests.all(|game| game.connection() == Connection::Playing)
    };
    let changed = |game: &Game| (with(game, "machine"), with(game, "scrap")) == (vec![2], vec![1]);
    table.join(1);
    table.until(900, "one plays", joined);
    assert_eq!(with(&table.guests[0], "machine"), [1, 2]);
    say(&mut table.server, "break");
    table.until(120, "the first one sees it", |table| {
        changed(&table.guests[0])
    });
    table.join(2);
    table.until(900, "two play", joined);
    table.until(120, "the second one, too", |table| {
        changed(&table.guests[1])
    });
}
