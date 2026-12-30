//! Convex hulls: what they are made of. How they are built is in the same module, below.
//! Mass and the half-edges follow Box3D's `hull.c` (MIT, © Erin Catto).

mod build;
#[cfg(test)]
mod tests;

use foundation::vec::DVec3;

use crate::math::{Aabb, Mat3, Pose, Vec3, sin_cos};
use crate::shape::ShapeError;
use crate::tuning::MOST_HULL;

/// Half of an edge: the side that belongs to one face.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HalfEdge {
    /// The one after it around its face, against the clock seen from outside.
    pub next: u8,
    /// The other half.
    pub twin: u8,
    /// The corner it starts at.
    pub from: u8,
    pub face: u8,
}

/// Everything in front of it is outside: `normal · p > offset`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plane {
    pub normal: Vec3,
    pub offset: f32,
}

impl Plane {
    #[inline]
    pub fn distance(&self, p: Vec3) -> f32 {
        self.normal.dot(p) - self.offset
    }
}

/// A convex body with flat faces, never changed once built and shared by all that have it. A box is
/// one too. At most [`crate::tuning::MOST_HULL`] corners, faces and edges.
///
/// Half-edge `i ^ 1` is the twin of `i`, so every second one is an edge of its own.
#[derive(Debug, Clone, PartialEq)]
pub struct Hull {
    pub corners: Vec<Vec3>,
    pub edges: Vec<HalfEdge>,
    /// The first half-edge of each face.
    pub faces: Vec<u8>,
    pub planes: Vec<Plane>,
    /// One half-edge that starts at each corner.
    pub starts: Vec<u8>,
    /// Corners again, as `x`, `y` and `z` in eights; the last block repeats the last corner.
    pub wide_corners: Vec<[[f32; 8]; 3]>,
    /// Unit normals of the planes the same way.
    pub wide_normals: Vec<[[f32; 8]; 3]>,
    /// The two ends of every edge, as `x`, `y`, `z` and `x`, `y`, `z` in eights; the last edge fills
    /// up the last block.
    pub wide_edges: Vec<[[f32; 8]; 6]>,
    /// For every edge the cosine of the angle between the normals of its two faces.
    pub bends: Vec<f32>,
    /// Set for a box: half of its sides, centred on zero, with everything in the order of
    /// [`Hull::cube`]. Everything about boxes can then be quicker.
    pub cube: Option<Vec3>,
    pub bounds: Aabb,
    pub volume: f32,
    pub centre: Vec3,
    /// About `centre`, for a density of one.
    pub inertia: Mat3,
    /// Radius of the largest ball around `centre` that fits.
    pub inner: f32,
}

impl Hull {
    /// The corner that lies farthest along `way`; the first of several.
    #[inline]
    pub fn support(&self, way: Vec3) -> usize {
        let (mut best, mut far) = (0, f32::MIN);
        for (block, [x, y, z]) in self.wide_corners.iter().enumerate() {
            let along: [f32; 8] =
                std::array::from_fn(|i| way.x * x[i] + way.y * y[i] + way.z * z[i]);
            for (i, &along) in along.iter().enumerate() {
                if along > far {
                    (best, far) = (8 * block + i, along);
                }
            }
        }
        best
    }

    /// The face that looks most in the direction of `way`; the first of several.
    #[inline]
    pub fn support_face(&self, way: Vec3) -> usize {
        let (mut best, mut far) = (0, f32::MIN);
        for (i, plane) in self.planes.iter().enumerate() {
            let along = plane.normal.dot(way);
            if along > far {
                (best, far) = (i, along);
            }
        }
        best
    }

    /// The half-edges of a face, beginning with this one.
    #[inline]
    pub fn around(&self, first: u8) -> impl Iterator<Item = u8> + '_ {
        let mut edge = Some(first);
        std::iter::from_fn(move || {
            let e = edge?;
            let next = self.edges[e as usize].next;
            edge = (next != first).then_some(next);
            Some(e)
        })
    }

    /// Where a half-edge starts and ends.
    #[inline]
    pub fn ends(&self, edge: usize) -> (Vec3, Vec3) {
        let from = |e: usize| self.corners[self.edges[e].from as usize];
        (from(edge), from(edge ^ 1))
    }

    /// A box around zero with these half sides.
    ///
    /// Corner `i` is on the positive side of `x`, `y` and `z` where bit 0, 1 and 2 of `i` are set.
    /// Faces look to -x, +x, -y, +y, -z, +z. Edges `8 a` to `8 a + 7` run along axis `a`, the even
    /// ones up and the odd ones down; bit 1 and 2 say on which side of the next two axes they are.
    pub fn cube(half: Vec3) -> Result<Self, ShapeError> {
        if !half.is_finite() {
            return Err(ShapeError::NotFinite);
        }
        let h = half.to_array();
        if h.iter().any(|&h| h < LEAST_THICKNESS) {
            return Err(ShapeError::TooThin);
        }
        let side = |positive: bool| if positive { 1.0 } else { -1.0 };
        let corners = (0..8)
            .map(|i| half * Vec3::new(side(i & 1 != 0), side(i & 2 != 0), side(i & 4 != 0)))
            .collect();
        let planes = (0..6)
            .map(|f| {
                let mut normal = [0.0; 3];
                normal[f / 2] = side(f & 1 != 0);
                Plane {
                    normal: Vec3::from_array(normal),
                    offset: h[f / 2],
                }
            })
            .collect();
        let mut pairs = Vec::with_capacity(12);
        for axis in 0..3 {
            let (u, v) = ((axis + 1) % 3, (axis + 2) % 3);
            for i in 0..4 {
                let (on_u, on_v) = (i & 1, i >> 1);
                let low = on_u << u | on_v << v;
                let (face_u, face_v) = (2 * u + on_u, 2 * v + on_v);
                // Going up the axis, the face is on the left.
                let (left, right) = if on_u == on_v {
                    (face_u, face_v)
                } else {
                    (face_v, face_u)
                };
                pairs.push(Pair {
                    ends: [low as u8, (low | 1 << axis) as u8],
                    faces: [left as u8, right as u8],
                });
            }
        }
        let mut hull = Self::finish(corners, planes, &pairs)?;
        let square = half * half;
        hull.cube = Some(half);
        hull.volume = 8.0 * half.x * half.y * half.z;
        hull.centre = Vec3::ZERO;
        hull.inertia = Mat3::from_diagonal(
            Vec3::new(
                square.y + square.z,
                square.x + square.z,
                square.x + square.y,
            ) * (hull.volume / 3.0),
        );
        hull.inner = half.x.min(half.y).min(half.z);
        Ok(hull)
    }

    /// The smallest convex shape with all of `points` in it, in any order and with any of them twice
    /// or inside.
    ///
    /// Faces within rounding of one plane become one. If it would have more than [`MOST_HULL`]
    /// corners, faces or edges, it keeps the points that matter most and lies a little inside of the
    /// others.
    pub fn of(points: &[Vec3]) -> Result<Self, ShapeError> {
        let (corners, faces) = build::build(points)?;
        Self::from_faces(corners, &faces)
    }

    /// An upright prism around the y axis with its corners on a circle. It rolls in steps; a shape
    /// that is really round is better where that matters. At most 42 sides.
    pub fn cylinder(radius: f32, half_height: f32, sides: usize) -> Result<Self, ShapeError> {
        if !radius.is_finite() || !half_height.is_finite() {
            return Err(ShapeError::NotFinite);
        }
        if radius < LEAST_THICKNESS || half_height < LEAST_THICKNESS || sides < 3 {
            return Err(ShapeError::TooThin);
        }
        if 3 * sides > MOST_HULL {
            return Err(ShapeError::TooManyCorners);
        }
        let part = 2.0 * std::f32::consts::PI / sides as f32;
        let corners = (0..2 * sides)
            .map(|i| {
                let (sin, cos) = sin_cos((i / 2) as f32 * part);
                let y = if i % 2 == 0 {
                    -half_height
                } else {
                    half_height
                };
                Vec3::new(radius * cos, y, -radius * sin)
            })
            .collect();
        let low = |i: usize| (2 * (i % sides)) as u8;
        let mut faces: Vec<Vec<u8>> = (0..sides)
            .map(|i| vec![low(i), low(i + 1), low(i + 1) + 1, low(i) + 1])
            .collect();
        faces.push((0..sides).map(|i| low(i) + 1).collect());
        faces.push((0..sides).rev().map(low).collect());
        Self::from_faces(corners, &faces)
    }

    /// The same hull stretched by `scale` along its axes, where negative numbers mirror it, and then
    /// put into `pose`.
    pub fn scaled(&self, scale: Vec3, pose: &Pose) -> Result<Self, ShapeError> {
        let place = |p: Vec3| pose.point(p * scale);
        let mirrored = scale.x * scale.y * scale.z < 0.0;
        let faces: Vec<Vec<u8>> = self
            .faces
            .iter()
            .map(|&first| {
                let mut around: Vec<u8> = self
                    .around(first)
                    .map(|e| self.edges[e as usize].from)
                    .collect();
                if mirrored {
                    around.reverse();
                }
                around
            })
            .collect();
        if let Some(half) = self.cube
            && *pose == Pose::IDENTITY
        {
            return Self::cube((half * scale).abs());
        }
        Self::from_faces(self.corners.iter().map(|&p| place(p)).collect(), &faces)
    }

    /// From the corners of each face, against the clock seen from outside.
    fn from_faces(corners: Vec<Vec3>, faces: &[Vec<u8>]) -> Result<Self, ShapeError> {
        if corners.iter().any(|p| !p.is_finite()) {
            return Err(ShapeError::NotFinite);
        }
        if corners.len() > MOST_HULL || faces.len() > MOST_HULL {
            return Err(ShapeError::TooManyCorners);
        }
        if let Some(half) = centred_box(&corners) {
            return Self::cube(half);
        }
        let mut planes = Vec::with_capacity(faces.len());
        // Which face has an edge from the one corner to the other.
        let mut left = vec![u8::MAX; MOST_HULL * MOST_HULL];
        let sides = |around: &[u8]| {
            let next = around.iter().cycle().skip(1);
            let pairs: Vec<(u8, u8)> = around.iter().copied().zip(next.copied()).collect();
            pairs
        };
        for (f, around) in faces.iter().enumerate() {
            let at = |i: u8| DVec3::from(corners[i as usize]);
            let first = at(around[0]);
            let (mut square, mut middle) = (DVec3::ZERO, DVec3::ZERO);
            for (a, b) in sides(around) {
                square += (at(a) - first).cross(at(b) - first);
                middle += at(a) - first;
                left[a as usize * MOST_HULL + b as usize] = f as u8;
            }
            let length = square.length();
            if length.is_nan() || length <= 0.0 {
                return Err(ShapeError::TooThin);
            }
            let normal = square * (1.0 / length);
            let middle = first + middle * (1.0 / around.len() as f64);
            planes.push(Plane {
                normal: Vec3::from(normal),
                offset: normal.dot(middle) as f32,
            });
        }
        let mut pairs = Vec::new();
        for (f, around) in faces.iter().enumerate() {
            for (a, b) in sides(around) {
                let right = left[b as usize * MOST_HULL + a as usize];
                if right == u8::MAX {
                    return Err(ShapeError::Broken);
                }
                if a < b {
                    pairs.push(Pair {
                        ends: [a, b],
                        faces: [f as u8, right],
                    });
                }
            }
        }
        Self::finish(corners, planes, &pairs)
    }

    /// Puts together what is known once corners, faces and edges are.
    fn finish(corners: Vec<Vec3>, planes: Vec<Plane>, pairs: &[Pair]) -> Result<Self, ShapeError> {
        if corners.len() > MOST_HULL || planes.len() > MOST_HULL || pairs.len() > MOST_HULL {
            return Err(ShapeError::TooManyCorners);
        }
        let mut edges: Vec<HalfEdge> = Vec::with_capacity(2 * pairs.len());
        for pair in pairs {
            for side in 0..2 {
                let twin = (edges.len() ^ 1) as u8;
                edges.push(HalfEdge {
                    next: 0,
                    twin,
                    from: pair.ends[side],
                    face: pair.faces[side],
                });
            }
        }
        // At each corner of a face one edge of it begins.
        let mut begins = vec![u8::MAX; corners.len() * planes.len()];
        let mut faces = vec![u8::MAX; planes.len()];
        let mut starts = vec![u8::MAX; corners.len()];
        for (i, edge) in edges.iter().enumerate().rev() {
            begins[edge.face as usize * corners.len() + edge.from as usize] = i as u8;
            faces[edge.face as usize] = i as u8;
            starts[edge.from as usize] = i as u8;
        }
        for i in 0..edges.len() {
            let to = edges[i ^ 1].from as usize;
            edges[i].next = begins[edges[i].face as usize * corners.len() + to];
        }
        let sound = edges
            .iter()
            .all(|e| e.next != u8::MAX || edges.len() == 256)
            && !starts.contains(&u8::MAX)
            && !faces.contains(&u8::MAX)
            && corners.len() + planes.len() == pairs.len() + 2;
        if !sound {
            return Err(ShapeError::Broken);
        }
        let normals: Vec<Vec3> = planes.iter().map(|p| p.normal).collect();
        let ends = |side: usize| -> Vec<Vec3> {
            pairs
                .iter()
                .map(|p| corners[p.ends[side] as usize])
                .collect()
        };
        let (from, to) = (in_eights(&ends(0)), in_eights(&ends(1)));
        let first = corners[0];
        let mut hull = Self {
            wide_corners: in_eights(&corners),
            wide_normals: in_eights(&normals),
            wide_edges: from
                .iter()
                .zip(&to)
                .map(|(a, b)| [a[0], a[1], a[2], b[0], b[1], b[2]])
                .collect(),
            bends: pairs
                .iter()
                .map(|p| normals[p.faces[0] as usize].dot(normals[p.faces[1] as usize]))
                .collect(),
            cube: None,
            bounds: Aabb {
                min: corners.iter().fold(first, |m, &p| m.min(p)),
                max: corners.iter().fold(first, |m, &p| m.max(p)),
            },
            corners,
            edges,
            faces,
            planes,
            starts,
            volume: 0.0,
            centre: Vec3::ZERO,
            inertia: Mat3::ZERO,
            inner: 0.0,
        };
        hull.weigh()?;
        Ok(hull)
    }

    /// Volume, centre, inertia and [`Self::inner`], from a tetrahedron on each triangle of its faces.
    fn weigh(&mut self) -> Result<(), ShapeError> {
        // The first corner as the tip makes them small, which keeps precision far from zero.
        let tip = DVec3::from(self.corners[0]);
        let corner = |e: u8| DVec3::from(self.corners[self.edges[e as usize].from as usize]) - tip;
        let mut volume = 0.0;
        let mut centre = DVec3::ZERO;
        let (mut squares, mut products) = (DVec3::ZERO, DVec3::ZERO);
        let turned = |v: DVec3| DVec3::new(v.y, v.z, v.x);
        for &first in &self.faces {
            let mut edge = self.edges[first as usize].next;
            let a = corner(first);
            while self.edges[edge as usize].next != first {
                let next = self.edges[edge as usize].next;
                let (b, c) = (corner(edge), corner(next));
                let six = a.dot(b.cross(c));
                let sum = a + b + c;
                volume += six;
                centre += sum * six;
                for p in [a, b, c, sum] {
                    squares += p * p * six;
                    products += p * turned(p) * six;
                }
                edge = next;
            }
        }
        if volume.is_nan() || volume <= 0.0 {
            return Err(ShapeError::TooThin);
        }
        let centre = centre * (0.25 / volume);
        volume /= 6.0;
        // Moved from the tip to the centre.
        let squares = squares * (1.0 / 120.0) - centre * centre * volume;
        let products = products * (1.0 / 120.0) - centre * turned(centre) * volume;
        let (xy, yz, zx) = (-products.x as f32, -products.y as f32, -products.z as f32);
        self.volume = volume as f32;
        self.centre = Vec3::from(centre + tip);
        self.inertia = Mat3::from_cols(
            Vec3::new((squares.y + squares.z) as f32, xy, zx),
            Vec3::new(xy, (squares.x + squares.z) as f32, yz),
            Vec3::new(zx, yz, (squares.x + squares.y) as f32),
        );
        self.inner = self
            .planes
            .iter()
            .fold(f32::MAX, |r, p| r.min(-p.distance(self.centre)));
        if self.inner > 0.0 && self.volume > 0.0 {
            Ok(())
        } else {
            Err(ShapeError::TooThin)
        }
    }
}

/// Thinner than this cannot be simulated: half a side, in metres.
const LEAST_THICKNESS: f32 = 0.2 * crate::tuning::SLOP;

/// Half of the sides if these are the corners of a box around zero with its sides along the axes.
fn centred_box(corners: &[Vec3]) -> Option<Vec3> {
    let half = corners.first()?.abs();
    let mut seen = 0u32;
    for corner in corners {
        if corner.abs() != half {
            return None;
        }
        let side = |v: f32, bit: u32| if v > 0.0 { bit } else { 0 };
        seen |= 1 << (side(corner.x, 1) + side(corner.y, 2) + side(corner.z, 4));
    }
    (corners.len() == 8 && seen == 0xff).then_some(half)
}

/// An edge between two corners. The first face is on the left of the way from the first end to the
/// second, seen from outside.
struct Pair {
    ends: [u8; 2],
    faces: [u8; 2],
}

/// `x`, `y` and `z` of eight at a time; the last one fills up the last block.
fn in_eights(all: &[Vec3]) -> Vec<[[f32; 8]; 3]> {
    all.chunks(8)
        .map(|some| {
            let at = |i: usize| some[i.min(some.len() - 1)].to_array();
            std::array::from_fn(|axis| std::array::from_fn(|i| at(i)[axis]))
        })
        .collect()
}
