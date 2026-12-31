//! One square of the surface: convex polygons, the finer triangles that follow
//! the ground inside them, and the ways from each polygon to its neighbours.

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
    fn write_u64(&mut self, value: u64) {
        self.0 = (self.0 ^ value).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

pub(crate) type ByPoly<T> =
    std::collections::HashMap<PolyRef, T, std::hash::BuildHasherDefault<Spread>>;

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

/// What building a tile produces; everything else follows from it.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct TileData {
    pub vertices: Vec<Vec3>,
    pub polys: Vec<Poly>,
    pub details: Vec<Detail>,
    pub detail_triangles: Vec<[Vec3; 3]>,
}

#[derive(Debug, Clone)]
pub(crate) struct Tile {
    pub coord: (i32, i32),
    /// Sum of the inputs it was built from.
    pub input_hash: u64,
    pub data: TileData,
    /// Lower and upper corner of each polygon.
    pub bounds: Vec<(Vec3, Vec3)>,
    /// `portals[portal_start[p]..portal_start[p + 1]]` leave polygon `p`.
    pub portal_start: Vec<u32>,
    pub portals: Vec<Portal>,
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
                let detail = data.details[index];
                for triangle in
                    &data.detail_triangles[detail.first as usize..][..detail.count as usize]
                {
                    for &at in triangle {
                        low = low.min(at);
                        high = high.max(at);
                    }
                }
                (low, high)
            })
            .collect();
        Self {
            coord,
            input_hash,
            data,
            bounds,
            portal_start: Vec::new(),
            portals: Vec::new(),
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
            + size_of_val(&self.portal_start[..])
            + size_of_val(&self.portals[..])
    }

    pub(crate) fn corner(&self, poly: usize, corner: usize) -> Vec3 {
        self.data.vertices[usize::from(self.data.polys[poly].corners[corner])]
    }

    pub(crate) fn edge(&self, poly: usize, edge: usize) -> (Vec3, Vec3) {
        let next = (edge + 1) % self.data.polys[poly].count();
        (self.corner(poly, edge), self.corner(poly, next))
    }

    pub(crate) fn portals(&self, poly: usize) -> &[Portal] {
        let first = self.portal_start[poly] as usize;
        let end = self.portal_start[poly + 1] as usize;
        &self.portals[first..end]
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
        let detail = self.data.details[poly];
        let triangles =
            &self.data.detail_triangles[detail.first as usize..][..detail.count as usize];
        let mut nearest = (f32::MAX, 0.0);
        for &[a, b, c] in triangles {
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
            // Outside every triangle only by rounding: take the nearest edge.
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
