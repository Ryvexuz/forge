//! Writes ten blown-apart walls of 1,000 pieces in the form the Rapier and Jolt
//! comparison of `game-physics` reads (see its `bench/README.md`).
//!
//!   pile_scene <file>

#[path = "../tests/common/mod.rs"]
mod common;
#[allow(dead_code)] // Only the writing half is used here.
#[path = "../../game-physics/bench/scene.rs"]
mod scene;

use common::v;
use destruction_kit::{
    Anchor, Breakable, Destruction, Fractured, Material, Mesh, Pattern, Settings,
};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_physics::{BodySpec, BodyType, Config, Shape, World};
use scene::{Blow, Body, Scene};
use std::sync::Arc;

const DT: f32 = 1.0 / 60.0;

fn main() {
    let path = std::env::args().nth(1).expect("pile_scene <file>");
    let settings = Settings {
        levels: vec![Pattern::Voronoi {
            pieces: 1000,
            seed: 1,
        }],
        ..Settings::default()
    };
    let shape = Fractured::new(&Mesh::cuboid(v(4.0, 2.0, 0.4)), &settings).expect("fracture");
    let asset = Arc::new(Breakable::new(shape, Material::default(), &Anchor::None));
    let mut world = World::new(Config::default()).expect("world");
    let ground = BodySpec::new(
        Shape::Box(v(200.0, 1.0, 200.0)),
        BodyType::Static,
        v(0.0, -0.5, 0.0),
    );
    world.add(1, &ground).expect("ground");
    let mut breaking = Destruction::new(1000);
    breaking.limits.max_loose = usize::MAX;
    let at = |i: u32| v((i % 5) as f32 * 5.0 - 10.0, 1.0, (i / 5) as f32 * 3.0);
    for i in 0..10 {
        breaking
            .add(&mut world, i.into(), asset.clone(), at(i), Quat::IDENTITY)
            .expect("wall");
    }
    world.step(DT).expect("step");
    breaking.update(&mut world, DT).expect("update");
    for i in 0..10 {
        breaking.blast(at(i), 4.0, 1.0e9, 3.0);
    }
    breaking.update(&mut world, DT).expect("update");

    let mut scene =
        Scene::read("run 0.016666668 900 30\nbox 100 0.5 100\nbody 0 0 0 -0.5 0 0 0 0 1")
            .expect("ground line");
    for cluster in breaking.clusters(&world) {
        let [piece] = cluster.pieces[..] else {
            panic!("a piece did not come loose by itself");
        };
        let piece = &asset.shape.pieces[piece];
        let [hull] = &piece.hulls[..] else {
            panic!("a piece of more than one part");
        };
        // Small pieces collide as a box of their own volume around the middle of
        // their hull, as the game has them.
        let (mut low, mut high) = (hull[0], hull[0]);
        for p in hull {
            low = Vec3::new(low.x.min(p.x), low.y.min(p.y), low.z.min(p.z));
            high = Vec3::new(high.x.max(p.x), high.y.max(p.y), high.z.max(p.z));
        }
        let (size, middle) = (
            v(high.x - low.x, high.y - low.y, high.z - low.z),
            v(
                (low.x + high.x) / 2.0,
                (low.y + high.y) / 2.0,
                (low.z + high.z) / 2.0,
            ),
        );
        let shrink = (piece.mass.volume as f32 / (size.x * size.y * size.z))
            .cbrt()
            .min(1.0);
        scene.shapes.push(scene::Shape::Box([
            size.x * shrink / 2.0,
            size.y * shrink / 2.0,
            size.z * shrink / 2.0,
        ]));
        let t = cluster.transform;
        let place = t.rotation.rotate_vec(middle);
        let state = world.body(cluster.body).expect("body");
        let q = t.rotation;
        scene.bodies.push(Body {
            shape: scene.shapes.len() - 1,
            mass: piece.mass.mass as f32,
            position: [
                t.translation.x + place.x,
                t.translation.y + place.y,
                t.translation.z + place.z,
            ],
            rotation: [q.x, q.y, q.z, q.w],
            velocity: [state.velocity.x, state.velocity.y, state.velocity.z],
            spin: [
                state.angular_velocity.x,
                state.angular_velocity.y,
                state.angular_velocity.z,
            ],
        });
    }
    // As the game has them, and a blow into the middle once the pile lies.
    scene.unit = 0.25;
    scene.sleep = Some([0.2, 0.3]);
    scene.blows.push(Blow {
        step: 361,
        at: [0.0, 0.3, 1.5],
        radius: 4.0,
        speed: 6.0,
    });
    println!("{} bodies", scene.bodies.len());
    std::fs::write(path, scene.write()).expect("write");
}
