//! Ground that is there in tiles.

mod common;

use common::*;
use foundation::vec::Vec3;
use game_physics::*;

const GROUND: Id = 7;
/// Cells along a side of a tile, half a metre each.
const CELLS: usize = 16;
const SIDE: f32 = 8.0;

fn tile(height: impl Fn(f32, f32) -> f32, at: [i32; 2], hole: Option<[usize; 2]>) -> GroundTile {
    let place = |tile: i32, i: usize| tile as f32 * SIDE + i as f32 * SIDE / CELLS as f32;
    let points = (0..(CELLS + 1) * (CELLS + 1)).map(|i| (i % (CELLS + 1), i / (CELLS + 1)));
    let heights: Vec<f32> = points
        .map(|(x, z)| height(place(at[0], x), place(at[1], z)))
        .collect();
    let is_hole = |x, z| hole == Some([x, z]);
    GroundTile::new(&heights, CELLS + 1, [SIDE; 2], is_hole).unwrap()
}

/// The middle of a tile whose first corner is the origin for `[0, 0]`.
fn middle(at: [i32; 2]) -> Vec3 {
    let [x, z] = at.map(|v| (v as f32 + 0.5) * SIDE);
    v(x, 0.0, z)
}

fn key(at: [i32; 2]) -> [u32; 2] {
    at.map(|v| (v + 100) as u32)
}

fn put(w: &mut World, at: [i32; 2], height: impl Fn(f32, f32) -> f32) {
    let tile = tile(height, at, None);
    w.put_ground_tile(GROUND, key(at), &tile, middle(at))
        .unwrap();
}

fn rolling(x: f32, z: f32) -> f32 {
    0.6 * (x * 0.4).sin() * (z * 0.3).cos()
}

/// Four tiles around the origin.
fn ground(w: &mut World, height: impl Fn(f32, f32) -> f32 + Copy) {
    w.add_ground(GROUND).unwrap();
    for at in [[-1, -1], [0, -1], [-1, 0], [0, 0]] {
        put(w, at, height);
    }
}

fn down(w: &World, x: f32, z: f32) -> Option<Hit> {
    w.raycast(
        v(x, 50.0, z),
        v(0.0, -1.0, 0.0),
        100.0,
        &QueryFilter::default(),
    )
}

#[test]
fn every_tile_is_where_its_heights_say() {
    let mut w = world();
    ground(&mut w, |x, z| 0.25 * x + 0.5 * z);
    for (x, z) in [
        (-7.9, -7.9),
        (-0.1, 5.3),
        (0.1, 5.3),
        (7.7, -3.1),
        (0.0, 0.0),
    ] {
        let hit = down(&w, x, z).unwrap();
        assert_eq!(hit.id, GROUND);
        close(hit.point.y, 0.25 * x + 0.5 * z, 1e-3);
    }
    assert!(down(&w, 8.1, 0.0).is_none());
    // Between its points, a cell is cut from its second corner to its third.
    let peak = |x: f32, z: f32| if (x, z) == (0.5, 0.0) { 1.0 } else { 0.0 };
    put(&mut w, [0, 0], peak);
    close(down(&w, 0.2, 0.1).unwrap().point.y, 0.4, 1e-3);
    close(down(&w, 0.4, 0.3).unwrap().point.y, 0.4, 1e-3);
}

#[test]
fn a_ball_falls_through_a_hole_and_rests_beside_it() {
    let mut w = world();
    w.add_ground(GROUND).unwrap();
    let holed = tile(|_, _| 0.0, [0, 0], Some([4, 9]));
    w.put_ground_tile(GROUND, key([0, 0]), &holed, middle([0, 0]))
        .unwrap();
    w.add(1, &dynamic(ball(0.1), 1.0, v(2.25, 1.0, 4.75)))
        .unwrap();
    w.add(2, &dynamic(ball(0.1), 1.0, v(4.75, 1.0, 2.25)))
        .unwrap();
    run(&mut w, 1.5);
    assert!(w.body(1).unwrap().transform.translation.y < -2.0);
    close(w.body(2).unwrap().transform.translation.y, 0.1, 0.01);
}

/// How often something began and ended to touch the ground in some seconds.
fn touches(w: &mut World, seconds: f32) -> (usize, usize) {
    let (mut begins, mut ends) = (0, 0);
    for _ in 0..(seconds / DT) as usize {
        w.step(DT).unwrap();
        for event in w.events() {
            match event {
                ContactEvent::Begin { .. } => begins += 1,
                ContactEvent::End { .. } => ends += 1,
            }
        }
    }
    (begins, ends)
}

#[test]
fn crossing_from_tile_to_tile_is_one_touch_and_no_bump() {
    let mut w = world();
    ground(&mut w, |_, _| 0.0);
    let mut roller = dynamic(ball(0.4), 5.0, v(-4.0, 0.4, 0.3));
    roller.velocity = v(6.0, 0.0, 0.7);
    roller.angular_velocity = v(0.7 / 0.4, 0.0, -6.0 / 0.4);
    w.add(1, &roller).unwrap();
    let mut slider = dynamic(cube(v(0.6, 0.6, 0.6)), 5.0, v(-2.0, 0.3, -2.0));
    slider.velocity = v(7.0, 0.0, 0.0);
    w.add(2, &slider).unwrap();
    let (mut begins, mut ends) = (0, 0);
    let mut highest: f32 = 0.0;
    for _ in 0..70 {
        let (began, ended) = touches(&mut w, DT * 1.5);
        (begins, ends) = (begins + began, ends + ended);
        let height = |id| w.body(id).unwrap().transform.translation.y;
        highest = highest.max(height(1) - 0.4).max(height(2) - 0.3);
    }
    assert!(w.body(1).unwrap().transform.translation.x > 2.0);
    assert!(w.body(2).unwrap().transform.translation.x > 0.5);
    assert_eq!((begins, ends), (2, 0));
    assert!(highest < 0.01, "{highest}");
}

#[test]
fn what_lies_on_a_tile_stays_when_it_is_replaced_and_falls_when_it_goes() {
    let mut w = world();
    ground(&mut w, |_, _| 0.0);
    w.add(1, &dynamic(cube(v(1.0, 1.0, 1.0)), 1.0, v(4.0, 0.5, 4.0)))
        .unwrap();
    // On all four tiles.
    w.add(2, &dynamic(cube(v(1.0, 1.0, 1.0)), 1.0, v(0.0, 0.5, 0.0)))
        .unwrap();
    assert_eq!(touches(&mut w, 1.0), (2, 0));
    put(&mut w, [0, 0], |_, _| 0.0);
    assert_eq!(touches(&mut w, 1.0), (0, 0));
    close(w.body(1).unwrap().transform.translation.y, 0.5, 0.01);
    assert!(w.take_ground_tile(GROUND, key([-1, -1])).unwrap());
    assert!(!w.take_ground_tile(GROUND, key([-1, -1])).unwrap());
    assert_eq!(touches(&mut w, 0.5), (0, 0));
    assert!(w.take_ground_tile(GROUND, key([0, 0])).unwrap());
    let (begins, ends) = touches(&mut w, 0.2);
    assert_eq!((begins, ends), (0, 1), "the second one has two tiles left");
    assert!(w.body(1).unwrap().transform.translation.y < 0.4);
    // The rest goes at once.
    w.remove(GROUND).unwrap();
    assert!(down(&w, -4.0, 4.0).is_none());
    assert!(!w.contains(GROUND));
    assert_eq!(touches(&mut w, 0.2), (0, 1));
    assert!(
        w.put_ground_tile(GROUND, [0, 0], &tile(|_, _| 0.0, [0, 0], None), Vec3::ZERO)
            .is_err()
    );
}

#[test]
fn a_character_walks_over_the_borders_of_tiles_without_a_stutter() {
    for way in [v(1.0, 0.0, 0.0), v(0.6, 0.0, 0.8), v(-0.28, 0.0, 0.96)] {
        let mut w = world();
        ground(&mut w, rolling);
        let from = v(-3.0 * way.x, 1.5, -3.0 * way.z);
        w.add_character(1, &CharacterSpec::default(), from).unwrap();
        run(&mut w, 0.5);
        let speed = 4.0;
        w.walk(1, v(way.x * speed, 0.0, way.z * speed)).unwrap();
        let mut last = w.body(1).unwrap().transform.translation;
        for _ in 0..90 {
            w.step(DT).unwrap();
            let now = w.body(1).unwrap().transform.translation;
            let moved = (now.x - last.x) * way.x + (now.z - last.z) * way.z;
            close(moved, speed * DT, speed * DT * 0.05);
            assert_eq!(w.motion(1).unwrap().ground, Some(GROUND));
            last = now;
        }
    }
}

#[test]
fn posts_on_a_tile_stop_what_rolls_and_go_with_it() {
    let mut w = world();
    ground(&mut w, |_, _| 0.0);
    // At 6, 0, 4 on the whole.
    let post = Post {
        at: v(2.0, 0.0, 0.0),
        radius: 0.3,
        height: 3.0,
    };
    let with = tile(|_, _| 0.0, [0, 0], None).with_posts(&[post]).unwrap();
    w.put_ground_tile(GROUND, key([0, 0]), &with, middle([0, 0]))
        .unwrap();
    close(down(&w, 6.0, 4.0).unwrap().point.y, 3.0, 1e-3);
    close(down(&w, 6.5, 4.0).unwrap().point.y, 0.0, 1e-3);
    let mut roller = dynamic(ball(0.4), 5.0, v(2.0, 0.4, 4.0));
    roller.velocity = v(4.0, 0.0, 0.0);
    w.add(1, &roller).unwrap();
    for _ in 0..180 {
        w.step(DT).unwrap();
        assert!(w.body(1).unwrap().transform.translation.x < 5.4);
    }
    assert!(w.take_ground_tile(GROUND, key([0, 0])).unwrap());
    assert!(down(&w, 6.0, 4.0).is_none());
    let bad = Post {
        radius: -1.0,
        ..post
    };
    let tile = tile(|_, _| 0.0, [0, 0], None);
    assert!(tile.with_posts(&[bad]).is_err());
}

fn slippery(friction: f32) -> Surface {
    Surface {
        friction,
        bounce: 0.0,
        grip: friction * 2.0,
    }
}

/// One tile of 200 m, flat, with these points from left to right.
fn striped(w: &mut World, points: &[Surface]) {
    let flat = GroundTile::new(&[0.0; 9], 3, [200.0; 2], |_, _| false).unwrap();
    let both = points.repeat(2);
    let tile = flat.with_surfaces(points.len(), both).unwrap();
    w.add_ground(GROUND).unwrap();
    w.put_ground_tile(GROUND, [0; 2], &tile, Vec3::ZERO)
        .unwrap();
}

/// How far a box slides along z from 6 m/s, and how far it should by what both have.
fn slide(w: &mut World, id: Id, x: f32, friction: f32) -> (f32, f32) {
    let mut box_ = dynamic(cube(v(0.6, 0.4, 0.6)), 5.0, v(x, 0.2, 0.0));
    box_.velocity = v(0.0, 0.0, 6.0);
    box_.friction = 0.5;
    w.add(id, &box_).unwrap();
    run(w, 4.0);
    let way = w.body(id).unwrap().transform.translation.z;
    (way, 36.0 / (2.0 * G * (friction + 0.5) * 0.5))
}

#[test]
fn things_slide_as_far_as_the_ground_under_them_lets_them() {
    // Ice on the left, sand on the right, and in the middle something between them.
    let (ice, sand) = (slippery(0.05), slippery(1.0));
    let mut mixed = world();
    striped(&mut mixed, &[ice, sand]);
    for (id, x, friction) in [(1, -99.0, 0.055), (2, 0.0, 0.525), (3, 99.0, 0.995)] {
        let (way, wanted) = slide(&mut mixed, id, x, friction);
        close(way, wanted, wanted * 0.05);
    }
    // The same everywhere needs nobody to ask, and comes out the same.
    for surface in [ice, sand] {
        let mut even = world();
        striped(&mut even, &[surface; 2]);
        let (way, wanted) = slide(&mut even, 1, 10.0, surface.friction);
        close(way, wanted, wanted * 0.05);
    }
}

#[test]
fn a_ball_bounces_where_the_ground_does() {
    let bouncy = Surface {
        bounce: 1.0,
        ..Surface::default()
    };
    let mut w = world();
    striped(&mut w, &[Surface::default(), bouncy]);
    let mut tops = [0.0_f32; 2];
    for (id, x) in [(1, -90.0), (2, 90.0)] {
        w.add(id, &dynamic(ball(0.2), 1.0, v(x, 2.2, 0.0))).unwrap();
    }
    // It takes 0.64 s to fall.
    run(&mut w, 0.75);
    for _ in 0..60 {
        w.step(1.0 / 60.0).unwrap();
        for (top, id) in tops.iter_mut().zip([1, 2]) {
            *top = top.max(w.body(id).unwrap().transform.translation.y - 0.2);
        }
    }
    assert!(tops[0] < 0.1, "{tops:?}");
    // The ball itself does not bounce, so half of the speed is left, which is a quarter of the way.
    close(tops[1], 2.0 * 0.475_f32.powi(2), 0.1);
}

#[test]
fn tiles_that_go_take_what_they_were_like_along() {
    let mut w = world();
    striped(&mut w, &[slippery(0.05), slippery(1.0)]);
    let plain = GroundTile::new(&[0.0; 9], 3, [200.0; 2], |_, _| false).unwrap();
    w.put_ground_tile(GROUND, [0; 2], &plain, Vec3::ZERO)
        .unwrap();
    let (way, wanted) = slide(&mut w, 1, -99.0, 0.5);
    close(way, wanted, wanted * 0.05);
    let odd = |points: Vec<Surface>| plain.clone().with_surfaces(2, points).is_err();
    assert!(odd(vec![Surface::default(); 3]) && odd(vec![slippery(-1.0); 4]));
    assert!(odd(vec![slippery(f32::NAN); 4]) && odd(Vec::new()));
}
