//! Key and door for two over a bad line: what each of them sees and hears.

use game_runtime::world::{NetSettings, Outcome, SoundCommand};
use window_input::events::GamepadButton;

use super::*;
use crate::support::{copy_folder, key_and_door, stick, tap};

fn gate(name: &str) -> Table {
    let settings = NetSettings::default();
    let mut table = Table::build(name, bad_line(), settings, None, |folder| {
        copy_folder(&key_and_door(), &folder.0);
        folder.0.join("levels/gate.bslevel")
    });
    table.join(1);
    table.join(2);
    let figures = |table: &Table| {
        let guests = table.guests.iter();
        guests.map(figure).filter(Option::is_some).count() == 2
    };
    table.until(900, "two figures", figures);
    table.wait(60);
    table
}

fn figure(game: &Game) -> Option<EntityId> {
    let world = game.world();
    let me = world.local_player()?;
    let mut figures = world.find_by_tag("player").into_iter();
    figures.find(|id| world.owner(*id) == Some(me))
}

/// Walks the figure of a guest to a place on the ground, for `frames` at most.
fn walk(table: &mut Table, guest: usize, x: f32, z: f32, frames: usize) {
    for _ in 0..frames {
        let game = &mut table.guests[guest];
        let at = figure(game).map(|figure| at(game, figure));
        let way = at.map_or(Vec3::ZERO, |at| Vec3::new(x - at.x, 0.0, z - at.z));
        if way.length() < 0.1 {
            break;
        }
        let way = way.normalize();
        stick(game, way.x, way.z);
        table.frame();
    }
    stick(&mut table.guests[guest], 0.0, 0.0);
}

fn clip(game: &Game, id: EntityId) -> String {
    let animation = game.world().animation(id);
    animation.map_or(String::new(), |a| a.clip().unwrap_or_default().to_owned())
}

#[test]
fn hints_and_cameras_are_for_one_and_animations_for_all() {
    let mut table = gate("screens");
    let first = figure(&table.guests[0]).unwrap();
    walk(&mut table, 0, 0.0, 2.0, 100);
    // Still on the way.
    stick(&mut table.guests[0], 0.0, -1.0);
    table.wait(30);
    for game in std::iter::once(&table.server).chain(&table.guests) {
        assert_eq!(clip(game, first), "walk");
    }
    table.wait(90);
    let hint = |game: &Game| game.world().screen().text("hint").is_some();
    assert!(hint(&table.guests[0]));
    assert!(!hint(&table.guests[1]) && !hint(&table.server));
    stick(&mut table.guests[0], 0.0, 0.0);
    table.wait(60);
    for guest in &table.guests {
        assert_eq!(clip(guest, first), "idle");
        let eye = guest.picture().view.eye;
        let over = at(guest, figure(guest).unwrap()) + Vec3::new(0.0, 9.0, 7.0);
        assert!((eye - over).length() < 0.05, "{eye:?} {over:?}");
        // Everybody sees the same clock, a moment later than the server.
        let left = |game: &Game| {
            let text = game.world().screen().text("clock");
            text.unwrap().text.parse::<i32>().unwrap()
        };
        let there = table.server.world().property(1, "left");
        let Some(ScriptValue::Number(there)) = there else {
            panic!("no clock: {there:?}");
        };
        assert!((left(guest) - there as i32).abs() <= 1);
    }
}

#[test]
fn whoever_is_caught_loses_for_all_and_any_player_can_try_again() {
    let mut table = gate("caught");
    for guest in &mut table.guests {
        guest.take_sounds();
    }
    walk(&mut table, 1, 6.0, 0.0, 400);
    let lost = Outcome::Lost("A guard caught you.".into());
    table.until(200, "the end", |table| {
        table.guests.iter().all(|guest| guest.outcome() == lost)
    });
    table.wait(30);
    let alarm = |command: &SoundCommand| matches!(command, SoundCommand::Start(_, voice) if voice.sound == "alarm");
    for guest in &mut table.guests {
        assert!(guest.take_sounds().iter().any(alarm));
        assert_eq!(guest.world().screen().menu().unwrap().0, "lost");
    }
    // Nobody walks on, not even on their own screen.
    let before = figure(&table.guests[0]).map(|id| at(&table.guests[0], id));
    walk(&mut table, 0, 0.0, 0.0, 30);
    let after = figure(&table.guests[0]).map(|id| at(&table.guests[0], id));
    assert!((before.unwrap() - after.unwrap()).length() < 0.05);

    tap(&mut table.guests[0], GamepadButton::South);
    table.until(300, "another try", |table| {
        let ready = |guest: &Game| guest.outcome() == Outcome::Playing && figure(guest).is_some();
        table.guests.iter().all(ready)
    });
    table.wait(120);
    for guest in &table.guests {
        assert!(guest.world().screen().menu().is_none());
        // Cameras follow on every screen by themselves, but the figures are the same.
        for id in guest.world().find_by_tag("player") {
            assert!(at(guest, id).z > 8.9);
            assert!((at(guest, id) - at(&table.server, id)).length() < 0.01);
        }
    }
}
