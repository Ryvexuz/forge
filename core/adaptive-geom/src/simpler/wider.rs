//! Bars and other solid bodies stay as wide as they were. With fewer corners a tube or a rail lies inside of what it was, all
//! round, and against the sky it looks thinner. Seen from anywhere, on average, a body covers a quarter of its surface
//! (Cauchy, 1841), so what is missing of the surface says by how much.
use super::{NONE, V3, Work, solve};
use crate::quant::{FxHashMap, cross3, dot3, sub3};

/// A bar has at most so many times its thickness times its length as surface, also if it goes round. Above that it is hollow.
const HOLLOW: f32 = 30.0;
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
    /// The places of a triangle.
    fn places(&self, t: u32) -> [u32; 3] {
        let corners = t as usize * 3..t as usize * 3 + 3;
        std::array::from_fn(|k| self.place[self.corners[corners.start + k] as usize])
    }

    /// How thick an island is if it is a closed body without hollows, or nothing, and whether it is a bar.
    pub(super) fn thickness(&self, i: usize) -> (f32, bool) {
        let island = &self.islands[i];
        let at = |t: &u32| self.places(*t).map(|a| self.at[a as usize]);
        let Some([start, ..]) = island.triangles.first().map(at) else {
            return (0.0, false);
        };
        let mut open = 0_u64;
        let mut far = 0.0_f32;
        for t in &island.triangles {
            let [a, b, c] = self.places(*t);
            for (a, b) in [(a, b), (b, c), (c, a)] {
                open = open.wrapping_add(way(a, b));
            }
            let d = sub3(self.at[a as usize], start);
            far = far.max(dot3(d, d));
        }
        if open != 0 {
            return (0.0, false);
        }
        let thick = 4.0 * holds(island.triangles.iter().map(at), start) / island.area;
        let long = far.sqrt();
        if thick > 0.0 && island.area < HOLLOW * thick * long {
            (thick, long > LONG * thick)
        } else {
            (0.0, false)
        }
    }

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
        let left = (island.triangles.iter()).filter(|t| self.corners[**t as usize * 3] != NONE);
        let left: Vec<[u32; 3]> = left.map(|t| self.places(*t)).collect();
        let at = |t: &[u32; 3]| t.map(|a| self.at[a as usize]);
        let Some([start, ..]) = left.first().map(at) else {
            return Vec::new();
        };
        if left.len() == island.triangles.len() {
            return Vec::new();
        }
        // By how much its surface is smaller, unless it holds as much as before: then it is only smoother.
        let twice = |t: &[u32; 3]| {
            let [a, b, c] = at(t);
            let across = cross3(sub3(b, a), sub3(c, a));
            (across, dot3(across, across).sqrt())
        };
        let area: f32 = left.iter().map(|t| 0.5 * twice(t).1).sum();
        let held = holds(left.iter().map(at), start).max(0.0);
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
        let mut sides = FxHashMap::<[u32; 3], u32>::default();
        for t in &left {
            *sides.entry(sorted(t)).or_default() += 1;
        }
        let flat = |t: &[u32; 3]| sides[&sorted(t)] > 1;
        let edges = |[a, b, c]: [u32; 3]| [(a, b), (b, c), (c, a)];
        let mut ends = FxHashMap::<(u32, u32), u32>::default();
        for (a, b) in left.iter().filter(|t| flat(t)).flat_map(|t| edges(*t)) {
            *ends.entry((a.min(b), a.max(b))).or_default() += 1;
        }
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
                if ends[&(a.min(b), a.max(b))] == 2 {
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
