//! Rough surveys of squares of ground, for long ways.

mod common;

use std::sync::Arc;

use common::{face, floor, solid, v};
use foundation::vec::Vec3;
use navigation::{
    AgentShape, BuildSettings, Filter, Geometry, NavMesh, Survey, Surveyor, Volume, Way,
};

fn surveyor(radius: f32, geometry: Geometry, volume: Option<Volume>) -> Surveyor {
    let shape = AgentShape {
        radius,
        ..AgentShape::default()
    };
    let mut mesh = NavMesh::new(shape, BuildSettings::default()).unwrap();
    mesh.set_source(1, Arc::new(geometry)).unwrap();
    if let Some(volume) = volume {
        mesh.set_volume(2, volume).unwrap();
    }
    mesh.surveyor(|_| true, Filter::default())
}

/// The square of 32 m from the origin, with a floor that reaches beyond it on all sides.
fn ground() -> Geometry {
    let mut geometry = Geometry::default();
    floor(&mut geometry, -8.0, -8.0, 40.0, 40.0, 0.0);
    geometry
}

/// Walls 40 cm thick along Z at x = 16, each from one z to another.
fn walls(spans: &[(f32, f32)]) -> Geometry {
    let mut geometry = Geometry::default();
    for (n, &(from, to)) in spans.iter().enumerate() {
        solid(&mut geometry, v(15.8, 0.0, from), v(16.2, 3.0, to));
        let faces = geometry.triangles.len() - geometry.bodies.len();
        geometry.bodies.extend(std::iter::repeat_n(n as u32, faces));
    }
    geometry.solid = true;
    geometry
}

fn look(surveyor: &Surveyor, ground: &[Geometry]) -> Survey {
    surveyor.survey([0.0, 0.0], 32.0, 0.4, ground).unwrap()
}

/// The parts that have a way out on a side, without repeats.
fn parts(survey: &Survey, side: u8) -> Vec<u16> {
    let ways = survey.ways.iter().filter(|way| way.side == side);
    let mut parts: Vec<u16> = ways.map(|way| way.part).collect();
    parts.sort_unstable();
    parts.dedup();
    parts
}

fn open_length(survey: &Survey, side: u8) -> f32 {
    let ways = survey.ways.iter().filter(|way| way.side == side);
    ways.map(|way| way.to - way.from).sum()
}

#[test]
fn open_ground_is_one_part_with_every_side_open() {
    let survey = look(&surveyor(0.4, ground(), None), &[]);
    for side in 0..4 {
        assert_eq!(parts(&survey, side), [0], "side {side}");
        assert!((open_length(&survey, side) - 32.0).abs() < 0.01);
        // No stretch is longer than 16 m.
        let longest = |way: &&Way| way.to - way.from > 16.01;
        assert_eq!(survey.ways.iter().filter(longest).count(), 0);
    }
    assert_eq!(survey.part_at(v(16.0, 0.0, 16.0), 1.0), Some(0));
}

#[test]
fn geometry_of_the_mesh_and_ground_that_is_handed_in_count_alike() {
    let from_mesh = look(&surveyor(0.4, ground(), None), &[]);
    let handed_in = look(&surveyor(0.4, Geometry::default(), None), &[ground()]);
    assert_eq!(from_mesh.ways, handed_in.ways);
}

#[test]
fn a_wall_across_the_square_makes_two_parts() {
    // Too thin to stand on.
    let survey = look(&surveyor(0.4, ground(), None), &[walls(&[(-8.0, 40.0)])]);
    let (west, east) = (parts(&survey, 0), parts(&survey, 2));
    assert_eq!((west.len(), east.len()), (1, 1));
    assert_ne!(west, east);
    let part = |x: f32| survey.part_at(Vec3::new(x, 0.0, 16.0), 1.0);
    assert_eq!((part(3.0), part(29.0)), (Some(west[0]), Some(east[0])));
    // Both reach the other two sides.
    assert_eq!(parts(&survey, 1).len(), 2);
    assert_eq!(parts(&survey, 3).len(), 2);
}

#[test]
fn a_gap_is_open_for_those_who_fit_through() {
    let gapped = [walls(&[(-8.0, 15.0), (17.0, 40.0)])];
    let thin = look(&surveyor(0.3, ground(), None), &gapped);
    let wide = look(&surveyor(1.2, ground(), None), &gapped);
    assert_eq!(parts(&thin, 0), parts(&thin, 2));
    assert_ne!(parts(&wide, 0), parts(&wide, 2));
}

#[test]
fn deep_water_is_not_a_way() {
    let lake = Volume::boxed(v(10.0, -2.0, -8.0), v(22.0, 1.0, 40.0), None);
    let survey = look(&surveyor(0.4, ground(), Some(lake)), &[]);
    assert_ne!(parts(&survey, 0), parts(&survey, 2));
}

#[test]
fn a_bridge_joins_what_a_trench_parts() {
    // Ground on both sides of a trench, and a deck across it.
    let mut geometry = Geometry::default();
    floor(&mut geometry, -8.0, -8.0, 12.0, 40.0, 0.0);
    floor(&mut geometry, 20.0, -8.0, 40.0, 40.0, 0.0);
    let parted = look(&surveyor(0.4, geometry.clone(), None), &[]);
    assert_ne!(parts(&parted, 0), parts(&parted, 2));
    floor(&mut geometry, 12.0, 14.0, 20.0, 18.0, 0.0);
    let joined = look(&surveyor(0.4, geometry, None), &[]);
    assert_eq!(parts(&joined, 0), parts(&joined, 2));
}

/// Two floors that meet at x = 16, the one towards +X `rise` metres higher.
fn step_up(rise: f32) -> Geometry {
    let mut geometry = Geometry::default();
    floor(&mut geometry, -8.0, -8.0, 16.0, 40.0, 0.0);
    floor(&mut geometry, 16.0, -8.0, 40.0, 40.0, rise);
    geometry
}

#[test]
fn what_is_too_high_to_step_up_is_not_a_way() {
    let low = look(&surveyor(0.4, step_up(0.3), None), &[]);
    assert_eq!(parts(&low, 0), parts(&low, 2));
    let high = look(&surveyor(0.4, step_up(0.5), None), &[]);
    assert_ne!(parts(&high, 0), parts(&high, 2));
}

#[test]
fn a_slope_that_the_tiles_take_is_a_way() {
    // 38 degrees, up towards +X.
    let rise = 0.78;
    let mut geometry = Geometry::default();
    face(
        &mut geometry,
        [
            v(-8.0, -8.0 * rise, -8.0),
            v(-8.0, -8.0 * rise, 40.0),
            v(40.0, 40.0 * rise, 40.0),
            v(40.0, 40.0 * rise, -8.0),
        ],
    );
    let survey = look(&surveyor(0.4, geometry.clone(), None), &[]);
    assert_eq!(parts(&survey, 0), parts(&survey, 2));
    assert!((open_length(&survey, 1) - 32.0).abs() < 0.01);
    // The tiles agree.
    let mut mesh = NavMesh::new(AgentShape::default(), BuildSettings::default()).unwrap();
    mesh.set_source(1, Arc::new(geometry)).unwrap();
    mesh.rebuild();
    let path = mesh.find_path(
        v(2.0, 2.0 * rise, 16.0),
        v(30.0, 30.0 * rise, 16.0),
        &Filter::default(),
    );
    assert!(path.unwrap().complete);
}
