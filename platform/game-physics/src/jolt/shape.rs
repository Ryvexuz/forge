//! Level shapes to Jolt shapes, with the same rules as for Rapier's.

use crate::ground::{Grid, Post};
use crate::shape::{finite, positive};
use crate::types::{Error, Shape};
use foundation::quat::Quat;
use foundation::vec::Vec3;
use std::sync::Arc;

/// How far Jolt rounds the edges of a shape, at most: its own five centimetres would round a
/// piece of rubble into a pebble.
const ROUNDING: f32 = 0.02;
/// And at most this part of the thinnest way through it.
const PART_ROUNDED: f32 = 0.1;

pub(crate) type Made = Arc<jolt_bridge::Shape>;

fn rounding(half: f32) -> f32 {
    (half * PART_ROUNDED).min(ROUNDING)
}

fn made(shape: Option<jolt_bridge::Shape>, what: &'static str) -> Result<Made, Error> {
    shape.map(Arc::new).ok_or(Error::Invalid(what))
}

fn scaled(p: Vec3, scale: Vec3) -> Vec3 {
    Vec3::new(p.x * scale.x, p.y * scale.y, p.z * scale.z)
}

fn points(source: &[Vec3], scale: Vec3) -> Result<Vec<[f32; 3]>, Error> {
    source
        .iter()
        .map(|&p| {
            let p = scaled(p, scale);
            finite(p)
                .then(|| p.to_array())
                .ok_or(Error::Invalid("shape vertex"))
        })
        .collect()
}

fn hull(vertices: &[Vec3], scale: Vec3) -> Result<Made, Error> {
    let points = points(vertices, scale)?;
    let mut low = [f32::INFINITY; 3];
    let mut high = [f32::NEG_INFINITY; 3];
    for point in &points {
        for axis in 0..3 {
            low[axis] = low[axis].min(point[axis]);
            high[axis] = high[axis].max(point[axis]);
        }
    }
    let thin = (0..3).fold(f32::INFINITY, |thin, a| thin.min((high[a] - low[a]) / 2.0));
    let radius = rounding(thin.max(0.0));
    made(jolt_bridge::Shape::hull(&points, radius), "convex hull")
}

/// Triangles without volume. A body is kept from either side of a wall made of them, as with
/// Rapier; Jolt only looks at the front of a triangle, so each is given both ways round.
pub(crate) fn surface(vertices: &[Vec3], indices: &[[u32; 3]], scale: Vec3) -> Result<Made, Error> {
    let vertices = points(vertices, scale)?;
    let mut corners = indices.iter().flatten();
    if corners.any(|&i| i as usize >= vertices.len()) {
        return Err(Error::Invalid("triangle index"));
    }
    let both: Vec<[u32; 3]> = indices
        .iter()
        .flat_map(|&[a, b, c]| [[a, b, c], [a, c, b]])
        .collect();
    made(jolt_bridge::Shape::mesh(&vertices, &both), "triangle mesh")
}

/// The triangles of a grid of heights, cut as Rapier cuts them, facing up.
fn terrain(
    heights: &[f32],
    columns: usize,
    size: Vec3,
    holes: Option<&[bool]>,
) -> Result<Option<Made>, Error> {
    let rows = heights.len() / columns;
    let along = |i: usize, n: usize, size: f32| (i as f32 / (n - 1) as f32 - 0.5) * size;
    let points: Vec<[f32; 3]> = (0..rows)
        .flat_map(|row| {
            (0..columns).map(move |column| {
                [
                    along(column, columns, size.x),
                    heights[row * columns + column] * size.y,
                    along(row, rows, size.z),
                ]
            })
        })
        .collect();
    let mut triangles = Vec::with_capacity(2 * (rows - 1) * (columns - 1));
    for row in 0..rows - 1 {
        for column in 0..columns - 1 {
            if holes.is_some_and(|holes| holes[row * (columns - 1) + column]) {
                continue;
            }
            let at = |r: usize, c: usize| (r * columns + c) as u32;
            let (p00, p10) = (at(row, column), at(row + 1, column));
            let (p01, p11) = (at(row, column + 1), at(row + 1, column + 1));
            triangles.push([p00, p10, p01]);
            triangles.push([p10, p11, p01]);
        }
    }
    if triangles.is_empty() {
        return Ok(None);
    }
    made(jolt_bridge::Shape::mesh(&points, &triangles), "heightfield").map(Some)
}

/// Builds the shape at `scale`. `hollow` allows a surface without volume.
pub(crate) fn build(shape: &Shape, scale: Vec3, hollow: bool) -> Result<Made, Error> {
    let s = Vec3::new(scale.x.abs(), scale.y.abs(), scale.z.abs());
    match shape {
        Shape::Box(size) => {
            let half = [
                positive(size.x * s.x / 2.0)?,
                positive(size.y * s.y / 2.0)?,
                positive(size.z * s.z / 2.0)?,
            ];
            let thin = half[0].min(half[1]).min(half[2]);
            made(jolt_bridge::Shape::cuboid(half, rounding(thin)), "box")
        }
        Shape::Sphere { radius } => {
            let radius = positive(radius * s.x.max(s.y).max(s.z))?;
            made(jolt_bridge::Shape::sphere(radius), "sphere")
        }
        Shape::Capsule { radius, height } => {
            let r = positive(radius * s.x.max(s.z))?;
            let half = (positive(height * s.y)? / 2.0 - r).max(0.0);
            made(jolt_bridge::Shape::capsule(half, r), "capsule")
        }
        Shape::Cylinder { radius, height } => {
            let half = positive(height * s.y / 2.0)?;
            let r = positive(radius * s.x.max(s.z))?;
            let shape = jolt_bridge::Shape::cylinder(half, r, rounding(half.min(r)));
            made(shape, "cylinder")
        }
        Shape::ConvexHull(vertices) => hull(vertices, scale),
        Shape::TriMesh { vertices, indices } if hollow => surface(vertices, indices, scale),
        Shape::Mesh(mesh) if hollow => mesh.jolt_at(scale),
        Shape::TriMesh { vertices, .. } => hull(vertices, scale),
        Shape::Mesh(mesh) => hull(mesh.vertices(), scale),
        Shape::Heightfield {
            heights,
            columns,
            size,
        } => {
            let columns = *columns;
            let rows = heights.len().checked_div(columns).unwrap_or(0);
            if !hollow || rows < 2 || columns < 2 || rows * columns != heights.len() {
                return Err(Error::Invalid("heightfield"));
            }
            if heights.iter().any(|h| !h.is_finite()) {
                return Err(Error::Invalid("heightfield"));
            }
            let size = Vec3::new(
                positive(size.x * s.x)?,
                positive(size.y * s.y)?,
                positive(size.z * s.z)?,
            );
            terrain(heights, columns, size, None)?.ok_or(Error::Invalid("heightfield"))
        }
        Shape::Compound(parts) => {
            if parts.is_empty() {
                return Err(Error::Invalid("compound"));
            }
            let mut built = Vec::with_capacity(parts.len());
            for (position, turn, part) in parts {
                if matches!(
                    part,
                    Shape::Compound(_)
                        | Shape::TriMesh { .. }
                        | Shape::Mesh(_)
                        | Shape::Heightfield { .. }
                ) {
                    return Err(Error::Invalid("compound part"));
                }
                let place = scaled(*position, scale);
                if !finite(place) {
                    return Err(Error::Invalid("compound part"));
                }
                built.push((place.to_array(), turned(*turn), build(part, scale, false)?));
            }
            let parts: Vec<_> = built.iter().map(|(p, t, s)| (*p, *t, &**s)).collect();
            made(jolt_bridge::Shape::compound(&parts), "compound")
        }
        Shape::Ready(ready) => {
            if s != Vec3::ONE {
                return Err(Error::Invalid("scale of a ready shape"));
            }
            ready.jolt()
        }
    }
}

/// A turn as Jolt takes it, which must be of unit length. One that came out of a world goes back
/// in bit for bit.
pub(crate) fn turned(turn: Quat) -> [f32; 4] {
    let [x, y, z, w] = turn.to_xyzw();
    let square = x * x + y * y + z * z + w * w;
    if (square - 1.0).abs() < 1e-6 {
        return [x, y, z, w];
    }
    if !(square > 0.0 && square.is_finite()) {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let length = square.sqrt();
    [x / length, y / length, z / length, w / length]
}

/// A tile of the ground, as Jolt takes it.
#[derive(Clone)]
pub(crate) struct Tile {
    pub(crate) ground: Option<Made>,
    pub(crate) posts: Option<Made>,
}

impl Tile {
    pub(crate) fn new(grid: &Grid, posts: &[Post]) -> Result<Self, Error> {
        let size = Vec3::new(grid.size[0], 1.0, grid.size[1]);
        let ground = terrain(&grid.heights, grid.columns, size, Some(&grid.holes))?;
        Ok(Self {
            ground,
            posts: upright(posts)?,
        })
    }
}

/// The shape of all posts together.
pub(crate) fn upright(posts: &[Post]) -> Result<Option<Made>, Error> {
    let mut shapes = Vec::with_capacity(posts.len());
    for post in posts {
        crate::ground::sound(post)?;
        // It begins below the ground, so that there is no gap around its round end.
        let rise = (post.height - post.radius).max(0.0);
        let half = rise / 2.0;
        let shape = if half > 1e-4 {
            jolt_bridge::Shape::capsule(half, post.radius)
        } else {
            jolt_bridge::Shape::sphere(post.radius)
        };
        let middle = [post.at.x, post.at.y + half, post.at.z];
        shapes.push((middle, made(shape, "post")?));
    }
    if shapes.is_empty() {
        return Ok(None);
    }
    let parts: Vec<_> = shapes
        .iter()
        .map(|(p, s)| (*p, [0.0, 0.0, 0.0, 1.0], &**s))
        .collect();
    made(jolt_bridge::Shape::compound(&parts), "posts").map(Some)
}
