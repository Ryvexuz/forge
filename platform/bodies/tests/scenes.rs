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
        // Of 10,000 boxes the lowest thousands have landed by then.
        let steps = if name == "rain" { 40 } else { 60 };
        let one = after(&scene, 1, steps);
        for threads in [2, 5, 12] {
            assert_eq!(after(&scene, threads, steps), one, "{name} on {threads}");
        }
    }
}

/// Ragdolls that whirl through the air and onto the ground, and onto each other. Single joints give way
/// for a moment when something strikes hard, so this looks at how wide the widest thousandth are.
#[test]
fn ragdolls_stay_together_when_they_land() {
    let scene = Scene::build("ragdolls").expect("a scene");
    let (mut world, ids) = bench::build(&scene, Config::default()).expect("a world");
    let joints: Vec<_> = (scene.joints.iter())
        .map(|joint| {
            let (a, b, anchor) = joint.bodies();
            [a, b].map(|i| {
                let pose = world.body(ids[i]).expect("a body").pose;
                (ids[i], pose.point_in(bench::v(anchor)))
            })
        })
        .collect();
    let mut gaps = Vec::new();
    for _ in 0..scene.steps {
        world.step(scene.dt).expect("a step");
        gaps.extend(joints.iter().map(|ends| {
            let [a, b] = ends.map(|(id, at)| world.body(id).expect("a body").pose.point(at));
            a.distance(b)
        }));
    }
    gaps.sort_unstable_by(f32::total_cmp);
    // It is 16, and little else when they start a little elsewhere. It was 27 to 34 when joints kept answering
    // pushes of the ground that the solver had taken back.
    let most = gaps[gaps.len() / 1000 * 999] * 1000.0;
    assert!(most < 24.0, "one in a thousand is wider than {most} mm");
}
