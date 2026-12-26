//! Time per frame of a level with 1,000 scripted entities, without drawing:
//! `cargo run --release -p game-runtime --example world_bench`

use std::error::Error;
use std::fs;
use std::path::Path;
use std::time::Instant;

use game_runtime::world::{Game, GameOptions, Project, STEP};
use live_link::level_document::{Asset, AssetKind};

const ENTITIES: usize = 1_000;
const FRAMES: usize = 600;

/// Moves by velocity, looks where it goes, and asks for a ray now and then.
const WANDER: &str = r#"
local state = persist({ angle = 0 })
function start()
    state.angle = math.random() * 6.28
end
function fixed_update(dt)
    state.angle += dt
    local way = vector.create(math.cos(state.angle), 0, math.sin(state.angle))
    entity.velocity = way * 2 + vector.create(0, entity.velocity.y, 0)
    if math.random(30) == 1 then
        world.raycast(entity.position, way, 10, entity)
    end
end
"#;

const SPIN: &str = r#"
function frame_update(dt)
    entity.rotation += vector.create(0, 90 * dt, 0)
end
"#;

fn main() -> Result<(), Box<dyn Error>> {
    threads::for_frames();
    println!("{ENTITIES} scripted entities, {FRAMES} frames of one step each");
    let kinds = [
        ("spinning", SPIN, "collider sphere 0.4 sensor"),
        ("kinematic", WANDER, "collider capsule 0.4 1.8 kinematic"),
        (
            "characters",
            WANDER,
            "collider capsule 0.4 1.8 character 70",
        ),
        ("crates", WANDER, "collider box 0.8 1.8 0.8 dynamic 20"),
    ];
    let folder = std::env::temp_dir().join(format!("forge-world-bench-{}", std::process::id()));
    fs::create_dir_all(&folder)?;
    let result = kinds
        .into_iter()
        .try_for_each(|(name, script, collider)| run(&folder, name, script, collider));
    fs::remove_dir_all(&folder)?;
    result
}

fn run(folder: &Path, name: &str, script: &str, collider: &str) -> Result<(), Box<dyn Error>> {
    fs::write(folder.join("bench.luau"), script)?;
    let asset = Asset::from_file(folder, AssetKind::Script, "bench.luau")?;
    let mut text = format!(
        "BSLEVEL 2\nlevel \"Bench\"\n\
         asset bench script \"bench.luau\"\nsha256 {}\nbytes {}\n\
         prefab thing\nnode 1 \"Thing\"\n{collider}\nscript bench\n\
         entity 1 \"Floor\"\nposition 0 -0.5 0\ncollider box 200 1 200 static\n",
        asset.sha256, asset.bytes
    );
    for n in 0..ENTITIES {
        let (x, z) = ((n % 32) as f32 * 4.0 - 62.0, (n / 32) as f32 * 4.0 - 62.0);
        text += &format!(
            "entity {} \"Thing {n}\"\nposition {x} 0.95 {z}\ncopy-of thing\n",
            n + 2
        );
    }
    let level = folder.join(format!("{name}.bslevel"));
    fs::write(&level, text)?;

    let begin = Instant::now();
    let mut game = Game::new(Project::open(&level)?, GameOptions::default())?;
    game.frame(STEP)?;
    let load = begin.elapsed();
    let mut times = Vec::with_capacity(FRAMES);
    for _ in 0..FRAMES {
        let begin = Instant::now();
        game.frame(STEP)?;
        std::hint::black_box(game.picture());
        times.push(begin.elapsed().as_secs_f64() * 1000.0);
    }
    if let Some(fault) = game.take_faults().first() {
        return Err(fault.to_string().into());
    }
    fs::remove_file(&level)?;
    times.sort_by(f64::total_cmp);
    println!(
        "{name:>12}: median {:.2} ms, 99% {:.2} ms, worst {:.2} ms, loading and first step {:.0} ms",
        times[FRAMES / 2],
        times[FRAMES * 99 / 100],
        times[FRAMES - 1],
        load.as_secs_f64() * 1000.0
    );
    Ok(())
}
