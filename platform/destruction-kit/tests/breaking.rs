//! Breaking objects in a physics world, against worked-out answers.

mod common;

use common::*;
use destruction_kit::{
    Anchor, Axis, Breakable, Cause, Destruction, Fractured, Material, Mesh, Pattern, Settings,
};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_physics::{
    BodySpec, BodyType, Config, ContactEvent, Id, Layer, LayerMatrix, Shape, World,
};
use std::sync::Arc;
use threads::Pool;

const DT: f32 = 1.0 / 60.0;
const FIRST: Id = 1 << 48;
const G: f64 = 9.81;

fn world(gravity: f32, threads: usize) -> World {
    World::new(Config {
        gravity: v(0.0, gravity, 0.0),
        pool: Pool::new(threads),
        ..Config::default()
    })
    .unwrap()
}

fn floor(world: &mut World, top: f32) {
    let slab = BodySpec::new(
        Shape::Box(v(100.0, 1.0, 100.0)),
        BodyType::Static,
        v(0.0, top - 0.5, 0.0),
    );
    world.add(1, &slab).unwrap();
}

fn step(world: &mut World, breaking: &mut Destruction, steps: usize) {
    for _ in 0..steps {
        world.step(DT).unwrap();
        breaking.update(world, DT).unwrap();
    }
}

/// A square beam 6 m long, cut into `pieces` across its length, with what
/// holds it at the ends named.
fn beam(pieces: usize, both_ends: bool, material: Material) -> Arc<Breakable> {
    let shape = Fractured::new(
        &Mesh::cuboid(v(6.0, 0.5, 0.5)),
        &Settings {
            levels: vec![Pattern::Slices {
                axis: Axis::X,
                pieces,
                jitter: 0.0,
                seed: 1,
            }],
            ..Settings::default()
        },
    )
    .unwrap();
    let end = |x: f32| (v(x - 0.01, -1.0, -1.0), v(x + 0.01, 1.0, 1.0));
    let mut held = vec![end(-3.0)];
    if both_ends {
        held.push(end(3.0));
    }
    Arc::new(Breakable::new(shape, material, &Anchor::Within(held)))
}

/// The mass of loose and of fixed clusters.
fn masses(world: &World, breaking: &Destruction) -> (Vec<f64>, Vec<f64>) {
    let (mut loose, mut fixed) = (Vec::new(), Vec::new());
    for cluster in breaking.clusters(world) {
        let mass = breaking.mass_of(cluster.body).unwrap().mass;
        if cluster.anchored {
            fixed.push(mass);
        } else {
            loose.push(mass);
        }
    }
    loose.sort_by(f64::total_cmp);
    fixed.sort_by(f64::total_cmp);
    (loose, fixed)
}

fn near(values: &[f64], expected: &[f64]) {
    assert_eq!(values.len(), expected.len(), "{values:?} for {expected:?}");
    for (a, b) in values.iter().zip(expected) {
        assert!((a - b).abs() < 1e-3 * b, "{values:?} for {expected:?}");
    }
}

#[test]
fn a_beam_held_at_one_end_drops_what_is_beyond_a_break() {
    let mut world = world(-9.81, 1);
    let mut breaking = Destruction::new(FIRST);
    // Slices of 0.5 m, 0.125 m³ each: 300 kg.
    let asset = beam(12, false, Material::default());
    breaking
        .add(&mut world, 1, asset, v(0.0, 5.0, 0.0), Quat::IDENTITY)
        .unwrap();
    // Unbroken, it is one body.
    assert_eq!(world.ids().count(), 1);
    near(&masses(&world, &breaking).1, &[3600.0]);
    // A blow at the joint half way along.
    breaking.damage(v(0.0, 5.0, 0.0), 1000.0, Some(0.3));
    step(&mut world, &mut breaking, 1);
    let (loose, fixed) = masses(&world, &breaking);
    near(&fixed, &[1800.0]);
    near(&loose, &[1800.0]);
    assert_eq!(world.ids().count(), 2);
    assert_eq!(breaking.breaks().len(), 1);
    assert_eq!(breaking.breaks()[0].cause, Cause::Script);
    assert!((breaking.breaks()[0].area - 0.25).abs() < 1e-4);
    assert!(breaking.breaks()[0].position.x.abs() < 1e-4);
    assert_eq!(breaking.sounds().len(), 1);
    assert!((breaking.sounds()[0].strength - 1000.0).abs() < 1e-2);
    step(&mut world, &mut breaking, 60);
    let fell = breaking
        .clusters(&world)
        .find(|c| !c.anchored)
        .unwrap()
        .transform
        .translation;
    assert!(fell.y < 1.0, "{fell:?}");
}

#[test]
fn a_beam_held_at_both_ends_stays_up_when_broken_once() {
    let mut world = world(-9.81, 1);
    let mut breaking = Destruction::new(FIRST);
    let asset = beam(12, true, Material::default());
    breaking
        .add(&mut world, 1, asset, v(0.0, 5.0, 0.0), Quat::IDENTITY)
        .unwrap();
    breaking.damage(v(0.0, 5.0, 0.0), 1000.0, Some(0.3));
    step(&mut world, &mut breaking, 30);
    let (loose, fixed) = masses(&world, &breaking);
    near(&fixed, &[1800.0, 1800.0]);
    assert!(loose.is_empty());
    // A second break frees the middle: the two metres between them.
    breaking.damage(v(-2.0, 5.0, 0.0), 1000.0, Some(0.3));
    step(&mut world, &mut breaking, 1);
    let (loose, fixed) = masses(&world, &breaking);
    near(&loose, &[1200.0]);
    near(&fixed, &[600.0, 1800.0]);
}

/// A cantilever's root joint carries the moment of everything beyond it. With
/// four slices of 1.5 m, the three free ones weigh 900 kg each and their
/// centres lie 0.75, 2.25 and 3.75 m out, so the outer fibre of the 0.5 m
/// square root is pulled at 6 M / h³.
#[test]
fn a_cantilever_breaks_at_its_root_when_the_joint_is_too_weak() {
    let moment = 900.0 * G * (0.75 + 2.25 + 3.75);
    let pull = 6.0 * moment / 0.5_f64.powi(3);
    let hold = |tension: f64| {
        let mut world = world(-9.81, 1);
        let mut breaking = Destruction::new(FIRST);
        let asset = beam(
            4,
            false,
            Material {
                tension: tension as f32,
                ..Material::default()
            },
        );
        breaking
            .add(&mut world, 1, asset, v(0.0, 9.0, 0.0), Quat::IDENTITY)
            .unwrap();
        let mut causes = Vec::new();
        let mut places = Vec::new();
        for _ in 0..5 {
            step(&mut world, &mut breaking, 1);
            causes.extend(breaking.breaks().iter().map(|b| b.cause));
            places.extend(breaking.breaks().iter().map(|b| b.position.x));
        }
        (masses(&world, &breaking), causes, places)
    };
    let ((loose, fixed), causes, _) = hold(pull * 1.01);
    assert!(causes.is_empty() && loose.is_empty());
    near(&fixed, &[3600.0]);
    let ((loose, fixed), causes, places) = hold(pull * 0.99);
    assert_eq!(causes, [Cause::Load]);
    assert!((places[0] + 1.5).abs() < 1e-3, "{places:?}");
    near(&fixed, &[900.0]);
    near(&loose, &[2700.0]);
}

#[test]
fn damage_just_under_the_strength_holds_and_just_over_breaks() {
    // One face of 0.25 m² at 600 N·s/m²: 150 N·s.
    let try_with = |blows: &[f32]| {
        let mut world = world(0.0, 1);
        let mut breaking = Destruction::new(FIRST);
        let asset = beam(2, true, Material::default());
        breaking
            .add(&mut world, 1, asset, v(0.0, 0.0, 0.0), Quat::IDENTITY)
            .unwrap();
        for &blow in blows {
            breaking.damage(v(0.0, 0.0, 0.0), blow, None);
            step(&mut world, &mut breaking, 1);
        }
        world.ids().count()
    };
    assert_eq!(try_with(&[150.0 * 0.999]), 1);
    assert_eq!(try_with(&[150.0 * 1.001]), 2);
    // Damage adds up.
    assert_eq!(try_with(&[80.0, 60.0]), 1);
    assert_eq!(try_with(&[80.0, 60.0, 11.0]), 2);
}

/// Deeper cuts can be made stronger: a light blow frees large chunks, a heavy
/// one shatters them.
#[test]
fn light_blows_chip_chunks_off_and_heavy_ones_shatter() {
    let shape = Fractured::new(
        &Mesh::cuboid(v(3.0, 3.0, 0.5)),
        &Settings {
            levels: vec![
                Pattern::Voronoi { pieces: 6, seed: 2 },
                Pattern::Voronoi { pieces: 8, seed: 3 },
            ],
            ..Settings::default()
        },
    )
    .unwrap();
    let whole_pieces = shape.pieces.iter().filter(|p| p.level == 1).count();
    let leaves = shape.leaves().count();
    let asset = Arc::new(Breakable::new(
        shape,
        Material {
            strength: vec![200.0, 1.0e5],
            ..Material::default()
        },
        &Anchor::None,
    ));
    let bodies = |impulse: f32| {
        let mut world = world(0.0, 1);
        let mut breaking = Destruction::new(FIRST);
        breaking
            .add(
                &mut world,
                1,
                asset.clone(),
                v(0.0, 0.0, 0.0),
                Quat::IDENTITY,
            )
            .unwrap();
        breaking.damage(v(0.0, 0.0, 0.0), impulse, Some(20.0));
        step(&mut world, &mut breaking, 1);
        let drawn: usize = breaking.clusters(&world).map(|c| c.pieces.len()).sum();
        (world.ids().count(), drawn)
    };
    let (light, drawn) = bodies(500.0);
    assert_eq!(light, whole_pieces);
    // Each whole chunk is drawn and collided as one piece, not as its parts.
    assert_eq!(drawn, whole_pieces);
    let (heavy, _) = bodies(1.0e6);
    assert_eq!(heavy, leaves);
    assert!(heavy > 3 * light);
}

/// Stones of a semicircular arch, inner radius 3 m and outer 3.5 m.
fn arch(tension: f32) -> Arc<Breakable> {
    let stones: Vec<Mesh> = (0..9)
        .map(|i| {
            let angle = |k: i32| (k as f32 * 20.0).to_radians();
            let point = |r: f32, a: f32| [r * a.cos(), r * a.sin()];
            let outline = [
                point(3.0, angle(i)),
                point(3.5, angle(i)),
                point(3.5, angle(i + 1)),
                point(3.0, angle(i + 1)),
            ];
            prism(&outline, &[[0, 1, 2], [0, 2, 3]], 1.0)
        })
        .collect();
    let shape = Fractured::assemble(&stones, &Settings::default()).unwrap();
    assert_eq!(shape.bonds.len(), 8);
    Arc::new(Breakable::new(
        shape,
        Material {
            tension,
            shear: 5.0e5,
            ..Material::default()
        },
        &Anchor::Pieces(vec![1, 9]),
    ))
}

#[test]
fn an_arch_stands_until_it_loses_its_keystone() {
    let mut world = world(-9.81, 1);
    floor(&mut world, 0.0);
    let mut breaking = Destruction::new(FIRST);
    // Mortar that holds the arch, loaded mostly in compression, but is far too
    // weak to hang half of it from: that would pull at about 600 kPa.
    breaking
        .add(&mut world, 7, arch(3.5e5), v(0.0, 0.0, 0.0), Quat::IDENTITY)
        .unwrap();
    step(&mut world, &mut breaking, 30);
    assert_eq!(breaking.clusters(&world).count(), 1);
    breaking.detach(7, 5).unwrap();
    step(&mut world, &mut breaking, 30);
    let (loose, fixed) = masses(&world, &breaking);
    let stone = std::f64::consts::PI / 18.0 * (3.5 * 3.5 - 3.0 * 3.0);
    // The outlines are chords, a little less than the ring itself.
    let chords = (3.5 * 3.5 - 3.0 * 3.0) / 2.0 * 20.0_f64.to_radians().sin();
    assert!(chords < stone);
    // Only the two springers are still up.
    near(&fixed, &[chords * 2400.0, chords * 2400.0]);
    let fallen: f64 = loose.iter().sum();
    assert!((fallen - 7.0 * chords * 2400.0).abs() < 1.0, "{loose:?}");
}

/// A table of four legs under a top, standing with its feet at y = 0.
fn table(tension: f32) -> Arc<Breakable> {
    let leg = |x: f32, z: f32| moved(Mesh::cuboid(v(0.1, 0.7, 0.1)), v(x, 0.35, z));
    let parts = [
        moved(Mesh::cuboid(v(1.2, 0.1, 0.8)), v(0.0, 0.75, 0.0)),
        leg(-0.55, -0.35),
        leg(0.55, -0.35),
        leg(-0.55, 0.35),
        leg(0.55, 0.35),
    ];
    let shape = Fractured::assemble(
        &parts,
        &Settings {
            density: 600.0,
            ..Settings::default()
        },
    )
    .unwrap();
    assert_eq!(shape.bonds.len(), 4);
    Arc::new(Breakable::new(
        shape,
        Material {
            tension,
            ..Material::default()
        },
        &Anchor::Below(0.01),
    ))
}

#[test]
fn a_table_stands_on_three_legs_but_not_on_two_from_one_side() {
    // The top weighs 565 N. Two legs on one side carry it 0.55 m out: about
    // 930 kPa in each joint.
    let top = 0.096 * 600.0;
    let leg = 0.007 * 600.0;
    let mut world = world(-9.81, 1);
    floor(&mut world, 0.0);
    let mut breaking = Destruction::new(FIRST);
    breaking
        .add(
            &mut world,
            1,
            table(5.0e5),
            v(0.0, 0.0, 0.0),
            Quat::IDENTITY,
        )
        .unwrap();
    step(&mut world, &mut breaking, 10);
    assert_eq!(breaking.clusters(&world).count(), 1);
    // One leg's joint gives: the leg stands on the floor, the top on three.
    breaking.detach(1, 2).unwrap();
    step(&mut world, &mut breaking, 30);
    let (loose, fixed) = masses(&world, &breaking);
    assert!(loose.is_empty(), "{loose:?}");
    near(&fixed, &[leg, top + 3.0 * leg]);
    // The other leg on that side too.
    breaking.detach(1, 4).unwrap();
    step(&mut world, &mut breaking, 30);
    let (loose, fixed) = masses(&world, &breaking);
    near(&fixed, &[leg, leg, leg, leg]);
    near(&loose, &[top]);
}

/// Total momentum, and angular momentum about the world's origin.
fn momentum(world: &World, breaking: &Destruction) -> ([f64; 3], [f64; 3]) {
    let (mut p, mut l) = ([0.0; 3], [0.0; 3]);
    for cluster in breaking.clusters(world) {
        let mass = breaking.mass_of(cluster.body).unwrap();
        let state = world.body(cluster.body).unwrap();
        let t = state.transform;
        let turned = |a: [f64; 3]| {
            let r = t
                .rotation
                .rotate_vec(v(a[0] as f32, a[1] as f32, a[2] as f32));
            [f64::from(r.x), f64::from(r.y), f64::from(r.z)]
        };
        let back = |a: [f64; 3]| {
            let r = t
                .rotation
                .conjugate()
                .rotate_vec(v(a[0] as f32, a[1] as f32, a[2] as f32));
            [f64::from(r.x), f64::from(r.y), f64::from(r.z)]
        };
        let origin = t.translation.to_array().map(f64::from);
        let centre = turned(mass.centroid);
        let x: [f64; 3] = std::array::from_fn(|i| origin[i] + centre[i]);
        let v = state.velocity.to_array().map(f64::from);
        let w = state.angular_velocity.to_array().map(f64::from);
        let local = back(w);
        let spin = turned(std::array::from_fn(|i| {
            (0..3)
                .map(|j| mass.inertia_about_centroid[i][j] * local[j])
                .sum()
        }));
        let orbit = [
            x[1] * v[2] - x[2] * v[1],
            x[2] * v[0] - x[0] * v[2],
            x[0] * v[1] - x[1] * v[0],
        ];
        for i in 0..3 {
            p[i] += mass.mass * v[i];
            l[i] += mass.mass * orbit[i] + spin[i];
        }
    }
    (p, l)
}

#[test]
fn breaking_keeps_momentum_and_angular_momentum() {
    let mut world = world(0.0, 1);
    let mut breaking = Destruction::new(FIRST);
    let shape = Fractured::new(
        &ell(),
        &Settings {
            levels: vec![Pattern::Voronoi {
                pieces: 30,
                seed: 5,
            }],
            ..Settings::default()
        },
    )
    .unwrap();
    let asset = Arc::new(Breakable::new(shape, Material::default(), &Anchor::None));
    let turn = Quat::from_axis_angle(v(0.6, 0.8, 0.0), 0.7);
    breaking
        .add(&mut world, 1, asset, v(2.0, 1.0, -3.0), turn)
        .unwrap();
    world.set_velocity(FIRST, v(3.0, -1.0, 2.0)).unwrap();
    world
        .set_angular_velocity(FIRST, v(1.0, 2.0, -1.5))
        .unwrap();
    step(&mut world, &mut breaking, 10);
    let (p, l) = momentum(&world, &breaking);
    assert!(p[0].abs() > 1000.0 && l[1].abs() > 1000.0);
    breaking.damage(v(2.0, 1.0, -3.0), 1.0e6, Some(100.0));
    breaking.update(&mut world, DT).unwrap();
    assert!(breaking.clusters(&world).count() >= 25);
    let (after_p, after_l) = momentum(&world, &breaking);
    let size = |a: [f64; 3]| (a[0] * a[0] + a[1] * a[1] + a[2] * a[2]).sqrt();
    for i in 0..3 {
        assert!(
            (p[i] - after_p[i]).abs() < 1e-4 * size(p),
            "{p:?} {after_p:?}"
        );
        assert!(
            (l[i] - after_l[i]).abs() < 1e-4 * size(l),
            "{l:?} {after_l:?}"
        );
    }
    // Flying apart or not, nothing outside pushes: momentum stays.
    step(&mut world, &mut breaking, 30);
    let (later, _) = momentum(&world, &breaking);
    for i in 0..3 {
        assert!((p[i] - later[i]).abs() < 1e-3 * size(p), "{p:?} {later:?}");
    }
}

#[test]
fn a_thrown_ball_breaks_a_wall_and_a_blast_throws_it() {
    let wall = Fractured::new(
        &Mesh::cuboid(v(4.0, 2.0, 0.3)),
        &Settings {
            levels: vec![Pattern::Bricks {
                along: Axis::X,
                up: Axis::Y,
                size: v(0.5, 0.25, 0.3),
            }],
            ..Settings::default()
        },
    )
    .unwrap();
    let asset = Arc::new(Breakable::new(
        wall,
        Material::default(),
        &Anchor::Below(-0.99),
    ));
    let mut world = world(-9.81, 1);
    floor(&mut world, 0.0);
    let mut breaking = Destruction::new(FIRST);
    breaking
        .add(
            &mut world,
            1,
            asset.clone(),
            v(0.0, 1.0, 0.0),
            Quat::IDENTITY,
        )
        .unwrap();
    let mut ball = BodySpec::new(
        Shape::Sphere { radius: 0.2 },
        BodyType::Dynamic { mass: 40.0 },
        v(0.0, 1.2, -2.0),
    );
    ball.velocity = v(0.0, 0.0, 12.0);
    ball.continuous = true;
    world.add(2, &ball).unwrap();
    let mut causes = Vec::new();
    for _ in 0..90 {
        step(&mut world, &mut breaking, 1);
        causes.extend(breaking.breaks().iter().map(|b| b.cause));
    }
    assert!(causes.contains(&Cause::Impact), "{causes:?}");
    assert!(breaking.clusters(&world).count() > 1);

    breaking.blast(v(1.0, 0.8, -0.4), 1.5, 3000.0, 8.0);
    step(&mut world, &mut breaking, 1);
    assert!(breaking.breaks().iter().any(|b| b.cause == Cause::Blast));
    assert!(breaking.sounds()[0].area > 0.1);
    let fastest = breaking
        .clusters(&world)
        .filter(|c| !c.anchored)
        .map(|c| {
            let speed = world.velocity(c.body).unwrap();
            (speed.x * speed.x + speed.y * speed.y + speed.z * speed.z).sqrt()
        })
        .fold(0.0, f32::max);
    assert!(fastest > 2.0 && fastest < 40.0, "{fastest}");
}

/// Pieces of a hollow box are concave. Their collision shapes must not fill
/// the hollow, or they would burst apart when freed.
#[test]
fn a_hollow_box_broken_on_the_floor_settles_without_bursting() {
    let shape = Fractured::new(
        &hollow_box(),
        &Settings {
            levels: vec![Pattern::Voronoi {
                pieces: 24,
                seed: 4,
            }],
            ..Settings::default()
        },
    )
    .unwrap();
    let asset = Arc::new(Breakable::new(shape, Material::default(), &Anchor::None));
    let mut world = world(-9.81, 1);
    floor(&mut world, 0.0);
    let mut breaking = Destruction::new(FIRST);
    breaking
        .add(&mut world, 1, asset, v(0.0, 1.001, 0.0), Quat::IDENTITY)
        .unwrap();
    step(&mut world, &mut breaking, 30);
    breaking.damage(v(0.0, 1.0, 0.0), 1.0e6, Some(100.0));
    let mut fastest = 0.0_f32;
    for _ in 0..240 {
        step(&mut world, &mut breaking, 1);
        for c in breaking.clusters(&world) {
            let speed = world.velocity(c.body).unwrap();
            fastest =
                fastest.max((speed.x * speed.x + speed.y * speed.y + speed.z * speed.z).sqrt());
        }
    }
    // A free fall of two metres reaches 6 m/s.
    assert!(fastest < 8.0, "{fastest}");
    for c in breaking.clusters(&world) {
        assert!(c.transform.translation.y > -2.5);
    }
}

#[test]
fn debris_is_capped_aged_out_and_dropped_when_far() {
    let shape = Fractured::new(
        &Mesh::cuboid(v(2.0, 2.0, 2.0)),
        &Settings {
            levels: vec![Pattern::Voronoi {
                pieces: 100,
                seed: 4,
            }],
            ..Settings::default()
        },
    )
    .unwrap();
    let asset = Arc::new(Breakable::new(shape, Material::default(), &Anchor::None));
    let shattered = |limits: &dyn Fn(&mut Destruction)| {
        let mut world = world(0.0, 1);
        let mut breaking = Destruction::new(FIRST);
        limits(&mut breaking);
        breaking
            .add(
                &mut world,
                1,
                asset.clone(),
                v(0.0, 0.0, 0.0),
                Quat::IDENTITY,
            )
            .unwrap();
        breaking.damage(v(0.0, 0.0, 0.0), 1.0e7, Some(100.0));
        step(&mut world, &mut breaking, 1);
        (world, breaking)
    };
    let (world_a, breaking_a) = shattered(&|b| b.limits.max_loose = 30);
    assert_eq!(world_a.ids().count(), 30);
    // The largest are the ones kept.
    let smallest = breaking_a
        .clusters(&world_a)
        .map(|c| breaking_a.mass_of(c.body).unwrap().volume)
        .fold(f64::INFINITY, f64::min);
    assert!(breaking_a.removed().len() >= 60 && smallest > 0.0);
    let kept: f64 = breaking_a
        .clusters(&world_a)
        .map(|c| breaking_a.mass_of(c.body).unwrap().volume)
        .sum();
    assert!(kept > 0.3 * 8.0, "{kept}");

    let (mut world_b, mut breaking_b) = shattered(&|b| {
        b.limits.lifetime = 1.0;
        b.limits.fade = 0.5;
        b.limits.debris_share = 1.0;
    });
    let start = world_b.ids().count();
    step(&mut world_b, &mut breaking_b, 75);
    // Past their life and half way through fading.
    assert_eq!(world_b.ids().count(), start);
    assert!(
        breaking_b
            .clusters(&world_b)
            .all(|c| c.opacity < 0.9 && c.opacity > 0.1)
    );
    step(&mut world_b, &mut breaking_b, 30);
    assert_eq!(world_b.ids().count(), 0);

    let (mut world_c, mut breaking_c) = shattered(&|b| {
        b.limits.distance = 10.0;
        b.limits.debris_share = 1.0;
        b.limits.fade = 0.1;
    });
    breaking_c.set_viewer(Some(v(0.0, 0.0, 50.0)));
    step(&mut world_c, &mut breaking_c, 10);
    assert_eq!(world_c.ids().count(), 0);
}

#[test]
fn the_same_blows_break_the_same_way_on_any_number_of_threads() {
    let shape = Fractured::new(
        &Mesh::cuboid(v(6.0, 3.0, 0.4)),
        &Settings {
            levels: vec![
                Pattern::Voronoi {
                    pieces: 40,
                    seed: 7,
                },
                Pattern::Voronoi { pieces: 6, seed: 8 },
            ],
            ..Settings::default()
        },
    )
    .unwrap();
    let asset = Arc::new(Breakable::new(
        shape,
        Material {
            tension: 3.0e5,
            ..Material::default()
        },
        &Anchor::Below(-1.45),
    ));
    let run = |threads| {
        let mut world = world(-9.81, threads);
        floor(&mut world, 0.0);
        let mut breaking = Destruction::new(FIRST);
        breaking
            .add(
                &mut world,
                1,
                asset.clone(),
                v(0.0, 1.5, 0.0),
                Quat::IDENTITY,
            )
            .unwrap();
        let mut events = Vec::new();
        for n in 0..150 {
            if n == 5 {
                breaking.blast(v(-1.0, 1.0, -0.5), 1.5, 5000.0, 6.0);
            }
            if n == 60 {
                breaking.blast(v(1.5, 2.0, 0.5), 1.0, 8000.0, 6.0);
            }
            step(&mut world, &mut breaking, 1);
            events.extend_from_slice(breaking.breaks());
        }
        assert!(breaking.clusters(&world).count() > 10);
        (world.state_hash(), events)
    };
    let one = run(1);
    assert_eq!(run(1), one);
    for threads in [2, 4] {
        assert_eq!(run(threads), one, "{threads} threads");
    }
}

#[test]
fn faded_debris_leaves_a_few_at_a_time() {
    // Two hundred loose pieces that all come of age in the same update.
    let shape = Fractured::new(
        &Mesh::cuboid(v(2.0, 2.0, 0.4)),
        &Settings {
            levels: vec![Pattern::Voronoi {
                pieces: 200,
                seed: 5,
            }],
            ..Settings::default()
        },
    )
    .unwrap();
    let asset = Arc::new(Breakable::new(shape, Material::default(), &Anchor::None));
    let mut world = world(0.0, 1);
    let mut breaking = Destruction::new(FIRST);
    breaking.limits.debris_share = 1.0;
    breaking.limits.small_size = 0.0;
    breaking.limits.lifetime = 0.5;
    breaking.limits.fade = 0.1;
    breaking
        .add(&mut world, 1, asset, v(0.0, 3.0, 0.0), Quat::IDENTITY)
        .unwrap();
    breaking.blast(v(0.0, 3.0, -0.5), 4.0, 1.0e9, 2.0);
    step(&mut world, &mut breaking, 1);
    let mut left = breaking.clusters(&world).count();
    assert!(left > 180, "{left}");
    let (mut most, mut updates) = (0, 0);
    for _ in 0..90 {
        step(&mut world, &mut breaking, 1);
        let now = breaking.clusters(&world).count();
        most = most.max(left - now);
        updates += usize::from(now < left);
        assert!(breaking.clusters(&world).all(|c| c.opacity >= 0.0));
        left = now;
    }
    assert_eq!(left, 0);
    assert!(most <= 64 && updates >= 3, "{most} at once, {updates}");
}

#[test]
fn a_standing_wall_and_its_rubble_come_out_the_same_on_one_thread_and_four() {
    // Chips and an undercut in a wall that loses its parts to them, with load
    // checks spread over many updates and rubble that lands on itself.
    let shape = Fractured::new(
        &Mesh::cuboid(v(4.0, 2.0, 0.4)),
        &Settings {
            levels: vec![Pattern::Voronoi {
                pieces: 300,
                seed: 3,
            }],
            ..Settings::default()
        },
    )
    .unwrap();
    let asset = Arc::new(Breakable::new(
        shape,
        Material {
            tension: 3.0e5,
            shear: 6.0e5,
            ..Material::default()
        },
        &Anchor::Below(-0.99),
    ));
    let run = |threads| {
        let mut world = world(-9.81, threads);
        floor(&mut world, 0.0);
        let mut breaking = Destruction::new(FIRST);
        breaking.limits.load_work = 4000;
        breaking
            .add(
                &mut world,
                1,
                asset.clone(),
                v(0.0, 1.0, 0.0),
                Quat::IDENTITY,
            )
            .unwrap();
        let mut events = Vec::new();
        let mut spread = 0;
        for n in 0..180 {
            if n == 20 {
                breaking.damage(v(0.0, 1.0, 0.2), 2000.0, Some(0.6));
            }
            if n == 50 {
                for i in 0..7 {
                    let at = v(-1.5 + 0.5 * i as f32, 0.35, 0.0);
                    breaking.damage(at, 2.0e4, Some(0.45));
                }
            }
            step(&mut world, &mut breaking, 1);
            events.extend_from_slice(breaking.breaks());
            spread += usize::from(breaking.checking() > 0);
        }
        assert!(spread > 10, "{spread}");
        assert!(breaking.clusters(&world).count() > 30);
        assert!(breaking.clusters(&world).any(|c| c.anchored));
        let saved = breaking.save(&world, 1).unwrap();
        (world.state_hash(), events, saved)
    };
    let one = run(1);
    assert!(run(1) == one, "two runs on one thread differ");
    let four = run(4);
    assert!(four == one, "one thread and four differ");
    assert!(run(4) == four, "two runs on four threads differ");
}

#[test]
fn debris_on_its_own_layer_meets_the_ground_but_not_itself() {
    let mut layers = LayerMatrix::default();
    layers.set(Layer(1), Layer(1), false);
    let mut world = World::new(Config {
        layers,
        ..Config::default()
    })
    .unwrap();
    let ground = BodySpec::new(
        Shape::Box(v(40.0, 1.0, 40.0)),
        BodyType::Static,
        v(0.0, -0.5, 0.0),
    );
    world.add(1, &ground).unwrap();
    let shape = Fractured::new(
        &Mesh::cuboid(v(2.0, 2.0, 0.4)),
        &Settings {
            levels: vec![Pattern::Voronoi {
                pieces: 80,
                seed: 3,
            }],
            ..Settings::default()
        },
    )
    .unwrap();
    let asset = Arc::new(Breakable::new(shape, Material::default(), &Anchor::None));
    let mut breaking = Destruction::new(100);
    breaking.limits.debris_share = 1.0;
    breaking.limits.lifetime = f32::INFINITY;
    breaking.limits.debris_layer = Some(Layer(1));
    breaking
        .add(&mut world, 7, asset, v(0.0, 1.0, 0.0), Quat::IDENTITY)
        .unwrap();
    breaking.blast(v(0.0, 1.0, 0.0), 3.0, 1.0e7, 2.0);
    let mut on_ground = 0;
    for step in 0..240 {
        world.step(1.0 / 60.0).unwrap();
        breaking.update(&mut world, 1.0 / 60.0).unwrap();
        for event in world.events() {
            if let ContactEvent::Begin { a, b, .. } = *event {
                let pieces =
                    breaking.object_of(a).is_some() as u8 + breaking.object_of(b).is_some() as u8;
                // The whole wall may touch nothing else either, before it breaks.
                assert!(pieces < 2, "step {step}: debris {a} met debris {b}");
                on_ground += usize::from(a == 1 || b == 1);
            }
        }
    }
    assert!(on_ground >= 60, "{on_ground}");
    for cluster in breaking.clusters(&world) {
        let mass = breaking.mass_of(cluster.body).unwrap();
        let c = mass.centroid.map(|c| c as f32);
        let turned = cluster.transform.rotation.rotate_vec(v(c[0], c[1], c[2]));
        let height = cluster.transform.translation.y + turned.y;
        assert!(height > -0.05, "{height}");
    }
}

/// A load check too long for one update is carried over to the next ones and
/// ends in the same break.
#[test]
fn a_load_check_spread_over_updates_breaks_the_same_joint() {
    // A cantilever of 60 slices, just too weak to carry itself.
    let moment: f64 = (1..60).map(|i| 60.0 * G * (f64::from(i) - 0.5) * 0.1).sum();
    let asset = beam(
        60,
        false,
        Material {
            tension: (0.99 * 6.0 * moment / 0.5_f64.powi(3)) as f32,
            ..Material::default()
        },
    );
    let hold = |load_work: usize, threads: usize| {
        let mut world = world(-9.81, threads);
        let mut breaking = Destruction::new(FIRST);
        breaking.limits.load_work = load_work;
        breaking
            .add(
                &mut world,
                1,
                asset.clone(),
                v(0.0, 9.0, 0.0),
                Quat::IDENTITY,
            )
            .unwrap();
        for update in 1..2000 {
            step(&mut world, &mut breaking, 1);
            if let Some(first) = breaking.breaks().first() {
                assert_eq!(first.cause, Cause::Load);
                let found: Vec<_> = breaking.breaks().to_vec();
                return (update, found, masses(&world, &breaking));
            }
        }
        panic!("it never broke");
    };
    let (at_once, broke, left) = hold(usize::MAX, 1);
    assert_eq!(at_once, 1);
    assert!((broke[0].position.x + 2.9).abs() < 1e-3, "{broke:?}");
    let (later, broke_later, left_later) = hold(1000, 1);
    assert!(later > 3, "{later}");
    assert_eq!(broke_later, broke);
    assert_eq!(left_later, left);
    for threads in [2, 4] {
        assert_eq!(hold(1000, threads), (later, broke.clone(), left.clone()));
    }
}

/// A blow while a load check is under way starts it again on what is left.
#[test]
fn a_blow_during_a_load_check_starts_it_again() {
    let mut world = world(-9.81, 1);
    let mut breaking = Destruction::new(FIRST);
    breaking.limits.load_work = 200;
    // Strong enough never to give way, but not beyond checking.
    let strong = Material {
        tension: 1.0e9,
        shear: 1.0e9,
        ..Material::default()
    };
    breaking
        .add(
            &mut world,
            1,
            beam(60, true, strong),
            v(0.0, 9.0, 0.0),
            Quat::IDENTITY,
        )
        .unwrap();
    step(&mut world, &mut breaking, 2);
    assert_eq!(breaking.checking(), 1);
    breaking.damage(v(0.0, 9.0, 0.0), 1000.0, Some(0.06));
    step(&mut world, &mut breaking, 600);
    assert_eq!(breaking.checking(), 0);
    let (loose, fixed) = masses(&world, &breaking);
    assert!(loose.is_empty(), "{loose:?}");
    near(&fixed, &[1800.0, 1800.0]);
    breaking.remove(&mut world, 1).unwrap();
    step(&mut world, &mut breaking, 2);
    assert_eq!(world.ids().count(), 0);
}

/// A wall of 0.6 m³ in 300 pieces, each about as big as a 13 cm cube.
fn gravel_wall() -> Arc<Breakable> {
    let shape = Fractured::new(
        &Mesh::cuboid(v(2.0, 1.5, 0.2)),
        &Settings {
            levels: vec![Pattern::Voronoi {
                pieces: 300,
                seed: 5,
            }],
            ..Settings::default()
        },
    )
    .unwrap();
    Arc::new(Breakable::new(shape, Material::default(), &Anchor::None))
}

#[test]
fn a_pile_of_small_debris_falls_asleep() {
    let mut world = world(-9.81, 1);
    floor(&mut world, 0.0);
    let mut breaking = Destruction::new(FIRST);
    breaking.limits.small_lifetime = f32::INFINITY;
    breaking.limits.lifetime = f32::INFINITY;
    breaking
        .add(
            &mut world,
            1,
            gravel_wall(),
            v(0.0, 0.75, 0.0),
            Quat::IDENTITY,
        )
        .unwrap();
    step(&mut world, &mut breaking, 1);
    breaking.blast(v(0.0, 0.75, 0.0), 3.0, 1.0e8, 2.0);
    step(&mut world, &mut breaking, 600);
    let awake = breaking
        .clusters(&world)
        .filter(|c| !world.body(c.body).unwrap().sleeping)
        .count();
    assert_eq!(breaking.clusters(&world).count(), 300);
    assert_eq!(awake, 0);
}

#[test]
fn small_debris_goes_by_its_own_age_and_whole_objects_stay() {
    let left = |small_size: f32, broken: bool| {
        let mut world = world(0.0, 1);
        let mut breaking = Destruction::new(FIRST);
        breaking.limits.small_size = small_size;
        breaking.limits.small_lifetime = 1.0;
        breaking.limits.lifetime = f32::INFINITY;
        breaking.limits.fade = 0.1;
        breaking
            .add(
                &mut world,
                1,
                gravel_wall(),
                v(0.0, 0.0, 0.0),
                Quat::IDENTITY,
            )
            .unwrap();
        if broken {
            breaking.blast(v(0.0, 0.0, 0.0), 3.0, 1.0e8, 2.0);
        }
        step(&mut world, &mut breaking, 90);
        world.ids().count()
    };
    assert_eq!(left(0.25, true), 0);
    assert_eq!(left(0.0, true), 300);
    // Pieces are 13 cm: under 25 cm they are small, under 5 cm they are not.
    assert_eq!(left(0.05, true), 300);
    // Unbroken, it is no debris whatever its size.
    assert_eq!(left(10.0, false), 1);
}

/// The blocks left on the rim of a hole weigh far more than a bond can take in
/// one step, but they are not striking it.
#[test]
fn what_rests_on_a_chip_does_not_count_as_blows() {
    let shape = Fractured::new(
        &Mesh::cuboid(v(4.0, 2.0, 0.4)),
        &Settings {
            levels: vec![Pattern::Voronoi {
                pieces: 300,
                seed: 1,
            }],
            ..Settings::default()
        },
    )
    .unwrap();
    let asset = Arc::new(Breakable::new(
        shape,
        Material::default(),
        &Anchor::Below(-0.99),
    ));
    let mut world = world(-9.81, 1);
    floor(&mut world, 0.0);
    let mut breaking = Destruction::new(FIRST);
    breaking
        .add(&mut world, 1, asset, v(0.0, 1.0, 0.0), Quat::IDENTITY)
        .unwrap();
    step(&mut world, &mut breaking, 30);
    breaking.damage(v(0.0, 1.0, 0.2), 2000.0, Some(0.6));
    step(&mut world, &mut breaking, 1);
    let chipped = breaking.breaks().len();
    assert!(chipped > 0);
    // Gravity alone gets nothing to half a metre a second in three steps.
    for _ in 0..3 {
        step(&mut world, &mut breaking, 1);
        assert_eq!(breaking.breaks(), []);
    }
    step(&mut world, &mut breaking, 120);
    let (loose, fixed) = masses(&world, &breaking);
    let standing: f64 = fixed.iter().sum();
    assert!(
        standing > 0.5 * 7680.0,
        "{standing} kg standing, {} loose bodies",
        loose.len()
    );
}

/// A blast presses on faces: the shards of a wall go the way the wall looks, also those that lie far to
/// the side. Thrown straight away from the blast they pressed against each other along the wall and stuck.
#[test]
fn a_blast_drives_the_shards_of_a_wall_out_of_it_and_not_along_it() {
    for start in 0..12 {
        let shape = Fractured::new(
            &Mesh::cuboid(v(4.0, 3.0, 0.2)),
            &Settings {
                levels: vec![Pattern::Voronoi {
                    pieces: 40,
                    seed: start,
                }],
                ..Settings::default()
            },
        )
        .unwrap();
        let wall = Breakable::new(shape, Material::default(), &Anchor::None);
        let mut world = world(0.0, 1);
        let mut breaking = Destruction::new(FIRST);
        // The wall looks to a different side each time.
        let turn = Quat::from_axis_angle(Vec3::Y, 0.4 * start as f32);
        let out = turn.rotate_vec(Vec3::Z);
        breaking
            .add(&mut world, 1, Arc::new(wall), Vec3::ZERO, turn)
            .unwrap();
        let blast = out * -0.5;
        breaking.blast(blast, 2.0, 1.0e6, 8.0);
        breaking.update(&mut world, DT).unwrap();
        // How far something goes along the wall for each metre out of it.
        let slope = |way: Vec3| (way - out * way.dot(out)).length() / way.dot(out);
        let (mut aside, mut thrown) = (0.0, 0.0);
        for cluster in breaking.clusters(&world) {
            let state = world.body(cluster.body).unwrap();
            let middle = breaking.mass_of(cluster.body).unwrap().centroid;
            let middle = Vec3::from_array(middle.map(|x| x as f32));
            let from = state.transform.rotation.rotate_vec(middle) + state.transform.translation;
            if state.velocity.length() > 0.5 && slope(from - blast) > 1.0 {
                thrown += 1.0;
                aside += slope(state.velocity) / slope(from - blast);
            }
        }
        assert!(thrown > 8.0, "start {start}: {thrown}");
        // One when they go straight away from the blast. These are half a metre wide and 0.2 m thick.
        let aside = aside / thrown;
        assert!(aside < 0.6, "start {start}: {aside}");
    }
}
