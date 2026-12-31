//! A surface in small pieces that come in several sizes, for models with more triangles than a picture has pixels. What is
//! near can then be fine while the rest of the same model is coarse, and no gap opens between the two. Neighbouring pieces
//! are taken together, their common triangles halved while the edge around them stays, and the rest is cut into pieces again.
//!
//! The idea is that of Karis, Stubbe and Wihlidal, "Nanite: a deep dive" (2021), and how the steps follow each other is as in
//! `clusterlod.h` by Arseny Kapoulkine (MIT).
use crate::Surface;
use crate::cut::{AT_ONCE, Kind, PARTS, along, around_points, first_there, gap, pieces, sphere};
use crate::quant::{cross3, dot3, sub3};
use crate::simpler::{Known, Moved, Stand, TINT, TURN, Unfit, Until, Whole, stands};

type V3 = [f32; 3];
/// No piece has more triangles.
pub const PIECE_TRIANGLES: usize = 128;
const NONE: u32 = u32::MAX;

/// What the pieces are like.
const KIND: Kind = Kind {
    triangles: PIECE_TRIANGLES,
    least: PIECE_TRIANGLES / 3,
    vertices: usize::MAX,
    corner: 0.5,
    turn: 0.0,
};
/// How many are taken together, more or less, and how few are not left alone.
const TOGETHER: usize = 16;
const ALONE: usize = 6;
/// Pieces that keep more percent of their triangles than this are not made coarser.
const STUCK: usize = 85;
/// Nor is what is left of a whole model, if it would then have fewer triangles than this. It saves nothing, and somebody who
/// walks towards the model sees it jump from one shape to the next.
const FEW: usize = 48;
/// The leaves of a crown are all about as large, and it would lose half of them everywhere at the same distance. So a group
/// of them is taken for up to this part further off than it is, each by another.
const SPREAD: f32 = 0.25;
/// Where vertices stay, nor are those that would lose more of their surface than leaves this part of it, which leaves and
/// needles do. Where they may move, other leaves grow.
const LEFT: f32 = 0.75;
/// How far something strays from the surface, and a sphere around all that depends on it.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bound {
    pub center: [f32; 3],
    pub radius: f32,
    /// In the units of the positions. As large as it gets for what nothing coarser stands for.
    pub error: f32,
}

/// Neighbouring triangles.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Piece {
    /// A sphere around it.
    pub center: [f32; 3],
    pub radius: f32,
    /// How far it strays. The same for all pieces that replace the same finer ones.
    pub own: Bound,
    /// How far those stray that replace it and its neighbours.
    pub next: Bound,
    /// Its first index and how many it has.
    pub first: u32,
    pub count: u32,
}

/// Pieces of a surface, and coarser ones that may stand for them.
///
/// Say for every bound whether it strays by little enough, and take each piece whose own does and
/// whose next does not. Together they are the whole surface without gaps, as long as a bound never
/// strays by little enough while one inside of its sphere with a smaller error does not.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pieces {
    pub all: Vec<Piece>,
    /// Those of the pieces that are the surface itself come first.
    pub indices: Vec<u32>,
    /// How many those are.
    pub finest: usize,
}

impl Piece {
    /// Whether it is in the picture, when `fine` says whether something strays by little enough.
    pub fn stands(&self, fine: impl Fn(&Bound) -> bool) -> bool {
        (self.own.error <= 0.0 || fine(&self.own)) && !fine(&self.next)
    }
}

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
    thinned: bool,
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
            let (piece, count) = pieces((corners, count), None, |t| triangles[t].map(at), KIND);
            out.resize_with(count, Vec::new);
            for (t, piece) in triangles.iter().zip(&piece) {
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
        let until = Until {
            triangles: indices.len() / 6,
            error: f32::MAX,
        };
        let made = made.piece(known, until);
        let before: f32 = group.iter().map(|c| self.area(&c.indices, &[])).sum();
        let (shows, thinned, beside, made) = (made.shows, made.thinned, made.beside, made.made);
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
            thinned,
            new: self.vertices(new, |i| all[i as usize]),
        })
    }

    /// What becomes of a group: how far that strays, and the pieces that it is cut into. The `last` one is all there is.
    fn coarser(&self, group: &[Cluster], shared: &[bool], last: bool) -> Coarser {
        let spheres: Vec<_> = group.iter().map(|c| (c.own.center, c.own.radius)).collect();
        let (center, radius) = around(&spheres);
        let all: usize = group.iter().map(|c| c.indices.len() / 3).sum();
        let halved = (!last || all >= 2 * FEW)
            .then(|| self.halve(group, shared))
            .flatten();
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
            thinned,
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
        let shows = if thinned {
            // Any number that is another one for each group and always the same.
            let own = group[0].indices[0].wrapping_mul(0x9e37_79b9) >> 16;
            shows * (1.0 + SPREAD * own as f32 / 65536.0)
        } else {
            shows
        };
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
    /// the units of the positions, or so few that nothing is left. It thins out leaves, and if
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

    /// Cuts it into pieces and makes coarser ones, which may stand for them. If vertices may be `moving`, coarser pieces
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
            let coarser = threads::each(groups.len(), |i| {
                maker.coarser(&groups[i], &shared, groups.len() == 1)
            });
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
