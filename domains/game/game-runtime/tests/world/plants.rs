//! What grows on the ground and is in the way.

use foundation::vec::Vec3;
use game_runtime::world::Game;
use game_script::{GameHost as _, NavHost as _, Ray, ScriptValue, Walking};
use live_link::land::Land;

use crate::support::{Folder, cube, position, start, wait};

/// Metres along a side.
const SIDE: f32 = 256.0;

const SCRIPT: &str = r#"
local P = parameters({ goes = false, to = vector.zero })
function control(dt)
    local way = entity:get("way")
    if way then
        entity.velocity = way + vector.create(0, entity.velocity.y, 0)
    end
end
function start()
    if P.goes then entity:walk_to(P.to, { speed = 6 }) end
end
"#;

/// Flat ground with thick trunks close together, in the level itself or in a file.
fn wood(folder: &Folder, wide: bool, walker: &str) -> Game {
    folder.write("walker.luau", SCRIPT.as_bytes());
    folder.write("cube.glb", &cube(6));
    let mut assets = vec![("walker", "walker.luau"), ("cube", "cube.glb")];
    let mut ground = format!("terrain\n  size {SIDE}\n");
    if wide {
        let path = folder.0.join("wide.land");
        Land::build(&path, 2, 1, 2, |_, _, _| {}).unwrap();
        assets.push(("wide", "wide.land"));
        ground += "  file wide\n";
    }
    ground += "  layer Moss\n  plant Pine model cube on Moss every 5 size 1 1 solid 1 6\n";
    let body = format!(
        "world\n  size {SIDE} 100 {SIDE}\n  navigation radius 0.4 height 1.8 climb 0.35 slope 50\n\
         {ground}entity 1 \"Walker\"\n  position 0 0.1 0\n  \
         collider capsule 0.4 1.8 character 70 offset 0 0.9 0\n  script walker\n{walker}\
         entity 2 \"Eye\"\n  parent 1\n  position 0 2 0\n  camera fov 60 near 0.1 far 500 active\n"
    );
    start(&folder.level("wood", &assets, &body))
}

/// How far it is to the next trunk along x, from a place a metre above the ground.
fn next(game: &Game, x: f32, z: f32) -> Option<f32> {
    let ray = Ray {
        origin: Vec3::new(x, 1.0, z),
        direction: Vec3::new(1.0, 0.0, 0.0),
        max_distance: 30.0,
        ignore: None,
    };
    game.world().raycast(ray).map(|hit| hit.distance)
}

#[test]
fn trunks_stop_whoever_runs_into_them() {
    for wide in [false, true] {
        let folder = Folder::new(&format!("plants-stop-{wide}"));
        let mut game = wood(&folder, wide, "");
        wait(&mut game, 5);
        // Most lines through the wood meet one of them, and always the same one.
        let lines: Vec<_> = (0..40)
            .map(|n| next(&game, 20.0, n as f32 - 20.0))
            .collect();
        assert!(lines.iter().flatten().count() > 30, "{lines:?}");
        let id = game.world().find_by_name("Walker").unwrap();
        let way = Some(ScriptValue::Vec3([5.0, 0.0, 0.0]));
        // From the middle of the ground, until one is hit head on.
        let from = position(&game, "Walker");
        let free = next(&game, from.x + 0.5, from.z).unwrap() + 0.5;
        game.world_mut().set_property(id, "way", way).unwrap();
        wait(&mut game, (free / 5.0 * 60.0) as usize);
        let at = position(&game, "Walker");
        assert!(
            at.x - from.x < free && at.x - from.x > free - 1.0,
            "{at:?} is not {free} m on"
        );
        assert!(at.y.abs() < 0.2);
    }
}

#[test]
fn walkers_find_a_way_between_the_trunks() {
    for wide in [false, true] {
        let folder = Folder::new(&format!("plants-way-{wide}"));
        let to = "  walker speed 6\n  param goes bool true\n  param to vec3 60 0 45\n";
        let mut game = wood(&folder, wide, to);
        let id = game.world().find_by_name("Walker").unwrap();
        let mut steps = 0;
        while game.world().walking(id) != Walking::Arrived {
            wait(&mut game, 30);
            steps += 30;
            let at = position(&game, "Walker");
            assert!(steps < 60 * 25, "still at {at:?}, wide: {wide}");
        }
        let at = position(&game, "Walker");
        let far = (at - Vec3::new(60.0, at.y, 45.0)).length();
        // The goal itself may be in a trunk.
        assert!(far < 2.0, "{far} m away at {at:?}");
    }
}
