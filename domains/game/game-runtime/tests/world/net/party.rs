//! Coming, going, and what players may not do.

use game_runtime::world::{Connection, NetSettings};
use game_script::GameHost as _;

use super::*;
use crate::support::{stick, tap};
use window_input::events::GamepadButton;

fn table(name: &str, conditions: Conditions, host: Option<&str>) -> Table {
    let scripts = [("rules", RULES), ("hero", HERO)];
    Table::new(
        name,
        conditions,
        NetSettings::default(),
        host,
        &scripts,
        &arena(""),
    )
}

#[test]
fn everybody_sees_everybody_and_moves_their_own() {
    let mut table = table("everybody", no_line(), Some("Host"));
    table.join(1);
    table.join(2);
    table.all_playing();
    assert_eq!(table.server.connection(), Connection::Hosting);
    let names = |game: &Game| {
        let world = game.world();
        let players = world.players().into_iter();
        players
            .map(|p| world.player(p).unwrap().name)
            .collect::<Vec<_>>()
    };
    table.wait(30);
    for game in std::iter::once(&table.server).chain(&table.guests) {
        assert_eq!(names(game), ["Host", "Guest 1", "Guest 2"]);
        assert_eq!(game.world().find_by_tag("hero").len(), 3);
    }
    // Everybody walks another way.
    stick(&mut table.server, 1.0, 0.0);
    stick(&mut table.guests[0], 0.0, 1.0);
    stick(&mut table.guests[1], 0.0, -1.0);
    table.wait(60);
    for game in std::iter::once(&mut table.server).chain(&mut table.guests) {
        stick(game, 0.0, 0.0);
    }
    table.wait(60);
    let place = |player| at(&table.server, own(&table.server, player).unwrap());
    assert!((place(1).x + 4.0 - 5.0).abs() < 0.2, "{:?}", place(1));
    assert!((place(2).z - 5.0).abs() < 0.2, "{:?}", place(2));
    assert!((place(3).z + 5.0).abs() < 0.2, "{:?}", place(3));
    for guest in &table.guests {
        same_world(&table.server, guest);
        // Nobody saw anything differently.
        let report = guest.net_report().unwrap();
        assert!(report.compared > 60, "{report:?}");
        assert_eq!(report.corrections, 0, "{report:?}");
    }
}

#[test]
fn a_guest_sees_a_key_at_once_and_the_server_agrees_later() {
    let mut table = table("at-once", bad_line(), None);
    table.join(1);
    table.all_playing();
    table.wait(120);
    let me = table.guests[0].world().local_player().unwrap();
    let hero = own(&table.guests[0], me).unwrap();
    let (here, there) = (at(&table.guests[0], hero), at(&table.server, hero));
    assert!((here - there).length() < 0.01);
    stick(&mut table.guests[0], 1.0, 0.0);
    table.frame();
    table.frame();
    let moved = at(&table.guests[0], hero).x - here.x;
    assert!(moved > 0.05, "{moved}");
    assert_eq!(
        at(&table.server, hero),
        there,
        "the news is still on its way"
    );
    tap(&mut table.guests[0], GamepadButton::South);
    table.wait(60);
    stick(&mut table.guests[0], 0.0, 0.0);
    table.wait(90);
    same_world(&table.server, &table.guests[0]);
    assert_eq!(number(&table.server, hero, "steps"), Some(1.0));
    assert_eq!(number(&table.guests[0], hero, "steps"), Some(1.0));
}

/// Nothing depends on the clock or on chance, so that a game that went wrong can be played again.
#[test]
fn the_same_input_and_the_same_line_give_the_same_game() {
    let play = || {
        let mut table = table("same", bad_line(), None);
        table.join(1);
        table.join(2);
        for frame in 0..400 {
            for (index, guest) in table.guests.iter_mut().enumerate() {
                let turn = frame as f32 * 0.03 + index as f32;
                stick(guest, turn.sin(), turn.cos());
            }
            table.frame();
        }
        let sums: Vec<u64> = std::iter::once(&table.server)
            .chain(&table.guests)
            .map(Game::checksum)
            .collect();
        let reports: Vec<_> = table.guests.iter().map(Game::net_report).collect();
        (sums, format!("{reports:?}"))
    };
    assert_eq!(play(), play());
}
