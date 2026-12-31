//! Our tree for rays, in place of Embree: eight boxes a node, eight triangles or hairs a leaf, and
//! copies of whole trees in it.
//!
//! What it follows:
//! - Wald, Benthin, Boulos 2008, "Getting Rid of Packets", and Embree (Apache-2.0,
//!   `kernels/bvh/bvh_traverser1.h`): one ray against eight boxes at once, nearest first
//! - Woop, Benthin, Wald 2013, "Watertight Ray/Triangle Intersection": all corners are moved to where
//!   the ray is the depth axis. Neighbours then have the same corner in the same place, bit for bit, and
//!   nothing passes between them. That needs products that are rounded each by itself, as ours are.
//! - Ize 2013, "Robust BVH Ray Traversal": how far rounding may be off in a box
//!
//! The nearest hit is the one with the smallest distance, and of equal ones that with the lowest copy
//! and number, so the answer does not depend on how the tree was made. How it is made: `tree_build.rs`.

use std::mem::MaybeUninit;
use std::ops::Range;

use gpu::compute_rt::GpuRtTriangle;
use threads::Pool;

use crate::hair::CompactHairSegment;
use crate::studio_bvh::CompactTriangle;
use crate::tree_build::{
    Bounds, DEEPEST, Item, LEAF, Part, Place, Shapes, build, cut_triangle, grow, slice_triangle,
};
#[cfg(not(target_arch = "x86_64"))]
use crate::wide::Plain;
use crate::wide::Wide;
#[cfg(target_arch = "x86_64")]
use crate::wide::{Avx2, Sse2, has_avx2};

pub const NONE: u32 = u32::MAX;

type V = [f32; 3];

/// Triangles by number.
pub trait Corners: Sync {
    fn count(&self) -> usize;
    fn corners(&self, id: usize) -> [V; 3];
}

impl Corners for [[V; 3]] {
    fn count(&self) -> usize {
        self.len()
    }
    fn corners(&self, id: usize) -> [V; 3] {
        self[id]
    }
}

impl Corners for [GpuRtTriangle] {
    fn count(&self) -> usize {
        self.len()
    }
    fn corners(&self, id: usize) -> [V; 3] {
        let t = &self[id];
        [
            t.p0,
            std::array::from_fn(|i| t.p0[i] + t.e1[i]),
            std::array::from_fn(|i| t.p0[i] + t.e2[i]),
        ]
    }
}

impl Corners for [CompactTriangle] {
    fn count(&self) -> usize {
        self.len()
    }
    fn corners(&self, id: usize) -> [V; 3] {
        self[id].v
    }
}

/// What the two highest bits of a link say; the others are a number of that kind.
const KIND: u32 = 3 << 30;
const NODE: u32 = 0;
const TRIANGLES: u32 = 1 << 30;
const HAIR: u32 = 2 << 30;
const COPY: u32 = 3 << 30;

#[derive(Debug, Clone, Copy)]
#[repr(C, align(64))]
struct Node {
    /// `low.x`, `high.x`, `low.y`, `high.y`, `low.z`, `high.z` of all eight. An empty place has a box that nothing meets.
    sides: [[f32; 8]; 6],
    links: [u32; 8],
}

const EMPTY_NODE: Node = Node {
    sides: [
        [f32::INFINITY; 8],
        [f32::NEG_INFINITY; 8],
        [f32::INFINITY; 8],
        [f32::NEG_INFINITY; 8],
        [f32::INFINITY; 8],
        [f32::NEG_INFINITY; 8],
    ],
    links: [NONE; 8],
};

impl Node {
    fn put(&mut self, place: usize, bounds: &Bounds, link: u32) {
        for axis in 0..3 {
            // A little wider, for what rounding does to parts of triangles and to rays in the plane of a side.
            let (low, high) = (bounds.low[axis], bounds.high[axis]);
            self.sides[2 * axis][place] = low - (low.abs() * 2.5e-7 + 1e-15);
            self.sides[2 * axis + 1][place] = high + (high.abs() * 2.5e-7 + 1e-15);
        }
        self.links[place] = link;
    }
}

/// Up to eight triangles. An empty place has corners that are not numbers, which nothing meets.
#[derive(Debug, Clone, Copy)]
#[repr(C, align(64))]
struct Triangles {
    corners: [[[f32; 8]; 3]; 3],
    /// How far a corner may be off. Scenes keep one corner and two edges, so the corners of neighbours
    /// differ by the last bit.
    step: [f32; 8],
    /// That times the size of the triangle: how far a ray may be on the wrong side of its longest edge,
    /// in what [`Line::triangles`] counts in.
    loose: [f32; 8],
    ids: [u32; 8],
}

impl Triangles {
    fn of(ids: &[u32], all: &(impl Corners + ?Sized)) -> Self {
        let mut out = Self {
            corners: [[[f32::NAN; 8]; 3]; 3],
            step: [0.0; 8],
            loose: [0.0; 8],
            ids: [NONE; 8],
        };
        for (i, &id) in ids.iter().enumerate() {
            out.ids[i] = id;
            let (mut bounds, mut far) = (Bounds::EMPTY, 0.0_f32);
            for (corner, p) in all.corners(id as usize).into_iter().enumerate() {
                for axis in 0..3 {
                    out.corners[corner][axis][i] = p[axis];
                    far = far.max(p[axis].abs());
                }
                bounds.add_point(p);
            }
            let long: f32 = (0..3)
                .map(|axis| bounds.high[axis] - bounds.low[axis])
                .sum();
            out.step[i] = 1.2e-7 * far;
            out.loose[i] = out.step[i] * long;
        }
        out
    }

    fn bounds(&self) -> Bounds {
        let mut bounds = Bounds::EMPTY;
        for i in (0..8).filter(|&i| self.ids[i] != NONE) {
            for corner in &self.corners {
                bounds.add_point(std::array::from_fn(|axis| corner[axis][i]));
            }
        }
        bounds
    }
}

/// Up to eight pieces of hair.
#[derive(Debug, Clone, Copy)]
#[repr(C, align(64))]
struct Hairs {
    ends: [[[f32; 8]; 3]; 2],
    /// The larger radius.
    thick: [f32; 8],
    ids: [u32; 8],
}

impl Hairs {
    fn of(ids: &[u32], all: &[CompactHairSegment]) -> Self {
        let mut out = Self {
            ends: [[[f32::NAN; 8]; 3]; 2],
            thick: [0.0; 8],
            ids: [NONE; 8],
        };
        for (i, &id) in ids.iter().enumerate() {
            let hair = &all[id as usize];
            out.ids[i] = id;
            out.thick[i] = hair.r0.max(hair.r1);
            for (end, p) in [hair.p0, hair.p1].into_iter().enumerate() {
                for axis in 0..3 {
                    out.ends[end][axis][i] = p[axis];
                }
            }
        }
        out
    }
}

/// A tree that stands somewhere else.
#[derive(Debug, Clone, Copy)]
#[repr(C, align(64))]
struct Copied {
    /// Rows of the matrix from the world to the tree.
    inverse: [[f32; 4]; 3],
    root: u32,
    number: u32,
}

impl Copied {
    /// A point (`one` is 1) or a direction (0) of the world as seen from the tree.
    #[inline(always)]
    fn turn(&self, v: V, one: f32) -> V {
        self.inverse
            .map(|m| m[0] * v[0] + m[1] * v[1] + m[2] * v[2] + m[3] * one)
    }
}

/// What a ray hit first.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Found {
    /// In lengths of the ray's direction.
    pub t: f32,
    /// How much of the second and of the third corner there is in it. For hair both are 0.
    pub u: f32,
    pub v: f32,
    pub id: u32,
    /// Which copy it belongs to, [`NONE`] for what stands in the world itself.
    pub copy: u32,
    pub hair: bool,
}

/// What counts as a hit. All triangles do by default, and no hair.
pub trait Ask {
    /// Whether a triangle counts, given the best hit so far. If so, only what comes before the distance
    /// that this gives is of interest from now on.
    #[inline(always)]
    fn triangle(&mut self, found: &Found, best: Option<&Found>) -> Option<f32> {
        is_nearer(found, best).then_some(found.t)
    }
    /// How far away a piece of hair is hit. It is only asked for those that are near the ray.
    #[inline(always)]
    fn hair(&mut self, _id: u32, _most: f32) -> Option<f32> {
        None
    }
}

/// Everything counts.
pub struct All;
impl Ask for All {}

#[derive(Debug, Clone, Default)]
pub struct Tree {
    nodes: Vec<Node>,
    triangles: Vec<Triangles>,
    hair: Vec<Hairs>,
    copies: Vec<Copied>,
    /// Where rays begin, [`NONE`] if there is nothing.
    root: Option<u32>,
    /// Nodes that one job can bring up to date by itself. The first range is for afterwards.
    parts: Vec<Range<usize>>,
}

struct CutTriangles<'a, C: ?Sized>(&'a C);

impl<C: Corners + ?Sized> Shapes for CutTriangles<'_, C> {
    fn cut(&self, item: &Item, axis: usize, at: f32) -> (Bounds, Bounds) {
        let (low, high) = cut_triangle(&self.0.corners(item.id() as usize), axis, at);
        within(item, low, high)
    }
    fn slice(&self, item: &Item, axis: usize, planes: &[f32], parts: &mut [Bounds]) {
        slice_triangle(&self.0.corners(item.id() as usize), axis, planes, parts);
    }
}

/// Both parts, no larger than what the item had left.
fn within(item: &Item, low: Bounds, high: Bounds) -> (Bounds, Bounds) {
    let mut both = [low, high];
    for part in &mut both {
        for i in 0..3 {
            part.low[i] = part.low[i].max(item.bounds().low[i]);
            part.high[i] = part.high[i].min(item.bounds().high[i]);
        }
    }
    let [low, high] = both;
    (low, high)
}

struct CutHair<'a>(&'a [CompactHairSegment]);

fn hair_bounds(hair: &CompactHairSegment) -> Bounds {
    let mut bounds = Bounds::EMPTY;
    for (p, r) in [(hair.p0, hair.r0), (hair.p1, hair.r1)] {
        bounds.add_point(p.map(|v| v - r));
        bounds.add_point(p.map(|v| v + r));
    }
    bounds
}

impl Shapes for CutHair<'_> {
    fn cut(&self, item: &Item, axis: usize, at: f32) -> (Bounds, Bounds) {
        let hair = &self.0[item.id() as usize];
        let thick = hair.r0.max(hair.r1);
        // The middle line on each side, as far as the hair is thick beyond the plane, and thickness around that.
        let part = |at: f32, below: bool| {
            let mut bounds = Bounds::EMPTY;
            let (a, b) = (hair.p0, hair.p1);
            for p in [a, b] {
                if (p[axis] <= at) == below {
                    bounds.add_point(p);
                }
            }
            if (a[axis] <= at) != (b[axis] <= at) {
                let part = ((at - a[axis]) / (b[axis] - a[axis])).clamp(0.0, 1.0);
                bounds.add_point(std::array::from_fn(|i| a[i] + (b[i] - a[i]) * part));
            }
            for i in 0..3 {
                bounds.low[i] -= thick;
                bounds.high[i] += thick;
            }
            bounds
        };
        let (mut low, mut high) = (part(at + thick, true), part(at - thick, false));
        low.high[axis] = low.high[axis].min(at);
        high.low[axis] = high.low[axis].max(at);
        within(item, low, high)
    }

    fn slice(&self, item: &Item, axis: usize, planes: &[f32], parts: &mut [Bounds]) {
        let hair = &self.0[item.id() as usize];
        let thick = hair.r0.max(hair.r1);
        let (a, b) = if hair.p0[axis] <= hair.p1[axis] {
            (hair.p0, hair.p1)
        } else {
            (hair.p1, hair.p0)
        };
        let (begin, long) = (a[axis], b[axis] - a[axis]);
        let last = planes.len();
        for (i, part) in parts.iter_mut().enumerate() {
            // The middle line as far as the hair is thick beyond both planes, and thickness around that.
            let from = if i == 0 {
                f32::NEG_INFINITY
            } else {
                planes[i - 1]
            };
            let to = if i == last { f32::INFINITY } else { planes[i] };
            for (at, flat) in [(from - thick, 0.0), (to + thick, 1.0)] {
                let share = if long > 0.0 {
                    ((at - begin) / long).clamp(0.0, 1.0)
                } else {
                    flat
                };
                part.add_point(std::array::from_fn(|k| a[k] + (b[k] - a[k]) * share));
            }
            for k in 0..3 {
                part.low[k] -= thick;
                part.high[k] += thick;
            }
            part.low[axis] = part.low[axis].max(from);
            part.high[axis] = part.high[axis].min(to);
        }
    }
}

struct Uncut;
impl Shapes for Uncut {
    fn cut(&self, item: &Item, _axis: usize, _at: f32) -> (Bounds, Bounds) {
        (*item.bounds(), *item.bounds())
    }
    fn slice(&self, item: &Item, _axis: usize, _planes: &[f32], parts: &mut [Bounds]) {
        parts.fill(*item.bounds());
    }
}

impl Tree {
    /// How many more pieces there may be for each triangle, because some are cut.
    const SPARE: f32 = 0.25;

    /// A tree of triangles. `bends` is for those that [`Self::refit`] moves: they are not cut.
    pub fn of_triangles(all: &(impl Corners + ?Sized), bends: bool, pool: &Pool) -> Self {
        let mut tree = Self::default();
        tree.root = tree.add_triangles(all, bends, pool);
        tree
    }

    /// A tree of hair and triangles. Their numbers are apart from each other, see [`Found::hair`].
    pub fn of_hair_and_triangles(
        hair: &[CompactHairSegment],
        all: &(impl Corners + ?Sized),
        pool: &Pool,
    ) -> Self {
        let mut tree = Self::default();
        let triangles = tree.add_triangles(all, false, pool);
        let hair = tree.add_hair(hair, pool);
        tree.root = tree.join(triangles.into_iter().chain(hair).collect());
        tree
    }

    /// The triangles of the world, and copies of meshes with the matrix (rows) that places each.
    pub fn of_scene<C: Corners + ?Sized>(
        world: &C,
        meshes: &[&C],
        copies: &[(u32, [f32; 12])],
        pool: &Pool,
    ) -> Self {
        let mut tree = Self::default();
        let mut tops: Vec<u32> = tree.add_triangles(world, false, pool).into_iter().collect();
        let roots: Vec<Option<u32>> = meshes
            .iter()
            .map(|mesh| tree.add_triangles(*mesh, false, pool))
            .collect();
        tops.extend(tree.add_copies(&roots, copies, pool));
        tree.root = tree.join(tops);
        tree
    }

    fn add_triangles(
        &mut self,
        all: &(impl Corners + ?Sized),
        bends: bool,
        pool: &Pool,
    ) -> Option<u32> {
        let items = items(all.count(), pool, |id| {
            let mut bounds = Bounds::EMPTY;
            all.corners(id)
                .into_iter()
                .for_each(|p| bounds.add_point(p));
            bounds
        });
        let spare = if bends {
            0
        } else {
            (items.len() as f32 * Self::SPARE) as usize
        };
        let parts = build(items, &CutTriangles(all), spare, pool);
        self.add_parts(
            &parts,
            TRIANGLES,
            |tree| &mut tree.triangles,
            |ids| Triangles::of(ids, all),
            pool,
        )
    }

    fn add_hair(&mut self, all: &[CompactHairSegment], pool: &Pool) -> Option<u32> {
        let items = items(all.len(), pool, |id| hair_bounds(&all[id]));
        let spare = items.len();
        let parts = build(items, &CutHair(all), spare, pool);
        self.add_parts(
            &parts,
            HAIR,
            |tree| &mut tree.hair,
            |ids| Hairs::of(ids, all),
            pool,
        )
    }

    /// Puts what was built behind what is there. Gives the link to its first node.
    fn add_parts<L: Copy + Send + Sync>(
        &mut self,
        parts: &[Part],
        kind: u32,
        leaves: impl Fn(&mut Self) -> &mut Vec<L>,
        leaf: impl Fn(&[u32]) -> L + Sync,
        pool: &Pool,
    ) -> Option<u32> {
        if parts.is_empty() {
            return None;
        }
        // Leaves lie in the order in which the nodes name them.
        let leaves_of = |i: usize| {
            parts[i]
                .nodes
                .iter()
                .flatten()
                .filter_map(|(_, place)| match place {
                    Place::Leaf(from, count) => Some(*from as usize..(from + count) as usize),
                    _ => None,
                })
        };
        let node_counts: Vec<usize> = parts.iter().map(|part| part.nodes.len()).collect();
        let leaf_counts: Vec<usize> = pool.each(parts.len(), |i| leaves_of(i).count());
        let first_nodes = begins(self.nodes.len(), &node_counts);
        let all_leaves = leaves(self);
        let first_leaves = begins(all_leaves.len(), &leaf_counts);
        grow(all_leaves, &leaf_counts, pool, |i, room| {
            for (ids, room) in leaves_of(i).zip(room) {
                room.write(leaf(&parts[i].ids[ids]));
            }
        });
        grow(&mut self.nodes, &node_counts, pool, |i, room| {
            let mut leaf = first_leaves[i] as u32;
            for (places, room) in parts[i].nodes.iter().zip(room) {
                let mut node = EMPTY_NODE;
                for (at, (bounds, place)) in places.iter().enumerate() {
                    let link = match place {
                        Place::Nothing => continue,
                        Place::Node(n) => NODE | (first_nodes[i] as u32 + n),
                        Place::Part(n) => NODE | first_nodes[*n as usize] as u32,
                        Place::Leaf(..) => {
                            leaf += 1;
                            kind | (leaf - 1)
                        }
                    };
                    node.put(at, bounds, link);
                }
                room.write(node);
            }
        });
        self.parts.extend(
            first_nodes
                .iter()
                .zip(&node_counts)
                .map(|(&from, count)| from..from + count),
        );
        Some(NODE | first_nodes[0] as u32)
    }

    /// The box around everything below a node.
    fn bounds_of(&self, node: u32) -> Bounds {
        let node = &self.nodes[(node & !KIND) as usize];
        let mut bounds = Bounds::EMPTY;
        for i in 0..8 {
            bounds.add(&place_bounds(node, i));
        }
        bounds
    }

    fn add_copies(
        &mut self,
        roots: &[Option<u32>],
        copies: &[(u32, [f32; 12])],
        pool: &Pool,
    ) -> Option<u32> {
        let first = self.copies.len() as u32;
        let mut items: Vec<Item> = Vec::with_capacity(copies.len());
        for (number, (mesh, matrix)) in copies.iter().enumerate() {
            let Some(root) = roots.get(*mesh as usize).copied().flatten() else {
                continue;
            };
            // Something flat as paper cannot be turned back, and has nothing to hit from the side.
            let Some(inverse) = invert(matrix) else {
                continue;
            };
            let node = &self.nodes[(root & !KIND) as usize];
            let mut bounds = Bounds::EMPTY;
            for i in (0..8).filter(|&i| node.links[i] != NONE) {
                bounds.add(&moved(&place_bounds(node, i), matrix));
            }
            items.push(Item::new(bounds, self.copies.len() as u32 - first));
            self.copies.push(Copied {
                inverse,
                root,
                number: number as u32,
            });
        }
        let boxes: Vec<Bounds> = items.iter().map(|item| *item.bounds()).collect();
        self.add_copy_parts(&build(items, &Uncut, 0, pool), first, &boxes)
    }

    /// Leaves with several copies become nodes, as each copy needs a box.
    fn add_copy_parts(&mut self, parts: &[Part], first: u32, boxes: &[Bounds]) -> Option<u32> {
        if parts.is_empty() {
            return None;
        }
        let counts: Vec<usize> = parts.iter().map(|part| part.nodes.len()).collect();
        let first_nodes = begins(self.nodes.len(), &counts);
        self.nodes
            .resize(self.nodes.len() + counts.iter().sum::<usize>(), EMPTY_NODE);
        for (i, part) in parts.iter().enumerate() {
            for (n, places) in part.nodes.iter().enumerate() {
                let mut node = EMPTY_NODE;
                for (at, (bounds, place)) in places.iter().enumerate() {
                    let link = match place {
                        Place::Nothing => continue,
                        Place::Node(n) => NODE | (first_nodes[i] as u32 + n),
                        Place::Part(n) => NODE | first_nodes[*n as usize] as u32,
                        Place::Leaf(from, count) => {
                            let ids = &part.ids[*from as usize..(from + count) as usize];
                            if let [one] = ids {
                                COPY | (first + one)
                            } else {
                                let mut below = EMPTY_NODE;
                                for (k, id) in ids.iter().enumerate() {
                                    below.put(k, &boxes[*id as usize], COPY | (first + id));
                                }
                                self.nodes.push(below);
                                NODE | (self.nodes.len() as u32 - 1)
                            }
                        }
                    };
                    node.put(at, bounds, link);
                }
                self.nodes[first_nodes[i] + n] = node;
            }
        }
        Some(NODE | first_nodes[0] as u32)
    }

    /// One tree out of several.
    fn join(&mut self, tops: Vec<u32>) -> Option<u32> {
        if tops.len() < 2 {
            return tops.first().copied();
        }
        let mut node = EMPTY_NODE;
        for (i, &top) in tops.iter().enumerate() {
            node.put(i, &self.bounds_of(top), top);
        }
        self.nodes.push(node);
        Some(NODE | (self.nodes.len() as u32 - 1))
    }

    /// Moves the corners of all triangles of a tree of nothing else, and makes every box fit again.
    pub fn refit(&mut self, all: &(impl Corners + ?Sized), pool: &Pool) {
        pool.change(&mut self.triangles, 512, |leaf| {
            let count = leaf.ids.iter().filter(|&&id| id != NONE).count();
            *leaf = Triangles::of(&leaf.ids[..count], all);
        });
        let (above, parts) = self
            .parts
            .split_first()
            .map_or((0..0, &[][..]), |(a, b)| (a.clone(), b));
        let triangles = &self.triangles;
        // Whatever a node leads to lies behind it, and below a part there is only that part.
        let fit = |nodes: &mut [Node], first: usize, outside: &dyn Fn(usize) -> Bounds| {
            for at in (0..nodes.len()).rev() {
                let (before, behind) = nodes.split_at_mut(at + 1);
                let node = &mut before[at];
                for place in 0..8 {
                    let link = node.links[place];
                    if link == NONE {
                        continue;
                    }
                    let number = (link & !KIND) as usize;
                    let bounds = match link & KIND {
                        TRIANGLES => triangles[number].bounds(),
                        _ => match number
                            .checked_sub(first + at + 1)
                            .and_then(|n| behind.get(n))
                        {
                            Some(below) => whole(below),
                            None => outside(number),
                        },
                    };
                    node.put(place, &bounds, link);
                }
            }
        };
        let end = above.end;
        let (top, mut rest) = self.nodes.split_at_mut(end);
        let mut pieces = Vec::with_capacity(parts.len());
        for part in parts {
            let (piece, behind) = rest.split_at_mut(part.len());
            pieces.push((part.start, piece));
            rest = behind;
        }
        let bounds = pool.map(pieces, |(first, nodes)| {
            fit(nodes, first, &|_| Bounds::EMPTY);
            (first, whole(&nodes[0]))
        });
        fit(top, above.start, &|number| {
            let at = bounds.binary_search_by_key(&number, |b| b.0);
            at.map_or(Bounds::EMPTY, |at| bounds[at].1)
        });
    }

    #[must_use]
    pub fn memory_bytes(&self) -> usize {
        self.nodes.capacity() * size_of::<Node>()
            + self.triangles.capacity() * size_of::<Triangles>()
            + self.hair.capacity() * size_of::<Hairs>()
            + self.copies.capacity() * size_of::<Copied>()
    }

    /// The nearest hit from `least` to `most` lengths of `dir`.
    #[inline]
    #[must_use]
    pub fn closest(&self, from: V, dir: V, least: f32, most: f32) -> Option<Found> {
        self.closest_of(from, dir, least, most, &mut All)
    }

    /// Whether there is any hit from `least` to `most` lengths of `dir`.
    #[inline]
    #[must_use]
    pub fn blocked(&self, from: V, dir: V, least: f32, most: f32) -> bool {
        self.blocked_of(from, dir, least, most, &mut All)
    }

    /// [`Self::closest`] among what `ask` lets count.
    #[inline]
    pub fn closest_of(
        &self,
        from: V,
        dir: V,
        least: f32,
        most: f32,
        ask: &mut impl Ask,
    ) -> Option<Found> {
        let (root, ray) = (self.root?, (from, dir, least, most));
        #[cfg(target_arch = "x86_64")]
        {
            #[target_feature(enable = "avx2,bmi1,lzcnt,popcnt")]
            fn avx2(
                tree: &Tree,
                root: u32,
                ray: (V, V, f32, f32),
                ask: &mut impl Ask,
            ) -> Option<Found> {
                nearest::<Avx2, true>(tree, root, ray, NONE, ask)
            }
            if has_avx2() {
                // SAFETY: the processor has just said that it can.
                unsafe { avx2(self, root, ray, ask) }
            } else {
                nearest::<Sse2, true>(self, root, ray, NONE, ask)
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        nearest::<Plain, true>(self, root, ray, NONE, ask)
    }

    /// [`Self::blocked`] by what `ask` lets count.
    #[inline]
    pub fn blocked_of(&self, from: V, dir: V, least: f32, most: f32, ask: &mut impl Ask) -> bool {
        let Some(root) = self.root else { return false };
        let ray = (from, dir, least, most);
        #[cfg(target_arch = "x86_64")]
        {
            #[target_feature(enable = "avx2,bmi1,lzcnt,popcnt")]
            fn avx2(tree: &Tree, root: u32, ray: (V, V, f32, f32), ask: &mut impl Ask) -> bool {
                meets::<Avx2, true>(tree, root, ray, NONE, ask)
            }
            if has_avx2() {
                // SAFETY: the processor has just said that it can.
                unsafe { avx2(self, root, ray, ask) }
            } else {
                meets::<Sse2, true>(self, root, ray, NONE, ask)
            }
        }
        #[cfg(not(target_arch = "x86_64"))]
        meets::<Plain, true>(self, root, ray, NONE, ask)
    }
}

/// Where each of several pieces begins that lie one behind the other.
fn begins(from: usize, counts: &[usize]) -> Vec<usize> {
    let mut at = from;
    let mut all = Vec::with_capacity(counts.len());
    for count in counts {
        all.push(at);
        at += count;
    }
    all
}

fn items(count: usize, pool: &Pool, bounds: impl Fn(usize) -> Bounds + Sync) -> Vec<Item> {
    const PIECE: usize = 8192;
    let mut all = Vec::new();
    let lengths: Vec<usize> = (0..count.div_ceil(PIECE))
        .map(|i| PIECE.min(count - i * PIECE))
        .collect();
    grow(&mut all, &lengths, pool, |piece, room| {
        for (i, room) in room.iter_mut().enumerate() {
            let id = piece * PIECE + i;
            room.write(Item::new(bounds(id), id as u32));
        }
    });
    all
}

fn place_bounds(node: &Node, place: usize) -> Bounds {
    let side = |side: usize| node.sides[side][place];
    Bounds {
        low: [side(0), side(2), side(4), 0.0],
        high: [side(1), side(3), side(5), 0.0],
    }
}

fn whole(node: &Node) -> Bounds {
    let mut bounds = Bounds::EMPTY;
    for i in 0..8 {
        bounds.add(&place_bounds(node, i));
    }
    bounds
}

/// The box around a box that a matrix moves.
fn moved(bounds: &Bounds, m: &[f32; 12]) -> Bounds {
    let mut out = Bounds::EMPTY;
    for corner in 0..8 {
        let p: V = std::array::from_fn(|i| {
            if corner >> i & 1 == 0 {
                bounds.low[i]
            } else {
                bounds.high[i]
            }
        });
        out.add_point(std::array::from_fn(|r| {
            m[4 * r] * p[0] + m[4 * r + 1] * p[1] + m[4 * r + 2] * p[2] + m[4 * r + 3]
        }));
    }
    // What rounding in here and in the way back may be off.
    for i in 0..3 {
        let slack = (out.low[i].abs().max(out.high[i].abs()) + (out.high[i] - out.low[i])) * 5e-7;
        out.low[i] -= slack;
        out.high[i] += slack;
    }
    out
}

/// Rows of the matrix that undoes `m`. Nothing if it is flat.
fn invert(m: &[f32; 12]) -> Option<[[f32; 4]; 3]> {
    let m: [f64; 12] = m.map(f64::from);
    let row = |r: usize| [m[4 * r], m[4 * r + 1], m[4 * r + 2]];
    let (a, b, c) = (row(0), row(1), row(2));
    let cross = |a: [f64; 3], b: [f64; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let columns = [cross(b, c), cross(c, a), cross(a, b)];
    let det = a[0] * columns[0][0] + a[1] * columns[0][1] + a[2] * columns[0][2];
    if det == 0.0 || !det.is_finite() {
        return None;
    }
    let at = [m[3], m[7], m[11]];
    Some(std::array::from_fn(|r| {
        let row = [
            columns[0][r] / det,
            columns[1][r] / det,
            columns[2][r] / det,
        ];
        let back = -(row[0] * at[0] + row[1] * at[1] + row[2] * at[2]);
        [row[0] as f32, row[1] as f32, row[2] as f32, back as f32]
    }))
}

/// The side across from one is the other of a pair.
const OTHER_SIDE: usize = 1;
const A_LITTLE_MORE: f32 = 1.000_000_6;

/// A ray, made ready for boxes and triangles.
struct Line<W> {
    from: [W; 3],
    /// One over the direction, for the sides of boxes that it comes to first, and a little more for the
    /// others: there are three roundings in each of the two.
    inverse: [W; 3],
    inverse_far: [W; 3],
    least: W,
    /// Which sides of a box it comes to first on each axis.
    near: [usize; 3],
    /// The axis it goes along the most, and the two others.
    axes: [usize; 3],
    /// What moves the ray onto the depth axis.
    shear: [W; 3],
}

impl<W: Wide> Line<W> {
    #[inline(always)]
    fn new(from: V, dir: V, least: f32) -> Self {
        let big = dir.map(f32::abs);
        let z = if big[0] > big[1] {
            if big[0] > big[2] { 0 } else { 2 }
        } else if big[1] > big[2] {
            1
        } else {
            2
        };
        static OTHERS: [(usize, usize); 3] = [(1, 2), (2, 0), (0, 1)];
        let (x, y) = OTHERS[z];
        // So large that a ray in the plane of a box's side is inside of it, see `Node::put`.
        let inverse = dir.map(|d| {
            if d.abs() < 1e-30 {
                1e30_f32.copysign(d)
            } else {
                1.0 / d
            }
        });
        let near = std::array::from_fn(|i| 2 * i + usize::from(inverse[i] < 0.0));
        let over = inverse[z];
        Self {
            from: from.map(W::all),
            inverse: inverse.map(W::all),
            inverse_far: inverse.map(|i| W::all(i * A_LITTLE_MORE)),
            least: W::all(least),
            near,
            axes: [x, y, z],
            shear: [W::all(dir[x] * over), W::all(dir[y] * over), W::all(over)],
        }
    }

    /// Which of the eight boxes the ray meets before `most`, and where.
    #[inline(always)]
    fn boxes(&self, node: &Node, most: f32) -> (u32, [f32; 8]) {
        let side = |side: usize, axis: usize, inverse: &[W; 3]| {
            W::from_array(&node.sides[side])
                .sub(self.from[axis])
                .mul(inverse[axis])
        };
        let near = |axis: usize| side(self.near[axis], axis, &self.inverse);
        let far = |axis: usize| side(self.near[axis] ^ OTHER_SIDE, axis, &self.inverse_far);
        let near = near(0).max(near(1)).max(near(2).max(self.least));
        let far = far(0)
            .min(far(1))
            .min(far(2).min(W::all(most * A_LITTLE_MORE)));
        (near.at_most(far).bits(), near.to_array())
    }

    /// Eight points as seen along the ray: across it, and how deep.
    #[inline(always)]
    fn seen(&self, points: impl Fn(usize) -> W) -> [W; 3] {
        let at = |axis: usize| points(axis).sub(self.from[axis]);
        let z = at(self.axes[2]);
        [
            at(self.axes[0]).sub(self.shear[0].mul(z)),
            at(self.axes[1]).sub(self.shear[1].mul(z)),
            z,
        ]
    }

    /// Which of the eight triangles the ray meets between `least` and `most`: where, and at which part of them.
    #[inline(always)]
    fn triangles(&self, leaf: &Triangles, most: f32) -> (u32, [W; 3]) {
        let [ax, ay, az] = self.seen(|axis| W::from_array(&leaf.corners[0][axis]));
        let [bx, by, bz] = self.seen(|axis| W::from_array(&leaf.corners[1][axis]));
        let [cx, cy, cz] = self.seen(|axis| W::from_array(&leaf.corners[2][axis]));
        // On which side of each edge the ray passes. Two triangles with the same edge get the same number
        // with the other sign.
        let a = cx.mul(by).sub(cy.mul(bx));
        let b = ax.mul(cy).sub(ay.mul(cx));
        let c = bx.mul(ay).sub(by.mul(ax));
        let zero = W::all(0.0);
        let (least, largest) = (a.min(b).min(c), a.max(b).max(c));
        let loose = W::from_array(&leaf.loose);
        let below = zero.sub(loose);
        let near = below.at_most(least).or(largest.at_most(loose));
        if near.bits() == 0 {
            return (0, [zero; 3]);
        }
        let det = a.add(b).add(c);
        // Beside an edge there is only something to hit if the triangle is much larger than that.
        let step = W::from_array(&leaf.step);
        let size = |v: W| v.max(zero.sub(v));
        let slack = |x: W, y: W| step.mul(size(x).add(size(y)));
        let (sa, sb, sc) = (
            slack(cx.sub(bx), cy.sub(by)),
            slack(ax.sub(cx), ay.sub(cy)),
            slack(bx.sub(ax), by.sub(ay)),
        );
        let all_above = a.add(sa).min(b.add(sb)).min(c.add(sc));
        let all_below = a.sub(sa).max(b.sub(sb)).max(c.sub(sc));
        let large = W::all(64.0);
        let inside = (zero.at_most(least).or(largest.at_most(zero)))
            .or(zero.at_most(all_above).and(loose.mul(large).at_most(det)))
            .or(all_below.at_most(zero).and(det.at_most(below.mul(large))))
            .bits();
        if inside == 0 {
            return (0, [zero; 3]);
        }
        let depth = a.mul(az).add(b.mul(bz)).add(c.mul(cz)).mul(self.shear[2]);
        let over = W::all(1.0).div(det);
        let t = depth.mul(over);
        // Seen from the side it has no surface: then `t` is not a number, or far too large.
        let there = self.least.at_most(t).and(t.at_most(W::all(most))).bits();
        (
            inside & there,
            [t, b.mul(over).max(zero), c.mul(over).max(zero)],
        )
    }

    /// Which of the eight pieces of hair are so near the ray that they may be hit.
    #[inline(always)]
    fn hair(&self, leaf: &Hairs) -> u32 {
        let [ax, ay, _] = self.seen(|axis| W::from_array(&leaf.ends[0][axis]));
        let [bx, by, _] = self.seen(|axis| W::from_array(&leaf.ends[1][axis]));
        let (ex, ey) = (bx.sub(ax), by.sub(ay));
        let long = ex.mul(ex).add(ey.mul(ey)).max(W::all(1e-37));
        let part = W::all(0.0).sub(ax.mul(ex).add(ay.mul(ey))).div(long);
        let part = part.max(W::all(0.0)).min(W::all(1.0));
        let (x, y) = (ax.add(ex.mul(part)), ay.add(ey.mul(part)));
        // Something looks wider across the depth axis than across the ray, by the length of a step along
        // it that goes 1 deep. This is at least that, without a root.
        let one = W::all(1.0);
        let half = W::all(0.500_01);
        let stretch = one.add(
            self.shear[0]
                .mul(self.shear[0])
                .add(self.shear[1].mul(self.shear[1]))
                .mul(half),
        );
        let thick = W::from_array(&leaf.thick).mul(stretch);
        // What rounding may be off where the ends are far from the ray's beginning.
        let far = ax.max(W::all(0.0).sub(ax)).max(ay.max(W::all(0.0).sub(ay)));
        let thick = thick.add(far.mul(W::all(4e-7)));
        x.mul(x).add(y.mul(y)).at_most(thick.mul(thick)).bits()
    }
}

/// So much may wait at once: seven places for each level, in the tree above and in a copy.
const STACK: usize = 7 * DEEPEST + 8;

/// Follows a ray to the nearest hit. `OUTSIDE` is for the world, from where it may go into copies.
#[inline(always)]
fn nearest<W: Wide, const OUTSIDE: bool>(
    tree: &Tree,
    root: u32,
    (from, dir, least, mut most): (V, V, f32, f32),
    copy: u32,
    ask: &mut impl Ask,
) -> Option<Found> {
    let line = Line::<W>::new(from, dir, least);
    // What waits: where the ray enters it in the upper half, which sorts like the number it is, and the link.
    let mut stack = [MaybeUninit::<u64>::uninit(); STACK];
    let mut waiting = 0;
    let mut best: Option<Found> = None;
    let mut link = root;
    loop {
        while link & KIND == NODE {
            let node = &tree.nodes[link as usize];
            let (mut met, near) = line.boxes(node, most);
            if met == 0 {
                link = NONE;
                break;
            }
            let first = met.trailing_zeros() as usize;
            met &= met - 1;
            if met == 0 {
                link = node.links[first];
                continue;
            }
            let entry = |i: usize| u64::from(near[i].to_bits()) << 32 | u64::from(node.links[i]);
            let mut nearest = entry(first);
            let begin = waiting;
            while met != 0 {
                let i = met.trailing_zeros() as usize;
                met &= met - 1;
                let mut other = entry(i);
                if other < nearest {
                    std::mem::swap(&mut other, &mut nearest);
                }
                // The farthest lies lowest.
                let mut at = waiting;
                // SAFETY: places from `begin` to `waiting` were written in this loop.
                while at > begin && unsafe { stack[at - 1].assume_init() } < other {
                    stack[at] = stack[at - 1];
                    at -= 1;
                }
                stack[at].write(other);
                waiting += 1;
            }
            link = nearest as u32;
        }
        if link != NONE {
            let number = (link & !KIND) as usize;
            match link & KIND {
                TRIANGLES => {
                    let leaf = &tree.triangles[number];
                    let (mut met, [t, u, v]) = line.triangles(leaf, most);
                    if met != 0 {
                        let (t, u, v) = (t.to_array(), u.to_array(), v.to_array());
                        while met != 0 {
                            let i = met.trailing_zeros() as usize;
                            met &= met - 1;
                            let found = Found {
                                t: t[i],
                                u: u[i],
                                v: v[i],
                                id: leaf.ids[i],
                                copy,
                                hair: false,
                            };
                            if let Some(t) = ask.triangle(&found, best.as_ref()) {
                                most = t;
                                best = Some(found);
                            }
                        }
                    }
                }
                HAIR => {
                    let leaf = &tree.hair[number];
                    let mut met = line.hair(leaf);
                    while met != 0 {
                        let i = met.trailing_zeros() as usize;
                        met &= met - 1;
                        let Some(t) = ask.hair(leaf.ids[i], most) else {
                            continue;
                        };
                        let found = Found {
                            t,
                            u: 0.0,
                            v: 0.0,
                            id: leaf.ids[i],
                            copy,
                            hair: true,
                        };
                        if is_nearer(&found, best.as_ref()) {
                            most = t;
                            best = Some(found);
                        }
                    }
                }
                _ if OUTSIDE => {
                    let other = &tree.copies[number];
                    let ray = (other.turn(from, 1.0), other.turn(dir, 0.0), least, most);
                    if let Some(found) =
                        nearest_of_copy::<W>(tree, other.root, ray, other.number, ask)
                        && is_nearer(&found, best.as_ref())
                    {
                        most = found.t;
                        best = Some(found);
                    }
                }
                _ => {}
            }
        }
        // The next one that begins before the best hit.
        loop {
            if waiting == 0 {
                return best;
            }
            waiting -= 1;
            // SAFETY: everything below `waiting` was written.
            let next = unsafe { stack[waiting].assume_init() };
            if f32::from_bits((next >> 32) as u32) <= most {
                link = next as u32;
                break;
            }
        }
    }
}

#[inline(always)]
fn is_nearer(found: &Found, best: Option<&Found>) -> bool {
    best.is_none_or(|b| {
        found.t < b.t
            || (found.t == b.t && (found.hair, found.copy, found.id) < (b.hair, b.copy, b.id))
    })
}

/// A copy has no copies in it, so this ends.
#[inline(always)]
fn nearest_of_copy<W: Wide>(
    tree: &Tree,
    root: u32,
    ray: (V, V, f32, f32),
    copy: u32,
    ask: &mut impl Ask,
) -> Option<Found> {
    nearest::<W, false>(tree, root, ray, copy, ask)
}

/// Whether a ray hits anything. Where it would first is not asked, so nothing is put in order, and there is
/// little for the processor to guess.
#[inline(always)]
fn meets<W: Wide, const OUTSIDE: bool>(
    tree: &Tree,
    root: u32,
    (from, dir, least, most): (V, V, f32, f32),
    copy: u32,
    ask: &mut impl Ask,
) -> bool {
    let line = Line::<W>::new(from, dir, least);
    let mut stack = [MaybeUninit::<u32>::uninit(); STACK + 8];
    let mut waiting = 0;
    let mut link = root;
    // Whatever comes next of those that wait. All of the loop is one long chain otherwise.
    macro_rules! next {
        () => {
            if waiting == 0 {
                return false;
            }
            waiting -= 1;
            // SAFETY: everything below `waiting` was written.
            link = unsafe { stack[waiting].assume_init() };
        };
    }
    loop {
        while link & KIND == NODE {
            let node = &tree.nodes[link as usize];
            let (met, _) = line.boxes(node, most);
            if met == 0 {
                next!();
            } else {
                // The last is next, the others wait.
                let last = 31 - met.leading_zeros();
                link = node.links[last as usize & 7];
                let others = met ^ (1 << last);
                if let Some(room) = stack[waiting..].first_chunk_mut() {
                    W::pack(&node.links, others, room);
                    waiting += others.count_ones() as usize;
                }
            }
        }
        let number = (link & !KIND) as usize;
        match link & KIND {
            TRIANGLES => {
                let leaf = &tree.triangles[number];
                let (mut met, [t, u, v]) = line.triangles(leaf, most);
                while met != 0 {
                    let i = met.trailing_zeros() as usize;
                    met &= met - 1;
                    let [t, u, v] = [t, u, v].map(|all| all.to_array()[i]);
                    let id = leaf.ids[i];
                    if ask
                        .triangle(
                            &Found {
                                t,
                                u,
                                v,
                                id,
                                copy,
                                hair: false,
                            },
                            None,
                        )
                        .is_some()
                    {
                        return true;
                    }
                }
            }
            HAIR => {
                let leaf = &tree.hair[number];
                let mut met = line.hair(leaf);
                while met != 0 {
                    let i = met.trailing_zeros() as usize;
                    met &= met - 1;
                    if ask.hair(leaf.ids[i], most).is_some() {
                        return true;
                    }
                }
            }
            _ if OUTSIDE => {
                let other = &tree.copies[number];
                let ray = (other.turn(from, 1.0), other.turn(dir, 0.0), least, most);
                if meets_copy::<W>(tree, other.root, ray, other.number, ask) {
                    return true;
                }
            }
            _ => {}
        }
        next!();
    }
}

#[inline(always)]
fn meets_copy<W: Wide>(
    tree: &Tree,
    root: u32,
    ray: (V, V, f32, f32),
    copy: u32,
    ask: &mut impl Ask,
) -> bool {
    meets::<W, false>(tree, root, ray, copy, ask)
}

const _: () = assert!(size_of::<Node>() == 256 && size_of::<Triangles>() == 384 && LEAF == 8);
