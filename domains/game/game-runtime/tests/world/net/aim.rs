//! Who looks where and holds on to what, as the others see it.

use game_runtime::world::NetSettings;
use game_script::CarryHost as _;

use super::*;
use crate::aim::{AIMS, figure};
use crate::limp::tell;

const FRONT: Vec3 = Vec3::new(0.0, 0.0, -1.0);

/// A hero who stands still and looks to where the stick points, from a place that moves with it.
const LOOKS: &str = r#"
function control(dt)
    local side = vector.create(input.value("move_x") * 4, 1.6, -4)
    entity:aim({ "neck", "head" }, entity.position + side)
end
"#;

fn table(name: &str) -> Table {
    let body = format!(
        "prefab hero\n  node 1 \"Hero\"\n    model figure animation \"sway\"\n    \
         script hero\n    tags hero\n{FLOOR}entity 99 \"Rules\"\n  script rules\n\
         entity 1 \"Guy\"\n  position 4 0 -4\n  model figure animation \"sway\"\n  script aims\n\
         entity 2 \"Bird\"\n  position 7 2.5 -8\n\
         entity 3 \"Handle\"\n  position 3.7 1.3 -4.35\n"
    );
    Table::build(name, bad_line(), NetSettings::default(), None, |folder| {
        folder.write("figure.glb", &figure());
        let scripts = [("rules", RULES), ("hero", LOOKS), ("aims", AIMS)];
        let mut assets = write_scripts(folder, &scripts);
        assets.push(("figure".to_owned(), "figure.glb".to_owned()));
        folder.level("arena", &pairs(&assets), &body)
    })
}

fn joint(game: &Game, id: EntityId, joint: &str) -> (Vec3, Vec3) {
    let at = game.world().joint_place(id, joint).unwrap();
    (at.translation, at.rotation.rotate_vec(FRONT))
}

/// How far somebody looks past a place, in degrees.
fn off(game: &Game, id: EntityId, to: Vec3) -> f32 {
    let (head, front) = joint(game, id, "head");
    let way = (to - head).normalize();
    front.cross(way).length().atan2(front.dot(way)).to_degrees()
}

#[test]
fn everybody_sees_where_somebody_looks_and_what_they_hold() {
    let mut table = table("aims");
    table.join(1);
    table.all_playing();
    let bird = Vec3::new(7.0, 2.5, -8.0);
    let handle = Vec3::new(3.7, 1.3, -4.35);
    assert!(off(&table.guests[0], 1, bird) > 20.0);
    tell(&mut table.server, "Guy", "look");
    tell(&mut table.server, "Guy", "handle");
    table.wait(90);
    let seen = |guest: &Game| {
        let off = off(guest, 1, bird);
        assert!(off < 1.0, "{off}");
        let hand = joint(guest, 1, "hand.l").0;
        assert!((hand - handle).length() < 3e-3, "{hand:?}");
    };
    seen(&table.guests[0]);
    table.join(2);
    table.all_playing();
    table.wait(60);
    seen(&table.guests[1]);

    tell(&mut table.server, "Guy", "look away");
    tell(&mut table.server, "Guy", "let go");
    table.wait(90);
    for guest in &table.guests {
        assert!(off(guest, 1, bird) > 20.0);
        assert!((joint(guest, 1, "hand.l").0 - handle).length() > 0.2);
    }
}

#[test]
fn a_player_looks_at_once_and_the_others_see_it_soon() {
    let mut table = table("looks-around");
    table.join(1);
    table.join(2);
    table.all_playing();
    let me = table.guests[0].world().local_player().unwrap();
    let hero = own(&table.guests[0], me).unwrap();
    table.wait(60);
    let to = |game: &Game, x: f32| at(game, hero) + Vec3::new(x, 1.6, -4.0);
    let all = |table: &Table, x: f32| {
        let games = table.guests.iter().chain([&table.server]);
        games
            .map(|game| off(game, hero, to(game, x)))
            .fold(0.0, f32::max)
    };
    assert!(all(&table, 0.0) < 1.0, "{}", all(&table, 0.0));
    crate::support::stick(&mut table.guests[0], 1.0, 0.0);
    table.wait(25);
    // On their own computer nothing waits for the server.
    let own = off(&table.guests[0], hero, to(&table.guests[0], 4.0));
    assert!(own < 1.0, "{own}");
    table.wait(60);
    assert!(all(&table, 4.0) < 1.0, "{}", all(&table, 4.0));
    same_world(&table.server, &table.guests[1]);
}
