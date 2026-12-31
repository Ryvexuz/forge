//! Meshes and ground in the whole engine: that they carry, and that nobody trips over an edge that is
//! not there.

use std::sync::Arc;

use crate::common::*;
use bodies::body::{BodyId, Kind};
use bodies::collider::Material;
use bodies::events::Event;
use bodies::hull::Hull;
use bodies::math::{Pose, Quat, Vec3, quat_from_axis_angle};
use bodies::round::Round;
use bodies::shape::{Capsule, Shape};
use bodies::surface::{Height, Mesh};
use bodies::tuning::{MOST_MANIFOLDS, SURFACE_REST};
use bodies::world::{NewBody, NewCollider, World};
use threads::Pool;

const SLIDES: Material = Material {
    friction: 0.0,
    bounce: 0.0,
    rolling: 0.0,
    belt: Vec3::ZERO,
};

/// A strip along x with corners at `along`, eight metres wide in cells of one metre if there are as
/// many corners as that, each cut along a random diagonal.
fn strip(along: &[f32], height: impl Fn(f32) -> f32) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let mut dice = Dice(7);
    let (row, wide) = (
        along.len() as u32,
        if along.len() < 9 { 1 } else { WIDE as u32 },
    );
    let vertices = (0..row * (wide + 1)).map(|i| {
        let x = along[(i % row) as usize];
        v(
            x,
            height(x),
            (i / row) as f32 * (WIDE as f32 / wide as f32) - 0.5 * WIDE as f32,
        )
    });
    let mut triangles = Vec::new();
    for i in 0..(row - 1) * wide {
        let a = i / (row - 1) * row + i % (row - 1);
        let (b, c, d) = (a + 1, a + row, a + row + 1);
        if dice.below(2) == 0 {
            triangles.extend([[a, c, b], [d, b, c]]);
        } else {
            triangles.extend([[a, c, d], [a, d, b]]);
        }
    }
    (vertices.collect(), triangles)
}

fn mesh(vertices: &[Vec3], triangles: &[[u32; 3]]) -> Shape {
    let mesh = Arc::new(Mesh::new(vertices, triangles).expect("a mesh"));
    let scale = Vec3::ONE;
    Shape::Mesh { mesh, scale }
}

fn stand(world: &mut World, shape: Shape, pose: Pose) -> BodyId {
    let below = NewBody {
        pose,
        ..NewBody::default()
    };
    let body = world.add_body(&below).expect("a body");
    let collider = NewCollider {
        material: SLIDES,
        ..NewCollider::new(shape)
    };
    world.add_collider(body, &collider).expect("a collider");
    body
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Ground {
    /// As few triangles as it can be made of: what all others should feel like.
    Plain,
    Mesh,
    /// Each pair of cells is a body of its own.
    Tiles,
    Heights,
    HeightTiles,
    /// Boxes with their tops at zero, for flat ground.
    Boxes,
    /// Every other one a mesh.
    Mixed,
}

const LONG: usize = 100;
const WIDE: usize = 8;

/// Ground from x = -4 to 96 that changes its slope at `bend` by `slope`.
#[derive(Debug, Clone, Copy)]
struct Bent {
    bend: f32,
    slope: f32,
}

const FLAT: Bent = Bent {
    bend: 10.0,
    slope: 0.0,
};

impl Bent {
    fn height(&self, x: f32) -> f32 {
        (x - self.bend).max(0.0) * self.slope
    }
}

fn lay(world: &mut World, ground: Ground, bent: Bent) {
    let height = |x: f32| bent.height(x);
    let (centre, end) = (0.5 * LONG as f32 - 4.0, LONG as f32 - 4.0);
    let fine: Vec<f32> = (0..=LONG).map(|x| x as f32 - 4.0).collect();
    match ground {
        Ground::Plain => {
            let (vertices, triangles) = strip(&[-4.0, bent.bend, end], height);
            stand(world, mesh(&vertices, &triangles), at(0.0, 0.0, 0.0));
        }
        Ground::Mesh => {
            let (vertices, triangles) = strip(&fine, height);
            stand(world, mesh(&vertices, &triangles), at(0.0, 0.0, 0.0));
        }
        Ground::Tiles => {
            let (vertices, triangles) = strip(&fine, height);
            for two in triangles.chunks(4) {
                stand(world, mesh(&vertices, two), at(0.0, 0.0, 0.0));
            }
        }
        Ground::Heights => {
            let heights: Vec<f32> = (0..=WIDE)
                .flat_map(|_| fine.iter().map(|&x| height(x)))
                .collect();
            let size = v(LONG as f32, 1.0, WIDE as f32);
            let ground = Height::new(&heights, LONG + 1, size).expect("ground");
            stand(world, Shape::Height(Arc::new(ground)), at(centre, 0.0, 0.0));
        }
        Ground::HeightTiles => {
            for x in 0..LONG / 4 {
                let middle = 4.0 * x as f32 - 2.0;
                let heights: Vec<f32> = (0..25)
                    .map(|i| height(middle - 2.0 + (i % 5) as f32))
                    .collect();
                let tile = Height::new(&heights, 5, v(4.0, 1.0, 4.0)).expect("ground");
                let tile = Arc::new(tile);
                for z in [-2.0, 2.0] {
                    stand(world, Shape::Height(tile.clone()), at(middle, 0.0, z));
                }
            }
        }
        Ground::Boxes | Ground::Mixed => {
            for x in 0..LONG / 2 {
                let middle = 2.0 * x as f32 - 3.0;
                if ground == Ground::Mixed && x % 2 == 1 {
                    let (vertices, triangles) = strip(&[middle - 1.0, middle + 1.0], height);
                    stand(world, mesh(&vertices, &triangles), at(0.0, 0.0, 0.0));
                    continue;
                }
                for z in [-3.0, -1.0, 1.0, 3.0] {
                    stand(world, cube(v(1.0, 0.5, 1.0)), at(middle, -0.5, z));
                }
            }
        }
    }
}

fn bodies() -> Vec<(&'static str, Shape, f32)> {
    let lies = Shape::Capsule(Capsule {
        a: v(-0.5, 0.0, 0.1),
        b: v(0.5, 0.0, -0.1),
        radius: 0.25,
    });
    let cylinder = Hull::cylinder(0.4, 0.3, 20).expect("a cylinder");
    vec![
        ("box", cube(v(0.5, 0.4, 0.35)), 0.4),
        ("plank", cube(v(1.2, 0.02, 0.1)), 0.02),
        ("ball", ball(0.3), 0.3),
        ("capsule", lies, 0.25),
        ("cylinder", Shape::Hull(Arc::new(cylinder)), 0.3),
    ]
}

/// Where a body was in each step, and how it moved and turned.
fn slide(
    ground: Ground,
    bent: Bent,
    body: &Shape,
    high: f32,
    speed: f32,
    from: f32,
) -> Vec<(Pose, Vec3, Vec3)> {
    let rest = if ground == Ground::Boxes {
        0.0
    } else {
        SURFACE_REST
    };
    let mut world = world();
    lay(&mut world, ground, bent);
    let mut new = dynamic(Pose::new(v(from, high + rest, 0.13), Quat::IDENTITY));
    new.pose.turn = quat_from_axis_angle(Vec3::Y, 0.3);
    new.velocity = v(speed, 0.0, 0.0);
    let id = world.add_body(&new).expect("a body");
    let collider = NewCollider {
        material: SLIDES,
        ..NewCollider::new(body.clone())
    };
    world.add_collider(id, &collider).expect("a collider");
    let mut way = Vec::new();
    for _ in 0..120 {
        world.step(DT).expect("a step");
        let body = world.body(id).expect("it is there");
        way.push((body.pose, body.velocity, body.spin));
    }
    world.check();
    way
}

/// Without friction a body on flat ground just goes on. That must not depend on what the ground is
/// made of.
#[test]
fn sliding_over_seams_is_like_sliding_over_a_plane() {
    let mut bad = Vec::new();
    for (name, body, high) in bodies() {
        for speed in [1.0, 10.0, 40.0] {
            for ground in [
                Ground::Plain,
                Ground::Mesh,
                Ground::Tiles,
                Ground::Heights,
                Ground::HeightTiles,
                Ground::Boxes,
                Ground::Mixed,
            ] {
                let rest = if ground == Ground::Boxes {
                    0.0
                } else {
                    SURFACE_REST
                };
                let way = slide(ground, FLAT, &body, high, speed, 0.0);
                let mut worst = [0f32; 4];
                for (i, (pose, velocity, spin)) in way.iter().enumerate() {
                    let ahead = speed * DT * (i + 1) as f32;
                    let off = [
                        // Centimetres it is too high or too low, and how far it has left its way.
                        100.0 * (pose.at.y - high - rest).abs(),
                        100.0 * (pose.at.z - 0.13).abs().max((pose.at.x - ahead).abs()),
                        (*velocity - v(speed, 0.0, 0.0)).length(),
                        spin.length(),
                    ];
                    for (worst, off) in worst.iter_mut().zip(off) {
                        *worst = worst.max(off);
                    }
                }
                let line = format!("{name:9}{speed:5}{:>14} {worst:.4?}", format!("{ground:?}"));
                println!("{line}");
                // Things rest 5 mm higher on a mesh than on a box, so there they go down small steps.
                let most = match ground {
                    Ground::Mixed => [0.8, 1.5, 0.2, 0.8],
                    _ => [0.1, 0.1, 0.02, 0.02],
                };
                if worst.iter().zip(most).any(|(worst, most)| *worst > most) {
                    bad.push(line);
                }
            }
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// Nobody sees whether a cup stands on a table of triangles or on a box.
#[test]
fn things_lie_as_low_on_triangles_as_on_a_box() {
    for (name, body, high) in bodies() {
        for ground in [Ground::Mesh, Ground::Tiles, Ground::Heights, Ground::Boxes] {
            for start in 0..6 {
                let mut world = world();
                lay(&mut world, ground, FLAT);
                let from = v(0.137 * start as f32, high + 0.05, 0.21 * start as f32);
                let turn = quat_from_axis_angle(Vec3::Y, 0.4 * start as f32);
                let body = place(
                    &mut world,
                    &dynamic(Pose::new(from, turn)),
                    body.clone(),
                    rough(),
                );
                steps(&mut world, 180);
                let above = 1000.0 * (world.body(body).unwrap().pose.at.y - high);
                let tell = format!("{name} on {ground:?}, start {start}: {above} mm");
                assert!((-0.4..0.4).contains(&above), "{tell}");
            }
        }
    }
}

/// Where the ground really bends, what it is made of must not matter either.
#[test]
fn a_shallow_valley_or_ridge_is_the_same_whatever_it_is_made_of() {
    let starts = Pool::new(4).each(8, |start| {
        let (mut bad, mut hops, mut all) = (Vec::new(), Vec::new(), 0);
        let from = 0.0137 * start as f32;
        for (name, body, high) in bodies() {
            for speed in [1.0, 10.0, 40.0] {
                for slope in [0.03, 0.1, -0.03, -0.1] {
                    let bent = Bent {
                        bend: (0.8f32 * speed).round(),
                        slope,
                    };
                    let plain = slide(Ground::Plain, bent, &body, high, speed, from);
                    for ground in [
                        Ground::Mesh,
                        Ground::Tiles,
                        Ground::Heights,
                        Ground::HeightTiles,
                    ] {
                        let way = slide(ground, bent, &body, high, speed, from);
                        // How far it is above the ground at the lowest and the highest.
                        let above = |way: &[(Pose, Vec3, Vec3)]| {
                            let all = way.iter().map(|(p, ..)| p.at.y - bent.height(p.at.x));
                            all.fold((f32::MAX, f32::MIN), |(l, h), y| (l.min(y), h.max(y)))
                        };
                        let (at, seen) = (above(&way), above(&plain));
                        let mut lag = 0f32;
                        let mut aside = 0f32;
                        for ((pose, ..), (p, ..)) in way.iter().zip(&plain) {
                            lag = lag.max(pose.at.distance(p.at));
                            aside = aside.max((pose.at.z - p.at.z).abs());
                        }
                        let last = |way: &[(Pose, Vec3, Vec3)]| way[way.len() - 1].1;
                        let ends = (last(&way) - last(&plain)).length();
                        let off = [seen.0 - at.0, at.1 - seen.1, aside, lag, ends];
                        let line = format!(
                            "{name:9}{speed:5}{slope:6}{:>14} {off:.4?}",
                            format!("{ground:?}")
                        );
                        println!("{line}");
                        // It may arrive a step sooner or later, and then hop differently.
                        let most = [0.02, 0.03, 0.01, speed * DT + 0.03, 0.05 + 0.01 * speed];
                        all += 1;
                        if off[..3].iter().zip(most).any(|(off, most)| *off > most) {
                            bad.push(line);
                        } else if off[3] > most[3] || off[4] > most[4] {
                            hops.push(format!("from {from}: {line}"));
                        }
                    }
                }
            }
        }
        (bad, hops, all)
    });
    let (mut bad, mut hops, mut all) = (Vec::new(), Vec::new(), 0);
    for one in starts {
        bad.extend(one.0);
        hops.extend(one.1);
        all += one.2;
    }
    assert!(bad.is_empty(), "{bad:#?}");
    // From some starts it does so at the very end, or an end of a tile takes 0.03 m/s from it. With things
    // resting 5 mm higher those were 4 in 1000, and others.
    assert!(hops.len() * 50 <= all, "{} of {all}: {hops:#?}", hops.len());
    println!("{} of {all}", hops.len());
}

fn rough() -> Material {
    Material {
        friction: 0.8,
        ..Material::default()
    }
}

fn place(world: &mut World, body: &NewBody, shape: Shape, material: Material) -> BodyId {
    let id = world.add_body(body).expect("a body");
    let collider = NewCollider {
        material,
        ..NewCollider::new(shape)
    };
    world.add_collider(id, &collider).expect("a collider");
    id
}

/// One end on the floor and the other on the edge of a box: both have to hold.
#[test]
fn a_plank_leans_on_a_box() {
    for boxes in [true, false] {
        let mut world = world();
        let fixed = |pose| NewBody {
            pose,
            ..NewBody::default()
        };
        if boxes {
            place(
                &mut world,
                &fixed(at(0.0, -0.5, 0.0)),
                cube(v(20.0, 0.5, 20.0)),
                rough(),
            );
        } else {
            let ends = [-20.0, 0.0, 20.0];
            let (vertices, triangles) = strip(&ends, |_| 0.0);
            place(
                &mut world,
                &fixed(at(0.0, 0.0, 0.0)),
                mesh(&vertices, &triangles),
                rough(),
            );
        }
        place(
            &mut world,
            &fixed(at(1.5, 0.2, 0.0)),
            cube(v(0.5, 0.2, 1.0)),
            rough(),
        );
        // From the floor at x = -0.5 up over the edge at x = 1.
        let lean = (0.4f32 / 1.5).atan();
        let turn = quat_from_axis_angle(Vec3::Z, lean);
        let middle = v(-0.5, 0.0, 0.0) + turn.rotate_vec(v(1.0, 0.06, 0.0));
        let plank = dynamic(Pose::new(middle, turn));
        let plank = place(&mut world, &plank, cube(v(1.0, 0.05, 0.2)), rough());
        steps(&mut world, 180);
        let body = world.body(plank).unwrap();
        let fell = body.pose.at.distance(middle);
        assert!(fell < 0.03, "boxes {boxes}: it moved {fell} m");
        world.check();
    }
}

/// What sticks out of the ground by more than a hair stops what slides.
#[test]
fn a_low_step_stops_a_box() {
    for step in [0.02, 0.05, 0.3] {
        let mut world = world();
        lay(&mut world, Ground::Tiles, FLAT);
        let there = NewBody {
            pose: at(6.0, step - 0.5, 0.0),
            ..NewBody::default()
        };
        place(&mut world, &there, cube(v(1.0, 0.5, 3.0)), SLIDES);
        let mut new = dynamic(at(0.0, 0.405, 0.0));
        new.velocity = v(2.0, 0.0, 0.0);
        let id = place(&mut world, &new, cube(v(0.5, 0.4, 0.4)), SLIDES);
        steps(&mut world, 240);
        let x = world.body(id).unwrap().pose.at.x;
        assert!(x < 4.53, "a step of {step} m let it through to {x}");
    }
}

/// Two boards of a gutter hold a ball between them, however shallow the gutter is.
#[test]
fn a_ball_stays_in_a_gutter_of_two_boards() {
    for lean in [0.03f32, 0.1, 0.5] {
        let mut world = world();
        for side in [-1.0, 1.0] {
            let turn = quat_from_axis_angle(Vec3::Z, side * lean);
            let pose = Pose::new(turn.rotate_vec(v(side * 1.0, -0.1, 0.0)), turn);
            let board = NewBody {
                pose,
                ..NewBody::default()
            };
            place(&mut world, &board, cube(v(1.0, 0.1, 5.0)), rough());
        }
        let id = place(
            &mut world,
            &dynamic(at(0.0, 0.3 / lean.cos(), 0.0)),
            ball(0.3),
            rough(),
        );
        steps(&mut world, 300);
        let at = world.body(id).unwrap().pose.at;
        let off = at.distance(v(0.0, 0.3 / lean.cos(), 0.0));
        assert!(off < 0.012, "{lean}: it is {off} m off");
    }
}

/// Ice on one half, asphalt on the other.
#[test]
fn each_triangle_has_its_own_friction() {
    let along: Vec<f32> = (0..=20).map(|x| x as f32 - 10.0).collect();
    let (vertices, triangles) = strip(&along, |_| 0.0);
    let of: Vec<u16> = triangles
        .iter()
        .map(|t| u16::from(t.iter().map(|&i| vertices[i as usize].z).sum::<f32>() > 0.0))
        .collect();
    let mesh = Mesh::with_materials(&vertices, &triangles, &of).expect("a mesh");
    let shape = Shape::Mesh {
        mesh: Arc::new(mesh),
        scale: Vec3::ONE,
    };
    let height = Height::new(&[0.0; 21 * 9], 21, v(20.0, 1.0, 8.0)).expect("ground");
    let height = height.with_materials(|_, row| u16::from(row >= 4));
    for shape in [shape, Shape::Height(Arc::new(height))] {
        let mut world = world();
        let owner = world.add_body(&NewBody::default()).unwrap();
        let ice = SLIDES;
        let asphalt = Material {
            friction: 1.0,
            ..SLIDES
        };
        let floor = NewCollider {
            materials: vec![ice, asphalt],
            ..NewCollider::new(shape)
        };
        let floor = world.add_collider(owner, &floor).unwrap();
        let slide = |world: &mut World, z: f32| {
            let mut new = dynamic(at(-8.0, 0.255, z));
            new.velocity = v(4.0, 0.0, 0.0);
            place(world, &new, cube(v(0.4, 0.25, 0.4)), SLIDES)
        };
        let (on_ice, on_asphalt) = (slide(&mut world, -2.0), slide(&mut world, 2.0));
        steps(&mut world, 60);
        let speed = |world: &World, id| world.body(id).unwrap().velocity.x;
        assert!((speed(&world, on_ice) - 4.0).abs() < 0.01);
        // Half of the earth's pull for a second is more than 4 m/s.
        assert!(speed(&world, on_asphalt).abs() < 0.01);
        // It melts.
        world.set_materials(floor, vec![asphalt, asphalt]).unwrap();
        steps(&mut world, 60);
        assert!(speed(&world, on_ice).abs() < 0.01);
    }
}

/// Two rows of three points on ground of two cells: ice at the left edge and in the middle, asphalt at
/// the right edge. It gets rougher evenly from the middle to there, whatever the heights are like.
#[test]
fn between_its_points_ground_is_mixed() {
    let height = || Height::new(&[0.0; 6], 3, v(80.0, 1.0, 80.0)).unwrap();
    for wrong in [vec![0; 5], vec![0; 3], Vec::new()] {
        assert!(height().with_mixed_materials(3, wrong).is_err());
    }
    let mixed = height().with_mixed_materials(3, vec![0, 0, 1, 0, 0, 1]);
    let mut world = world();
    let owner = world.add_body(&NewBody::default()).unwrap();
    let asphalt = Material {
        friction: 1.0,
        ..SLIDES
    };
    let floor = NewCollider {
        materials: vec![SLIDES, asphalt],
        ..NewCollider::new(Shape::Height(Arc::new(mixed.unwrap())))
    };
    world.add_collider(owner, &floor).unwrap();
    let boxes = [-20.0, 10.0, 20.0, 30.0].map(|x| {
        let mut new = dynamic(at(x, 0.255, 0.0));
        new.velocity = v(0.0, 0.0, 4.0);
        (x, place(&mut world, &new, cube(v(0.4, 0.25, 0.4)), SLIDES))
    });
    steps(&mut world, 30);
    for (x, id) in boxes {
        // The box itself is of ice, so it is held half as much as by the ground alone.
        let friction = 0.5 * (x / 40.0_f32).max(0.0);
        let wanted = 4.0 - friction * 9.81 * 0.5;
        let speed = world.body(id).unwrap().velocity.z;
        assert!(
            (speed - wanted).abs() < 0.05,
            "at {x}: {speed} and not {wanted}"
        );
    }
}

#[test]
fn a_surface_does_not_fall() {
    let mut world = world();
    let (vertices, triangles) = strip(&[-1.0, 0.0, 1.0], |_| 0.0);
    let shape = mesh(&vertices, &triangles);
    let id = world.add_body(&dynamic(at(0.0, 0.0, 0.0))).unwrap();
    assert!(
        world
            .add_collider(id, &NewCollider::new(shape.clone()))
            .is_err()
    );
    let id = world.add_body(&NewBody::default()).unwrap();
    world.add_collider(id, &NewCollider::new(shape)).unwrap();
    assert!(world.set_kind(id, Kind::Dynamic).is_err());
    assert!(world.set_kind(id, Kind::Kinematic).is_ok());
}

/// A pond is a mesh that only tells who is in it.
#[test]
fn a_mesh_can_be_a_sensor() {
    let mut world = world();
    let (vertices, triangles) = strip(&[-5.0, 0.0, 5.0], |_| 0.0);
    let pond = world.add_body(&NewBody::default()).unwrap();
    let new = NewCollider {
        sensor: true,
        ..NewCollider::new(mesh(&vertices, &triangles))
    };
    world.add_collider(pond, &new).unwrap();
    place(&mut world, &dynamic(at(0.0, 1.0, 0.0)), ball(0.2), rough());
    let (mut began, mut ended) = (Vec::new(), Vec::new());
    for step in 0..120 {
        world.step(DT).unwrap();
        for event in world.events() {
            match event {
                Event::Began { pair, .. } if pair.sensor => began.push(step),
                Event::Ended { pair } if pair.sensor => ended.push(step),
                _ => panic!("nothing else can happen"),
            }
        }
    }
    assert_eq!((began.len(), ended.len()), (1, 1));
    // It fell 80 cm until its lowest point was in it, and 40 more until all of it was through.
    let time = |fell: f32| ((2.0 * fell / 9.81).sqrt() / DT) as i32;
    assert!((began[0] - time(0.8)).abs() <= 2 && (ended[0] - time(1.2)).abs() <= 2);
}

/// A heap on hills: the same with any number of threads.
#[test]
fn threads_change_nothing_on_a_mesh() {
    let run = |threads: usize| {
        let mut world = world_with(Pool::new(threads));
        let along: Vec<f32> = (0..=40).map(|x| 0.5 * (x as f32 - 20.0)).collect();
        let hills = |x: f32| 0.3 * (x * 1.3).abs() % 0.7;
        let (vertices, triangles) = strip(&along, hills);
        for part in triangles.chunks(60) {
            place(
                &mut world,
                &NewBody::default(),
                mesh(&vertices, part),
                rough(),
            );
        }
        let mut dice = Dice(3);
        for i in 0..150 {
            let shape = match i % 3 {
                0 => ball(0.25),
                1 => capsule(0.2, 0.15),
                _ => cube(v(0.3, 0.15, 0.2)),
            };
            let at = v(3.0 * dice.side(), 1.0 + 0.03 * i as f32, 2.0 * dice.side());
            place(
                &mut world,
                &dynamic(Pose::new(at, dice.turn())),
                shape,
                rough(),
            );
        }
        steps(&mut world, 150);
        world.check();
        // Some roll off at the ends, but nobody goes through.
        let on_it = |p: Vec3| p != Vec3::ZERO && p.x.abs() < 9.9 && p.z.abs() < 3.9;
        for (_, body) in world.bodies().filter(|(_, b)| on_it(b.pose.at)) {
            let at = body.pose.at;
            let (x, part) = ((2.0 * at.x).floor() * 0.5, (2.0 * at.x).rem_euclid(1.0));
            let ground = hills(x) * (1.0 - part) + hills(x + 0.5) * part;
            assert!(at.y > ground, "fell through at {at:?}");
        }
        hash(&world)
    };
    let one = run(1);
    for threads in [3, 8] {
        assert_eq!(run(threads), one, "{threads} threads");
    }
}

/// Four kilometres out a number for a place has steps of a quarter of a millimetre, and that is all that
/// one may feel of it.
#[test]
fn far_from_the_middle_of_the_world_things_slide_the_same() {
    let along: Vec<f32> = (0..=LONG).map(|x| x as f32 - 4.0).collect();
    let (vertices, triangles) = strip(&along, |x| 0.02 * (0.5 * x).sin());
    let ground = mesh(&vertices, &triangles);
    for (name, body, high) in bodies() {
        let ways = [Vec3::ZERO, v(4000.0, 300.0, -3000.0)].map(|out| {
            let mut world = world();
            stand(&mut world, ground.clone(), Pose::new(out, Quat::IDENTITY));
            let start = out + v(0.0, high + 0.01, 0.13);
            let mut new = dynamic(Pose::new(start, Quat::IDENTITY));
            new.velocity = v(10.0, 0.0, 0.0);
            let id = world.add_body(&new).expect("a body");
            let collider = NewCollider {
                material: SLIDES,
                ..NewCollider::new(body.clone())
            };
            world.add_collider(id, &collider).expect("a collider");
            let way = (0..240).map(|_| {
                world.step(DT).expect("a step");
                let body = world.body(id).expect("it is there");
                (body.pose.at - out, body.velocity)
            });
            way.collect::<Vec<_>>()
        });
        for (step, ((here, _), (far, velocity))) in ways[0].iter().zip(&ways[1]).enumerate() {
            let off = *here - *far;
            println!("{name} {step} {off:.4?} {velocity:.3?}");
            assert!(off.y.abs() < 0.01, "{name} {step}: {off:?}");
            assert!(
                off.x.abs().max(off.z.abs()) < 0.03,
                "{name} {step}: {off:?}"
            );
            assert!(
                (velocity.x - 10.0).abs() < 0.1,
                "{name} {step}: {velocity:?}"
            );
        }
    }
}

/// Barrels and cones dropped on ground as rough as a heap of stones touch it in many places. No more are kept
/// than the solver takes, and those hold them.
#[test]
fn what_is_round_lies_on_rough_ground() {
    const CELLS: u32 = 24;
    const ROW: u32 = CELLS + 1;
    let mut most = 0;
    for start in 0..12 {
        let mut dice = Dice(start);
        let corner = |i: u32| {
            let [x, z] = [i % ROW, i / ROW].map(|i| (i as f32 - 12.0) * 0.12);
            v(x, 0.125 + 0.125 * dice.side(), z)
        };
        let corners: Vec<_> = (0..ROW * ROW).map(corner).collect();
        let cell = |i: u32| {
            let a = i / CELLS * ROW + i % CELLS;
            [[a, a + ROW, a + 1], [a + 1, a + ROW, a + ROW + 1]]
        };
        let triangles: Vec<_> = (0..CELLS * CELLS).flat_map(cell).collect();
        let mut world = world();
        stand(&mut world, mesh(&corners, &triangles), at(0.0, 0.0, 0.0));
        let round = match start % 2 {
            0 => Round::cylinder(0.5, 0.5, Pose::IDENTITY),
            _ => Round::cone(0.5, 0.5, Pose::IDENTITY),
        };
        let shape = Shape::Round(Arc::new(round.expect("a round thing")));
        let turn = quat_from_axis_angle(Vec3::X, 3.0 * dice.side());
        let pose = Pose::new(v(0.4 * dice.side(), 0.9, 0.4 * dice.side()), turn);
        let (body, _) = add(&mut world, &dynamic(pose), shape);
        for _ in 0..90 {
            steps(&mut world, 1);
            for contact in world.contacts_of(body) {
                most = most.max(contact.manifolds().len());
            }
        }
        let height = height(&world, body);
        assert!(height > 0.3, "start {start}: it lies at {height} m");
    }
    assert_eq!(most, MOST_MANIFOLDS, "as many as there may be");
}
