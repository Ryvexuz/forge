//! Time per frame for 1,000 scripted entities:
//! `cargo run --release -p game-script --example script_bench`

use std::collections::BTreeMap;
use std::time::Instant;

use foundation::vec::Vec3;
use game_script::headless::HeadlessGame;
use game_script::{GameHost, ScriptLimits, ScriptValue};
use live_link::level_document::{
    Asset, AssetKind, Components, Entity, LevelDocument, Script, Value,
};

const ENTITIES: u64 = 1_000;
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

fn main() -> Result<(), String> {
    println!("{ENTITIES} entities, {STEPS} steps each");
    for (name, source) in [("idle", IDLE), ("compute 100", COMPUTE), ("wander", WANDER)] {
        run(name, source)?;
    }
    Ok(())
}

fn run(name: &str, source: &str) -> Result<(), String> {
    let mut level = LevelDocument::new("bench");
    let asset = Asset {
        kind: AssetKind::Script,
        path: "bench.luau".to_owned(),
        sha256: "0".repeat(64),
        bytes: source.len() as u64,
    };
    level.assets.insert("bench".to_owned(), asset);
    for id in 1..=ENTITIES {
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
        "{name:>12}: median {:.3} ms, 99% {:.3} ms, worst {:.3} ms, first step {:.1} ms, {} KiB",
        ms(STEPS / 2),
        ms(STEPS * 99 / 100),
        ms(STEPS - 1),
        first.as_secs_f64() * 1000.0,
        game.scripts().used_memory("bench.luau").unwrap_or(0) / 1024,
    );
    Ok(())
}
