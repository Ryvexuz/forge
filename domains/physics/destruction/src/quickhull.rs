//! Robust 3D convex hull (Quickhull) for fragment collision shapes.
//!
//! [`convex_hull`] turns a point cloud (for example the vertices of a Voronoi fracture cell) into a
//! closed, 2-manifold, outward-oriented triangle mesh suitable for collision and mass properties.
//!
//! # Robustness model
//!
//! * The input is validated fail-closed: fewer than four points, any non-finite coordinate, or a
//!   set whose points are all coincident, collinear or coplanar is rejected with a [`HullError`].
//! * Exact duplicate points are removed and the remaining points are sorted lexicographically
//!   before construction, so the result does not depend on the input order.
//! * The construction runs in a normalised frame (bounding-box centre at the origin, largest
//!   half-extent of one), which keeps every intermediate value finite for any finite input and
//!   makes the result translation and scale invariant.
//! * Every combinatorial decision (which faces a new point sees) uses the exact sign of an
//!   orientation determinant, so the hull is exactly convex over the points it keeps, and
//!   distances are computed from that determinant so they stay accurate next to sliver faces.
//! * The tolerance is `eps = 1e-10 · diag + tiny`, where `diag` is the bounding-box diagonal (see
//!   [`tolerance`]). Points within `eps` of the hull surface are treated as lying on it, so points
//!   that are coplanar with a hull facet never become hull vertices. A vertex that is only
//!   coplanar or collinear with its neighbouring facets is removed and the hull rebuilt from the
//!   remaining extreme points.
//!
//! # Output contract
//!
//! The returned [`Hull`] is closed and 2-manifold (every undirected edge is shared by exactly two
//! faces with opposite orientation), every face is counter-clockwise when seen from outside,
//! every input point lies inside the hull or within `eps` of it, and the vertex set is a subset
//! of the input. Vertices are sorted lexicographically; each face is rotated so that its smallest
//! index comes first, and the faces are sorted.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Relative part of the hull tolerance, multiplied by the bounding-box diagonal.
pub const RELATIVE_EPSILON: f64 = 1e-10;

/// Absolute part of the hull tolerance. Point sets whose bounding box is smaller than this (in
/// practice: subnormal) are reported as [`DegenerateKind::Coincident`].
pub const ABSOLUTE_EPSILON: f64 = 1e-300;

/// Maximum number of refinement rebuilds (redundant-vertex removal, outlier re-insertion)
/// after the first construction.
const MAX_REFINEMENTS: usize = 8;

/// Number of attempts to repair a horizon that is not a single simple loop.
const MAX_HORIZON_REPAIRS: usize = 4;

/// A closed convex triangle mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct Hull {
    /// Hull vertices, a subset of the input points, sorted lexicographically.
    pub vertices: Vec<[f64; 3]>,
    /// Triangles as indices into [`Hull::vertices`], counter-clockwise seen from outside.
    pub faces: Vec<[u32; 3]>,
}

/// The kind of lower-dimensional input that cannot span a solid hull.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DegenerateKind {
    /// All points coincide (within tolerance).
    Coincident,
    /// All points lie on one line (within tolerance).
    Collinear,
    /// All points lie in one plane (within tolerance).
    Coplanar,
}

/// Why a hull could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HullError {
    /// Fewer than four input points.
    TooFewPoints,
    /// The point at `index` (the first such point) has a NaN or infinite coordinate.
    NonFinite {
        /// Index into the input slice.
        index: usize,
    },
    /// The points do not span a solid.
    Degenerate(DegenerateKind),
}

impl fmt::Display for DegenerateKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            DegenerateKind::Coincident => "coincident",
            DegenerateKind::Collinear => "collinear",
            DegenerateKind::Coplanar => "coplanar",
        };
        f.write_str(text)
    }
}

impl fmt::Display for HullError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HullError::TooFewPoints => f.write_str("convex hull needs at least four points"),
            HullError::NonFinite { index } => {
                write!(f, "point {index} has a non-finite coordinate")
            }
            HullError::Degenerate(kind) => write!(f, "all points are {kind}"),
        }
    }
}

impl std::error::Error for HullError {}

// ---------------------------------------------------------------------------
// Vector helpers
// ---------------------------------------------------------------------------

fn sub(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn norm(a: [f64; 3]) -> f64 {
    dot(a, a).sqrt()
}

fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn lex_cmp(a: &[f64; 3], b: &[f64; 3]) -> std::cmp::Ordering {
    a[0].total_cmp(&b[0])
        .then(a[1].total_cmp(&b[1]))
        .then(a[2].total_cmp(&b[2]))
}

/// A directed edge `(from, to)` between point indices.
type Edge = (usize, usize);

fn edges_of(v: [usize; 3]) -> [Edge; 3] {
    [(v[0], v[1]), (v[1], v[2]), (v[2], v[0])]
}

// ---------------------------------------------------------------------------
// Normalised frame and tolerance
// ---------------------------------------------------------------------------

/// Maps points into a frame centred on the bounding box with largest half-extent one.
struct Frame {
    /// Half of the bounding-box centre (halved to avoid overflow).
    centre_half: [f64; 3],
    /// Half of the largest bounding-box half-extent.
    half_scale: f64,
    /// Bounding-box diagonal in the normalised frame, in `[2, 2·√3]`.
    diag_n: f64,
}

impl Frame {
    /// `None` when the points are empty or their extent is zero or subnormal.
    fn new(points: &[[f64; 3]]) -> Option<Frame> {
        let first = *points.first()?;
        let (mut lo, mut hi) = (first, first);
        for p in points {
            for (k, &c) in p.iter().enumerate() {
                lo[k] = lo[k].min(c);
                hi[k] = hi[k].max(c);
            }
        }
        // Halve before combining so that no intermediate overflows for finite input.
        let centre_half: [f64; 3] = std::array::from_fn(|k| lo[k] * 0.25 + hi[k] * 0.25);
        let ext: [f64; 3] = std::array::from_fn(|k| hi[k] * 0.25 - lo[k] * 0.25);
        let half_scale = ext.iter().copied().fold(0.0_f64, f64::max);
        if !(half_scale >= f64::MIN_POSITIVE && half_scale.is_finite()) {
            return None;
        }
        let ratio = scale(ext, 1.0 / half_scale);
        Some(Frame {
            centre_half,
            half_scale,
            diag_n: 2.0 * norm(ratio),
        })
    }

    fn normalise(&self, p: [f64; 3]) -> [f64; 3] {
        std::array::from_fn(|k| (p[k] * 0.5 - self.centre_half[k]) / self.half_scale)
    }

    /// Tolerance in input units: `RELATIVE_EPSILON · diag + ABSOLUTE_EPSILON`.
    fn tolerance(&self) -> f64 {
        // diag = diag_n · (largest half-extent) = diag_n · 2 · half_scale. The relative factor
        // is applied before `half_scale` so that no intermediate overflows for finite input.
        (RELATIVE_EPSILON * (self.diag_n * 2.0)) * self.half_scale + ABSOLUTE_EPSILON
    }
}

/// The hull tolerance for `points` in input units: `1e-10 · diag + 1e-300`, where `diag` is the
/// diagonal of the axis-aligned bounding box.
///
/// Returns `None` if `points` is empty or contains a non-finite coordinate. A zero-extent set
/// yields [`ABSOLUTE_EPSILON`].
pub fn tolerance(points: &[[f64; 3]]) -> Option<f64> {
    if points.is_empty() || points.iter().flatten().any(|c| !c.is_finite()) {
        return None;
    }
    Some(Frame::new(points).map_or(ABSOLUTE_EPSILON, |f| f.tolerance()))
}

// ---------------------------------------------------------------------------
// Exact orientation predicate
// ---------------------------------------------------------------------------
//
// Plane tests against nearly degenerate (sliver) triangles are unreliable in floating point: the
// computed normal of a triangle of width `w` is off by roughly `1e-16 / w` radians, which turns
// into false "above" verdicts far from the triangle. All combinatorial decisions therefore use
// the sign of an exactly evaluated determinant (Shewchuk-style expansion arithmetic behind a
// floating-point filter), and distances are that determinant divided by the normal length, which
// keeps a small *relative* error even for slivers.

/// `a + b` as a non-overlapping pair `(rounded sum, error)`.
fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let x = a + b;
    let bv = x - a;
    let av = x - bv;
    (x, (a - av) + (b - bv))
}

/// `a · b` as a pair `(rounded product, error)`; `mul_add` is correctly rounded everywhere.
fn two_product(a: f64, b: f64) -> (f64, f64) {
    let x = a * b;
    (x, a.mul_add(b, -x))
}

/// Exact `a - b` as an expansion (components in increasing magnitude, zeros removed).
fn diff_expansion(a: f64, b: f64) -> Vec<f64> {
    let (x, y) = two_sum(a, -b);
    [y, x].into_iter().filter(|&c| c != 0.0).collect()
}

/// Exact sum of two expansions.
fn expansion_sum(e: &[f64], f: &[f64]) -> Vec<f64> {
    let mut h = e.to_vec();
    for &b in f {
        // Grow `h` by the scalar `b` (Shewchuk's GROW-EXPANSION).
        let mut q = b;
        let mut out = Vec::with_capacity(h.len() + 1);
        for &c in &h {
            let (sum, err) = two_sum(q, c);
            if err != 0.0 {
                out.push(err);
            }
            q = sum;
        }
        if q != 0.0 {
            out.push(q);
        }
        h = out;
    }
    h
}

/// Exact product of an expansion and a scalar (Shewchuk's SCALE-EXPANSION).
fn scale_expansion(e: &[f64], b: f64) -> Vec<f64> {
    let mut out = Vec::with_capacity(2 * e.len());
    let Some((&first, rest)) = e.split_first() else {
        return out;
    };
    let (mut q, low) = two_product(first, b);
    if low != 0.0 {
        out.push(low);
    }
    for &c in rest {
        let (hi, lo) = two_product(c, b);
        let (sum, err) = two_sum(q, lo);
        if err != 0.0 {
            out.push(err);
        }
        let (sum2, err2) = two_sum(hi, sum);
        if err2 != 0.0 {
            out.push(err2);
        }
        q = sum2;
    }
    if q != 0.0 {
        out.push(q);
    }
    out
}

/// Exact product of two expansions.
fn expansion_product(e: &[f64], f: &[f64]) -> Vec<f64> {
    f.iter().fold(Vec::new(), |acc, &b| {
        expansion_sum(&acc, &scale_expansion(e, b))
    })
}

fn negate(e: &[f64]) -> Vec<f64> {
    e.iter().map(|&c| -c).collect()
}

/// `(b - a) · ((c - a) × (d - a))`: positive when `d` lies above the plane of the
/// counter-clockwise triangle `a, b, c`. The sign is exact; the magnitude is accurate to a few
/// ulps.
fn orient(a: [f64; 3], b: [f64; 3], c: [f64; 3], d: [f64; 3]) -> f64 {
    let (u, v, w) = (sub(b, a), sub(c, a), sub(d, a));
    let t = [
        u[0] * (v[1] * w[2] - v[2] * w[1]),
        u[1] * (v[2] * w[0] - v[0] * w[2]),
        u[2] * (v[0] * w[1] - v[1] * w[0]),
    ];
    let det = t[0] + t[1] + t[2];
    let permanent = u[0].abs() * ((v[1] * w[2]).abs() + (v[2] * w[1]).abs())
        + u[1].abs() * ((v[2] * w[0]).abs() + (v[0] * w[2]).abs())
        + u[2].abs() * ((v[0] * w[1]).abs() + (v[1] * w[0]).abs());
    // Shewchuk's orient3d bound is about 7.8e-16 · permanent; 2e-15 leaves ample margin.
    if det.abs() > 2e-15 * permanent {
        return det;
    }
    orient_exact(a, b, c, d)
}

fn orient_exact(a: [f64; 3], b: [f64; 3], c: [f64; 3], d: [f64; 3]) -> f64 {
    let u: [Vec<f64>; 3] = std::array::from_fn(|k| diff_expansion(b[k], a[k]));
    let v: [Vec<f64>; 3] = std::array::from_fn(|k| diff_expansion(c[k], a[k]));
    let w: [Vec<f64>; 3] = std::array::from_fn(|k| diff_expansion(d[k], a[k]));
    let minor = |i: usize, j: usize| {
        expansion_sum(
            &expansion_product(&v[i], &w[j]),
            &negate(&expansion_product(&v[j], &w[i])),
        )
    };
    let det = expansion_sum(
        &expansion_sum(
            &expansion_product(&u[0], &minor(1, 2)),
            &expansion_product(&u[1], &minor(2, 0)),
        ),
        &expansion_product(&u[2], &minor(0, 1)),
    );
    // Components are non-overlapping and increasing, so their sum has the sign of the largest.
    det.iter().sum()
}

/// Reciprocal length of the triangle normal `(b - a) × (c - a)`, or zero when it vanishes.
fn inv_normal_len(a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> f64 {
    let len = norm(cross(sub(b, a), sub(c, a)));
    if len > 0.0 && len.is_finite() {
        1.0 / len
    } else {
        0.0
    }
}

/// Signed distance of `p` above the plane of triangle `f`, given its reciprocal normal length.
fn face_dist(q: &[[f64; 3]], f: [usize; 3], inv_len: f64, p: usize) -> f64 {
    orient(q[f[0]], q[f[1]], q[f[2]], q[p]) * inv_len
}

// ---------------------------------------------------------------------------
// Construction
// ---------------------------------------------------------------------------

struct Face {
    v: [usize; 3],
    inv_len: f64,
    alive: bool,
    outside: Vec<usize>,
}

struct Builder<'a> {
    q: &'a [[f64; 3]],
    eps: f64,
    faces: Vec<Face>,
    /// Directed edge `(a, b)` to the face that contains it in that orientation.
    edges: BTreeMap<Edge, usize>,
}

impl Builder<'_> {
    fn dist(&self, f: usize, p: usize) -> f64 {
        let face = &self.faces[f];
        face_dist(self.q, face.v, face.inv_len, p)
    }

    /// Exact test: `p` lies strictly above the plane of face `f`.
    fn sees(&self, f: usize, p: usize) -> bool {
        let v = self.faces[f].v;
        orient(self.q[v[0]], self.q[v[1]], self.q[v[2]], self.q[p]) > 0.0
    }

    fn push_face(&mut self, v: [usize; 3]) -> usize {
        let inv_len = inv_normal_len(self.q[v[0]], self.q[v[1]], self.q[v[2]]);
        let id = self.faces.len();
        self.faces.push(Face {
            v,
            inv_len,
            alive: true,
            outside: Vec::new(),
        });
        for e in edges_of(v) {
            self.edges.insert(e, id);
        }
        id
    }

    /// Puts `p` on the outside list of the candidate face it is farthest above, if any.
    fn assign(&mut self, p: usize, candidates: &[usize]) {
        let mut best = None;
        let mut best_d = 0.0;
        for &f in candidates {
            let d = self.dist(f, p);
            if d > best_d {
                best_d = d;
                best = Some(f);
            }
        }
        if let Some(f) = best {
            self.faces[f].outside.push(p);
        }
    }

    /// The point to add from face `f`: farther than `eps` above it; among near-ties (within
    /// `eps` of the maximum) the lowest index, which favours lexicographically extreme points.
    fn farthest(&self, f: usize) -> Option<usize> {
        let face = &self.faces[f];
        let max = face
            .outside
            .iter()
            .map(|&p| self.dist(f, p))
            .fold(f64::NEG_INFINITY, f64::max);
        if max.is_nan() || max <= self.eps {
            return None;
        }
        face.outside
            .iter()
            .copied()
            .filter(|&p| {
                let d = self.dist(f, p);
                d > self.eps && d >= max - self.eps
            })
            .min()
    }

    fn next_candidate(&self, cursor: &mut usize) -> Option<(usize, usize)> {
        // Faces only receive points when they are created, so a face before the cursor that had
        // no candidate never gains one.
        while *cursor < self.faces.len() {
            let f = *cursor;
            if self.faces[f].alive
                && let Some(p) = self.farthest(f)
            {
                return Some((f, p));
            }
            *cursor += 1;
        }
        None
    }

    /// Horizon edges of the visible region, ordered as one simple loop; `Err` carries the raw
    /// horizon edges when they do not form one.
    fn horizon(&self, visible: &BTreeSet<usize>) -> Result<Vec<Edge>, Vec<Edge>> {
        let mut raw = Vec::new();
        for &f in visible {
            for (a, b) in edges_of(self.faces[f].v) {
                match self.edges.get(&(b, a)) {
                    Some(g) if visible.contains(g) => {}
                    _ => raw.push((a, b)),
                }
            }
        }
        let mut next = BTreeMap::new();
        let mut simple = true;
        for &(a, b) in &raw {
            if next.insert(a, b).is_some() {
                simple = false;
            }
        }
        let start = match raw.first() {
            Some(&(a, _)) if simple => a,
            _ => return Err(raw),
        };
        let mut cycle = Vec::with_capacity(raw.len());
        let mut cur = start;
        loop {
            let Some(&nx) = next.get(&cur) else {
                return Err(raw);
            };
            cycle.push((cur, nx));
            cur = nx;
            if cur == start {
                break;
            }
            if cycle.len() > raw.len() {
                return Err(raw);
            }
        }
        if cycle.len() == raw.len() {
            Ok(cycle)
        } else {
            Err(raw)
        }
    }

    /// Defensive repair for a visible region whose horizon is not a simple loop (which exact
    /// visibility on a convex hull rules out): adds neighbours `p` is within `eps` of, then
    /// neighbours touching a pinched horizon vertex. Returns whether the region grew.
    fn grow_visible(&self, visible: &mut BTreeSet<usize>, raw: &[Edge], p: usize) -> bool {
        let across: Vec<usize> = raw
            .iter()
            .filter_map(|&(a, b)| self.edges.get(&(b, a)).copied())
            .filter(|g| !visible.contains(g) && self.faces[*g].alive)
            .collect();
        let mut grew = false;
        for &g in &across {
            if self.dist(g, p) > -self.eps {
                grew |= visible.insert(g);
            }
        }
        if grew {
            return true;
        }
        let mut starts: BTreeMap<usize, usize> = BTreeMap::new();
        for &(a, _) in raw {
            *starts.entry(a).or_insert(0) += 1;
        }
        for &g in &across {
            let touches = self.faces[g]
                .v
                .iter()
                .any(|v| starts.get(v).is_some_and(|&n| n > 1));
            if touches {
                grew |= visible.insert(g);
            }
        }
        grew
    }

    /// Re-assigns every active non-vertex point that lies more than `eps` above a live face.
    /// Returns whether any point was assigned.
    fn sweep(&mut self, active: &[usize]) -> bool {
        let live: Vec<usize> = (0..self.faces.len())
            .filter(|&f| self.faces[f].alive)
            .collect();
        let verts: BTreeSet<usize> = live.iter().flat_map(|&f| self.faces[f].v).collect();
        for &f in &live {
            self.faces[f].outside.clear();
        }
        let mut any = false;
        for &p in active {
            if verts.contains(&p) {
                continue;
            }
            let mut best = None;
            let mut best_d = self.eps;
            for &f in &live {
                let d = self.dist(f, p);
                if d > best_d {
                    best_d = d;
                    best = Some(f);
                }
            }
            if let Some(f) = best {
                self.faces[f].outside.push(p);
                any = true;
            }
        }
        any
    }

    fn add_point(&mut self, start: usize, p: usize) {
        // Faces `p` lies strictly above, connected to the start face. On an exactly convex hull
        // this region is a topological disc.
        let mut visible = BTreeSet::from([start]);
        let mut stack = vec![start];
        while let Some(f) = stack.pop() {
            for (a, b) in edges_of(self.faces[f].v) {
                if let Some(&g) = self.edges.get(&(b, a))
                    && !visible.contains(&g)
                    && self.sees(g, p)
                {
                    visible.insert(g);
                    stack.push(g);
                }
            }
        }

        let mut cycle = None;
        for _ in 0..MAX_HORIZON_REPAIRS {
            match self.horizon(&visible) {
                Ok(c) => {
                    cycle = Some(c);
                    break;
                }
                Err(raw) => {
                    if !self.grow_visible(&mut visible, &raw, p) {
                        break;
                    }
                }
            }
        }
        let Some(cycle) = cycle else {
            // Give up on this point; the refinement pass re-checks containment.
            self.faces[start].outside.retain(|&x| x != p);
            return;
        };

        let mut orphans = Vec::new();
        for &f in &visible {
            let face = &mut self.faces[f];
            face.alive = false;
            orphans.append(&mut face.outside);
            let v = face.v;
            for e in edges_of(v) {
                self.edges.remove(&e);
            }
        }
        let first_new = self.faces.len();
        for &(a, b) in &cycle {
            self.push_face([a, b, p]);
        }
        let new_ids: Vec<usize> = (first_new..self.faces.len()).collect();
        for o in orphans {
            if o != p {
                self.assign(o, &new_ids);
            }
        }
    }
}

/// Picks four affinely independent points, or reports the degeneracy.
fn initial_simplex(
    q: &[[f64; 3]],
    active: &[usize],
    eps: f64,
) -> Result<[usize; 4], DegenerateKind> {
    let Some(&first) = active.first() else {
        return Err(DegenerateKind::Coincident);
    };
    let mut ext = [first; 6];
    for &i in active {
        for k in 0..3 {
            if q[i][k] < q[ext[2 * k]][k] {
                ext[2 * k] = i;
            }
            if q[i][k] > q[ext[2 * k + 1]][k] {
                ext[2 * k + 1] = i;
            }
        }
    }
    let (mut i0, mut i1, mut best) = (first, first, -1.0);
    for (a, &ea) in ext.iter().enumerate() {
        for &eb in &ext[a + 1..] {
            let d = norm(sub(q[ea], q[eb]));
            if d > best {
                (i0, i1, best) = (ea, eb, d);
            }
        }
    }
    if best <= eps {
        return Err(DegenerateKind::Coincident);
    }

    let dir = scale(sub(q[i1], q[i0]), 1.0 / best);
    let (mut i2, mut best) = (first, -1.0);
    for &i in active {
        let d = norm(cross(sub(q[i], q[i0]), dir));
        if d > best {
            (i2, best) = (i, d);
        }
    }
    if best <= eps {
        return Err(DegenerateKind::Collinear);
    }

    let inv_len = inv_normal_len(q[i0], q[i1], q[i2]);
    let (mut i3, mut best) = (first, -1.0);
    for &i in active {
        let d = face_dist(q, [i0, i1, i2], inv_len, i).abs();
        if d > best {
            (i3, best) = (i, d);
        }
    }
    if best <= eps {
        return Err(DegenerateKind::Coplanar);
    }
    Ok([i0, i1, i2, i3])
}

/// Quickhull over the `active` subset of the normalised points; returns live faces.
fn build(q: &[[f64; 3]], active: &[usize], eps: f64) -> Result<Vec<[usize; 3]>, DegenerateKind> {
    let simplex = initial_simplex(q, active, eps)?;
    let mut b = Builder {
        q,
        eps,
        faces: Vec::new(),
        edges: BTreeMap::new(),
    };
    let [i0, i1, i2, i3] = simplex;
    // Orient so that the fourth vertex lies below the first face.
    let (v0, v1, v2, v3) = if orient(q[i0], q[i1], q[i2], q[i3]) > 0.0 {
        (i0, i2, i1, i3)
    } else {
        (i0, i1, i2, i3)
    };
    for v in [[v0, v1, v2], [v0, v3, v1], [v0, v2, v3], [v1, v3, v2]] {
        b.push_face(v);
    }
    let initial = [0, 1, 2, 3];
    for &i in active {
        if !simplex.contains(&i) {
            b.assign(i, &initial);
        }
    }

    let mut cursor = 0;
    let mut budget = 4 * active.len() + 64;
    while budget > 0 {
        if let Some((f, p)) = b.next_candidate(&mut cursor) {
            budget -= 1;
            b.add_point(f, p);
            continue;
        }
        // A point is only re-examined when its face is replaced, so one sitting within `eps`
        // of its face can end up farther than `eps` above a face created later. Sweep every
        // remaining point against the final faces and continue if any is still outside.
        if !b.sweep(active) {
            break;
        }
        cursor = 0;
    }
    Ok(b.faces.iter().filter(|f| f.alive).map(|f| f.v).collect())
}

fn vertex_set(faces: &[[usize; 3]]) -> BTreeSet<usize> {
    faces.iter().flatten().copied().collect()
}

/// Hull vertices that are not extreme: their incident faces span fewer than three distinct
/// facet planes, so they lie (within `eps`) on a facet or on an edge between two facets.
fn redundant_vertices(q: &[[f64; 3]], faces: &[[usize; 3]], eps: f64) -> BTreeSet<usize> {
    let inv_lens: Vec<f64> = faces
        .iter()
        .map(|f| inv_normal_len(q[f[0]], q[f[1]], q[f[2]]))
        .collect();
    let mut owner = BTreeMap::new();
    for (i, f) in faces.iter().enumerate() {
        for e in edges_of(*f) {
            owner.insert(e, i);
        }
    }
    // Flood facets from a seed triangle: a neighbour joins when all its corners lie within
    // `eps` of the seed plane.
    let mut group = vec![usize::MAX; faces.len()];
    let mut groups = 0;
    for seed in 0..faces.len() {
        if group[seed] != usize::MAX {
            continue;
        }
        group[seed] = groups;
        let mut stack = vec![seed];
        while let Some(f) = stack.pop() {
            for (a, b) in edges_of(faces[f]) {
                let Some(&g) = owner.get(&(b, a)) else {
                    continue;
                };
                if group[g] == usize::MAX
                    && faces[g]
                        .iter()
                        .all(|&v| face_dist(q, faces[seed], inv_lens[seed], v).abs() <= eps)
                {
                    group[g] = groups;
                    stack.push(g);
                }
            }
        }
        groups += 1;
    }
    let mut incident: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for (f, g) in faces.iter().zip(&group) {
        for &v in f {
            incident.entry(v).or_default().insert(*g);
        }
    }
    incident
        .into_iter()
        .filter(|(_, g)| g.len() < 3)
        .map(|(v, _)| v)
        .collect()
}

/// Non-vertex points lying farther than `eps` outside some face.
fn outliers(q: &[[f64; 3]], faces: &[[usize; 3]], eps: f64, verts: &BTreeSet<usize>) -> Vec<usize> {
    let inv_lens: Vec<f64> = faces
        .iter()
        .map(|f| inv_normal_len(q[f[0]], q[f[1]], q[f[2]]))
        .collect();
    (0..q.len())
        .filter(|i| !verts.contains(i))
        .filter(|&i| {
            faces
                .iter()
                .zip(&inv_lens)
                .any(|(f, &inv)| face_dist(q, *f, inv, i) > eps)
        })
        .collect()
}

fn canonical_face(f: [u32; 3]) -> [u32; 3] {
    if f[1] < f[0] && f[1] < f[2] {
        [f[1], f[2], f[0]]
    } else if f[2] < f[0] && f[2] < f[1] {
        [f[2], f[0], f[1]]
    } else {
        f
    }
}

fn assemble(points: &[[f64; 3]], faces: &[[usize; 3]]) -> Hull {
    let verts = vertex_set(faces);
    let mut remap = vec![u32::MAX; points.len()];
    let mut vertices = Vec::with_capacity(verts.len());
    for (k, &i) in verts.iter().enumerate() {
        remap[i] = u32::try_from(k).unwrap_or(u32::MAX);
        vertices.push(points[i]);
    }
    let mut out: Vec<[u32; 3]> = faces
        .iter()
        .map(|f| canonical_face([remap[f[0]], remap[f[1]], remap[f[2]]]))
        .collect();
    out.sort_unstable();
    Hull {
        vertices,
        faces: out,
    }
}

/// Builds the convex hull of `points`.
///
/// See the [module documentation](self) for the tolerance and the output contract.
///
/// # Errors
///
/// * [`HullError::TooFewPoints`] for fewer than four points;
/// * [`HullError::NonFinite`] with the first index holding a NaN or infinite coordinate;
/// * [`HullError::Degenerate`] when the points are coincident, collinear or coplanar within the
///   tolerance.
pub fn convex_hull(points: &[[f64; 3]]) -> Result<Hull, HullError> {
    if points.len() < 4 {
        return Err(HullError::TooFewPoints);
    }
    if let Some(index) = points.iter().position(|p| p.iter().any(|c| !c.is_finite())) {
        return Err(HullError::NonFinite { index });
    }
    // `+ 0.0` maps -0.0 to 0.0 so that equal points sort and deduplicate together.
    let mut uniq: Vec<[f64; 3]> = points.iter().map(|p| p.map(|c| c + 0.0)).collect();
    uniq.sort_by(lex_cmp);
    uniq.dedup();

    let frame = Frame::new(&uniq).ok_or(HullError::Degenerate(DegenerateKind::Coincident))?;
    let q: Vec<[f64; 3]> = uniq.iter().map(|&p| frame.normalise(p)).collect();
    let eps = RELATIVE_EPSILON * frame.diag_n;

    let all: Vec<usize> = (0..q.len()).collect();
    // The first build contains every point (its final sweep guarantees it) but may keep
    // vertices that are merely coplanar or collinear with their neighbours.
    let first = build(&q, &all, eps).map_err(HullError::Degenerate)?;
    let mut faces = first.clone();
    // Refinement: drop such redundant vertices and rebuild. A dropped point that ends up more
    // than `eps` outside the rebuilt hull was within the tolerance band on both sides; it is
    // re-inserted and pinned so that it is never dropped again, which makes the loop converge.
    let mut pinned = BTreeSet::new();
    for _ in 0..MAX_REFINEMENTS {
        let verts = vertex_set(&faces);
        let missing = outliers(&q, &faces, eps, &verts);
        let next: BTreeSet<usize> = if missing.is_empty() {
            let redundant: BTreeSet<usize> = redundant_vertices(&q, &faces, eps)
                .difference(&pinned)
                .copied()
                .collect();
            if redundant.is_empty() {
                break;
            }
            verts.difference(&redundant).copied().collect()
        } else {
            pinned.extend(missing.iter().copied());
            verts.into_iter().chain(missing).collect()
        };
        let active: Vec<usize> = next.into_iter().collect();
        match build(&q, &active, eps) {
            Ok(f) => faces = f,
            Err(_) => break,
        }
    }
    // Containment comes before minimality.
    if !outliers(&q, &faces, eps, &vertex_set(&faces)).is_empty() {
        faces = first;
    }
    Ok(assemble(&uniq, &faces))
}

// ---------------------------------------------------------------------------
// Hull queries
// ---------------------------------------------------------------------------

/// `2^600`: lifts hulls with a subnormal extent into the normal range without rounding.
const TINY_PRESCALE: f64 = f64::from_bits((1023 + 600) << 52);

/// Uniform map from hull coordinates into a local frame centred on the vertex bounding box with
/// largest half-extent one: `local = (pre·v / 2 − centre_half) / half_scale`. Like [`Frame`] it
/// halves before combining, so no intermediate overflows for finite vertices, and it lifts
/// subnormal extents by an exact power of two so that `half_scale` is always normal.
struct QueryFrame {
    /// Exact power-of-two prescale (one unless the extent is subnormal).
    pre: f64,
    /// Half of the (prescaled) bounding-box centre.
    centre_half: [f64; 3],
    /// Half of the largest (prescaled) bounding-box half-extent; normal and finite.
    half_scale: f64,
}

impl QueryFrame {
    fn new(vertices: &[[f64; 3]]) -> QueryFrame {
        let identity = QueryFrame {
            pre: 1.0,
            centre_half: [0.0; 3],
            half_scale: 0.5,
        };
        let Some(first) = vertices.first().copied() else {
            return identity;
        };
        let (mut lo, mut hi) = (first, first);
        for v in vertices {
            for (k, &c) in v.iter().enumerate() {
                lo[k] = lo[k].min(c);
                hi[k] = hi[k].max(c);
            }
        }
        let frame = |pre: f64| {
            let (lo, hi) = (scale(lo, pre), scale(hi, pre));
            let centre_half: [f64; 3] = std::array::from_fn(|k| lo[k] * 0.25 + hi[k] * 0.25);
            let half_scale = (0..3)
                .map(|k| hi[k] * 0.25 - lo[k] * 0.25)
                .fold(0.0_f64, f64::max);
            QueryFrame {
                pre,
                centre_half,
                half_scale,
            }
        };
        let f = frame(1.0);
        if f.half_scale >= f64::MIN_POSITIVE && f.half_scale.is_finite() {
            return f;
        }
        if f.half_scale > 0.0 && f.half_scale.is_finite() {
            // Subnormal extent: the coordinates along the widest axis are below 2^-967, so the
            // lift is exact there. A flat hull far from the origin along a zero-extent axis
            // would overflow; it keeps unit prescale with the smallest normal scale instead.
            let lifted = frame(TINY_PRESCALE);
            if lifted.centre_half.iter().all(|c| c.is_finite()) {
                return lifted;
            }
            return QueryFrame {
                half_scale: f64::MIN_POSITIVE,
                ..f
            };
        }
        // All vertices coincide (or the hull is malformed): map them onto the local origin.
        QueryFrame {
            half_scale: 0.5,
            ..f
        }
    }

    fn to_local(&self, v: [f64; 3]) -> [f64; 3] {
        std::array::from_fn(|k| ((v[k] * self.pre) * 0.5 - self.centre_half[k]) / self.half_scale)
    }

    fn to_world(&self, l: [f64; 3]) -> [f64; 3] {
        std::array::from_fn(|k| (l[k] * self.half_scale + self.centre_half[k]) * 2.0 / self.pre)
    }

    /// Converts a local quantity of the given length dimension (1: length, 2: area,
    /// 3: volume) to input units. One length factor at a time, so the result over- or
    /// underflows only if the true value does.
    fn to_world_measure(&self, x: f64, dimension: u32) -> f64 {
        let unit = 2.0 * self.half_scale;
        (0..dimension).fold(x, |acc, _| acc * unit / self.pre)
    }
}

impl Hull {
    fn query_frame(&self) -> QueryFrame {
        QueryFrame::new(&self.vertices)
    }

    /// Face corners in query-frame coordinates together with the first corner in input
    /// coordinates; faces with out-of-range indices are skipped.
    fn local_triangles<'a>(
        &'a self,
        frame: &'a QueryFrame,
    ) -> impl Iterator<Item = ([[f64; 3]; 3], [f64; 3])> + 'a {
        self.faces.iter().filter_map(move |f| {
            let [a, b, c] = [f[0], f[1], f[2]].map(|i| self.vertices.get(i as usize).copied());
            let (a, b, c) = (a?, b?, c?);
            Some(([a, b, c].map(|v| frame.to_local(v)), a))
        })
    }

    /// Enclosed volume (positive for an outward-oriented closed mesh). Saturates to infinity
    /// when the true volume exceeds the `f64` range.
    pub fn volume(&self) -> f64 {
        let frame = self.query_frame();
        let six: f64 = self
            .local_triangles(&frame)
            .map(|([a, b, c], _)| dot(a, cross(b, c)))
            .sum();
        frame.to_world_measure(six / 6.0, 3)
    }

    /// Total face area. Saturates to infinity when the true area exceeds the `f64` range.
    pub fn surface_area(&self) -> f64 {
        let frame = self.query_frame();
        let area: f64 = self
            .local_triangles(&frame)
            .map(|([a, b, c], _)| 0.5 * norm(cross(sub(b, a), sub(c, a))))
            .sum();
        frame.to_world_measure(area, 2)
    }

    /// Centroid of the enclosed solid. Falls back to the vertex mean when the volume is zero
    /// (and to the origin for an empty hull).
    pub fn centroid(&self) -> [f64; 3] {
        if self.vertices.is_empty() {
            return [0.0; 3];
        }
        let frame = self.query_frame();
        let mut six_vol = 0.0;
        let mut acc = [0.0; 3];
        for ([a, b, c], _) in self.local_triangles(&frame) {
            let w = dot(a, cross(b, c));
            six_vol += w;
            for (k, sum) in acc.iter_mut().enumerate() {
                *sum += w * (a[k] + b[k] + c[k]);
            }
        }
        let local = if six_vol != 0.0 && six_vol.is_finite() {
            // Tetrahedron (origin, a, b, c) has centroid (a + b + c) / 4 in local coordinates.
            scale(acc, 1.0 / (4.0 * six_vol))
        } else {
            let mut sum = [0.0; 3];
            for v in &self.vertices {
                let u = frame.to_local(*v);
                for (k, total) in sum.iter_mut().enumerate() {
                    *total += u[k];
                }
            }
            scale(sum, 1.0 / self.vertices.len() as f64)
        };
        frame.to_world(local)
    }

    /// Whether `p` lies inside the hull or within `tol` outside every face plane.
    ///
    /// Returns `false` for an empty hull, a non-finite `p`, a NaN `tol`, or a face whose normal
    /// cannot be evaluated. Zero-area faces are ignored.
    pub fn contains(&self, p: [f64; 3], tol: f64) -> bool {
        if self.faces.is_empty() || tol.is_nan() || p.iter().any(|c| !c.is_finite()) {
            return false;
        }
        let frame = self.query_frame();
        let lp = frame.to_local(p);
        let local_ok = lp.iter().all(|c| c.is_finite());
        self.local_triangles(&frame).all(|([a, b, c], world_a)| {
            let n = cross(sub(b, a), sub(c, a));
            let len = norm(n);
            if len == 0.0 {
                return true;
            }
            if !len.is_finite() {
                return false;
            }
            if local_ok {
                frame.to_world_measure(dot(n, sub(lp, a)) / len, 1) <= tol
            } else {
                // `p` is too far from the hull for the local frame: measure in input units,
                // quartered so that the differences cannot overflow.
                let u = scale(n, 1.0 / len);
                let d4: f64 = (0..3)
                    .map(|k| u[k] * (p[k] * 0.25 - world_a[k] * 0.25))
                    .sum();
                d4 <= tol * 0.25
            }
        })
    }

    /// `V − E + F`, with `E` the number of distinct undirected edges. Two for a closed
    /// genus-zero surface such as any convex hull.
    pub fn euler_characteristic(&self) -> i64 {
        let mut edges = BTreeSet::new();
        for f in &self.faces {
            for (a, b) in [(f[0], f[1]), (f[1], f[2]), (f[2], f[0])] {
                edges.insert((a.min(b), a.max(b)));
            }
        }
        let count = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        count(self.vertices.len()) - count(edges.len()) + count(self.faces.len())
    }
}
