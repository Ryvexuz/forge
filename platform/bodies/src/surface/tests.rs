//! What is common to both kinds of surface, against looking at every triangle.

use std::sync::Arc;

use threads::Pool;

use super::ray::Ray;
use super::{Height, Mesh, RayHit, Surface, normal};
use crate::math::{Aabb, Vec3};
use crate::shape::{Shape, ShapeError};
use crate::tree::tests::Dice;

/// Ground of `n` by `n` cells of one metre around the origin, each cut along a random diagonal.
pub(crate) fn ground(
    n: usize,
    dice: &mut Dice,
    height: impl Fn(f32, f32) -> f32,
) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let half = n as f32 * 0.5;
    let row = n as u32 + 1;
    let vertices = (0..row * row)
        .map(|i| {
            let (x, z) = ((i % row) as f32 - half, (i / row) as f32 - half);
            Vec3::new(x, height(x, z), z)
        })
        .collect();
    let mut triangles = Vec::new();
    for i in 0..(n * n) as u32 {
        let a = i / n as u32 * row + i % n as u32;
        let (b, c, d) = (a + 1, a + row, a + row + 1);
        if dice.below(2) == 0 {
            triangles.extend([[a, c, b], [d, b, c]]);
        } else {
            triangles.extend([[a, c, d], [a, d, b]]);
        }
    }
    (vertices, triangles)
}

fn soup(count: usize, dice: &mut Dice) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    let mut vertices = Vec::new();
    for _ in 0..count {
        let at = dice.vec(20.0);
        let size = dice.range(0.01, 3.0);
        vertices.extend([0; 3].map(|_| at + dice.vec(size)));
    }
    let triangles = (0..count as u32).map(|t| [3 * t, 3 * t + 1, 3 * t + 2]);
    (vertices, triangles.collect())
}

fn hills(columns: usize, rows: usize, dice: &mut Dice, holes: bool) -> Height {
    let heights: Vec<f32> = (0..columns * rows)
        .map(|_| {
            let open = holes && dice.below(20) == 0;
            if open {
                f32::NAN
            } else {
                dice.range(-1.0, 1.0)
            }
        })
        .collect();
    Height::new(&heights, columns, Vec3::new(40.0, 5.0, 30.0)).unwrap()
}

/// Whether a triangle and a box have a point in common, by cutting the one down to the other.
fn touches(area: &Aabb, corners: [Vec3; 3]) -> bool {
    let mut points: Vec<[f64; 3]> = corners.map(|p| p.to_array().map(f64::from)).to_vec();
    for axis in 0..3 {
        for (side, sign) in [(area.min, 1.0), (area.max, -1.0)] {
            let at = |p: &[f64; 3]| (p[axis] - f64::from(side.to_array()[axis])) * sign;
            let mut kept = Vec::new();
            for i in 0..points.len() {
                let (p, q) = (points[i], points[(i + 1) % points.len()]);
                let (a, b) = (at(&p), at(&q));
                if a >= 0.0 {
                    kept.push(p);
                }
                if (a >= 0.0) != (b >= 0.0) {
                    let part = a / (a - b);
                    kept.push([0, 1, 2].map(|i| p[i] + (q[i] - p[i]) * part));
                }
            }
            points = kept;
        }
    }
    !points.is_empty()
}

fn surfaces() -> Vec<Shape> {
    let mut dice = Dice::new(3);
    let (vertices, triangles) = soup(3000, &mut dice);
    let wild = Arc::new(Mesh::new(&vertices, &triangles).unwrap());
    let (vertices, triangles) = ground(40, &mut dice, |x, z| (x * z).abs().sqrt() * 0.3);
    let flat = Arc::new(Mesh::new(&vertices, &triangles).unwrap());
    let sheet = Arc::new(Mesh::two_sided(&vertices, &triangles, &[]).unwrap());
    let one = Vec3::ONE;
    let mut all = Vec::new();
    for (mesh, scale) in [
        (&sheet, one),
        (&sheet, Vec3::new(0.3, -1.0, -5.0)),
        (&wild, one),
        (&wild, Vec3::new(-2.0, 0.5, 1.0)),
        (&flat, one),
        (&flat, Vec3::new(0.3, -1.0, -5.0)),
    ] {
        let mesh = mesh.clone();
        all.push(Shape::Mesh { mesh, scale });
    }
    for holes in [false, true] {
        all.push(Shape::Height(Arc::new(hills(50, 37, &mut dice, holes))));
    }
    all
}

#[test]
fn a_box_finds_every_triangle_that_it_touches_and_few_others() {
    let mut dice = Dice::new(8);
    for shape in surfaces() {
        let surface = Surface::of(&shape).unwrap();
        let bounds = surface.bounds();
        let (mut found, mut touched) = (0, 0);
        for round in 0..60 {
            let size = bounds.max - bounds.min;
            let middle = (bounds.min + bounds.max) * 0.5;
            let half = Vec3::splat([0.0, 0.5, 4.0][round % 3]) + dice.vec(0.1).abs();
            let at = middle + dice.vec(0.5) * size;
            let area = Aabb::new(at - half, at + half);
            let mut near = Vec::new();
            surface.near(&area, &mut near);
            assert!(near.is_sorted_by(|a, b| a < b));
            let there = |t: &u32| !matches!(&shape, Shape::Height(h) if !h.is_there(*t));
            for t in (0..surface.triangles()).filter(there) {
                if touches(&area, surface.corners(t)) {
                    assert!(near.binary_search(&t).is_ok(), "{t} in {area:?}");
                    touched += 1;
                }
            }
            assert!(near.iter().all(there));
            found += near.len();
        }
        assert!(
            touched > 50 && found < touched * 6 / 5 + 20,
            "{found} {touched}"
        );
    }
}

#[test]
fn a_ray_meets_the_first_triangle_on_its_way() {
    let mut dice = Dice::new(9);
    for shape in surfaces() {
        let surface = Surface::of(&shape).unwrap();
        let bounds = surface.bounds();
        let size = bounds.max - bounds.min;
        let middle = (bounds.min + bounds.max) * 0.5;
        let mut met = 0;
        for round in 0..300 {
            let from = middle + dice.vec(0.7) * size;
            let to = middle + dice.vec(0.5) * size;
            // Also straight along an axis, where nothing changes in the others.
            let way = match round % 4 {
                0 => Vec3::Y * (to.y - from.y),
                1 => Vec3::X * (to.x - from.x),
                _ => to - from,
            };
            let ray = Ray::new(from, way);
            let mut most = 1.5;
            for t in 0..surface.triangles() {
                if !matches!(&shape, Shape::Height(h) if !h.is_there(t)) {
                    ray.closer(&mut most, &surface.corners(t));
                }
            }
            match surface.ray(from, way, 1.5) {
                None => assert_eq!(most, 1.5),
                Some(RayHit { part, normal, .. }) => {
                    assert!((part - most).abs() < 1e-4, "{part} {most}");
                    assert!(normal.dot(way) <= 0.0);
                    met += 1;
                }
            }
        }
        assert!(met > 30, "{met}");
    }
}

#[test]
fn no_ray_slips_through_between_two_triangles() {
    let mut dice = Dice::new(2);
    let (vertices, triangles) = ground(16, &mut dice, |x, z| 0.13 * x - 0.07 * z);
    let mesh = Arc::new(Mesh::new(&vertices, &triangles).unwrap());
    let scale = Vec3::new(1.1, 1.0, 0.7);
    let heights = [0.1f32; 17 * 17];
    let height = Height::new(&heights, 17, Vec3::new(17.6, 1.0, 11.2)).unwrap();
    let ramp = |p: Vec3| 0.13 * p.x / 1.1 - 0.07 * p.z / 0.7;
    let flat = |_: Vec3| 0.1;
    let all: [(Shape, &dyn Fn(Vec3) -> f32); 2] = [
        (Shape::Mesh { mesh, scale }, &ramp),
        (Shape::Height(Arc::new(height)), &flat),
    ];
    for (shape, height) in all {
        let surface = Surface::of(&shape).unwrap();
        for round in 0..20_000 {
            let mut to = dice.vec(7.0) * Vec3::new(1.1, 0.0, 0.7);
            // At corners and at edges.
            if round % 2 == 0 {
                to.x = (to.x / 1.1).round() * 1.1;
            }
            if round % 3 == 0 {
                to.z = (to.z / 0.7).round() * 0.7;
            }
            to.y = height(to);
            let from = if round % 5 == 0 { to } else { dice.vec(3.0) } + Vec3::Y * 9.0;
            let hit = surface.ray(from, (to - from) * 2.0, 1.0);
            assert!(hit.is_some_and(|hit| !hit.behind), "{from:?} {to:?}");
        }
    }
}

/// The walk from cell to cell leaves nothing out, also along the lines of the grid, through its corners,
/// from outside, from below and over far ground.
#[test]
fn a_ray_over_heights_meets_what_it_would_meet_among_all_triangles() {
    let mut dice = Dice::new(31);
    let (columns, rows) = (50, 37);
    let heights = (0..columns * rows).map(|_| match dice.below(50) {
        0 => f32::NAN,
        n if n < 15 => 0.0,
        15 => dice.range(-2.0, 2.0),
        _ => dice.range(-0.3, 0.3),
    });
    let heights: Vec<f32> = heights.collect();
    let mut met = 0;
    for cell in [0.5f32, 30.0] {
        let size = Vec3::new(49.0 * cell, cell, 36.0 * cell);
        let height = Height::new(&heights, columns, size).unwrap();
        let height = height.with_holes(|x, z| (x * 7 + z * 3).is_multiple_of(31));
        let surface = Surface::Height(&height);
        let mut all = Vec::new();
        let more = Vec3::splat(cell);
        let bounds = surface.bounds();
        height.each_triangle(&Aabb::new(bounds.min - more, bounds.max + more), |_, t| {
            all.push(t)
        });
        for round in 0..1500 {
            let mut place = |lines: bool| {
                let mut at = dice.vec(1.0) * Vec3::new(27.0, 2.5, 20.0);
                if lines {
                    // Between lines there is half a cell along x, as there are 49 of them.
                    (at.x, at.z) = (at.x.round() + 0.5, at.z.round());
                }
                at * cell
            };
            let (from, mut to) = (place(round % 3 == 0), place(round % 2 == 0));
            match round % 7 {
                0 => to.x = from.x,
                1 => to.z = from.z,
                2 => (to.x, to.z) = (from.x, from.z),
                3 => to.y = from.y,
                _ => {}
            }
            let ray = Ray::new(from, to - from);
            let mut most = 1.5;
            let known = all.iter().filter(|t| ray.closer(&mut most, t)).count() > 0;
            let hit = surface.ray(from, to - from, 1.5);
            assert_eq!(hit.is_some(), known, "{round}: {from:?} to {to:?}, {most}");
            met += usize::from(known);
            if let Some(hit) = hit {
                assert!((hit.part - most).abs() < 1e-4, "{round}: {hit:?} {most}");
            }
        }
    }
    assert!(met > 1000, "{met}");
}

/// Every edge that has something beyond it is found from there as well, unless it is only a part.
#[test]
fn what_is_beyond_an_edge_has_the_same_edge() {
    for shape in surfaces() {
        let surface = Surface::of(&shape).unwrap();
        let mut met = 0;
        let there = |t: &u32| !matches!(&shape, Shape::Height(h) if !h.is_there(*t));
        for t in (0..surface.triangles()).filter(there) {
            let p = surface.corners(t);
            for e in 0..3 {
                let Some((other, there)) = surface.beyond(t, e) else {
                    continue;
                };
                let q = surface.corners(other);
                assert_eq!((p[e], p[(e + 1) % 3]), (q[(there + 1) % 3], q[there]));
                assert_eq!(surface.beyond(other, there), Some((t, e)));
                met += 1;
            }
        }
        let edges = 3 * surface.triangles() as usize;
        match &shape {
            Shape::Mesh { mesh, .. } if mesh.triangles() > 3100 => {
                let sides = 1 + usize::from(mesh.both);
                assert_eq!(met, edges - sides * 4 * 40, "only the rim is open")
            }
            Shape::Height(h) if h.is_there(0) => assert!(met > edges / 2),
            _ => {}
        }
    }
}

#[test]
fn vertices_that_lie_together_are_one() {
    let mut dice = Dice::new(1);
    let (vertices, triangles) = ground(20, &mut dice, |x, _| x * 0.2);
    // Each triangle with its own three, a little off, and some that have no area.
    let mut own: Vec<Vec3> = Vec::new();
    for t in &triangles {
        own.extend(t.map(|v| vertices[v as usize] + dice.vec(2e-5)));
    }
    let mut all: Vec<[u32; 3]> = (0..triangles.len() as u32)
        .map(|t| [3 * t, 3 * t + 1, 3 * t + 2])
        .collect();
    all.extend([[0, 0, 1], [0, 1, 1], [0, 1, 0]]);
    all.push([1, 2, 0]);
    let mesh = Mesh::new(&own, &all).unwrap();
    assert_eq!(mesh.vertices.len(), vertices.len());
    assert_eq!(mesh.triangles() as usize, triangles.len());
    let open = mesh.beyond.iter().flatten().filter(|&&b| b == crate::NONE);
    assert_eq!(open.count(), 80);
}

/// A wide floor, and next to it a row of narrow triangles that shares only its ends with it.
#[test]
fn edges_that_meet_only_in_parts_belong_together() {
    let v = |x: f32, z: f32| Vec3::new(x, 0.0, z);
    let mut vertices = vec![v(0.0, 0.0), v(0.0, 4.0), v(4.0, 0.0)];
    let mut triangles = vec![[0, 1, 2]];
    for i in 0..5 {
        vertices.push(v(i as f32, 0.0));
        vertices.push(v(i as f32, -1.0));
    }
    for i in 0..4 {
        let a = 3 + 2 * i;
        triangles.extend([[a, a + 2, a + 1], [a + 3, a + 1, a + 2]]);
    }
    let mesh = Mesh::new(&vertices, &triangles).unwrap();
    let mut across = 0;
    let mut wide = None;
    for t in 0..mesh.triangles() {
        let p = mesh.corners(t);
        for e in 0..3 {
            let (a, b) = (p[e], p[(e + 1) % 3]);
            if a.z == 0.0 && b.z == 0.0 {
                let (other, _) = mesh.beyond(t, e).expect("the floor goes on");
                let q = mesh.corners(other);
                assert!(p.iter().chain(&q).any(|p| p.z == 4.0));
                assert!(q.iter().chain(&p).any(|p| p.z == -1.0));
                across += 1;
                wide = wide.or((a.distance(b) == 4.0).then_some(t));
            }
        }
    }
    assert_eq!(across, 5);
    assert!(wide.is_some());
}

/// A wall stands on a floor that goes on behind it, all sharing one edge.
#[test]
fn where_several_meet_the_next_one_in_front_counts() {
    let vertices = [
        Vec3::new(0.0, 0.0, 0.0),
        Vec3::new(0.0, 0.0, 1.0),
        Vec3::new(1.0, 0.0, 0.0),
        Vec3::new(-1.0, 0.0, 0.0),
        Vec3::new(0.0, 1.0, 0.0),
    ];
    // The right and the left floor, and both sides of the wall.
    let triangles = [[0, 1, 2], [1, 0, 3], [0, 1, 4], [1, 0, 4]];
    let mesh = Mesh::new(&vertices, &triangles).unwrap();
    for t in 0..mesh.triangles() {
        let p = mesh.corners(t);
        let edge = (0..3).find(|&e| {
            p[e].x == 0.0 && p[(e + 1) % 3].x == 0.0 && p[e].y == 0.0 && p[(e + 1) % 3].y == 0.0
        });
        let (other, _) = mesh.beyond(t, edge.unwrap()).unwrap();
        let q = mesh.corners(other);
        let tip = |p: &[Vec3; 3]| {
            p.iter()
                .fold(Vec3::ZERO, |s, p| s + Vec3::new(p.x, p.y, 0.0))
        };
        let (own, next) = (tip(&p), tip(&q));
        if own.y == 0.0 {
            assert_eq!(next, Vec3::Y, "from the floor up the wall");
        } else {
            // The side of the wall that looks to the right goes on in the right floor.
            assert_eq!(next, Vec3::X * normal(&p).x.signum());
        }
    }
}

#[test]
fn any_number_of_threads_builds_the_same_mesh() {
    let mut dice = Dice::new(6);
    let (mut vertices, mut triangles) = ground(90, &mut dice, |x, z| (x * 0.3).abs() + z * 0.1);
    let (more, others) = soup(6000, &mut dice);
    let first = vertices.len() as u32;
    vertices.extend(more);
    triangles.extend(others.iter().map(|t| t.map(|v| v + first)));
    let materials: Vec<u16> = (0..triangles.len()).map(|t| (t % 7) as u16).collect();
    let build = |pool: Pool| Mesh::on(&pool, &vertices, &triangles, &materials).unwrap();
    let one = build(Pool::one());
    assert!(one == build(Pool::new(3)) && one == build(Pool::new(6)));
    // Each has kept its own material and its own corners.
    let known: std::collections::BTreeSet<_> = (triangles.iter().zip(&materials))
        .map(|(t, m)| {
            (
                t.map(|v| vertices[v as usize].to_array().map(f32::to_bits)),
                *m,
            )
        })
        .collect();
    for t in 0..one.triangles() {
        let corners = one.corners(t).map(|p| p.to_array().map(f32::to_bits));
        assert!(known.contains(&(corners, one.material(t))));
    }
}

#[test]
fn a_sheet_has_a_front_on_both_sides_and_takes_no_more_memory() {
    let mut dice = Dice::new(4);
    let (vertices, triangles) = ground(8, &mut dice, |x, z| 0.1 * x * z);
    let of: Vec<u16> = (0..triangles.len() as u16).collect();
    let one = Mesh::with_materials(&vertices, &triangles, &of).unwrap();
    let sheet = Mesh::two_sided(&vertices, &triangles, &of).unwrap();
    assert_eq!(sheet.memory(), one.memory());
    assert_eq!(sheet.triangles(), 2 * one.triangles());
    for scale in [Vec3::ONE, Vec3::new(1.0, -2.0, 1.0)] {
        let surface = Surface::Mesh(&sheet, scale);
        for t in 0..one.triangles() {
            let (front, back) = (surface.corners(2 * t), surface.corners(2 * t + 1));
            assert_eq!(normal(&front), -normal(&back));
            let middle = (front[0] + front[1] + front[2]) / 3.0;
            for (number, corners) in [(2 * t, front), (2 * t + 1, back)] {
                let out = normal(&corners);
                let hit = surface.ray(middle + out, -out, 2.0).unwrap();
                assert_eq!((hit.triangle, hit.behind), (number, false));
                assert!((hit.normal - out).length() < 1e-6);
                let mut found = Vec::new();
                surface.add_materials(number, middle, &mut found);
                assert_eq!(found, [(one.material(t), 1.0)]);
            }
        }
    }
}

#[test]
fn a_mirrored_mesh_still_looks_outwards() {
    let mut dice = Dice::new(4);
    let (vertices, triangles) = ground(4, &mut dice, |_, _| 0.0);
    let mesh = Arc::new(Mesh::new(&vertices, &triangles).unwrap());
    for (x, y, z) in [
        (1.0, 1.0, 1.0),
        (-2.0, 1.0, 1.0),
        (-1.0, 1.0, -3.0),
        (1.0, -1.0, 1.0),
    ] {
        let (mesh, scale) = (mesh.clone(), Vec3::new(x, y, z));
        let shape = Shape::Mesh { mesh, scale };
        let surface = Surface::of(&shape).unwrap();
        for t in 0..surface.triangles() {
            assert_eq!(normal(&surface.corners(t)), Vec3::Y * y);
        }
        assert_eq!(shape.check(), Ok(()));
    }
    let flat = Shape::Mesh {
        mesh,
        scale: Vec3::new(1.0, 0.0, 1.0),
    };
    assert_eq!(flat.check(), Err(ShapeError::TooThin));
}

#[test]
fn heights_come_back_as_they_were_given() {
    let mut dice = Dice::new(12);
    let (columns, rows) = (35, 50);
    let heights: Vec<f32> = (0..columns * rows)
        .map(|_| dice.range(-20.0, 90.0))
        .collect();
    let height = Height::new(&heights, columns, Vec3::new(68.0, 0.5, 98.0)).unwrap();
    for t in 0..height.triangles() {
        for p in height.corners(t) {
            let (x, z) = ((p.x + 34.0) / 2.0, (p.z + 49.0) / 2.0);
            let given = heights[z.round() as usize * columns + x.round() as usize] * 0.5;
            assert!((given - p.y).abs() < 1e-3, "{given} {p:?}");
        }
        assert!(normal(&height.corners(t)).y > 0.0);
    }
    assert!(height.memory() < 3 * heights.len());
}

#[test]
fn an_open_cell_has_no_ground() {
    let height = Height::new(&[2.0; 25], 5, Vec3::new(4.0, 1.0, 4.0)).unwrap();
    let height = height.with_holes(|column, row| (column, row) == (1, 2));
    let shape = Shape::Height(Arc::new(height));
    let surface = Surface::of(&shape).unwrap();
    let down = |x, z| surface.ray(Vec3::new(x, 5.0, z), -Vec3::Y, 9.0);
    assert!(down(-0.5, 0.5).is_none());
    for (x, z) in [(0.5, 0.5), (-1.5, 0.5), (-0.5, -0.5), (-0.5, 1.5)] {
        assert_eq!(down(x, z).unwrap().part, 3.0);
    }
}

#[test]
fn what_is_no_surface_is_refused() {
    let v = [Vec3::ZERO, Vec3::X, Vec3::Z, Vec3::splat(f32::NAN)];
    let mesh = |v: &[Vec3], t: &[[u32; 3]]| Mesh::new(v, t).unwrap_err();
    assert_eq!(mesh(&v[..3], &[]), ShapeError::TooThin);
    assert_eq!(mesh(&v[..3], &[[0, 1, 3]]), ShapeError::WrongLists);
    assert_eq!(mesh(&v[..3], &[[0, 1, 1]]), ShapeError::TooThin);
    assert_eq!(mesh(&v, &[[0, 2, 1]]), ShapeError::NotFinite);
    let height = |h: &[f32], columns| Height::new(h, columns, Vec3::ONE).unwrap_err();
    assert_eq!(height(&[0.0; 6], 4), ShapeError::WrongLists);
    assert_eq!(height(&[0.0; 6], 1), ShapeError::WrongLists);
    assert_eq!(height(&[f32::NAN; 6], 3), ShapeError::TooThin);
    assert_eq!(height(&[f32::INFINITY; 6], 3), ShapeError::NotFinite);
}

/// Far out, huge and tiny ones.
#[test]
fn size_and_place_do_not_matter() {
    let mut dice = Dice::new(7);
    let (vertices, triangles) = ground(12, &mut dice, |x, z| (x + z) * 0.1);
    for (size, far) in [(1e-3, 0.0), (1.0, 3000.0), (1000.0, 1e5), (0.05, 20.0)] {
        let moved: Vec<Vec3> = (vertices.iter())
            .map(|&p| p * size + Vec3::splat(far))
            .collect();
        let mesh = Mesh::new(&moved, &triangles).unwrap();
        assert_eq!(mesh.triangles(), 288, "{size} {far}");
        let open = mesh.beyond.iter().flatten().filter(|&&b| b == crate::NONE);
        assert_eq!(open.count(), 48, "{size} {far}");
    }
}
