//! The direction that keeps two hulls farthest apart, or that they overlap least in.
//!
//! Between two hulls it is always the normal of a face of one of them or square to an edge of each.
//! Follows Box3D's `convex_manifold_wide.inl` (MIT, © Erin Catto), with the ideas of Cairn Overturf
//! and Dirk Gregorius that it names: most faces and edges can be left out because the largest balls
//! inside the hulls already overlap more along them than along what has been found.

use crate::hull::Hull;
use crate::manifold::AxisKind;
use crate::math::{Mat3, Pose, Vec3};
use crate::simd::{Wide, Wide3};
use crate::tuning::{MOST_HULL, PARALLEL_EDGES, SLOP, SPECULATIVE};

/// One direction, and what of the two hulls it comes from.
#[derive(Debug, Clone, Copy)]
pub struct Axis {
    pub kind: AxisKind,
    /// From the first hull to the second, in the space of the first.
    pub normal: Vec3,
    /// Below zero when they overlap along it.
    pub gap: f32,
    /// Face, corner or half-edge of each, by `kind`: a face against the corner nearest to it, or
    /// two edges.
    pub a: usize,
    pub b: usize,
}

impl Axis {
    const fn none(kind: AxisKind) -> Self {
        Self {
            kind,
            normal: Vec3::ZERO,
            gap: f32::NEG_INFINITY,
            a: 0,
            b: 0,
        }
    }
}

pub enum Found {
    /// Farther than [`SPECULATIVE`] along this one, so nothing else matters.
    Apart(Axis),
    Near {
        /// The better of the faces of the two hulls.
        face: Axis,
        /// The best pair of edges, unless it cannot be better than `face`.
        edges: Option<Axis>,
    },
}

/// The space of the second hull seen from the first.
#[derive(Clone, Copy)]
pub struct Between {
    /// Turns from the second to the first, and back.
    pub turn: Mat3,
    pub back: Mat3,
    pub at: Vec3,
}

impl Between {
    #[inline(always)]
    pub fn new(b_in_a: &Pose) -> Self {
        let turn = b_in_a.turn.to_mat3();
        Self {
            turn,
            back: turn.transpose(),
            at: b_in_a.at,
        }
    }

    /// The first seen from the second.
    #[inline(always)]
    pub fn flipped(&self) -> Self {
        Self {
            turn: self.back,
            back: self.turn,
            at: -self.back.mul_vec3(self.at),
        }
    }

    #[inline(always)]
    pub fn point(&self, p: Vec3) -> Vec3 {
        self.turn.mul_vec3(p) + self.at
    }

    #[inline(always)]
    pub fn point_in(&self, p: Vec3) -> Vec3 {
        self.back.mul_vec3(p - self.at)
    }
}

/// Eight rows of numbers for up to [`MOST_HULL`] faces.
type PerFace = [[f32; 8]; MOST_HULL / 8];

#[inline(always)]
pub fn search<W: Wide>(a: &Hull, b: &Hull, between: &Between) -> Found {
    let back = between.flipped();
    let to_b = between.point(b.centre) - a.centre;
    let (apart, inner) = (to_b.length(), a.inner + b.inner);
    // No direction keeps them farther apart than their centres less both balls. Rounding must not
    // leave out the best one.
    let slack = SLOP + 0.001 * (apart + inner);
    let reach = inner - slack;

    let on_a = faces::<W>(a, b, between, to_b, reach, f32::NEG_INFINITY);
    if on_a.gap > SPECULATIVE {
        return Found::Apart(on_a);
    }
    let on_b = faces::<W>(b, a, &back, -between.back.mul_vec3(to_b), reach, on_a.gap);
    let on_b = Axis {
        kind: AxisKind::FaceB,
        normal: -between.turn.mul_vec3(on_b.normal),
        gap: on_b.gap,
        a: on_b.b,
        b: on_b.a,
    };
    if on_b.gap > SPECULATIVE {
        return Found::Apart(on_b);
    }
    let face = if on_a.gap > on_b.gap { on_a } else { on_b };

    let (mut some_a, mut some_b) = (Few::NONE, Few::NONE);
    let middle_b = between.point(b.centre);
    let middle_a = between.point_in(a.centre);
    some_a.useful::<W>(a, middle_b, face.gap + b.inner - slack);
    some_b.useful::<W>(b, middle_a, face.gap + a.inner - slack);
    // The nearest corners are points of the other hull too, and a better measure than its middle.
    // Looking again pays only when many pairs are left.
    if some_a.count.div_ceil(4) * some_b.count > 10 {
        let bound = face.gap - 0.1 * SLOP - 0.001 * (apart + inner);
        some_a.still_useful::<W>(a, between.point(b.corners[on_a.b]), bound);
        some_b.still_useful::<W>(b, between.point_in(a.corners[on_b.a]), bound);
    }
    let edges = match some_a.count.max(some_b.count) {
        0..=16 => pairs::<W, 2>(a, b, between, &some_a, &some_b),
        17..=48 => pairs::<W, 6>(a, b, between, &some_a, &some_b),
        _ => pairs::<W, 16>(a, b, between, &some_a, &some_b),
    };
    if edges.gap > SPECULATIVE {
        return Found::Apart(edges);
    }
    Found::Near {
        face,
        edges: (edges.gap > f32::NEG_INFINITY).then_some(edges),
    }
}

/// `v` along the normal of each face.
#[inline(always)]
fn along_normals<W: Wide>(hull: &Hull, v: Vec3) -> PerFace {
    let v = Wide3::<W>::all(v);
    let mut out: PerFace = [[0.0; 8]; MOST_HULL / 8];
    for (out, normals) in out.iter_mut().zip(&hull.wide_normals) {
        *out = Wide3::new(
            W::from_array(normals[0]),
            W::from_array(normals[1]),
            W::from_array(normals[2]),
        )
        .dot(v)
        .to_array();
    }
    out
}

/// How far `p` is outside of the plane of each face.
#[inline(always)]
fn above_planes<W: Wide>(hull: &Hull, p: Vec3) -> PerFace {
    let mut out = along_normals::<W>(hull, p);
    for (out, plane) in out.as_flattened_mut().iter_mut().zip(&hull.planes) {
        *out -= plane.offset;
    }
    out
}

/// The corner farthest along `way`, and how far that is.
#[inline(always)]
pub fn farthest<W: Wide>(hull: &Hull, way: Vec3) -> (usize, f32) {
    let wide = Wide3::<W>::all(way);
    let along = |block: &[[f32; 8]; 3]| {
        Wide3::new(
            W::from_array(block[0]),
            W::from_array(block[1]),
            W::from_array(block[2]),
        )
        .dot(wide)
    };
    // The best of each lane, and which block it was in.
    let mut best = along(&hull.wide_corners[0]);
    let mut from = W::zero();
    for (i, block) in hull.wide_corners.iter().enumerate().skip(1) {
        let far = along(block);
        let better = best.less(far);
        best = better.pick(far, best);
        from = better.pick(W::all(i as f32), from);
    }
    let best = best.to_array();
    let mut lane = 0;
    for i in 1..8 {
        if best[i] > best[lane] {
            lane = i;
        }
    }
    let block = from.to_array()[lane] as usize;
    // Past the end lies the last corner again.
    ((8 * block + lane).min(hull.corners.len() - 1), best[lane])
}

/// The face of `a` that keeps all of `b` farthest away. Those that cannot beat `known` are left
/// out.
#[inline(always)]
fn faces<W: Wide>(
    a: &Hull,
    b: &Hull,
    between: &Between,
    to_b: Vec3,
    reach: f32,
    known: f32,
) -> Axis {
    let mut best = Axis::none(AxisKind::FaceA);
    let along = along_normals::<W>(a, to_b);
    let along = &along.as_flattened()[..a.planes.len()];
    // The one that looks at the other hull is most often the best, and then rules out the rest.
    let mut first = 0;
    for (i, &far) in along.iter().enumerate() {
        if far > along[first] {
            first = i;
        }
    }
    let test = |i: usize, best: &mut Axis| {
        let plane = &a.planes[i];
        let way = between.back.mul_vec3(-plane.normal);
        let (corner, far) = farthest::<W>(b, way);
        let gap = plane.normal.dot(between.at) - plane.offset - far;
        if gap > best.gap {
            *best = Axis {
                normal: plane.normal,
                gap,
                a: i,
                b: corner,
                ..*best
            };
        }
    };
    test(first, &mut best);
    for (i, &far) in along.iter().enumerate() {
        if i != first && far - reach >= best.gap.max(known) {
            if best.gap > SPECULATIVE {
                break;
            }
            test(i, &mut best);
        }
    }
    best
}

/// Edges that are left, by the index of the first of their two halves.
struct Few {
    edges: [u8; MOST_HULL],
    count: usize,
}

impl Few {
    const NONE: Self = Self {
        edges: [0; MOST_HULL],
        count: 0,
    };

    /// Those of all edges that may have a way past them on which `p` is `bound` or more above.
    #[inline(always)]
    fn useful<W: Wide>(&mut self, hull: &Hull, p: Vec3, bound: f32) {
        let above = above_planes::<W>(hull, p);
        let above = above.as_flattened();
        for (i, &bend) in hull.bends.iter().enumerate() {
            let face = |e: usize| above[hull.edges[e].face as usize];
            self.edges[self.count] = (2 * i) as u8;
            self.count += usize::from(may_reach(face(2 * i), face(2 * i + 1), bend, bound));
        }
    }

    /// The same with those that are left.
    #[inline(always)]
    fn still_useful<W: Wide>(&mut self, hull: &Hull, p: Vec3, bound: f32) {
        let above = above_planes::<W>(hull, p);
        let above = above.as_flattened();
        let mut kept = 0;
        for k in 0..self.count {
            let e = self.edges[k] as usize;
            let face = |e: usize| above[hull.edges[e].face as usize];
            self.edges[kept] = e as u8;
            kept += usize::from(may_reach(face(e), face(e + 1), hull.bends[e / 2], bound));
        }
        self.count = kept;
    }
}

/// Whether a point can be `bound` or more above a plane that rolls around an edge from one face to
/// the other. `u` and `v` are how far it is above the two faces and `bend` is the cosine between
/// their normals.
///
/// Between the faces its height is largest where the plane looks straight at it, if that lies between
/// them (`inside`), and there its square is `(u² + v² - 2 bend u v) / (1 - bend²)`.
#[inline(always)]
fn may_reach(u: f32, v: f32, bend: f32, bound: f32) -> bool {
    let (high, low) = if u > v { (u, v) } else { (v, u) };
    let inside = low - bend * high;
    let square = 1.0 - bend * bend;
    // Where the faces are almost one plane the formula says nothing, so keep it.
    let reaches = inside * inside >= (bound - high) * (bound + high) * square || square < 1e-4;
    (high >= bound) | ((inside >= 0.0) & reaches)
}

/// What is needed of eight edges of the first hull at once.
#[derive(Clone, Copy)]
struct Edges {
    /// Normals of the two faces, unit vector along, first end; `x`, `y`, `z` each.
    parts: [[f32; 8]; 12],
}

/// The best pair of edges. `N` is room for eight times as many of each.
#[inline(always)]
fn pairs<W: Wide, const N: usize>(
    a: &Hull,
    b: &Hull,
    between: &Between,
    some_a: &Few,
    some_b: &Few,
) -> Axis {
    let mut best = Axis::none(AxisKind::Edges);
    let (count_a, count_b) = (some_a.count, some_b.count);
    if count_a == 0 || count_b == 0 {
        return best;
    }
    let of = |hull: &Hull, e: usize| {
        let normal = |e: usize| hull.planes[hull.edges[e].face as usize].normal;
        let (from, to) = hull.ends(e);
        let along = to - from;
        (
            normal(e),
            normal(e + 1),
            along * (1.0 / along.length()),
            from,
        )
    };
    // Lanes that stay empty have no direction, so they never pass the test below.
    let mut wide_a = [Edges {
        parts: [[0.0; 8]; 12],
    }; N];
    for (k, &e) in some_a.edges[..count_a].iter().enumerate() {
        let (u, v, along, from) = of(a, e as usize);
        for (part, v) in wide_a[k / 8].parts.chunks_mut(3).zip([u, v, along, from]) {
            for (row, v) in part.iter_mut().zip(v.to_array()) {
                row[k % 8] = v;
            }
        }
    }
    let wide_a = &wide_a[..count_a.div_ceil(8)];

    // Products of two cosines. Below this it is rounding.
    let none = W::all(-1e-6);
    let parallel = W::all(PARALLEL_EDGES * PARALLEL_EDGES);
    for &eb in &some_b.edges[..count_b] {
        let (c, d, along, from) = of(b, eb as usize);
        // The other way around: from the first hull to the second.
        let c = Wide3::<W>::all(-between.turn.mul_vec3(c));
        let d = Wide3::<W>::all(-between.turn.mul_vec3(d));
        let along_b = Wide3::<W>::all(-between.turn.mul_vec3(along));
        let from_b = Wide3::<W>::all(between.point(from));
        for (block, edges) in wide_a.iter().enumerate() {
            let three = |i: usize| {
                Wide3::new(
                    W::from_array(edges.parts[i]),
                    W::from_array(edges.parts[i + 1]),
                    W::from_array(edges.parts[i + 2]),
                )
            };
            let (u, v, along_a) = (three(0), three(3), three(6));
            // Each edge is an arc from one face normal to the other on the ball of all directions.
            // Only where the arcs of both cross is there a way past both.
            let (cba, dba) = (c.dot(along_a), d.dot(along_a));
            let (adc, bdc) = (u.dot(along_b), v.dot(along_b));
            let cross = cba
                .mul(dba)
                .less(none)
                .and(adc.mul(bdc).less(none))
                .and(cba.mul(bdc).less(none));
            let cross = cross.and(parallel.less(cba.mul(cba).max(dba.mul(dba))));
            if cross.bits() == 0 {
                continue;
            }
            let t = cba.div(cba.sub(dba));
            let way = c + (d - c) * t;
            let way = way * W::all(1.0).div(way.dot(way).sqrt());
            let gap = way.dot(from_b - three(9));
            let better = cross.and(W::all(best.gap).less(gap)).bits();
            if better == 0 {
                continue;
            }
            let gap = gap.to_array();
            let (x, y, z) = (way.x.to_array(), way.y.to_array(), way.z.to_array());
            for i in 0..8 {
                if better >> i & 1 != 0 && gap[i] > best.gap {
                    best = Axis {
                        normal: Vec3::new(x[i], y[i], z[i]),
                        gap: gap[i],
                        a: some_a.edges[8 * block + i] as usize,
                        b: eb as usize,
                        ..best
                    };
                }
            }
            if best.gap > SPECULATIVE {
                return best;
            }
        }
    }
    best
}
