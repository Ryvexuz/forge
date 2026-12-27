//! The cooked asset and the saved state: they give back what was put in, and
//! no bytes make them do anything but refuse.

mod common;

use common::*;
use destruction_kit::{
    Anchor, Axis, Breakable, Destruction, Fractured, LoadError, Material, Mesh, Pattern, Settings,
};
use foundation::quat::Quat;
use game_physics::{BodySpec, BodyType, Config, Id, Shape, World};
use std::sync::Arc;
use threads::Pool;

const DT: f32 = 1.0 / 60.0;
const FIRST: Id = 1 << 48;

fn world(threads: usize) -> World {
    let mut world = World::new(Config {
        pool: Pool::new(threads),
        ..Config::default()
    })
    .unwrap();
    let slab = BodySpec::new(
        Shape::Box(v(100.0, 1.0, 100.0)),
        BodyType::Static,
        v(0.0, -0.5, 0.0),
    );
    world.add(1, &slab).unwrap();
    world
}

fn step(world: &mut World, breaking: &mut Destruction, steps: usize) {
    for _ in 0..steps {
        world.step(DT).unwrap();
        breaking.update(world, DT).unwrap();
    }
}

/// A wall cut twice, fixed along its bottom.
fn wall() -> Breakable {
    let shape = Fractured::new(
        &Mesh::cuboid(v(6.0, 3.0, 0.4)),
        &Settings {
            levels: vec![
                Pattern::Voronoi {
                    pieces: 12,
                    seed: 7,
                },
                Pattern::Voronoi { pieces: 4, seed: 8 },
            ],
            ..Settings::default()
        },
    )
    .unwrap();
    Breakable::new(shape, Material::default(), &Anchor::Below(-1.45))
}

/// Few, small pieces, so that every byte of its file can be tried.
fn little() -> Breakable {
    let shape = Fractured::new(
        &Mesh::cuboid(v(2.0, 0.5, 0.5)),
        &Settings {
            levels: vec![Pattern::Slices {
                axis: Axis::X,
                pieces: 3,
                jitter: 0.0,
                seed: 1,
            }],
            ..Settings::default()
        },
    )
    .unwrap();
    Breakable::new(shape, Material::default(), &Anchor::Below(2.0))
}

/// Everything that can be seen of the objects.
fn picture(world: &World, breaking: &Destruction) -> Vec<(Vec<usize>, [u32; 7], bool, u32)> {
    let mut all: Vec<_> = breaking
        .clusters(world)
        .map(|c| {
            let (t, q) = (c.transform.translation, c.transform.rotation);
            (
                c.pieces.to_vec(),
                [t.x, t.y, t.z, q.x, q.y, q.z, q.w].map(f32::to_bits),
                c.anchored,
                c.opacity.to_bits(),
            )
        })
        .collect();
    all.sort();
    all
}

fn strike(breaking: &mut Destruction, world: &mut World) {
    breaking.blast(v(-1.0, 2.0, -0.5), 1.5, 5000.0, 6.0);
    step(world, breaking, 40);
}

#[test]
fn a_cooked_asset_comes_back_as_it_was_and_breaks_the_same_way() {
    let asset = wall();
    let cooked = asset.to_bytes();
    let loaded = Breakable::from_bytes(&cooked).unwrap();
    assert_eq!(loaded.to_bytes(), cooked);
    assert_eq!(loaded.material, asset.material);
    assert_eq!(loaded.shape.bonds, asset.shape.bonds);
    assert_eq!(loaded.shape.repair, asset.shape.repair);
    check_levels(&loaded.shape);
    for (i, (a, b)) in asset
        .shape
        .pieces
        .iter()
        .zip(&loaded.shape.pieces)
        .enumerate()
    {
        assert_eq!(a.parent, b.parent);
        assert_eq!(a.children, b.children);
        assert_eq!(a.level, b.level);
        assert_eq!(asset.is_anchored(i), loaded.is_anchored(i));
    }
    let run = |asset: Breakable| {
        let mut world = world(1);
        let mut breaking = Destruction::new(FIRST);
        breaking
            .add(
                &mut world,
                1,
                Arc::new(asset),
                v(0.0, 1.5, 0.0),
                Quat::IDENTITY,
            )
            .unwrap();
        strike(&mut breaking, &mut world);
        assert!(breaking.clusters(&world).count() > 3);
        world.state_hash()
    };
    assert_eq!(run(loaded), run(asset));
}

#[test]
fn a_damaged_cooked_file_is_refused_or_harmless() {
    let cooked = little().to_bytes();
    assert!(Breakable::from_bytes(&cooked).is_ok());
    assert!(matches!(
        Breakable::from_bytes(b"not one"),
        Err(LoadError::Format)
    ));
    let mut newer = cooked.clone();
    newer[8] = 2;
    assert!(matches!(
        Breakable::from_bytes(&newer),
        Err(LoadError::Version(2))
    ));
    for length in 0..cooked.len() {
        assert!(
            Breakable::from_bytes(&cooked[..length]).is_err(),
            "{length}"
        );
    }
    let mut longer = cooked.clone();
    longer.push(0);
    assert!(Breakable::from_bytes(&longer).is_err());
    // Every byte turned to what is likeliest to do harm. What still loads
    // must still be usable.
    for at in 0..cooked.len() {
        for harm in [0xff, 0x7f] {
            if cooked[at] == harm {
                continue;
            }
            let mut bad = cooked.clone();
            bad[at] = harm;
            let Ok(asset) = Breakable::from_bytes(&bad) else {
                continue;
            };
            let mut world = world(1);
            let mut breaking = Destruction::new(FIRST);
            if breaking
                .add(
                    &mut world,
                    1,
                    Arc::new(asset),
                    v(0.0, 3.0, 0.0),
                    Quat::IDENTITY,
                )
                .is_ok()
            {
                breaking.blast(v(0.0, 3.0, 0.0), 2.0, 1.0e6, 3.0);
                for _ in 0..2 {
                    // Refusing to go on is allowed, falling over is not.
                    let _ = world.step(DT);
                    let _ = breaking.update(&mut world, DT);
                }
            }
        }
    }
}

#[test]
fn a_saved_object_comes_back_with_its_bonds_broken() {
    let asset = Arc::new(wall());
    let mut first = world(1);
    let mut before = Destruction::new(FIRST);
    before
        .add(
            &mut first,
            3,
            asset.clone(),
            v(0.0, 1.5, 0.0),
            Quat::IDENTITY,
        )
        .unwrap();
    strike(&mut before, &mut first);
    let saved = before.save(&first, 3).unwrap();
    assert!(before.save(&first, 4).is_err());

    let mut second = world(1);
    let mut after = Destruction::new(FIRST);
    after
        .restore(&mut second, 3, asset.clone(), &saved)
        .unwrap();
    assert_eq!(picture(&second, &after), picture(&first, &before));
    assert_eq!(after.save(&second, 3).unwrap(), saved);
    for cluster in after.clusters(&second).filter(|c| !c.anchored) {
        let was = before
            .clusters(&first)
            .find(|c| c.pieces == cluster.pieces)
            .unwrap();
        let (a, b) = (second.velocity(cluster.body), first.velocity(was.body));
        let (a, b) = (a.unwrap(), b.unwrap());
        assert!((a.x - b.x).abs() + (a.y - b.y).abs() + (a.z - b.z).abs() < 1e-4);
    }
    // It goes on breaking from where it was.
    after.blast(v(1.5, 1.5, -0.5), 1.5, 8000.0, 6.0);
    step(&mut second, &mut after, 5);
    assert!(!after.breaks().is_empty() || after.clusters(&second).count() > 1);
    // An object cannot be restored on top of itself, or with another asset.
    assert!(
        after
            .restore(&mut second, 3, asset.clone(), &saved)
            .is_err()
    );
    let other = Arc::new(little());
    assert!(matches!(
        Destruction::new(FIRST).restore(&mut world(1), 3, other, &saved),
        Err(LoadError::Invalid(_))
    ));
}

#[test]
fn damage_that_has_not_broken_anything_is_saved_too() {
    // One face of 0.25 m² at 600 N·s/m²: 150 N·s.
    let shape = Fractured::new(
        &Mesh::cuboid(v(6.0, 0.5, 0.5)),
        &Settings {
            levels: vec![Pattern::Slices {
                axis: Axis::X,
                pieces: 2,
                jitter: 0.0,
                seed: 1,
            }],
            ..Settings::default()
        },
    )
    .unwrap();
    let asset = Arc::new(Breakable::new(shape, Material::default(), &Anchor::None));
    let again = |first_blow: f32, second_blow: f32| {
        let mut world_a = world(1);
        let mut a = Destruction::new(FIRST);
        a.add(
            &mut world_a,
            1,
            asset.clone(),
            v(0.0, 3.0, 0.0),
            Quat::IDENTITY,
        )
        .unwrap();
        a.damage(v(0.0, 3.0, 0.0), first_blow, None);
        a.update(&mut world_a, DT).unwrap();
        let saved = a.save(&world_a, 1).unwrap();
        let mut world_b = world(1);
        let mut b = Destruction::new(FIRST);
        b.restore(&mut world_b, 1, asset.clone(), &saved).unwrap();
        b.damage(v(0.0, 3.0, 0.0), second_blow, None);
        b.update(&mut world_b, DT).unwrap();
        b.clusters(&world_b).count()
    };
    assert_eq!(again(100.0, 49.0), 1);
    assert_eq!(again(100.0, 51.0), 2);
}

#[test]
fn cleared_debris_stays_gone_and_old_debris_stays_old() {
    let asset = Arc::new(wall());
    let mut first = world(1);
    let mut before = Destruction::new(FIRST);
    before.limits.max_loose = 4;
    before.limits.lifetime = 10.0;
    before.limits.debris_share = 1.0;
    before
        .add(
            &mut first,
            1,
            asset.clone(),
            v(0.0, 1.5, 0.0),
            Quat::IDENTITY,
        )
        .unwrap();
    before.blast(v(0.0, 2.0, -0.5), 3.0, 1.0e6, 3.0);
    step(&mut first, &mut before, 1);
    let loose = |w: &World, b: &Destruction| b.clusters(w).filter(|c| !c.anchored).count();
    assert_eq!(loose(&first, &before), 4);
    step(&mut first, &mut before, 480);
    let saved = before.save(&first, 1).unwrap();

    let mut second = world(1);
    let mut after = Destruction::new(FIRST);
    after.limits = before.limits;
    after.restore(&mut second, 1, asset, &saved).unwrap();
    assert_eq!(loose(&second, &after), 4);
    assert_eq!(picture(&second, &after), picture(&first, &before));
    // Eight of their ten seconds had passed: three more clear them.
    step(&mut second, &mut after, 200);
    assert_eq!(loose(&second, &after), 0);
}

#[test]
fn a_damaged_saved_state_is_refused_or_harmless() {
    let asset = Arc::new(little());
    let mut first = world(1);
    let mut before = Destruction::new(FIRST);
    before
        .add(
            &mut first,
            1,
            asset.clone(),
            v(0.0, 3.0, 0.0),
            Quat::IDENTITY,
        )
        .unwrap();
    before.blast(v(0.3, 3.0, 0.0), 1.0, 1.0e6, 1.0);
    step(&mut first, &mut before, 1);
    let saved = before.save(&first, 1).unwrap();
    let mut breaking = Destruction::new(FIRST);
    let mut second = world(1);
    for length in 0..saved.len() {
        assert!(
            breaking
                .restore(&mut second, 1, asset.clone(), &saved[..length])
                .is_err(),
            "{length}"
        );
        // Nothing of a refused state is left behind.
        assert_eq!(second.ids().count(), 1);
    }
    for at in 0..saved.len() {
        for harm in [0xff, 0x7f] {
            if saved[at] == harm {
                continue;
            }
            let mut bad = saved.clone();
            bad[at] = harm;
            if breaking
                .restore(&mut second, 1, asset.clone(), &bad)
                .is_ok()
            {
                let _ = second.step(DT);
                let _ = breaking.update(&mut second, DT);
                breaking.remove(&mut second, 1).unwrap();
            }
            assert_eq!(second.ids().count(), 1, "byte {at}");
        }
    }
}
