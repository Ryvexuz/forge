//! An object that comes apart in one world and is shown in another.

mod common;

use common::*;
use destruction_kit::{
    Anchor, Breakable, Destruction, Fractured, Marks, Material, Mesh, Pattern, Settings, Told,
};
use foundation::quat::Quat;
use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::{BodySpec, BodyType, Config, Id, Shape, World};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const DT: f32 = 1.0 / 60.0;
const FIRST: Id = 1 << 48;

fn world() -> World {
    let mut world = World::new(Config::default()).unwrap();
    let size = v(100.0, 1.0, 100.0);
    let slab = BodySpec::new(Shape::Box(size), BodyType::Static, v(0.0, -0.5, 0.0));
    world.add(1, &slab).unwrap();
    world
}

/// A wall of concrete that stands on the floor.
fn wall() -> Arc<Breakable> {
    let levels = [(12, 7), (4, 8)].map(|(pieces, seed)| Pattern::Voronoi { pieces, seed });
    let settings = Settings {
        levels: levels.into(),
        ..Settings::default()
    };
    let shape = Fractured::new(&Mesh::cuboid(v(6.0, 3.0, 0.4)), &settings).unwrap();
    Arc::new(Breakable::new(
        shape,
        Material::default(),
        &Anchor::Below(-1.45),
    ))
}

fn with(asset: &Arc<Breakable>) -> (World, Destruction) {
    let (mut world, mut breaking) = (world(), Destruction::new(FIRST));
    let at = v(0.0, 1.5, 0.0);
    let added = breaking.add(&mut world, 7, asset.clone(), at, Quat::IDENTITY);
    added.unwrap();
    (world, breaking)
}

/// Loose clusters above a size: where their middle is.
fn large(world: &World, breaking: &Destruction) -> BTreeMap<usize, (Transform, bool)> {
    let loose = breaking.clusters(world).filter(|c| !c.anchored);
    loose
        .filter_map(|c| {
            let mass = breaking.mass_of(c.body)?;
            let [x, y, z] = mass.centroid.map(|x| x as f32);
            let t = c.transform;
            let at = t.translation + t.rotation.rotate_vec(v(x, y, z));
            let there = Transform::new(at, t.rotation, Vec3::ONE);
            (mass.volume > 0.15).then_some((c.chunk, (there, false)))
        })
        .collect()
}

/// The pieces of every cluster that is held or guided.
fn groups(world: &World, breaking: &Destruction, large: &BTreeSet<usize>) -> Vec<Vec<usize>> {
    let mine = breaking.clusters(world);
    let mine = mine.filter(|c| c.anchored || large.contains(&c.chunk));
    let mut out: Vec<_> = mine.map(|c| c.pieces.to_vec()).collect();
    out.sort();
    out
}

#[test]
fn it_comes_apart_in_the_same_way_and_large_parts_stay_together() {
    let asset = wall();
    let ((mut here, mut breaks), (mut there, mut follows)) = (with(&asset), with(&asset));
    let mut heard = [0; 2];
    for step in 0..240 {
        match step {
            10 => breaks.blast(v(-1.0, 2.0, -0.5), 1.5, 5000.0, 6.0),
            90 => breaks.blast(v(1.5, 1.5, -0.5), 1.2, 5000.0, 6.0),
            _ => {}
        }
        here.step(DT).unwrap();
        breaks.update(&mut here, DT).unwrap();
        let places = large(&here, &breaks);
        let guided: BTreeSet<usize> = places.keys().copied().collect();
        let told = Told {
            joints: &breaks.broken_joints(7).unwrap(),
            gone: &breaks.gone_chunks(7).unwrap(),
            guided: &guided,
            old: false,
        };
        follows.follow(&mut there, 7, told).unwrap();
        assert_eq!(follows.breaks().len(), breaks.breaks().len());
        heard[0] += breaks.sounds().len();
        heard[1] += follows.sounds().len();
        follows.guide(&mut there, 7, &places).unwrap();
        there.step(DT).unwrap();
        follows.update(&mut there, DT).unwrap();
        // Its own contacts and weight break nothing.
        assert!(follows.breaks().is_empty());
        assert_eq!(
            groups(&here, &breaks, &guided),
            groups(&there, &follows, &guided)
        );
        let shown = large(&there, &follows);
        for (chunk, (to, _)) in places {
            let (at, _) = shown[&chunk];
            let off = (at.translation - to.translation).length();
            assert!(off < 1e-3, "step {step}: chunk {chunk} is {off} m off");
        }
    }
    assert!(heard[0] >= 2 && heard[0] == heard[1], "{heard:?}");
    assert!(large(&here, &breaks).len() > 2);
}

#[test]
fn whoever_comes_later_finds_no_crumbs_in_the_air() {
    let asset = wall();
    let ((mut here, mut breaks), (mut there, mut follows)) = (with(&asset), with(&asset));
    breaks.blast(v(-1.0, 2.0, -0.5), 1.5, 5000.0, 6.0);
    for _ in 0..120 {
        here.step(DT).unwrap();
        breaks.update(&mut here, DT).unwrap();
    }
    let places = large(&here, &breaks);
    let guided: BTreeSet<usize> = places.keys().copied().collect();
    let loose = breaks.clusters(&here).filter(|c| !c.anchored).count();
    assert!(loose > guided.len() && !guided.is_empty(), "{loose}");
    let told = Told {
        joints: &breaks.broken_joints(7).unwrap(),
        gone: &breaks.gone_chunks(7).unwrap(),
        guided: &guided,
        old: true,
    };
    follows.follow(&mut there, 7, told).unwrap();
    assert!(follows.breaks().is_empty() && follows.sounds().is_empty());
    for part in follows.clusters(&there) {
        assert!(part.anchored || guided.contains(&part.chunk));
    }
    assert_eq!(
        groups(&here, &breaks, &guided),
        groups(&there, &follows, &guided)
    );
}

#[test]
fn what_was_told_about_other_pieces_is_refused() {
    let (mut there, mut follows) = with(&wall());
    let (joints, gone) = (Marks::new(3), follows.gone_chunks(7).unwrap());
    let told = Told {
        joints: &joints,
        gone: &gone,
        guided: &BTreeSet::new(),
        old: false,
    };
    assert!(follows.follow(&mut there, 7, told).is_err());
    assert_eq!(follows.broken_share(7), Some(0.0));
}

#[test]
fn marks_are_what_was_marked() {
    let mut marks = Marks::new(130);
    assert!(marks.is_empty());
    for at in [0, 63, 64, 129] {
        assert!(marks.set(at, true));
    }
    assert!(!marks.set(130, true));
    assert_eq!(marks.iter().collect::<Vec<_>>(), [0, 63, 64, 129]);
    marks.set(64, false);
    assert!(!marks.get(64) && marks.get(129) && !marks.get(500));
}
