//! Hands on what somebody carries, as the others see it.

use game_script::CarryHost as _;

use super::*;
use crate::aim::figure;
use crate::grips::{RIFLE, TAKES, body, off};
use crate::limp::tell;

/// Takes the box in the function that their own computer runs ahead, too.
const HERO: &str = r#"
local has = false
function control(dt)
    if not has and net.is_server() then
        has = true
        world.find("Box"):attach_to(entity, { joint = "chest", position = vector.create(0, 0, -0.35) })
    end
end
"#;

#[test]
fn everybody_sees_hands_on_what_is_carried() {
    let far = "  position 5 1 0\n";
    let body = format!(
        "prefab hero\n  node 1 \"Hero\"\n    model figure animation \"sway\"\n    \
         script hero\n    tags hero\n{}entity 99 \"Rules\"\n  script rules\n",
        body(far)
    );
    let settings = NetSettings::default();
    let mut table = Table::build("grips", bad_line(), settings, None, |folder| {
        folder.write("figure.glb", &figure());
        folder.write("cube.glb", &crate::support::cube(6));
        let scripts = [("rules", RULES), ("hero", HERO), ("takes", TAKES)];
        let mut assets = write_scripts(folder, &scripts);
        for name in ["figure", "cube"] {
            assets.push((name.to_owned(), format!("{name}.glb")));
        }
        folder.level("arena", &pairs(&assets), &body)
    });
    table.join(1);
    table.all_playing();
    tell(&mut table.server, "Guy", "take rifle");
    table.wait(90);
    let holds = |game: &Game| off(game, "Rifle", RIFLE).iter().all(|off| *off < 4e-3);
    assert!(
        holds(&table.guests[0]),
        "{:?}",
        off(&table.guests[0], "Rifle", RIFLE)
    );
    // The own figure, too, although the server gave it the box.
    let me = table.guests[0].world().local_player().unwrap();
    for game in [&table.guests[0], &table.server] {
        let hero = own(game, me).unwrap();
        let thing = game.world().transform(4).unwrap();
        let grip = thing.translation + thing.rotation.rotate_vec(Vec3::new(0.2, -0.05, 0.05));
        let hand = game.world().joint_place(hero, "hand.r").unwrap();
        let off = (hand.translation - grip).length();
        assert!(off < 4e-3, "{off}");
    }
    table.join(2);
    table.all_playing();
    table.wait(60);
    assert!(holds(&table.guests[1]));
    tell(&mut table.server, "Guy", "let go");
    table.wait(90);
    for guest in &table.guests {
        assert!(!holds(guest));
    }
}
