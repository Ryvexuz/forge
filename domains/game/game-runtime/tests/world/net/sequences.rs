//! Cutscenes in a game of several players: everybody sees the same at the same time, also who comes
//! in the middle, and everything is where the server has it afterwards.

use game_runtime::world::NetSettings;
use game_script::SequenceHost as _;

use super::*;
use crate::carry::drawn;
use crate::sequences::write;
use crate::support::stick;

/// How long that sound is, in seconds.
const BOOTS: f64 = 0.1;

const SCENE: &str = r#"{ "format": "sequence", "version": 1, "length": 6, "ends": "ENDS",
    "roles": [
        { "name": "Hero", "position": [[[0, 0, "linear"], [6, 12]], 0.9, 4] },
        { "name": "Lift", "position": [null, [[0, 1], [3, 5], [6, 1]], null] },
        { "name": "Extra", "spawn": "extra", "position": [[[0, 1, "linear"], [6, 7]], 0.5, -3] },
        { "name": "Camera", "spawn": "eye", "position": [0, 5, [[0, 20], [6, 10]]] }],
    "cuts": [{ "at": 0, "camera": "Camera" }],
    "marks": [{ "at": 3, "name": "middle" }],
    "sounds": [{ "at": 1, "sound": "../sounds/boots.wav" }],
    "bars": 0.2,
    "lines": [{ "at": 2, "length": 2, "text": "Look!" }] }"#;

fn table(name: &str, ends: &str) -> Table {
    let body = format!(
        "{HERO_PREFAB}prefab extra\n  node 1 \"Extra\"\n    model cube\n\
         prefab eye\n  node 1 \"Camera\"\n    camera fov 40 near 0.1 far 100\n\
         {FLOOR}entity 99 \"Rules\"\n  script rules\n\
         entity 1 \"Scene\"\n  script director\n  sequence scene\n  role \"Lift\" 2\n\
         entity 2 \"Lift\"\n  position 5 0.5 6\n  model cube\n  collider box 1 1 1 kinematic\n"
    );
    Table::build(name, bad_line(), NetSettings::default(), None, |folder| {
        write(folder, &[("scene", SCENE.replace("ENDS", ends))], &body)
    })
}

/// Where the cutscene of a computer is.
fn time(game: &Game) -> Option<f64> {
    game.world().sequence(1).map(|now| now.time)
}

fn begin(table: &mut Table, hero: EntityId) {
    let request = game_script::SequenceRequest {
        roles: [("Hero".to_owned(), hero)].into(),
        ..Default::default()
    };
    let world = table.server.world_mut();
    world.play_sequence(1, request).unwrap();
}

#[test]
fn everybody_sees_the_same_and_plays_on_afterwards() {
    let mut table = table("scenes", "back");
    table.join(1);
    table.join(2);
    table.all_playing();
    table.wait(60);
    let me = table.guests[0].world().local_player().unwrap();
    let hero = own(&table.server, me).unwrap();
    let before = at(&table.server, hero);
    for guest in &mut table.guests {
        guest.take_sounds();
    }
    begin(&mut table, hero);
    // Who plays the hero wants to walk off, but the cutscene has them.
    stick(&mut table.guests[0], 0.0, 1.0);
    table.until(60, "it plays for everybody", |table| {
        table.guests.iter().all(|guest| time(guest).is_some())
    });
    table.wait(10);
    let mut late = None;
    let mut last: Vec<(f64, Vec3)> = Vec::new();
    for n in 0..180 {
        table.frame();
        if n == 60 {
            late = Some(table.join(3));
        }
        let guests = table.guests.iter().take(2);
        let now: Vec<_> = (guests.clone())
            .map(|guest| (time(guest).unwrap(), at(guest, hero)))
            .collect();
        for (guest, &(time, hero)) in guests.zip(&now) {
            // Everything belongs to the time that this computer shows.
            assert!((hero.x - 2.0 * time as f32).abs() < 2e-3, "{hero:?} {time}");
            assert!((hero.z - 4.0).abs() < 1e-3);
            let view = guest.picture().view;
            assert!(view.eye.y == 5.0 && view.eye.z > 10.0, "{view:?}");
            assert_eq!(guest.world().screen().cover().bars, 0.2);
        }
        for ((before, was), (now, hero)) in last.iter().zip(&now) {
            // A computer may show a little more or less than a step to keep up with the server.
            let passed = now - before;
            assert!((passed / STEP - 1.0).abs() < 0.1, "{}", passed / STEP);
            assert!((f64::from(hero.x - was.x) - 2.0 * passed).abs() < 1e-3);
        }
        last = now;
    }
    // Who came in the middle sees it from there, and what it brought.
    let late = late.unwrap();
    table.until(100, "the last one sees it too", |table| {
        let guest = &table.guests[late];
        time(guest).is_some() && guest.world().find_by_name("Extra").is_some()
    });
    table.wait(20);
    let guest = &table.guests[late];
    let (now, there) = (time(guest).unwrap(), time(&table.guests[1]).unwrap());
    assert!((now - there).abs() < 0.15, "{now} {there}");
    let extra = guest.world().find_by_name("Extra").unwrap();
    let shown = drawn(guest, extra).x;
    assert!((f64::from(shown) - 1.0 - now).abs() < 0.05, "{shown} {now}");

    stick(&mut table.guests[0], 0.0, 0.0);
    table.until(300, "it is over for everybody", |table| {
        table
            .guests
            .iter()
            .chain([&table.server])
            .all(|game| time(game).is_none())
    });
    table.wait(60);
    assert!((at(&table.server, hero) - before).length() < 0.1);
    for guest in &mut table.guests {
        assert_eq!(guest.world().find_by_name("Extra"), None);
        assert_eq!(guest.world().screen().cover().bars, 0.0);
        same_world(&table.server, guest);
    }
    for (n, heard) in [(0, 1), (1, 1), (late, 0)] {
        let sounds = table.guests[n].take_sounds().into_iter();
        let boots = sounds.filter(|sound| {
            // Whoever comes later gets the rest of a sound, and of this one nothing is left.
            matches!(sound, game_runtime::world::SoundCommand::Start(_, voice)
                if (voice.sound == "boots" || voice.sound.ends_with("boots.wav")) && voice.start < BOOTS)
        });
        assert_eq!(boots.count(), heard, "guest {n}");
    }
    // The hero belongs to its player again.
    stick(&mut table.guests[0], -1.0, 0.0);
    table.wait(60);
    stick(&mut table.guests[0], 0.0, 0.0);
    table.wait(60);
    assert!(before.x - at(&table.server, hero).x > 3.0);
    same_world(&table.server, &table.guests[0]);
}

#[test]
fn what_stays_is_so_for_who_comes_later() {
    let mut table = table("scenes-stay", "stay");
    table.join(1);
    table.all_playing();
    let me = table.guests[0].world().local_player().unwrap();
    let hero = own(&table.server, me).unwrap();
    begin(&mut table, hero);
    table.wait(60);
    // Pause, go on elsewhere, and skip.
    let world = table.server.world_mut();
    world.change_sequence(1, None, Some(0.0)).unwrap();
    table.wait(60);
    let there = time(&table.server).unwrap();
    assert!((time(&table.guests[0]).unwrap() - there).abs() < 0.02);
    let world = table.server.world_mut();
    world.change_sequence(1, Some(4.0), Some(1.0)).unwrap();
    table.wait(30);
    assert!(time(&table.guests[0]).unwrap() > 4.0);
    table.server.world_mut().stop_sequence(1, true).unwrap();
    table.wait(60);
    table.join(2);
    table.all_playing();
    table.wait(90);
    for guest in &table.guests {
        assert_eq!(time(guest), None);
        let extra = guest.world().find_by_name("Extra").unwrap();
        assert!((drawn(guest, extra).x - 7.0).abs() < 0.01);
        assert_eq!(guest.world().screen().cover().bars, 0.0);
        same_world(&table.server, guest);
    }
    let x = at(&table.server, hero).x;
    assert!((x - 12.0).abs() < 0.3, "{x}");
}
