//! What the ground is like to touch: how things slide on it, and what scripts hear about it.

use foundation::vec::Vec3;
use game_runtime::world::Game;
use game_script::{EntityId, GameHost as _, JointHost as _, Pedals};
use live_link::land::Land;

use crate::joints::CAR;
use crate::paint::squares;
use crate::support::{Folder, cube, position, start, wait};

/// Grass on the left, ice on the right. The sounds are events, which nobody has to have recorded.
const LAYERS: &str = "  layer Grass step rustle hit thud\n  \
                      layer Ice friction 0.02 grip 0.1 step crunch\n";
const MIX: &str = "  heights 2 2\n  row 0 0 0\n  row 1 0 0\n  mix 4 2\n  \
                   mix-row 0 ff00ff0000ff00ff\n  mix-row 1 ff00ff0000ff00ff\n";
const SAYS: &str = r#"
local function told(ground)
    return ground and `{ground.name} {ground.step} {ground.hit} {ground.dust} {ground.grip}`
end
function start()
    local down = vector.create(0, -1, 0)
    for _, x in { -60, 60 } do
        local hit = world.raycast(vector.create(x, 5, 30), down, 10)
        print(hit and told(hit.material), told(world.ground_material(vector.create(x, 80, 30))))
    end
    local hit = world.raycast(vector.create(-60, 5, 0), down, 10)
    print(hit.entity.name, hit.material, world.ground_material(vector.create(900, 0, 0)))
end
"#;
const HITS: &str = r#"
function on_collision(other, hit)
    print(entity.name, other.name, hit.material and hit.material.name)
end
"#;
const TYRES: &str = r#"
function on_event()
    local names = {}
    for _, wheel in entity:wheels() do table.insert(names, wheel.material and wheel.material.name or "-") end
    print(table.concat(names, " "))
end
"#;

const BANK: &str = r#"{
  "format": "sound-bank", "version": 1,
  "events": { "rustle": { "sound": "tick.wav" }, "thud": { "sound": "tick.wav" }, "crunch": { "sound": "tick.wav" } }
}"#;

/// `ground` are the lines of the terrain.
fn level(folder: &Folder, ground: &str, file: Option<&str>, body: &str) -> Game {
    for (name, text) in [("says", SAYS), ("hits", HITS), ("driver", TYRES)] {
        folder.write(&format!("{name}.luau"), text.as_bytes());
    }
    folder.write("ground.bsbank", BANK.as_bytes());
    let silence = mediaio::wav::encode_pcm16_wav_bytes(48_000, &[0; 480]);
    folder.write("tick.wav", &silence);
    let mut files = vec![
        ("says", "says.luau"),
        ("hits", "hits.luau"),
        ("driver", "driver.luau"),
        ("ground", "ground.bsbank"),
        ("tick", "tick.wav"),
    ];
    files.extend(file.map(|file| ("wide", file)));
    let body = format!("terrain\n{ground}{body}");
    start(&folder.level("touch", &files, &body))
}

fn said(game: &mut Game) -> Vec<String> {
    let log = game.world_mut().take_log().into_iter();
    log.map(|(_, line)| {
        line.split_once(": ")
            .map_or(line.clone(), |(_, text)| text.to_owned())
    })
    .collect()
}

fn block(id: EntityId, x: f32, y: f32) -> String {
    format!(
        "entity {id} \"Block {id}\"\n  position {x} {y} 0\n  \
         collider box 0.6 0.4 0.6 dynamic 5 friction 0.5\n  script hits\n"
    )
}

/// How far a block slides from 5 m/s.
fn slide(game: &mut Game, id: EntityId) -> f32 {
    let from = position(game, &format!("Block {id}"));
    let push = Vec3::new(0.0, 0.0, 5.0);
    game.world_mut().set_velocity(id, push).unwrap();
    wait(game, 240);
    (position(game, &format!("Block {id}")) - from).z
}

/// By the friction of both, which is their mean.
fn wanted(friction: f32) -> f32 {
    25.0 / (2.0 * 9.81 * (friction + 0.5) * 0.5)
}

#[test]
fn things_slide_and_scripts_hear_by_the_layer_below() {
    let folder = Folder::new("touch-small");
    let (left, right) = (block(1, -80.0, 0.5), block(2, 80.0, 0.5));
    let rest = "entity 5 \"Slab\"\n  position -60 1 0\n  collider box 2 0.2 2 static\n\
                entity 6 \"Says\"\n  script says\n";
    let ground = format!("  size 240\n{LAYERS}{MIX}");
    let mut game = level(&folder, &ground, None, &format!("{left}{right}{rest}"));
    wait(&mut game, 30);
    let mut heard = said(&mut game);
    let hits = heard.split_off(3);
    assert_eq!(
        heard,
        [
            "Grass rustle thud nil 1 Grass rustle thud nil 1",
            "Ice crunch nil nil 0.10000000149011612 Ice crunch nil nil 0.10000000149011612",
            "Slab nil nil"
        ]
    );
    assert_eq!(hits, ["Block 1 Terrain Grass", "Block 2 Terrain Ice"]);
    for (id, friction) in [(1, 0.5), (2, 0.02)] {
        let (way, wanted) = (slide(&mut game, id), wanted(friction));
        assert!(
            (way - wanted).abs() < wanted * 0.06,
            "{way} m, not {wanted}"
        );
    }
}

#[test]
fn a_car_brakes_badly_on_ice() {
    let folder = Folder::new("touch-car");
    let ground = format!("  size 1200\n{LAYERS}{MIX}");
    let way = [-400, 400].map(|x| {
        let car = CAR.replacen("position 0 0.75 0", &format!("position {x} 0.75 0"), 1);
        let mut game = level(&folder, &ground, None, &car);
        wait(&mut game, 60);
        let ask = game_script::Event {
            name: "ask".to_owned(),
            data: None,
            sender: None,
            everywhere: false,
        };
        game.send_event(Some(1), ask);
        let ahead = Vec3::new(0.0, 0.0, -8.0);
        game.world_mut().set_velocity(1, ahead).unwrap();
        let stop = Pedals {
            brake: 1.0,
            ..Pedals::default()
        };
        game.world_mut().drive(1, stop).unwrap();
        let from = position(&game, "Car").z;
        wait(&mut game, 60 * 15);
        (said(&mut game), from - position(&game, "Car").z)
    });
    println!("{way:?}");
    assert_eq!(way[0].0, ["Grass Grass Grass Grass"]);
    assert_eq!(way[1].0, ["Ice Ice Ice Ice"]);
    // 8 m/s, on tyres that hold 1.2 g on the grass and a tenth of that on the ice.
    assert!((2.5..4.5).contains(&way[0].1), "{way:?}");
    assert!((22.0..40.0).contains(&way[1].1), "{way:?}");
}

#[test]
fn large_ground_is_like_its_layers_too() {
    let folder = Folder::new("touch-wide");
    let path = folder.0.join("wide.land");
    let made = Land::build(&path, 4, 2, |column, _, to| {
        if column > 256 {
            to.shares.copy_from_slice(&[0, 255]);
        }
    });
    made.unwrap();
    let eye = "entity 9 \"Eye\"\n  position 0 5 0\n  camera fov 60 near 0.1 far 500 active\n";
    let blocks = format!("{}{}{eye}", block(1, -20.0, 0.5), block(2, 20.0, 0.5));
    let ground = format!("  size 512\n  file wide\n{LAYERS}");
    let mut game = level(&folder, &ground, Some("wide.land"), &blocks);
    wait(&mut game, 30);
    let mut heard = said(&mut game);
    heard.sort();
    assert_eq!(heard, ["Block 1 Terrain Grass", "Block 2 Terrain Ice"]);
    for (id, friction) in [(1, 0.5), (2, 0.02)] {
        let (way, wanted) = (slide(&mut game, id), wanted(friction));
        assert!(
            (way - wanted).abs() < wanted * 0.06,
            "{way} m, not {wanted}"
        );
    }
}

/// A slippery surface that a wall, a road or a layer of the ground can wear.
const SLICK: &str = r#"{ "format": "material", "version": 1,
    "touch": { "grip": 0.1, "step": "../tick.wav", "hit": "../tick.wav" },
    "parameters": [{ "name": "along", "type": "number", "value": 0 }],
    "output": { "set": { "color": [0.1, 0.1, 0.1] } } }"#;

/// Asks about a wall, before and after a script has changed what it wears, and about the ground.
const FEELS: &str = r#"
local function told(ground)
    if not ground then return nil end
    local numbers = string.format("%.1f %.1f", ground.friction, ground.grip)
    return `{ground.name} {ground.step} {ground.hit} {ground.dust} {numbers}`
end
function start()
    local wall = world.find("Wall")
    local way = vector.create(0, 0, -1)
    local function look() print(told(world.raycast(vector.create(0, 1, 5), way, 10).material)) end
    look()
    wall:set_material("")
    look()
    wall:set_material("slick")
    look()
    print(told(world.ground_material(vector.create(30, 0, 30))))
end
"#;

#[test]
fn walls_and_roads_are_like_their_material() {
    let folder = Folder::new("touch-worn");
    folder.write("squares.glb", &squares());
    folder.write("looks/slick.bsmat", SLICK.as_bytes());
    folder.write("feels.luau", FEELS.as_bytes());
    folder.write("driver.luau", TYRES.as_bytes());
    folder.write(
        "tick.wav",
        &mediaio::wav::encode_pcm16_wav_bytes(48_000, &[0; 480]),
    );
    let files = [
        ("squares", "squares.glb"),
        ("slick", "looks/slick.bsmat"),
        ("feels", "feels.luau"),
        ("driver", "driver.luau"),
        ("tick", "tick.wav"),
    ];
    let wall = "terrain\n  size 240\n  layer Lake material slick grip 0.2\n\
                entity 5 \"Wall\"\n  position 0 1 0\n  model squares material slick\n  \
                collider box 4 2 0.5 static friction 0.7\nentity 6 \"Says\"\n  script feels\n";
    let mut game = start(&folder.level("worn", &files, wall));
    wait(&mut game, 2);
    assert_eq!(
        said(&mut game),
        [
            "slick tick tick nil 0.7 0.1",
            "nil",
            "slick tick tick nil 0.7 0.1",
            // What a layer says itself counts more.
            "Lake tick tick nil 0.5 0.2",
        ]
    );
    let ways = ["", " material slick"].map(|worn| {
        let road = format!(
            "entity 9 \"Road\"\n  position 0 -0.5 0\n  model squares{worn}\n  \
             collider box 40 1 400 static\n{CAR}"
        );
        let mut game = start(&folder.level("road", &files, &road));
        wait(&mut game, 60);
        let ahead = Vec3::new(0.0, 0.0, -8.0);
        game.world_mut().set_velocity(1, ahead).unwrap();
        let stop = Pedals {
            brake: 1.0,
            ..Pedals::default()
        };
        game.world_mut().drive(1, stop).unwrap();
        let from = position(&game, "Car").z;
        wait(&mut game, 60 * 15);
        from - position(&game, "Car").z
    });
    println!("{ways:?}");
    assert!((2.5..4.5).contains(&ways[0]), "{ways:?}");
    assert!((22.0..40.0).contains(&ways[1]), "{ways:?}");
}

/// Asks about a laid road, and about a model that stands along another path.
const UNDER: &str = r#"
function start()
    -- Down to the road, and along the fence.
    local down, along = vector.create(0, -1, 0), vector.create(0, 0, -1)
    for _, ray in { { vector.create(0, 9, -10), down }, { vector.create(30, 1, 0), along } } do
        local found = world.raycast(ray[1], ray[2], 20)
        local ground = found.material
        print(if ground then `{ground.name} {ground.step} {ground.grip < 0.2}` else "nothing")
    end
end
"#;

#[test]
fn laid_roads_and_fences_wear_materials() {
    let folder = Folder::new("touch-laid");
    folder.write("cube.glb", &cube(6));
    folder.write("looks/slick.bsmat", SLICK.as_bytes());
    folder.write("under.luau", UNDER.as_bytes());
    let tick = mediaio::wav::encode_pcm16_wav_bytes(48_000, &[0; 480]);
    folder.write("tick.wav", &tick);
    let files = [
        ("cube", "cube.glb"),
        ("slick", "looks/slick.bsmat"),
        ("under", "under.luau"),
        ("tick", "tick.wav"),
    ];
    for (bend, worn) in [
        ("", " material slick"),
        (" bend", " material slick"),
        ("", ""),
    ] {
        let body = format!(
            "entity 1 \"Road\"\n  path width 6\n  point 0 0 0\n  point 0 0 -40\n  road free{worn}\n\
             entity 2 \"Fence\"\n  path\n  point 30 0 0\n  point 30 0 -40\n  \
             along model cube{worn} every 10 gaps 5 0 size 4{bend}\n\
             entity 3 \"Says\"\n  script under\n"
        );
        let mut game = start(&folder.level("laid", &files, &body));
        wait(&mut game, 2);
        let wanted = match worn {
            "" => "nothing",
            _ => "slick tick true",
        };
        assert_eq!(said(&mut game), [wanted, wanted], "{body}");
        let picture = game.picture();
        let dressed = picture.models.iter().filter(|m| !m.dresses.is_empty());
        // Stones turn with a road, and not with a fence.
        let along = |m: &&game_runtime::world::ShownModel| {
            let mut values = m.dresses.iter().flat_map(|dress| &dress.values);
            values.any(|value| &*value.name == "along" && value.numbers[0] == 1.0)
        };
        let turning = picture.models.iter().filter(along).count();
        assert_eq!(turning, if worn.is_empty() { 0 } else { 2 });
        let all = if worn.is_empty() {
            0
        } else {
            picture.models.len()
        };
        // Two pieces of road, and four cubes or one piece in which three are bent.
        let fence = if bend.is_empty() { 4 } else { 1 };
        assert_eq!(picture.models.len(), 2 + fence);
        assert_eq!(dressed.count(), all);
    }
}
