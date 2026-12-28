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

/// Everybody makes the waves of the others from where they are shown.
#[test]
fn whoever_swims_makes_waves_on_every_computer() {
    let scripts = [("rules", RULES), ("hero", HERO)];
    let body = "entity 1 \"Sea\"\n  position 0 4 0\n  water sea deep 30 waves 0.3 9 to 40\n";
    let settings = NetSettings::default();
    let mut table = Table::new("waves", bad_line(), settings, None, &scripts, &arena(body));
    table.join(1);
    table.join(2);
    table.all_playing();
    table.wait(200);
    let me = table.guests[0].world().local_player().unwrap();
    let hero = own(&table.guests[0], me).unwrap();
    let seen = |table: &Table| {
        let stirs = |game: &Game| {
            let found = game
                .picture()
                .stirs
                .into_iter()
                .find(|stir| stir.id == hero);
            found.map(|stir| stir.at).unwrap()
        };
        [&table.guests[0], &table.guests[1]].map(stirs)
    };
    let gone = |from: [f32; 2], to: [f32; 2]| (to[0] - from[0]).hypot(to[1] - from[1]);
    let first = seen(&table);
    let (mut last, mut most) = (first, [0.0_f32; 2]);
    for _ in 0..180 {
        stick(&mut table.guests[0], 0.0, 1.0);
        table.frame();
        let now = seen(&table);
        for k in 0..2 {
            most[k] = most[k].max(gone(last[k], now[k]));
        }
        last = now;
    }
    let ways = [0, 1].map(|k| gone(first[k], last[k]));
    println!("went {ways:.2?} m, {most:.3?} m in a picture at most");
    // The other one sees it a little later, but as smoothly.
    assert!(ways.iter().all(|way| *way > 3.0), "{ways:?}");
    assert!((ways[0] - ways[1]).abs() < 2.0, "{ways:?}");
    assert!(most[1] < most[0] * 2.0 + 0.02, "{most:?}");
}
