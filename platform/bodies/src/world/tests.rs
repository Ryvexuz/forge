//! The whole engine without the instructions that not every processor has. What needs nothing from
//! inside is in `tests/`.

#[path = "../../tests/common/bench.rs"]
mod bench;

use super::{Config, World};
use crate::simd::{With, has_avx2, run_with};
use bench::scene::{SCENES, Scene};
use threads::Pool;

fn after(scene: &Scene, with: With, steps: usize) -> World {
    run_with(with, || {
        // One thread, as only this one is told what it may use.
        let (mut world, _) = bench::build(scene, Config::default()).expect("a world");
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
    let names: Vec<_> = SCENES
        .into_iter()
        .filter(|&name| name != "vehicle")
        .collect();
    Pool::new(6).each(names.len(), |i| {
        let name = names[i];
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
    });
}
