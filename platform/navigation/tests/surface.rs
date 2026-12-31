//! The surface and the questions about it, against geometry with known answers.

mod common;

use std::sync::Arc;

use common::*;
use foundation::rng::Rng;
use foundation::vec::Vec3;
use navigation::{
    AgentShape, BuildSettings, Error, Filter, Geometry, LOOSE, Link, NavMesh, PathError, PathQuery,
    Volume,
};
use threads::Pool;

#[test]
fn the_way_around_a_box_has_the_shortest_length() {
    let mut geometry = floor_only(20.0, 20.0);
    solid(&mut geometry, v(8.0, 0.0, 6.0), v(12.0, 3.0, 13.0));
    let mesh = build(geometry);
    let found = path(&mesh, v(4.0, 0.0, 10.0), v(16.0, 0.0, 10.0));
    assert!(found.complete);
    // Past the far side of the box, 0.4 m away from it: two legs from the ends
    // to its corners and one along it.
    let leg = (3.6f32 * 3.6 + 3.4 * 3.4).sqrt();
    let shortest = 2.0 * leg + 4.8;
    assert!(
        (found.length() - shortest).abs() < 0.3,
        "{} instead of {shortest}: {:?}",
        found.length(),
        found.points
    );
    assert!(found.points.iter().any(|p| p.position.z > 13.2));
    assert!(found.points.iter().all(|p| p.position.z > 9.0));
    assert!((found.distance_to(v(10.0, 0.0, 13.4)) - found.length() / 2.0).abs() < 0.4);
    let halfway = found.point_at(found.length() / 2.0);
    assert!(
        (halfway.x - 10.0).abs() < 0.4 && halfway.z > 13.2,
        "{halfway:?}"
    );
}

/// Ground at 0, a ramp up to `height` at `degrees`, and ground up there.
fn ramp(degrees: f32, height: f32) -> (Geometry, f32) {
    let run = height / degrees.to_radians().tan();
    let mut geometry = Geometry::default();
    floor(&mut geometry, 0.0, 0.0, 6.0, 6.0, 0.0);
    face(
        &mut geometry,
        [
            v(6.0, 0.0, 0.0),
            v(6.0, 0.0, 6.0),
            v(6.0 + run, height, 6.0),
            v(6.0 + run, height, 0.0),
        ],
    );
    floor(&mut geometry, 6.0 + run, 0.0, 12.0 + run, 6.0, height);
    (geometry, 9.0 + run)
}

#[test]
fn a_slope_just_below_the_limit_is_walked_and_just_above_is_not() {
    let shape = AgentShape {
        max_slope: 40f32.to_radians(),
        ..AgentShape::default()
    };
    for (degrees, walked) in [(39.0, true), (41.0, false)] {
        let (geometry, far) = ramp(degrees, 2.0);
        let mesh = build_with(geometry, shape, BuildSettings::default());
        let found = path(&mesh, v(1.0, 0.0, 3.0), v(far, 2.0, 3.0));
        assert_eq!(
            found.complete, walked,
            "{degrees} degrees: {:?}",
            found.points
        );
        if walked {
            assert!((found.end().y - 2.0).abs() < 0.1, "{:?}", found.end());
            // Over the foot and the head of the ramp, not through the air.
            let flat = far - 1.0;
            let run = 2.0 / degrees.to_radians().tan();
            let along = flat - run + (run * run + 4.0).sqrt();
            assert!((found.length() - along).abs() < 0.15, "{}", found.length());
        }
    }
}

#[test]
fn a_step_just_below_the_limit_is_climbed_and_just_above_is_not() {
    for (height, climbed) in [(0.32, true), (0.38, false)] {
        let mut geometry = floor_only(6.0, 6.0);
        floor(&mut geometry, 6.0, 0.0, 12.0, 6.0, height);
        face(
            &mut geometry,
            [
                v(6.0, 0.0, 0.0),
                v(6.0, 0.0, 6.0),
                v(6.0, height, 6.0),
                v(6.0, height, 0.0),
            ],
        );
        let mesh = build(geometry);
        let found = path(&mesh, v(1.0, 0.0, 3.0), v(11.0, height, 3.0));
        assert_eq!(
            found.complete, climbed,
            "step of {height}: {:?}",
            found.points
        );
    }
}

fn wall_with_gap(width: f32) -> Geometry {
    let mut geometry = floor_only(12.0, 12.0);
    let low = 6.0 - width / 2.0;
    solid(&mut geometry, v(5.8, 0.0, -0.2), v(6.2, 2.5, low));
    solid(&mut geometry, v(5.8, 0.0, low + width), v(6.2, 2.5, 12.2));
    geometry
}

#[test]
fn a_gap_wider_than_the_agent_lets_it_through_and_a_narrower_one_does_not() {
    for (width, through) in [(1.2, true), (0.6, false)] {
        let mesh = build(wall_with_gap(width));
        let found = path(&mesh, v(2.0, 0.0, 3.0), v(10.0, 0.0, 3.0));
        assert_eq!(
            found.complete, through,
            "gap of {width}: {:?}",
            found.points
        );
    }
}

#[test]
fn each_size_of_agent_has_its_own_surface() {
    let small = AgentShape {
        radius: 0.2,
        ..AgentShape::default()
    };
    let big = AgentShape {
        radius: 1.0,
        ..AgentShape::default()
    };
    for (shape, through) in [(small, true), (big, false)] {
        let mesh = build_with(wall_with_gap(1.2), shape, BuildSettings::default());
        let found = path(&mesh, v(2.0, 0.0, 3.0), v(10.0, 0.0, 3.0));
        assert_eq!(found.complete, through, "radius {}", shape.radius);
    }
    // A beam at 1.4 m stops someone 1.8 m tall and not someone of 1.2 m.
    let mut geometry = floor_only(12.0, 6.0);
    solid(&mut geometry, v(5.6, 1.4, -0.2), v(6.4, 1.8, 6.2));
    let crouched = AgentShape {
        height: 1.2,
        ..AgentShape::default()
    };
    for (shape, through) in [(crouched, true), (AgentShape::default(), false)] {
        let mesh = build_with(geometry.clone(), shape, BuildSettings::default());
        let found = path(&mesh, v(2.0, 0.0, 3.0), v(10.0, 0.0, 3.0));
        assert_eq!(found.complete, through, "height {}", shape.height);
    }
}

#[test]
fn a_path_crosses_tile_borders_in_a_straight_line() {
    let mut geometry = Geometry::default();
    floor(&mut geometry, -30.0, -30.0, 30.0, 30.0, 0.0);
    let mesh = build(geometry);
    assert!(mesh.tile_count() >= 16, "{}", mesh.tile_count());
    let (from, to) = (v(-27.0, 0.0, -21.0), v(26.0, 0.0, 24.0));
    let found = path(&mesh, from, to);
    assert!(found.complete);
    assert!(
        (found.length() - from.distance(to)).abs() < 0.05,
        "{} against {}: {:?}",
        found.length(),
        from.distance(to),
        found.points
    );
    let start = mesh
        .nearest(from, mesh.default_extent(), &Filter::default())
        .unwrap();
    let (wall, reached) = mesh.raycast(start, to, &Filter::default());
    assert_eq!(wall, None);
    assert!(reached.position.distance(to) < 0.05);
}

#[test]
fn a_straight_walk_stops_at_the_wall_with_its_normal() {
    let mesh = build(floor_only(10.0, 10.0));
    let filter = Filter::default();
    let start = mesh
        .nearest(v(2.0, 0.0, 5.0), mesh.default_extent(), &filter)
        .unwrap();
    let (wall, reached) = mesh.raycast(start, v(15.0, 0.0, 5.0), &filter);
    let wall = wall.unwrap();
    assert!((wall.point.x - 9.6).abs() < 0.25, "{wall:?}");
    assert!(wall.normal.distance(v(-1.0, 0.0, 0.0)) < 0.01, "{wall:?}");
    assert!((wall.fraction - (wall.point.x - 2.0) / 13.0).abs() < 0.01);
    assert_eq!(reached.position, wall.point);
}

#[test]
fn the_nearest_point_is_on_the_surface() {
    let mesh = build(floor_only(10.0, 10.0));
    let filter = Filter::default();
    let extent = v(3.0, 2.0, 3.0);
    let above = mesh.nearest(v(5.0, 1.0, 5.0), extent, &filter).unwrap();
    assert!(
        above.position.distance(v(5.0, 0.0, 5.0)) < 0.05,
        "{above:?}"
    );
    let beside = mesh.nearest(v(12.0, 0.0, 5.0), extent, &filter).unwrap();
    assert!(
        beside.position.distance(v(9.6, 0.0, 5.0)) < 0.25,
        "{beside:?}"
    );
    assert_eq!(mesh.nearest(v(30.0, 0.0, 5.0), extent, &filter), None);
}

#[test]
fn random_points_can_be_walked_to() {
    let mut geometry = floor_only(20.0, 20.0);
    floor(&mut geometry, 24.0, 0.0, 30.0, 20.0, 0.0);
    let mesh = build(geometry);
    let filter = Filter::default();
    let from = mesh
        .nearest(v(18.0, 0.0, 10.0), mesh.default_extent(), &filter)
        .unwrap();
    let mut rng = Rng::from_seed(7);
    let mut quadrants = [0; 4];
    for _ in 0..400 {
        let point = mesh
            .random_reachable_point(from, 8.0, &mut rng, &filter)
            .unwrap();
        let flat = v(point.position.x, 0.0, point.position.z);
        assert!(flat.distance(v(18.0, 0.0, 10.0)) <= 8.05, "{point:?}");
        assert!(point.position.x < 20.0, "across the gap: {point:?}");
        quadrants[usize::from(flat.x > 14.0) + 2 * usize::from(flat.z > 10.0)] += 1;
    }
    assert!(quadrants.iter().all(|&n| n > 10), "{quadrants:?}");
    // Many at once are the same as one after the other.
    let alone = |rng: &mut Rng| mesh.random_reachable_point(from, 8.0, rng, &filter);
    let mut rng = Rng::from_seed(7);
    let one_by_one: Vec<_> = (0..50).map(|_| alone(&mut rng).unwrap()).collect();
    let mut rng = Rng::from_seed(7);
    let together = mesh.random_reachable_points(from, 8.0, 50, &mut rng, &filter);
    assert_eq!(together, one_by_one);
    let anywhere: Vec<Vec3> = (0..400)
        .map(|_| mesh.random_point(&mut rng, &filter).unwrap().position)
        .collect();
    let far = anywhere.iter().filter(|p| p.x > 22.0).count();
    // The far floor is 5.2 m of the 24.4 m that are walkable.
    assert!((40..140).contains(&far), "{far}");
    let again = |seed| {
        let mut rng = Rng::from_seed(seed);
        mesh.random_point(&mut rng, &filter).unwrap().position
    };
    assert_eq!(again(3), again(3));
}

#[test]
fn random_points_keep_up_with_the_surface() {
    // A floor over several tiles, a second floor reached only by a one-way
    // jump, and a wall that comes and goes.
    let mut geometry = floor_only(40.0, 40.0);
    floor(&mut geometry, 44.0, 0.0, 60.0, 40.0, 0.0);
    let mut mesh = build(geometry);
    let filter = Filter::default();
    let (near, far) = (v(36.0, 0.0, 20.0), v(48.0, 0.0, 20.0));
    let seen = |mesh: &NavMesh, start: Vec3, radius: f32, filter: &Filter| {
        let from = mesh.nearest(start, mesh.default_extent(), filter).unwrap();
        let mut rng = Rng::from_seed(11);
        let points: Vec<Vec3> = (0..600)
            .map(|_| {
                mesh.random_reachable_point(from, radius, &mut rng, filter)
                    .unwrap()
                    .position
            })
            .collect();
        for &point in &points {
            let flat = v(point.x - start.x, 0.0, point.z - start.z);
            assert!(flat.length() <= radius + 0.05, "{point:?}");
        }
        points
    };
    let count =
        |points: &[Vec3], over: fn(&Vec3) -> bool| points.iter().filter(|p| over(p)).count();

    assert_eq!(count(&seen(&mesh, near, 30.0, &filter), |p| p.x > 42.0), 0);
    let jump = Link {
        bidirectional: false,
        ..Link::new(v(39.0, 0.0, 20.0), v(45.0, 0.0, 20.0))
    };
    mesh.set_link(1, jump).unwrap();
    assert!(count(&seen(&mesh, near, 30.0, &filter), |p| p.x > 42.0) > 60);
    assert_eq!(count(&seen(&mesh, far, 30.0, &filter), |p| p.x < 42.0), 0);
    mesh.set_link_enabled(1, false);
    assert_eq!(count(&seen(&mesh, near, 30.0, &filter), |p| p.x > 42.0), 0);

    // Half of the near floor is banned, then walled off.
    let banned_area = Volume::boxed(v(-1.0, -1.0, 24.0), v(41.0, 1.0, 41.0), Some(5));
    mesh.set_volume(1, banned_area).unwrap();
    mesh.rebuild();
    assert!(count(&seen(&mesh, near, 30.0, &filter), |p| p.z > 25.0) > 60);
    let mut banned = Filter::default();
    banned.set_allowed(5, false);
    assert_eq!(count(&seen(&mesh, near, 30.0, &banned), |p| p.z > 24.3), 0);
    assert!(count(&seen(&mesh, near, 30.0, &filter), |p| p.z > 25.0) > 60);

    // A circle that takes in next to nothing of the tiles around it.
    let tiny = seen(&mesh, near, 0.2, &filter);
    assert!(count(&tiny, |p| p.x > 36.05) > 60 && count(&tiny, |p| p.x < 35.95) > 60);
}

#[test]
fn tiles_beside_the_walkers_are_built_first() {
    let mut mesh = NavMesh::new(AgentShape::default(), BuildSettings::default()).unwrap();
    let side = mesh.tile_size() * 8.0;
    mesh.set_source(1, Arc::new(floor_only(side, side)))
        .unwrap();
    let filter = Filter::default();
    let built = |mesh: &NavMesh, at: Vec3| mesh.nearest(at, v(0.5, 2.0, 0.5), &filter).is_some();
    let size = mesh.tile_size();
    let in_tile = |x: f32, z: f32| v(x, 0.0, z) * size;
    // Two walkers in opposite corners, one of them many times over.
    let (one, other) = (in_tile(6.5, 1.5), in_tile(1.5, 6.5));
    let near = [one, other, one, one];
    let (jobs, _) = mesh.take_jobs(2, &near);
    let tiles = mesh.build_jobs(jobs);
    mesh.install_built(tiles);
    assert_eq!(mesh.tile_count(), 2);
    assert!(built(&mesh, one) && built(&mesh, other));
    // Then their neighbours, and only then what is further off.
    let (jobs, _) = mesh.take_jobs(8, &near);
    let tiles = mesh.build_jobs(jobs);
    mesh.install_built(tiles);
    for at in [one, other] {
        for beside in [v(size, 0.0, 0.0), v(0.0, 0.0, size)] {
            assert!(built(&mesh, at + beside) && built(&mesh, at - beside));
        }
    }
    assert!(!built(&mesh, in_tile(1.5, 1.5)) && !built(&mesh, in_tile(4.5, 4.5)));
}

#[test]
fn area_costs_and_bans_change_the_way() {
    let mut mesh = build(floor_only(20.0, 20.0));
    mesh.set_volume(
        1,
        Volume::boxed(v(8.0, -1.0, -1.0), v(12.0, 1.0, 16.0), Some(5)),
    )
    .unwrap();
    assert!(mesh.rebuild().built > 0);
    let (from, to) = (v(2.0, 0.0, 8.0), v(18.0, 0.0, 8.0));
    let mut filter = Filter::default();
    let through = mesh.find_path(from, to, &filter).unwrap();
    assert!(
        (through.length() - 16.0).abs() < 0.3,
        "{:?}",
        through.points
    );

    filter.set_cost(5, 10.0);
    let around = mesh.find_path(from, to, &filter).unwrap();
    assert!(around.complete);
    assert!(
        around.points.iter().any(|p| p.position.z > 15.8),
        "{:?}",
        around.points
    );

    let mut banned = Filter::default();
    banned.set_allowed(5, false);
    let around = mesh.find_path(from, to, &banned).unwrap();
    assert!(around.complete);
    assert!(around.points.iter().any(|p| p.position.z > 15.8));

    // Across the whole floor there is no way round, and a volume that blocks
    // keeps the agent's radius away.
    mesh.set_volume(
        1,
        Volume::boxed(v(8.0, -1.0, -1.0), v(12.0, 1.0, 21.0), None),
    )
    .unwrap();
    mesh.rebuild();
    let stopped = mesh.find_path(from, to, &Filter::default()).unwrap();
    assert!(!stopped.complete);
    assert!((stopped.end().x - 7.6).abs() < 0.25, "{:?}", stopped.end());

    assert!(mesh.remove_volume(1));
    mesh.rebuild();
    assert!(
        mesh.find_path(from, to, &Filter::default())
            .unwrap()
            .complete
    );
}

#[test]
fn a_goal_that_cannot_be_reached_is_answered_with_the_closest_point() {
    let mut geometry = floor_only(10.0, 10.0);
    floor(&mut geometry, 14.0, 0.0, 20.0, 10.0, 0.0);
    let mesh = build(geometry);
    let found = path(&mesh, v(2.0, 0.0, 5.0), v(17.0, 0.0, 5.0));
    assert!(!found.complete);
    assert!(
        found.end().distance(v(9.6, 0.0, 5.0)) < 0.3,
        "{:?}",
        found.end()
    );
    let filter = Filter::default();
    assert_eq!(
        mesh.find_path(v(2.0, 0.0, 5.0), v(2.0, 40.0, 5.0), &filter),
        Err(PathError::GoalOffMesh)
    );
    assert_eq!(
        mesh.find_path(v(12.0, 0.0, 5.0), v(2.0, 0.0, 5.0), &filter),
        Err(PathError::StartOffMesh)
    );
}

#[test]
fn a_link_leads_one_way_or_both_and_can_be_switched_off() {
    let mut geometry = floor_only(8.0, 8.0);
    floor(&mut geometry, 12.0, 0.0, 20.0, 8.0, 0.0);
    let mut mesh = build(geometry);
    let (west, east) = (v(2.0, 0.0, 4.0), v(18.0, 0.0, 4.0));
    assert!(!path(&mesh, west, east).complete);

    let mut link = Link::new(v(7.2, 0.0, 4.0), v(12.8, 0.0, 4.0));
    link.bidirectional = false;
    mesh.set_link(9, link).unwrap();
    assert!(mesh.link_is_connected(9));
    let over = path(&mesh, west, east);
    assert!(over.complete);
    assert_eq!(over.points.iter().filter(|p| p.link == Some(9)).count(), 1);
    assert!((over.length() - 16.0).abs() < 0.1, "{}", over.length());
    assert!(!path(&mesh, east, west).complete);

    link.bidirectional = true;
    mesh.set_link(9, link).unwrap();
    assert!(path(&mesh, east, west).complete);

    assert!(mesh.set_link_enabled(9, false));
    assert!(!path(&mesh, west, east).complete);
    assert!(mesh.set_link_enabled(9, true));
    assert!(path(&mesh, west, east).complete);
    assert!(mesh.remove_link(9));
    assert!(!path(&mesh, west, east).complete);
}

#[test]
fn a_change_builds_only_the_tiles_it_touches() {
    let mut mesh = build(floor_only(64.0, 64.0));
    let tiles = mesh.tile_count();
    assert!(tiles >= 25);
    let mut fresh = NavMesh::new(AgentShape::default(), BuildSettings::default()).unwrap();
    let ground = Arc::new(floor_only(64.0, 64.0));

    let mut crate_box = Geometry::default();
    solid(&mut crate_box, v(19.0, 0.0, 19.0), v(20.0, 1.0, 20.0));
    let crate_box = Arc::new(crate_box);
    mesh.set_source(2, crate_box.clone()).unwrap();
    let report = mesh.rebuild();
    assert_eq!(report.built, 1, "{report:?}");
    assert_eq!(mesh.tile_count(), tiles);
    let around = path(&mesh, v(16.0, 0.0, 19.5), v(23.0, 0.0, 19.5));
    // Straight is 7 m; past a corner of the crate, 0.4 m away from it, 7.3 m.
    assert!(
        (around.length() - 7.3).abs() < 0.1,
        "{} {:?}",
        around.length(),
        around.points
    );

    // The same surface as one built with the crate from the start.
    fresh.set_source(2, crate_box.clone()).unwrap();
    fresh.set_source(1, ground).unwrap();
    fresh.rebuild();
    assert_eq!(fresh.to_bytes(), mesh.to_bytes());

    // Handing in the same geometry again changes nothing.
    mesh.set_source(2, crate_box).unwrap();
    assert_eq!(mesh.pending_tiles(), 0);

    assert!(mesh.remove_source(2));
    assert_eq!(mesh.rebuild().built, 1);
    let straight = path(&mesh, v(16.0, 0.0, 19.5), v(23.0, 0.0, 19.5));
    assert!((straight.length() - 7.0).abs() < 0.05);

    assert!(mesh.remove_source(1));
    let report = mesh.rebuild();
    assert_eq!(report.removed, tiles);
    assert_eq!(mesh.polygon_count(), 0);
}

#[test]
fn a_large_change_can_be_built_a_few_tiles_at_a_time() {
    let mut mesh = NavMesh::new(AgentShape::default(), BuildSettings::default()).unwrap();
    mesh.set_source(1, Arc::new(floor_only(40.0, 40.0)))
        .unwrap();
    let mut waiting = mesh.pending_tiles();
    assert!(waiting > 6);
    while waiting > 0 {
        let report = mesh.rebuild_some(3);
        assert!(report.built <= 3 && report.built > 0);
        waiting = mesh.pending_tiles();
    }
    assert!(path(&mesh, v(1.0, 0.0, 1.0), v(39.0, 0.0, 39.0)).complete);
}

#[test]
fn the_number_of_threads_changes_no_byte_of_the_surface() {
    let mut geometry = floor_only(48.0, 48.0);
    for i in 0..30u16 {
        let (x, z) = (f32::from(i * 17 % 44) + 1.0, f32::from(i * 29 % 44) + 1.0);
        solid(&mut geometry, v(x, 0.0, z), v(x + 1.3, 1.0, z + 0.7));
    }
    let bytes = |pool| {
        let settings = BuildSettings {
            pool,
            ..BuildSettings::default()
        };
        build_with(geometry.clone(), AgentShape::default(), settings).to_bytes()
    };
    let one = bytes(Pool::one());
    assert_eq!(one, bytes(Pool::new(4)));
    assert_eq!(one, bytes(Pool::one()));
}

#[test]
fn a_saved_surface_answers_like_the_one_that_was_saved() {
    let mut geometry = floor_only(30.0, 30.0);
    floor(&mut geometry, 34.0, 0.0, 40.0, 30.0, 0.0);
    solid(&mut geometry, v(10.0, 0.0, 5.0), v(12.0, 2.0, 25.0));
    let geometry = Arc::new(geometry);
    let mut mesh = NavMesh::new(AgentShape::default(), BuildSettings::default()).unwrap();
    mesh.set_source(1, geometry.clone()).unwrap();
    mesh.rebuild();
    mesh.set_link(4, Link::new(v(29.2, 0.0, 15.0), v(34.8, 0.0, 15.0)))
        .unwrap();
    mesh.set_link(5, Link::new(v(2.0, 0.0, 2.0), v(20.0, 0.0, 2.0)))
        .unwrap();
    mesh.set_link_enabled(5, false);
    let bytes = mesh.to_bytes();

    let mut loaded = NavMesh::from_bytes(&bytes, Pool::one()).unwrap();
    assert_eq!(loaded.to_bytes(), bytes);
    assert_eq!(loaded.polygon_count(), mesh.polygon_count());
    let (from, to) = (v(2.0, 0.0, 15.0), v(38.0, 0.0, 15.0));
    assert_eq!(path(&loaded, from, to).points, path(&mesh, from, to).points);

    // The same geometry again needs no building.
    loaded.set_source(1, geometry).unwrap();
    loaded.refresh();
    let report = loaded.rebuild();
    assert_eq!((report.built, report.removed), (0, 0), "{report:?}");
    assert!(report.unchanged > 0);

    let refused =
        |bytes: &[u8]| matches!(NavMesh::from_bytes(bytes, Pool::one()), Err(Error::Load(_)));
    assert!(refused(b""));
    assert!(refused(b"FGNV"));
    assert!(refused(&bytes[..bytes.len() - 1]));
    assert!(refused(&bytes[..bytes.len() / 2]));
    let mut longer = bytes.clone();
    longer.push(0);
    assert!(refused(&longer));
    for at in (0..bytes.len()).step_by(bytes.len() / 97) {
        let mut damaged = bytes.clone();
        damaged[at] ^= 0x10;
        assert!(refused(&damaged), "byte {at}");
    }
    let mut newer = bytes.clone();
    newer[4] += 1;
    assert!(refused(&newer));
}

#[test]
fn contents_that_lie_are_refused_even_with_a_right_checksum() {
    let bytes = build(floor_only(8.0, 8.0)).to_bytes();
    let body = bytes.len() - 32;
    // Every 4 bytes of the contents in turn set to all ones: a point that is
    // not finite, a count or an index far too large. None may panic.
    let mut refused = 0;
    for at in (16..body - 4).step_by(4) {
        let mut damaged = bytes[..body].to_vec();
        damaged[at..at + 4].fill(0xff);
        let digest = foundation::sha256::sha256(&damaged);
        damaged.extend_from_slice(&digest);
        if let Ok(mesh) = NavMesh::from_bytes(&damaged, Pool::one()) {
            let _ = mesh.find_path(v(1.0, 0.0, 1.0), v(7.0, 0.0, 7.0), &Filter::default());
        } else {
            refused += 1;
        }
    }
    assert!(refused > 20, "{refused}");
}

/// Ground and a solid box on it in one geometry are the same as in two.
#[test]
fn bodies_can_stand_on_loose_ground_of_the_same_geometry() {
    let side = 20.0;
    let mut both = Geometry {
        solid: true,
        ..Geometry::default()
    };
    // A box much wider than an agent, whose inside would be ground without `solid`.
    let (low, high) = (v(-3.0, -1.0, -3.0), v(3.0, 4.0, 3.0));
    for y in [low.y, high.y] {
        both.vertices.extend([
            v(low.x, y, low.z),
            v(low.x, y, high.z),
            v(high.x, y, high.z),
            v(high.x, y, low.z),
        ]);
    }
    both.triangles = vec![[0, 2, 1], [0, 3, 2], [4, 5, 6], [4, 6, 7]];
    for n in 0..4_u32 {
        let m = (n + 1) % 4;
        both.triangles.extend([[n, m, m + 4], [n, m + 4, n + 4]]);
    }
    both.bodies = vec![0; both.triangles.len()];
    let first = both.vertices.len() as u32;
    both.vertices.extend([
        v(-side, 0.0, -side),
        v(-side, 0.0, side),
        v(side, 0.0, side),
        v(side, 0.0, -side),
    ]);
    both.triangles
        .extend([[first, first + 1, first + 2], [first, first + 2, first + 3]]);
    both.bodies.extend([LOOSE; 2]);
    let mut mesh = NavMesh::new(AgentShape::default(), BuildSettings::default()).unwrap();
    mesh.set_source(1, Arc::new(both)).unwrap();
    mesh.rebuild();
    let near = |x: f32| mesh.nearest(v(x, 0.0, 0.0), v(0.3, 0.5, 0.3), &Filter::default());
    assert!(near(10.0).is_some(), "ground beside the box");
    assert!(near(0.0).is_none(), "none within it");
}

#[test]
fn unusable_input_is_refused_or_ignored_without_panic() {
    let mut mesh = NavMesh::new(AgentShape::default(), BuildSettings::default()).unwrap();
    let triangle = |a: Vec3, b: Vec3, c: Vec3| {
        Arc::new(Geometry {
            vertices: vec![a, b, c],
            triangles: vec![[0, 1, 2]],
            areas: Vec::new(),
            solid: false,
            bodies: Vec::new(),
        })
    };
    let (o, x, z) = (v(0.0, 0.0, 0.0), v(4.0, 0.0, 0.0), v(0.0, 0.0, 4.0));
    for bad in [
        v(f32::NAN, 0.0, 0.0),
        v(f32::INFINITY, 0.0, 0.0),
        v(1.0e9, 0.0, 0.0),
    ] {
        assert!(mesh.set_source(1, triangle(o, z, bad)).is_err());
    }
    let out_of_range = Arc::new(Geometry {
        vertices: vec![o, x, z],
        triangles: vec![[0, 1, 3]],
        areas: Vec::new(),
        solid: false,
        bodies: Vec::new(),
    });
    assert!(mesh.set_source(1, out_of_range).is_err());
    let wrong_areas = Arc::new(Geometry {
        vertices: vec![o, z, x],
        triangles: vec![[0, 1, 2]],
        areas: vec![0, 0],
        solid: false,
        bodies: Vec::new(),
    });
    assert!(mesh.set_source(1, wrong_areas).is_err());
    assert!(
        mesh.set_source(1, triangle(o, v(0.0, 0.0, 90_000.0), v(90_000.0, 0.0, 0.0)))
            .is_err(),
        "one triangle over millions of tiles"
    );
    assert_eq!(mesh.pending_tiles(), 0);

    mesh.set_source(1, Arc::new(Geometry::default())).unwrap();
    mesh.set_source(2, triangle(o, o, o)).unwrap();
    mesh.set_source(3, triangle(o, x, v(8.0, 0.0, 0.0)))
        .unwrap();
    let report = mesh.rebuild();
    assert_eq!((report.built, mesh.polygon_count()), (0, 0));
    assert_eq!(
        mesh.find_path(o, x, &Filter::default()),
        Err(PathError::StartOffMesh)
    );

    // Far from the origin but within bounds, it works as at the origin.
    let mut far = Geometry::default();
    floor(&mut far, 90_000.0, -90_000.0, 90_010.0, -89_990.0, 500.0);
    mesh.set_source(4, Arc::new(far)).unwrap();
    assert!(mesh.rebuild().failed.is_empty());
    let found = path(
        &mesh,
        v(90_002.0, 500.0, -89_998.0),
        v(90_008.0, 500.0, -89_992.0),
    );
    assert!(found.complete);
    assert!((found.length() - 8.485).abs() < 0.1, "{}", found.length());

    let filter = Filter::default();
    let nan = v(f32::NAN, 0.0, 0.0);
    assert_eq!(mesh.nearest(nan, v(1.0, 1.0, 1.0), &filter), None);
    assert_eq!(mesh.nearest(o, nan, &filter), None);
    assert!(mesh.find_path(nan, o, &filter).is_err());
    assert!(mesh.set_link(1, Link::new(nan, o)).is_err());
    assert!(mesh.set_volume(1, Volume::boxed(nan, o, None)).is_err());
    let start = mesh
        .nearest(v(90_005.0, 500.0, -89_995.0), v(1.0, 1.0, 1.0), &filter)
        .unwrap();
    assert!(mesh.raycast(start, nan, &filter).0.is_some());

    for bad in [f32::NAN, -1.0, 0.0, f32::INFINITY] {
        let settings = BuildSettings {
            cell_size: bad,
            ..BuildSettings::default()
        };
        assert!(NavMesh::new(AgentShape::default(), settings).is_err());
        let shape = AgentShape {
            height: bad,
            ..AgentShape::default()
        };
        assert!(NavMesh::new(shape, BuildSettings::default()).is_err());
    }
}

#[test]
fn nothing_walks_inside_a_solid_body() {
    let body = |is_solid| {
        let mut geometry = Geometry::default();
        solid(&mut geometry, v(4.0, 0.0, 4.0), v(8.0, 3.0, 8.0));
        geometry.solid = is_solid;
        Arc::new(geometry)
    };
    let extent = v(0.2, 0.5, 0.2);
    let at = |mesh: &NavMesh, y| mesh.nearest(v(6.0, y, 6.0), extent, &Filter::default());
    let mut mesh = build(floor_only(12.0, 12.0));
    let set = |mesh: &mut NavMesh, is_solid| {
        mesh.set_source(2, body(is_solid)).unwrap();
        assert!(mesh.rebuild().failed.is_empty());
    };
    // Faces alone enclose ground, which is higher than the agent.
    set(&mut mesh, false);
    assert!(at(&mesh, 0.0).is_some());
    // The same faces of a solid body do not, and its top is still walked on.
    set(&mut mesh, true);
    assert!(at(&mesh, 0.0).is_none(), "{:?}", at(&mesh, 0.0));
    assert!(at(&mesh, 3.0).is_some());
    assert!(path(&mesh, v(1.0, 0.0, 6.0), v(11.0, 0.0, 6.0)).complete);
    assert!(mesh.remove_source(2));
    assert!(mesh.rebuild().failed.is_empty());
    assert!(at(&mesh, 0.0).is_some() && at(&mesh, 3.0).is_none());

    // Two bodies in one source, with a gap that one body around both would close.
    let mut pair = Geometry::default();
    solid(&mut pair, v(4.0, 0.0, 0.0), v(8.0, 3.0, 5.0));
    solid(&mut pair, v(4.0, 0.0, 7.0), v(8.0, 3.0, 12.0));
    pair.solid = true;
    let half = pair.triangles.len() / 2;
    pair.bodies = (0..2 * half).map(|i| u32::from(i >= half)).collect();
    let mut wrong = pair.clone();
    wrong.bodies.reverse();
    assert!(mesh.set_source(2, Arc::new(wrong)).is_err());
    mesh.set_source(2, Arc::new(pair)).unwrap();
    assert!(mesh.rebuild().failed.is_empty());
    let ground = |z| mesh.nearest(v(6.0, 0.0, z), extent, &Filter::default());
    assert!(ground(2.5).is_none() && ground(6.0).is_some() && ground(9.5).is_none());
}

#[test]
fn a_way_looked_for_a_piece_at_a_time_is_the_same_way() {
    let mut geometry = floor_only(40.0, 40.0);
    solid(&mut geometry, v(20.0, 0.0, -1.0), v(21.0, 3.0, 35.0));
    let mut mesh = build(geometry);
    let (from, to) = (v(2.0, 0.0, 2.0), v(38.0, 0.0, 2.0));
    let filter = Filter::default();
    let pieces = |mesh: &NavMesh, query: &mut PathQuery| {
        for piece in 1..1000 {
            let (used, found) = mesh.advance_path(query, 4);
            if let Some(found) = found {
                return (piece, found);
            }
            assert!(used <= 4, "{used}");
        }
        panic!("it never ended");
    };
    let mut query = PathQuery::new(from, to, filter.clone());
    let (taken, found) = pieces(&mesh, &mut query);
    assert!(taken > 2, "{taken}");
    assert_eq!(found.unwrap(), mesh.find_path(from, to, &filter).unwrap());

    // The wall grows while it is looked for: what comes out goes around the wall as it is then.
    let mut query = PathQuery::new(from, to, filter.clone());
    assert!(mesh.advance_path(&mut query, 4).1.is_none());
    let mut more = Geometry::default();
    solid(&mut more, v(20.0, 0.0, 34.0), v(21.0, 3.0, 41.0));
    mesh.set_source(100, Arc::new(more)).unwrap();
    mesh.rebuild();
    let found = pieces(&mesh, &mut query).1.unwrap();
    assert!(!found.complete, "{found:?}");

    let mut query = PathQuery::new(v(2.0, 30.0, 2.0), to, filter);
    let found = pieces(&mesh, &mut query).1;
    assert_eq!(found, Err(PathError::StartOffMesh));
}

#[test]
fn geometry_sorted_elsewhere_makes_the_same_surface() {
    let ground = Arc::new(floor_only(40.0, 40.0));
    let new = || NavMesh::new(AgentShape::default(), BuildSettings::default()).unwrap();
    let (mut one, mut other) = (new(), new());
    one.set_source(1, ground.clone()).unwrap();
    let sorter = other.sorter();
    let sorted = std::thread::spawn(move || sorter.sort(ground));
    let sorted = sorted.join().unwrap().unwrap();
    other.set_sorted(1, sorted.clone()).unwrap();
    assert_eq!(one.pending_tiles(), other.pending_tiles());
    one.rebuild();
    other.rebuild();
    assert_eq!(one.to_bytes(), other.to_bytes());
    // Again, and nothing has changed.
    other.set_sorted(1, sorted.clone()).unwrap();
    assert_eq!(other.pending_tiles(), 0);

    let shape = AgentShape {
        radius: 2.0,
        ..Default::default()
    };
    let mut wide = NavMesh::new(shape, BuildSettings::default()).unwrap();
    assert!(wide.set_sorted(1, sorted).is_err());
    assert_eq!(wide.pending_tiles(), 0);
}

#[test]
fn what_waits_is_asked_for_a_part_of_the_surface() {
    let mut mesh = NavMesh::new(AgentShape::default(), BuildSettings::default()).unwrap();
    mesh.set_source(1, Arc::new(floor_only(200.0, 200.0)))
        .unwrap();
    mesh.rebuild();
    let all = (v(0.0, 0.0, 0.0), v(200.0, 0.0, 200.0));
    assert!(!mesh.waits_between(all.0, all.1));
    let mut crate_box = Geometry::default();
    solid(&mut crate_box, v(149.0, 0.0, 149.0), v(150.0, 1.0, 150.0));
    mesh.set_source(2, Arc::new(crate_box)).unwrap();
    assert!(mesh.waits_between(all.0, all.1));
    assert!(mesh.waits_between(v(149.0, 0.0, 149.0), v(149.5, 0.0, 149.5)));
    assert!(!mesh.waits_between(v(0.0, 0.0, 0.0), v(100.0, 0.0, 200.0)));
    // Also while it is being built elsewhere.
    let (jobs, _) = mesh.take_jobs(usize::MAX, &[]);
    assert!(mesh.waits_between(all.0, all.1));
    let built = mesh.build_jobs(jobs);
    mesh.install_built(built);
    assert!(!mesh.waits_between(all.0, all.1));
}

#[test]
fn what_hangs_together_is_right_after_every_change() {
    // Walls and floors come and go. What the mesh worked out a piece at a time has to be what one
    // that never saw anything else works out.
    let mut mesh = build(floor_only(48.0, 48.0));
    let filter = Filter::default();
    let mut rng = Rng::from_seed(3);
    for round in 0..40u64 {
        let id = 10 + round % 13;
        if round % 5 == 4 {
            mesh.remove_source(id);
        } else {
            let mut geometry = Geometry::default();
            let along = (rng.next_f64_unit() * 40.0) as f32;
            let (low, high) = match round % 3 {
                0 => (v(along, 0.0, -1.0), v(along + 0.4, 3.0, 49.0)),
                1 => (v(-1.0, 0.0, along), v(49.0, 3.0, along + 0.4)),
                _ => (v(along, 0.0, along), v(along + 6.0, 2.5, along + 6.0)),
            };
            solid(&mut geometry, low, high);
            mesh.set_source(id, Arc::new(geometry)).unwrap();
        }
        mesh.rebuild();
        let fresh = NavMesh::from_bytes(&mesh.to_bytes(), Pool::one()).unwrap();
        for at in [v(2.0, 0.0, 2.0), v(24.0, 0.0, 30.0), v(46.0, 0.0, 10.0)] {
            let points = |mesh: &NavMesh| {
                let mut rng = Rng::from_seed(round);
                let from = mesh.nearest(at, v(9.0, 9.0, 9.0), &filter).unwrap();
                let points = mesh.random_reachable_points(from, 60.0, 20, &mut rng, &filter);
                let points: Vec<Vec3> = points.into_iter().map(|point| point.position).collect();
                points
            };
            assert_eq!(points(&mesh), points(&fresh), "round {round}");
        }
    }
}

/// A long wall whose sides lie on the lines between columns, or a hair beside them, is closed
/// from end to end wherever it stands.
#[test]
fn a_wall_on_the_line_between_columns_has_no_hole() {
    let ground = Arc::new(floor_only(40.0, 40.0));
    let mut mesh = NavMesh::new(AgentShape::default(), BuildSettings::default()).unwrap();
    mesh.set_source(1, ground).unwrap();
    for step in 0..60u16 {
        // Every line, and every third time a little beside it.
        let at = 8.0 + f32::from(step) * 0.2 + f32::from(step % 3) * 1.0e-5;
        for along_x in [true, false] {
            let turned = |x: f32, y: f32, z: f32| if along_x { v(x, y, z) } else { v(z, y, x) };
            // Two faces with nothing between them, as a model may have them.
            let mut wall = Geometry::default();
            for z in [at, at + 1.0] {
                let corners = [
                    turned(-1.0, 0.0, z),
                    turned(34.0, 0.0, z),
                    turned(34.0, 3.0, z),
                    turned(-1.0, 3.0, z),
                ];
                face(&mut wall, corners);
            }
            mesh.set_source(2, Arc::new(wall)).unwrap();
            mesh.rebuild();
            let ends = [turned(5.0, 0.0, at - 2.0), turned(5.0, 0.0, at + 3.0)];
            let way = path(&mesh, ends[0], ends[1]);
            // Around the only end that there is a way around.
            assert!(
                way.complete && way.length() > 58.0,
                "{at}: {}",
                way.length()
            );
        }
    }
}
