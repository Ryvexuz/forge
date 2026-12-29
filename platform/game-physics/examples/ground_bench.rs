//! Time per step on a large ground with little going on:
//! `cargo run --release -p game-physics --example ground_bench [threads]`

use foundation::vec::Vec3;
use game_physics::{BodySpec, BodyType, Config, GroundTile, Shape, World};
use std::time::Instant;
use threads::Pool;

const STEPS: usize = 2_000;
const DT: f32 = 1.0 / 60.0;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let threads: usize = std::env::args().nth(1).map_or(Ok(1), |text| text.parse())?;
    let mut world = World::new(Config {
        pool: Pool::new(threads),
        ..Config::default()
    })?;
    // 20 by 20 tiles of hills, 320 m across.
    world.add_ground(1)?;
    for key in 0..400_u32 {
        let (column, row) = (key % 20, key / 20);
        let heights: Vec<f32> = (0..33 * 33)
            .map(|n| ((n % 33 + column * 32) as f32 * 0.1).sin() * 0.2)
            .collect();
        let tile = GroundTile::new(&heights, 33, [16.0, 16.0], |_, _| false)?;
        let at = Vec3::new(column as f32 * 16.0, 0.0, row as f32 * 16.0);
        world.put_ground_tile(1, [column, row], &tile, at)?;
    }
    // Crates of a level that lie still, and twenty that never sleep.
    let size = Shape::Box(Vec3::new(1.0, 1.0, 1.0));
    for n in 0..2_000_u64 {
        let at = Vec3::new((n % 50) as f32 * 6.0, 1.0, (n / 50) as f32 * 6.0);
        let weight = BodyType::Dynamic { mass: 20.0 };
        let mut spec = BodySpec::new(size.clone(), weight, at);
        spec.can_sleep = n % 100 != 0;
        world.add(n + 2, &spec)?;
    }
    for _ in 0..600 {
        world.step(DT)?;
    }
    let mut times = Vec::with_capacity(STEPS);
    for _ in 0..STEPS {
        let begin = Instant::now();
        world.step(DT)?;
        std::hint::black_box(world.events());
        times.push(begin.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "{threads} thread(s): median {:.3} ms, 99% {:.3} ms, state {:016x}",
        times[STEPS / 2],
        times[STEPS * 99 / 100],
        world.state_hash()
    );
    Ok(())
}
