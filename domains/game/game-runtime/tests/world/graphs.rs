//! Animation graphs that belong to entities of a level.

use std::fs;

use foundation::json::{JsonValue, parse_json};
use game_runtime::world::{
    Conditions, Game, GameOptions, Model, NetSettings, Project, SoundCommand,
};
use game_script::{EntityId, GameHost as _, GraphValue, ScriptValue};
use window_input::events::GamepadButton;

use crate::net::{FLOOR, RULES, Table, own};
use crate::support::{Folder, key_and_door, position, start, step, stick, tap, wait};

/// Stands or walks by `speed`, and can wave with a trigger. Each half of a walk is a step.
pub const GRAPH: &str = r#"{
  "format": "animation-graph", "version": 1,
  "parameters": [
    { "name": "speed", "type": "float" },
    { "name": "tired", "type": "bool" },
    { "name": "wave", "type": "trigger" }
  ],
  "clips": [
    { "name": "idle" },
    { "name": "walk", "events": [{ "name": "step", "time": 0.1 }, { "name": "step", "time": 0.46 }] }
  ],
  "machines": [{
    "name": "body", "entry": "stand",
    "states": [
      { "name": "stand", "clip": "idle" },
      { "name": "go", "clip": "walk" },
      { "name": "sleep", "clip": "idle", "speed": 0.1 },
      { "name": "wave", "clip": "walk", "speed": 2 }
    ],
    "transitions": [
      { "from": "stand", "to": "go", "duration": 0.2, "when": [{ "param": "speed", "op": ">", "value": 0.5 }] },
      { "from": "go", "to": "stand", "duration": 0.2, "when": [{ "param": "speed", "op": "<", "value": 0.5 }] },
      { "from": "stand", "to": "sleep", "when": [{ "param": "tired", "op": "is_true" }] },
      { "from": "stand", "to": "wave", "when": [{ "param": "wave", "op": "triggered" }] },
      { "from": "wave", "to": "stand", "exit_time": 1 }
    ]
  }],
  "layers": [{ "name": "base", "machine": "body" }]
}"#;

pub const MODEL: (&str, &str) = ("figure", "player.glb");
pub const MOVES: (&str, &str) = ("moves", "moves.bsanim");
const SOUND: (&str, &str) = ("tap", "tap.wav");

/// Writes the model, a graph and scripts.
pub fn files(folder: &Folder, graph: &str, model: &[u8], scripts: &[(&str, &str)]) {
    folder.write(MODEL.1, model);
    folder.write(MOVES.1, graph.as_bytes());
    let sound = fs::read(key_and_door().join("sounds/pickup.wav")).unwrap();
    folder.write(SOUND.1, &sound);
    for (name, text) in scripts {
        folder.write(&format!("{name}.luau"), text.as_bytes());
    }
}

pub fn player() -> Vec<u8> {
    fs::read(key_and_door().join("models/player.glb")).unwrap()
}

pub fn state(game: &Game, id: EntityId) -> Option<String> {
    game.world().graph_state(id, "body").unwrap()
}

fn taps(game: &mut Game) -> usize {
    let sounds = game.take_sounds().into_iter();
    let tap = |command: &SoundCommand| matches!(command, SoundCommand::Start(_, voice) if voice.sound == "tap");
    sounds.filter(tap).count()
}

const WALKER: &str = r#"
function fixed_update()
    entity:animate("speed", math.abs(input.value("move_x")) * 2)
    if input.pressed("jump") then entity:animate("wave") end
end
function on_event(name, data)
    if name == "animation" and data.name == "step" and data.weight > 0.5 then
        entity:set("steps", (entity:get("steps") or 0) + 1)
        audio.play("tap")
    end
end
"#;

fn walker(name: &str) -> (Folder, Game, EntityId) {
    let folder = Folder::new(name);
    files(&folder, GRAPH, &player(), &[("walker", WALKER)]);
    let level = folder.level(
        "walk",
        &[MODEL, MOVES, SOUND, ("walker", "walker.luau")],
        "entity 1 \"Hero\"\n  model figure graph moves\n  script walker\n",
    );
    let game = start(&level);
    (folder, game, 1)
}

#[test]
fn a_script_gives_values_and_the_graph_moves_the_figure() {
    let (_folder, mut game, id) = walker("graph-values");
    wait(&mut game, 5);
    assert_eq!(state(&game, id).as_deref(), Some("stand"));
    assert_eq!(game.world().animation(id).unwrap().clip(), None);
    let leg = |game: &Game| game.picture().models[0].joints.as_ref().unwrap()[5];
    let still = leg(&game);

    stick(&mut game, 1.0, 0.0);
    wait(&mut game, 2);
    assert_eq!(state(&game, id).as_deref(), Some("go"));
    let mut most = 0.0_f32;
    for _ in 0..216 {
        step(&mut game);
        most = most.max((leg(&game)[1][1] - still[1][1]).abs());
    }
    assert!(most > 0.02, "{most}");
    // Five rounds of 0.72 seconds with two steps each, but for the first while it blends in.
    let steps = game.world().property(id, "steps");
    let Some(ScriptValue::Number(steps)) = steps else {
        panic!("{steps:?}");
    };
    assert!((9.0..=10.0).contains(&steps), "{steps}");
    assert_eq!(taps(&mut game), steps as usize);

    stick(&mut game, 0.0, 0.0);
    wait(&mut game, 30);
    assert_eq!(state(&game, id).as_deref(), Some("stand"));
    tap(&mut game, GamepadButton::South);
    wait(&mut game, 3);
    assert_eq!(state(&game, id).as_deref(), Some("wave"));
    wait(&mut game, 60);
    assert_eq!(state(&game, id).as_deref(), Some("stand"));
}

#[test]
fn clips_play_over_a_graph_and_give_way_to_it() {
    let once = r#"
function on_event(name)
    if name == "hit" then entity:play_animation("walk", { blend = 0.1 }) end
    if name == "dance" then entity:play_animation("walk", { loop = true }) end
    if name == "stop" then entity:stop_animation() end
end
"#;
    let folder = Folder::new("graph-clips");
    files(&folder, GRAPH, &player(), &[("once", once)]);
    let level = folder.level(
        "clips",
        &[MODEL, MOVES, ("once", "once.luau")],
        "entity 1 \"Hero\"\n  model figure graph moves\n  script once\n",
    );
    let mut game = start(&level);
    wait(&mut game, 5);
    let send = |game: &mut Game, name: &str| {
        let event = game_script::Event {
            name: name.into(),
            data: None,
            sender: None,
            everywhere: false,
        };
        game.send_event(Some(1), event);
    };
    let clip = |game: &Game| (game.world().animation(1).unwrap().clip()).map(str::to_owned);
    send(&mut game, "hit");
    wait(&mut game, 3);
    assert_eq!(clip(&game).as_deref(), Some("walk"));
    // The clip has 0.72 seconds.
    wait(&mut game, 45);
    assert_eq!(clip(&game), None);
    send(&mut game, "dance");
    wait(&mut game, 200);
    assert_eq!(clip(&game).as_deref(), Some("walk"));
    send(&mut game, "stop");
    wait(&mut game, 2);
    assert_eq!(clip(&game), None);
}

/// The model of the player with a walk that goes 1.08 metres ahead in its 0.72 seconds.
fn walking_ahead() -> Vec<u8> {
    let mut glb = player();
    let length = u32::from_le_bytes(glb[12..16].try_into().unwrap()) as usize;
    let json = parse_json(std::str::from_utf8(&glb[20..20 + length]).unwrap()).unwrap();
    let field = |value: &JsonValue, key: &str| value.as_object().unwrap()[key].clone();
    let number = |value: &JsonValue, key: &str| match field(value, key) {
        JsonValue::Int(number) => number as usize,
        other => panic!("{key}: {other:?}"),
    };
    let item = |value: &JsonValue, key: &str, index: usize| match field(value, key) {
        JsonValue::Array(items) => items[index].clone(),
        other => panic!("{key}: {other:?}"),
    };
    let walk = item(&json, "animations", 1);
    assert_eq!(field(&walk, "name").as_str(), Some("walk"));
    let hips = item(&walk, "channels", 0);
    assert_eq!(
        field(&field(&hips, "target"), "path").as_str(),
        Some("translation")
    );
    let sampler = item(&walk, "samplers", number(&hips, "sampler"));
    let accessor = item(&json, "accessors", number(&sampler, "output"));
    let view = item(&json, "bufferViews", number(&accessor, "bufferView"));
    let first = 28 + length + number(&view, "byteOffset");
    let keys = number(&accessor, "count");
    for key in 0..keys {
        let ahead = -1.08 * key as f32 / (keys - 1) as f32;
        let z = first + 12 * key + 8;
        glb[z..z + 4].copy_from_slice(&ahead.to_le_bytes());
    }
    glb
}

#[test]
fn a_clip_can_carry_a_character_ahead() {
    let carried = r#"
function start() entity:animate("speed", 1) end
function control()
    local way, turn = entity:animation_motion()
    entity.velocity = vector.create(way.x, entity.velocity.y, way.z)
    if turn ~= 0 then error("it does not turn") end
end
"#;
    let graph = GRAPH.replace(
        "\"layers\"",
        "\"root_motion\": { \"joint\": \"hips\", \"rotation\": false }, \"layers\"",
    );
    let folder = Folder::new("graph-carried");
    files(&folder, &graph, &walking_ahead(), &[("carried", carried)]);
    let body = format!(
        "{FLOOR}entity 1 \"Hero\"\n  position 0 0.92 0\n  rotation 0 0.70710677 0 0.70710677\n  model figure graph moves\n  collider capsule 0.4 1.8 character 70\n  script carried\n"
    );
    let level = folder.level(
        "carried",
        &[MODEL, MOVES, ("carried", "carried.luau")],
        &body,
    );
    let mut game = start(&level);
    wait(&mut game, 60);
    let from = position(&game, "Hero");
    wait(&mut game, 120);
    let way = position(&game, "Hero") - from;
    // Ahead is -z, and a quarter turn to the left makes that -x.
    assert!((way.x + 3.0).abs() < 0.03 && way.z.abs() < 0.01, "{way:?}");
    // The figure itself stays where the entity is.
    let hips = game.picture().models[0].joints.as_ref().unwrap()[0];
    assert!(hips[2][3].abs() < 0.01, "{hips:?}");
}

#[test]
fn a_graph_takes_clips_from_other_files() {
    let graph = GRAPH
        .replace(
            "\"walk\", \"events\"",
            "\"walk\", \"file\": \"others/guard.glb\", \"events\"",
        )
        .replace(
            "{ \"name\": \"idle\" }",
            "{ \"name\": \"idle\", \"clip\": \"walk\" }",
        );
    let folder = Folder::new("graph-files");
    files(&folder, &graph, &player(), &[]);
    let guard = fs::read(key_and_door().join("models/guard.glb")).unwrap();
    folder.write("others/guard.glb", &guard);
    let hero = "entity 1 \"Hero\"\n  model figure graph moves\n";
    let level = folder.level("walk", &[MODEL, MOVES, ("guard", "others/guard.glb")], hero);
    let mut game = start(&level);
    let speed = GraphValue::Number(2.0);
    let world = game.world_mut();
    world.set_graph_value(1, "speed", speed, true).unwrap();
    wait(&mut game, 30);
    assert_eq!(state(&game, 1).as_deref(), Some("go"));

    let level = folder.level("lost", &[MODEL, MOVES], hero);
    let project = Project::open(&level).unwrap();
    let error = Game::new(project, GameOptions::default()).unwrap_err();
    assert!(
        error.contains("clip `walk`: it needs `others/guard.glb`, which is no asset of the level"),
        "{error}"
    );
}

/// A door on a hinge that opens by a quarter turn within a second. It has no skin.
fn hinged_door() -> Vec<u8> {
    let half = std::f32::consts::FRAC_1_SQRT_2;
    let numbers: [&[f32]; 3] = [
        &[0.0, 1.0],
        &[0.0, 0.0, 0.0, 1.0, 0.0, half, 0.0, half],
        &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 2.0, 0.0],
    ];
    let data: Vec<u8> = numbers
        .concat()
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    let mut json = r#"{"asset":{"version":"2.0"},"scene":0,"scenes":[{"nodes":[0]}],
        "buffers":[{"byteLength":76}],
        "bufferViews":[{"buffer":0,"byteLength":8},{"buffer":0,"byteOffset":8,"byteLength":32},
                       {"buffer":0,"byteOffset":40,"byteLength":36}],
        "accessors":[{"bufferView":0,"componentType":5126,"count":2,"type":"SCALAR"},
                     {"bufferView":1,"componentType":5126,"count":2,"type":"VEC4"},
                     {"bufferView":2,"componentType":5126,"count":3,"type":"VEC3"}],
        "meshes":[{"primitives":[{"attributes":{"POSITION":2}}]}],
        "nodes":[{"name":"frame","translation":[0,0,3],"children":[1]},{"name":"wing","mesh":0}],
        "animations":[{"name":"open","samplers":[{"input":0,"output":1}],
                       "channels":[{"sampler":0,"target":{"node":1,"path":"rotation"}}]}]}"#
        .to_owned();
    while !json.len().is_multiple_of(4) {
        json.push(' ');
    }
    let word = |value: usize| (value as u32).to_le_bytes();
    let mut out = b"glTF".to_vec();
    out.extend(
        [
            word(2),
            word(28 + json.len() + data.len()),
            word(json.len()),
        ]
        .concat(),
    );
    out.extend(b"JSON");
    out.extend(json.as_bytes());
    out.extend(word(data.len()));
    out.extend(b"BIN\0");
    out.extend(data);
    out
}

#[test]
fn a_door_without_a_skeleton_opens_too() {
    let opens = "function start() entity:play_animation(\"open\", { blend = 0 }) end";
    let folder = Folder::new("graph-hinge");
    folder.write("door.glb", &hinged_door());
    folder.write("opens.luau", opens.as_bytes());
    let level = folder.level(
        "hinge",
        &[("door", "door.glb"), ("opens", "opens.luau")],
        "entity 1 \"Door\"\n  model door\n  script opens\n",
    );
    let mut game = start(&level);
    wait(&mut game, 90);
    let picture = game.picture();
    let joints = picture.models[0].joints.as_ref().unwrap();
    assert_eq!(joints.len(), 1);
    // The far edge at x = 1 now points away along -z, from the frame at z = 3.
    let [x, y, z] = joints[0].map(|row| row[0] + row[3]);
    assert!(
        x.abs() < 1e-5 && y.abs() < 1e-5 && (z - 2.0).abs() < 1e-5,
        "{x} {y} {z}"
    );
    // What it collides with stays where the file has it.
    let model = Model::new(hinged_door(), |_| unreachable!()).unwrap();
    assert_eq!(model.solid.vertices()[1].to_array(), [1.0, 0.0, 3.0]);
}

#[test]
fn mistakes_in_a_graph_are_told_before_the_game_starts() {
    let load = |name: &str, graph: &str, model: &[u8], body: &str| {
        let folder = Folder::new(name);
        files(&folder, graph, model, &[]);
        let level = folder.level("wrong", &[MODEL, MOVES], body);
        let project = Project::open(&level).unwrap();
        Game::new(project, GameOptions::default()).unwrap_err()
    };
    let hero = "entity 1 \"Hero\"\n  model figure graph moves\n";
    let error = load(
        "graph-clip",
        &GRAPH.replace("\"walk\"", "\"run\""),
        &player(),
        hero,
    );
    assert!(
        error.contains("animation graph `moves` on model `figure`") && error.contains("run"),
        "{error}"
    );
    let door = fs::read(key_and_door().join("models/door.glb")).unwrap();
    let error = load("graph-door", GRAPH, &door, hero);
    assert!(error.contains("nothing in the model can move"), "{error}");
    // In a prefab that nobody has used yet.
    let prefab = "prefab hero\n  node 1 \"Hero\"\n    model figure graph moves\n";
    let error = load("graph-prefab", GRAPH, &door, prefab);
    assert!(error.contains("nothing in the model can move"), "{error}");
    let error = load("graph-json", "{", &player(), hero);
    assert!(error.contains("asset `moves` (moves.bsanim)"), "{error}");
}

#[test]
fn scripts_are_told_what_is_wrong() {
    let (_folder, mut game, id) = walker("graph-wrong");
    let world = game.world_mut();
    let error = world.set_graph_value(id, "sped", GraphValue::Number(1.0), true);
    assert!(error.unwrap_err().contains("no value `sped`"));
    let error = world.set_graph_value(id, "speed", GraphValue::Switch(true), true);
    assert!(error.unwrap_err().contains("speed"));
}

const HERO: &str = r#"
function control()
    entity:animate("speed", math.abs(input.value("move_x")) * 2)
    if input.pressed("jump") then entity:animate("wave") end
end
function fixed_update()
    entity:animate("tired", entity:get("tired") == true)
end
function on_event(name, data)
    if name == "animation" and data.name == "step" then audio.play("tap") end
end
"#;

fn heroes(name: &str, conditions: Conditions) -> Table {
    let mut table = Table::build(name, conditions, NetSettings::default(), None, |folder| {
        files(
            folder,
            GRAPH,
            &player(),
            &[("rules", RULES), ("hero", HERO)],
        );
        let body = format!(
            "prefab hero\n  node 1 \"Hero\"\n    model figure graph moves\n    collider capsule 0.4 1.8 character 70\n    script hero\n    tags hero\n{FLOOR}entity 99 \"Rules\"\n  script rules\n"
        );
        let assets = [
            MODEL,
            MOVES,
            SOUND,
            ("rules", "rules.luau"),
            ("hero", "hero.luau"),
        ];
        folder.level("arena", &assets, &body)
    });
    table.join(1);
    table.join(2);
    table.all_playing();
    table.wait(60);
    table
}

#[test]
fn players_see_the_graphs_of_others_and_hear_each_step_once() {
    let mut table = heroes("graphs", crate::net::bad_line());
    let me = table.guests[0].world().local_player().unwrap();
    let hero = own(&table.guests[0], me).unwrap();
    stick(&mut table.guests[0], 1.0, 0.0);
    table.wait(4);
    // Whoever steers does not wait for the server.
    assert_eq!(state(&table.guests[0], hero).as_deref(), Some("go"));
    assert_eq!(state(&table.guests[1], hero).as_deref(), Some("stand"));
    table.wait(60);
    assert_eq!(state(&table.server, hero).as_deref(), Some("go"));
    assert_eq!(state(&table.guests[1], hero).as_deref(), Some("go"));
    for guest in &mut table.guests {
        guest.take_sounds();
    }
    table.wait(432);
    for guest in &mut table.guests {
        // Ten rounds with two steps each.
        let heard = taps(guest);
        assert!((19..=21).contains(&heard), "{heard}");
    }
    stick(&mut table.guests[0], 0.0, 0.0);
    table.wait(90);

    tap(&mut table.guests[0], GamepadButton::South);
    let mut seen = [false; 2];
    for _ in 0..90 {
        table.frame();
        for (seen, guest) in seen.iter_mut().zip(&table.guests) {
            *seen |= state(guest, hero).as_deref() == Some("wave");
        }
    }
    assert_eq!(seen, [true; 2]);
    for guest in &table.guests {
        assert_eq!(state(guest, hero).as_deref(), Some("stand"));
    }

    // What only the server decides, for somebody who comes later too, who does not see the old
    // wave again.
    let tired = Some(ScriptValue::Bool(true));
    let world = table.server.world_mut();
    world.set_property(hero, "tired", tired).unwrap();
    table.wait(60);
    let late = table.join(3);
    table.all_playing();
    for _ in 0..60 {
        table.frame();
        assert_ne!(state(&table.guests[late], hero).as_deref(), Some("wave"));
    }
    for guest in &table.guests {
        assert_eq!(state(guest, hero).as_deref(), Some("sleep"));
    }
}
