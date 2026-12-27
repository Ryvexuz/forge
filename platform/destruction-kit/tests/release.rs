//! Many pieces let loose over several updates, instead of all in one.

mod common;

use common::*;
use destruction_kit::{
    Anchor, Breakable, Destruction, Fractured, Marks, Material, Mesh, Pattern, Settings, Told,
};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_physics::{BodySpec, BodyType, Config, Id, QueryFilter, Shape, World};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const DT: f32 = 1.0 / 60.0;
const FIRST: Id = 1 << 48;
const PIECES: usize = 60;

fn world() -> World {
    let mut world = World::new(Config::default()).unwrap();
    let size = v(100.0, 1.0, 100.0);
    let slab = BodySpec::new(Shape::Box(size), BodyType::Static, v(0.0, -0.5, 0.0));
    world.add(1, &slab).unwrap();
    world
}

fn wall(anchor: Anchor) -> Arc<Breakable> {
    let settings = Settings {
        levels: vec![Pattern::Voronoi {
            pieces: PIECES,
            seed: 5,
        }],
        ..Settings::default()
    };
    let shape = Fractured::new(&Mesh::cuboid(v(4.0, 2.0, 0.4)), &settings).unwrap();
    Arc::new(Breakable::new(shape, Material::default(), &anchor))
}

/// Three walls side by side, standing on the floor.
fn walls(anchor: Anchor, release: usize) -> (World, Destruction) {
    let asset = wall(anchor);
    let (mut world, mut breaking) = (world(), Destruction::new(FIRST));
    breaking.limits.release = release;
    breaking.limits.max_loose = usize::MAX;
    for n in 0..3 {
        let at = v(n as f32 * 5.0 - 5.0, 1.0, 0.0);
        breaking
            .add(&mut world, 7 + n as u64, asset.clone(), at, Quat::IDENTITY)
            .unwrap();
    }
    (world, breaking)
}

fn blow_all(breaking: &mut Destruction) {
    for n in 0..3 {
        breaking.blast(v(n as f32 * 5.0 - 5.0, 1.0, -0.3), 4.0, 1.0e9, 3.0);
    }
}

/// The pieces of every cluster, by object.
fn apart(world: &World, breaking: &Destruction) -> BTreeSet<(u64, Vec<usize>)> {
    let parts = breaking.clusters(world);
    parts.map(|c| (c.object, c.pieces.to_vec())).collect()
}

/// How loose clusters move, by object and first chunk.
fn moving(world: &World, breaking: &Destruction) -> BTreeMap<(u64, usize), Vec3> {
    let parts = breaking.clusters(world).filter(|c| !c.anchored);
    parts
        .map(|c| {
            let state = world.body(c.body).unwrap();
            ((c.object, c.chunk), state.velocity)
        })
        .collect()
}

#[test]
fn walls_blown_at_once_come_apart_in_turn_and_hold_until_then() {
    let (mut all_world, mut all) = walls(Anchor::Below(-5.0), usize::MAX);
    blow_all(&mut all);
    all.update(&mut all_world, DT).unwrap();
    assert_eq!(all.waiting(), 0);
    let whole = all_world.ids().count();

    let (mut world, mut breaking) = walls(Anchor::Below(-5.0), PIECES);
    blow_all(&mut breaking);
    breaking.update(&mut world, DT).unwrap();
    // One wall is apart. The others are still one body each, drawn whole, and in the way.
    assert_eq!(breaking.waiting(), 2);
    let parts: Vec<(u64, usize)> = breaking
        .clusters(&world)
        .filter(|c| c.chunks > 1)
        .map(|c| (c.object, c.chunks))
        .collect();
    assert_eq!(parts.len(), 2, "{parts:?}");
    for &(object, chunks) in &parts {
        assert_eq!(chunks, PIECES);
        let x = (object - 7) as f32 * 5.0 - 5.0;
        let filter = QueryFilter::default();
        let hit = world.raycast(v(x, 1.0, -3.0), v(0.0, 0.0, 1.0), 10.0, &filter);
        assert_eq!(breaking.object_of(hit.unwrap().id), Some(object));
    }
    let mut updates = 1;
    while breaking.waiting() > 0 {
        let before = world.ids().count();
        world.step(DT).unwrap();
        breaking.update(&mut world, DT).unwrap();
        assert!(world.ids().count() <= before + PIECES);
        assert_eq!(breaking.came_apart().len(), 1);
        updates += 1;
    }
    assert_eq!(updates, 3);
    assert_eq!(world.ids().count(), whole);
    assert_eq!(apart(&world, &breaking), apart(&all_world, &all));
}

#[test]
fn a_standing_wall_gives_up_its_pieces_a_few_at_a_time_and_throws_them_the_same() {
    let anchor = Anchor::Below(-0.8);
    let (mut all_world, mut all) = walls(anchor.clone(), usize::MAX);
    blow_all(&mut all);
    all.update(&mut all_world, DT).unwrap();
    let thrown = moving(&all_world, &all);
    assert!(all.clusters(&all_world).any(|c| c.anchored));
    // The walls above also wait a turn, so this is no comparison unless they were thrown.
    let fast = thrown.values().filter(|v| v.length() > 0.5).count();
    assert!(fast > 30, "{fast}");

    let (mut world, mut breaking) = walls(anchor, 10);
    blow_all(&mut breaking);
    let mut seen = BTreeSet::new();
    // How far from its blast the last piece to come off each wall was.
    let mut reached: BTreeMap<u64, f32> = BTreeMap::new();
    for update in 0.. {
        assert!(update < 100);
        let before = world.ids().count();
        // Nothing is stepped, so that what comes loose still has its first velocity.
        breaking.update(&mut world, DT).unwrap();
        assert!(world.ids().count() <= before + 10, "{update}");
        let mut now: BTreeMap<u64, Vec<f32>> = BTreeMap::new();
        for (which, velocity) in moving(&world, &breaking) {
            // A cluster still waiting is counted by its first piece too.
            let alone = breaking
                .clusters(&world)
                .find(|c| (c.object, c.chunk) == which && c.chunks == 1);
            let Some(piece) = alone.filter(|_| seen.insert(which)) else {
                continue;
            };
            let [x, y, z] = breaking.mass_of(piece.body).unwrap().centroid;
            let middle = piece.transform.translation + v(x as f32, y as f32, z as f32);
            let blast = v((which.0 - 7) as f32 * 5.0 - 5.0, 1.0, -0.3);
            now.entry(which.0)
                .or_default()
                .push((middle - blast).length());
            if thrown.contains_key(&which) {
                let off = (velocity - thrown[&which]).length();
                assert!(
                    off < 1e-4,
                    "{which:?}: {velocity:?} for {:?}",
                    thrown[&which]
                );
            }
        }
        // The outermost come off first, so that they fly off with nothing in their way.
        for (object, far) in now {
            let last = reached.entry(object).or_insert(f32::INFINITY);
            let farthest = far.iter().copied().fold(0.0, f32::max);
            assert!(
                farthest <= *last + 1e-4,
                "{object}: {farthest} after {last}"
            );
            *last = far.iter().copied().fold(*last, f32::min);
        }
        if breaking.waiting() == 0 {
            assert!(update > 5, "{update}");
            break;
        }
    }
    assert!(seen.len() > 30);
    assert_eq!(apart(&world, &breaking), apart(&all_world, &all));
}

#[test]
fn a_game_saved_while_walls_wait_loads_with_them_apart() {
    let (mut all_world, mut all) = walls(Anchor::Below(-0.8), usize::MAX);
    blow_all(&mut all);
    all.update(&mut all_world, DT).unwrap();

    let (mut world, mut breaking) = walls(Anchor::Below(-0.8), 10);
    blow_all(&mut breaking);
    breaking.update(&mut world, DT).unwrap();
    assert!(breaking.waiting() > 0);

    let (mut loaded_world, mut loaded) = (self::world(), Destruction::new(FIRST));
    for object in 7..10 {
        let saved = breaking.save(&world, object).unwrap();
        loaded
            .restore(&mut loaded_world, object, wall(Anchor::Below(-0.8)), &saved)
            .unwrap();
    }
    assert_eq!(loaded.waiting(), 0);
    assert_eq!(apart(&loaded_world, &loaded), apart(&all_world, &all));
    let (expected, got) = (moving(&all_world, &all), moving(&loaded_world, &loaded));
    assert_eq!(expected.len(), got.len());
    let fast = expected.values().filter(|v| v.length() > 0.5).count();
    assert!(fast > 30, "{fast}");
    for (which, velocity) in expected {
        let off = (velocity - got[&which]).length();
        assert!(
            off < 1e-4,
            "{which:?}: {velocity:?} became {:?}",
            got[&which]
        );
    }
}

#[test]
fn staged_release_gives_the_same_every_time() {
    let run = || {
        let (mut world, mut breaking) = walls(Anchor::Below(-0.8), 25);
        blow_all(&mut breaking);
        for _ in 0..90 {
            world.step(DT).unwrap();
            breaking.update(&mut world, DT).unwrap();
        }
        world.state_hash()
    };
    assert_eq!(run(), run());
}

fn told<'a>(
    joints: &'a Marks,
    gone: &'a Marks,
    guided: &'a BTreeSet<usize>,
    old: bool,
) -> Told<'a> {
    Told {
        joints,
        gone,
        guided,
        old,
    }
}

#[test]
fn a_follower_takes_its_turns_too_and_checks_nothing_itself() {
    let (mut here, mut breaks) = walls(Anchor::Below(-0.8), 25);
    blow_all(&mut breaks);
    breaks.update(&mut here, DT).unwrap();
    let joints: Vec<Marks> = (7..10).map(|o| breaks.broken_joints(o).unwrap()).collect();
    while breaks.waiting() > 0 {
        breaks.update(&mut here, DT).unwrap();
    }
    let gone: Vec<Marks> = (7..10).map(|o| breaks.gone_chunks(o).unwrap()).collect();

    let (mut there, mut follows) = walls(Anchor::Below(-0.8), 25);
    let none = BTreeSet::new();
    let before = there.ids().count();
    for (n, object) in (7..10).enumerate() {
        let news = told(&joints[n], &gone[n], &none, false);
        follows.follow(&mut there, object, news).unwrap();
        follows
            .throw(
                &mut there,
                object,
                v(n as f32 * 5.0 - 5.0, 1.0, -0.3),
                4.0,
                3.0,
            )
            .unwrap();
    }
    // All three together stay within one update's share.
    assert!(there.ids().count() <= before + 25 && follows.waiting() > 0);
    assert_eq!(follows.checking(), 0);
    for _ in 0..30 {
        follows.update(&mut there, DT).unwrap();
        assert_eq!(follows.checking(), 0);
    }
    assert_eq!(follows.waiting(), 0);
    assert_eq!(apart(&there, &follows), apart(&here, &breaks));
    assert_eq!(moving(&there, &follows).len(), moving(&here, &breaks).len());

    // Whoever comes later finds it all apart at once.
    let (mut late, mut after) = walls(Anchor::Below(-0.8), 25);
    let news = told(&joints[0], &gone[0], &none, true);
    after.follow(&mut late, 7, news).unwrap();
    assert_eq!(after.waiting(), 0);
    assert!(after.clusters(&late).all(|c| c.anchored || c.object != 7));
}
