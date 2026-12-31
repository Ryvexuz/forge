//! The judge of the yardstick against places whose answer is known, and surfaces against the judge.

#[path = "../examples/yardstick/ground_file.rs"]
mod ground_file;
#[path = "../examples/yardstick/judge.rs"]
mod judge;
#[path = "../examples/yardstick/scenes.rs"]
mod scenes;

use foundation::vec::Vec3;
use judge::Truth;
use navigation::{AgentShape, Geometry};
use threads::Pool;

fn v(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3::new(x, y, z)
}

fn truth(geometry: &[&Geometry], side: f32) -> Truth {
    let shape = AgentShape::default();
    Truth::new(
        geometry,
        &[],
        shape,
        [0.0; 2],
        [side; 2],
        0.025,
        &Pool::one(),
    )
}

fn quad(corners: [Vec3; 4]) -> Geometry {
    Geometry {
        vertices: corners.to_vec(),
        triangles: vec![[0, 1, 2], [0, 2, 3]],
        ..Geometry::default()
    }
}

fn plane(side: f32) -> Geometry {
    quad([
        v(0.0, 0.0, 0.0),
        v(0.0, 0.0, side),
        v(side, 0.0, side),
        v(side, 0.0, 0.0),
    ])
}

#[test]
fn the_judge_measures_to_walls_and_edges() {
    let ground = plane(10.0);
    let mut walls = Geometry::default();
    scenes::put_box(&mut walls, v(4.0, 0.0, 4.0), v(6.0, 2.0, 6.0));
    // As high as a step: nothing in the way.
    scenes::put_box(&mut walls, v(1.0, 0.0, 6.0), v(2.0, 0.3, 7.0));
    let truth = truth(&[&ground, &walls], 10.0);
    let clear = |x: f32, y: f32, z: f32| truth.floor_at(v(x, y, z), 0.1).map(|floor| floor.clear);
    for (x, z, away) in [
        (3.0, 5.0, 1.0),
        (5.0, 1.7, 1.7),
        (3.0, 3.0, 2.0f32.sqrt()),
        (0.5, 3.0, 0.5),
        (8.0, 8.0, 2.0),
    ] {
        let found = clear(x, 0.0, z).unwrap();
        assert!((found - away).abs() < 0.05, "{x} {z}: {found} for {away}");
    }
    assert!(clear(5.0, 0.0, 5.0).is_none(), "ground within the box");
    assert!((clear(5.0, 2.0, 5.0).unwrap() - 1.0).abs() < 0.05, "on it");
    assert!(clear(1.5, 0.3, 6.5).unwrap() > 1.4, "on the step");
}

#[test]
fn the_judge_knows_steepness_and_headroom() {
    for (degrees, walked) in [(49.5f32, true), (50.5, false)] {
        let rise = 4.0 * degrees.to_radians().tan();
        let slope = quad([
            v(0.0, 0.0, 0.0),
            v(0.0, 0.0, 8.0),
            v(4.0, rise, 8.0),
            v(4.0, rise, 0.0),
        ]);
        let truth = truth(&[&slope], 8.0);
        let middle = truth.floor_at(v(2.01, rise * 0.5, 4.0), 0.1);
        assert_eq!(
            middle.is_some_and(|floor| floor.clear > 1.5),
            walked,
            "{degrees}"
        );
    }
    for (height, room) in [(1.79, false), (1.81, true)] {
        let ground = plane(8.0);
        let mut above = Geometry::default();
        scenes::put_box(&mut above, v(-1.0, height, -1.0), v(9.0, height + 0.5, 9.0));
        let truth = truth(&[&ground, &above], 8.0);
        assert_eq!(
            truth.floor_at(v(4.0, 0.0, 4.0), 0.1).is_some(),
            room,
            "{height}"
        );
    }
}

#[test]
fn the_judge_finds_the_shortest_way() {
    let ground = plane(12.0);
    let mut wall = Geometry::default();
    scenes::put_box(&mut wall, v(5.0, 0.0, -1.0), v(6.0, 2.0, 8.0));
    let truth = truth(&[&ground, &wall], 12.0);
    let (from, to) = (v(2.0, 0.0, 3.0), v(9.0, 0.0, 3.0));
    let way = truth.way_between(from, to).unwrap();
    // Around two corners of the wall, a radius away from each.
    let r = 0.4f32;
    let leg = |corner_x: f32, from: Vec3| {
        let away = (from.x - corner_x).hypot(from.z - 8.0);
        let along = (away * away - r * r).sqrt();
        let turn = ((8.0 - from.z) / (from.x - corner_x).abs()).atan() + (r / away).asin();
        along + turn * r
    };
    let best = leg(5.0, from) + leg(6.0, to) + 1.0;
    assert!((way / best - 1.0).abs() < 0.01, "{way} for {best}");
}

/// What a surface must reach, whatever builds it.
struct Least {
    /// Share covered of the places with a tenth of a metre to spare.
    covered: f64,
    /// Share of the surface without ground, or far too close to what is in the way.
    wrong: f64,
    /// Share of the ways found, and how much longer they are than the best on the average.
    ways: f64,
    longer: f64,
}

fn hold(scene: &scenes::Scene, least: &Least) {
    let pool = Pool::one();
    let mut mesh = scene.mesh_in(Pool::one());
    assert!(mesh.rebuild().failed.is_empty());
    let sources: Vec<&Geometry> = scene.sources.iter().map(|(_, all)| &**all).collect();
    let (low, high) = scene.range;
    let truth = Truth::new(&sources, &[], scene.shape, low, high, 0.05, &pool);
    let share = |part: usize, all: usize| part as f64 / all.max(1) as f64;
    let ground = judge::ground(&truth, &mesh, low, high, 4, &pool);
    let covered = share(ground.roomy_covered, ground.roomy);
    let wrong = share(ground.empty + ground.too_close, ground.claims);
    assert!(
        covered >= least.covered && wrong <= least.wrong,
        "{ground:?}"
    );
    let ways = judge::ways(&truth, &mesh, 200, 8, true, &pool);
    assert!(share(ways.found, ways.pairs) >= least.ways, "{ways:?}");
    assert!(ways.wrong == 0 && ways.longer <= least.longer, "{ways:?}");
}

macro_rules! places {
    ($($test:ident: $scene:ident $covered:literal $wrong:literal $ways:literal $longer:literal;)*) => {
        $(#[test]
        fn $test() {
            let least = Least { covered: $covered, wrong: $wrong, ways: $ways, longer: $longer };
            hold(&scenes::$scene(), &least);
        })*
    };
}

places! {
    doors_hardly_wider_than_the_walker: doors 0.97 0.001 0.70 1.05;
    stairs_straight_and_winding: stairs 0.94 0.001 0.98 1.05;
    ramps_at_the_limit: ramps 0.96 0.001 0.96 1.03;
    ceilings_that_come_down: ceilings 0.96 0.001 0.96 1.03;
    walls_without_thickness: thin_walls 0.94 0.002 1.0 1.05;
    floors_over_each_other: storeys 0.97 0.001 0.98 1.05;
    rough_ground: rough 0.93 0.006 0.96 1.06;
    kerbs_holes_and_posts: holes 0.95 0.001 1.0 1.05;
}
