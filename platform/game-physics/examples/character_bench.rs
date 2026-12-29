//! Time per step with many walking characters:
//! `cargo run --release -p game-physics --features parallel --example character_bench [threads]`
//!
//! With `pile` after the threads: a few characters walking beside 10,000 boxes
//! that lie asleep against each other.

use foundation::vec::Vec3;
use game_physics::{BodySpec, BodyType, CharacterSpec, Config, Shape, World};
use std::time::Instant;
use threads::Pool;

const COUNT: u64 = 1_000;
const STEPS: usize = 600;
const DT: f32 = 1.0 / 60.0;

/// Columns of boxes that touch on every side, left to fall asleep, and eight
/// characters who walk their circles on the floor beside them.
fn pile(world: &mut World) -> Result<(), game_physics::Error> {
    const FIRST: u64 = 100;
    let size = Shape::Box(Vec3::new(0.5, 0.5, 0.5));
    for n in 0..10_000_u64 {
        let (x, z, y) = (n % 50, n / 50 % 40, n / 2_000);
        let at = Vec3::new(x as f32 * 0.5, 0.25 + y as f32 * 0.5, z as f32 * 0.5);
        let weight = BodyType::Dynamic { mass: 10.0 };
        world.add(FIRST + n, &BodySpec::new(size.clone(), weight, at))?;
    }
    for n in 0..8_u64 {
        let at = Vec3::new(n as f32 * 4.0, 0.91, -10.0);
        world.add_character(n + 2, &CharacterSpec::default(), at)?;
    }
    for _ in 0..600 {
        world.step(DT)?;
    }
    let asleep = (0..10_000).filter(|n| world.body(FIRST + n).is_some_and(|b| b.sleeping));
    let asleep = asleep.count();
    println!(
        "{asleep} boxes asleep, {} pairs touching",
        world.touching().count()
    );
    let mut times = Vec::with_capacity(STEPS);
    for step in 0..STEPS {
        for n in 0..8 {
            let angle = n as f32 * 2.4 + step as f32 * DT;
            world.walk(n + 2, Vec3::new(angle.cos() * 2.0, 0.0, angle.sin() * 2.0))?;
        }
        let begin = Instant::now();
        world.step(DT)?;
        std::hint::black_box(world.events());
        times.push(begin.elapsed().as_secs_f64() * 1000.0);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "pile: median {:.3} ms, 99% {:.3} ms, state {:016x}",
        times[STEPS / 2],
        times[STEPS * 99 / 100],
        world.state_hash()
    );
    // As forty ragdolls of eleven limbs that go at once.
    let begin = Instant::now();
    for n in 0..440 {
        world.remove(FIRST + 9_999 - n)?;
    }
    let removed = begin.elapsed().as_secs_f64() * 1000.0;
    world.step(DT)?;
    let ended = world.events().len();
    println!(
        "440 removed in {removed:.2} ms and told {ended} times, the step with it {:.2} ms",
        begin.elapsed().as_secs_f64() * 1000.0 - removed
    );
    Ok(())
}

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
    if std::env::args().nth(2).as_deref() == Some("pile") {
        pile(&mut world)?;
        return Ok(());
    }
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
