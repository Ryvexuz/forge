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

/// Products of two cosines below this are nothing but rounding.
const ROUNDING: f32 = 1e-6;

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
        /// The best pair of edges, if it is better than `face`.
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

#[inline(always)]
pub fn search<W: Wide>(a: &Hull, b: &Hull, between: &Between) -> Found {
    if let (Some(half_a), Some(half_b)) = (a.cube, b.cube) {
        return cubes(a, b, half_a, half_b, between);
    }
    let back = between.flipped();
    let middle_b = between.point(b.centre);
    let to_b = middle_b - a.centre;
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

    let middle_a = between.point_in(a.centre);
    let mut some_a = Few::all(a);
    let mut some_b = Few::all(b);
    some_a.useful::<W>(a, middle_b, face.gap + b.inner - slack);
    some_b.useful::<W>(b, middle_a, face.gap + a.inner - slack);
    // The nearest corners are points of the other hull too, and a better measure than its middle.
    // Looking again pays only when many pairs are left.
    if some_a.count.div_ceil(8) * some_b.count > 10 {
        let bound = face.gap - 0.1 * SLOP - 0.001 * (apart + inner);
        some_a.useful::<W>(a, between.point(b.corners[on_a.b]), bound);
        some_b.useful::<W>(b, between.point_in(a.corners[on_b.a]), bound);
    }
    let edges = if some_a.count <= 16 {
        pairs::<W, 2>(a, b, between, &some_a, &some_b, face.gap)
    } else {
        pairs::<W, 16>(a, b, between, &some_a, &some_b, face.gap)
    };
    match edges {
        Some(edges) if edges.gap > SPECULATIVE => Found::Apart(edges),
        _ => Found::Near { face, edges },
    }
}

/// The same for two boxes, where the only directions are three of each and what is square to one of
/// each. Along every one of them the nearest corners and edges follow from signs.
#[inline(always)]
fn cubes(a: &Hull, b: &Hull, half_a: Vec3, half_b: Vec3, between: &Between) -> Found {
    let columns = between.turn.cols;
    // `turn[j][i]` is axis `j` of the second along axis `i` of the first.
    let turn = columns.map(Vec3::to_array);
    let size = columns.map(|c| c.abs().to_array());
    let (ha, hb) = (half_a.to_array(), half_b.to_array());
    let at = between.at.to_array();

    let mut on_a = Axis::none(AxisKind::FaceA);
    for i in 0..3 {
        let gap =
            at[i].abs() - ha[i] - (size[0][i] * hb[0] + size[1][i] * hb[1] + size[2][i] * hb[2]);
        if gap > on_a.gap {
            (on_a.gap, on_a.a) = (gap, 2 * i + usize::from(at[i] > 0.0));
        }
    }
    on_a.normal = a.planes[on_a.a].normal;
    if on_a.gap <= SPECULATIVE {
        let mut on_b = Axis::none(AxisKind::FaceB);
        for j in 0..3 {
            let far = between.at.dot(columns[j]);
            let gap = far.abs() - hb[j] - half_a.dot(columns[j].abs());
            if gap > on_b.gap {
                (on_b.gap, on_b.b) = (gap, 2 * j + usize::from(far < 0.0));
            }
        }
        on_b.normal = -between.turn.mul_vec3(b.planes[on_b.b].normal);
        if on_b.gap > SPECULATIVE {
            return Found::Apart(on_b);
        }
        on_a.b = corner_along(between.back.mul_vec3(-on_a.normal));
        on_b.a = corner_along(on_b.normal);
        let face = if on_a.gap > on_b.gap { on_a } else { on_b };
        let mut best = (face.gap, 0, 0);
        for j in 0..3 {
            let (k, l) = ((j + 1) % 3, (j + 2) % 3);
            for i in 0..3 {
                let (u, v) = ((i + 1) % 3, (i + 2) % 3);
                // Along another axis of either box it is a face that is in the way.
                let (over_a, over_b) = (size[j][u] * size[j][v], size[k][i] * size[l][i]);
                let square = turn[j][u] * turn[j][u] + turn[j][v] * turn[j][v];
                if (over_a <= ROUNDING)
                    | (over_b <= ROUNDING)
                    | (size[k][i].max(size[l][i]) <= PARALLEL_EDGES)
                {
                    continue;
                }
                let far = at[v] * turn[j][u] - at[u] * turn[j][v];
                let gap = far.abs()
                    - (ha[u] * size[j][v] + ha[v] * size[j][u])
                    - (hb[k] * size[l][i] + hb[l] * size[k][i]);
                // Not yet divided by the length of the direction.
                if gap > best.0 * square.sqrt() {
                    let sign = if far > 0.0 { 1.0 } else { -1.0 };
                    let up = |v: f32| usize::from(v * sign > 0.0);
                    best = (
                        gap / square.sqrt(),
                        8 * i + 2 * up(-turn[j][v]) + 4 * up(turn[j][u]),
                        8 * j + 2 * up(-turn[l][i]) + 4 * up(turn[k][i]),
                    );
                }
            }
        }
        let edges = if best.0 > face.gap {
            edge_axis(a, b, between, best.1, best.2)
        } else {
            None
        };
        return match edges {
            Some(edges) if edges.gap > SPECULATIVE => Found::Apart(edges),
            _ => Found::Near { face, edges },
        };
    }
    Found::Apart(on_a)
}

/// The largest of many numbers that come in eights, and which one it was.
pub struct Largest<W> {
    lanes: W,
    from: W,
}

impl<W: Wide> Largest<W> {
    #[inline(always)]
    pub fn new() -> Self {
        Self {
            lanes: W::all(f32::NEG_INFINITY),
            from: W::zero(),
        }
    }

    #[inline(always)]
    pub fn add(&mut self, block: usize, all: W) {
        let better = self.lanes.less(all);
        self.lanes = better.pick(all, self.lanes);
        self.from = better.pick(W::all(block as f32), self.from);
    }

    #[inline(always)]
    pub fn end(self) -> (usize, f32) {
        let most = self.lanes.most();
        let lane = (W::all(most).at_most(self.lanes).bits().trailing_zeros() & 7) as usize;
        (8 * self.from.to_array()[lane] as usize + lane, most)
    }
}

#[inline(always)]
pub fn three<W: Wide>(rows: &[[f32; 8]]) -> Wide3<W> {
    Wide3::new(
        W::from_array(rows[0]),
        W::from_array(rows[1]),
        W::from_array(rows[2]),
    )
}

/// How far `p` is outside of eight planes.
#[inline(always)]
pub fn heights<W: Wide>(planes: &[[f32; 8]; 4], p: Wide3<W>) -> W {
    three::<W>(&planes[..3])
        .dot(p)
        .sub(W::from_array(planes[3]))
}

/// The corner of a [`Hull::cube`] that lies farthest along `way`.
#[inline(always)]
fn corner_along(way: Vec3) -> usize {
    usize::from(way.x > 0.0) | usize::from(way.y > 0.0) << 1 | usize::from(way.z > 0.0) << 2
}

/// The corner farthest along `way`, and how far that is.
#[inline(always)]
pub fn farthest<W: Wide>(hull: &Hull, way: Vec3) -> (usize, f32) {
    if let Some(half) = hull.cube {
        return (corner_along(way), half.dot(way.abs()));
    }
    let way = Wide3::<W>::all(way);
    let mut best = Largest::<W>::new();
    for (i, block) in hull.wide_corners.iter().enumerate() {
        best.add(i, three::<W>(block).dot(way));
    }
    let (corner, far) = best.end();
    // Past the end lies the last corner again.
    (corner.min(hull.corners.len() - 1), far)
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
    // The one that looks at the other hull is most often the best, and then rules out the rest.
    let way = Wide3::<W>::all(to_b);
    let mut first = Largest::<W>::new();
    for (i, block) in a.wide_planes.iter().enumerate() {
        first.add(i, three::<W>(&block[..3]).dot(way));
    }
    let first = first.end().0.min(a.planes.len() - 1);
    let mut best = face_axis::<W>(a, b, between, first);
    let reach = W::all(reach);
    for (i, block) in a.wide_planes.iter().enumerate() {
        let bound = three::<W>(&block[..3]).dot(way).sub(reach);
        let mut left = W::all(best.gap.max(known)).at_most(bound).bits();
        while left != 0 {
            let face = 8 * i + left.trailing_zeros() as usize;
            left &= left - 1;
            if face == first || face >= a.planes.len() {
                continue;
            }
            if best.gap > SPECULATIVE {
                return best;
            }
            let this = face_axis::<W>(a, b, between, face);
            if this.gap > best.gap {
                best = this;
            }
        }
    }
    best
}

/// A face of `a` against the corner of `b` that is nearest to it.
#[inline(always)]
pub fn face_axis<W: Wide>(a: &Hull, b: &Hull, between: &Between, face: usize) -> Axis {
    let plane = &a.planes[face];
    let (corner, far) = farthest::<W>(b, between.back.mul_vec3(-plane.normal));
    Axis {
        kind: AxisKind::FaceA,
        normal: plane.normal,
        gap: plane.normal.dot(between.at) - plane.offset - far,
        a: face,
        b: corner,
    }
}

/// Edges that are left, one bit each.
struct Few {
    edges: [u8; MOST_HULL.div_ceil(8)],
    count: usize,
}

impl Few {
    fn all(hull: &Hull) -> Self {
        let count = hull.edges.len() / 2;
        let mut edges = [0; MOST_HULL.div_ceil(8)];
        edges[..count / 8].fill(0xff);
        if !count.is_multiple_of(8) {
            edges[count / 8] = (1 << (count % 8)) - 1;
        }
        Self { edges, count }
    }

    /// Those of them that may have a way past them on which `p` is `bound` or more above.
    ///
    /// How high `p` is above a plane that rolls around an edge from one face to the other is largest
    /// where the plane looks straight at it, if that lies between them (`inside`). There its square is
    /// `(u² + v² - 2 bend u v) / (1 - bend²)`, with `u` and `v` its heights above the two faces.
    #[inline(always)]
    fn useful<W: Wide>(&mut self, hull: &Hull, p: Vec3, bound: f32) {
        let p = Wide3::<W>::all(p);
        let bound = W::all(bound);
        self.count = 0;
        for (left, edges) in self.edges.iter_mut().zip(&hull.wide_edges) {
            if *left == 0 {
                continue;
            }
            let (u, v) = (heights(&edges.left, p), heights(&edges.right, p));
            let bend = W::from_array(edges.bend);
            let (high, low) = (u.max(v), u.min(v));
            let inside = low.sub(bend.mul(high));
            let square = W::all(1.0).sub(bend.mul(bend));
            let needed = bound.sub(high).mul(bound.add(high)).mul(square);
            // Where the faces are almost one plane the formula says nothing, so keep it.
            let reaches = needed
                .at_most(inside.mul(inside))
                .or(square.less(W::all(1e-4)))
                .and(W::zero().at_most(inside));
            *left &= bound.at_most(high).or(reaches).bits() as u8;
            self.count += left.count_ones() as usize;
        }
    }

    /// The first halves of those edges, one after the other.
    #[inline(always)]
    fn list(&self) -> [u8; MOST_HULL] {
        let mut list = [0; MOST_HULL];
        let mut count = 0;
        for (i, &left) in self.edges.iter().enumerate() {
            let mut left = left as u32;
            while left != 0 {
                list[count] = (16 * i as u32 + 2 * left.trailing_zeros()) as u8;
                count += 1;
                left &= left - 1;
            }
        }
        list
    }
}

/// What is needed of eight edges of the first hull at once: the normals of both faces, the way along
/// and the first end.
type Edges = [[f32; 8]; 12];

/// The best pair of edges, if one is better than `known`. `N` is room for eight times as many of the
/// first hull.
#[inline(always)]
fn pairs<W: Wide, const N: usize>(
    a: &Hull,
    b: &Hull,
    between: &Between,
    some_a: &Few,
    some_b: &Few,
    known: f32,
) -> Option<Axis> {
    if some_a.count == 0 || some_b.count == 0 {
        return None;
    }
    let (list_a, list_b) = (some_a.list(), some_b.list());
    // Lanes that stay empty have no direction, so they never pass the test below.
    let mut wide_a: [Edges; N] = [[[0.0; 8]; 12]; N];
    for (k, &e) in list_a[..some_a.count].iter().enumerate() {
        let (from, lane) = (&a.wide_edges[e as usize / 16], e as usize / 2 % 8);
        let to = &mut wide_a[k / 8];
        for i in 0..3 {
            to[i][k % 8] = from.left[i][lane];
            to[3 + i][k % 8] = from.right[i][lane];
            to[6 + i][k % 8] = from.along[i][lane];
            to[9 + i][k % 8] = from.from[i][lane];
        }
    }

    let none = W::all(-ROUNDING);
    let parallel = W::all(PARALLEL_EDGES * PARALLEL_EDGES);
    let mut best = Axis {
        gap: known,
        ..Axis::none(AxisKind::Edges)
    };
    for &e in &list_b[..some_b.count] {
        let (from, lane) = (&b.wide_edges[e as usize / 16], e as usize / 2 % 8);
        // The other way around: from the first hull to the second.
        let c = -between.turn.mul_vec3(one_of(&from.left, lane));
        let d = -between.turn.mul_vec3(one_of(&from.right, lane));
        let along_b = Wide3::<W>::all(-between.turn.mul_vec3(one_of(&from.along, lane)));
        let from_b = Wide3::<W>::all(between.point(one_of(&from.from, lane)));
        let (c, c_to_d) = (Wide3::<W>::all(c), Wide3::<W>::all(d - c));
        for (block, edges) in wide_a[..some_a.count.div_ceil(8)].iter().enumerate() {
            // Each edge is an arc from one face normal to the other on the ball of all directions.
            // Only where the arcs of both cross is there a way past both.
            let along_a = three::<W>(&edges[6..9]);
            let cba = c.dot(along_a);
            let dba = cba.add(c_to_d.dot(along_a));
            let adc = three::<W>(&edges[..3]).dot(along_b);
            let bdc = three::<W>(&edges[3..6]).dot(along_b);
            let cross = cba
                .mul(dba)
                .less(none)
                .and(adc.mul(bdc).less(none))
                .and(cba.mul(bdc).less(none))
                .and(parallel.less(cba.mul(cba).max(dba.mul(dba))));
            if cross.bits() == 0 {
                continue;
            }
            let way = c + c_to_d * cba.div(cba.sub(dba));
            let far = way.dot(from_b - three(&edges[9..12]));
            let gap = far.div(way.dot(way).sqrt());
            let gap = cross.pick(gap, W::all(f32::NEG_INFINITY));
            let most = gap.most();
            if most > best.gap {
                let lane = (W::all(most).at_most(gap).bits().trailing_zeros() & 7) as usize;
                best.gap = most;
                best.a = list_a[8 * block + lane] as usize;
                best.b = e as usize;
                if most > SPECULATIVE {
                    return edge_axis(a, b, between, best.a, best.b);
                }
            }
        }
    }
    if best.gap > known {
        edge_axis(a, b, between, best.a, best.b)
    } else {
        None
    }
}

#[inline(always)]
fn one_of(rows: &[[f32; 8]], lane: usize) -> Vec3 {
    Vec3::new(rows[0][lane], rows[1][lane], rows[2][lane])
}

/// The way past two edges, if there still is one.
#[inline(always)]
pub fn edge_axis(a: &Hull, b: &Hull, between: &Between, on_a: usize, on_b: usize) -> Option<Axis> {
    if on_a + 1 >= a.edges.len() || on_b + 1 >= b.edges.len() {
        return None;
    }
    let normal_a = |e: usize| a.planes[a.edges[e].face as usize].normal;
    let normal_b = |e: usize| {
        between
            .turn
            .mul_vec3(b.planes[b.edges[e].face as usize].normal)
    };
    let (from_a, to_a) = a.ends(on_a);
    let (from_b, to_b) = b.ends(on_b);
    let along_a = to_a - from_a;
    let along_b = between.turn.mul_vec3(to_b - from_b);
    let (c, d) = (-normal_b(on_b), -normal_b(on_b + 1));
    let (cba, dba) = (c.dot(along_a), d.dot(along_a));
    let (adc, bdc) = (
        -normal_a(on_a).dot(along_b),
        -normal_a(on_a + 1).dot(along_b),
    );
    let least = PARALLEL_EDGES * PARALLEL_EDGES * along_a.length_sq();
    if cba * dba >= 0.0
        || adc * bdc >= 0.0
        || cba * bdc >= 0.0
        || (cba * cba).max(dba * dba) <= least
    {
        return None;
    }
    let normal = (c + (d - c) * (cba / (cba - dba))).normalize();
    Some(Axis {
        kind: AxisKind::Edges,
        normal,
        gap: normal.dot(between.point(from_b) - from_a),
        a: on_a,
        b: on_b,
    })
}
