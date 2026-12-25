//! Things in hands in a game of several players: everybody sees who has them, and where they fall.

use game_runtime::world::NetSettings;
use game_script::CarryHost as _;

use super::*;
use crate::carry::{CRATE, at_arm, drawn, near};
use crate::limp::GUY;
use crate::support::{cube, key_and_door, stick};

/// Takes the crate at its feet and throws it, when the server says so.
const TAKES: &str = r#"
function on_event(name)
    local crate = world.find("Crate")
    if name == "take" then
        crate:attach_to(entity, { joint = "arm.r", position = vector.create(0, -0.4, 0) })
    elseif name == "reach" then
        crate:attach_to(entity, { joint = "arm.r", position = vector.create(0, -0.4, 0), seconds = 0.5 })
    elseif name == "throw" then
        crate:detach()
        -- Away from the hero, who looks along x.
        crate.velocity = vector.create(0, 4, 6)
    end
end
"#;

fn table(name: &str) -> Table {
    let body = format!(
        "prefab hero\n  node 1 \"Hero\"\n{GUY}    script hero\n    tags hero\n{FLOOR}\
         entity 99 \"Rules\"\n  script rules\n\
         entity 2 \"Crate\"\n  position 0 0.2 -3\n  model cube\n{CRATE}"
    );
    Table::build(name, bad_line(), NetSettings::default(), None, |folder| {
        let model = std::fs::read(key_and_door().join("models/player.glb")).unwrap();
        folder.write("figure.glb", &model);
        folder.write("cube.glb", &cube(6));
        let hero = format!("{HERO}{TAKES}");
        let scripts = [("rules", RULES), ("hero", hero.as_str())];
        let mut assets = write_scripts(folder, &scripts);
        assets.push(("figure".to_owned(), "figure.glb".to_owned()));
        assets.push(("cube".to_owned(), "cube.glb".to_owned()));
        folder.level("arena", &pairs(&assets), &body)
    })
}

fn event(name: &str) -> game_script::Event {
    game_script::Event {
        name: name.to_owned(),
        data: None,
        sender: None,
        everywhere: false,
    }
}

#[test]
fn everybody_sees_the_crate_in_the_hand_and_who_comes_later_does_too() {
    let mut table = table("carry");
    table.join(1);
    table.join(2);
    table.all_playing();
    table.wait(60);
    let me = table.guests[0].world().local_player().unwrap();
    let hero = own(&table.server, me).unwrap();
    let hand = Vec3::new(0.0, -0.4, 0.0);
    table.server.send_event(Some(hero), event("take"));
    table.until(120, "it is in the hand", |table| {
        let mut guests = table.guests.iter();
        guests.all(|guest| guest.world().carrier(2) == Some(hero))
    });
    // The one who has it walks, which their own computer does not wait for.
    stick(&mut table.guests[0], 1.0, 0.0);
    for _ in 0..90 {
        table.frame();
        for guest in &table.guests {
            near(drawn(guest, 2), at_arm(guest, hero, hand), 2e-3);
        }
    }
    stick(&mut table.guests[0], 0.0, 0.0);
    let late = table.join(3);
    table.all_playing();
    table.wait(60);
    assert_eq!(table.guests[late].world().carrier(2), Some(hero));
    for guest in &table.guests {
        near(drawn(guest, 2), at_arm(guest, hero, hand), 2e-3);
    }

    let from = at(&table.server, 2);
    table.server.send_event(Some(hero), event("throw"));
    let mut leap = 0.0_f32;
    let mut before: Vec<Vec3> = table.guests.iter().map(|g| drawn(g, 2)).collect();
    for _ in 0..240 {
        table.frame();
        for (guest, before) in table.guests.iter().zip(&mut before) {
            let now = drawn(guest, 2);
            leap = leap.max((now - *before).length());
            *before = now;
        }
    }
    assert!(leap < 0.5, "it leaps by {leap} m in a step");
    assert!((at(&table.server, 2) - from).length() > 2.0);
    for guest in &table.guests {
        assert_eq!(guest.world().carrier(2), None);
        same_world(&table.server, guest);
    }
}

#[test]
fn everybody_sees_it_get_into_the_hand() {
    let mut table = table("carry-reach");
    table.join(1);
    table.join(2);
    table.all_playing();
    table.wait(60);
    let me = table.guests[0].world().local_player().unwrap();
    let hero = own(&table.server, me).unwrap();
    let hand = Vec3::new(0.0, -0.4, 0.0);
    let far = |guest: &Game| (drawn(guest, 2) - at_arm(guest, hero, hand)).length();
    let whole = far(&table.guests[0]);
    assert!(whole > 1.0, "{whole}");
    table.server.send_event(Some(hero), event("reach"));
    // Nobody sees it jump there, and it does not stop on the way.
    let mut middle = [0; 2];
    for _ in 0..120 {
        table.frame();
        for (guest, middle) in table.guests.iter().zip(&mut middle) {
            let part = far(guest) / whole;
            *middle += usize::from((0.1..0.9).contains(&part));
        }
    }
    assert!(middle.iter().all(|n| (10..40).contains(n)), "{middle:?}");
    for guest in &table.guests {
        assert_eq!(guest.world().carrier(2), Some(hero));
        near(drawn(guest, 2), at_arm(guest, hero, hand), 2e-3);
    }
}

#[test]
fn it_falls_when_who_has_it_leaves() {
    let mut table = table("carry-leaves");
    table.join(1);
    table.join(2);
    table.all_playing();
    table.wait(30);
    let me = table.guests[0].world().local_player().unwrap();
    let hero = own(&table.server, me).unwrap();
    table.server.send_event(Some(hero), event("take"));
    table.wait(60);
    assert_eq!(table.guests[1].world().carrier(2), Some(hero));
    table.guests.remove(0).leave();
    table.until(900, "the hero is gone", |table| {
        table.server.world().transform(hero).is_none()
    });
    table.wait(120);
    assert!((at(&table.server, 2).y - 0.2).abs() < 0.02);
    assert_eq!(table.guests[0].world().carrier(2), None);
    same_world(&table.server, &table.guests[0]);
}
