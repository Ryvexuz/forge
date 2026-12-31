//! Everything that the rest of the engine relies on, for many shapes.

use super::*;
use crate::collide::tests::Dice;
use crate::math::{Quat, quat_from_axis_angle};

/// Every rule that the rest of the engine relies on.
pub fn check(hull: &Hull) {
    let size = (hull.bounds.max - hull.bounds.min).length();
    for (i, e) in hull.edges.iter().enumerate() {
        assert_eq!(e.twin as usize, i ^ 1);
        let next = &hull.edges[e.next as usize];
        assert_eq!(next.face, e.face);
        assert_eq!(next.from, hull.edges[e.twin as usize].from);
    }
    for (f, &first) in hull.faces.iter().enumerate() {
        assert_eq!(hull.edges[first as usize].face as usize, f);
    }
    for (c, &first) in hull.starts.iter().enumerate() {
        assert_eq!(hull.edges[first as usize].from as usize, c);
    }
    for (f, plane) in hull.planes.iter().enumerate() {
        assert!((plane.normal.length() - 1.0).abs() < 1e-5);
        let farthest = hull
            .corners
            .iter()
            .map(|&c| plane.distance(c))
            .fold(f32::MIN, f32::max);
        assert!(farthest.abs() < 1e-4 * size, "{farthest} of {size}");
        // Against the clock seen from outside.
        let mut e = hull.edges[hull.faces[f] as usize];
        let mut around = Vec3::ZERO;
        let first = hull.corners[e.from as usize];
        for _ in 0..hull.edges.len() {
            let next = hull.edges[e.next as usize];
            around += (hull.corners[e.from as usize] - first)
                .cross(hull.corners[next.from as usize] - first);
            e = next;
        }
        assert!(around.dot(plane.normal) > 0.0);
    }
}

#[test]
fn a_box_has_what_it_should() {
    let half = Vec3::new(0.5, 1.0, 2.0);
    let hull = Hull::cube(half).unwrap();
    check(&hull);
    assert_eq!((hull.corners.len(), hull.edges.len()), (8, 24));
    assert_eq!((hull.bounds.min, hull.bounds.max), (-half, half));
    for i in 0..24 {
        let e = hull.edges[i];
        let way = hull.corners[hull.edges[i ^ 1].from as usize] - hull.corners[e.from as usize];
        let length = way.to_array()[i / 8] * if i & 1 == 0 { 0.5 } else { -0.5 };
        assert_eq!(length, half.to_array()[i / 8]);
    }
    // The general way gives the same mass as the formula for boxes.
    let mut other = hull.clone();
    other.weigh().unwrap();
    assert!((other.volume - hull.volume).abs() < 1e-5);
    assert!(other.centre.approx_eq(hull.centre, 1e-6));
    assert!(other.inertia.approx_eq(hull.inertia, 1e-4));
    assert_eq!(other.inner, hull.inner);
}

#[test]
fn a_box_without_thickness_is_an_error() {
    for half in [
        Vec3::new(0.0, 1.0, 1.0),
        Vec3::new(1.0, -1.0, 1.0),
        Vec3::new(1.0, 1.0, 1e-9),
    ] {
        assert_eq!(Hull::cube(half), Err(ShapeError::TooThin));
    }
    let endless = Vec3::new(1.0, f32::INFINITY, 1.0);
    assert_eq!(Hull::cube(endless), Err(ShapeError::NotFinite));
}

/// Within this of the size of a shape everything counts as in place.
const EXACT: f32 = 1e-5;

/// The size of a hull after checking that it is one, and that no point is outside.
fn holds(hull: &Hull, points: &[Vec3]) -> f32 {
    check(hull);
    let size = points
        .iter()
        .fold(0f32, |m, p| m.max(p.abs().x.max(p.abs().y).max(p.abs().z)));
    for plane in &hull.planes {
        for &p in points {
            let out = plane.distance(p);
            assert!(out < EXACT * size, "{out} outside, size {size}");
        }
    }
    for corner in &hull.corners {
        assert!(points.contains(corner));
    }
    size
}

/// Planes through three of the points with all others behind them, each once.
fn planes_by_trying(points: &[Vec3], size: f32) -> Vec<Vec3> {
    let mut found: Vec<DVec3> = Vec::new();
    let exact = 1e-9 * f64::from(size);
    let p: Vec<DVec3> = points.iter().map(|&p| p.into()).collect();
    for i in 0..p.len() {
        for j in 0..p.len() {
            for k in 0..p.len() {
                // Any order of the corners, so both ways to look.
                let square = (p[j] - p[i]).cross(p[k] - p[i]);
                if square.length() < exact * f64::from(size) {
                    continue;
                }
                let n = square.normalize();
                if p.iter().all(|&q| (q - p[i]).dot(n) < exact)
                    && found.iter().all(|m| m.dot(n) < 1.0 - 1e-10)
                {
                    found.push(n);
                }
            }
        }
    }
    found.into_iter().map(Vec3::from).collect()
}

#[test]
fn few_points_have_the_faces_that_trying_all_planes_finds() {
    let mut dice = Dice::new(11);
    for i in 0..600 {
        let count = 4 + i % 10;
        // Loose points, and points on a coarse grid, where many share planes and lines.
        let on_grid = i % 2 == 0;
        let points: Vec<Vec3> = (0..count)
            .map(|_| {
                let p = dice.vec();
                if on_grid {
                    Vec3::from_array((p * 1.5).to_array().map(f32::round))
                } else {
                    p
                }
            })
            .collect();
        let wanted = planes_by_trying(&points, 1.0);
        match Hull::of(&points) {
            Ok(hull) => {
                holds(&hull, &points);
                // Loose points can make two faces that are one plane but for rounding (one pair of the
                // 300 sets here is 1.4e-6 off), and then they are one face.
                let merged = wanted.len() - hull.planes.len();
                assert!(merged <= usize::from(!on_grid), "{points:?}");
                for n in wanted {
                    assert!(
                        hull.planes.iter().any(|p| p.normal.dot(n) > 1.0 - 1e-5),
                        "{points:?} {n:?}"
                    );
                }
            }
            // All in one plane, then each side of it is the other's back.
            Err(e) => {
                assert_eq!(e, ShapeError::TooThin);
                assert!(wanted.len() <= 2, "{points:?}");
            }
        }
    }
}

#[test]
fn many_points_all_lie_inside() {
    let mut dice = Dice::new(12);
    for i in 0..200 {
        let count = [20, 40, 45][i % 3];
        let stretch = Vec3::new(1.0, [1.0, 0.1, 10.0][i / 3 % 3], 1.0);
        let round = i % 5 != 0;
        let points: Vec<Vec3> = (0..count)
            .map(|_| if round { dice.way() } else { dice.vec() } * stretch)
            .collect();
        let hull = Hull::of(&points).unwrap();
        if hull.edges.len() < 2 * (MOST_HULL - 8) {
            holds(&hull, &points);
        }
        check(&hull);
    }
}

#[test]
fn a_box_comes_out_of_any_points_in_it() {
    let mut dice = Dice::new(13);
    let half = Vec3::new(1.0, 0.5, 2.0);
    let mut points: Vec<Vec3> = (0..2000).map(|_| dice.vec() * half).collect();
    // On its sides and edges.
    for i in 0..600 {
        let mut p = dice.vec().to_array();
        for (axis, v) in p.iter_mut().enumerate() {
            if i % 3 == axis || (i % 2 == 0 && (i + 1) % 3 == axis) {
                *v = v.signum();
            }
        }
        points.push(Vec3::from_array(p) * half);
    }
    let corners = Hull::cube(half).unwrap().corners;
    points.extend(corners.iter().chain(&corners));
    let hull = Hull::of(&points).unwrap();
    assert_eq!(hull, Hull::cube(half).unwrap());

    // Turned and somewhere else, every point on a side is rounded off it.
    for i in 0..200 {
        let pose = Pose::new(
            dice.vec() * if i % 2 == 0 { 3.0 } else { 500.0 },
            dice.turn(),
        );
        let turned: Vec<Vec3> = points.iter().map(|&p| pose.point(p)).collect();
        let hull = Hull::of(&turned).unwrap();
        holds(&hull, &turned);
        assert_eq!((hull.corners.len(), hull.planes.len()), (8, 6), "{pose:?}");
        assert!((hull.volume - 8.0).abs() < 0.01);
        assert!(hull.centre.approx_eq(pose.at, 0.001));
    }
}

#[test]
fn thousands_of_points_become_a_hull_that_fits() {
    let mut dice = Dice::new(14);
    let points: Vec<Vec3> = (0..5000).map(|_| dice.way()).collect();
    let hull = Hull::of(&points).unwrap();
    check(&hull);
    assert!(hull.corners.len() <= MOST_HULL && hull.planes.len() <= MOST_HULL);
    assert!(
        hull.edges.len() > 2 * MOST_HULL - 12,
        "{}",
        hull.edges.len()
    );
    // As good as so few corners can do.
    assert!(hull.inner > 0.9, "{}", hull.inner);
    assert!(hull.volume > 0.85 * 4.18879, "{}", hull.volume);
}

/// The pieces are the solid: together they weigh as much, reach as far in every direction, and none
/// sticks out.
#[test]
fn pieces_of_a_solid_with_many_corners_are_the_solid() {
    let mut dice = Dice::new(15);
    for (count, stretch, away) in [
        (100, Vec3::new(1.0, 1.0, 1.0), 0.0),
        (1000, Vec3::new(1.0, 0.6, 0.8), 0.0),
        (1000, Vec3::new(0.2, 0.2, 0.2), 3.0),
        (4096, Vec3::new(1.0, 1.0, 3.0), 0.0),
    ] {
        let middle = dice.way() * away;
        let points: Vec<Vec3> = (0..count).map(|_| dice.way() * stretch + middle).collect();
        let size = stretch.length() + 0.1 * away;
        let begun = std::time::Instant::now();
        let Pieces { hulls, mass } = Hull::pieces(&points, MOST_HULL).unwrap();
        println!(
            "{count} corners: {} pieces, {:?}",
            hulls.len(),
            begun.elapsed()
        );
        assert!(hulls.len() > 1);
        hulls.iter().for_each(check);
        let sum: f64 = hulls.iter().map(|h| f64::from(h.volume)).sum();
        let off = (sum / f64::from(mass.mass) - 1.0).abs();
        assert!(off < 1e-5 * f64::from(size), "volume off by {off}");
        let centre = hulls
            .iter()
            .fold(Vec3::ZERO, |m, h| m + (h.centre - middle) * h.volume);
        let centre = centre * (1.0 / mass.mass) + middle;
        assert!(centre.approx_eq(mass.centre, 1e-5 * size), "{centre:?}");
        for _ in 0..2000 {
            let way = dice.way();
            let reach = |all: &[Vec3]| {
                let far = |m: f32, p: &Vec3| m.max((*p - middle).dot(way));
                all.iter().fold(f32::MIN, far)
            };
            let pieces = hulls.iter().map(|h| reach(&h.corners));
            let off = reach(&points) - pieces.fold(f32::MIN, f32::max);
            assert!(off.abs() < EXACT * size, "{off} of {size}");
        }
    }
}

#[test]
fn a_solid_that_fits_into_one_hull_is_one_piece() {
    let mut dice = Dice::new(16);
    let few: Vec<Vec3> = (0..40).map(|_| dice.way()).collect();
    // Thousands of points, but eight corners.
    let box_of: Vec<Vec3> = (0..5000).map(|_| dice.vec()).collect();
    let corners = Hull::cube(Vec3::splat(1.0)).unwrap().corners;
    let box_of = [box_of, corners].concat();
    for points in [few, box_of] {
        let pieces = Hull::pieces(&points, MOST_HULL).unwrap();
        let one = Hull::of(&points).unwrap();
        assert_eq!(pieces.mass.mass, one.volume);
        assert_eq!(pieces.mass.centre, one.centre);
        assert_eq!(pieces.mass.inertia, one.inertia);
        assert_eq!(pieces.hulls, [one]);
    }
}

#[test]
fn a_prism_with_hundreds_of_sides_is_cut_along_its_axis() {
    // Across its axis would leave each half with as many edges.
    for sides in [50, 300, 2000] {
        for turn in [Quat::IDENTITY, Dice::new(17).turn()] {
            let points: Vec<Vec3> = (0..2 * sides)
                .map(|i| {
                    let (sin, cos) = sin_cos((i / 2) as f32 / sides as f32 * 6.283_185_5);
                    turn.rotate_vec(Vec3::new(cos, (i % 2) as f32, sin))
                })
                .collect();
            let Pieces { hulls, mass } = Hull::pieces(&points, MOST_HULL).unwrap();
            hulls.iter().for_each(check);
            let sum: f32 = hulls.iter().map(|h| h.volume).sum();
            assert!((sum / mass.mass - 1.0).abs() < 1e-4);
            let least = 3 * sides / MOST_HULL;
            println!("{sides} sides: {} pieces", hulls.len());
            assert!((least..4 * least + 4).contains(&hulls.len()));
        }
    }
}

#[test]
fn points_without_thickness_are_an_error() {
    let line: Vec<Vec3> = (0..8).map(|i| Vec3::X * i as f32).collect();
    let mut dice = Dice::new(15);
    let plane: Vec<Vec3> = (0..50)
        .map(|_| dice.vec() * Vec3::new(1.0, 0.0, 1.0))
        .collect();
    for points in [&[][..], &line[..3], &line, &[Vec3::ONE; 8], &plane] {
        assert_eq!(Hull::of(points), Err(ShapeError::TooThin));
    }
    let mut bad = plane.clone();
    bad[7].y = f32::NAN;
    assert_eq!(Hull::of(&bad), Err(ShapeError::NotFinite));
    // Slabs from far too thin to thick: an error or something sound that fits.
    for thickness in [2e-5, 1e-4, 3e-4, 1e-3, 5e-3, 0.05, 0.2, 1.0f32] {
        for _ in 0..40 {
            let size = Vec3::new(5.0, 0.5 * thickness, 5.0);
            let count = if thickness < 1e-3 { 400 } else { 40 };
            let points: Vec<Vec3> = (0..count).map(|_| dice.vec() * size).collect();
            match Hull::of(&points) {
                Err(e) => {
                    assert_eq!(e, ShapeError::TooThin);
                    assert!(thickness < 4e-3, "{thickness}");
                }
                Ok(hull) => {
                    assert!(thickness > 1.9e-3, "{thickness}");
                    holds(&hull, &points);
                }
            }
        }
    }
}

#[test]
fn slivers_and_needles_are_sound() {
    let mut dice = Dice::new(16);
    for i in 0..400 {
        // Points close to a few of them, so there are faces next to no area and with tiny angles.
        let knots: Vec<Vec3> = (0..5).map(|_| dice.vec()).collect();
        let near = [1e-3, 1e-4, 1e-5, 1e-6][i % 4];
        let points: Vec<Vec3> = (0..30).map(|j| knots[j % 5] + dice.vec() * near).collect();
        match Hull::of(&points) {
            Ok(hull) => {
                holds(&hull, &points);
            }
            Err(e) => assert_eq!(e, ShapeError::TooThin),
        }
    }
}

#[test]
fn a_cylinder_weighs_what_a_prism_does() {
    for sides in [3, 4, 6, 12, 20, 32, 42] {
        let (radius, half) = (0.4f32, 0.7);
        let hull = Hull::cylinder(radius, half, sides).unwrap();
        check(&hull);
        assert_eq!(
            (hull.corners.len(), hull.planes.len()),
            (2 * sides, sides + 2)
        );
        let part = 2.0 * std::f32::consts::PI / sides as f32;
        let volume = radius * radius * half * sides as f32 * part.sin();
        assert!((hull.volume / volume - 1.0).abs() < 1e-4, "{sides}");
        assert!(hull.centre.length() < 1e-5);
        assert_eq!((hull.bounds.min.y, hull.bounds.max.y), (-half, half));
    }
    assert_eq!(
        Hull::cylinder(1.0, 1.0, 43),
        Err(ShapeError::TooManyCorners)
    );
    assert_eq!(Hull::cylinder(1.0, 0.0, 12), Err(ShapeError::TooThin));
}

#[test]
fn scaling_mirrors_moves_and_stretches() {
    let mut dice = Dice::new(17);
    let points: Vec<Vec3> = (0..12).map(|_| dice.way()).collect();
    let hull = Hull::of(&points).unwrap();
    let pose = Pose::new(
        Vec3::new(3.0, -1.0, 2.0),
        quat_from_axis_angle(Vec3::Z, 0.7),
    );
    for scale in [
        Vec3::splat(2.0),
        Vec3::new(1.0, -3.0, 0.5),
        Vec3::new(-1.0, 1.0, 1.0),
        Vec3::new(-2.0, -0.3, -1.0),
    ] {
        let new = hull.scaled(scale, &pose).unwrap();
        let moved: Vec<Vec3> = points.iter().map(|&p| pose.point(p * scale)).collect();
        holds(&new, &moved);
        let times = (scale.x * scale.y * scale.z).abs();
        assert!((new.volume / hull.volume / times - 1.0).abs() < 1e-4);
        assert!(new.centre.approx_eq(pose.point(hull.centre * scale), 1e-4));
    }
    assert_eq!(
        hull.scaled(Vec3::new(1.0, 0.0, 1.0), &pose),
        Err(ShapeError::TooThin)
    );
    // A box stays one, with everything that is quicker for boxes.
    let cube = Hull::cube(Vec3::ONE).unwrap();
    let flat = cube.scaled(Vec3::new(-2.0, 0.1, 1.0), &Pose::IDENTITY);
    assert_eq!(flat, Hull::cube(Vec3::new(2.0, 0.1, 1.0)));
}

#[test]
fn the_corner_farthest_along_a_way_is_found() {
    let mut dice = Dice::new(18);
    let points: Vec<Vec3> = (0..30).map(|_| dice.way()).collect();
    let hull = Hull::of(&points).unwrap();
    for _ in 0..500 {
        let way = dice.way();
        let far = hull.corners[hull.support(way)].dot(way);
        assert!(points.iter().all(|p| p.dot(way) <= far + 1e-6));
        let most = hull.planes[hull.support_face(way)].normal.dot(way);
        assert!(hull.planes.iter().all(|p| p.normal.dot(way) <= most));
    }
}
