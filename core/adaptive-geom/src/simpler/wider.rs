//! Bars and other solid bodies stay as wide as they were. With fewer corners a tube or a rail lies inside of what it was, all
//! round, and against the sky it looks thinner. Seen from anywhere, on average, a body covers a quarter of its surface
//! (Cauchy, 1841), so what is missing of the surface says by how much.
use super::{NONE, V3, Work, solve};
use crate::quant::{cross3, dot3, sub3};

/// A bar has at most so many times its thickness times its length as surface, also if it goes round. Above that it is hollow.
const HOLLOW: f32 = 30.0;
/// How much of its surface it would take at most to close the holes at its ends.
const HOLES: f32 = 0.25;
/// A body is at least so thick, in parts of its surface over its length.
const FLAT: f32 = 0.01;
/// How many times as long as thick a bar is at least.
const LONG: f32 = 10.0;
/// How much of what is missing comes back. With all of it, what goes out in one place shows more than what is missing in the
/// next.
const WIDER: f32 = 0.7;

/// Two different numbers for the two ways along an edge that come to nothing together.
fn way(a: u32, b: u32) -> u64 {
    let edge = u64::from(a.min(b)) << 32 | u64::from(a.max(b));
    let mixed = (edge ^ edge >> 29).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mixed = (mixed ^ mixed >> 32).wrapping_mul(0xd6e8_feb8_6659_fd93);
    if a < b { mixed } else { mixed.wrapping_neg() }
}

/// How much a closed body holds.
fn holds(triangles: impl Iterator<Item = [V3; 3]>, start: V3) -> f32 {
    let each = triangles.map(|t| {
        let [a, b, c] = t.map(|p| sub3(p, start));
        dot3(a, cross3(b, c)) / 6.0
    });
    each.sum()
}

/// How thick a part is if it is a closed body without hollows, or nothing, and whether it is a bar. `triangles` are the places
/// of each, which are at `all`, and `area` is all of its surface.
pub(super) fn thickness(triangles: &[[u32; 3]], all: &[V3], area: f32) -> (f32, bool) {
    // A leaf is no body.
    if triangles.len() < 4 {
        return (0.0, false);
    }
    let at = |t: &[u32; 3]| t.map(|a| all[a as usize]);
    let [start, ..] = at(&triangles[0]);
    // All faces of a closed body come to nothing together, and to no more than its lids if there are holes.
    let mut faces = [0.0; 3];
    for t in triangles {
        let [a, b, c] = at(t);
        let across = cross3(sub3(b, a), sub3(c, a));
        faces = std::array::from_fn(|k| faces[k] + 0.5 * across[k]);
    }
    if dot3(faces, faces).sqrt() > 1.01 * HOLES * area {
        return (0.0, false);
    }
    let (lids, more) = lids(triangles, all);
    if lids > HOLES * area {
        return (0.0, false);
    }
    let far = |t: &[u32; 3]| {
        let d = sub3(all[t[0] as usize], start);
        dot3(d, d)
    };
    let long = triangles.iter().map(far).fold(0.0, f32::max).sqrt();
    let thick = 4.0 * (holds(triangles.iter().map(at), start) + more) / area;
    // A leaf with a front and a back is closed too.
    let flat = thick <= FLAT * area / long;
    if !flat && area < HOLLOW * thick * long {
        (thick, long > LONG * thick)
    } else {
        (0.0, false)
    }
}

/// What it would take to close all holes: how much surface, and how much more it would hold then.
fn lids(triangles: &[[u32; 3]], all: &[V3]) -> (f32, f32) {
    let edges = |[a, b, c]: [u32; 3]| [(a, b), (b, c), (c, a)];
    // Each edge is there once each way where nothing is open.
    let each = triangles.iter().copied().flat_map(edges);
    let ways = each.clone().map(|(a, b)| way(a, b));
    if ways.fold(0, u64::wrapping_add) == 0 {
        return (0.0, 0.0);
    }
    let start = triangles[0][0];
    let start = all[start as usize];
    // Both ends, the lower one first, and one if it goes up.
    let packed = |(a, b): (u32, u32)| {
        u64::from(a.min(b)) << 33 | u64::from(a.max(b)) << 1 | u64::from(a < b)
    };
    let mut all_edges: Vec<u64> = each.map(packed).collect();
    all_edges.sort_unstable();
    let same = all_edges.chunk_by(|x, y| x >> 1 == y >> 1);
    let open = same.filter_map(|same| {
        let (a, b) = ((same[0] >> 33) as u32, (same[0] >> 1) as u32);
        let up = same.iter().filter(|edge| **edge & 1 == 1).count();
        match up.cmp(&(same.len() - up)) {
            std::cmp::Ordering::Greater => Some((b, a)),
            std::cmp::Ordering::Less => Some((a, b)),
            std::cmp::Ordering::Equal => None,
        }
    });
    let mut edges: Vec<(u32, u32)> = open.collect();
    edges.sort_unstable();
    let (mut area, mut volume) = (0.0, 0.0);
    // Around each hole, from a corner to the next.
    let mut known = vec![false; edges.len()];
    for i in 0..edges.len() {
        if known[i] {
            continue;
        }
        let (first, mut next) = edges[i];
        let from = all[first as usize];
        let mut across = [0.0; 3];
        while next != first {
            let at = edges.partition_point(|edge| *edge < (next, 0));
            let same = edges[at..].iter().take_while(|edge| edge.0 == next);
            let Some(j) = (at..).zip(same).map(|(j, _)| j).find(|j| !known[*j]) else {
                // It does not end where it began.
                return (f32::INFINITY, 0.0);
            };
            known[j] = true;
            let (a, b) = edges[j];
            let [p, q] = [a, b].map(|a| all[a as usize]);
            let two = cross3(sub3(p, from), sub3(q, from));
            across = std::array::from_fn(|k| across[k] + 0.5 * two[k]);
            volume += holds(std::iter::once([from, p, q]), start);
            next = b;
        }
        area += dot3(across, across).sqrt();
    }
    (area, volume)
}

/// The ways that all faces around a place go, to find where it has to go for all of them to move out by one.
#[derive(Clone, Copy, Default)]
struct Ways([f32; 6], V3);

impl Ways {
    fn add(&mut self, n: V3, weight: f32) {
        let [x, y, z] = n;
        let all = [x * x, y * y, z * z, x * y, x * z, y * z];
        for (to, v) in self.0.iter_mut().zip(all) {
            *to += weight * v;
        }
        for k in 0..3 {
            self.1[k] -= weight * n[k];
        }
    }

    fn out(mut self) -> V3 {
        let hold = 0.03 * (self.0[0] + self.0[1] + self.0[2]);
        for v in &mut self.0[..3] {
            *v += hold;
        }
        let to = solve(&self.0, self.1).unwrap_or([0.0; 3]);
        // The tip of a needle would go anywhere.
        let far = dot3(to, to).sqrt().max(2.0);
        to.map(|v| v * (2.0 / far))
    }
}

impl<const L: usize, const D: usize> Work<'_, L, D> {
    /// Makes bodies as wide as they were where they have become thinner, and says where all of it was before.
    pub(super) fn widen(&mut self) -> Vec<(u32, V3)> {
        let solid = |i: &usize| {
            let island = &self.islands[*i];
            island.thick > 0.0 && !island.gone && !island.leaf
        };
        let solid: Vec<usize> = (0..self.islands.len()).filter(solid).collect();
        let moved = threads::each(solid.len(), |i| self.wider(solid[i]));
        let mut before = Vec::new();
        for (a, to) in moved.into_iter().flatten() {
            before.push((a, self.at[a as usize]));
            self.at[a as usize] = to;
        }
        before
    }

    /// Where the places of an island go for it to be as wide as it was.
    fn wider(&self, i: usize) -> Vec<(u32, V3)> {
        let island = &self.islands[i];
        let left = (self.part_of(island).iter()).filter(|t| self.corners[**t as usize * 3] != NONE);
        let left: Vec<[u32; 3]> = left.map(|t| self.places(*t)).collect();
        let at = |t: &[u32; 3]| t.map(|a| self.at[a as usize]);
        let Some([start, ..]) = left.first().map(at) else {
            return Vec::new();
        };
        if left.len() == island.count as usize {
            return Vec::new();
        }
        // By how much its surface is smaller, unless it holds as much as before: then it is only smoother.
        let twice = |t: &[u32; 3]| {
            let [a, b, c] = at(t);
            let across = cross3(sub3(b, a), sub3(c, a));
            (across, dot3(across, across).sqrt())
        };
        let area: f32 = left.iter().map(|t| 0.5 * twice(t).1).sum();
        let (_, more) = lids(&left, &self.at);
        let held = (holds(left.iter().map(at), start) + more).max(0.0);
        let held = held / (0.25 * island.thick * island.area);
        let thinner = (1.0 / held.sqrt()).min(island.area / area) - 1.0;
        if thinner.is_nan() || thinner < 0.01 {
            return Vec::new();
        }
        let by = 0.5 * WIDER * island.thick * thinner.min(1.0);

        let mut places: Vec<u32> = left.iter().flatten().copied().collect();
        places.sort_unstable();
        places.dedup();
        let find = |a: u32| places.binary_search(&a).unwrap_or(0);
        let mut ways = vec![Ways::default(); places.len()];
        // Where only a front and a back are left, its edges go out.
        let sorted = |t: &[u32; 3]| {
            let mut t = *t;
            t.sort_unstable();
            t
        };
        let mut sides: Vec<[u32; 3]> = left.iter().map(sorted).collect();
        sides.sort_unstable();
        let twice_there = sides.chunk_by(|x, y| x == y).filter(|same| same.len() > 1);
        let sides: Vec<[u32; 3]> = twice_there.map(|same| same[0]).collect();
        let flat = |t: &[u32; 3]| !sides.is_empty() && sides.binary_search(&sorted(t)).is_ok();
        let edges = |[a, b, c]: [u32; 3]| [(a, b), (b, c), (c, a)];
        let ends = left.iter().filter(|t| flat(t)).flat_map(|t| edges(*t));
        let mut ends: Vec<(u32, u32)> = ends.map(|(a, b)| (a.min(b), a.max(b))).collect();
        ends.sort_unstable();
        let count = |edge: (u32, u32)| {
            let first = ends.partition_point(|other| *other < edge);
            ends[first..].iter().take_while(|e| **e == edge).count()
        };
        for t in &left {
            let (across, double) = twice(t);
            if double <= 0.0 {
                continue;
            }
            let n = across.map(|v| v / double);
            for a in t {
                ways[find(*a)].add(n, double);
            }
            if !flat(t) {
                continue;
            }
            for (a, b) in edges(*t) {
                if count((a.min(b), a.max(b))) == 2 {
                    let out = cross3(sub3(self.at[b as usize], self.at[a as usize]), n);
                    let long = dot3(out, out).sqrt();
                    for a in [a, b] {
                        ways[find(a)].add(out.map(|v| v / long), double);
                    }
                }
            }
        }
        let free = places.iter().zip(ways);
        let free = free.filter(|(a, _)| !self.held[**a as usize]);
        free.map(|(a, ways)| {
            let (at, out) = (self.at[*a as usize], ways.out());
            (*a, std::array::from_fn(|k| at[k] + out[k] * by))
        })
        .collect()
    }
}
