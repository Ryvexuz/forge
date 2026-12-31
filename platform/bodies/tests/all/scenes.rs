//! The scenes of the engine benchmark, on any number of threads.

use crate::bench::scene::{Joint, SCENES, Scene};
use bodies::world::Config;
use threads::Pool;

/// What a scene looks like after `steps` on so many threads.
fn after(scene: &Scene, threads: usize, steps: usize) -> u64 {
    let config = Config {
        pool: Pool::new(threads),
        ..Config::default()
    };
    let (mut world, _) = crate::bench::build(scene, config).expect("a world");
    for _ in 0..steps {
        world.step(scene.dt).expect("a step");
    }
    world.check();
    crate::common::hash(&world)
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
    let (mut world, ids) = crate::bench::build(&scene, Config::default()).expect("a world");
    let joints: Vec<_> = (scene.joints.iter())
        .map(|joint| {
            let (a, b, anchor) = joint.bodies();
            [a, b].map(|i| {
                let pose = world.body(ids[i]).expect("a body").pose;
                (ids[i], pose.point_in(crate::bench::v(anchor)))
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

/// The same ragdolls in six layers over each other. In a heap one limb that goes on swinging keeps all of
/// them awake, so knees and elbows have to rub as hips and shoulders do.
#[test]
fn a_heap_of_ragdolls_comes_to_rest() {
    const FIGURES: usize = 24;
    for start in 0..3 {
        let mut scene = Scene::build("ragdolls").expect("a scene");
        scene.sleep = Some([0.025, 0.5]);
        let (parts, held) = ((scene.bodies.len() - 1) / 100, scene.joints.len() / 100);
        scene.bodies.truncate(1 + FIGURES * parts);
        scene.joints.truncate(FIGURES * held);
        let shift = |figure: usize| {
            let from = scene_place(figure);
            let [column, row, layer] = [figure % 2, figure / 2 % 2, figure / 4];
            let aside = 0.002 * ((figure * 7 + start * 13) % 11) as f32;
            [
                1.1 * column as f32 + aside - from[0],
                0.9 * layer as f32,
                0.7 * row as f32 + 0.07 * layer as f32 - from[1],
            ]
        };
        let by = |at: &mut [f32; 3], figure| {
            at.iter_mut()
                .zip(shift(figure))
                .for_each(|(at, by)| *at += by);
        };
        for (i, body) in scene.bodies[1..].iter_mut().enumerate() {
            (body.velocity, body.spin) = ([0.0; 3], [0.0; 3]);
            by(&mut body.position, i / parts);
        }
        for (i, joint) in scene.joints.iter_mut().enumerate() {
            let (Joint::Swing { anchor, .. } | Joint::Hinge { anchor, .. }) = joint;
            by(anchor, i / held);
        }
        let (mut world, _) = crate::bench::build(&scene, Config::default()).expect("a world");
        let rests = (1..=600).find(|_| {
            world.step(scene.dt).expect("a step");
            world.awake().count() == 0
        });
        println!("start {start} rests after {rests:?}");
        assert!(rests.is_some(), "start {start}");
    }
}

/// Where the benchmark puts a ragdoll, along x and z.
fn scene_place(figure: usize) -> [f32; 2] {
    let (row, column) = (figure / 10, figure % 10);
    [-9.0 + 2.0 * column as f32, -9.0 + 2.0 * row as f32]
}
