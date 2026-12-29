//! Time per frame for many scripted entities:
//! `cargo run --release -p game-script --example script_bench -- [--entities 1000] [CASE…]`

use std::collections::BTreeMap;
use std::time::Instant;

use foundation::vec::Vec3;
use game_script::headless::HeadlessGame;
use game_script::{GameHost, ScriptLimits, ScriptValue};
use live_link::level_document::{
    Asset, AssetKind, Components, Entity, LevelDocument, Script, Value,
};

const STEPS: usize = 600;

/// Walks a circle around its post, counts, and now and then sends itself an event.
const WANDER: &str = r#"
local settings = parameters({ radius = 3, speed = 1 })
local state = persist({ angle = 0, heard = 0 })
local post = vector.zero

function start()
    post = entity.position
    state.angle = math.random() * 6.28
end

function fixed_update(dt)
    state.angle += settings.speed * dt
    local way = vector.create(math.cos(state.angle), 0, math.sin(state.angle))
    entity.position = post + way * settings.radius
    if math.random(120) == 1 then
        entity:send("tick", { angle = state.angle })
    end
end

function on_event(name)
    state.heard += 1
end
"#;

/// The least a script can do, which shows the price of a call.
const IDLE: &str = "function fixed_update(dt) end";

/// Pure computation.
const COMPUTE: &str = r#"
function fixed_update(dt)
    local sum = 0
    for i = 1, 100 do
        sum += math.sqrt(i) * dt
    end
end
"#;

/// Only waits for something to happen, as most things of a game do.
const WAITS: &str = "function on_event(name) end";

/// Reads fields of itself, twenty times.
const READS: &str = r#"
function fixed_update(dt)
    local sum = vector.zero
    for i = 1, 5 do
        sum += entity.position + entity.rotation + entity.velocity + entity.forward
    end
end
"#;

/// Sets fields of itself, ten times.
const WRITES: &str = r#"
function fixed_update(dt)
    local at = entity.position
    for i = 1, 5 do
        entity.position = at
        entity.rotation = vector.zero
    end
end
"#;

/// Properties and tags, twenty times.
const PROPERTIES: &str = r#"
function fixed_update(dt)
    for i = 1, 5 do
        local health = entity:get("health") or 100
        entity:set("health", health - 1)
        entity:set("state", "looks around")
        entity:has_tag("enemy")
    end
end
"#;

/// Library functions that ask the engine, and vectors, ten times.
const ASKS: &str = r#"
function fixed_update(dt)
    for i = 1, 5 do
        local other = world.find("Entity 7")
        local far = vector.magnitude(other.position - entity.position)
        if world.time() < 0 or far < 0 then error("never") end
    end
end
"#;

/// Makes tables and texts, which the collector has to take away again.
const LITTER: &str = r#"
function fixed_update(dt)
    local list = {}
    for i = 1, 10 do
        list[i] = { at = i, name = `thing {i}` }
    end
end
"#;

/// A task that waits for the next step, again and again.
const TASKS: &str = r#"
function start()
    task.spawn(function()
        while true do task.wait() end
    end)
end
"#;

const CASES: [(&str, &str); 10] = [
    ("idle", IDLE),
    ("compute 100", COMPUTE),
    ("wander", WANDER),
    ("waits", WAITS),
    ("reads", READS),
    ("writes", WRITES),
    ("properties", PROPERTIES),
    ("asks", ASKS),
    ("litter", LITTER),
    ("tasks", TASKS),
];

fn main() -> Result<(), String> {
    let mut entities = 1_000;
    let mut only = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--entities" {
            let count = args.next().and_then(|count| count.parse().ok());
            entities = count.ok_or("--entities needs a number")?;
        } else {
            only.push(arg);
        }
    }
    println!("{entities} entities, {STEPS} steps each");
    for (name, source) in CASES {
        if only.is_empty() || only.iter().any(|only| only == name) {
            run(name, source, entities)?;
        }
    }
    Ok(())
}

fn run(name: &str, source: &str, entities: u64) -> Result<(), String> {
    let mut level = LevelDocument::new("bench");
    let asset = Asset {
        kind: AssetKind::Script,
        path: "bench.luau".to_owned(),
        sha256: "0".repeat(64),
        bytes: source.len() as u64,
    };
    level.assets.insert("bench".to_owned(), asset);
    for id in 1..=entities {
        let mut params = BTreeMap::new();
        if name == "wander" {
            params.insert("speed".to_owned(), Value::Number(1.0 + id as f64 / 1000.0));
        }
        let script = Script {
            asset: "bench".to_owned(),
            params,
        };
        let components = Components {
            script: Some(script),
            ..Components::default()
        };
        let entity = Entity::new(format!("Entity {id}"), components);
        level.entities.insert(id, entity.at([id as f32, 0.0, 0.0]));
    }
    let levels = BTreeMap::from([("bench".to_owned(), level)]);
    let scripts = BTreeMap::from([("bench.luau".to_owned(), source.to_owned())]);
    let mut game = HeadlessGame::new(levels, &scripts, "bench", &[], ScriptLimits::default(), 1)?;

    let begin = Instant::now();
    game.step()?;
    let first = begin.elapsed();
    let mut times = Vec::with_capacity(STEPS);
    for _ in 0..STEPS {
        // Only the scripts, not the small physics of the headless game.
        let (scripts, world) = game.parts();
        let begin = Instant::now();
        scripts.fixed_update(world, 1.0 / 60.0, &[]);
        scripts.frame_update(world, 1.0 / 60.0, 1.0 / 60.0);
        times.push(begin.elapsed());
    }
    let faults = game.scripts_mut().take_faults();
    if let Some(fault) = faults.first() {
        return Err(fault.to_string());
    }
    if name == "wander" {
        let moved = game.world().transform(1).map(|t| t.translation);
        if moved.is_none_or(|p| p.distance(Vec3::X) < 2.0) {
            return Err("the entities did not move".to_owned());
        }
        if !matches!(game.scripts().state(1), Some(ScriptValue::Map(state)) if state.len() == 2) {
            return Err("the script lost its state".to_owned());
        }
    }
    times.sort();
    let ms = |index: usize| times[index].as_secs_f64() * 1000.0;
    println!(
        "{name:>12}: median {:.3} ms, 99% {:.3} ms, worst {:.3} ms, first step {:.1} ms, {} KiB, \
         checksum {:016x}",
        ms(STEPS / 2),
        ms(STEPS * 99 / 100),
        ms(STEPS - 1),
        first.as_secs_f64() * 1000.0,
        game.scripts().used_memory("bench.luau").unwrap_or(0) / 1024,
        game.scripts().checksum(),
    );
    Ok(())
}
