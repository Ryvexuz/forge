//! Levels that end, players who come back, and players who cannot come in.

use std::time::Duration;

use game_runtime::world::{Connection, NetSettings, Outcome};

use super::*;
use crate::support::{stick, tap};
use window_input::events::GamepadButton;

/// Whoever jumps opens the way: from the first level to the second one, and there to victory.
const WAY: &str = r#"
function fixed_update()
    for _, hero in world.find_all("hero") do
        if hero.position.y > 2 then
            if world.find("Cellar") then game.win("out!") else game.load_level("cellar") end
        end
    end
end
function on_player_joined(player) print("joined", player) end
function on_player_left(player) print("left", player, net.owner(world.find("Lamp"))) end
"#;

fn two_levels(name: &str, conditions: Conditions, settings: NetSettings) -> Table {
    Table::build(name, conditions, settings, None, |folder| {
        let assets = write_scripts(folder, &[("rules", RULES), ("hero", HERO), ("way", WAY)]);
        let way = "entity 1 \"Way\"\n  script way\nentity 2 \"Lamp\"\n  position 3 1 3\n";
        let cellar = format!("{way}entity 3 \"Cellar\"\n  position 0 5 0\n");
        folder.level("cellar", &pairs(&assets), &arena(&cellar));
        folder.level("arena", &pairs(&assets), &arena(way))
    })
}

fn quick() -> NetSettings {
    NetSettings {
        rejoin: Duration::from_secs(2),
        ..NetSettings::default()
    }
}

#[test]
fn everybody_goes_to_the_next_level_and_wins_there() {
    let mut table = two_levels("levels", bad_line(), NetSettings::default());
    table.join(1);
    table.join(2);
    table.all_playing();
    table.wait(60);
    tap(&mut table.guests[0], GamepadButton::South);
    table.until(200, "the cellar", |table| {
        let mut all = std::iter::once(&table.server).chain(&table.guests);
        all.all(|game| game.level_name() == "cellar")
    });
    table.all_playing();
    table.wait(120);
    for guest in &table.guests {
        same_world(&table.server, guest);
        assert_eq!(guest.outcome(), Outcome::Playing);
    }
    let after = "joined 2,joined 3,joined 2,joined 3";
    assert_eq!(printed(&mut table.server).join(","), after);

    tap(&mut table.guests[1], GamepadButton::South);
    let won = Outcome::Won("out!".to_owned());
    table.until(200, "victory", |table| {
        table.guests.iter().all(|guest| guest.outcome() == won)
    });
    // Whoever comes later hears of it as well.
    let late = table.join(3);
    table.all_playing();
    table.until(60, "the news", |table| table.guests[late].outcome() == won);

    // Back to the start, by the server.
    assert!(table.guests[0].start_level("arena").is_err());
    table.server.start_level("arena").unwrap();
    table.wait(60);
    table.all_playing();
    table.wait(120);
    for guest in &table.guests {
        assert_eq!(guest.level_name(), "arena");
        assert_eq!(guest.outcome(), Outcome::Playing);
        same_world(&table.server, guest);
    }
}

#[test]
fn a_level_that_restarts_again_and_again_ends_the_same_for_all() {
    let mut table = two_levels("restarts", bad_line(), NetSettings::default());
    table.join(1);
    table.join(2);
    // Also while they are still on their way into the one before.
    for wait in [3, 40, 7, 90, 1, 20] {
        table.wait(wait);
        table.server.start_level("arena").unwrap();
    }
    table.wait(40);
    table.all_playing();
    stick(&mut table.guests[1], 1.0, 1.0);
    table.wait(60);
    stick(&mut table.guests[1], 0.0, 0.0);
    table.wait(120);
    for guest in &table.guests {
        same_world(&table.server, guest);
    }
}

#[test]
fn whoever_loses_the_connection_gets_their_things_back() {
    let mut table = two_levels("rejoin", no_line(), quick());
    table.join(1);
    table.join(2);
    table.all_playing();
    stick(&mut table.guests[0], 1.0, 0.0);
    table.wait(40);
    let hero = own(&table.server, 2).unwrap();

    // The cable is pulled, and the same person starts the game again.
    table.guests.remove(0);
    table.wait(30);
    assert!(own(&table.server, 2).is_some());
    let before = at(&table.server, hero);
    let back = table.join(1);
    table.all_playing();
    table.wait(30);
    let guest = &table.guests[back];
    assert_eq!(guest.world().local_player(), Some(2));
    assert_eq!(own(guest, 2), Some(hero));
    assert_eq!(table.server.world().players(), [2, 3]);
    // It stood still, or went on with the last key for a moment, but it is nowhere else.
    assert!((at(guest, hero) - before).length() < 1.0);
    same_world(&table.server, guest);
    stick(&mut table.guests[back], 0.0, 1.0);
    table.wait(30);
    assert!(at(&table.server, hero).z > 1.0);
    let said = printed(&mut table.server);
    assert_eq!(said, ["joined 2", "joined 3"], "nobody left");
}

#[test]
fn whoever_does_not_come_back_is_gone_after_a_while() {
    let mut table = two_levels("gone", no_line(), quick());
    table.join(1);
    table.join(2);
    table.all_playing();
    // On purpose: at once.
    let mut first = table.guests.remove(0);
    first.leave();
    assert_eq!(first.connection(), Connection::Ended("you left".to_owned()));
    table.wait(10);
    assert_eq!(table.server.world().players(), [3]);
    assert!(own(&table.server, 2).is_none());
    // The connection breaks: only after the time to come back.
    drop(table.guests.remove(0));
    table.until(60 * 12, "the timeout", |table| {
        let world = table.server.world();
        world.player(3).is_some_and(|player| !player.connected)
    });
    assert!(own(&table.server, 3).is_some());
    table.wait(60);
    assert!(own(&table.server, 3).is_some());
    table.wait(70);
    assert!(own(&table.server, 3).is_none());
    assert_eq!(table.server.world().players(), [0; 0]);
    let said = printed(&mut table.server);
    let expected = ["joined 2", "joined 3", "left 2 nil", "left 3 nil"];
    assert_eq!(said, expected);
    // The place is free, and it is not the same player any more.
    table.join(2);
    table.all_playing();
    assert_eq!(table.guests[0].world().local_player(), Some(4));
}

fn ended(game: &Game) -> Option<String> {
    match game.connection() {
        Connection::Ended(why) => Some(why),
        _ => None,
    }
}

#[test]
fn who_cannot_come_in_hears_why() {
    let settings = NetSettings {
        max_players: 2,
        ..NetSettings::default()
    };
    let mut table = two_levels("full", no_line(), settings);
    table.join(1);
    table.join(2);
    table.all_playing();
    let third = table.join(3);
    table.until(60, "no room", |table| ended(&table.guests[third]).is_some());
    assert_eq!(ended(&table.guests[2]).unwrap(), "the server is full");
    table.guests[0].leave();
    table.wait(5);

    // A place is free, but this one has another version of the level.
    let other = Folder::new("net-full-other");
    let assets = write_scripts(&other, &[("rules", RULES), ("hero", HERO)]);
    let level = other.level("arena", &pairs(&assets), &arena(""));
    let game = join_game(&level, &table.net, 90, 9);
    table.guests.push(game);
    table.until(60, "another level", |table| {
        ended(&table.guests[3]).is_some()
    });
    let why = ended(&table.guests[3]).unwrap();
    assert!(why.contains("both need the same version"), "{why}");
    // Those who play do not notice.
    table.wait(30);
    same_world(&table.server, &table.guests[1]);

    // Nobody is at home.
    let nobody = SimNet::new(3, no_line());
    let mut game = join_game(&table.level, &nobody, 5, 1);
    for _ in 0..60 * 15 {
        game.frame(STEP).unwrap();
    }
    assert!(ended(&game).is_some());

    // The server stops.
    table.server.leave();
    table.wait(5);
    let why = ended(&table.guests[1]).unwrap();
    assert_eq!(why, "the server has stopped");
}
