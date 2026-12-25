//! Bodies in a game of several players: the server lets them fall, and everybody sees them lie in
//! the same place.

use game_runtime::world::NetSettings;
use game_script::{CarryHost as _, LimpHost as _};

use super::*;
use crate::balance::PUSHED;
use crate::limp::{FALLS, GUY, around, corners, farthest, tell, worker, worker_model};
use crate::support::key_and_door;

const PREFAB: &str = "prefab hero\n  node 1 \"Hero\"\n";

/// A hero with a figure, who does what events say.
fn hero() -> String {
    // What `control` does goes on while the hero lies there.
    format!("{HERO}{FALLS}")
}

fn table(name: &str) -> Table {
    let body = format!(
        "{PREFAB}{GUY}    script hero\n    tags hero\n{FLOOR}entity 99 \"Rules\"\n  script rules\n\
         entity 1 \"Guy\"\n  position 4 0.9 -4\n{GUY}  script falls\n"
    );
    Table::build(name, bad_line(), NetSettings::default(), None, |folder| {
        let model = std::fs::read(key_and_door().join("models/player.glb")).unwrap();
        folder.write("figure.glb", &model);
        let hero = hero();
        let scripts = [("rules", RULES), ("hero", hero.as_str()), ("falls", FALLS)];
        let mut assets = write_scripts(folder, &scripts);
        assets.push(("figure".to_owned(), "figure.glb".to_owned()));
        folder.level("arena", &pairs(&assets), &body)
    })
}

/// How far the figures of an entity differ on two computers.
fn off(a: &Game, b: &Game, id: EntityId) -> f32 {
    let (a, b) = (corners(a, id), corners(b, id));
    let pairs = a.iter().zip(&b);
    pairs.map(|(a, b)| (*a - *b).length()).fold(0.0, f32::max)
}

#[test]
fn everybody_sees_the_same_body_and_who_comes_later_does_too() {
    let mut table = table("bodies");
    table.join(1);
    table.all_playing();
    table.wait(60);
    tell(&mut table.server, "Guy", "shot");
    let mut leap = 0.0_f32;
    let mut before = corners(&table.guests[0], 1);
    for _ in 0..240 {
        table.frame();
        let now = corners(&table.guests[0], 1);
        for (a, b) in before.iter().zip(&now) {
            leap = leap.max((*a - *b).length());
        }
        before = now;
    }
    assert!(leap < 0.3, "it leaps by {leap} m in a step");
    assert!(table.guests[0].world().is_limp(1));
    let (_, high) = around(&corners(&table.guests[0], 1));
    assert!(high.y < 0.75, "{high:?}");
    let apart = off(&table.server, &table.guests[0], 1);
    assert!(apart < 0.03, "{apart}");
    same_world(&table.server, &table.guests[0]);

    table.join(2);
    table.all_playing();
    table.wait(30);
    let apart = off(&table.server, &table.guests[1], 1);
    assert!(apart < 0.03, "{apart}");

    tell(&mut table.server, "Guy", "up");
    table.wait(120);
    for guest in &table.guests {
        assert!(!guest.world().is_limp(1));
        assert!(around(&corners(guest, 1)).1.y > 1.5);
        same_world(&table.server, guest);
    }
}

#[test]
fn a_player_who_falls_cannot_walk_until_they_are_up_again() {
    let mut table = table("fallen");
    table.join(1);
    table.all_playing();
    table.wait(60);
    let me = table.guests[0].world().local_player().unwrap();
    let hero = own(&table.guests[0], me).unwrap();
    let event = |name: &str| game_script::Event {
        name: name.to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    };
    crate::support::stick(&mut table.guests[0], 1.0, 0.0);
    table.wait(30);
    table.server.send_event(Some(hero), event("drop"));
    table.wait(150);
    let lay = at(&table.server, hero);
    assert!(table.guests[0].world().is_limp(hero));
    table.wait(60);
    let still = at(&table.server, hero);
    assert!((still - lay).length() < 0.02, "{lay:?} {still:?}");
    let apart = off(&table.server, &table.guests[0], hero);
    assert!(apart < 0.03, "{apart}");
    table.server.send_event(Some(hero), event("up"));
    table.wait(90);
    let gone = at(&table.guests[0], hero) - lay;
    assert!(gone.x > 3.0, "{gone:?}");
    crate::support::stick(&mut table.guests[0], 0.0, 0.0);
    table.wait(120);
    let at = at(&table.guests[0], hero);
    assert!((at.y - 0.9).abs() < 0.05, "{at:?}");
    same_world(&table.server, &table.guests[0]);
}

#[test]
fn everybody_sees_somebody_take_a_blow() {
    let mut table = table("blow");
    for n in [1, 2] {
        table.join(n);
    }
    table.all_playing();
    table.wait(60);
    let calm: Vec<_> = table.guests.iter().map(|guest| corners(guest, 1)).collect();
    let before = off(&table.server, &table.guests[0], 1);
    tell(&mut table.server, "Guy", "hit");
    let mut most = [0.0_f32; 2];
    for _ in 0..60 {
        table.frame();
        for ((most, calm), guest) in most.iter_mut().zip(&calm).zip(&table.guests) {
            *most = most.max(farthest(calm, &corners(guest, 1)));
        }
    }
    assert!(most.iter().all(|most| *most > 0.06), "{most:?}");
    table.wait(120);
    let apart = off(&table.server, &table.guests[0], 1);
    assert!(apart < before + 0.01, "{before} {apart}");
}

#[test]
fn everybody_sees_somebody_keep_their_balance_or_lose_it() {
    let pushed =
        |force: u32| format!("  property way number 0.6\n  property force number {force}\n");
    let body = format!(
        "{PREFAB}{GUY}    script hero\n    tags hero\n{FLOOR}entity 99 \"Rules\"\n  script rules\n{}{}",
        worker(1, "4 0.9 -4", &pushed(96)),
        worker(2, "8 0.9 -4", &pushed(180)),
    );
    let mut table = Table::build(
        "balance",
        bad_line(),
        NetSettings::default(),
        None,
        |folder| {
            let model = std::fs::read(key_and_door().join("models/player.glb")).unwrap();
            folder.write("figure.glb", &model);
            let hero = hero();
            let scripts = [
                ("rules", RULES),
                ("hero", hero.as_str()),
                ("catches", PUSHED),
            ];
            let mut assets = write_scripts(folder, &scripts);
            assets.push(("figure".to_owned(), "figure.glb".to_owned()));
            assets.extend(worker_model(folder));
            folder.level("arena", &pairs(&assets), &body)
        },
    );
    for n in [1, 2] {
        table.join(n);
    }
    table.all_playing();
    table.wait(60);
    let feet = |game: &Game| {
        ["foot.l", "foot.r"].map(|foot| game.world().joint_place(201, foot).unwrap().translation)
    };
    let stood = feet(&table.guests[0]);
    for name in ["Worker 1", "Worker 2"] {
        tell(&mut table.server, name, "push");
    }
    let mut before: Vec<_> = table.guests.iter().map(feet).collect();
    let (mut slid, mut steps, mut lifted) = ([0.0_f32; 2], [0; 2], [[false; 2]; 2]);
    let mut busy = [0; 2];
    for _ in 0..240 {
        table.frame();
        for (n, guest) in table.guests.iter().enumerate() {
            let now = feet(guest);
            let off = [0, 1].map(|foot| (now[foot] - before[n][foot]).length());
            let unsteady = guest.world().is_unsteady(1);
            if unsteady && busy[n] > 0 {
                slid[n] = slid[n].max(off[0].min(off[1]));
            }
            busy[n] += usize::from(unsteady);
            for foot in 0..2 {
                let up = now[foot].y > stood[foot].y + 0.01;
                steps[n] += usize::from(up && !lifted[n][foot]);
                lifted[n][foot] = up;
            }
            before[n] = now;
        }
    }
    println!("slid {slid:.3?}, {steps:?} steps, busy {busy:?}");
    // Feet stand on every computer, although each works out the steps by itself.
    assert!(slid.iter().all(|slid| *slid < 0.01), "{slid:?}");
    assert!(steps.iter().all(|steps| *steps >= 2), "{steps:?}");
    for guest in &table.guests {
        assert!(!guest.world().is_limp(1) && guest.world().is_limp(2));
        assert!(!guest.world().is_unsteady(1));
        let [ours, theirs] = [&table.server, guest].map(&feet);
        for (a, b) in ours.iter().zip(theirs) {
            assert!((*a - b).length() < 0.05, "{a:?} {b:?}");
        }
    }
}
