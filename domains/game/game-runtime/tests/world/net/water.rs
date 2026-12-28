//! Swimming ahead of the server.

use super::*;
use crate::support::stick;

/// The waves are the same on every computer at the same step, so there is nothing to put right.
#[test]
fn nothing_to_correct_for_a_swimmer_in_waves() {
    let scripts = [("rules", RULES), ("hero", HERO)];
    let body = "entity 1 \"Sea\"\n  position 0 4 0\n  water sea deep 30 flow 0.3 0.2 waves 0.8 14 to 40\n\
                entity 2 \"Raft\"\n  position 12 4 0\n  collider box 3 0.5 3 dynamic 1500\n";
    let settings = NetSettings::default();
    let mut table = Table::new("swim", bad_line(), settings, None, &scripts, &arena(body));
    table.join(1);
    table.all_playing();
    table.wait(200);
    let before = table.guests[0].net_report().unwrap();
    for frame in 0..900 {
        let turn = frame as f32 * 0.03;
        stick(&mut table.guests[0], turn.sin(), turn.cos());
        table.frame();
    }
    let guest = &table.guests[0];
    let report = guest.net_report().unwrap();
    println!("{before:?} {report:?}");
    assert!(report.compared > before.compared + 350);
    assert_eq!(report.corrections, before.corrections);
    let hero = own(guest, guest.world().local_player().unwrap()).unwrap();
    let height = at(guest, hero).y;
    assert!((2.4..4.4).contains(&height), "{height}");
    // The raft is told by the server, a little late.
    let off = (at(guest, 2) - at(&table.server, 2)).length();
    assert!(off < 0.4, "{off}");
}
