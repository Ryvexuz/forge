//! The whole engine without the instructions that not every processor has. What needs nothing from
//! inside is in `tests/`.

#[path = "../../tests/common/bench.rs"]
mod bench;

use bench::scene::{SCENES, Scene};
use threads::Pool;

use super::World;
use crate::simd::{With, has_avx2, run_with};

fn after(scene: &Scene, with: With, steps: usize) -> World {
    run_with(with, || {
        // One thread, as only this one is told what it may use.
        let (mut world, _) = bench::build(scene, Pool::one(), 4).expect("a world");
        for _ in 0..steps {
            world.step(scene.dt).expect("a step");
        }
        world
    })
}

#[test]
fn a_scene_is_the_same_with_any_instructions() {
    if !has_avx2() {
        println!("this processor has no AVX2, so there is less to compare");
    }
    for name in SCENES.into_iter().filter(|&name| name != "vehicle") {
        let scene = Scene::build(name).expect("a scene");
        let widest = after(&scene, With::Widest, 60);
        for with in [With::Less, With::None] {
            let other = after(&scene, with, 60);
            for (one, two) in widest.bodies.iter().zip(&other.bodies) {
                let of = |b: &crate::body::Body| {
                    let turn = b.pose.turn.to_xyzw().map(f32::to_bits);
                    let all = [b.pose.at, b.velocity, b.spin];
                    (turn, all.map(|v| v.to_array().map(f32::to_bits)))
                };
                assert_eq!(of(one), of(two), "{name} with {with:?}");
            }
        }
    }
}
