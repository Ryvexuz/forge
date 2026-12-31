//! The whole engine without the instructions that not every processor has. What needs nothing from
//! inside is in `tests/`.

#[path = "../../tests/common/bench.rs"]
mod bench;
#[path = "../../tests/common/fuzz.rs"]
mod fuzz;

use super::{Config, World};
use crate::body::Kind;
use crate::contact::flag;
use crate::refresh::follow;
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

/// The same with worlds in which anything happens: joints of all kinds, locks, and what comes and goes.
#[test]
fn whatever_happens_is_the_same_with_any_instructions() {
    const COUNT: usize = 30;
    Pool::new(3).each(COUNT, |i| {
        for (name, mode) in fuzz::MODES {
            let play = |with| run_with(with, || fuzz::play(200 + i as u64, 60, mode, Pool::one()));
            let widest = play(With::Widest);
            for with in [With::Less, With::None] {
                assert_eq!(play(with), widest, "{name} {i} with {with:?}");
            }
        }
    });
}

/// With one thread they are found with the points, with several by the solver.
/// Whoever looks at a contact after the step finds those from when it began.
#[test]
fn points_that_are_kept_have_the_gaps_of_this_step() {
    let mut kept = 0;
    let each = ["pyramid", "hulls", "ragdolls"].map(|name| [(name, 1), (name, 3)]);
    for (name, threads) in each.into_iter().flatten() {
        let scene = Scene::build(name).expect("a scene");
        let config = Config {
            pool: Pool::new(threads),
            ..Config::default()
        };
        let (mut world, _) = bench::build(&scene, config).expect("a world");
        for _ in 0..90 {
            world.step(scene.dt).expect("a step");
        }
        for index in world.awake_contacts.iter() {
            let contact = &world.contacts[index as usize];
            if contact.flags & flag::RECYCLED == 0 || !contact.is_solid() {
                continue;
            }
            let mut bodies = contact.bodies.map(|b| world.bodies[b as usize].clone());
            for body in bodies.iter_mut().filter(|b| b.kind != Kind::Static) {
                (body.centre, body.pose.turn) = (body.last_centre, body.last_turn);
            }
            let mut again = contact.clone();
            follow(&mut again, [&bodies[0], &bodies[1]]);
            for (now, other) in contact.manifolds().iter().zip(again.manifolds()) {
                for (now, other) in now.points().iter().zip(other.points()) {
                    let far = bodies[1].centre.distance(bodies[0].centre);
                    let off = (now.gap - other.gap).abs();
                    assert!(
                        off < 1e-6 * (1.0 + far),
                        "{name}, {threads}: {off} at {far}"
                    );
                    kept += 1;
                }
            }
        }
    }
    assert!(kept > 10_000, "{kept}");
}
