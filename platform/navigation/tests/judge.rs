//! The judge of the yardstick against places whose answer is known, and surfaces against the judge.

#[path = "../examples/yardstick/ground_file.rs"]
mod ground_file;
#[path = "../examples/yardstick/judge.rs"]
mod judge;
#[path = "../examples/yardstick/scenes.rs"]
mod scenes;

use std::sync::Arc;

use foundation::rng::Rng;
use foundation::vec::Vec3;
use judge::Truth;
use navigation::{AgentShape, BuildSettings, Filter, Geometry, Method, NavMesh};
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

/// What a surface must reach.
struct Least {
    /// Share covered of the places with a tenth of a metre to spare.
    covered: f64,
    /// Share of the surface without ground, or far too close to what is in the way.
    wrong: f64,
    /// Share of the ways found, and how much longer they are than the best on the average.
    ways: f64,
    longer: f64,
}

/// Holds Recast's surface against the first and ours against the second.
fn hold(mut scene: scenes::Scene, least: [Least; 2]) {
    let pool = Pool::one();
    let sources: Vec<&Geometry> = scene.sources.iter().map(|(_, all)| &**all).collect();
    let (low, high) = scene.range;
    let truth = Truth::new(&sources, &[], scene.shape, low, high, 0.05, &pool);
    for (method, least) in [Method::Recast, Method::Own].into_iter().zip(least) {
        scene.settings.method = method;
        let mut mesh = scene.mesh_in(Pool::one());
        assert!(mesh.rebuild().failed.is_empty());
        reaches(&truth, &mesh, (low, high), &least);
    }
}

fn reaches(truth: &Truth, mesh: &NavMesh, (low, high): ([f32; 2], [f32; 2]), least: &Least) {
    let pool = Pool::one();
    let share = |part: usize, all: usize| part as f64 / all.max(1) as f64;
    let ground = judge::ground(truth, mesh, low, high, 4, &pool);
    let covered = share(ground.roomy_covered, ground.roomy);
    let wrong = share(ground.empty + ground.too_close, ground.claims);
    assert!(
        covered >= least.covered && wrong <= least.wrong,
        "{ground:?}"
    );
    let ways = judge::ways(truth, mesh, 200, 8, true, &pool);
    assert!(share(ways.found, ways.pairs) >= least.ways, "{ways:?}");
    assert!(ways.wrong == 0 && ways.longer <= least.longer, "{ways:?}");
}

/// Whether there is a way through a doorway of `width` metres from `from` on in a thin wall.
fn is_open(from: f32, width: f32) -> bool {
    let mut walls = Geometry::default();
    scenes::put_box(&mut walls, v(5.95, 0.0, 0.0), v(6.05, 3.0, from));
    scenes::put_box(&mut walls, v(5.95, 0.0, from + width), v(6.05, 3.0, 12.0));
    let settings = BuildSettings {
        method: Method::Own,
        pool: Pool::one(),
        ..BuildSettings::default()
    };
    let mut mesh = NavMesh::new(AgentShape::default(), settings).unwrap();
    mesh.set_source(1, Arc::new(plane(12.0))).unwrap();
    mesh.set_source(2, Arc::new(walls)).unwrap();
    mesh.rebuild();
    let path = mesh.find_path(v(3.0, 0.0, 6.0), v(9.0, 0.0, 6.0), &Filter::default());
    path.is_ok_and(|path| path.complete)
}

#[test]
fn a_doorway_is_open_to_who_fits_wherever_it_is() {
    // The agent is 80 cm wide, the columns are 20.
    for shift in 0..5 {
        let from = 5.0 + shift as f32 * 0.043;
        assert!(is_open(from, 0.9), "from {from}");
        assert!(!is_open(from, 0.7), "from {from}");
    }
}

const fn least([covered, wrong, ways, longer]: [f64; 4]) -> Least {
    Least {
        covered,
        wrong,
        ways,
        longer,
    }
}

macro_rules! places {
    ($($test:ident: $scene:ident $recast:expr, $own:expr;)*) => {
        $(#[test]
        fn $test() {
            hold(scenes::$scene(), [least($recast), least($own)]);
        })*
    };
}

places! {
    doors_hardly_wider_than_the_walker:
        doors [0.97, 0.001, 0.70, 1.05], [0.998, 0.0, 0.96, 1.02];
    stairs_straight_and_winding:
        stairs [0.94, 0.001, 0.98, 1.05], [0.998, 0.001, 1.0, 1.02];
    ramps_at_the_limit:
        ramps [0.96, 0.001, 0.96, 1.03], [0.998, 0.0, 1.0, 1.02];
    ceilings_that_come_down:
        ceilings [0.96, 0.001, 0.96, 1.03], [0.998, 0.0, 1.0, 1.02];
    walls_without_thickness:
        thin_walls [0.94, 0.002, 1.0, 1.05], [0.998, 0.0, 1.0, 1.02];
    floors_over_each_other:
        storeys [0.97, 0.001, 0.98, 1.05], [0.998, 0.0, 1.0, 1.03];
    rough_ground:
        rough [0.93, 0.006, 0.96, 1.06], [0.998, 0.001, 1.0, 1.02];
    kerbs_holes_and_posts:
        holes [0.95, 0.001, 1.0, 1.05], [0.998, 0.0, 1.0, 1.02];
}

/// Where a way goes through a corner of the ground or along an edge of it, no height may be missed.
#[test]
fn a_way_follows_the_ground_under_it() {
    let filter = Filter::default();
    for scene in [scenes::stairs(), scenes::ceilings(), scenes::storeys()] {
        let mut mesh = scene.mesh_in(Pool::one());
        mesh.rebuild();
        let mut rng = Rng::from_seed(5);
        let mut off = Vec::new();
        for _ in 0..200 {
            let from = mesh.random_point(&mut rng, &filter).unwrap();
            let to = mesh.random_reachable_point(from, 30.0, &mut rng, &filter);
            let path = mesh.find_path(from.position, to.unwrap().position, &filter);
            for leg in path.unwrap().points.windows(2) {
                for part in 1..20 {
                    let at = leg[0].position.lerp(leg[1].position, part as f32 / 20.0);
                    let ground = mesh.nearest(at, v(0.05, 1.0, 0.05), &filter).unwrap();
                    off.push((ground.position.y - at.y).abs());
                }
            }
        }
        off.sort_by(f32::total_cmp);
        let most = off[off.len() * 99 / 100];
        assert!(most <= 0.05, "{}: {most}", scene.name);
    }
}
