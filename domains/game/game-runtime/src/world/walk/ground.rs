//! What the surfaces of a level are built from: its colliders and its terrain as triangles, and
//! the boxes and ways that its `nav-volume` and `nav-link` lines lay over them.

use std::collections::BTreeMap;

use foundation::transform::Transform;
use foundation::vec::Vec3;
use game_physics::{Mesh, Post, hull_faces};
use game_script::space::scaled;
use live_link::level_document::{Body, Collider, NavLink, NavVolume, Shape};
use navigation::{Geometry, Link, Volume};

use super::super::ground::Ground;
use super::super::map::Area;

/// Sides of the round shapes. Walls this coarse stand at most 3% inside the real ones.
const SIDES: usize = 12;
/// How far a link's ends may be from the ground.
const SNAP: f32 = 1.0;

/// The room that a collider takes up, in its entity's own space after scaling.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Bounds {
    pub center: Vec3,
    pub half: Vec3,
}

impl Bounds {
    pub fn of(collider: &Collider, scale: Vec3, mesh: Option<&Mesh>) -> Self {
        let size = scale.abs();
        let largest = size.x.max(size.y).max(size.z);
        let offset = scaled(Vec3::from_array(collider.offset), scale);
        let (middle, half) = match &collider.shape {
            Shape::Box(sides) => (Vec3::ZERO, scaled(Vec3::from_array(*sides) * 0.5, size)),
            Shape::Sphere { radius } => (Vec3::ZERO, Vec3::splat(radius * largest)),
            // A character is as wide as it is wide, and as tall as it is scaled.
            Shape::Capsule { radius, height }
                if matches!(collider.body, Body::Character { .. }) =>
            {
                let radius = radius * size.x.max(size.z);
                let tall = (height * size.y).max(2.0 * radius);
                (Vec3::ZERO, Vec3::new(radius, tall * 0.5, radius))
            }
            Shape::Capsule { radius, height } => {
                let radius = radius * largest;
                let tall = (height * largest).max(2.0 * radius);
                (Vec3::ZERO, Vec3::new(radius, tall * 0.5, radius))
            }
            Shape::Mesh(_) => {
                let ends = mesh.and_then(Mesh::ends).unwrap_or_default();
                let [a, b] = ends.map(|v| scaled(v, scale));
                let (low, high) = (a.min(b), a.max(b));
                ((low + high) * 0.5, (high - low) * 0.5)
            }
        };
        Self {
            center: offset + middle,
            half,
        }
    }

    /// The bottom of the middle: where something with these bounds stands.
    pub fn feet(&self, at: Transform, upright: bool) -> Vec3 {
        let center = match upright {
            true => self.center,
            false => at.rotation.rotate_vec(self.center),
        };
        at.translation + center - Vec3::new(0.0, self.half.y, 0.0)
    }

    /// Its underside as a row of discs along its longest way over the ground: the middle and the radius of each.
    pub fn underside(&self, at: Transform, upright: bool) -> Vec<(Vec3, f32)> {
        const MOST: f32 = 8.0;
        let turn = |v: Vec3| match upright {
            true => v,
            false => at.rotation.rotate_vec(v),
        };
        let Vec3 { x, y, z } = self.half;
        let mut sides = [Vec3::X * x, Vec3::Y * y, Vec3::Z * z].map(turn);
        let along = |v: &Vec3| v.x.hypot(v.z);
        sides.sort_by(|a, b| along(b).total_cmp(&along(a)));
        let [long, wide, last] = sides;
        let (reach, radius) = (along(&long), along(&wide));
        if radius <= 0.0 {
            return Vec::new();
        }
        let steps = ((reach / radius).ceil() - 1.0).clamp(0.0, MOST - 1.0);
        let middle = at.translation + turn(self.center);
        let down = Vec3::Y * (wide.y.abs() + last.y.abs());
        let end = 1.0 - radius / reach;
        (0..=steps as u32)
            .map(|n| {
                let share = if steps > 0.0 {
                    (2.0 * n as f32 / steps - 1.0) * end
                } else {
                    0.0
                };
                let lean = Vec3::Y * (long.y.abs() * f32::from(steps == 0.0));
                (middle + long * share - down - lean, radius)
            })
            .collect()
    }

    /// The box around it that is turned as it is, as seen from above: its middle, the way to its right side,
    /// and half of its width, of its height and of its length.
    pub fn seen_from_above(&self, at: Transform, upright: bool) -> (Vec3, [f32; 2], Vec3) {
        let turn = |v: Vec3| match upright {
            true => v,
            false => at.rotation.rotate_vec(v),
        };
        let Vec3 { x, y, z } = self.half;
        let sides = [Vec3::X * x, Vec3::Y * y, Vec3::Z * z].map(turn);
        let along = |v: &Vec3| v.x.hypot(v.z);
        let longest = sides.iter().max_by(|a, b| along(a).total_cmp(&along(b)));
        let ahead = longest.map_or([0.0, 1.0], |v| [v.x, v.z].map(|c| c / along(v).max(1e-6)));
        let right = [ahead[1], -ahead[0]];
        let reach = |way: [f32; 2]| -> f32 {
            let parts = sides.iter().map(|v| (v.x * way[0] + v.z * way[1]).abs());
            parts.sum()
        };
        let high = sides.iter().map(|v| v.y.abs()).sum();
        let half = Vec3::new(reach(right), high, reach(ahead));
        (at.translation + turn(self.center), right, half)
    }

    /// How far around its middle it reaches along the ground.
    pub fn radius(&self) -> f32 {
        self.half.x.max(self.half.z)
    }
}

/// The triangles of a solid thing that stands at `at`, wound so that they face outward.
pub(super) fn solid(collider: &Collider, at: Transform, mesh: Option<&Mesh>) -> Option<Geometry> {
    let scale = at.scale;
    let size = scale.abs();
    let largest = size.x.max(size.y).max(size.z);
    let offset = scaled(Vec3::from_array(collider.offset), scale);
    let (mut vertices, mut triangles) = match &collider.shape {
        Shape::Box(sides) => boxed(scaled(Vec3::from_array(*sides) * 0.5, size)),
        Shape::Sphere { radius } => round(radius * largest, 0.0),
        Shape::Capsule { radius, height } => {
            let radius = radius * largest;
            round(radius, (height * largest * 0.5 - radius).max(0.0))
        }
        Shape::Mesh(_) => {
            let mesh = mesh?;
            let mesh = mesh.triangles();
            let vertices = mesh.vertices.iter().map(|&v| scaled(v, scale)).collect();
            let mut triangles = mesh.indices.clone();
            // Mirroring turns a model inside out.
            if scale.x * scale.y * scale.z < 0.0 {
                for triangle in &mut triangles {
                    triangle.swap(1, 2);
                }
            }
            (vertices, triangles)
        }
    };
    for vertex in &mut vertices {
        *vertex = at.translation + at.rotation.rotate_vec(*vertex + offset);
    }
    triangles.retain(|t| t.iter().all(|&i| (i as usize) < vertices.len()));
    Some(Geometry {
        vertices,
        triangles,
        areas: Vec::new(),
        // A model may be hollow on purpose, such as a house.
        solid: !matches!(collider.shape, Shape::Mesh(_)),
        bodies: Vec::new(),
    })
}

/// The pieces of something broken.
pub(super) fn rubble(hulls: &[Vec<Vec3>]) -> Geometry {
    let mut geometry = Geometry {
        solid: true,
        ..Geometry::default()
    };
    for (body, hull) in hulls.iter().enumerate() {
        let Some((corners, faces)) = hull_faces(hull) else {
            continue;
        };
        let first = geometry.vertices.len() as u32;
        geometry.vertices.extend(corners);
        let bodies = std::iter::repeat_n(body as u32, faces.len());
        geometry.bodies.extend(bodies);
        let faces = faces.into_iter().map(|face| face.map(|i| first + i));
        geometry.triangles.extend(faces);
    }
    geometry
}

fn boxed(half: Vec3) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    // Bit 0 of a corner's number says which side along x, bit 1 along y, bit 2 along z.
    let corners = (0..8u32)
        .map(|n| {
            let side = |bit: u32, h: f32| if n & bit == 0 { -h } else { h };
            Vec3::new(side(1, half.x), side(2, half.y), side(4, half.z))
        })
        .collect();
    let faces = [
        [2, 6, 7, 3],
        [0, 1, 5, 4],
        [1, 3, 7, 5],
        [0, 4, 6, 2],
        [4, 5, 7, 6],
        [0, 2, 3, 1],
    ];
    let triangles = faces
        .iter()
        .flat_map(|&[a, b, c, d]| [[a, b, c], [a, c, d]])
        .collect();
    (corners, triangles)
}

/// A sphere, or with `straight` above zero an upright capsule whose round ends are that far from
/// the middle.
fn round(radius: f32, straight: f32) -> (Vec<Vec3>, Vec<[u32; 3]>) {
    // Heights of the rings from the bottom to the top, as angles on the ball.
    let rings: [(f32, f32); 6] = [
        (-90.0, -straight),
        (-45.0, -straight),
        (0.0, -straight),
        (0.0, straight),
        (45.0, straight),
        (90.0, straight),
    ];
    let mut vertices = Vec::with_capacity(rings.len() * SIDES);
    for (angle, lift) in rings {
        let (up, out) = angle.to_radians().sin_cos();
        for side in 0..SIDES {
            let turn = side as f32 / SIDES as f32 * std::f32::consts::TAU;
            let (z, x) = turn.sin_cos();
            vertices.push(Vec3::new(
                x * out * radius,
                up * radius + lift,
                z * out * radius,
            ));
        }
    }
    let mut triangles = Vec::new();
    let number = |ring: usize, side: usize| (ring * SIDES + side % SIDES) as u32;
    for ring in 0..rings.len() - 1 {
        for side in 0..SIDES {
            let (a, b) = (number(ring, side), number(ring, side + 1));
            let (c, d) = (number(ring + 1, side + 1), number(ring + 1, side));
            triangles.push([a, d, c]);
            triangles.push([a, c, b]);
        }
    }
    (vertices, triangles)
}

/// The terrain, or the piece of it that lies over `square`.
pub(super) fn terrain(ground: &Ground, square: Option<Area>) -> Geometry {
    let (columns, rows) = (ground.columns, ground.rows);
    let mut geometry = Geometry::default();
    if columns < 2 || rows < 2 {
        return geometry;
    }
    let start = -0.5 * ground.size;
    // The squares of the grid that lie over a stretch.
    let range = |low: f32, high: f32, count: usize| {
        let step = ground.size / (count - 1) as f32;
        let first = ((low - start) / step).floor().max(0.0) as usize;
        let end = ((high - start) / step).ceil().max(0.0) as usize;
        first.min(count - 1)..end.min(count - 1)
    };
    let (across, down) = match square {
        Some(area) => (
            range(area.low[0], area.high[0], columns),
            range(area.low[1], area.high[1], rows),
        ),
        None => (0..columns - 1, 0..rows - 1),
    };
    for row in down {
        for column in across.clone() {
            let at = row * columns + column;
            let [a, b, c, d] =
                [at, at + columns, at + columns + 1, at + 1].map(|at| ground.point(at));
            for triangle in [[a, b, d], [b, c, d]] {
                let piece = match square {
                    Some(area) => clip(&triangle, area),
                    None => triangle.to_vec(),
                };
                let first = geometry.vertices.len() as u32;
                for n in 2..piece.len() as u32 {
                    geometry.triangles.push([first, first + n - 1, first + n]);
                }
                if piece.len() > 2 {
                    geometry.vertices.extend(piece);
                }
            }
        }
    }
    geometry
}

/// What stands on the ground, one body for each.
pub(super) fn posts(posts: &[Post]) -> Geometry {
    const SIDES: u32 = 8;
    let mut out = Geometry {
        solid: true,
        ..Geometry::default()
    };
    for (body, post) in (0..).zip(posts) {
        let first = out.vertices.len() as u32;
        // As wide as the round trunk at the corners and between them on average.
        let radius = post.radius * 1.04;
        for y in [post.at.y - post.radius, post.at.y + post.height] {
            for side in 0..SIDES {
                let (sin, cos) = (side as f32 / SIDES as f32 * std::f32::consts::TAU).sin_cos();
                let at = Vec3::new(post.at.x + cos * radius, y, post.at.z + sin * radius);
                out.vertices.push(at);
            }
        }
        for side in 0..SIDES {
            let next = (side + 1) % SIDES;
            let [a, b, c, d] = [side, next, next + SIDES, side + SIDES].map(|n| first + n);
            out.triangles.extend([[a, d, c], [a, c, b]]);
        }
        for side in 2..SIDES {
            let top = first + SIDES;
            out.triangles.push([top, top + side, top + side - 1]);
            out.triangles.push([first, first + side - 1, first + side]);
        }
        out.bodies.resize(out.triangles.len(), body);
    }
    out
}

/// The part of a triangle that lies over `area`, as a polygon wound the same way.
fn clip(triangle: &[Vec3; 3], area: Area) -> Vec<Vec3> {
    let mut polygon = triangle.to_vec();
    let sides = [
        (0, area.low[0], 1.0),
        (0, area.high[0], -1.0),
        (2, area.low[1], 1.0),
        (2, area.high[1], -1.0),
    ];
    for (axis, at, keep) in sides {
        let inside = |p: Vec3| (p.to_array()[axis] - at) * keep;
        let mut next = Vec::with_capacity(polygon.len() + 1);
        for (index, &from) in polygon.iter().enumerate() {
            let to = polygon[(index + 1) % polygon.len()];
            let (a, b) = (inside(from), inside(to));
            if a >= 0.0 {
                next.push(from);
            }
            if (a > 0.0 && b < 0.0) || (a < 0.0 && b > 0.0) {
                next.push(from.lerp(to, a / (a - b)));
            }
        }
        polygon = next;
    }
    polygon
}

/// The way of a `nav-link` line of an entity that stands at `at`.
pub(super) fn link(link: &NavLink, at: Transform, areas: &BTreeMap<String, u8>) -> Link {
    let end = at.translation
        + at.rotation
            .rotate_vec(scaled(Vec3::from_array(link.end), at.scale));
    let mut way = Link::new(at.translation, end);
    way.snap_radius = SNAP;
    way.bidirectional = !link.one_way;
    way.area = link
        .area
        .as_ref()
        .and_then(|name| areas.get(name).copied())
        .unwrap_or(navigation::GROUND);
    way.extra_cost = link.cost;
    way
}

/// The box of a `nav-volume` line of an entity that stands at `at`. It turns with the entity
/// around the vertical.
pub(super) fn volume(volume: &NavVolume, at: Transform, areas: &BTreeMap<String, u8>) -> Volume {
    let half = scaled(Vec3::from_array(volume.size) * 0.5, at.scale.abs());
    let forward = at.rotation.rotate_vec(Vec3::Z);
    let turn = forward.x.atan2(forward.z);
    let (sin, cos) = turn.sin_cos();
    let outline = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]]
        .map(|[x, z]| {
            let (x, z) = (x * half.x, z * half.z);
            [
                at.translation.x + x * cos + z * sin,
                at.translation.z - x * sin + z * cos,
            ]
        })
        .to_vec();
    Volume {
        outline,
        min_y: at.translation.y - half.y,
        max_y: at.translation.y + half.y,
        area: volume
            .area
            .as_ref()
            .map(|name| areas.get(name).copied().unwrap_or(navigation::GROUND)),
    }
}

#[cfg(test)]
mod tests {
    use foundation::quat::Quat;

    use super::*;

    fn outward(vertices: &[Vec3], triangles: &[[u32; 3]]) {
        for t in triangles {
            let [a, b, c] = t.map(|i| vertices[i as usize]);
            let normal = (b - a).cross(c - a);
            let middle = (a + b + c) * (1.0 / 3.0);
            assert!(
                normal.length() < 1e-6 || normal.dot(middle) > 0.0,
                "{a:?} {b:?} {c:?}"
            );
        }
    }

    #[test]
    fn solid_shapes_face_outward_and_the_ground_faces_up() {
        let (vertices, triangles) = boxed(Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(triangles.len(), 12);
        outward(&vertices, &triangles);
        let (vertices, triangles) = round(0.5, 0.0);
        outward(&vertices, &triangles);
        let (vertices, triangles) = round(0.5, 1.0);
        outward(&vertices, &triangles);

        let ground = Ground {
            size: 20.0,
            columns: 5,
            rows: 5,
            heights: vec![0.0; 25],
            surface: String::new(),
        };
        let whole = terrain(&ground, None);
        assert_eq!(whole.triangles.len(), 32);
        for t in &whole.triangles {
            let [a, b, c] = t.map(|i| whole.vertices[i as usize]);
            assert!((b - a).cross(c - a).y > 0.0);
        }
        // Squares of the level cut it into parts that do not overlap and leave nothing out,
        // also where they are smaller than the squares of the grid.
        let size = |geometry: &Geometry| -> f32 {
            let triangles = geometry.triangles.iter();
            triangles
                .map(|t| {
                    let [a, b, c] = t.map(|i| geometry.vertices[i as usize]);
                    (b - a).cross(c - a).length() * 0.5
                })
                .sum()
        };
        let parts: f32 = (-3..3)
            .flat_map(|x| (-3..3).map(move |z| Area::of_cell([x, z], 3.5)))
            .map(|area| size(&terrain(&ground, Some(area))))
            .sum();
        assert!((parts - 400.0).abs() < 0.1, "{parts}");
    }

    #[test]
    fn bounds_and_volumes_follow_the_entity() {
        let at = Transform::new(
            Vec3::new(1.0, 2.0, 3.0),
            Quat::from_axis_angle(Vec3::Y, std::f32::consts::FRAC_PI_2),
            Vec3::new(2.0, 1.0, 1.0),
        );
        let box_ = Collider::new(Shape::Box([2.0, 2.0, 4.0]), Body::Static);
        let bounds = Bounds::of(&box_, at.scale, None);
        assert_eq!(bounds.half, Vec3::new(2.0, 1.0, 2.0));
        assert_eq!(bounds.feet(at, false), Vec3::new(1.0, 1.0, 3.0));

        let line = NavVolume {
            size: [2.0, 1.0, 6.0],
            area: None,
        };
        let turned = volume(&line, at, &BTreeMap::new());
        let xs = turned.outline.iter().map(|p| p[0]);
        let low = xs.clone().fold(f32::MAX, f32::min);
        let high = xs.fold(f32::MIN, f32::max);
        assert!((low + 2.0).abs() < 1e-5 && (high - 4.0).abs() < 1e-5);
    }
}
