//! Any triangles, in a tree of small nodes with eight children each.
//!
//! What a triangle has beyond its edges follows the idea of Box3D's `mesh.c` (MIT, © Erin Catto):
//! it is found once when the mesh is built. Here it is the number of the other triangle instead of
//! an angle, so that it holds exactly and under any scale. The nodes, whose boxes are bytes within
//! the box of the node, are like those of Jolt (MIT, © Jorrit Rouwe).

use threads::Pool;

use super::build;
use super::ray::{Ray, RayHit};
use crate::NONE;
use crate::math::{Aabb, Vec3};
use crate::shape::ShapeError;
use crate::simd::{Wide, Wide3, on_widest};

/// Most triangles that one place of a node stands for.
pub(super) const LEAF: usize = 4;
/// Longest list of nodes still to visit. Each level adds seven at most, and [`build`] keeps the tree
/// flat enough.
pub(super) const WAITING: usize = 256;

/// Triangles that bodies can share, each at its own scale. Never changed once built.
#[derive(Debug, Clone, PartialEq)]
pub struct Mesh {
    pub(super) vertices: Vec<Vec3>,
    pub(super) corners: Vec<[u32; 3]>,
    /// For each edge four times the triangle on its other side plus the number of the edge there, or
    /// [`NONE`]. Edge `i` goes from corner `i` to the next.
    pub(super) beyond: Vec<[u32; 3]>,
    /// Empty if all are of the first.
    pub(super) materials: Vec<u16>,
    pub(super) nodes: Vec<Node>,
    pub(super) bounds: Aabb,
    /// Its triangles hold things on both sides. Then each has two numbers: twice its place in the
    /// lists for the front, and one more for the back, whose corners are read as 0, 2, 1.
    pub(super) both: bool,
}

/// A box, and up to eight smaller ones in it.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub(super) struct Node {
    /// The corner of its box, and how much one step of a byte is along each axis.
    pub low: [f32; 3],
    pub step: [f32; 3],
    /// The boxes in it as `min.x`, `min.y`, `min.z`, `max.x`, `max.y`, `max.z` of all eight, rounded
    /// outwards.
    pub boxes: [[u8; 8]; 6],
    /// The first of its nodes and the first of its triangles. Both lie one after the other in the
    /// order of the places that have them.
    pub node: u32,
    pub triangle: u32,
    /// How many triangles are at each place; [`INNER`] for a node, and 0 where nothing is.
    pub count: [u8; 8],
}

pub(super) const INNER: u8 = u8::MAX;

impl Node {
    /// The box at a place, as large as it is stored.
    #[inline(always)]
    pub fn side<W: Wide>(&self, side: usize) -> W {
        let axis = side % 3;
        let bytes = W::from_array(self.boxes[side].map(f32::from));
        W::all(self.low[axis]).add(W::all(self.step[axis]).mul(bytes))
    }
}

impl Mesh {
    /// Corners go against the clock seen from the front, which is the side that holds things.
    ///
    /// Vertices that lie together become one, triangles too thin to have a direction and second
    /// copies are left out, so numbers of triangles are not those of `triangles`. Large ones are
    /// built on all threads, with the same result for any number of them.
    pub fn new(vertices: &[Vec3], triangles: &[[u32; 3]]) -> Result<Self, ShapeError> {
        Self::with_materials(vertices, triangles, &[])
    }

    /// `materials` says for each triangle which of the collider's materials it is of.
    pub fn with_materials(
        vertices: &[Vec3],
        triangles: &[[u32; 3]],
        materials: &[u16],
    ) -> Result<Self, ShapeError> {
        Self::on(&Pool::shared(), vertices, triangles, materials)
    }

    /// Holds things on both sides: for leaves, cloth and walls that are a single sheet. It takes no
    /// more memory, but has twice as many triangles to look at.
    pub fn two_sided(
        vertices: &[Vec3],
        triangles: &[[u32; 3]],
        materials: &[u16],
    ) -> Result<Self, ShapeError> {
        let mut mesh = Self::with_materials(vertices, triangles, materials)?;
        mesh.both = true;
        Ok(mesh)
    }

    /// With the threads that shall build it.
    pub fn on(
        pool: &Pool,
        vertices: &[Vec3],
        triangles: &[[u32; 3]],
        materials: &[u16],
    ) -> Result<Self, ShapeError> {
        build::build(pool, vertices, triangles, materials)
    }

    pub fn bounds(&self) -> Aabb {
        self.bounds
    }

    /// Counts both sides if both hold things.
    pub fn triangles(&self) -> u32 {
        (self.corners.len() as u32) << u32::from(self.both)
    }

    /// Bytes that it takes.
    pub fn memory(&self) -> usize {
        size_of_val(&self.vertices[..])
            + size_of_val(&self.corners[..])
            + size_of_val(&self.beyond[..])
            + size_of_val(&self.materials[..])
            + size_of_val(&self.nodes[..])
    }

    #[inline]
    pub(super) fn corners(&self, triangle: u32) -> [Vec3; 3] {
        let (place, back) = self.place(triangle);
        let [a, b, c] = self.stored(place);
        if back { [a, c, b] } else { [a, b, c] }
    }

    #[inline]
    fn stored(&self, place: u32) -> [Vec3; 3] {
        self.corners[place as usize].map(|v| self.vertices[v as usize])
    }

    /// Where a triangle is in the lists, and whether its back is meant.
    #[inline]
    fn place(&self, triangle: u32) -> (u32, bool) {
        if self.both {
            (triangle >> 1, triangle & 1 != 0)
        } else {
            (triangle, false)
        }
    }

    #[inline]
    pub(super) fn beyond(&self, triangle: u32, edge: usize) -> Option<(u32, usize)> {
        let (place, back) = self.place(triangle);
        let mirrored = |edge: usize| if back { 2 - edge } else { edge };
        let code = self.beyond[place as usize][mirrored(edge)];
        if code == NONE {
            return None;
        }
        let other = ((code >> 2) << u32::from(self.both)) | u32::from(back);
        Some((other, mirrored((code & 3) as usize)))
    }

    #[inline]
    pub(super) fn material(&self, triangle: u32) -> u16 {
        let material = self.materials.get(self.place(triangle).0 as usize);
        material.copied().unwrap_or(0)
    }

    pub(super) fn has_materials(&self) -> bool {
        !self.materials.is_empty()
    }

    pub(super) fn near(&self, area: &Aabb, out: &mut Vec<u32>) {
        let begin = out.len();
        near(self, area, out);
        if self.both {
            let places = out.len();
            out.resize(2 * places - begin, 0);
            for i in (begin..places).rev() {
                let front = 2 * out[i];
                let to = 2 * i - begin;
                (out[to], out[to + 1]) = (front, front + 1);
            }
        }
    }

    pub(super) fn ray(&self, from: Vec3, way: Vec3, most: f32) -> Option<RayHit> {
        let mut hit = along(self, from, way, most)?;
        if self.both {
            let [a, b, c] = self.stored(hit.triangle);
            let back = (b - a).cross(c - a).dot(way) > 0.0;
            hit.triangle = 2 * hit.triangle + u32::from(back);
        }
        Some(hit)
    }
}

/// Calls `each` with the places of a node that `hit` has a bit for: whether it is a node, the number
/// of the first node or triangle, and how many triangles.
#[inline(always)]
fn places(node: &Node, hit: u32, mut each: impl FnMut(usize, bool, u32, u32)) {
    let (mut next, mut triangle) = (node.node, node.triangle);
    for (i, &count) in node.count.iter().enumerate() {
        let inner = count == INNER;
        if hit >> i & 1 != 0 {
            each(i, inner, if inner { next } else { triangle }, count.into());
        }
        if inner {
            next += 1;
        } else {
            triangle += u32::from(count);
        }
    }
}

on_widest! {
    fn near(mesh: &Mesh, area: &Aabb, out: &mut Vec<u32>) = near_wide;
}

#[inline(always)]
fn near_wide<W: Wide>(mesh: &Mesh, area: &Aabb, out: &mut Vec<u32>) {
    let begin = out.len();
    let (min, max) = (Wide3::<W>::all(area.min), Wide3::<W>::all(area.max));
    let mut waiting = [0u32; WAITING];
    let mut count = 1;
    while count > 0 {
        count -= 1;
        let node = &mesh.nodes[waiting[count] as usize];
        let hit = (node.side::<W>(0).at_most(max.x))
            .and(node.side::<W>(1).at_most(max.y))
            .and(node.side::<W>(2).at_most(max.z))
            .and(min.x.at_most(node.side(3)))
            .and(min.y.at_most(node.side(4)))
            .and(min.z.at_most(node.side(5)))
            .bits();
        let first = count;
        places(node, hit, |_, inner, at, triangles| {
            if inner {
                waiting[count] = at;
                count += 1;
            } else {
                out.extend(at..at + triangles);
            }
        });
        // The lowest number has to come next for the triangles to rise.
        waiting[first..count].reverse();
    }
    keep_near::<W>(area, out, begin, |t| mesh.stored(t));
}

/// Takes those triangles out again, from `begin` on, that a box around them or their plane keeps away
/// from the area.
#[inline(always)]
pub(super) fn keep_near<W: Wide>(
    area: &Aabb,
    out: &mut Vec<u32>,
    begin: usize,
    corners: impl Fn(u32) -> [Vec3; 3],
) {
    let middle = Wide3::<W>::all((area.min + area.max) * 0.5);
    let half = Wide3::<W>::all((area.max - area.min) * 0.5);
    let mut kept = begin;
    let mut at = begin;
    while at < out.len() {
        let some = (out.len() - at).min(8);
        let mut lanes = [[[0.0; 8]; 3]; 3];
        for i in 0..some {
            for (k, p) in corners(out[at + i]).into_iter().enumerate() {
                lanes[k][0][i] = p.x;
                lanes[k][1][i] = p.y;
                lanes[k][2][i] = p.z;
            }
        }
        let [a, b, c] = lanes.map(|[x, y, z]| {
            Wide3::new(W::from_array(x), W::from_array(y), W::from_array(z)) - middle
        });
        let inside = |a: W, b: W, c: W, half: W| {
            (a.min(b).min(c).at_most(half)).and(half.neg().at_most(a.max(b).max(c)))
        };
        let n = (b - a).cross(c - a);
        let reach = (n.x.abs().mul(half.x))
            .add(n.y.abs().mul(half.y))
            .add(n.z.abs().mul(half.z));
        // Rounding may not take away one that lies in a side of the area.
        let reach = reach.add(reach.mul(W::all(1e-5)));
        let hit = inside(a.x, b.x, c.x, half.x)
            .and(inside(a.y, b.y, c.y, half.y))
            .and(inside(a.z, b.z, c.z, half.z))
            .and(n.dot(a).abs().at_most(reach))
            .bits();
        for i in 0..some {
            out[kept] = out[at + i];
            kept += (hit >> i & 1) as usize;
        }
        at += some;
    }
    out.truncate(kept);
}

on_widest! {
    fn along(mesh: &Mesh, from: Vec3, way: Vec3, most: f32) -> Option<RayHit> = along_wide;
}

#[inline(always)]
fn along_wide<W: Wide>(mesh: &Mesh, from: Vec3, way: Vec3, most: f32) -> Option<RayHit> {
    let mut hit: Option<RayHit> = None;
    let mut most = most;
    // Infinity times zero is not a number, so what runs along a box gets something merely huge.
    let per = way.to_array().map(|d| {
        let huge = 1e30f32.copysign(d);
        if d.abs() > 1e-30 { 1.0 / d } else { huge }
    });
    let ray = Ray::new(from, way);
    let start = from.to_array();
    let mut waiting = [(0.0f32, 0u32); WAITING];
    let mut count = 1;
    while count > 0 {
        count -= 1;
        let (enter, at) = waiting[count];
        if enter > most {
            continue;
        }
        let node = &mesh.nodes[at as usize];
        let (mut enter, mut leave) = (W::zero(), W::all(most));
        for axis in 0..3 {
            let (from, per) = (W::all(start[axis]), W::all(per[axis]));
            let a = node.side::<W>(axis).sub(from).mul(per);
            let b = node.side::<W>(axis + 3).sub(from).mul(per);
            enter = enter.max(a.min(b));
            leave = leave.min(a.max(b));
        }
        // A little longer, so that rounding does not lose a flat box.
        let enter = enter.mul(W::all(0.999_999));
        let leave = leave.mul(W::all(1.000_001));
        let bits = enter.at_most(leave).bits();
        let enter = enter.to_array();
        let first = count;
        places(node, bits, |i, inner, at, triangles| {
            if inner {
                // The nearest goes to the end.
                let mut place = count;
                while place > first && waiting[place - 1].0 < enter[i] {
                    waiting[place] = waiting[place - 1];
                    place -= 1;
                }
                waiting[place] = (enter[i], at);
                count += 1;
            } else {
                for triangle in at..at + triangles {
                    if ray.closer(&mut most, &mesh.stored(triangle)) {
                        hit = Some(RayHit::new(most, triangle));
                    }
                }
            }
        });
    }
    hit
}
