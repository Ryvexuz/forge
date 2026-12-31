//! One square of the surface: convex polygons, the finer triangles that follow
//! the ground inside them, and the ways from each polygon to its neighbours.

use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use foundation::vec::{Vec2, Vec3};

use crate::geom::{closest_on_segment, flat, side};

pub(crate) const MAX_CORNERS: usize = 6;
/// An edge with nothing behind it.
pub(crate) const NO_NEIGHBOR: u16 = 0xffff;
/// An edge on the border of its tile; the low bits say which side.
pub(crate) const BORDER: u16 = 0x8000;

/// Names a polygon. It stops being valid when its tile is built again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct PolyRef(u64);

impl PolyRef {
    pub(crate) fn new(slot: u32, version: u16, poly: u16) -> Self {
        Self(u64::from(slot) << 32 | u64::from(version) << 16 | u64::from(poly))
    }

    pub(crate) fn slot(self) -> usize {
        (self.0 >> 32) as usize
    }

    pub(crate) fn version(self) -> u16 {
        (self.0 >> 16) as u16
    }

    pub(crate) fn poly(self) -> usize {
        usize::from(self.0 as u16)
    }
}

/// Spreads the numbers of polygons over a hash map. They are not chosen by anyone who would want
/// them to collide, so one multiplication is enough.
#[derive(Default, Clone, Copy)]
pub(crate) struct Spread(u64);

impl std::hash::Hasher for Spread {
    fn finish(&self) -> u64 {
        // The map takes the lowest bits for the place and the highest to compare.
        self.0 ^ self.0 >> 32
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }
    fn write_u32(&mut self, value: u32) {
        self.write_u64(u64::from(value));
    }
    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0 ^ value).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

pub(crate) type ByPoly<T> = HashMap<PolyRef, T, BuildHasherDefault<Spread>>;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Poly {
    /// Indices into the tile's vertices, counter-clockwise on the ground plane.
    pub corners: [u16; MAX_CORNERS],
    /// What lies behind the edge that starts at the same corner.
    pub neighbors: [u16; MAX_CORNERS],
    pub count: u8,
    pub area: u8,
}

impl Poly {
    pub(crate) fn count(&self) -> usize {
        usize::from(self.count)
    }
}

/// The finer triangles of one polygon.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Detail {
    pub first: u32,
    pub count: u32,
}

/// A way out of a polygon over part of one of its edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Portal {
    pub to: PolyRef,
    pub edge: u8,
    /// Area type of the polygon that it leads to, so that a search need not look there for it.
    pub area: u8,
    /// The end that is on the right of someone who leaves through it.
    pub right: Vec3,
    pub left: Vec3,
}

/// A [`Portal`] as a tile keeps it, in 16 bytes instead of 40.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Door {
    to: PolyRef,
    /// Vertices of the tile, or where the edge lies along that of another tile, places in `ends`.
    right: u16,
    left: u16,
    /// The edge, and [`ENDS`] for the second.
    edge: u8,
    area: u8,
}

const ENDS: u8 = 0x80;
/// So many of the finer triangles, one after the other, have a box around them.
pub(crate) const TOGETHER: usize = 8;

/// The ways out of all polygons of a tile.
#[derive(Debug, Clone, Default)]
pub(crate) struct Doors {
    /// `all[start[p]..start[p + 1]]` leave polygon `p`.
    start: Vec<u32>,
    all: Vec<Door>,
    ends: Vec<Vec3>,
}

impl Doors {
    /// What is added from now on leaves the next polygon.
    pub(crate) fn next(&mut self) {
        self.start.push(self.all.len() as u32);
    }

    /// Empty, with the memory of these for those that come instead: mostly as many.
    pub(crate) fn emptied(mut self) -> Self {
        self.start.clear();
        self.all.clear();
        self.ends.clear();
        self
    }

    pub(crate) fn shrink(&mut self) {
        self.start.shrink_to_fit();
        self.all.shrink_to_fit();
        self.ends.shrink_to_fit();
    }

    /// A way over the whole of an edge between two corners.
    pub(crate) fn whole(&mut self, to: PolyRef, edge: usize, area: u8, [right, left]: [u16; 2]) {
        self.all.push(Door {
            to,
            right,
            left,
            edge: edge as u8,
            area,
        });
    }

    /// A way over the part of an edge that lies along one of another tile.
    pub(crate) fn part(&mut self, to: PolyRef, edge: usize, area: u8, ends: [Vec3; 2]) {
        // A side has at most 512 columns, and hardly more edges on both sides of it.
        let first = self.ends.len() as u16;
        self.ends.extend(ends);
        self.all.push(Door {
            to,
            right: first,
            left: first + 1,
            edge: edge as u8 | ENDS,
            area,
        });
    }
}

/// What building a tile produces; everything else follows from it.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct TileData {
    /// The corners of the polygons, and after them the other points of the finer triangles.
    pub vertices: Vec<Vec3>,
    pub polys: Vec<Poly>,
    pub details: Vec<Detail>,
    pub detail_triangles: Vec<[u16; 3]>,
}

impl TileData {
    /// Takes the finer triangles of all polygons, one after the other. Points that are the same
    /// are kept once.
    pub(crate) fn follow(&mut self, triangles: &[[Vec3; 3]]) -> Result<(), String> {
        let bits = |at: Vec3| [at.x.to_bits(), at.y.to_bits(), at.z.to_bits()];
        // Looked up, never walked through.
        let mut known: HashMap<[u32; 3], u16, BuildHasherDefault<Spread>> = HashMap::default();
        for (index, &at) in self.vertices.iter().enumerate() {
            known.entry(bits(at)).or_insert(index as u16);
        }
        self.detail_triangles.reserve_exact(triangles.len());
        for triangle in triangles {
            let corners = triangle.map(|at| {
                *known.entry(bits(at)).or_insert_with(|| {
                    self.vertices.push(at);
                    (self.vertices.len() - 1) as u16
                })
            });
            if self.vertices.len() > usize::from(u16::MAX) {
                return Err("too many points in one tile".into());
            }
            self.detail_triangles.push(corners);
        }
        self.vertices.shrink_to_fit();
        Ok(())
    }

    fn places(&self, corners: &[u16; 3]) -> [Vec3; 3] {
        corners.map(|corner| self.vertices[usize::from(corner)])
    }

    /// The finer triangles of one polygon.
    pub(crate) fn ground(&self, poly: usize) -> impl Iterator<Item = [Vec3; 3]> + '_ {
        let Detail { first, count } = self.details[poly];
        let triangles = &self.detail_triangles[first as usize..][..count as usize];
        triangles.iter().map(|corners| self.places(corners))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Tile {
    pub coord: (i32, i32),
    /// Sum of the inputs it was built from.
    pub input_hash: u64,
    pub data: TileData,
    /// Lower and upper corner of each polygon.
    pub bounds: Vec<(Vec3, Vec3)>,
    /// Around every [`TOGETHER`] of the finer triangles, seen from above.
    boxes: Vec<[Vec2; 2]>,
    /// The edges on its sides: of which polygon, which one, and on which side.
    borders: Box<[(u16, u8, u8)]>,
    pub doors: Doors,
}

impl Tile {
    pub(crate) fn new(coord: (i32, i32), input_hash: u64, data: TileData) -> Self {
        let bounds = (0..data.polys.len())
            .map(|index| {
                let mut low = Vec3::splat(f32::MAX);
                let mut high = Vec3::splat(f32::MIN);
                let poly = &data.polys[index];
                for &corner in &poly.corners[..poly.count()] {
                    let at = data.vertices[usize::from(corner)];
                    low = low.min(at);
                    high = high.max(at);
                }
                for at in data.ground(index).flatten() {
                    low = low.min(at);
                    high = high.max(at);
                }
                (low, high)
            })
            .collect();
        let boxes = data.detail_triangles.chunks(TOGETHER).map(|triangles| {
            let places = triangles.iter().flat_map(|corners| data.places(corners));
            let first = [Vec2::splat(f32::MAX), Vec2::splat(f32::MIN)];
            let [low, high] = places
                .map(flat)
                .fold(first, |[low, high], at| [low.min(at), high.max(at)]);
            // A triangle counts as below what is just beside it.
            let slack = (high - low) * 1.0e-3 + Vec2::splat(1.0e-3);
            [low - slack, high + slack]
        });
        let mut borders = Vec::new();
        for (index, poly) in data.polys.iter().enumerate() {
            for (edge, &behind) in poly.neighbors[..poly.count()].iter().enumerate() {
                if behind != NO_NEIGHBOR && behind & BORDER != 0 {
                    borders.push((index as u16, edge as u8, (behind & 3) as u8));
                }
            }
        }
        Self {
            coord,
            input_hash,
            boxes: boxes.collect(),
            borders: borders.into(),
            data,
            bounds,
            doors: Doors::default(),
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        let data = &self.data;
        size_of::<Self>()
            + size_of_val(&data.vertices[..])
            + size_of_val(&data.polys[..])
            + size_of_val(&data.details[..])
            + size_of_val(&data.detail_triangles[..])
            + size_of_val(&self.bounds[..])
            + size_of_val(&self.boxes[..])
            + size_of_val(&self.borders[..])
            + size_of_val(&self.doors.start[..])
            + size_of_val(&self.doors.all[..])
            + size_of_val(&self.doors.ends[..])
    }

    pub(crate) fn corner(&self, poly: usize, corner: usize) -> Vec3 {
        self.data.vertices[usize::from(self.data.polys[poly].corners[corner])]
    }

    pub(crate) fn edge(&self, poly: usize, edge: usize) -> (Vec3, Vec3) {
        let next = edge + 1;
        let next = if next < self.data.polys[poly].count() {
            next
        } else {
            0
        };
        (self.corner(poly, edge), self.corner(poly, next))
    }

    /// The polygons that have an edge on a side of the tile, and which edge.
    pub(crate) fn border(&self, side: usize) -> impl Iterator<Item = (usize, usize)> + '_ {
        let edges = self.borders.iter();
        let edges = edges.filter(move |border| usize::from(border.2) == side);
        edges.map(|&(poly, edge, _)| (usize::from(poly), usize::from(edge)))
    }

    pub(crate) fn portals(&self, poly: usize) -> impl Iterator<Item = Portal> + '_ {
        let doors = &self.doors;
        let first = doors.start[poly] as usize;
        let end = doors.start[poly + 1] as usize;
        doors.all[first..end].iter().map(|door| {
            let places = if door.edge & ENDS == 0 {
                &self.data.vertices
            } else {
                &doors.ends
            };
            Portal {
                to: door.to,
                edge: door.edge & !ENDS,
                area: door.area,
                right: places[usize::from(door.right)],
                left: places[usize::from(door.left)],
            }
        })
    }

    /// The finer triangles of one polygon without most of those that lie in no box for which
    /// `wanted` is true.
    pub(crate) fn ground_in<'a>(
        &'a self,
        poly: usize,
        wanted: impl Fn([Vec2; 2]) -> bool + 'a,
    ) -> impl Iterator<Item = [Vec3; 3]> + 'a {
        let Detail { first, count } = self.data.details[poly];
        let (first, end) = (first as usize, (first + count) as usize);
        // Where there are few the boxes only cost time.
        let all = end - first <= TOGETHER;
        let groups = first / TOGETHER..end.div_ceil(TOGETHER);
        let groups = groups.filter(move |&group| all || wanted(self.boxes[group]));
        groups.flat_map(move |group| {
            let from = (group * TOGETHER).max(first);
            let to = ((group + 1) * TOGETHER).min(end);
            let triangles = &self.data.detail_triangles[from..to];
            triangles.iter().map(|corners| self.data.places(corners))
        })
    }

    /// Whether `point` is inside the polygon, seen from above.
    pub(crate) fn covers(&self, poly: usize, point: Vec2) -> bool {
        let count = self.data.polys[poly].count();
        (0..count).all(|edge| {
            let (a, b) = self.edge(poly, edge);
            side(flat(a), flat(b), point) >= -1.0e-5
        })
    }

    /// Height of the ground of polygon `poly` at `point`, which is inside it or
    /// on its edge.
    pub(crate) fn height(&self, poly: usize, point: Vec2) -> f32 {
        let around = |[low, high]: [Vec2; 2]| {
            point.x >= low.x && point.y >= low.y && point.x <= high.x && point.y <= high.y
        };
        for [a, b, c] in self.ground_in(poly, around) {
            let (a2, b2, c2) = (flat(a), flat(b), flat(c));
            let area = side(a2, b2, c2);
            if area.abs() > 1.0e-9 {
                let u = side(b2, c2, point) / area;
                let v = side(c2, a2, point) / area;
                let w = 1.0 - u - v;
                if u >= -1.0e-4 && v >= -1.0e-4 && w >= -1.0e-4 {
                    return a.y * u + b.y * v + c.y * w;
                }
            }
        }
        // Outside every triangle only by rounding: take the nearest edge.
        let mut nearest = (f32::MAX, 0.0);
        for [a, b, c] in self.data.ground(poly) {
            for (from, to) in [(a, b), (b, c), (c, a)] {
                let t = closest_on_segment(flat(from), flat(to), point);
                let at = from.lerp(to, t);
                let distance = flat(at).distance(point);
                if distance < nearest.0 {
                    nearest = (distance, at.y);
                }
            }
        }
        nearest.1
    }

    /// The point of the polygon's ground closest to `point`, and whether
    /// `point` is above or below the polygon.
    pub(crate) fn closest(&self, poly: usize, point: Vec3) -> (Vec3, bool) {
        self.closest_within(poly, point, f32::MAX)
            .unwrap_or((point, false))
    }

    /// The same, or `None` if it is further away than the root of `most`, seen from above. That
    /// is known before the height is.
    pub(crate) fn closest_within(
        &self,
        poly: usize,
        point: Vec3,
        most: f32,
    ) -> Option<(Vec3, bool)> {
        let over = flat(point);
        if self.covers(poly, over) {
            return Some((Vec3::new(point.x, self.height(poly, over), point.z), true));
        }
        let count = self.data.polys[poly].count();
        let mut nearest = (f32::MAX, over);
        for edge in 0..count {
            let (a, b) = self.edge(poly, edge);
            let t = closest_on_segment(flat(a), flat(b), over);
            let at = flat(a).lerp(flat(b), t);
            let distance = at.distance(over);
            if distance < nearest.0 {
                nearest = (distance, at);
            }
        }
        let at = nearest.1;
        if (at - over).length_sq() > most {
            return None;
        }
        Some((Vec3::new(at.x, self.height(poly, at), at.y), false))
    }
}
