//! Simpler versions of a surface, all of them in one go: edges vanish one after the other, always the one that would be
//! missed least, and on the way every version that somebody asked for is kept.
//!
//! What it follows: the errors of Garland and Heckbert, "Surface Simplification Using Quadric Error Metrics" (1997), with
//! what else a vertex has as in Hoppe, "New Quadric Metric for Simplifying Meshes with Appearance Attributes" (1999), and
//! from Arseny Kapoulkine's meshoptimizer (MIT) how both are weighed against each other, how borders are kept and when a
//! triangle counts as turned over. Different here: every sum is kept relative to the vertex that it belongs to, so that it
//! stays exact in models with millions of triangles, leaves and needles are thinned out while the others grow to cover as
//! much (Cook and others, "Stochastic Simplification of Aggregate Detail", 2007), the order is strict, and the distance
//! that a version reports is measured on it afterwards.
use crate::quant::{FxHashMap, cross3, dot3, sub3};
use std::cmp::Reverse;
use std::collections::BinaryHeap;

mod nearest;
mod stands;
mod wider;

use nearest::{Grid, to_triangle};
pub(crate) use stands::{Known, Stand, stands};
use wider::thickness;

type V3 = [f32; 3];
const NONE: u32 = u32::MAX;

/// What each thing weighs against how far a surface is from where it was. Found by trying on seventeen models of all kinds,
/// see `examples/simplify_yardstick`.
///
/// Where a surface ends, where two materials meet, and where only a picture or a crease does.
const OPEN: f32 = 10.0;
const LINE: f32 = 3.0;
const SEAM: f32 = 0.15;
/// Normals and colours, by which `Whole::lit` should be multiplied beforehand.
pub const TURN: f32 = 0.2;
pub const TINT: f32 = 0.5;
/// How far pictures and poses stray.
const SLID: f32 = 0.03;
/// How much a place that could be anywhere would rather be in the middle.
const HOLD: f32 = 0.0003;
/// What it costs to lose a part that stands free, one that lies on a larger one, or one of many leaves, in half of its size.
const PART: f32 = 0.6;
const LAID: f32 = 0.2;
const LEAVES: f32 = 1.5;
/// What stands free and is narrower than this part of its size costs less, as it covers less, but still more than what lies on
/// something.
const THICK: f32 = 0.6;
const LEAST: f32 = 0.25;
/// Leaves cover at least this part of a square as long as they are. A twig that has become flat is none.
const WIDE: f32 = 0.05;
/// How much of wrong light and paint shows, against being off by as much.
const PAINT: f32 = 0.5;
/// What it costs that a long bar ends as one triangle, a spike, in parts of losing it.
const SPIKE: f32 = 0.12;
/// A new sharp edge shows less than this times the width of what went there, in parts of the size of the face beside it. None
/// comes where normals would turn by less than about 18 degrees.
const CREASE: f32 = 2.0;
const TURNED: f32 = 0.004;
/// How many times as large as its thickness squared a front has to be for a thin body to stay on its outer side.
const THIN: f32 = 200.0;
/// How much of the surface of a leaf that is gone its neighbour takes over, and how much a leaf gets back of what it lost with
/// a corner. With all of it a crown grows beyond where it was, because large leaves reach further out and hide each other
/// less.
const HEIR: f32 = 0.6;
const BACK: f32 = 0.5;
/// Leaves that stand apart hide nothing of each other, so there it is all of both. They begin to when the square of how far
/// the next one is away is this many times their surface, and do from the second on.
const APART: [f32; 2] = [2.0, 6.0];

/// Triangles and all that their vertices have.
#[derive(Clone, Copy, Debug)]
pub struct Whole<'a> {
    pub indices: &'a [u32],
    pub positions: &'a [V3],
    /// What tells how it is lit, such as normals and colours: `light` numbers for each vertex, at most 8.
    pub lit: &'a [f32],
    pub light: usize,
    /// What can stray like a position does, in the same units: where it is in pictures, how far a pose takes it. `far`
    /// numbers for each vertex, at most 20.
    pub slid: &'a [f32],
    pub far: usize,
    /// The material of each vertex, or none if all have the same.
    pub parts: &'a [u32],
    /// Vertices that stay where they are, or none.
    pub held: &'a [bool],
    /// Whether the vertices that are left may go to where they fit best. That is closer to the original with as many
    /// triangles, but takes new vertices.
    pub moving: bool,
}

/// When a version is taken: as soon as it has no more triangles, or when all that is left to do strays further.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Until {
    pub triangles: usize,
    pub error: f32,
}

/// A simpler version.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Simpler {
    /// Those from the number of vertices on are new, in the order of `moved`. The others are as they were.
    pub indices: Vec<u32>,
    pub moved: Moved,
    /// How far the furthest vertex of either is from the surface of the other, or somewhat more. In the middle of a
    /// triangle it can be up to a fifth more than this. Leaves that others took the place of are not in here, nor any
    /// other small sheets of which there are many, such as bolts.
    pub strays: f32,
    /// The size of the largest of those that is gone or has grown for others, or nothing.
    pub thinned: f32,
}

/// Why nothing can be made of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unfit {
    /// The lists of what vertices have are not as long as there are vertices, or each has too many numbers.
    Lists,
    /// There is no vertex with this number.
    Index(u32),
    /// More triangles than can be numbered.
    Large,
}

impl std::fmt::Display for Unfit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Lists => f.write_str("the lists of what the vertices have do not fit"),
            Self::Index(i) => write!(f, "there is no vertex {i}"),
            Self::Large => f.write_str("too many triangles"),
        }
    }
}

impl std::error::Error for Unfit {}

/// Vertices that went elsewhere. All else that they have is as before.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Moved {
    /// Which of the original each one was.
    pub was: Vec<u32>,
    pub positions: Vec<V3>,
    /// As in the original, one vertex after the other. Normals can have become shorter.
    pub lit: Vec<f32>,
    pub slid: Vec<f32>,
}

/// The sum of squares of how far a point is from planes, and how much those weigh. Points are relative to a place of its
/// own.
#[derive(Clone, Copy, Default)]
struct Planes {
    a: [f32; 6],
    b: V3,
    c: f32,
    w: f32,
    /// How much surface they stand for.
    area: f32,
}

#[inline]
fn form(a: &[f32; 6], [x, y, z]: V3) -> V3 {
    [
        a[0] * x + a[3] * y + a[4] * z,
        a[3] * x + a[1] * y + a[5] * z,
        a[4] * x + a[5] * y + a[2] * z,
    ]
}

impl Planes {
    /// A plane through where all is relative to, upright on `n`. Of its weight so much `counts`.
    fn plane(n: V3, weight: f32, counts: f32) -> Self {
        let m = n.map(|v| v * weight);
        Self {
            a: [
                n[0] * m[0],
                n[1] * m[1],
                n[2] * m[2],
                n[0] * m[1],
                n[0] * m[2],
                n[1] * m[2],
            ],
            w: counts,
            ..Self::default()
        }
    }

    #[inline]
    fn at(&self, p: V3) -> f32 {
        let ap = form(&self.a, p);
        (dot3(ap, p) + 2.0 * dot3(self.b, p) + self.c).max(0.0)
    }

    /// The same, relative to a point that is `d` away from the one before.
    fn from(&self, d: V3) -> Self {
        let ad = form(&self.a, d);
        Self {
            a: self.a,
            b: std::array::from_fn(|k| self.b[k] + ad[k]),
            c: self.at(d),
            w: self.w,
            area: self.area,
        }
    }

    /// The planes of a surface that has become as many times as large.
    fn grow(&mut self, times: f32) {
        self.b = self.b.map(|v| v * times);
        self.c *= times * times;
        self.area *= times * times;
    }

    fn add(&mut self, other: &Self) {
        for (to, v) in self.a.iter_mut().zip(other.a) {
            *to += v;
        }
        for (to, v) in self.b.iter_mut().zip(other.b) {
            *to += v;
        }
        self.c += other.c;
        self.w += other.w;
        self.area += other.area;
    }
}

/// The sum of squares of how far `K` numbers are from what they were on the surface at a point. Points and numbers are
/// relative to those of a vertex.
#[derive(Clone, Copy)]
struct Fit<const K: usize> {
    a: [f32; 6],
    b: V3,
    c: f32,
    g: [[f32; K]; 3],
    h: [f32; K],
}

impl<const K: usize> Default for Fit<K> {
    fn default() -> Self {
        Self {
            a: [0.0; 6],
            b: [0.0; 3],
            c: 0.0,
            g: [[0.0; K]; 3],
            h: [0.0; K],
        }
    }
}

impl<const K: usize> Fit<K> {
    /// The numbers that fit best at a point.
    fn best(&self, p: V3, w: f32) -> [f32; K] {
        let over = if w > 0.0 { 1.0 / w } else { 0.0 };
        std::array::from_fn(|k| {
            (self.g[0][k] * p[0] + self.g[1][k] * p[1] + self.g[2][k] * p[2] + self.h[k]) * over
        })
    }

    /// Adds what it says about where a point should be if its numbers are always those that fit best there, `times` over.
    fn pull(&self, w: f32, times: f32, a: &mut [f32; 6], b: &mut V3) {
        if w <= 0.0 {
            return;
        }
        let sum = |x: &[f32; K], y: &[f32; K]| {
            let mut out = 0.0;
            for k in 0..K {
                out += x[k] * y[k];
            }
            out / w
        };
        let g = &self.g;
        let both = [(0, 0), (1, 1), (2, 2), (0, 1), (0, 2), (1, 2)];
        for (to, (own, (i, j))) in a.iter_mut().zip(self.a.iter().zip(both)) {
            *to += (own - sum(&g[i], &g[j])) * times;
        }
        for i in 0..3 {
            b[i] += (self.b[i] - sum(&g[i], &self.h)) * times;
        }
    }

    /// A triangle on which the numbers change by `g` along each axis, with `h` at the vertex.
    fn new(g: [[f32; K]; 3], h: [f32; K], w: f32) -> Self {
        let sum = |a: &[f32; K], b: &[f32; K]| {
            let mut out = 0.0;
            for k in 0..K {
                out += a[k] * b[k];
            }
            out * w
        };
        Self {
            a: [
                sum(&g[0], &g[0]),
                sum(&g[1], &g[1]),
                sum(&g[2], &g[2]),
                sum(&g[0], &g[1]),
                sum(&g[0], &g[2]),
                sum(&g[1], &g[2]),
            ],
            b: [sum(&g[0], &h), sum(&g[1], &h), sum(&g[2], &h)],
            c: sum(&h, &h),
            g: g.map(|row| row.map(|v| v * w)),
            h: h.map(|v| v * w),
        }
    }

    /// The same on a surface that has become as many times as large.
    fn grow(&mut self, times: f32) {
        self.b = self.b.map(|v| v * times);
        self.c *= times * times;
        self.g = self.g.map(|row| row.map(|v| v * times));
        self.h = self.h.map(|v| v * times * times);
    }

    #[inline]
    fn at(&self, p: V3, s: &[f32; K], w: f32) -> f32 {
        let ap = form(&self.a, p);
        let mut out = dot3(ap, p) + 2.0 * dot3(self.b, p) + self.c;
        let mut more = 0.0;
        for k in 0..K {
            let there = self.g[0][k] * p[0] + self.g[1][k] * p[1] + self.g[2][k] * p[2] + self.h[k];
            more += s[k] * (s[k] * w - 2.0 * there);
        }
        out += more;
        out.max(0.0)
    }

    /// The same with the numbers that fit best there.
    #[inline]
    fn least(&self, p: V3, w: f32) -> f32 {
        let mut more = 0.0;
        for k in 0..K {
            let there = self.g[0][k] * p[0] + self.g[1][k] * p[1] + self.g[2][k] * p[2] + self.h[k];
            more += there * there;
        }
        let out = dot3(form(&self.a, p), p) + 2.0 * dot3(self.b, p) + self.c;
        (out - more / w).max(0.0)
    }

    fn from(&self, d: V3, e: &[f32; K], w: f32) -> Self {
        let ad = form(&self.a, d);
        let mut out = *self;
        for i in 0..3 {
            let mut eg = 0.0;
            for k in 0..K {
                eg += e[k] * self.g[i][k];
            }
            out.b[i] = self.b[i] + ad[i] - eg;
        }
        out.c = self.at(d, e, w);
        for k in 0..K {
            out.h[k] += self.g[0][k] * d[0] + self.g[1][k] * d[1] + self.g[2][k] * d[2] - w * e[k];
        }
        out
    }

    fn add(&mut self, other: &Self) {
        for (to, v) in self.a.iter_mut().zip(other.a) {
            *to += v;
        }
        for i in 0..3 {
            self.b[i] += other.b[i];
            for k in 0..K {
                self.g[i][k] += other.g[i][k];
            }
        }
        self.c += other.c;
        for k in 0..K {
            self.h[k] += other.h[k];
        }
    }
}

/// What belongs to one vertex.
#[derive(Clone, Copy)]
struct Paint<const L: usize, const D: usize> {
    light: Fit<L>,
    far: Fit<D>,
    w: f32,
}

/// A neighbour of a place.
struct Near {
    place: u32,
    /// How often an edge goes there and how often one comes back. The same where both sides have a triangle.
    out: u16,
    back: u16,
    /// The third corner of the first triangle there, and whether another one has a different one.
    third: u32,
    more: bool,
    /// Which of its vertices the first vertex of the place in the middle is joined to.
    to: u32,
}

/// All that is around a place.
#[derive(Default)]
struct Around {
    near: Vec<Near>,
    /// Pairs of a vertex of the place in the middle and one of a neighbour, where the first is not its first.
    pairs: Vec<(u32, u32)>,
}

impl Around {
    fn open(&self) -> bool {
        self.near.iter().any(Near::open)
    }
}

impl Near {
    /// Whether the surface ends at this edge. It does too where it has a front and a back that share their corners.
    fn open(&self) -> bool {
        self.out != self.back || !self.more
    }
}

/// The best that can become of a place.
#[derive(Clone, Copy)]
struct Best {
    /// The square of how far off that is, and the same by how much surface it is about, which is what decides who is first.
    off: f32,
    cost: f32,
    to: u32,
}

const NEVER: Best = Best {
    off: f32::INFINITY,
    cost: f32::INFINITY,
    to: NONE,
};

/// Triangles that hang together.
#[derive(Clone, Default)]
struct Island {
    /// The first of its places.
    place: u32,
    /// Where its triangles begin in `Work::parts`, and how many it has and has left.
    first: u32,
    count: u32,
    left: u32,
    middle: V3,
    /// Half of the way across.
    reach: f32,
    /// How much surface it stands for.
    area: f32,
    /// How much of that can be seen from one side: half for a leaf with a front and a back.
    side: f32,
    /// How much more surface that is than there is around a place, and what counts for as much.
    much: f32,
    /// Whether something in it has to stay where it is, and all of it with that.
    held: bool,
    /// If it is one of many of its kind, such as a leaf: whether it is, and those next to it that are left.
    leaf: bool,
    before: u32,
    after: u32,
    /// How far off it is without it.
    off: f32,
    /// Whether it is gone, or has grown for one that is.
    thinned: bool,
    /// Whether it is gone as a whole.
    gone: bool,
    /// How far it reaches away from all larger ones, if that is known already.
    free: Option<f32>,
    /// How thick it is if it is a closed body without hollows, or else nothing, see `wider`.
    thick: f32,
    /// Whether it is much longer than thick.
    bar: bool,
}

/// So many small sheets of one material are leaves, and no sheet with more triangles is one.
const CROWD: usize = 64;
/// In a piece of a model fewer are enough.
const FEW: usize = 8;
const LEAF: usize = 32;

struct Work<'a, const L: usize, const D: usize> {
    of: &'a Whole<'a>,
    /// To lengths of the model, and where it begins.
    scale: f32,
    low: V3,
    middle: V3,
    /// For each vertex that is used, which of the original it is.
    vertex: Vec<u32>,
    /// And its place, and the next vertex in the same place, round and round.
    place: Vec<u32>,
    also: Vec<u32>,
    lit: Vec<[f32; L]>,
    slid: Vec<[f32; D]>,
    paint: Vec<Paint<L, D>>,
    /// For each place where it is, in parts of the size of the model, and one of its vertices.
    at: Vec<V3>,
    /// Where it was at first.
    was: Vec<V3>,
    /// The place of each vertex of the original at first.
    spot: Vec<u32>,
    first: Vec<u32>,
    held: Vec<bool>,
    planes: Vec<Planes>,
    best: Vec<Best>,
    /// Whether something around it has changed since that was found.
    stale: Vec<bool>,
    /// Whether it is at the edge of a sheet that has a front and a back.
    flat: Vec<bool>,
    /// Where each place went.
    gone: Vec<u32>,
    /// Three vertices for each triangle. The first is none if it is gone.
    corners: Vec<u32>,
    /// The corners of all triangles around each place, each with the next.
    ring: Vec<u32>,
    from: Vec<u32>,
    last: Vec<u32>,
    left: usize,
    /// See there.
    strays: f32,
    /// The most that anything has cost, see [`Halved::shows`].
    shows: f32,
    queue: BinaryHeap<Reverse<u64>>,
    /// What was too far off for the version before.
    later: Vec<Reverse<u64>>,
    islands: Vec<Island>,
    /// The triangles of all of them, one after the other.
    parts: Vec<u32>,
    /// The one that each place belongs to.
    island: Vec<u32>,
    /// How much surface is around a place in the middle.
    usual: f32,
    around: Around,
    stuck: Vec<u32>,
    /// See [`Halved::beside`], of the last version.
    beside: Vec<u32>,
}

/// What it costs to take one of many leaves away and let another grow. A little more or less, so that they do not vanish
/// in one place first.
fn thinning(reach: f32, i: u32) -> f32 {
    let chance = (i.wrapping_mul(0x9e37_79b9) >> 16) as f32 / 65536.0;
    (reach * LEAVES * (0.8 + 0.4 * chance)).powi(2)
}

/// How much can be seen of something that is off by the root of `off` and about so much surface, to the power of three. The
/// tip of a twig that is gone shows less than a leaf of the same length, and by distance alone the leaves would go first.
fn shown(off: f32, area: f32) -> f32 {
    off * area.min(off).sqrt()
}

/// Whether a part is flat and not only a strip. A sheet faces one way and back, and a twig every way. `faces` is the sum of
/// that by surface, and `reach` half of the way across.
fn is_sheet(faces: V3, area: f32, reach: f32) -> bool {
    dot3(faces, faces).sqrt() > 0.75 * area && area > WIDE * 4.0 * reach.powi(2)
}

/// A number that has nothing to do with the one it is made from, so that sums of them only are the same if those are.
fn mixed(a: u32) -> u64 {
    let mixed = (u64::from(a) + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (mixed ^ mixed >> 32).wrapping_mul(0xd6e8_feb8_6659_fd93)
}

/// Goes through all places in pieces, on all cores. What each piece adds to its list is in the order of the places.
fn in_pieces<T: Send>(
    count: usize,
    each: impl Fn(std::ops::Range<u32>, &mut Around, &mut Vec<T>) + Sync,
) -> Vec<Vec<T>> {
    const PIECE: usize = 4096;
    threads::each(count.div_ceil(PIECE), |i| {
        let range = (i * PIECE) as u32..((i + 1) * PIECE).min(count) as u32;
        let mut out = Vec::new();
        each(range, &mut Around::default(), &mut out);
        out
    })
}

fn key(cost: f32, id: u32) -> Reverse<u64> {
    Reverse(u64::from(cost.to_bits()) << 32 | u64::from(id))
}

fn numbers<const K: usize>(all: &[f32], width: usize, i: usize) -> [f32; K] {
    let mut out = [0.0; K];
    out[..width].copy_from_slice(&all[i * width..][..width]);
    out
}

impl<'a, const L: usize, const D: usize> Work<'a, L, D> {
    /// So many sheets have to be alike to be leaves. `known` is what somebody has found out already.
    fn new(of: &'a Whole<'a>, known: Known, crowd: usize) -> Self {
        let (mut lo, mut hi) = ([f32::MAX; 3], [f32::MIN; 3]);
        for i in of.indices {
            let p = of.positions[*i as usize];
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        let scale = (0..3).map(|k| hi[k] - lo[k]).fold(0.0, f32::max);
        let scale = if scale > 0.0 && scale.is_finite() {
            scale
        } else {
            1.0
        };
        let small = 1.0 / scale;
        let mut out = Self {
            of,
            scale,
            low: lo,
            middle: std::array::from_fn(|k| 0.5 * (hi[k] - lo[k]) * small),
            vertex: Vec::new(),
            place: Vec::new(),
            also: Vec::new(),
            lit: Vec::new(),
            slid: Vec::new(),
            paint: Vec::new(),
            at: Vec::new(),
            was: Vec::new(),
            spot: Vec::new(),
            first: Vec::new(),
            held: Vec::new(),
            planes: Vec::new(),
            best: Vec::new(),
            stale: Vec::new(),
            flat: Vec::new(),
            gone: Vec::new(),
            corners: Vec::with_capacity(of.indices.len()),
            ring: Vec::new(),
            from: Vec::new(),
            last: Vec::new(),
            left: 0,
            strays: 0.0,
            shows: 0.0,
            queue: BinaryHeap::new(),
            later: Vec::new(),
            islands: Vec::new(),
            parts: Vec::new(),
            island: Vec::new(),
            usual: 1.0,
            around: Around::default(),
            stuck: Vec::new(),
            beside: Vec::new(),
        };
        // Vertices and their places, numbered as the triangles come to them.
        let some = of.positions.len();
        out.vertex.reserve(some);
        out.place.reserve(some);
        out.also.reserve(some);
        out.lit.reserve(some);
        out.slid.reserve(some);
        out.at.reserve(some);
        out.first.reserve(some);
        out.held.reserve(some);
        let mut vertices = vec![NONE; of.positions.len()];
        let some = if known.places.is_empty() {
            of.indices.len() / 4
        } else {
            0
        };
        let mut places: FxHashMap<[u32; 3], u32> =
            FxHashMap::with_capacity_and_hasher(some, Default::default());
        for i in of.indices {
            let i = *i as usize;
            if vertices[i] == NONE {
                let next = out.at.len() as u32;
                let bits = || of.positions[i].map(|v| (v + 0.0).to_bits());
                let place = known.places.get(i).copied();
                let place = place.unwrap_or_else(|| *places.entry(bits()).or_insert(next));
                vertices[i] = out.vertex(i, place, &lo, small);
            }
            out.corners.push(vertices[i]);
        }
        let count = out.at.len();
        out.was = out.at.clone();
        for v in &mut vertices {
            *v = out.place.get(*v as usize).copied().unwrap_or(NONE);
        }
        out.spot = vertices;
        out.planes = vec![Planes::default(); count];
        out.stale = vec![false; count];
        out.flat = vec![false; count];
        out.gone = vec![NONE; count];
        out.from = vec![NONE; count];
        out.last = vec![NONE; count];
        out.ring = vec![NONE; out.corners.len()];
        out.paint = vec![
            Paint {
                light: Fit::default(),
                far: Fit::default(),
                w: 0.0
            };
            out.vertex.len()
        ];
        out.fill();
        out.borders();
        out.find_islands(known, crowd);
        let best = in_pieces(count, |range, around, best: &mut Vec<Best>| {
            for a in range {
                if out.stays(a) {
                    best.push(NEVER);
                } else {
                    out.see(a, around);
                    best.push(out.find_best(a, around));
                }
            }
        });
        out.best = best.concat();
        let first = (0..).zip(&out.best).filter(|(_, best)| best.to != NONE);
        out.queue.extend(first.map(|(a, best)| key(best.cost, a)));
        out
    }

    /// Takes a vertex in at a place. One that has the same as another in the same place is the same.
    fn vertex(&mut self, i: usize, place: u32, lo: &V3, small: f32) -> u32 {
        let of = self.of;
        let p = of.positions[i];
        let held = of.held.get(i).is_some_and(|held| *held);
        let own = self.vertex.len() as u32;
        let part = |i: usize| of.parts.get(i).copied().unwrap_or(0);
        if place as usize == self.at.len() {
            self.at
                .push(std::array::from_fn(|k| (p[k] - lo[k]) * small));
            self.first.push(own);
            self.held.push(held);
            self.also.push(own);
        } else {
            let place = place as usize;
            self.held[place] |= held;
            let first = self.first[place];
            let mut at = first;
            loop {
                let other = self.vertex[at as usize] as usize;
                let same = |all: &[f32], width: usize| {
                    all[i * width..][..width] == all[other * width..][..width]
                };
                if part(i) == part(other) && same(of.lit, of.light) && same(of.slid, of.far) {
                    return at;
                }
                at = self.also[at as usize];
                if at == first {
                    break;
                }
            }
            self.also.push(self.also[first as usize]);
            self.also[first as usize] = own;
        }
        self.vertex.push(i as u32);
        self.place.push(place);
        self.lit.push(numbers(of.lit, of.light, i));
        self.slid
            .push(numbers::<D>(of.slid, of.far, i).map(|v| v * small));
        own
    }

    fn part(&self, v: u32) -> u32 {
        let of = self.of.parts;
        of.get(self.vertex[v as usize] as usize)
            .copied()
            .unwrap_or(0)
    }

    /// Adds up what every triangle says about its corners.
    fn fill(&mut self) {
        for t in 0..self.corners.len() / 3 {
            let v: [u32; 3] = std::array::from_fn(|k| self.corners[t * 3 + k]);
            let place = v.map(|v| self.place[v as usize]);
            if place[0] == place[1] || place[1] == place[2] || place[2] == place[0] {
                self.corners[t * 3] = NONE;
                continue;
            }
            self.left += 1;
            for (corner, place) in (t as u32 * 3..).zip(place) {
                self.link(place as usize, corner);
            }
            let p = place.map(|p| self.at[p as usize]);
            let (e1, e2) = (sub3(p[1], p[0]), sub3(p[2], p[0]));
            let across = cross3(e1, e2);
            let double = dot3(across, across).sqrt();
            if double <= 0.0 || !double.is_finite() {
                continue;
            }
            let n = across.map(|v| v / double);
            let area = 0.5 * double;
            let weight = double.sqrt();
            // How numbers change along the triangle: across both edges that meet in its first corner.
            let (d00, d01, d11) = (dot3(e1, e1), dot3(e1, e2), dot3(e2, e2));
            let over = 1.0 / (double * double);
            let (u, w): (V3, V3) = (
                std::array::from_fn(|k| (d11 * e1[k] - d01 * e2[k]) * over),
                std::array::from_fn(|k| (d00 * e2[k] - d01 * e1[k]) * over),
            );
            let light = v.map(|v| self.lit[v as usize]);
            let slid = v.map(|v| self.slid[v as usize]);
            let gl = slopes(&light, u, w);
            let gd = slopes(&slid, u, w);
            // At each corner the numbers are its own there.
            let fits = (Fit::new(gl, [0.0; L], area), Fit::new(gd, [0.0; D], area));
            let plane = Planes {
                area,
                ..Planes::plane(n, weight, weight)
            };
            for k in 0..3 {
                self.planes[place[k] as usize].add(&plane);
                let paint = &mut self.paint[v[k] as usize];
                paint.light.add(&fits.0);
                paint.far.add(&fits.1);
                paint.w += area;
            }
        }
    }

    fn link(&mut self, place: usize, corner: u32) {
        if self.from[place] == NONE {
            self.from[place] = corner;
        } else {
            self.ring[self.last[place] as usize] = corner;
        }
        self.last[place] = corner;
    }

    /// Where a surface or a material ends, or a picture, its places should stay on that line.
    fn borders(&mut self) {
        let found = in_pieces(self.at.len(), |range, _, found: &mut Vec<_>| {
            let mut sides = Vec::new();
            for a in range {
                self.border(a, &mut sides, found);
            }
        });
        for [a, b, third, weight] in found.into_iter().flatten() {
            self.edge(a, b, third, f32::from_bits(weight));
        }
    }

    /// All edges from a place where something ends: both ends, the third corner of the triangle and the bits of its weight.
    fn border(&self, a: u32, sides: &mut Vec<[u32; 3]>, found: &mut Vec<[u32; 4]>) {
        // For each triangle here its corner, and the places of the next one and the one before.
        sides.clear();
        let several = self.several(a);
        let (mut ends, mut open, mut corner) = (several, 0_u64, self.from[a as usize]);
        while corner != NONE {
            let (t, k) = (corner as usize / 3 * 3, corner as usize % 3);
            let [after, ahead] = [1, 2].map(|i| self.place[self.corners[t + (k + i) % 3] as usize]);
            // A front and a back share all of their corners.
            ends |= self.several(after)
                || self.several(ahead)
                || sides.iter().any(|[_, x, y]| [*x, *y] == [ahead, after]);
            // Each neighbour comes once after and once ahead of it, and then this comes to nothing.
            open = open.wrapping_add(mixed(after)).wrapping_sub(mixed(ahead));
            sides.push([corner, after, ahead]);
            corner = self.ring[corner as usize];
        }
        // It is quick to see that nothing ends here.
        if !ends && open == 0 {
            return;
        }
        for [corner, b, third] in &*sides {
            let next = self.corners[(corner / 3 * 3 + (corner + 1) % 3) as usize];
            let own = self.corners[*corner as usize];
            // The surface ends where as many edges do not come back as go there. It does too where it has a front and a back
            // that share their corners.
            let (mut out, mut back, mut more) = (0, 0, false);
            for [_, after, ahead] in &*sides {
                if after == b {
                    out += 1;
                    more |= ahead != third;
                }
                if ahead == b {
                    back += 1;
                    more |= after != third;
                }
            }
            let mut weight = 0.0;
            if out != back || !more {
                weight = OPEN;
            } else if several || self.several(*b) {
                // Whoever is on the other side has other vertices here if something ends.
                for [other, _, ahead] in &*sides {
                    if ahead == b {
                        let before = self.corners[(other / 3 * 3 + (other + 2) % 3) as usize];
                        let mine = self.corners[*other as usize];
                        if self.part(mine) != self.part(own) {
                            weight = LINE;
                        } else if mine != own || before != next {
                            weight = f32::max(weight, SEAM);
                        }
                    }
                }
            }
            if weight > 0.0 {
                found.push([a, *b, *third, weight.to_bits()]);
            }
        }
    }

    /// Whether a place has more than one vertex.
    fn several(&self, a: u32) -> bool {
        let first = self.first[a as usize];
        self.also[first as usize] != first
    }

    /// A plane through an edge, upright on its triangle.
    fn edge(&mut self, a: u32, b: u32, c: u32, weight: f32) {
        let [p, q, r] = [a, b, c].map(|i| self.at[i as usize]);
        let (along, aside) = (sub3(q, p), sub3(r, p));
        let squared = dot3(along, along);
        let share = dot3(aside, along);
        let out: V3 = std::array::from_fn(|k| aside[k] * squared - along[k] * share);
        let length = dot3(out, out).sqrt();
        let across = cross3(along, aside);
        let double = dot3(across, across).sqrt();
        if length <= 0.0 || double <= 0.0 || !length.is_finite() {
            return;
        }
        let (out, n) = (out.map(|v| v / length), across.map(|v| v / double));
        let own = squared.sqrt() * weight;
        let planes = [
            Planes::plane(out, own, own),
            Planes::plane(n, double.sqrt() * weight, 0.0),
        ];
        for i in [a, b] {
            for plane in &planes {
                self.planes[i as usize].add(plane);
            }
        }
    }

    fn find_islands(&mut self, known: Known, crowd: usize) {
        let mut root: Vec<u32> = (0..self.at.len() as u32).collect();
        fn find(root: &mut [u32], mut i: u32) -> u32 {
            while root[i as usize] != i {
                root[i as usize] = root[root[i as usize] as usize];
                i = root[i as usize];
            }
            i
        }
        let triangles = self.corners.as_chunks::<3>().0;
        for t in triangles.iter().filter(|t| t[0] != NONE) {
            let [a, b, c] = t.map(|v| self.place[v as usize]);
            for other in [b, c] {
                let (x, y) = (find(&mut root, a), find(&mut root, other));
                root[x.max(y) as usize] = x.min(y);
            }
        }
        // The root is the first place of each part, so those before any place know theirs already.
        let mut boxes: Vec<(V3, V3, V3, V3)> = Vec::new();
        self.island = vec![NONE; self.at.len()];
        for a in 0..self.at.len() {
            if self.from[a] == NONE {
                continue;
            }
            let first = find(&mut root, a as u32) as usize;
            if first == a {
                self.island[a] = self.islands.len() as u32;
                self.islands.push(Island {
                    place: a as u32,
                    ..Island::default()
                });
                boxes.push(([f32::MAX; 3], [f32::MIN; 3], [0.0; 3], [0.0; 3]));
            }
            let own = self.island[first];
            self.island[a] = own;
            self.islands[own as usize].held |= self.held[a];
            let (lo, hi, ..) = &mut boxes[own as usize];
            for k in 0..3 {
                lo[k] = lo[k].min(self.at[a][k]);
                hi[k] = hi[k].max(self.at[a][k]);
            }
        }
        let mut whose: Vec<(u32, u32)> = Vec::with_capacity(self.left);
        for (t, corners) in triangles.iter().enumerate().filter(|(_, t)| t[0] != NONE) {
            let places = corners.map(|v| self.place[v as usize] as usize);
            let p = places.map(|i| self.at[i]);
            let across = cross3(sub3(p[1], p[0]), sub3(p[2], p[0]));
            let own = self.island[places[0]] as usize;
            let island = &mut self.islands[own];
            island.left += 1;
            whose.push((own as u32, t as u32));
            island.area += 0.5 * dot3(across, across).sqrt();
            let (_, _, faces, sum) = &mut boxes[own];
            // Backs count as fronts.
            let side = if dot3(*faces, across) < 0.0 {
                -0.5
            } else {
                0.5
            };
            for k in 0..3 {
                faces[k] += side * across[k];
                sum[k] += 0.5 * across[k];
            }
        }
        let mut begin = 0;
        for island in &mut self.islands {
            (island.first, island.count) = (begin, 0);
            begin += island.left;
        }
        self.parts = vec![0; whose.len()];
        for (own, t) in whose {
            let island = &mut self.islands[own as usize];
            self.parts[(island.first + island.count) as usize] = t;
            island.count += 1;
        }
        let all: f64 = self.planes.iter().map(|p| f64::from(p.area)).sum();
        self.usual = ((all / self.at.len().max(1) as f64) as f32).max(f32::MIN_POSITIVE);
        let solid = if self.of.moving {
            threads::each(self.islands.len(), |i| {
                let island = &self.islands[i];
                match known.stand(island.place) {
                    // No piece of what is no solid body is one.
                    Some(stand) if island.count < 4 || stand.thick <= 0.0 => {
                        (0.0, false, stand.free)
                    }
                    Some(stand) if !island.held => {
                        (stand.thick / self.scale, stand.bar, stand.free)
                    }
                    stand => {
                        let own = self.part_of(island).iter().map(|t| self.places(*t));
                        let (thick, bar) =
                            thickness(&own.collect::<Vec<_>>(), &self.at, island.area);
                        (thick, bar, stand.and_then(|stand| stand.free))
                    }
                }
            })
        } else {
            vec![(0.0, false, None); self.islands.len()]
        };
        let mut crowds: FxHashMap<u32, Vec<u32>> = FxHashMap::default();
        for (i, (lo, hi, faces, sum)) in boxes.iter().enumerate() {
            let across = sub3(*hi, *lo);
            let island = &mut self.islands[i];
            island.reach = 0.5 * dot3(across, across).sqrt();
            island.middle = std::array::from_fn(|k| 0.5 * (lo[k] + hi[k]));
            island.much = (3.0 * island.area / self.usual).sqrt();
            island.side =
                (dot3(*sum, *sum).sqrt() / island.area.max(f32::MIN_POSITIVE)).clamp(0.5, 1.0);
            island.off = (island.reach * PART).powi(2);
            (island.before, island.after) = (NONE, NONE);
            (island.thick, island.bar, island.free) = solid[i];
            let sheet = is_sheet(*faces, island.area, island.reach);
            if self.of.moving && sheet && island.count as usize <= LEAF && !island.held {
                let first = self.parts[island.first as usize];
                let part = self.part(self.corners[first as usize * 3]);
                crowds.entry(part).or_default().push(i as u32);
            }
        }
        let mut crowds: Vec<_> = crowds
            .into_iter()
            .filter(|(_, all)| all.len() >= crowd)
            .collect();
        crowds.sort_unstable();
        for (_, mut all) in crowds {
            // Next to each other along a curve through all of space that leaves no corner before it has been everywhere in it.
            all.sort_by_cached_key(|i| {
                let middle = self.islands[*i as usize].middle;
                crate::cluster::morton_code_3d(middle, [0.0; 3], [1.0; 3])
            });
            for pair in all.windows(2) {
                self.islands[pair[0] as usize].after = pair[1];
                self.islands[pair[1] as usize].before = pair[0];
            }
            for i in all {
                let island = &mut self.islands[i as usize];
                island.leaf = true;
                island.off = thinning(island.reach, i);
            }
        }
        // Where only places count nobody looks closely, and finding this out takes most of the time in a crown.
        if L + D > 0 {
            self.lean();
        }
        for (i, island) in self.islands.iter().enumerate().filter(|(_, i)| !i.held) {
            self.queue
                .push(key(island.off * island.much, (self.at.len() + i) as u32));
        }
    }

    /// Finds how far each part reaches away from all larger ones. One that lies on another, such as a pane on a wall, leaves
    /// less behind when it goes than a trunk or a beam that stands free.
    fn lean(&mut self) {
        // What stays needs no price, except where a bar would become a spike.
        let counts = |i: &Island| !i.leaf && (!i.held || i.bar);
        if self.islands.len() < 2 || !self.islands.iter().any(counts) {
            return;
        }
        let parts = self.islands.iter().map(|i| (self.part_of(i), i.reach));
        let free = stands::free(
            &parts.collect::<Vec<_>>(),
            |t: u32| self.places(t).map(|a| self.at[a as usize]),
            |i| counts(&self.islands[i]) && self.islands[i].free.is_none(),
        );
        for (island, free) in self.islands.iter_mut().zip(free) {
            let free = island.free.unwrap_or(free);
            if !island.leaf {
                // What is thin covers less than its length says. A tube is this wide.
                let part = if island.thick > 0.0 {
                    let wide = island.area / (std::f32::consts::TAU * island.reach);
                    (PART * (THICK * wide / island.reach).min(1.0).sqrt()).max(LEAST)
                } else {
                    PART
                };
                island.off = (island.reach * (LAID + (part - LAID) * free)).powi(2);
            }
        }
    }

    /// Takes an island away. What it covered, the leaf next to it covers too, if it is one.
    fn drown(&mut self, i: usize) {
        let Island { first, count, .. } = self.islands[i];
        for t in first..first + count {
            let first = &mut self.corners[self.parts[t as usize] as usize * 3];
            if *first != NONE {
                *first = NONE;
                self.left -= 1;
            }
        }
        self.islands[i].thinned = self.islands[i].leaf;
        self.islands[i].gone = true;
        let own = &self.islands[i];
        // A twig is only as wide as it is on average over its length, and a leaf shows all of its face.
        let area = if own.thick > 0.0 {
            (own.area / (2.0 * own.reach)).powi(2)
        } else {
            3.0 * own.area
        };
        self.shows = self.shows.max(shown(own.off, area));
        let Island {
            leaf,
            before,
            after,
            area,
            middle,
            ..
        } = self.islands[i];
        if !leaf {
            return;
        }
        let far = |j: u32| {
            let other = &self.islands[j as usize];
            let away = sub3(other.middle, middle);
            // Rather one that has not grown much yet.
            dot3(away, away) + 4.0 * other.side * other.area
        };
        let heir = [before, after].into_iter().filter(|j| *j != NONE);
        let heir = heir.min_by(|x, y| far(*x).total_cmp(&far(*y)));
        if before != NONE {
            self.islands[before as usize].after = after;
        }
        if after != NONE {
            self.islands[after as usize].before = before;
        }
        if let Some(heir) = heir {
            let share = HEIR + (1.0 - HEIR) * self.apart(heir);
            self.grow(heir, area * share);
        }
    }

    /// The places of a triangle.
    fn places(&self, t: u32) -> [u32; 3] {
        let corners = t as usize * 3..t as usize * 3 + 3;
        std::array::from_fn(|k| self.place[self.corners[corners.start + k] as usize])
    }

    /// The triangles that an island had at first.
    fn part_of(&self, island: &Island) -> &[u32] {
        &self.parts[island.first as usize..][..island.count as usize]
    }

    /// How much a leaf stands apart from the next ones, from nought to one.
    fn apart(&self, i: u32) -> f32 {
        let own = &self.islands[i as usize];
        let near = [own.before, own.after].into_iter().filter(|j| *j != NONE);
        let away = near.map(|j| {
            let away = sub3(self.islands[j as usize].middle, own.middle);
            dot3(away, away)
        });
        let times = away.fold(f32::MAX, f32::min) / (own.side * own.area);
        ((times - APART[0]) / (APART[1] - APART[0])).clamp(0.0, 1.0)
    }

    /// Makes a leaf larger by so much surface, and by some of what it has lost.
    fn grow(&mut self, i: u32, more: f32) {
        let mut places: Vec<u32> = Vec::with_capacity(16);
        let mut now = 0.0;
        let island = &self.islands[i as usize];
        for t in self.part_of(island) {
            let t = *t as usize * 3;
            if self.corners[t] != NONE {
                let own: [u32; 3] =
                    std::array::from_fn(|k| self.place[self.corners[t + k] as usize]);
                let p = own.map(|p| self.at[p as usize]);
                let across = cross3(sub3(p[1], p[0]), sub3(p[2], p[0]));
                now += 0.5 * dot3(across, across).sqrt();
                places.extend(own);
            }
        }
        places.sort_unstable();
        places.dedup();
        let (area, middle) = (
            now + (island.area - now) * (BACK + (1.0 - BACK) * self.apart(i)) + more,
            island.middle,
        );
        let times = (area / now).sqrt();
        if !times.is_finite() || places.is_empty() {
            return;
        }
        for p in &places {
            let p = *p as usize;
            self.at[p] = std::array::from_fn(|k| middle[k] + (self.at[p][k] - middle[k]) * times);
            self.planes[p].grow(times);
            let first = self.first[p];
            let mut own = first;
            loop {
                let paint = &mut self.paint[own as usize];
                paint.light.grow(times);
                paint.far.grow(times);
                paint.w *= times * times;
                own = self.also[own as usize];
                if own == first {
                    break;
                }
            }
        }
        let island = &mut self.islands[i as usize];
        island.reach *= times;
        island.area = area;
        island.thinned |= more > 0.0;
        island.off = thinning(island.reach, i);
        self.queue
            .push(key(island.off * island.much, self.at.len() as u32 + i));
        if self.islands[i as usize].left == 1 {
            return;
        }
        // Whatever it costs now is more than before, so it is early enough to look when it is their turn.
        for p in places {
            if self.best[p as usize].to == NONE {
                self.judge(p);
            } else {
                self.stale[p as usize] = true;
            }
        }
    }

    /// Forgets the triangles around a place that are gone, and finds its neighbours.
    fn look_around(&mut self, a: u32) {
        let (mut before, mut corner) = (NONE, self.from[a as usize]);
        while corner != NONE {
            let next = self.ring[corner as usize];
            if self.corners[corner as usize / 3 * 3] != NONE {
                before = corner;
            } else {
                if before == NONE {
                    self.from[a as usize] = next;
                } else {
                    self.ring[before as usize] = next;
                }
                if next == NONE {
                    self.last[a as usize] = before;
                }
            }
            corner = next;
        }
        let mut around = std::mem::take(&mut self.around);
        self.see(a, &mut around);
        self.around = around;
    }

    /// Finds the neighbours of a place whose triangles are all there.
    fn see(&self, a: u32, around: &mut Around) {
        let Around { near: all, pairs } = around;
        all.clear();
        pairs.clear();
        let first = self.first[a as usize];
        let mut corner = self.from[a as usize];
        while corner != NONE {
            let (t, k) = (corner as usize / 3 * 3, corner as usize % 3);
            let own = self.corners[corner as usize];
            let (after, ahead) = (self.corners[t + (k + 1) % 3], self.corners[t + (k + 2) % 3]);
            for (v, third, out) in [(after, ahead, true), (ahead, after, false)] {
                let (place, third) = (self.place[v as usize], self.place[third as usize]);
                let at = all.iter().position(|n| n.place == place);
                let at = at.unwrap_or_else(|| {
                    all.push(Near {
                        place,
                        out: 0,
                        back: 0,
                        third,
                        more: false,
                        to: NONE,
                    });
                    all.len() - 1
                });
                let near = &mut all[at];
                near.out += u16::from(out);
                near.back += u16::from(!out);
                near.more |= near.third != third;
                if own == first {
                    if near.to == NONE {
                        near.to = v;
                    }
                } else if !pairs.contains(&(own, v)) {
                    pairs.push((own, v));
                }
            }
            corner = self.ring[corner as usize];
        }
    }

    /// What a vertex would be off as another one.
    fn as_other(&self, own: u32, other: u32) -> f32 {
        let (i, j) = (own as usize, other as usize);
        let paint = &self.paint[i];
        if paint.w <= 0.0 {
            return 0.0;
        }
        let d = sub3(
            self.at[self.place[j] as usize],
            self.at[self.place[i] as usize],
        );
        let e = std::array::from_fn(|k| self.lit[j][k] - self.lit[i][k]);
        let s = std::array::from_fn(|k| self.slid[j][k] - self.slid[i][k]);
        paint.light.at(d, &e, paint.w) + paint.far.at(d, &s, paint.w) / paint.w * SLID
    }

    /// Which vertex of the neighbour a vertex becomes when its place goes there, and what that costs. None of them if it
    /// stays a vertex of its own.
    fn becomes(&self, own: u32, near: &Near, pairs: &[(u32, u32)]) -> Option<(u32, f32)> {
        let joined = self.joined(own, near, pairs);
        let joined = joined.map(|to| (to, self.as_other(own, to)));
        if !self.of.moving && joined.is_some() {
            return joined;
        }
        if self.of.moving {
            let paint = &self.paint[own as usize];
            let from = self.at[self.place[own as usize] as usize];
            let d = sub3(self.at[near.place as usize], from);
            // What it costs to go along as it is, with the numbers that fit there.
            let alone =
                || paint.light.least(d, paint.w) + paint.far.least(d, paint.w) / paint.w * SLID;
            let Some((to, cost)) = joined else {
                return Some((NONE, alone()));
            };
            // A large face next to a narrow slope, such as a rounded edge, keeps its own light when the slope goes, and a
            // sharp edge remains. That shows only as far as the slope was wide.
            if cost > TURNED * paint.w {
                let wide = CREASE * (dot3(d, d) / paint.w).sqrt();
                let alone = if wide < 1.0 { alone() } else { cost };
                if cost - alone > TURNED * paint.w {
                    return Some((NONE, alone + (cost - alone) * wide));
                }
            }
            return Some((to, cost));
        }
        let part = self.part(own);
        let start = self.first[near.place as usize];
        let (mut best, mut at) = (None, start);
        loop {
            if self.part(at) == part {
                let cost = self.as_other(own, at);
                if best.is_none_or(|(_, least)| cost < least) {
                    best = Some((at, cost));
                }
            }
            at = self.also[at as usize];
            if at == start {
                return best;
            }
        }
    }

    /// Which vertex of the neighbour it has an edge to, on the same side of whatever ends there.
    fn joined(&self, own: u32, near: &Near, pairs: &[(u32, u32)]) -> Option<u32> {
        if own == self.first[self.place[own as usize] as usize] {
            return (near.to != NONE).then_some(near.to);
        }
        let to = |(from, to): &&(u32, u32)| *from == own && self.place[*to as usize] == near.place;
        pairs.iter().find(to).map(|(_, to)| *to)
    }

    /// What it costs to move a place to a neighbour, of which its planes are known already. No longer exact when it is `most`
    /// or more.
    fn cost(&self, a: u32, near: &Near, pairs: &[(u32, u32)], planes: f32, most: f32) -> f32 {
        let mut cost = planes;
        let first = self.first[a as usize];
        let mut own = first;
        loop {
            // Those that no triangle has any more cost nothing.
            if self.paint[own as usize].w > 0.0 {
                let Some((_, more)) = self.becomes(own, near, pairs) else {
                    return f32::INFINITY;
                };
                cost += more;
            }
            own = self.also[own as usize];
            if own == first || cost >= most {
                return cost;
            }
        }
    }

    /// How much more surface than usual is around a place. The more there is, the more of it is off if the place moves.
    fn much(&self, a: u32) -> f32 {
        (self.planes[a as usize].area / self.usual).sqrt()
    }

    /// Whether a triangle would be turned over.
    fn turns(&self, a: u32, b: u32) -> bool {
        self.turns_at(a, b, self.at[b as usize])
    }

    /// The same if it goes to a point, together with the neighbour.
    fn turns_at(&self, a: u32, b: u32, to: V3) -> bool {
        let from = self.at[a as usize];
        let mut corner = self.from[a as usize];
        while corner != NONE {
            let t = (corner / 3 * 3) as usize;
            let k = corner as usize % 3;
            corner = self.ring[corner as usize];
            if self.corners[t] == NONE {
                continue;
            }
            let p = self.place[self.corners[t + (k + 1) % 3] as usize];
            let q = self.place[self.corners[t + (k + 2) % 3] as usize];
            if p == b || q == b {
                continue;
            }
            let (p, q) = (self.at[p as usize], self.at[q as usize]);
            let edge = sub3(q, p);
            let before = cross3(edge, sub3(from, p));
            let after = cross3(edge, sub3(to, p));
            let same = dot3(before, after);
            let both = dot3(before, before) * dot3(after, after);
            if same <= 0.0 || same * same <= 0.0625 * both {
                return true;
            }
        }
        false
    }

    /// Finds the best neighbour for a place to go to.
    fn find_best(&self, a: u32, around: &Around) -> Best {
        if self.stays(a) || self.last(a, around) {
            return NEVER;
        }
        let border = around.open();
        let planes = &self.planes[a as usize];
        let over = if planes.w > 0.0 { 1.0 / planes.w } else { 0.0 };
        let mut all = [(0.0, 0); 24];
        let mut count = 0;
        for (i, near) in (0..).zip(&around.near) {
            if (!border || near.open()) && count < all.len() {
                let d = sub3(self.at[near.place as usize], self.at[a as usize]);
                all[count] = (planes.at(d) * over, i);
                count += 1;
            }
        }
        let (mut least, mut best) = (f32::INFINITY, NEVER);
        let island = &self.islands[self.island[a as usize] as usize];
        let floor = if island.bar && island.left <= 4 {
            SPIKE * island.off
        } else {
            0.0
        };
        for begin in 0..count {
            // The next by that. The rest only adds to it, so all after the best one are worse, and few have a turn.
            let mut next = begin;
            for i in begin + 1..count {
                if all[i].0 < all[next].0 || all[i].0 == all[next].0 && all[i].1 < all[next].1 {
                    next = i;
                }
            }
            all.swap(begin, next);
            let (planes, i) = all[begin];
            if planes >= least {
                break;
            }
            let near = &around.near[i as usize];
            // Where nothing else decides, the shortest way.
            let d = sub3(self.at[near.place as usize], self.at[a as usize]);
            let short = 1e-7 * dot3(d, d);
            let off = self.cost(a, near, &around.pairs, planes, least - short);
            if off + short < least && !self.turns(a, near.place) {
                least = off + short;
                best = Best {
                    off,
                    cost: least * self.much(a),
                    to: near.place,
                };
            }
        }
        if best.to != NONE && best.off < floor {
            best.off = floor;
            best.cost = floor * self.much(a);
        }
        best
    }

    /// Whether a place never goes anywhere by itself: one that has to stay, one that no triangle with a surface has, and the
    /// corners of an island that is a single triangle.
    fn stays(&self, a: u32) -> bool {
        let island = self.islands.get(self.island[a as usize] as usize);
        self.held[a as usize] || island.is_none_or(|island| island.left <= 1)
    }

    /// Whether a place is a corner of the last triangle of an island. That goes only as a whole, for what the island is
    /// worth. A long thin bar would vanish for its width otherwise.
    fn last(&self, a: u32, around: &Around) -> bool {
        let own: u32 = around.near.iter().map(|n| u32::from(n.out)).sum();
        around.near.len() == 2 && self.islands[self.island[a as usize] as usize].left <= own
    }

    fn judge(&mut self, a: u32) {
        self.look_around(a);
        self.judge_known(a);
    }

    /// The same if the neighbours are known already.
    fn judge_known(&mut self, a: u32) {
        let best = self.find_best(a, &self.around);
        self.stale[a as usize] = false;
        self.best[a as usize] = best;
        if best.to != NONE {
            self.queue.push(key(best.cost, a));
        }
    }

    /// Moves a place to a neighbour. The neighbours of the first have to be known.
    fn join(&mut self, a: u32, b: u32) {
        let Some(at) = self.around.near.iter().position(|n| n.place == b) else {
            return;
        };
        let first = self.first[a as usize];
        let d = sub3(self.at[b as usize], self.at[a as usize]);
        let mut own = first;
        let mut become_: [(u32, u32); 16] = [(NONE, NONE); 16];
        let mut many = Vec::new();
        let mut count = 0;
        loop {
            let next = self.also[own as usize];
            if self.paint[own as usize].w > 0.0
                && let Some((to, _)) = self.becomes(own, &self.around.near[at], &self.around.pairs)
            {
                // Without a partner it becomes one more vertex of the other place.
                let alone = to == NONE;
                let to = if alone { own } else { to };
                if count < 16 {
                    become_[count] = (own, to);
                } else {
                    many.push((own, to));
                }
                count += 1;
                let (i, j) = (own as usize, to as usize);
                let from = self.paint[i];
                if alone {
                    let (e, s) = (from.light.best(d, from.w), from.far.best(d, from.w));
                    self.recentre(own, d, &e, &s);
                    self.place[i] = b;
                    let start = self.first[b as usize] as usize;
                    self.also[i] = self.also[start];
                    self.also[start] = own;
                } else {
                    let e = std::array::from_fn(|k| self.lit[j][k] - self.lit[i][k]);
                    let s = std::array::from_fn(|k| self.slid[j][k] - self.slid[i][k]);
                    let light = from.light.from(d, &e, from.w);
                    let far = from.far.from(d, &s, from.w);
                    let paint = &mut self.paint[j];
                    paint.light.add(&light);
                    paint.far.add(&far);
                    paint.w += from.w;
                }
            }
            own = next;
            if own == first {
                break;
            }
        }
        let moved = self.planes[a as usize].from(d);
        self.planes[b as usize].add(&moved);
        if self.of.moving && !self.held[b as usize] {
            self.settle(a, b, d);
        }
        self.gone[a as usize] = b;
        self.best[a as usize] = NEVER;
        let mut corner = self.from[a as usize];
        while corner != NONE {
            let t = (corner / 3 * 3) as usize;
            let next = self.ring[corner as usize];
            if self.corners[t] != NONE {
                // Its own corner may be there already.
                let others = [1, 2].map(|k| self.corners[t + (corner as usize + k) % 3]);
                let there = others.iter().any(|v| self.place[*v as usize] == b);
                if there {
                    self.corners[t] = NONE;
                    self.left -= 1;
                    self.islands[self.island[a as usize] as usize].left -= 1;
                } else {
                    let own = self.corners[corner as usize];
                    let known = become_[..count.min(16)].iter().chain(&many);
                    let to = known.clone().find(|(from, _)| *from == own);
                    self.corners[corner as usize] =
                        to.map_or(self.first[b as usize], |(_, to)| *to);
                    self.link(b as usize, corner);
                    self.ring[corner as usize] = NONE;
                }
            }
            corner = next;
        }
        self.from[a as usize] = NONE;
        self.last[a as usize] = NONE;
    }

    /// Tells a vertex that it is elsewhere now, by `d`, and what it has there, more by `e` and `s`.
    fn recentre(&mut self, own: u32, d: V3, e: &[f32; L], s: &[f32; D]) {
        let i = own as usize;
        let paint = self.paint[i];
        self.paint[i].light = paint.light.from(d, e, paint.w);
        self.paint[i].far = paint.far.from(d, s, paint.w);
        for k in 0..L {
            self.lit[i][k] += e[k];
        }
        for k in 0..D {
            self.slid[i][k] += s[k];
        }
    }

    /// Moves a place that has just taken in another to where both fit best. `d` is the way from the other.
    fn settle(&mut self, a: u32, b: u32, d: V3) {
        let i = b as usize;
        let planes = &self.planes[i];
        let mut to = [0.0; 3];
        if planes.w > 0.0 {
            let over = 1.0 / planes.w;
            let mut m = planes.a.map(|v| v * over);
            let mut r = planes.b.map(|v| v * over);
            let first = self.first[i];
            let mut own = first;
            loop {
                let paint = &self.paint[own as usize];
                paint.light.pull(paint.w, 1.0, &mut m, &mut r);
                if paint.w > 0.0 {
                    paint.far.pull(paint.w, SLID / paint.w, &mut m, &mut r);
                }
                own = self.also[own as usize];
                if own == first {
                    break;
                }
            }
            let (sure, pull) = (m, r);
            // Where nothing says where to be, in the middle between both.
            let middle = d.map(|v| -0.5 * v);
            let hold = HOLD * (m[0] + m[1] + m[2]);
            for k in 0..3 {
                m[k] += hold;
                r[k] -= hold * middle[k];
            }
            let good = |best: &V3| {
                let off = sub3(*best, middle);
                // Where it is already is as good on something flat, and then it stays there.
                let gain = -dot3(form(&sure, *best), *best) - 2.0 * dot3(pull, *best);
                let better = gain > 1e-6 * (sure[0] + sure[1] + sure[2]) * dot3(*best, *best);
                better && dot3(off, off) <= dot3(d, d)
            };
            let best = self.side(a, b, d);
            let best = best.or_else(|| solve(&m, r).filter(good));
            if let Some(best) = best {
                let at: V3 = std::array::from_fn(|k| self.at[i][k] + best[k]);
                if !self.turns_at(a, b, at) && !self.turns_at(b, a, at) {
                    to = best;
                    self.at[i] = at;
                }
            }
        }
        self.planes[i] = self.planes[i].from(to);
        let first = self.first[i];
        let mut own = first;
        loop {
            let paint = self.paint[own as usize];
            if paint.w > 0.0 {
                let (e, s) = (paint.light.best(to, paint.w), paint.far.best(to, paint.w));
                self.recentre(own, to, &e, &s);
            }
            own = self.also[own as usize];
            if own == first {
                break;
            }
        }
    }

    /// Where to go if a front and a back close to each other become one here: to the one further out. In the middle a pane or
    /// a board that is half in a wall would be in the wall.
    fn side(&self, a: u32, b: u32, d: V3) -> Option<V3> {
        let far = dot3(d, d);
        // How much surface around a place faces along `d`, twice.
        let faces = |place: u32| {
            let (mut sum, mut corner) = (0.0, self.from[place as usize]);
            while corner != NONE {
                let t = (corner / 3 * 3) as usize;
                corner = self.ring[corner as usize];
                if self.corners[t] != NONE {
                    let p = [0, 1, 2]
                        .map(|k| self.at[self.place[self.corners[t + k] as usize] as usize]);
                    sum += dot3(cross3(sub3(p[1], p[0]), sub3(p[2], p[0])), d);
                }
            }
            sum
        };
        let thin = THIN * far * far.sqrt();
        if faces(a) > -thin || faces(b) < thin {
            return None;
        }
        let out = sub3(self.at[b as usize], self.middle);
        let out = dot3(out, d) - 0.5 * far;
        Some(if out < 0.0 { d.map(|v| -v) } else { [0.0; 3] })
    }

    /// Goes on until nothing is left to do below this.
    fn run(&mut self, until: Until) {
        let limit = (until.error / self.scale).powi(2);
        self.queue.extend(self.later.drain(..));
        while self.left > until.triangles {
            let Some(Reverse(top)) = self.queue.pop() else {
                break;
            };
            let (cost, id) = (f32::from_bits((top >> 32) as u32), top as u32);
            if let Some(island) = (id as usize).checked_sub(self.at.len()) {
                let own = &self.islands[island];
                // It may have grown since, or be gone.
                let there = |t: &u32| self.corners[*t as usize * 3] != NONE;
                let same = (own.off * own.much).to_bits() == cost.to_bits();
                if same && self.part_of(own).iter().any(there) {
                    if own.off.is_nan() || own.off > limit {
                        self.later.push(Reverse(top));
                        continue;
                    }
                    self.drown(island);
                }
                continue;
            }
            let Best {
                off,
                cost: known,
                to,
            } = self.best[id as usize];
            if self.gone[id as usize] != NONE || known.to_bits() != cost.to_bits() || to == NONE {
                continue;
            }
            // Something around it has changed since.
            let mut to = to;
            if self.stale[id as usize] {
                self.look_around(id);
                let best = self.find_best(id, &self.around);
                self.stale[id as usize] = false;
                self.best[id as usize] = best;
                if best.to == NONE {
                    continue;
                }
                let own = key(best.cost, id);
                // Smaller keys are the greater ones here.
                if best.off > limit || self.queue.peek().is_some_and(|next| *next > own) {
                    self.queue.push(own);
                    continue;
                }
                to = best.to;
            } else if off > limit {
                self.later.push(Reverse(top));
                continue;
            } else {
                self.look_around(id);
            }
            self.join_and_see(id, to);
            self.around(to);
            let leaf = self.island[id as usize];
            if self.islands[leaf as usize].leaf {
                self.grow(leaf, 0.0);
            }
        }
    }

    /// Joins a place with another, and keeps in mind how much of that can be seen: how far the surface is from where each of
    /// both was, or a part of how wrong it is lit and painted if that is more. What the step has cost says less, because
    /// where they have gone fits better.
    fn join_and_see(&mut self, a: u32, b: u32) {
        let (i, j) = (a as usize, b as usize);
        let before = [i, j].map(|i| (self.planes[i], self.at[i]));
        let (off, there) = (self.best[i].off, self.at[j]);
        self.join(a, b);
        let from = |(planes, at): &(Planes, V3), to: V3| {
            planes.at(sub3(to, *at)) / planes.w.max(f32::MIN_POSITIVE)
        };
        let light = off - from(&before[0], there);
        let far = before
            .iter()
            .map(|b| from(b, self.at[j]))
            .fold(0.0, f32::max);
        self.shows = (self.shows).max(shown(far.max(PAINT * light), before[0].0.area));
    }

    /// Looks again at a place that has just taken in another. Those around it are looked at when it is their turn.
    fn around(&mut self, b: u32) {
        self.look_around(b);
        self.fold(b);
        self.judge_known(b);
        // One that could not go anywhere may be able to now, and has no turn.
        let mut stuck = std::mem::take(&mut self.stuck);
        for near in &self.around.near {
            let c = near.place as usize;
            self.stale[c] = true;
            if self.best[c].to == NONE && !self.held[c] {
                stuck.push(near.place);
            }
        }
        for c in stuck.drain(..) {
            self.judge(c);
        }
        self.stuck = stuck;
    }

    /// Where a bar has become so flat that it has only a front and a back left, its edges should stay from now on.
    fn fold(&mut self, b: u32) {
        let mut near = 0;
        while let Some(n) = self.around.near.get(near) {
            near += 1;
            if n.open() && n.out == n.back {
                let (to, third) = (n.place, n.third);
                if !self.flat[b as usize] || !self.flat[to as usize] {
                    self.edge(b, to, third, OPEN);
                    self.flat[to as usize] = true;
                }
            }
        }
        self.flat[b as usize] |= self.around.near.iter().any(|n| n.open() && n.out == n.back);
    }

    fn version(&mut self, measure: bool) -> Simpler {
        let before = if self.of.moving {
            self.widen()
        } else {
            Vec::new()
        };
        // From here on every place knows at once where it went.
        for a in 0..self.gone.len() {
            if self.gone[a] != NONE {
                self.gone[a] = self.end(a) as u32;
            }
        }
        if measure {
            self.strays = self.strays(self.strays);
        }
        let left = self
            .corners
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|t| t[0] != NONE);
        let mut indices: Vec<u32> = left.flatten().copied().collect();
        let mut moved = Moved::default();
        if !self.of.moving {
            for v in &mut indices {
                *v = self.vertex[*v as usize];
            }
        } else {
            let of = self.of;
            let small = 1.0 / self.scale;
            let mut new = vec![NONE; self.vertex.len()];
            let mut firsts = vec![NONE; self.at.len()];
            self.beside.clear();
            for v in &mut indices {
                let i = *v as usize;
                if new[i] == NONE {
                    let was = self.vertex[i] as usize;
                    let place = self.place[i] as usize;
                    // What has stayed as it was is still the same to the last bit.
                    let stays = self.at[place] == self.was[place];
                    let still = self.vertex[self.first[place] as usize];
                    let there = of.positions[still as usize];
                    let lit = &self.lit[i][..of.light];
                    let slid = self.slid[i][..of.far].iter().map(|v| v * self.scale);
                    let same = there == of.positions[was]
                        && self.lit[i] == numbers(of.lit, of.light, was)
                        && self.slid[i] == numbers::<D>(of.slid, of.far, was).map(|v| v * small);
                    if stays && same {
                        new[i] = was as u32;
                    } else {
                        new[i] = (of.positions.len() + moved.was.len()) as u32;
                        let p = self.at[place];
                        if firsts[place] == NONE {
                            firsts[place] = if stays { still } else { new[i] };
                        }
                        self.beside.push(firsts[place]);
                        moved.was.push(was as u32);
                        moved.positions.push(if stays {
                            there
                        } else {
                            std::array::from_fn(|k| p[k] * self.scale + self.low[k])
                        });
                        moved.lit.extend(lit);
                        moved.slid.extend(slid);
                    }
                }
                *v = new[i];
            }
        }
        for (a, at) in before {
            self.at[a as usize] = at;
        }
        let thinned = self.islands.iter().filter(|i| i.thinned).map(|i| i.reach);
        Simpler {
            indices,
            moved,
            strays: self.strays.sqrt() * self.scale,
            thinned: thinned.fold(0.0, f32::max) * 2.0 * self.scale,
        }
    }

    /// The square of [`Simpler::strays`], in parts of the size of the model, and never less than of the version before. Only the furthest counts, so whatever has something nearer than that is done with.
    fn strays(&self, before: f32) -> f32 {
        if self.left == 0 {
            // All of it is off.
            return 1.0;
        }
        let left = self
            .corners
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|t| t[0] != NONE);
        let grid = Grid::new(left.map(|t| t.map(|v| self.at[self.place[v as usize] as usize])));
        let far = |p: V3, a: u32, most: f32| {
            let near = self.walk(p, self.end(a as usize), most);
            if near > most {
                most.max(grid.nearest(p, near, most, NONE).0)
            } else {
                most
            }
        };
        let most = |all: Vec<Vec<f32>>| all.into_iter().flatten().fold(before, f32::max);
        let corner = |own: u32, most: f32| {
            let a = own as usize;
            let still = self.gone[a] == NONE && self.at[a] == self.was[a] && self.alive(a);
            if still || self.leaves_or_none(a) {
                most
            } else {
                far(self.was[a], own, most)
            }
        };
        // A few first, so that all others know what is near enough.
        let count = self.at.len();
        let some = (0..count as u32).step_by(count / 256 + 1);
        let some = some.fold(before, |most, a| corner(a, most));
        let corners = most(in_pieces(count, |range, _, out| {
            out.push(range.fold(some, |most, a| corner(a, most)));
        }));
        // Inside of large triangles it can be further than at their corners.
        let triangles = self.of.indices.as_chunks::<3>().0;
        let inside = most(in_pieces(triangles.len(), |range, _, out| {
            let mut most = corners;
            for i in range.start as usize..range.end as usize {
                let own = triangles[i].map(|i| self.spot[i as usize]);
                let same = |a: u32| {
                    self.gone[a as usize] == NONE && self.at[a as usize] == self.was[a as usize]
                };
                // It is still there.
                if self.corners[i * 3] != NONE && own.into_iter().all(same) {
                    continue;
                }
                if self.leaves_or_none(own[0] as usize) {
                    continue;
                }
                // The first two corners at the ends of its longest edge.
                let at = own.map(|a| self.was[a as usize]);
                let long: V3 = std::array::from_fn(|k| {
                    let e = sub3(at[(k + 1) % 3], at[k]);
                    dot3(e, e)
                });
                let k = (0..3).max_by(|x, y| long[*x].total_cmp(&long[*y]));
                let [first, second, third] = [0, 1, 2].map(|i| (i + k.unwrap_or(0)) % 3);
                let ([a, b, c], long) = ([at[first], at[second], at[third]], long[first]);
                if long.is_nan() || long < 4.0 * most {
                    continue;
                }
                // As close to each other as four times the distance that is known.
                let across = cross3(sub3(b, a), sub3(c, a));
                let steps = |far: f32| (far / most.max(1e-7)).sqrt() as usize / 4;
                let rows = steps(dot3(across, across) / long).clamp(1, 4);
                let along = steps(long).clamp(1, 20);
                // The middle of the longest edge is where most is hidden, if anywhere.
                for row in 0..rows {
                    let up = row as f32 / rows as f32;
                    let count = ((along as f32 * (1.0 - up)) as usize).max(1);
                    for i in 0..count {
                        let v = (i as f32 + 0.5) / count as f32 * (1.0 - up);
                        let u = 1.0 - up - v;
                        let p = std::array::from_fn(|k| a[k] * u + b[k] * v + c[k] * up);
                        let near = if up > u && up > v {
                            third
                        } else if u >= v {
                            first
                        } else {
                            second
                        };
                        most = far(p, own[near], most);
                    }
                }
            }
            out.push(most);
        }));
        self.strayed(inside)
    }

    /// Whether a place is of leaves that others took the place of, or of nothing that has a surface.
    fn leaves_or_none(&self, a: usize) -> bool {
        let island = self.islands.get(self.island[a] as usize);
        island.is_none_or(|island| island.thinned)
    }

    /// The place that one went to in the end.
    fn end(&self, mut a: usize) -> usize {
        while self.gone[a] != NONE {
            a = self.gone[a] as usize;
        }
        a
    }

    /// Whether a place has a triangle left. Those of a part that went as a whole are still in its list.
    fn alive(&self, a: usize) -> bool {
        let mut corner = self.from[a];
        while corner != NONE {
            if self.corners[corner as usize / 3 * 3] != NONE {
                return true;
            }
            corner = self.ring[corner as usize];
        }
        false
    }

    /// The square of how far a point is from what is left around a place, going from one corner to the next as long as that
    /// is nearer, until it is near enough. The nearest triangle of all can only be nearer still.
    fn walk(&self, p: V3, mut b: usize, enough: f32) -> f32 {
        // Often the corner itself is near enough.
        let away = sub3(p, self.at[b]);
        let away = dot3(away, away);
        if away <= enough && self.alive(b) {
            return away;
        }
        let mut least = f32::INFINITY;
        for _ in 0..8 {
            let mut next = b;
            let before = least;
            let mut corner = self.from[b];
            while corner != NONE {
                let t = (corner / 3 * 3) as usize;
                corner = self.ring[corner as usize];
                if self.corners[t] == NONE {
                    continue;
                }
                let places: [usize; 3] =
                    std::array::from_fn(|k| self.place[self.corners[t + k] as usize] as usize);
                let (squared, share) = to_triangle(p, places.map(|i| self.at[i]));
                if squared <= enough {
                    return squared;
                }
                if squared < least {
                    least = squared;
                    let k = (0..3).max_by(|x, y| share[*x].total_cmp(&share[*y]));
                    next = places[k.unwrap_or(0)];
                }
            }
            if next == b || least >= before {
                break;
            }
            b = next;
        }
        least
    }

    /// The square of how far the furthest place that has moved is from the triangles that it once had, or those that went
    /// to it had. That or `most`.
    fn strayed(&self, most: f32) -> f32 {
        if !self.of.moving {
            return most;
        }
        let mut least = vec![f32::INFINITY; self.at.len()];
        for t in self.of.indices.as_chunks::<3>().0 {
            let own = t.map(|i| self.spot[i as usize] as usize);
            let end = own.map(|a| self.end(a));
            for a in end {
                if least[a] > most && self.at[a] != self.was[a] {
                    let was = own.map(|a| self.was[a]);
                    least[a] = least[a].min(to_triangle(self.at[a], was).0);
                }
            }
        }
        let there = |t: &[u32; 3]| t[0] != NONE;
        let left = self.corners.as_chunks::<3>().0.iter().filter(|t| there(t));
        let left = left.flatten().map(|v| self.place[*v as usize] as usize);
        let left = left.filter(|a| least[*a].is_finite() && !self.leaves_or_none(*a));
        left.map(|a| least[a]).fold(most, f32::max)
    }
}

/// Fewer triangles for a piece of a model.
pub(crate) struct Halved {
    pub made: Simpler,
    /// How much of that can be seen, as a length: how far off it is, or less where that is narrow.
    pub shows: f32,
    /// Whether leaves are gone, or have grown for others.
    pub thinned: bool,
    /// For each vertex that has moved, one in the same place: the first of those, or one that has not moved.
    pub beside: Vec<u32>,
}

/// Where a point has to be so that `m · x = -r`, for a symmetric `m`.
fn solve(m: &[f32; 6], r: V3) -> Option<V3> {
    let [xx, yy, zz, xy, xz, yz] = m.map(f64::from);
    let r = r.map(|v| -f64::from(v));
    let (a, b, c) = (yy * zz - yz * yz, xz * yz - xy * zz, xy * yz - xz * yy);
    let whole = xx * a + xy * b + xz * c;
    let over = 1.0 / whole;
    let (d, e, f) = (xx * zz - xz * xz, xy * xz - xx * yz, xx * yy - xy * xy);
    let out = [
        (a * r[0] + b * r[1] + c * r[2]) * over,
        (b * r[0] + d * r[1] + e * r[2]) * over,
        (c * r[0] + e * r[1] + f * r[2]) * over,
    ];
    out.iter()
        .all(|v| v.is_finite())
        .then(|| out.map(|v| v as f32))
}

/// How `K` numbers change along each axis on a triangle, see [`Work::fill`].
fn slopes<const K: usize>(at: &[[f32; K]; 3], u: V3, w: V3) -> [[f32; K]; 3] {
    let mut out = [[0.0; K]; 3];
    for i in 0..3 {
        for k in 0..K {
            out[i][k] = u[i] * (at[1][k] - at[0][k]) + w[i] * (at[2][k] - at[0][k]);
        }
    }
    out
}

impl Whole<'_> {
    /// One version for each of these, in their order. Each has to ask for less than the one before.
    ///
    /// # Errors
    /// If an index has no vertex, or the lists of what vertices have do not fit.
    pub fn simpler(&self, until: &[Until]) -> Result<Vec<Simpler>, Unfit> {
        let count = self.positions.len();
        let fits = self.lit.len() == count * self.light
            && self.slid.len() == count * self.far
            && (self.parts.is_empty() || self.parts.len() == count)
            && (self.held.is_empty() || self.held.len() == count);
        if !fits || self.light > 8 || self.far > 20 {
            return Err(Unfit::Lists);
        }
        if let Some(i) = self.indices.iter().find(|i| **i as usize >= count) {
            return Err(Unfit::Index(*i));
        }
        // Places and parts share their numbers with each other in the queue, corners have some of their own.
        if self.indices.len() >= NONE as usize / 2 {
            return Err(Unfit::Large);
        }
        Ok(self.versions(until))
    }

    /// One version of a piece of a model that is known to fit, without how far off it is.
    pub(crate) fn piece(&self, known: Known, until: Until) -> Halved {
        match (self.light, self.far) {
            (0, 0) => self.halve::<0, 0>(known, until),
            (0..=3, 0..=2) => self.halve::<3, 2>(known, until),
            (0..=4, 0..=8) => self.halve::<4, 8>(known, until),
            (_, 0..=2) => self.halve::<8, 2>(known, until),
            _ => self.halve::<8, 20>(known, until),
        }
    }

    fn halve<const L: usize, const D: usize>(&self, known: Known, until: Until) -> Halved {
        let mut work = Work::<L, D>::new(self, known, FEW);
        work.run(until);
        Halved {
            made: work.version(false),
            shows: work.shows.cbrt() * work.scale,
            thinned: work.islands.iter().any(|i| i.thinned),
            beside: work.beside,
        }
    }

    fn versions(&self, until: &[Until]) -> Vec<Simpler> {
        match (self.light, self.far) {
            (0, 0) => self.with::<0, 0>(until),
            (0..=3, 0..=2) => self.with::<3, 2>(until),
            (6, 2) => self.with::<6, 2>(until),
            (0..=4, 0..=4) => self.with::<4, 4>(until),
            (0..=4, 0..=8) => self.with::<4, 8>(until),
            (0..=4, _) => self.with::<4, 20>(until),
            (_, 0..=2) => self.with::<8, 2>(until),
            (_, 0..=4) => self.with::<8, 4>(until),
            (_, 0..=8) => self.with::<8, 8>(until),
            _ => self.with::<8, 20>(until),
        }
    }

    fn with<const L: usize, const D: usize>(&self, until: &[Until]) -> Vec<Simpler> {
        let mut work = Work::<L, D>::new(self, Known::default(), CROWD);
        let version = |until: &Until| {
            work.run(*until);
            work.version(true)
        };
        until.iter().map(version).collect()
    }
}
