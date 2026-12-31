//! A surface in small pieces that come in several sizes, made without meshoptimizer. What comes of it is the same as in
//! [`crate::pieces`]: neighbouring pieces are taken together, their common triangles halved while the edge around them stays,
//! and the rest is cut into pieces again.
//!
//! The idea is that of Karis, Stubbe and Wihlidal, "Nanite: a deep dive" (2021), and how the steps follow each other is as in
//! `clusterlod.h` by Arseny Kapoulkine (MIT). A piece grows from one triangle by the neighbour that adds least to its edge and
//! is nearest, as in his `clusterizer.cpp`.
use crate::Surface;
use crate::cluster::morton_code_3d;
use crate::pieces::{Bound, PIECE_TRIANGLES, Piece, Pieces};
use crate::quant::{FxHashMap, cross3, dot3, sub3};
use crate::simpler::{Known, Moved, Stand, TINT, TURN, Unfit, Until, Whole, stands};

type V3 = [f32; 3];
const NONE: u32 = u32::MAX;

/// Pieces have no fewer triangles, where there are enough nearby.
const LEAST: usize = PIECE_TRIANGLES / 3;
/// How many are taken together, more or less, and how few are not left alone.
const TOGETHER: usize = 16;
const ALONE: usize = 6;
/// How many triangles are cut into pieces in one go. At the edges between those, pieces are not as round as elsewhere.
const AT_ONCE: usize = 32_768;
/// Pieces that keep more percent of their triangles than this are not made coarser.
const STUCK: usize = 85;
/// Where vertices stay, nor are those that would lose more of their surface than leaves this part of it, which leaves and
/// needles do. Where they may move, other leaves grow.
const LEFT: f32 = 0.75;
/// What a new corner costs a piece, against being as far from its middle as it should reach.
const CORNER: f32 = 0.5;

/// Triangles that will be a piece once it is known what becomes of them.
struct Cluster {
    indices: Vec<u32>,
    center: V3,
    radius: f32,
    own: Bound,
}

/// What comes of it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tree {
    /// Indices from the number of vertices on are for those in `new`.
    pub pieces: Pieces,
    pub new: Vertices,
}

/// Vertices that are not among those of the surface, because they fit a coarser piece better.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Vertices {
    /// Which vertex of the surface each comes from, for whatever is not here.
    pub was: Vec<u32>,
    pub positions: Vec<V3>,
    pub normals: Vec<V3>,
    pub uvs: Vec<[f32; 2]>,
    /// As in [`Surface::colors`].
    pub colors: Vec<[f32; 4]>,
    /// As in [`Surface::more`].
    pub more: Vec<f32>,
}

impl Vertices {
    fn add(&mut self, new: Self) {
        self.was.extend(new.was);
        self.positions.extend(new.positions);
        self.normals.extend(new.normals);
        self.uvs.extend(new.uvs);
        self.colors.extend(new.colors);
        self.more.extend(new.more);
    }
}

struct Maker<'a> {
    of: &'a Surface<'a>,
    /// Whether vertices may move.
    moving: bool,
    new: Vertices,
    /// For each vertex, the new ones too, the first that is in the same place.
    places: Vec<u32>,
    /// The part of the surface that each of those places belongs to, and what that is to it.
    parts: Vec<u32>,
    stands: Vec<Stand>,
    /// How long one unit of the pictures is on the surface, and how many numbers more a vertex has.
    slid: f32,
    more: usize,
}

fn gap(a: V3, b: V3) -> f32 {
    let d = sub3(a, b);
    dot3(d, d).sqrt()
}

/// A small sphere around spheres.
fn around(all: &[(V3, f32)]) -> (V3, f32) {
    let furthest = |from: V3| {
        let far = all.iter().map(|(p, r)| gap(from, *p) + r);
        far.enumerate().fold(
            (0, 0.0),
            |most, (i, far)| if far > most.1 { (i, far) } else { most },
        )
    };
    sphere(all.first().map(|(p, _)| *p), furthest, |i| all[i].0)
}

/// A small sphere around things of which `furthest` says which reaches furthest away from a point, and how far.
fn sphere(
    first: Option<V3>,
    furthest: impl Fn(V3) -> (usize, f32),
    at: impl Fn(usize) -> V3,
) -> (V3, f32) {
    let Some(first) = first else {
        return ([0.0; 3], 0.0);
    };
    // From one end to the other, and then a little towards whatever is furthest away, less each time.
    let a = at(furthest(first).0);
    let b = at(furthest(a).0);
    let mut middle: V3 = std::array::from_fn(|k| 0.5 * (a[k] + b[k]));
    let mut best = (middle, f32::INFINITY);
    for step in 0..12 {
        let (i, far) = furthest(middle);
        if far < best.1 {
            best = (middle, far);
        }
        let (by, to) = (1.0 / (step + 3) as f32, at(i));
        middle = std::array::from_fn(|k| middle[k] + (to[k] - middle[k]) * by);
    }
    // A little more, for those who calculate less precisely.
    (best.0, best.1 * 1.000_01)
}

/// The same around points.
fn around_points(all: &[V3]) -> (V3, f32) {
    let furthest = |from: V3| {
        let mut most = (0, 0.0);
        for (i, p) in all.iter().enumerate() {
            let d = sub3(*p, from);
            let far = dot3(d, d);
            if far > most.1 {
                most = (i, far);
            }
        }
        (most.0, most.1.sqrt())
    };
    sphere(all.first().copied(), furthest, |i| all[i])
}

/// The box around points: where it begins, and one over its sides.
pub(crate) fn frame(points: impl Iterator<Item = V3>) -> (V3, V3) {
    let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
    for p in points {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    let side = (0..3)
        .map(|k| hi[k] - lo[k])
        .fold(f32::MIN_POSITIVE, f32::max);
    (lo, [1.0 / side; 3])
}

/// The numbers below the length of `points`, in the order of a curve that leaves no corner before it has been everywhere in
/// it.
fn along(points: &[V3]) -> Vec<u32> {
    let (low, over) = frame(points.iter().copied());
    let key = |(i, p): (u32, &V3)| u64::from(morton_code_3d(*p, low, over)) << 32 | u64::from(i);
    let mut keys: Vec<u64> = (0..).zip(points).map(key).collect();
    keys.sort_unstable();
    keys.into_iter().map(|key| key as u32).collect()
}

/// For each number below `count` all things that have it, one after the other, and where they begin.
fn sorted(count: usize, all: impl Iterator<Item = (u32, u32)> + Clone) -> (Vec<u32>, Vec<u32>) {
    let mut start = vec![0_u32; count + 1];
    for (of, _) in all.clone() {
        start[of as usize + 1] += 1;
    }
    for i in 0..count {
        start[i + 1] += start[i];
    }
    let mut next = start.clone();
    let mut out = vec![0; start[count] as usize];
    for (of, what) in all {
        let at = &mut next[of as usize];
        out[*at as usize] = what;
        *at += 1;
    }
    (start, out)
}

/// Which of some numbers in a row are left.
struct Left {
    /// For each number itself if it is left, or one further up or down that may be.
    up: Vec<u32>,
    down: Vec<u32>,
}

impl Left {
    /// There is one more at each end, which never goes.
    fn new(count: usize) -> Self {
        let all: Vec<u32> = (0..count as u32 + 2).collect();
        Self {
            up: all.clone(),
            down: all,
        }
    }

    fn take(&mut self, i: u32) {
        self.up[i as usize + 1] = i + 2;
        self.down[i as usize + 1] = i;
    }

    fn end(to: &mut [u32], mut i: u32) -> u32 {
        while to[i as usize] != i {
            to[i as usize] = to[to[i as usize] as usize];
            i = to[i as usize];
        }
        i
    }

    /// Those next to a number that are left, below and above.
    fn beside(&mut self, i: u32) -> [Option<u32>; 2] {
        let last = self.up.len() as u32 - 1;
        let below = Self::end(&mut self.down, i + 1);
        let above = Self::end(&mut self.up, i + 1);
        [
            (below > 0).then(|| below - 1),
            (above < last).then(|| above - 1),
        ]
    }
}

/// Triangles that are being cut into pieces, by numbers of their own.
struct Cutter {
    /// The places of their corners, numbered from none, and their middles.
    corners: Vec<[u32; 3]>,
    middles: Vec<V3>,
    /// The triangles around each place, and how many of them have no piece yet.
    start: Vec<u32>,
    around: Vec<u32>,
    free: Vec<u32>,
    /// The piece of each triangle, and the last that touched each place.
    piece: Vec<u32>,
    touched: Vec<u32>,
    /// How far a piece should reach.
    reach: f32,
}

/// The triangles without a piece next to the one that grows: their middles, what their new corners cost, and their numbers.
#[derive(Default)]
struct Edge {
    middles: [Vec<f32>; 3],
    costs: Vec<f32>,
    all: Vec<u32>,
    scores: Vec<f32>,
}

impl Edge {
    fn clear(&mut self) {
        self.middles.iter_mut().for_each(Vec::clear);
        self.costs.clear();
        self.all.clear();
    }

    fn push(&mut self, t: u32, middle: V3) {
        for (to, v) in self.middles.iter_mut().zip(middle) {
            to.push(v);
        }
        self.costs.push(0.0);
        self.all.push(t);
    }

    fn remove(&mut self, i: usize) {
        for of in &mut self.middles {
            of.swap_remove(i);
        }
        self.costs.swap_remove(i);
        self.all.swap_remove(i);
    }

    /// Where the one is that costs least, counting how far it is from the middle too. Of the same the lowest number.
    fn best(&mut self, middle: V3, reach: f32) -> Option<usize> {
        let count = self.all.len();
        self.scores.resize(count, 0.0);
        let [x, y, z] = &self.middles;
        let (x, y, z) = (&x[..count], &y[..count], &z[..count]);
        let (costs, scores) = (&self.costs[..count], &mut self.scores[..count]);
        for i in 0..count {
            let d = [x[i] - middle[0], y[i] - middle[1], z[i] - middle[2]];
            scores[i] = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt() / reach + costs[i];
        }
        // The least of eight rows at once, and then where that is.
        let (rows, rest) = scores.as_chunks::<8>();
        let mut least = [f32::INFINITY; 8];
        for row in rows {
            for (least, score) in least.iter_mut().zip(row) {
                *least = if *score < *least { *score } else { *least };
            }
        }
        let least = least
            .iter()
            .chain(rest)
            .copied()
            .fold(f32::INFINITY, f32::min);
        let same = (0..count).filter(|i| scores[*i] == least && least < f32::INFINITY);
        same.min_by_key(|i| self.all[*i])
    }
}

impl Cutter {
    /// Numbers a piece for each triangle.
    fn cut(&mut self) -> usize {
        let count = self.corners.len();
        let order = along(&self.middles);
        let mut rank = vec![0; count];
        for (i, t) in (0..).zip(&order) {
            rank[*t as usize] = i;
        }
        let mut free = Left::new(count);
        let (mut next, mut pieces, mut last) = (0, 0, 0);
        let mut edge = Edge::default();
        // Where each triangle is in there, and the last piece that it was beside.
        let mut seat = vec![0_u32; count];
        let mut seen = vec![NONE; count];
        while next < count {
            // Go on beside the piece before, where least is left.
            let left = |t: &u32| -> u32 {
                let own = self.corners[*t as usize];
                own.iter().map(|p| self.free[*p as usize]).sum()
            };
            let mut take = edge.all.iter().min_by_key(|t| (left(t), **t)).copied();
            edge.clear();
            let (mut size, mut sum, mut wide) = (0_usize, [0.0_f32; 3], 0.0_f32);
            while size < PIECE_TRIANGLES {
                let middle = sum.map(|v| v / size.max(1) as f32);
                if take.is_none() {
                    while next < count && self.piece[order[next] as usize] != NONE {
                        next += 1;
                    }
                    if size == 0 {
                        take = order.get(next).copied();
                    } else {
                        // What hangs together with nothing here is done, and the nearest goes on.
                        let far = |i: u32| gap(self.middles[order[i as usize] as usize], middle);
                        let beside = free.beside(last).into_iter().flatten();
                        let near = beside.min_by(|a, b| far(*a).total_cmp(&far(*b)));
                        let wide = 1.5 * self.reach.max(wide);
                        let near = near.filter(|i| size < LEAST || far(*i) <= wide);
                        take = near.map(|i| order[i as usize]);
                    }
                }
                let Some(t) = take else {
                    break;
                };
                let own = t as usize;
                self.piece[own] = pieces;
                last = rank[own];
                free.take(last);
                if seen[own] == pieces {
                    let at = seat[own] as usize;
                    edge.remove(at);
                    if let Some(other) = edge.all.get(at) {
                        seat[*other as usize] = at as u32;
                    }
                }
                if size > 0 {
                    wide = wide.max(gap(self.middles[own], middle));
                }
                size += 1;
                for k in 0..3 {
                    sum[k] += self.middles[own][k];
                }
                let before = edge.all.len();
                for p in self.corners[own] {
                    let p = p as usize;
                    self.free[p] -= 1;
                    if self.touched[p] == pieces {
                        continue;
                    }
                    self.touched[p] = pieces;
                    for t in &self.around[self.start[p] as usize..self.start[p + 1] as usize] {
                        let other = *t as usize;
                        if self.piece[other] != NONE {
                            continue;
                        }
                        if seen[other] != pieces {
                            seen[other] = pieces;
                            seat[other] = edge.all.len() as u32;
                            edge.push(*t, self.middles[other]);
                        } else if (seat[other] as usize) < before {
                            // This corner is no longer new to it.
                            edge.costs[seat[other] as usize] -= CORNER;
                        }
                    }
                }
                for i in before..edge.all.len() {
                    // One that no other triangle needs costs nothing.
                    let new = |p: &&u32| {
                        self.touched[**p as usize] != pieces && self.free[**p as usize] > 1
                    };
                    let new = self.corners[edge.all[i] as usize].iter().filter(new);
                    edge.costs[i] = CORNER * new.count() as f32;
                }
                let middle = sum.map(|v| v / size as f32);
                take = edge.best(middle, self.reach).map(|i| edge.all[i]);
            }
            if size == 0 {
                break;
            }
            pieces += 1;
        }
        pieces as usize
    }
}

/// Gives things numbers from nought in the order in which they come.
struct Numbers {
    all: Vec<u32>,
    /// The number of each, or none, at or after a place that its own number gives. More than half are none.
    table: Vec<u32>,
    shift: u32,
}

impl Numbers {
    /// For at most so many.
    fn new(count: usize) -> Self {
        let size = (2 * count).next_power_of_two().max(2);
        Self {
            all: Vec::with_capacity(count),
            table: vec![NONE; size],
            shift: 32 - size.trailing_zeros(),
        }
    }

    /// The number of a thing, and whether it is new.
    fn of(&mut self, thing: u32) -> (u32, bool) {
        let mut at = (thing.wrapping_mul(0x9e37_79b9) >> self.shift) as usize;
        loop {
            let number = self.table[at];
            if number == NONE {
                let next = self.all.len() as u32;
                self.table[at] = next;
                self.all.push(thing);
                return (next, true);
            }
            if self.all[number as usize] == thing {
                return (number, false);
            }
            at = (at + 1) & (self.table.len() - 1);
        }
    }
}

/// What becomes of some pieces. Vertices that come after all others are new.
struct Halved {
    indices: Vec<u32>,
    /// The places of its corners by numbers of their own, below `count`.
    corners: Vec<[u32; 3]>,
    count: usize,
    /// How much of it can be seen, as [`crate::simpler::Halved::shows`].
    shows: f32,
    new: Vertices,
    /// As [`Maker::places`], of the new ones.
    places: Vec<u32>,
}

/// What becomes of a group.
struct Coarser {
    next: Bound,
    clusters: Vec<Cluster>,
    new: Vertices,
    places: Vec<u32>,
}

/// In so many parts large lists are worked on at once.
const PARTS: usize = 8;

/// For each point the first that is the same.
fn first_there(points: &[V3]) -> Vec<u32> {
    let mut out: Vec<u32> = (0..points.len() as u32).collect();
    let parts = if points.len() < AT_ONCE { 1 } else { PARTS };
    let again = threads::each(parts, |own| {
        let mut known: FxHashMap<[u32; 3], u32> =
            FxHashMap::with_capacity_and_hasher(points.len() / parts, Default::default());
        let mut again = Vec::new();
        for (i, p) in (0..).zip(points) {
            let p @ [x, y, z] = bits(*p);
            let mixed = (x ^ y.rotate_left(11) ^ z.rotate_left(22)).wrapping_mul(0x9e37_79b9);
            if (mixed >> 24) as usize % parts == own {
                let first = *known.entry(p).or_insert(i);
                if first != i {
                    again.push((i, first));
                }
            }
        }
        again
    });
    for (i, first) in again.into_iter().flatten() {
        out[i as usize] = first;
    }
    out
}

fn bits(p: V3) -> [u32; 3] {
    p.map(|v| (v + 0.0).to_bits())
}

impl Maker<'_> {
    fn at(&self, i: u32) -> V3 {
        self.where_with(&[], i)
    }

    /// Where a vertex is, if these are the last ones.
    fn where_with(&self, new: &[V3], i: u32) -> V3 {
        let i = i as usize;
        let (own, made) = (self.of.positions.len(), self.new.positions.len());
        if i < own {
            self.of.positions[i]
        } else if i < own + made {
            self.new.positions[i - own]
        } else {
            new[i - own - made]
        }
    }

    /// Adds vertices to those that there are.
    fn add(&mut self, new: Vertices, places: &[u32]) {
        self.places.extend(places);
        self.new.add(new);
    }

    /// Normal, picture, colour and the rest of a vertex.
    fn look(&self, i: u32) -> (V3, [f32; 2], Option<&[f32; 4]>, &[f32]) {
        let (i, own) = (i as usize, self.of.positions.len());
        let (normals, uvs, colors, more, i) = if i < own {
            (
                self.of.normals,
                self.of.uvs,
                self.of.colors,
                self.of.more,
                i,
            )
        } else {
            let new = &self.new;
            (
                &new.normals[..],
                &new.uvs[..],
                &new.colors[..],
                &new.more[..],
                i - own,
            )
        };
        let more = &more[i * self.more..][..self.more];
        (normals[i], uvs[i], colors.get(i), more)
    }

    /// Cuts triangles into pieces. `corners` are the places of theirs, numbered below `count`. Without `own` they are those of
    /// the surface itself. `new` are the last vertices.
    fn cut(
        &self,
        indices: &[u32],
        (corners, count): (Vec<[u32; 3]>, usize),
        new: &[V3],
        own: Option<Bound>,
    ) -> Vec<Cluster> {
        let at = |i: u32| self.where_with(new, i);
        let triangles = indices.as_chunks::<3>().0;
        let mut out: Vec<Vec<u32>> = Vec::new();
        if triangles.len() <= PIECE_TRIANGLES {
            out.push(indices.to_vec());
        } else {
            let points = |t: &[u32; 3]| t.map(at);
            let middle = |[a, b, c]: [V3; 3]| std::array::from_fn(|k| (a[k] + b[k] + c[k]) / 3.0);
            let area = |[a, b, c]: [V3; 3]| {
                let n = cross3(sub3(b, a), sub3(c, a));
                0.5 * dot3(n, n).sqrt()
            };
            let all: f32 = triangles.iter().map(|t| area(points(t))).sum();
            let one = all / triangles.len() as f32 * PIECE_TRIANGLES as f32;
            let owners = (0..).zip(&corners);
            let owners = owners.flat_map(|(t, own)| own.iter().map(move |p| (*p, t)));
            let (start, around) = sorted(count, owners);
            let free = start.windows(2).map(|w| w[1] - w[0]).collect();
            let mut cutter = Cutter {
                middles: triangles.iter().map(|t| middle(points(t))).collect(),
                start,
                around,
                free,
                piece: vec![NONE; triangles.len()],
                touched: vec![NONE; count],
                reach: (one / std::f32::consts::PI).sqrt().max(f32::MIN_POSITIVE),
                corners,
            };
            out.resize_with(cutter.cut(), Vec::new);
            for (t, piece) in triangles.iter().zip(&cutter.piece) {
                out[*piece as usize].extend(t);
            }
        }
        let cluster = |indices: Vec<u32>| {
            let mut own_places = indices.clone();
            own_places.sort_unstable();
            own_places.dedup();
            let points: Vec<_> = own_places.iter().map(|i| at(*i)).collect();
            let (center, radius) = around_points(&points);
            let own = own.unwrap_or(Bound {
                center,
                radius,
                error: 0.0,
            });
            Cluster {
                indices,
                center,
                radius,
                own,
            }
        };
        out.into_iter().map(cluster).collect()
    }

    /// The pieces of the surface itself. Those of large ones are made in several places at once.
    fn first(&self) -> Vec<Cluster> {
        let all = self.of.indices.as_chunks::<3>().0;
        // The places of each part get numbers in the order in which its triangles come to them.
        let cut = |own: &[u32]| {
            let (mut known, mut count) = (vec![NONE; self.places.len()], 0);
            let number = |i: &u32| {
                let known = &mut known[self.places[*i as usize] as usize];
                if *known == NONE {
                    *known = count;
                    count += 1;
                }
                *known
            };
            let corners: Vec<u32> = own.iter().map(number).collect();
            let corners = corners.as_chunks::<3>().0.to_vec();
            self.cut(own, (corners, count as usize), &[], None)
        };
        if all.len() <= AT_ONCE {
            return cut(all.as_flattened());
        }
        let middle = |t: &[u32; 3]| {
            let [a, b, c] = t.map(|i| self.at(i));
            std::array::from_fn(|k| (a[k] + b[k] + c[k]) / 3.0)
        };
        let order = along(&all.iter().map(middle).collect::<Vec<_>>());
        let parts: Vec<&[u32]> = order.chunks(AT_ONCE).collect();
        let cut = threads::each(parts.len(), |i| {
            let own: Vec<u32> = parts[i].iter().flat_map(|t| all[*t as usize]).collect();
            cut(&own)
        });
        cut.into_iter().flatten().collect()
    }

    /// Neighbours that are made coarser together, and whether each place is in more than one of them, by its first vertex.
    fn groups(&self, clusters: Vec<Cluster>) -> (Vec<Vec<Cluster>>, Vec<bool>) {
        let mut shared = vec![false; self.places.len()];
        if clusters.len() <= TOGETHER {
            return (vec![clusters], shared);
        }
        // Which clusters each place is in, for those that are in several, and how many of those each has in common with each
        // other one. Every part looks at some of the places.
        let parts = if clusters.len() < 1000 { 1 } else { PARTS };
        let wide = self.places.len().div_ceil(parts);
        let found = threads::each(parts, |part| {
            let begin = part * wide;
            let mut last = vec![NONE; wide];
            let mut both: Vec<(u32, u32)> = Vec::new();
            for (c, cluster) in (0..).zip(&clusters) {
                for i in &cluster.indices {
                    let p = self.places[*i as usize];
                    let Some(last) = last.get_mut((p as usize).wrapping_sub(begin)) else {
                        continue;
                    };
                    if *last != c {
                        if *last != NONE {
                            both.push((p, *last));
                            both.push((p, c));
                        }
                        *last = c;
                    }
                }
            }
            both.sort_unstable();
            both.dedup();
            let mut pairs: Vec<(u32, u32)> = Vec::new();
            for of in both.chunk_by(|a, b| a.0 == b.0) {
                for (_, a) in of {
                    pairs.extend(of.iter().filter(|(_, b)| a != b).map(|(_, b)| (*a, *b)));
                }
            }
            pairs.sort_unstable();
            let same = pairs.chunk_by(|a, b| a == b);
            let counted: Vec<_> = same.map(|same| (same[0], same.len() as u32)).collect();
            (both, counted)
        });
        let mut pairs: Vec<((u32, u32), u32)> = Vec::new();
        for (_, counted) in &found {
            pairs.extend(counted);
        }
        pairs.sort_unstable();
        let mut beside: Vec<(u32, u32)> = Vec::new();
        let mut start = vec![0_u32; clusters.len() + 1];
        for same in pairs.chunk_by(|a, b| a.0 == b.0) {
            let (one, other) = same[0].0;
            beside.push((other, same.iter().map(|(_, count)| count).sum()));
            start[one as usize + 1] += 1;
        }
        for i in 0..clusters.len() {
            start[i + 1] += start[i];
        }
        let near = |c: u32| &beside[start[c as usize] as usize..start[c as usize + 1] as usize];
        let mut group = vec![NONE; clusters.len()];
        let mut groups: Vec<Vec<u32>> = Vec::new();
        let order = along(&clusters.iter().map(|c| c.center).collect::<Vec<_>>());
        let mut common: Vec<(u32, u32)> = Vec::new();
        for (at, first) in order.iter().enumerate() {
            if group[*first as usize] != NONE {
                continue;
            }
            let own = groups.len() as u32;
            let mut all = vec![*first];
            group[*first as usize] = own;
            common.clear();
            let mut later = at;
            while all.len() < TOGETHER {
                let c = all[all.len() - 1];
                for (other, count) in near(c).iter().filter(|(o, _)| group[*o as usize] == NONE) {
                    match common.iter_mut().find(|(known, _)| known == other) {
                        Some((_, sum)) => *sum += count,
                        None => common.push((*other, *count)),
                    }
                }
                common.retain(|(c, _)| group[*c as usize] == NONE);
                // The one with most of its edge there already.
                let part = |(c, count): &(u32, u32)| {
                    let around: u32 = near(*c).iter().map(|(_, count)| count).sum();
                    *count as f32 / around as f32
                };
                let best = common
                    .iter()
                    .max_by(|x, y| part(x).total_cmp(&part(y)).then(y.0.cmp(&x.0)));
                let best = best.map(|(c, _)| *c).or_else(|| {
                    // Nothing hangs together with these. The next along the curve may be near.
                    later += 1;
                    while order.get(later).is_some_and(|c| group[*c as usize] != NONE) {
                        later += 1;
                    }
                    let near = |c: &&u32| {
                        let (a, b) = (&clusters[*first as usize], &clusters[**c as usize]);
                        gap(a.center, b.center) < 4.0 * (a.radius + b.radius)
                    };
                    order.get(later).filter(near).copied()
                });
                let Some(best) = best else {
                    break;
                };
                group[best as usize] = own;
                all.push(best);
            }
            groups.push(all);
        }
        // What was left over between others goes to the one it has most in common with.
        for own in (0..groups.len()).rev() {
            if groups[own].len() >= ALONE {
                continue;
            }
            let mut to: Vec<(u32, u32)> = Vec::new();
            for (c, count) in groups[own].iter().flat_map(|c| near(*c)) {
                let other = group[*c as usize];
                if other as usize != own {
                    match to.iter_mut().find(|(known, _)| *known == other) {
                        Some((_, sum)) => *sum += count,
                        None => to.push((other, *count)),
                    }
                }
            }
            to.retain(|(g, _)| groups[*g as usize].len() + groups[own].len() <= 2 * TOGETHER);
            if let Some((to, _)) = to.iter().max_by_key(|(g, count)| (*count, *g)) {
                for c in std::mem::take(&mut groups[own]) {
                    group[c as usize] = *to;
                    groups[*to as usize].push(c);
                }
            }
        }
        let all = found
            .iter()
            .flat_map(|(both, _)| both.chunk_by(|a, b| a.0 == b.0));
        for of in all {
            let first = group[of[0].1 as usize];
            shared[of[0].0 as usize] = of.iter().any(|(_, c)| group[*c as usize] != first);
        }
        let mut clusters: Vec<Option<Cluster>> = clusters.into_iter().map(Some).collect();
        let take = |c: u32| clusters[c as usize].take();
        let mut take = take;
        let groups = groups.into_iter().filter(|all| !all.is_empty());
        let groups = groups.map(|all| all.into_iter().filter_map(&mut take).collect());
        (groups.collect(), shared)
    }

    fn area(&self, indices: &[u32], new: &[V3]) -> f32 {
        let area = |t: &[u32; 3]| {
            let [a, b, c] = t.map(|i| self.where_with(new, i));
            let n = cross3(sub3(b, a), sub3(c, a));
            dot3(n, n).sqrt()
        };
        indices.as_chunks::<3>().0.iter().map(area).sum()
    }

    /// How many numbers say how a vertex is lit.
    const fn light(&self) -> usize {
        3 + if self.of.colors.is_empty() { 0 } else { 4 }
    }

    /// What the simplifier has to know of vertices: how they are lit, and what else strays with them.
    fn numbers(&self, all: impl ExactSizeIterator<Item = u32>) -> (Vec<f32>, Vec<f32>) {
        let mut lit = Vec::with_capacity(all.len() * self.light());
        let mut slid = Vec::with_capacity(all.len() * (2 + self.more));
        for i in all {
            let (normal, uv, color, more) = self.look(i);
            lit.extend(normal.map(|v| v * TURN));
            lit.extend(color.into_iter().flatten().map(|v| v * TINT));
            slid.extend(uv.map(|v| v * self.slid));
            slid.extend(more);
        }
        (lit, slid)
    }

    /// The way back. `was` says which vertex is meant by a number of the simplifier.
    fn vertices(&self, new: Moved, was: impl Fn(u32) -> u32) -> Vertices {
        let own = self.of.positions.len();
        let first = |i: &u32| {
            let i = was(*i);
            (i as usize).checked_sub(own).map_or(i, |i| self.new.was[i])
        };
        let unit = |lit: &[f32]| {
            let n = [lit[0], lit[1], lit[2]];
            let long = dot3(n, n).sqrt();
            if long > 0.0 {
                n.map(|v| v / long)
            } else {
                [0.0, 1.0, 0.0]
            }
        };
        let picture = |(s, i): (&[f32], &u32)| {
            if self.slid > 0.0 {
                [s[0] / self.slid, s[1] / self.slid]
            } else {
                self.look(was(*i)).1
            }
        };
        let slid = || new.slid.chunks_exact(2 + self.more);
        let lit = || new.lit.chunks_exact(self.light());
        let color = |lit: &[f32]| {
            lit[3..]
                .first_chunk::<4>()
                .map(|c| c.map(|v| (v / TINT).clamp(0.0, 1.0)))
        };
        Vertices {
            was: new.was.iter().map(first).collect(),
            normals: lit().map(unit).collect(),
            uvs: slid().zip(&new.was).map(picture).collect(),
            colors: lit().filter_map(color).collect(),
            more: slid().flat_map(|s| &s[2..]).copied().collect(),
            positions: new.positions,
        }
    }

    /// Half as many triangles for the same surface. `None` when it cannot be done.
    fn halve(&self, group: &[Cluster], shared: &[bool]) -> Option<Halved> {
        // Vertices and places get numbers in the order in which its triangles come to them.
        let count = group.iter().map(|c| c.indices.len()).sum();
        let (mut known, mut there) = (Numbers::new(count), Numbers::new(count));
        let mut places = Vec::<u32>::with_capacity(count);
        let mut parts: Vec<u32> = Vec::new();
        let own = self.of.positions.len();
        let mut indices: Vec<u32> = Vec::with_capacity(count);
        for i in group.iter().flat_map(|c| &c.indices) {
            let (vertex, new) = known.of(*i);
            indices.push(vertex);
            if !new {
                continue;
            }
            let (place, new) = there.of(self.places[*i as usize]);
            places.push(place);
            if new && self.moving {
                let was = (*i as usize).checked_sub(own).map(|i| self.new.was[i]);
                let place = self.places[was.unwrap_or(*i) as usize];
                parts.push(self.parts[place as usize]);
            }
        }
        let all = known.all;
        let positions: Vec<V3> = all.iter().map(|i| self.at(*i)).collect();
        let (lit, slid) = self.numbers(all.iter().copied());
        let held = |i: &u32| {
            let i = *i as usize;
            shared[self.places[i] as usize] || self.of.held.get(i).is_some_and(|held| *held)
        };
        let known = Known {
            places: &places,
            parts: &parts,
            stands: &self.stands,
        };
        let made = Whole {
            indices: &indices,
            positions: &positions,
            lit: &lit,
            light: self.light(),
            slid: &slid,
            far: 2 + self.more,
            parts: &[],
            held: &all.iter().map(held).collect::<Vec<_>>(),
            moving: self.moving,
        };
        let made = made.piece(known, indices.len() / 6);
        let before: f32 = group.iter().map(|c| self.area(&c.indices, &[])).sum();
        let (shows, beside, made) = (made.shows, made.beside, made.made);
        let number = |i: &u32| {
            let i = *i as usize;
            all.get(i)
                .copied()
                .unwrap_or((self.places.len() + i - all.len()) as u32)
        };
        let mut left = made.indices;
        if left.is_empty() {
            // Something has to stand for it.
            left.extend(&indices[..3]);
        }
        let out: Vec<u32> = left.iter().map(number).collect();
        let new = made.moved;
        let bare = !self.moving && self.area(&out, &new.positions) < LEFT * before;
        if out.len() * 100 > indices.len() * STUCK || bare {
            return None;
        }
        let place = |i: &u32| {
            let at = number(i);
            self.places.get(at as usize).copied().unwrap_or(at)
        };
        // Those of new vertices come after all others.
        let old = there.all.len() as u32;
        for i in &beside {
            let i = *i as usize;
            let new = |i: usize| old + (i - all.len()) as u32;
            places.push(places.get(i).copied().unwrap_or_else(|| new(i)));
        }
        let corner = |i: &u32| places[*i as usize];
        let corners: Vec<u32> = left.iter().map(corner).collect();
        Some(Halved {
            corners: corners.as_chunks::<3>().0.to_vec(),
            count: old as usize + beside.len(),
            places: beside.iter().map(place).collect(),
            indices: out,
            shows,
            new: self.vertices(new, |i| all[i as usize]),
        })
    }

    /// What becomes of a group: how far that strays, and the pieces that it is cut into.
    fn coarser(&self, group: &[Cluster], shared: &[bool]) -> Coarser {
        let spheres: Vec<_> = group.iter().map(|c| (c.own.center, c.own.radius)).collect();
        let (center, radius) = around(&spheres);
        let halved = self.halve(group, shared);
        let mut next = Bound {
            center,
            radius,
            error: f32::MAX,
        };
        let Some(Halved {
            indices,
            corners,
            count,
            shows,
            new,
            places,
        }) = halved
        else {
            return Coarser {
                next,
                clusters: Vec::new(),
                new: Vertices::default(),
                places: Vec::new(),
            };
        };
        let mut clusters = self.cut(&indices, (corners, count), &new.positions, Some(next));
        let before = group.iter().map(|c| c.own.error).fold(0.0, f32::max);
        next.error = shows.max(before);
        for cluster in &mut clusters {
            cluster.own = next;
        }
        Coarser {
            next,
            clusters,
            new,
            places,
        }
    }
}

/// Simpler versions of a surface.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Versions {
    /// Indices from the number of vertices on are for those in `new`.
    pub all: Vec<Vec<u32>>,
    pub new: Vertices,
}

impl Surface<'_> {
    /// One version for each of these errors, which grow: triangles that are nowhere further than about so much from these, in
    /// the units of the positions, or so few that nothing is left. Unlike [`Surface::coarser`] it thins out leaves, and if
    /// vertices may be `moving`, versions have some of their own.
    ///
    /// # Errors
    /// If an index has no vertex, or the lists of what vertices have differ in length.
    pub fn versions(&self, moving: bool, errors: &[f32]) -> Result<Versions, Unfit> {
        let maker = self.maker(moving)?;
        let (lit, slid) = maker.numbers(0..self.positions.len() as u32);
        let whole = Whole {
            indices: self.indices,
            positions: self.positions,
            lit: &lit,
            light: maker.light(),
            slid: &slid,
            far: 2 + maker.more,
            parts: &[],
            held: self.held,
            moving,
        };
        let until: Vec<Until> = (errors.iter())
            .map(|error| Until {
                triangles: 0,
                error: *error,
            })
            .collect();
        let mut out = Versions::default();
        for mut version in whole.simpler(&until)? {
            let more = out.new.was.len() as u32;
            let own = self.positions.len() as u32;
            for i in version.indices.iter_mut().filter(|i| **i >= own) {
                *i += more;
            }
            out.all.push(version.indices);
            out.new.add(maker.vertices(version.moved, |i| i));
        }
        Ok(out)
    }

    /// What makes them, once it is known that all fits.
    fn maker(&self, moving: bool) -> Result<Maker<'_>, Unfit> {
        let count = self.positions.len();
        let more = self.more.len() / count.max(1);
        if self.normals.len() != count
            || self.uvs.len() != count
            || !(self.colors.is_empty() || self.colors.len() == count)
            || self.more.len() != more * count
            || more > 16
            || !(self.held.is_empty() || self.held.len() == count)
        {
            return Err(Unfit::Lists);
        }
        if let Some(i) = self.indices.iter().find(|i| **i as usize >= count) {
            return Err(Unfit::Index(*i));
        }
        Ok(Maker {
            of: self,
            moving,
            new: Vertices::default(),
            places: Vec::new(),
            parts: Vec::new(),
            stands: Vec::new(),
            slid: self.length_of_uv(),
            more,
        })
    }

    /// Cuts it into pieces and makes coarser ones, as [`Surface::pieces`] does. If vertices may be `moving`, coarser pieces
    /// have some of their own.
    ///
    /// # Errors
    /// If an index has no vertex, or the lists of what vertices have differ in length.
    pub fn tree(&self, moving: bool) -> Result<Tree, Unfit> {
        let mut maker = self.maker(moving)?;
        let extent = self.extent();
        if self.indices.len() < 3 || extent <= 0.0 || !extent.is_finite() {
            return Ok(Tree::default());
        }
        maker.places = first_there(self.positions);
        if moving {
            (maker.parts, maker.stands) = stands(self.positions, &maker.places, self.indices);
        }
        let mut out = Pieces::default();
        // Each round has half as many as the one before.
        out.indices.reserve(2 * self.indices.len());
        let mut clusters = maker.first();
        while !clusters.is_empty() {
            let (groups, shared) = maker.groups(clusters);
            let coarser = threads::each(groups.len(), |i| maker.coarser(&groups[i], &shared));
            clusters = Vec::new();
            let own = maker.places.len() as u32;
            for (group, coarser) in groups.iter().zip(coarser) {
                let Coarser {
                    next,
                    clusters: mut made,
                    new,
                    mut places,
                } = coarser;
                let before = maker.places.len() as u32 - own;
                let all = made.iter_mut().flat_map(|c| &mut c.indices);
                for i in all.chain(&mut places).filter(|i| **i >= own) {
                    *i += before;
                }
                maker.add(new, &places);
                for cluster in group {
                    out.all.push(Piece {
                        center: cluster.center,
                        radius: cluster.radius,
                        own: cluster.own,
                        next,
                        first: out.indices.len() as u32,
                        count: cluster.indices.len() as u32,
                    });
                    out.indices.extend(&cluster.indices);
                }
                clusters.extend(made);
            }
            // The first round has all of the surface itself.
            if out.finest == 0 {
                out.finest = out.indices.len();
            }
        }
        Ok(Tree {
            pieces: out,
            new: maker.new,
        })
    }
}
