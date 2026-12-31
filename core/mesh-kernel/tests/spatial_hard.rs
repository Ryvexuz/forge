//! What trips searches through meshes, against the slow way of `judge`: edges and corners, needles, far
//! away, tiny, huge, shapes that touch exactly, and numbers at the end of what there is.

mod judge;

use judge::Dice;
use mesh_kernel::spatial::RayCulling;
use mesh_kernel::spatial_bvh::{
    FoundationBvhSpatialBackend as Query, gjk_distance_convex_hulls, gjk_epa_contact_convex_hulls,
};
use mesh_kernel::vec3::Vec3;

type Mesh = (Vec<Vec3>, Vec<[usize; 3]>);

fn ball() -> Mesh {
    let mesh = mesh_kernel::r#gen::icosphere(3).unwrap();
    let vertices = mesh.vertices.iter().map(|&[x, y, z]| Vec3::new(x, y, z));
    (vertices.collect(), mesh.triangles)
}

/// Triangles of very different sizes, some a million times as long as wide.
fn soup() -> Mesh {
    let mut dice = Dice(11);
    let one = Vec3::new(1.0, 1.0, 1.0);
    let (mut vertices, mut triangles) = (Vec::new(), Vec::new());
    for i in 0..600 {
        let size = 0.5 * dice.unit().powi(3) + 1e-3;
        let (at, long, side) = (dice.point(-one, one), dice.way() * size, dice.way() * size);
        let side = side * [1.0, 1.0, 1e-3, 1e-6][i % 4];
        triangles.push([3 * i, 3 * i + 1, 3 * i + 2]);
        vertices.extend([at, at + long, at + long * 0.3 + side]);
    }
    (vertices, triangles)
}

fn placed((vertices, triangles): Mesh, scale: f64, at: Vec3) -> Mesh {
    (
        vertices.iter().map(|&v| v * scale + at).collect(),
        triangles,
    )
}

/// Meshes with their size, and how much of it the numbers there can tell apart.
fn places() -> Vec<(&'static str, Mesh, f64, Vec3, f64)> {
    let zero = Vec3::default();
    let far = Vec3::new(1e6, -2e6, 3e5);
    vec![
        ("ball", ball(), 1.0, zero, 1e-14),
        ("soup", soup(), 1.0, zero, 1e-9),
        ("tiny", placed(ball(), 1e-6, zero), 1e-6, zero, 1e-14),
        ("huge", placed(ball(), 1e9, zero), 1e9, zero, 1e-14),
        ("huge soup", placed(soup(), 1e9, zero), 1e9, zero, 1e-9),
        ("far", placed(ball(), 1.0, far), 1.0, far, 1e-8),
        ("tiny and far", placed(ball(), 1e-3, far), 1e-3, far, 1e-5),
    ]
}

#[test]
fn closest_points_rays_and_boxes_are_those_of_the_slow_way() {
    for (name, (v, t), size, at, fine) in places() {
        let query = Query::from_triangles_f64(&v, &t, false).unwrap();
        let mut dice = Dice(2);
        let wide = Vec3::new(1.5, 1.5, 1.5) * size;
        for _ in 0..150 {
            let p = dice.point(at - wide, at + wide);
            let hit = query.project_point(p, false);
            let right = judge::closest(p, &v, &t);
            assert!(
                (hit.distance - right).abs() <= fine * size,
                "{name}: {hit:?}, not {right}"
            );
            let way = dice.point(at - wide, at + wide) - p;
            let hit = query.cast_ray(p, way, f64::INFINITY, false, RayCulling::TwoSided);
            match (hit.map(|h| h.time_of_impact), judge::ray(p, way, &v, &t)) {
                (Some(a), Some(b)) => {
                    assert!((a - b).abs() <= fine * 100.0, "{name}: {a}, not {b}")
                }
                (a, b) => assert_eq!(a, b, "{name}"),
            }
            let half = Vec3::new(0.1, 0.2, 0.15) * size;
            let right: Vec<u32> = (0..t.len())
                .filter(|&i| {
                    judge::boxes_meet(judge::bounds(&t[i].map(|i| v[i])), (p - half, p + half))
                })
                .map(|i| i as u32)
                .collect();
            assert_eq!(query.intersect_aabb(p - half, p + half), right, "{name}");
        }
    }
}

#[test]
fn contacts_are_those_of_the_slow_way() {
    for (name, (v, t), size, at, fine) in places() {
        let query = Query::from_triangles_f64(&v, &t, false).unwrap();
        let mut dice = Dice(4);
        let (wide, reach) = (Vec3::new(1.3, 1.3, 1.3) * size, 0.1 * size);
        for _ in 0..25 {
            let p = dice.point(at - wide, at + wide);
            let radius = dice.between(0.0, 0.4) * size;
            let half = dice.point(Vec3::default(), Vec3::new(0.2, 0.2, 0.2)) * size;
            let points: Vec<Vec3> = (0..8).map(|_| p + dice.way() * (0.2 * size)).collect();
            let ball = judge::closest(p, &v, &t) - radius;
            let cases = [
                (
                    query.contact_with_sphere(p, radius, reach),
                    Some(ball).filter(|&g| g <= reach),
                ),
                (
                    query.contact_with_box(p, half, reach),
                    judge::mesh_gap(&judge::corners(p, half), &v, &t, reach),
                ),
                (
                    query.contact_with_convex_points(&points, reach),
                    judge::mesh_gap(&points, &v, &t, reach),
                ),
            ];
            for (hit, right) in cases {
                let gap = hit.map(|h| -h.penetration_depth);
                match (gap, right) {
                    (Some(a), Some(b)) => {
                        assert!((a - b).abs() <= fine * size, "{name}: {a}, not {b}")
                    }
                    (a, b) => assert_eq!(a, b, "{name}"),
                }
                // Both places are where it says, as far apart as it says, along the normal.
                let Some(h) = hit else { continue };
                let between = h.point_on_first - h.point_on_second;
                let off = (between - h.normal_from_first * h.penetration_depth).length();
                assert!(off <= 10.0 * fine * size, "{name}: {h:?} is off by {off}");
                assert!(
                    (h.normal_from_first.length() - 1.0).abs() < 1e-12,
                    "{name}: {h:?}"
                );
                let corners = t[h.triangle_id.unwrap() as usize].map(|i| v[i]);
                let away =
                    (judge::on_triangle(h.point_on_first, corners) - h.point_on_first).length();
                assert!(
                    away <= 10.0 * fine * size,
                    "{name}: {h:?} is {away} from its triangle"
                );
            }
        }
    }
}

/// Which way out of a closed mesh a ray goes, it goes through something: also exactly along an edge or
/// through a corner, where the two sides must not both say that it is the other one's.
#[test]
fn no_ray_slips_through_an_edge_or_a_corner() {
    for (scale, at) in [
        (1.0, Vec3::default()),
        (1e-6, Vec3::default()),
        (1.0, Vec3::new(1e5, 2e5, -1e5)),
    ] {
        let (v, t) = placed(ball(), scale, at);
        let query = Query::from_triangles_f64(&v, &t, true).unwrap();
        let mut dice = Dice(8);
        for i in 0..6000 {
            let [a, b, c] = t[i % t.len()].map(|i| v[i]);
            let aim = [a, (a + b) * 0.5, b + (c - b) * dice.unit()][i % 3];
            let from = at + dice.way() * (0.5 * scale);
            for way in [aim - from, (aim - from) * 1e-3, (aim - from) * 1e6] {
                let hit = query.cast_ray(from, way, f64::INFINITY, false, RayCulling::TwoSided);
                assert!(
                    hit.is_some(),
                    "from {from:?} at {aim:?} of triangle {}",
                    i % t.len()
                );
            }
        }
    }
}

#[test]
fn hulls_touch_part_and_press_as_the_slow_way_says() {
    let mut dice = Dice(6);
    let (zero, one) = (Vec3::default(), Vec3::new(1.0, 1.0, 1.0));
    let cloud = |dice: &mut Dice, at: Vec3, count: usize, size: f64| -> Vec<Vec3> {
        (0..count).map(|_| at + dice.way() * size).collect()
    };
    let cube = judge::corners(zero, one);
    let mut cases = Vec::new();
    for i in 0..60 {
        let at = dice.way() * dice.between(0.0, 2.5);
        cases.push((
            cloud(&mut dice, zero, 4 + i % 6, 1.0),
            cloud(&mut dice, at, 9 - i % 6, 1.0),
        ));
        // Faces, edges and corners that meet exactly.
        let steps = dice.point(-one * 4.99, one * 4.99);
        let grid = Vec3::new(steps.x.trunc(), steps.y.trunc(), steps.z.trunc()) * 0.5;
        cases.push((cube.clone(), judge::corners(grid, one)));
        cases.push((
            cube.clone(),
            judge::corners(Vec3::new(2.0, 0.5, 0.0) + dice.way() * 1e-9, one),
        ));
        // Flat ones, crossed and in one plane, lines and single points.
        let sheet = judge::corners(zero, Vec3::new(1.0, 1.0, 0.0));
        cases.push((sheet.clone(), judge::corners(at, Vec3::new(0.0, 1.0, 1.0))));
        cases.push((
            sheet.clone(),
            judge::corners(Vec3::new(at.x, at.y, 0.0), Vec3::new(1.0, 1.0, 0.0)),
        ));
        cases.push((sheet.clone(), vec![at, at - Vec3::new(0.0, 0.0, 2.0)]));
        cases.push((cube.clone(), vec![Vec3::new(at.x, at.y, 0.3)]));
        // A grain on a slab a million times as large.
        let slab = judge::corners(zero, Vec3::new(1000.0, 1000.0, 1.0));
        let on = Vec3::new(300.0, 20.0, 1.0 + 1e-3 * steps.x);
        cases.push((slab, cloud(&mut dice, on, 6, 1e-3)));
    }
    for (i, (a, b)) in cases.iter().enumerate() {
        let right = judge::gap(a, b);
        let hit = gjk_epa_contact_convex_hulls(a, b).unwrap();
        let gap = -hit.penetration_depth;
        assert!((gap - right).abs() < 1e-11, "case {i}: {gap}, not {right}");
        let between = hit.point_on_first - hit.point_on_second;
        let off = (between - hit.normal_from_first * hit.penetration_depth).length();
        assert!(off < 1e-10, "case {i}: {hit:?} is off by {off}");
        let left = judge::overlap(a, b, hit.normal_from_first) - hit.penetration_depth;
        assert!(
            left.abs() < 1e-10,
            "case {i}: that way out {left} would be left"
        );
        // The other way round it is the same, seen from the other side.
        let back = gjk_epa_contact_convex_hulls(b, a).unwrap();
        assert!(
            (back.penetration_depth - hit.penetration_depth).abs() < 1e-11,
            "case {i}"
        );
        let apart = gjk_distance_convex_hulls(a, b).unwrap();
        if right > 1e-9 {
            assert!((apart.unwrap().0 - right).abs() < 1e-11, "case {i}");
        } else if right < -1e-9 {
            assert!(apart.is_none(), "case {i}");
        }
    }
    assert!(gjk_distance_convex_hulls(&[], &cube).is_err());
    assert!(gjk_epa_contact_convex_hulls(&cube, &[Vec3::new(f64::NAN, 0.0, 0.0)]).is_err());
}

/// The largest and the smallest numbers there are. Nothing may panic, and what fits must be right.
#[test]
fn numbers_at_the_end_of_what_there_is() {
    for scale in [1e-150, 1e-30, 1e30, 1e150, 1e300] {
        let (v, t) = placed(ball(), scale, Vec3::default());
        let query = Query::from_triangles_f64(&v, &t, true).unwrap();
        for p in [
            Vec3::new(3.0, 0.0, 0.0),
            Vec3::new(0.1, 0.2, 0.0),
            Vec3::new(0.0, -1e5, 0.0),
        ] {
            let near = query.project_point(p * scale, false);
            let right = judge::closest(p, &ball().0, &t);
            assert!(
                (near.distance / scale - right).abs() < 1e-9 * right,
                "{scale}: {near:?}, not {right}"
            );
            assert_eq!(near.is_inside, p.length() < 0.9, "{scale}");
        }
        let hit = query.contact_with_box(Vec3::default(), Vec3::new(scale, scale, scale), 0.0);
        assert!(
            hit.is_some_and(|h| h.penetration_depth.is_finite()),
            "{scale}: {hit:?}"
        );
    }
    // One triangle far away, and all others where they were. At the very end of the numbers a ball of one
    // is nothing beside it, but there still has to be an answer.
    let (mut v, mut t) = ball();
    t.push([v.len(), v.len() + 1, v.len() + 2]);
    let far = Vec3::new(1e100, -1e100, 1e100);
    v.extend([far, far * 0.9, Vec3::new(1e100, 0.0, 0.0)]);
    let query = Query::from_triangles_f64(&v, &t, false).unwrap();
    let below = Vec3::new(0.0, 0.0, -3.0);
    let near = query.project_point(below, false).distance;
    assert!(
        (near - judge::closest(below, &v, &t)).abs() < 1e-12,
        "{near}"
    );
    *v.last_mut().unwrap() = Vec3::new(f64::MAX, -f64::MAX, f64::MAX);
    let query = Query::from_triangles_f64(&v, &t, false).unwrap();
    for p in [below, Vec3::new(1e300, 1e300, -1e300)] {
        assert!(query.project_point(p, false).distance.is_finite());
    }
    // Every triangle the same, and triangles without any size.
    let same = vec![[0, 1, 2]; 100];
    let query = Query::from_triangles_f64(&v[..3], &same, true).unwrap();
    assert_eq!(query.project_point(v[0] * 2.0, false).triangle_id, 0);
    let query = Query::from_triangles_f64(&[v[0]; 3], &same, true).unwrap();
    assert_eq!(
        query.project_point(v[0] * 2.0, false).distance,
        v[0].length()
    );
    assert!(
        query
            .cast_ray(v[0] * 2.0, -v[0], 9.0, false, RayCulling::TwoSided)
            .is_none()
    );
    assert!(query.contact_with_box(v[0], Vec3::default(), 0.0).is_some());
}

#[test]
fn pairs_of_two_meshes_are_all_whose_boxes_meet() {
    let ((a, s), (b, t)) = (ball(), placed(soup(), 0.8, Vec3::new(0.3, 0.1, 0.0)));
    let first = Query::from_triangles_f64(&a, &s, false).unwrap();
    let second = Query::from_triangles_f64(&b, &t, false).unwrap();
    let bounds = |v: &[Vec3], t: &[[usize; 3]]| -> Vec<_> {
        t.iter().map(|t| judge::bounds(&t.map(|i| v[i]))).collect()
    };
    let (s, t) = (bounds(&a, &s), bounds(&b, &t));
    let mut right = Vec::new();
    for (i, &s) in s.iter().enumerate() {
        for (k, _) in t
            .iter()
            .enumerate()
            .filter(|(_, t)| judge::boxes_meet(s, **t))
        {
            right.push((i as u32, k as u32));
        }
    }
    assert!(right.len() > 500, "{} pairs", right.len());
    assert_eq!(first.bvh_overlap_pairs(&second), right);
}
