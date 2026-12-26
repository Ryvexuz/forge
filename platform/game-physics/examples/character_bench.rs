//! Time per step with many walking characters:
//! `cargo run --release -p game-physics --features parallel --example character_bench [threads]`

use foundation::vec::Vec3;
use game_physics::{BodySpec, BodyType, CharacterSpec, Config, Shape, World};
use std::time::Instant;
use threads::Pool;

const COUNT: u64 = 1_000;
const STEPS: usize = 600;
const DT: f32 = 1.0 / 60.0;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let threads: usize = std::env::args().nth(1).map_or(Ok(1), |text| text.parse())?;
    let mut world = World::new(Config {
        pool: Pool::new(threads),
        ..Config::default()
    })?;
    let floor = BodySpec::new(
        Shape::Box(Vec3::new(200.0, 1.0, 200.0)),
        BodyType::Static,
        Vec3::new(0.0, -0.5, 0.0),
    );
    world.add(1, &floor)?;
    // A thousand characters four metres apart, each walking its own circle,
    // as in game-runtime's world_bench.
    for n in 0..COUNT {
        let (x, z) = ((n % 32) as f32 * 4.0 - 62.0, (n / 32) as f32 * 4.0 - 62.0);
        world.add_character(n + 2, &CharacterSpec::default(), Vec3::new(x, 0.91, z))?;
    }
    let mut times = Vec::with_capacity(STEPS);
    for step in 0..STEPS {
        for n in 0..COUNT {
            let angle = n as f32 * 2.4 + step as f32 * DT;
            world.walk(n + 2, Vec3::new(angle.cos() * 2.0, 0.0, angle.sin() * 2.0))?;
        }
        let begin = Instant::now();
        world.step(DT)?;
        std::hint::black_box(world.events());
        times.push(begin.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    let grounded = (0..COUNT)
        .filter(|n| world.character(n + 2).is_some_and(|c| c.grounded))
        .count();
    println!(
        "{threads} thread(s): median {:.2} ms, 99% {:.2} ms; {grounded} of {COUNT} grounded, \
         state {:016x}",
        times[STEPS / 2],
        times[STEPS * 99 / 100],
        world.state_hash()
    );
    Ok(())
}
