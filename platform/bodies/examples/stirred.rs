//! What it costs to stir a heap in a few places: 10,000 boxes come to rest in a yard, then a few of
//! them are shaken for five seconds, with and without single bodies that may rest.
//!
//!   stirred <threads> [how many are shaken]

#[path = "../tests/common/bench.rs"]
mod bench;

use std::time::Instant;

use bench::Any;
use bench::scene::Scene;
use bodies::body::Kind;
use bodies::math::Vec3;
use bodies::world::Config;
use threads::Pool;

fn main() -> Any<()> {
    let args: Vec<usize> = (std::env::args().skip(1))
        .map(|arg| arg.parse())
        .collect::<Result<_, _>>()?;
    let [threads, shaken] = [0, 1].map(|i| args.get(i).copied().unwrap_or([6, 10][i]));
    let mut scene = Scene::build("rain").ok_or("no such scene")?;
    scene.sleep = Some([0.05, 0.5]);
    for rest_alone in [false, true] {
        let config = Config {
            pool: Pool::new(threads),
            rest_alone,
            ..Config::default()
        };
        let (mut world, ids) = bench::build(&scene, config)?;
        let loose = |id: &_| world.body(*id).is_some_and(|b| b.kind == Kind::Dynamic);
        let loose: Vec<_> = ids.into_iter().filter(loose).collect();
        let mut settled = 0;
        while settled < 900 && world.awake().next().is_some() {
            world.step(scene.dt)?;
            settled += 1;
        }
        let (mut times, mut awake) = (Vec::new(), 0);
        for step in 0..300 {
            for i in 0..shaken {
                let id = loose[(2 * i + 1) * loose.len() / (2 * shaken)];
                let way = if step / 10 % 2 == 0 { 1.0 } else { -1.0 };
                world.set_velocity(id, Vec3::new(way, 0.5, 0.0), Vec3::ZERO)?;
            }
            let start = Instant::now();
            world.step(scene.dt)?;
            times.push(start.elapsed().as_secs_f64() * 1000.0);
            awake += world.awake().count();
        }
        let mean = times.iter().sum::<f64>() / 300.0;
        times.sort_by(f64::total_cmp);
        println!(
            "alone={rest_alone} threads={threads} settled_after={settled} mean_ms={mean:.2} median_ms={:.2} p99_ms={:.2} awake={}",
            times[150],
            times[296],
            awake / 300
        );
    }
    Ok(())
}
