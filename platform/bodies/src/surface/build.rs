//! How a [`Mesh`] is built: vertices that lie together are joined, triangles without a direction go,
//! each edge learns what is beyond it, and a tree over the triangles gives them their numbers.
//!
//! The way through these steps is that of Box3D's `b3CreateMesh` (MIT, © Erin Catto). New are edges
//! that more than two triangles share, edges that meet only in parts, and the threads.

use std::cmp::Ordering;

use threads::Pool;
use threads::prelude::*;

use super::mesh::{INNER, LEAF, Mesh, Node};
use crate::NONE;
use crate::math::{Aabb, Vec3};
use crate::shape::ShapeError;

/// Fewer triangles than this are built sooner by one thread than several can be woken.
const FEW: usize = 4096;
/// Triangles have numbers of 30 bits, because an edge needs two more.
const MOST_TRIANGLES: usize = 1 << 30;

pub(super) fn build(
    pool: &Pool,
    vertices: &[Vec3],
    triangles: &[[u32; 3]],
    materials: &[u16],
) -> Result<Mesh, ShapeError> {
    let wrong_index = |t: &[u32; 3]| t.iter().any(|&v| v as usize >= vertices.len());
    if triangles.len() >= MOST_TRIANGLES
        || vertices.len() >= NONE as usize
        || !(materials.is_empty() || materials.len() == triangles.len())
        || triangles.iter().any(wrong_index)
    {
        return Err(ShapeError::WrongLists);
    }
    if !vertices.iter().all(|v| v.is_finite()) {
        return Err(ShapeError::NotFinite);
    }
    if triangles.is_empty() {
        return Err(ShapeError::TooThin);
    }
    let one = Pool::one();
    let pool = if triangles.len() < FEW { &one } else { pool };
    let bounds = Aabb::from_points(vertices);
    let near = nearness(&bounds);

    let same = join(pool, vertices, near);
    let mut kept: Vec<u32> = Vec::with_capacity(triangles.len());
    let whole = every(pool, triangles.len(), |t| {
        let at = triangles[t].map(|v| same[v as usize]);
        has_direction(&at.map(|v| vertices[v as usize]), near).then_some(at)
    });
    let mut all: Vec<[u32; 3]> = Vec::with_capacity(triangles.len());
    for (t, corners) in whole.into_iter().enumerate() {
        if let Some(corners) = corners {
            all.push(corners);
            kept.push(t as u32);
        }
    }
    let edges = Edges::new(pool, vertices, &all);
    let copy = every(pool, all.len(), |t| edges.is_copy(&all, t));
    if copy.iter().all(|&copy| copy) {
        return Err(ShapeError::TooThin);
    }
    let beyond = every(pool, all.len(), |t| {
        [0, 1, 2].map(|e| edges.beyond(vertices, &all, &copy, t, e))
    });

    let mut parts: Vec<Part> = (0..all.len())
        .filter(|&t| !copy[t])
        .map(|t| Part::new(all[t].map(|v| vertices[v as usize]), t as u32))
        .collect();
    let tree = grow(pool, &mut parts, 0, 0);
    let nodes = flatten(&tree, &mut parts);

    // In the order that the tree has given them.
    let mut place = vec![NONE; all.len()];
    for (new, part) in parts.iter().enumerate() {
        place[part.triangle as usize] = new as u32;
    }
    let mut number = vec![NONE; vertices.len()];
    let mut used = Vec::new();
    let corners: Vec<[u32; 3]> = parts
        .iter()
        .map(|part| {
            all[part.triangle as usize].map(|v| {
                let number = &mut number[v as usize];
                if *number == NONE {
                    *number = used.len() as u32;
                    used.push(vertices[v as usize]);
                }
                *number
            })
        })
        .collect();
    let beyond = every(pool, parts.len(), |t| {
        beyond[parts[t].triangle as usize].map(|half| {
            if half == NONE {
                NONE
            } else {
                (place[half as usize / 3] << 2) | (half % 3)
            }
        })
    });
    let of = |part: &Part| materials[kept[part.triangle as usize] as usize];
    let mut mesh = Mesh {
        bounds: Aabb::from_points(&used),
        materials: if materials.is_empty() {
            Vec::new()
        } else {
            parts.iter().map(of).collect()
        },
        vertices: used,
        corners,
        beyond,
        nodes,
        both: false,
    };
    meet_in_parts(pool, &mut mesh, near);
    Ok(mesh)
}

/// The same as `(0..count).map(make)`, on all threads.
fn every<T: Send>(pool: &Pool, count: usize, make: impl Fn(usize) -> T + Sync + Send) -> Vec<T> {
    if count < FEW {
        return (0..count).map(make).collect();
    }
    pool.run(|| {
        let all = (0..count).into_par_iter().with_min_len(FEW / 4);
        all.map(make).collect()
    })
}

/// Vertices closer than this are one: a tenth of a millimetre for a level, less for something small,
/// and more only where numbers are too large to tell.
fn nearness(bounds: &Aabb) -> f32 {
    let size = bounds.max - bounds.min;
    let size = size.x.max(size.y).max(size.z);
    let far = bounds.min.abs().max(bounds.max.abs());
    let far = far.x.max(far.y).max(far.z);
    (1e-5 * size).min(1e-4).max(2.0 * f32::EPSILON * far)
}

/// For each vertex the first one that lies where it does.
fn join(pool: &Pool, vertices: &[Vec3], near: f32) -> Vec<u32> {
    // Much larger than `near`, so that nearly always only one cell has to be looked at.
    let per = 1.0 / (16.0 * f64::from(near.max(f32::MIN_POSITIVE)));
    let cell = |v: f32| (f64::from(v) * per).floor() as i64;
    let mask = vertices.len().next_power_of_two() - 1;
    let slot = |[x, y, z]: [i64; 3]| {
        let mix =
            |h: u64, v: i64| (h.rotate_left(23) ^ v as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (mix(mix(mix(0, x), y), z) >> 32) as usize & mask
    };
    let slots = every(pool, vertices.len(), |i| {
        slot(vertices[i].to_array().map(cell)) as u32
    });
    let mut first = vec![NONE; mask + 1];
    let mut next = vec![NONE; vertices.len()];
    for (i, &slot) in slots.iter().enumerate().rev() {
        next[i] = std::mem::replace(&mut first[slot as usize], i as u32);
    }
    let mut same = every(pool, vertices.len(), |i| {
        let v = vertices[i];
        let low = (v - Vec3::splat(near)).to_array().map(cell);
        let high = (v + Vec3::splat(near)).to_array().map(cell);
        let mut same = i as u32;
        for z in low[2]..=high[2] {
            for y in low[1]..=high[1] {
                for x in low[0]..=high[0] {
                    let mut other = first[slot([x, y, z])];
                    // They rise, so no later one can be better.
                    while other < same {
                        let d = (vertices[other as usize] - v).abs();
                        if d.x <= near && d.y <= near && d.z <= near {
                            same = other;
                        }
                        other = next[other as usize];
                    }
                }
            }
        }
        same
    });
    for i in 0..same.len() {
        same[i] = same[same[i] as usize];
    }
    same
}

/// Whether a triangle is thick enough to have a front.
fn has_direction(&[a, b, c]: &[Vec3; 3], near: f32) -> bool {
    let (ab, bc, ca) = (b - a, c - b, a - c);
    let longest = ab.length_sq().max(bc.length_sq()).max(ca.length_sq());
    // Twice the area is the longest side times the height above it.
    ab.cross(-ca).length_sq() > longest * near * near
}

/// All edges by the lower number of their two vertices. Half-edge `3 t + e` is edge `e` of triangle
/// `t`.
struct Edges {
    /// Where the half-edges of each vertex begin.
    starts: Vec<u32>,
    /// The higher vertex, and the half-edge.
    list: Vec<(u32, u32)>,
}

impl Edges {
    fn new(pool: &Pool, vertices: &[Vec3], all: &[[u32; 3]]) -> Self {
        let ends = |half: usize| {
            let t = all[half / 3];
            let (a, b) = (t[half % 3], t[(half + 1) % 3]);
            (a.min(b), a.max(b))
        };
        let mut starts = vec![0u32; vertices.len() + 2];
        for half in 0..3 * all.len() {
            starts[ends(half).0 as usize + 2] += 1;
        }
        for i in 2..starts.len() {
            starts[i] += starts[i - 1];
        }
        // Filling them in moves each start to the end, which is the start of the next.
        let mut list = vec![(0, 0); 3 * all.len()];
        for half in 0..3 * all.len() {
            let (low, high) = ends(half);
            let place = &mut starts[low as usize + 1];
            list[*place as usize] = (high, half as u32);
            *place += 1;
        }
        // Where very many meet, looking at all of them for each of them would take for ever.
        let many: Vec<_> = (0..vertices.len())
            .map(|v| starts[v] as usize..starts[v + 1] as usize)
            .filter(|range| range.len() > MANY)
            .collect();
        if !many.is_empty() {
            let mut rest = &mut list[..];
            let mut at = 0;
            let mut slices = Vec::with_capacity(many.len());
            for range in many {
                let (_, tail) = rest.split_at_mut(range.start - at);
                let (slice, tail) = tail.split_at_mut(range.len());
                (rest, at) = (tail, range.end);
                slices.push(slice);
            }
            pool.map(slices, |slice| slice.sort_unstable());
        }
        Self { starts, list }
    }

    /// The half-edges between two vertices, in either direction.
    fn between(&self, a: u32, b: u32) -> impl Iterator<Item = usize> {
        let (low, high) = (a.min(b), a.max(b));
        let mut list =
            &self.list[self.starts[low as usize] as usize..self.starts[low as usize + 1] as usize];
        if list.len() > MANY {
            list = &list[list.partition_point(|e| e.0 < high)..];
            list = &list[..list.partition_point(|e| e.0 == high)];
        }
        let these = list.iter().filter(move |e| e.0 == high);
        these.map(|e| e.1 as usize)
    }

    /// Whether an earlier triangle has the same corners and the same front.
    fn is_copy(&self, all: &[[u32; 3]], t: usize) -> bool {
        let [a, b, c] = all[t];
        self.between(a, b).any(|half| {
            let (other, e) = (half / 3, half % 3);
            other < t && all[other][e] == a && all[other][(e + 2) % 3] == c
        })
    }

    /// The half-edge at which the surface goes on, seen from the front of `t`: the first that comes
    /// when one turns around the edge from there.
    fn beyond(
        &self,
        vertices: &[Vec3],
        all: &[[u32; 3]],
        copy: &[bool],
        t: usize,
        e: usize,
    ) -> u32 {
        let at = |v: u32| vertices[v as usize];
        let (a, b, c) = (all[t][e], all[t][(e + 1) % 3], all[t][(e + 2) % 3]);
        // Its front only follows if it has the edge in the other direction.
        let mut fitting = self
            .between(a, b)
            .filter(|&half| half / 3 != t && all[half / 3][half % 3] == b && !copy[half / 3]);
        let Some(first) = fitting.next() else {
            return NONE;
        };
        let Some(second) = fitting.next() else {
            return first as u32;
        };
        let around = |half: usize| {
            let across = all[half / 3][(half + 2) % 3];
            turn([at(a), at(b), at(c)], at(across))
        };
        let mut best = (around(first), first);
        for half in std::iter::once(second).chain(fitting) {
            let turn = around(half);
            if turn < best.0 || (turn == best.0 && half < best.1) {
                best = (turn, half);
            }
        }
        best.1 as u32
    }
}

/// More half-edges than this at one vertex are sorted.
const MANY: usize = 32;

/// How far one turns around the edge from `a` to `b` from the triangle with `c`, through what is in
/// front of it, until `p` comes: 0 at `c`, 2 half way round, 4 at `c` again, and rising between.
fn turn([a, b, c]: [Vec3; 3], p: Vec3) -> f32 {
    let along = (b - a).normalize();
    let square = |p: Vec3| {
        let v = p - a;
        (v - along * along.dot(v)).normalize()
    };
    let (own, other) = (square(c), square(p));
    // The normal of a triangle whose third corner is on the left of the edge.
    let front = along.cross(own);
    let (cos, sin) = (own.dot(other), front.dot(other));
    // The back of the same sheet is the last that comes, not the first.
    if cos > 0.0 && sin.abs() < 1e-4 {
        return 4.0;
    }
    if sin >= 0.0 { 1.0 - cos } else { 3.0 + cos }
}

/// Finds what is beyond those edges that no other triangle shares as a whole: where a wide triangle
/// meets several narrow ones, or where a mesh was cut into pieces that do not have the same corners.
/// The edges then lie on each other, but do not end at the same places.
fn meet_in_parts(pool: &Pool, mesh: &mut Mesh, near: f32) {
    let open: Vec<(u32, usize)> = (0..mesh.triangles())
        .flat_map(|t| [0, 1, 2].map(|e| (t, e)))
        .filter(|&(t, e)| mesh.beyond[t as usize][e] == NONE)
        .collect();
    // Corners have been rounded, and what lies between them moves with them.
    let near = 4.0 * near;
    let reach = Vec3::splat(near);
    let found = every(pool, open.len(), |i| {
        let (t, e) = open[i];
        let corners = mesh.corners(t);
        let (a, b, c) = (corners[e], corners[(e + 1) % 3], corners[(e + 2) % 3]);
        let long = b.distance(a);
        let along = (b - a) * (1.0 / long);
        let beside = |p: Vec3| {
            let v = p - a;
            (v - along * along.dot(v)).length()
        };
        let area = Aabb {
            min: a.min(b) - reach,
            max: a.max(b) + reach,
        };
        let mut others = Vec::new();
        mesh.near(&area, &mut others);
        // How much of the edge it covers, how far to turn, and which.
        let mut best: Option<(f32, f32, u32)> = None;
        for other in others.into_iter().filter(|&other| other != t) {
            let p = mesh.corners(other);
            for k in 0..3 {
                if mesh.beyond[other as usize][k] != NONE {
                    continue;
                }
                let (from, to) = (p[k], p[(k + 1) % 3]);
                if beside(from) > near || beside(to) > near {
                    continue;
                }
                let (start, end) = (along.dot(to - a), along.dot(from - a));
                let covers = end.min(long) - start.max(0.0);
                if covers <= near {
                    continue;
                }
                let turn = turn([a, b, c], p[(k + 2) % 3]);
                let better = best.is_none_or(|(most, least, _)| {
                    covers > 2.0 * most || (2.0 * covers >= most && turn < least)
                });
                if better {
                    let most = best.map_or(covers, |b| b.0.max(covers));
                    best = Some((most, turn, (other << 2) | k as u32));
                }
            }
        }
        best.map_or(NONE, |b| b.2)
    });
    for (&(t, e), beyond) in open.iter().zip(found) {
        mesh.beyond[t as usize][e] = beyond;
    }
}

/// A triangle for the tree.
#[derive(Debug, Clone, Copy)]
struct Part {
    min: Vec3,
    max: Vec3,
    triangle: u32,
}

impl Part {
    fn new([a, b, c]: [Vec3; 3], triangle: u32) -> Self {
        Self {
            min: a.min(b).min(c),
            max: a.max(b).max(c),
            triangle,
        }
    }

    /// Twice its middle.
    #[inline(always)]
    fn middle(&self) -> Vec3 {
        self.min + self.max
    }
}

/// Some triangles that lie one after the other, and the box around them.
#[derive(Debug, Clone, Copy)]
struct Run {
    start: usize,
    len: usize,
    area: Aabb,
}

/// A node before it has a number.
struct Twig {
    places: Vec<(Run, Option<Twig>)>,
}

/// From here on down, a level halves what is in it, so that the list of nodes to visit cannot run
/// over. No real mesh gets there.
const DEEP: usize = 12;

/// Puts `parts` into the order of the tree. `offset` is where they begin among all.
fn grow(pool: &Pool, parts: &mut [Part], offset: usize, depth: usize) -> Twig {
    let mut places = vec![Run {
        start: 0,
        len: parts.len(),
        area: around(parts),
    }];
    while places.len() < 8 {
        let splits = |p: &Run| p.len > LEAF;
        let cost = |p: &Run| p.area.surface_area() * p.len as f32;
        let candidates = (0..places.len()).filter(|&i| splits(&places[i]));
        // The first of the largest.
        let Some(i) = candidates.reduce(|best, i| {
            let rises = cost(&places[i]).total_cmp(&cost(&places[best]));
            if rises == Ordering::Greater { i } else { best }
        }) else {
            break;
        };
        let place = places[i];
        let these = &mut parts[place.start..place.start + place.len];
        let left = split(these, depth >= DEEP);
        let (a, b) = these.split_at(left);
        let (low, high) = (around(a), around(b));
        places[i] = Run {
            start: place.start,
            len: left,
            area: low,
        };
        places.insert(
            i + 1,
            Run {
                start: place.start + left,
                len: place.len - left,
                area: high,
            },
        );
    }
    let mut rest = parts;
    let mut jobs = Vec::with_capacity(8);
    for place in &places {
        let (these, tail) = rest.split_at_mut(place.len);
        rest = tail;
        jobs.push((*place, these));
    }
    let deeper = |(place, these): (Run, &mut [Part])| {
        let twig = (place.len > LEAF).then(|| grow(pool, these, offset + place.start, depth + 1));
        let start = offset + place.start;
        (Run { start, ..place }, twig)
    };
    let many = places.iter().map(|p| p.len).sum::<usize>() >= FEW;
    let places = if many {
        pool.map(jobs, deeper)
    } else {
        jobs.into_iter().map(deeper).collect()
    };
    Twig { places }
}

fn around(parts: &[Part]) -> Aabb {
    let first = Aabb {
        min: parts[0].min,
        max: parts[0].max,
    };
    parts.iter().fold(first, |area, part| Aabb {
        min: area.min.min(part.min),
        max: area.max.max(part.max),
    })
}

const BINS: usize = 8;

/// Sorts triangles into two heaps so that few boxes meet both, and says how many are in the first.
fn split(parts: &mut [Part], in_halves: bool) -> usize {
    let first = parts[0].middle();
    let (mut min, mut max) = (first, first);
    for part in parts.iter() {
        let middle = part.middle();
        (min, max) = (min.min(middle), max.max(middle));
    }
    let size = (max - min).to_array();
    let axis = (1..3).fold(0, |best, i| if size[i] > size[best] { i } else { best });
    let half = parts.len() / 2;
    if size[axis] <= 0.0 {
        return half;
    }
    if in_halves {
        let by = |a: &Part, b: &Part| {
            let at = |p: &Part| p.middle().to_array()[axis];
            at(a).total_cmp(&at(b)).then(a.triangle.cmp(&b.triangle))
        };
        parts.select_nth_unstable_by(half, by);
        return half;
    }
    let (low, per) = (min.to_array()[axis], BINS as f32 * 0.999_999 / size[axis]);
    let bin = |part: &Part| ((part.middle().to_array()[axis] - low) * per) as usize;
    let nothing = Aabb::EMPTY;
    let mut bins = [(nothing, 0usize); BINS];
    for part in parts.iter() {
        let (area, count) = &mut bins[bin(part).min(BINS - 1)];
        area.min = area.min.min(part.min);
        area.max = area.max.max(part.max);
        *count += 1;
    }
    // What is on the right of each border.
    let mut right = [(nothing, 0usize); BINS];
    let mut sum = (nothing, 0);
    for i in (1..BINS).rev() {
        sum = (sum.0.union(bins[i].0), sum.1 + bins[i].1);
        right[i] = sum;
    }
    let mut left = (nothing, 0usize);
    let (mut best, mut least) = (0, f32::MAX);
    for i in 1..BINS {
        left = (left.0.union(bins[i - 1].0), left.1 + bins[i - 1].1);
        let cost = |(area, count): (Aabb, usize)| {
            // Leaves are full or not, they cost the same.
            area.surface_area() * count.div_ceil(LEAF) as f32
        };
        if left.1 == 0 || right[i].1 == 0 {
            continue;
        }
        let cost = cost(left) + cost(right[i]);
        if cost < least {
            (best, least) = (i, cost);
        }
    }
    if best == 0 {
        return half;
    }
    let mut count = 0;
    for i in 0..parts.len() {
        if bin(&parts[i]).min(BINS - 1) < best {
            parts.swap(i, count);
            count += 1;
        }
    }
    count
}

/// Numbers nodes and triangles in the order in which a search comes to them.
fn flatten(root: &Twig, parts: &mut Vec<Part>) -> Vec<Node> {
    fn visit(twig: &Twig, at: usize, nodes: &mut Vec<Node>, old: &[Part], new: &mut Vec<Part>) {
        let (node, triangle) = (nodes.len() as u32, new.len() as u32);
        let mut count = [0; 8];
        for ((run, inner), count) in twig.places.iter().zip(&mut count) {
            if inner.is_some() {
                *count = INNER;
                nodes.push(Node::EMPTY);
            } else {
                *count = run.len as u8;
                new.extend(&old[run.start..run.start + run.len]);
            }
        }
        let areas: Vec<Aabb> = twig.places.iter().map(|(run, _)| run.area).collect();
        nodes[at] = Node {
            node,
            triangle,
            count,
            ..Node::around(&areas)
        };
        let inner = twig.places.iter().filter_map(|(_, inner)| inner.as_ref());
        for (i, inner) in inner.enumerate() {
            visit(inner, node as usize + i, nodes, old, new);
        }
    }
    let mut nodes = vec![Node::EMPTY];
    let mut new = Vec::with_capacity(parts.len());
    visit(root, 0, &mut nodes, parts, &mut new);
    *parts = new;
    nodes.shrink_to_fit();
    nodes
}

impl Node {
    const EMPTY: Self = Self {
        low: [0.0; 3],
        step: [0.0; 3],
        boxes: [[0; 8]; 6],
        node: 0,
        triangle: 0,
        count: [0; 8],
    };

    fn around(areas: &[Aabb]) -> Self {
        let all = areas.iter().fold(Aabb::EMPTY, |all, &area| all.union(area));
        let mut node = Self {
            low: all.min.to_array(),
            ..Self::EMPTY
        };
        let high = all.max.to_array();
        for axis in 0..3 {
            let low = node.low[axis];
            let mut step = (high[axis] - low) / 255.0;
            while low + step * 255.0 < high[axis] {
                step = step.next_up().max(step * (1.0 + f32::EPSILON));
            }
            node.step[axis] = step;
            if step == 0.0 {
                continue;
            }
            // Searches work out the box in the same way, so what holds here holds there.
            let at = |byte: u8| low + step * f32::from(byte);
            for (i, area) in areas.iter().enumerate() {
                let (min, max) = (area.min.to_array()[axis], area.max.to_array()[axis]);
                let mut byte = ((min - low) / step).clamp(0.0, 255.0) as u8;
                while byte > 0 && at(byte) > min {
                    byte -= 1;
                }
                node.boxes[axis][i] = byte;
                let mut byte = ((max - low) / step).ceil().clamp(0.0, 255.0) as u8;
                while byte < 255 && at(byte) < max {
                    byte += 1;
                }
                node.boxes[axis + 3][i] = byte;
            }
        }
        node
    }
}
