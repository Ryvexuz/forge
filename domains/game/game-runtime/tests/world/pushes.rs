//! Things that scripts push and turn, and that fall in their own way, in whole games.

use foundation::vec::Vec3;
use game_runtime::world::Game;
use game_script::GameHost as _;

use crate::limp;
use crate::support::{Folder, position, start, wait};

const FLOOR: &str = "entity 100 \"Floor\"\n  position 0 -0.5 0\n  collider box 400 1 400 static\n";

fn near(value: f32, wanted: f32, off: f32) {
    assert!((value - wanted).abs() <= off, "{value} instead of {wanted}");
}

fn moving(game: &Game, name: &str) -> (Vec3, Vec3) {
    let world = game.world();
    let id = world.find_by_name(name).unwrap();
    (world.velocity(id).unwrap(), world.spin(id).unwrap())
}

fn said(game: &mut Game) -> Vec<String> {
    let log = game.world_mut().take_log().into_iter();
    log.map(|(_, line)| line).collect()
}

/// `y` of what falls for a time with air drag, as far as it fell.
fn fallen(seconds: f32, gravity: f32, drag: f32) -> f32 {
    // v' = g - d v
    let last = gravity / drag;
    last * seconds - last / drag * (1.0 - (-drag * seconds).exp())
}

#[test]
fn everything_falls_as_its_line_says() {
    let ball = |id: u32, name: &str, line: &str| {
        format!(
            "entity {id} \"{name}\"\n  position {} 50 0\n  collider sphere 0.5 dynamic 2\n{line}",
            id * 3
        )
    };
    let body = [
        FLOOR.to_owned(),
        ball(1, "Stone", ""),
        ball(2, "Leaf", "  falling drag 2\n"),
        ball(3, "Moon", "  falling gravity 0.166\n"),
        ball(4, "Balloon", "  falling drag 1 gravity -0.2\n"),
        ball(5, "Bead", "  falling hold y\n"),
    ];
    let folder = Folder::new("pushes-falling");
    let mut game = start(&folder.level("falling", &[], &body.concat()));
    wait(&mut game, 120);
    let down = |name| 50.0 - position(&game, name).y;
    near(down("Stone"), 0.5 * 9.81 * 4.0, 0.3);
    near(down("Leaf"), fallen(2.0, 9.81, 2.0), 0.15);
    near(down("Moon"), 0.166 * 0.5 * 9.81 * 4.0, 0.06);
    near(down("Balloon"), -fallen(2.0, 0.2 * 9.81, 1.0), 0.05);
    near(down("Bead"), 0.0, 1e-4);
}

#[test]
fn scripts_push_turn_and_hold_things() {
    // It has fallen for one step when its script starts.
    let hover = r#"
function start() entity.velocity = vector.zero end
function fixed_update()
    entity:force(vector.create(0, 9.81 * entity.mass, 0))
end
function on_event(name)
    if name == "push" then
        entity:push(vector.create(0, 0, -12))
    elseif name == "beside" then
        entity:push(vector.create(0, 0, -12), entity.position + vector.create(0.5, 0, 0))
    elseif name == "spin" then
        entity.velocity = vector.zero
        entity.spin = vector.create(0, 2, 0)
    end
end
"#;
    let wind = "function fixed_update() entity:torque(vector.create(0, 3, 0)) end";
    let wrong = "function start() print(pcall(entity.push, entity, vector.create(0, 1, 0))) end";
    let folder = Folder::new("pushes-scripts");
    for (name, text) in [("hover", hover), ("wind", wind), ("wrong", wrong)] {
        folder.write(&format!("{name}.luau"), text.as_bytes());
    }
    let body = format!(
        "{FLOOR}entity 1 \"Drone\"\n  position 0 5 0\n  collider box 1 1 1 dynamic 6\n  script hover\n\
         entity 2 \"Wheel\"\n  position 9 5 0\n  collider box 1 1 1 dynamic 6\n  \
         falling gravity 0\n  script wind\n\
         entity 3 \"Post\"\n  position -9 5 0\n  collider box 1 1 1 static\n  script wrong\n"
    );
    let assets = [
        ("hover", "hover.luau"),
        ("wind", "wind.luau"),
        ("wrong", "wrong.luau"),
    ];
    let level = folder.level("scripts", &assets, &body);
    let mut game = start(&level);
    wait(&mut game, 60);
    let said = said(&mut game);
    assert!(
        said.len() == 1 && said[0].contains("needs a dynamic collider"),
        "{said:?}"
    );
    // It hangs in the air by its own force, and the other one turns by the wind alone: a cube of six
    // kilograms has an inertia of one.
    near(position(&game, "Drone").y, 5.0, 0.01);
    near(moving(&game, "Wheel").1.y, 3.0, 0.1);
    let tell = |game: &mut Game, name: &str| {
        limp::tell(game, "Drone", name);
        wait(game, 1);
    };
    tell(&mut game, "push");
    let (velocity, spin) = moving(&game, "Drone");
    near(velocity.z, -2.0, 1e-3);
    near(spin.length(), 0.0, 1e-4);
    tell(&mut game, "beside");
    let (velocity, spin) = moving(&game, "Drone");
    near(velocity.z, -4.0, 1e-3);
    near(spin.y, 6.0, 1e-2);
    tell(&mut game, "spin");
    near(moving(&game, "Drone").1.y, 2.0, 1e-3);
    near(moving(&game, "Drone").0.length(), 0.0, 1e-3);
}
