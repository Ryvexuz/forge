//! The scenes of the engine benchmark, on any number of threads.

#[path = "common/bench.rs"]
mod bench;
mod common;

use bench::scene::{SCENES, Scene};
use bodies::world::Config;
use threads::Pool;

/// What a scene looks like after `steps` on so many threads.
fn after(scene: &Scene, threads: usize, steps: usize) -> u64 {
    let config = Config {
        pool: Pool::new(threads),
        ..Config::default()
    };
    let (mut world, _) = bench::build(scene, config).expect("a world");
    for _ in 0..steps {
        world.step(scene.dt).expect("a step");
    }
    world.check();
    common::hash(&world)
}

#[test]
fn a_scene_is_the_same_on_any_number_of_threads() {
    for name in SCENES.into_iter().filter(|&name| name != "vehicle") {
        let scene = Scene::build(name).expect("a scene");
        let one = after(&scene, 1, 60);
        for threads in [2, 5, 12] {
            assert_eq!(after(&scene, threads, 60), one, "{name} on {threads}");
        }
    }
}
