//! What falls or is thrown must not pass through the ground or a wall, however
//! thin, whether or not it was made `continuous`.

mod common;

use common::*;
use foundation::quat::Quat;
use foundation::vec::Vec3;
use game_physics::*;

/// The thicknesses of the floors and walls made of boxes, in metres.
const THICK: [f32; 4] = [0.05, 0.1, 0.2, 0.5];

/// A lumpy six-sided piece of rubble of about these sides.
fn rubble(x: f32, y: f32, z: f32) -> Shape {
    let (x, y, z) = (x / 2.0, y / 2.0, z / 2.0);
    Shape::ConvexHull(vec![
        v(-x, -y, -z * 0.7),
        v(x * 0.8, -y, -z),
        v(x, -y * 0.6, z),
        v(-x * 0.9, -y, z * 0.8),
        v(-x, y * 0.7, -z),
        v(x, y, -z * 0.8),
        v(x * 0.7, y * 0.9, z),
        v(-x, y, z * 0.9),
    ])
}

/// What gets thrown about: its name, shape and mass.
fn things() -> Vec<(&'static str, Shape, f32)> {
    let chunk = (0..6)
        .map(|i| {
            let at = v((i % 3) as f32 * 0.15 - 0.15, (i / 3) as f32 * 0.15, 0.0);
            (at, Quat::IDENTITY, rubble(0.15, 0.15, 0.12))
        })
        .collect();
    // A wall section: a slab of twenty four pieces in one body.
    let slab = (0..24)
        .map(|i| {
            // As destruction makes them: the points are where the piece is, and
            // every part is placed at the origin.
            let at = v((i % 6) as f32 * 0.2 - 0.5, (i / 6) as f32 * 0.2 - 0.3, 0.0);
            let Shape::ConvexHull(mut points) = rubble(0.2, 0.2, 0.15) else {
                unreachable!()
            };
            for p in &mut points {
                *p = v(p.x + at.x, p.y + at.y, p.z + at.z);
            }
            (Vec3::ZERO, Quat::IDENTITY, Shape::ConvexHull(points))
        })
        .collect();
    vec![
        ("section", Shape::Compound(slab), 250.0),
        ("chip", cube(v(0.05, 0.07, 0.1)), 0.8),
        ("piece", rubble(0.18, 0.14, 0.16), 8.0),
        ("flat piece", rubble(0.4, 0.06, 0.3), 14.0),
        ("chunk", Shape::Compound(chunk), 30.0),
        ("crate 0.5", cube(v(0.5, 0.5, 0.5)), 25.0),
        ("crate 1.0", cube(v(1.0, 1.0, 1.0)), 80.0),
    ]
}

/// A tilt that differs from one to the next.
fn turned(n: usize) -> Quat {
    let axis = v(1.0, (n % 3) as f32 - 1.0, (n % 5) as f32 * 0.5 - 1.0);
    Quat::from_axis_angle(axis, n as f32 * 0.9)
}

#[derive(Debug, Clone, Copy)]
enum Floor {
    Slab(f32),
    Mesh,
    Heightfield,
    Tiles,
}

/// A floor 200 m square whose top is at y = 0, far wider than anything can
/// bounce.
fn lay(w: &mut World, floor: Floor) {
    let half = 100.0;
    let (cells, side) = (200_u32, 201_usize);
    match floor {
        Floor::Slab(thick) => {
            let slab = cube(v(2.0 * half, thick, 2.0 * half));
            w.add(0, &fixed(slab, v(0.0, -thick / 2.0, 0.0))).unwrap();
        }
        Floor::Mesh => {
            let mut vertices = Vec::new();
            let mut indices = Vec::new();
            for z in 0..=cells {
                for x in 0..=cells {
                    vertices.push(v(x as f32 - half, 0.0, z as f32 - half));
                }
            }
            for z in 0..cells {
                for x in 0..cells {
                    let i = z * (cells + 1) + x;
                    let j = i + cells + 1;
                    indices.push([i, j, i + 1]);
                    indices.push([i + 1, j, j + 1]);
                }
            }
            let mesh = Shape::TriMesh { vertices, indices };
            w.add(0, &fixed(mesh, Vec3::ZERO)).unwrap();
        }
        Floor::Heightfield => {
            let field = Shape::Heightfield {
                heights: vec![0.0; side * side],
                columns: side,
                size: v(2.0 * half, 1.0, 2.0 * half),
            };
            w.add(0, &fixed(field, Vec3::ZERO)).unwrap();
        }
        Floor::Tiles => {
            w.add_ground(0).unwrap();
            let tile =
                GroundTile::new(&vec![0.0; 101 * 101], 101, [100.0, 100.0], |_, _| false).unwrap();
            for i in 0..4_u32 {
                let at = v(
                    (i % 2) as f32 * 100.0 - 50.0,
                    0.0,
                    (i / 2) as f32 * 100.0 - 50.0,
                );
                w.put_ground_tile(0, [i % 2, i / 2], &tile, at).unwrap();
            }
        }
    }
}

/// Drops everything from 5, 20 and 50 m in four tilts each, and names what
/// ended below the floor.
fn dropped(floor: Floor) -> Vec<String> {
    let mut w = world();
    lay(&mut w, floor);
    let mut names = Vec::new();
    for (row, height) in [5.0, 20.0, 50.0].into_iter().enumerate() {
        for (kind, (name, shape, mass)) in things().into_iter().enumerate() {
            for tilt in 0..4 {
                let id = 1 + names.len() as Id;
                let at = v(
                    (kind * 4 + tilt) as f32 * 2.0 - 27.0,
                    height + 0.6,
                    row as f32 * 8.0 - 8.0,
                );
                let mut spec = dynamic(shape.clone(), mass, at);
                spec.transform.rotation = turned(kind * 4 + tilt);
                spec.angular_velocity = v(tilt as f32, 1.0, 2.0 - tilt as f32);
                w.add(id, &spec).unwrap();
                names.push(format!("{name} from {height} m, tilt {tilt}"));
            }
        }
    }
    run(&mut w, 5.0);
    names
        .into_iter()
        .enumerate()
        .filter(|(i, _)| {
            let at = w.body(1 + *i as Id).unwrap().transform.translation;
            // Resting, even a chip's middle stays above the top of the floor.
            at.y < 0.0
        })
        .map(|(_, name)| name)
        .collect()
}

/// Throws everything at a wall in the x = 0 plane and names what got past it.
/// `thick` of nothing is a wall of triangles.
fn thrown(thick: Option<f32>) -> Vec<String> {
    let mut w = world();
    let back = match thick {
        Some(thick) => {
            let wall = cube(v(thick, 40.0, 60.0));
            w.add(0, &fixed(wall, v(thick / 2.0, 0.0, 0.0))).unwrap();
            thick
        }
        None => {
            let wall = Shape::TriMesh {
                vertices: vec![
                    v(0.0, -20.0, -30.0),
                    v(0.0, 20.0, -30.0),
                    v(0.0, -20.0, 30.0),
                    v(0.0, 20.0, 30.0),
                ],
                indices: vec![[0, 2, 1], [1, 2, 3]],
            };
            w.add(0, &fixed(wall, Vec3::ZERO)).unwrap();
            0.0
        }
    };
    let mut names = Vec::new();
    for (row, speed) in [10.0, 20.0, 30.0, 40.0].into_iter().enumerate() {
        for (kind, (name, shape, mass)) in things().into_iter().enumerate() {
            for tilt in 0..4 {
                let id = 1 + names.len() as Id;
                let at = v(
                    -1.5 - 0.1 * tilt as f32,
                    row as f32 * 3.0,
                    (kind * 4 + tilt) as f32 * 2.0 - 27.0,
                );
                let mut spec = dynamic(shape.clone(), mass, at);
                spec.transform.rotation = turned(kind * 4 + tilt);
                spec.velocity = v(speed, 1.0, 0.0);
                spec.angular_velocity = v(tilt as f32, 1.0, 2.0 - tilt as f32);
                w.add(id, &spec).unwrap();
                names.push(format!("{name} at {speed} m/s, tilt {tilt}"));
            }
        }
    }
    run(&mut w, 0.6);
    names
        .into_iter()
        .enumerate()
        .filter(|(i, _)| w.body(1 + *i as Id).unwrap().transform.translation.x > back)
        .map(|(_, name)| name)
        .collect()
}

/// Every case is run and counted before the first failure is reported.
#[track_caller]
fn none_lost(cases: Vec<(String, Vec<String>, usize)>) {
    let mut failed = false;
    for (case, lost, of) in &cases {
        println!("{case}: {} of {of} lost", lost.len());
        for name in lost.iter().take(6) {
            println!("    {name}");
        }
        failed |= !lost.is_empty();
    }
    assert!(!failed, "something passed through");
}

#[test]
fn nothing_falls_through_the_ground() {
    let floors = [Floor::Mesh, Floor::Heightfield, Floor::Tiles]
        .into_iter()
        .chain(THICK.map(Floor::Slab));
    none_lost(
        floors
            .map(|floor| (format!("{floor:?}"), dropped(floor), 84))
            .collect(),
    );
}

#[test]
fn nothing_thrown_passes_through_a_wall() {
    let walls = [None].into_iter().chain(THICK.map(Some));
    none_lost(
        walls
            .map(|thick| (format!("wall {thick:?}"), thrown(thick), 112))
            .collect(),
    );
}

/// A heap lands on rubble already lying on the ground and presses it down.
#[test]
fn a_heap_pushes_nothing_through_the_ground() {
    let mut w = world();
    lay(&mut w, Floor::Heightfield);
    let mut count = 0;
    for layer in 0..6 {
        for i in 0..10 {
            for k in 0..10 {
                let at = v(
                    i as f32 * 0.19 - 0.9 + (layer % 2) as f32 * 0.07,
                    0.2 + layer as f32 * 0.2,
                    k as f32 * 0.19 - 0.9,
                );
                count += 1;
                w.add(count, &dynamic(rubble(0.18, 0.14, 0.16), 8.0, at))
                    .unwrap();
            }
        }
    }
    for i in 0..5 {
        let at = v(
            (i % 3) as f32 - 1.0,
            12.0 + i as f32 * 1.2,
            (i % 2) as f32 - 0.5,
        );
        count += 1;
        w.add(count, &dynamic(cube(v(1.0, 1.0, 1.0)), 2000.0, at))
            .unwrap();
    }
    run(&mut w, 4.0);
    let lost: Vec<String> = (1..=count)
        .filter(|&id| w.body(id).unwrap().transform.translation.y < 0.0)
        .map(|id| {
            let state = w.body(id).unwrap();
            format!(
                "{id} at {:?} going {:?}",
                state.transform.translation, state.velocity
            )
        })
        .collect();
    none_lost(vec![("heap".into(), lost, count as usize)]);
}

/// The guard that keeps rubble from sinking through the ground holds nothing
/// that comes up through it: what was built into a slope must get out.
#[test]
fn a_body_under_the_ground_can_come_up_out_of_it() {
    let mut w = World::new(Config {
        gravity: Vec3::ZERO,
        ..Config::default()
    })
    .unwrap();
    lay(&mut w, Floor::Heightfield);
    let mut spec = dynamic(cube(v(0.2, 0.2, 0.2)), 1.0, v(0.0, -0.5, 0.0));
    spec.velocity = v(0.0, 10.0, 0.0);
    w.add(100, &spec).unwrap();
    for _ in 0..12 {
        w.step(DT).unwrap();
    }
    let y = w.body(100).unwrap().transform.translation.y;
    assert!(y > 1.0, "it was held at {y}");
}

/// What is held back is looked for among surfaces that were found before, so
/// ground that comes, moves or goes between two steps has to be seen.
#[test]
fn ground_put_moved_and_taken_between_steps_holds_as_it_is_then() {
    let mut w = world();
    // Two pieces two metres apart on one body, and a narrow strip of ground
    // below each of them.
    let thrown = |x: f32| {
        let piece = |z| (v(0.0, 0.0, z), Quat::IDENTITY, cube(v(0.3, 0.3, 0.3)));
        let pair = Shape::Compound(vec![piece(-1.0), piece(1.0)]);
        let mut spec = dynamic(pair, 5.0, v(x, 2.0, 0.0));
        spec.velocity = v(0.0, -150.0, 0.0);
        spec
    };
    let height = |w: &World, id: Id| w.body(id).unwrap().transform.translation.y;
    let reach = |w: &mut World, id: Id| {
        // It skids and rolls a little before it lies still.
        for _ in 0..180 {
            w.step(1.0 / 60.0).unwrap();
        }
        height(w, id)
    };
    // Surfaces are looked for while there is none.
    w.add(2, &thrown(30.0)).unwrap();
    w.step(1.0 / 60.0).unwrap();
    let strip = Shape::TriMesh {
        vertices: vec![
            v(-40.0, 0.0, -1.1),
            v(-40.0, 0.0, -0.9),
            v(40.0, 0.0, -0.9),
            v(40.0, 0.0, -1.1),
            v(-40.0, 0.0, 0.9),
            v(-40.0, 0.0, 1.1),
            v(40.0, 0.0, 1.1),
            v(40.0, 0.0, 0.9),
        ],
        indices: vec![[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]],
    };
    w.add(1, &fixed(strip, Vec3::ZERO)).unwrap();
    w.add(3, &thrown(0.0)).unwrap();
    let y = reach(&mut w, 3);
    assert!((0.14..0.17).contains(&y), "added: {y}");
    w.teleport(1, v(0.0, -10.0, 0.0), Quat::IDENTITY).unwrap();
    w.add(4, &thrown(5.0)).unwrap();
    let y = reach(&mut w, 4);
    assert!((-9.86..-9.83).contains(&y), "moved: {y}");
    w.remove(1).unwrap();
    w.add(5, &thrown(-5.0)).unwrap();
    let y = reach(&mut w, 5);
    assert!(y < -20.0, "taken: {y}");
}

/// Coins, cards and panes can be added, or made by scaling, and lie on every kind of ground where they
/// should: neither sunk into it nor seen above it.
#[test]
fn what_is_as_thin_as_paper_works_and_lies_on_the_ground() {
    let mut points = Vec::new();
    let mut triangles = Vec::new();
    for i in 0..11u32 {
        for j in 0..11u32 {
            points.push(v(i as f32 - 5.0, 0.0, j as f32 - 5.0));
            if i < 10 && j < 10 {
                let a = i * 11 + j;
                triangles.extend([[a, a + 1, a + 11], [a + 1, a + 12, a + 11]]);
            }
        }
    }
    let mesh = Shape::TriMesh {
        vertices: points,
        indices: triangles,
    };
    let heights = Shape::Heightfield {
        heights: vec![0.0; 121],
        columns: 11,
        size: v(10.0, 1.0, 10.0),
    };
    let floors = [
        ("block", cube(v(10.0, 2.0, 10.0)), -1.0),
        ("pane", cube(v(10.0, 0.001, 10.0)), -0.0005),
        ("mesh", mesh, 0.0),
        ("heights", heights, 0.0),
    ];
    let coin = Shape::Cylinder {
        radius: 0.012,
        height: 0.001,
    };
    // Its thickness, and by how much it is made thinner once it lies there.
    let things = [
        ("coin", coin, 0.001, 1.0),
        ("card", cube(v(0.063, 0.0003, 0.088)), 0.0003, 1.0),
        ("pane", cube(v(1.0, 0.001, 1.0)), 0.001, 1.0),
        ("pressed box", cube(v(0.4, 0.4, 0.4)), 0.4, 0.00075),
    ];
    for (ground, floor, middle) in &floors {
        for (name, shape, thick, scale) in &things {
            for start in 0..12 {
                let part = start as f32;
                let mut w = world();
                w.add(1, &fixed(floor.clone(), v(0.0, *middle, 0.0)))
                    .unwrap();
                let at = v(0.11 * part, 0.6 * thick + 0.02 * part, 0.07 * part);
                let mut spec = dynamic(shape.clone(), 0.05, at);
                spec.transform.rotation = Quat::from_axis_angle(Vec3::Y, 0.2 * part);
                spec.velocity = v(0.0, -0.5 * part, 0.0);
                w.add(2, &spec).unwrap();
                run(&mut w, 2.0);
                w.set_scale(2, v(1.0, *scale, 1.0)).unwrap();
                run(&mut w, 2.0);
                let under = w.body(2).unwrap().transform.translation.y - 0.5 * thick * scale;
                let good = (-0.0005..0.0005).contains(&under);
                assert!(good, "{name} on {ground}, start {start}: {under} m above");
            }
        }
    }
}
