//! Trees that the server fells are gone for everybody.

use game_script::PlantHost as _;

use super::*;
use crate::plants::{beside, trees, wood_level};

#[test]
fn a_felled_tree_is_gone_for_everybody_also_who_comes_later() {
    for wide in [false, true] {
        let name = format!("plants-{wide}");
        let settings = NetSettings::default();
        let mut table = Table::build(&name, bad_line(), settings, None, |folder| {
            wood_level(folder, wide, "")
        });
        table.join(1);
        let playing = |table: &Table| {
            let mut guests = table.guests.iter();
            guests.all(|game| game.connection() == Connection::Playing)
        };
        table.until(900, "one plays", playing);
        table.wait(60);
        let around = Vec3::new(12.0, 0.0, 9.0);
        let all = trees(&mut table.server, around, 12.0);
        assert_eq!(trees(&mut table.guests[0], around, 12.0), all);
        let tree = all[0].clone();
        assert!(beside(&table.guests[0], &tree).is_some());
        let world = table.server.world_mut();
        world.clear_plants(tree.at, 0.1, Some("Pine")).unwrap();
        table.until(120, "the first one sees it", |table| {
            beside(&table.guests[0], &tree).is_none()
        });
        table.join(2);
        table.until(900, "two play", playing);
        table.wait(60);
        for guest in &mut table.guests {
            assert_eq!(trees(guest, around, 12.0), all[1..]);
            assert_eq!(beside(guest, &tree), None);
            assert!(beside(guest, &all[1]).is_some());
        }
    }
}
