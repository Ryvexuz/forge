//! Polygon CSG on binary space partitioning trees, with coplanar-face handling.
//!
//! Each operand becomes a BSP tree of convex polygons. Clipping one tree against the other removes
//! the parts of each boundary that lie inside (or, for coplanar faces, duplicated on) the other
//! solid; coplanar faces are routed by orientation so flush faces merge cleanly. The polygon soup
//! is then welded (1e-6 mm), T-junctions are split so every edge is shared by exactly two faces,
//! and convex polygons are triangulated into a closed `mesh_kernel` half-edge mesh.
//!
//! All trees live in arenas and every traversal uses an explicit stack, so deep trees cannot
//! overflow the thread stack. Iteration order is fixed, so results are deterministic.
//!
//! Localized CSG ([`boolean_localized`], implemented in `kernel::localize`) partitions both
//! operands by their padded overlap and only cuts the triangles near the other surface; its
//! coplanar path, `boolean_local`, clips just those triangles against trees of the full
//! operands and passes the kept far triangles through verbatim. [`CsgStats`] reports the
//! partition; [`last_stats`] returns the stats of this thread's last triangle boolean.

use mesh_kernel::halfedge::Mesh;
use mesh_kernel::vec3::Vec3;

pub use super::localize::{CsgPath, CsgStats, boolean_full, boolean_localized, last_stats};
use super::mesh::BoolKind;
use crate::error::{ErrorCode, ModelError};

/// Plane-side classification tolerance (mm).
const EPS: f64 = 1e-7;
/// Vertex weld / T-junction tolerance (mm); equals the faceted B-rep incidence tolerance.
const WELD: f64 = 1e-6;
/// Polygons (and centroid-fan triangles) at or below this area (mm^2) are dropped.
const DEGENERATE_AREA: f64 = 1e-12;
/// Safety cap on polygon count during clipping.
const MAX_POLYGONS: usize = 2_000_000;

type P = [f64; 3];

fn sub(a: P, b: P) -> P {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn add(a: P, b: P) -> P {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
fn scale(a: P, s: f64) -> P {
    [a[0] * s, a[1] * s, a[2] * s]
}
fn dot(a: P, b: P) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross(a: P, b: P) -> P {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
fn norm(a: P) -> f64 {
    dot(a, a).sqrt()
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Plane {
    n: P,
    w: f64,
}

impl Plane {
    fn from_points(a: P, b: P, c: P) -> Option<Self> {
        let n = cross(sub(b, a), sub(c, a));
        let l = norm(n);
        if !l.is_finite() || l <= 1e-12 {
            return None;
        }
        let n = scale(n, 1.0 / l);
        Some(Self { n, w: dot(n, a) })
    }

    fn flipped(self) -> Self {
        Self {
            n: scale(self.n, -1.0),
            w: -self.w,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Poly {
    v: Vec<P>,
    plane: Plane,
    /// Index of the source triangle in its operand (carried through splits).
    src: usize,
}

impl Poly {
    fn flip(&mut self) {
        self.v.reverse();
        self.plane = self.plane.flipped();
    }
}

const COPLANAR: u8 = 0;
const FRONT: u8 = 1;
const BACK: u8 = 2;

/// Splits `poly` by `plane` into the four output lists.
fn split(
    plane: Plane,
    poly: Poly,
    co_front: &mut Vec<Poly>,
    co_back: &mut Vec<Poly>,
    front: &mut Vec<Poly>,
    back: &mut Vec<Poly>,
) {
    let mut kind = 0u8;
    let types: Vec<u8> = poly
        .v
        .iter()
        .map(|p| {
            let t = dot(plane.n, *p) - plane.w;
            let k = if t < -EPS {
                BACK
            } else if t > EPS {
                FRONT
            } else {
                COPLANAR
            };
            kind |= k;
            k
        })
        .collect();
    match kind {
        COPLANAR => {
            if dot(plane.n, poly.plane.n) > 0.0 {
                co_front.push(poly);
            } else {
                co_back.push(poly);
            }
        }
        FRONT => front.push(poly),
        BACK => back.push(poly),
        _ => {
            let n = poly.v.len();
            let mut f = Vec::with_capacity(n + 1);
            let mut b = Vec::with_capacity(n + 1);
            for i in 0..n {
                let j = (i + 1) % n;
                let (ti, tj) = (types[i], types[j]);
                let (vi, vj) = (poly.v[i], poly.v[j]);
                if ti != BACK {
                    f.push(vi);
                }
                if ti != FRONT {
                    b.push(vi);
                }
                if (ti | tj) == (FRONT | BACK) {
                    let d = sub(vj, vi);
                    let t = (plane.w - dot(plane.n, vi)) / dot(plane.n, d);
                    let p = add(vi, scale(d, t));
                    f.push(p);
                    b.push(p);
                }
            }
            if f.len() >= 3 {
                front.push(Poly {
                    v: f,
                    plane: poly.plane,
                    src: poly.src,
                });
            }
            if b.len() >= 3 {
                back.push(Poly {
                    v: b,
                    plane: poly.plane,
                    src: poly.src,
                });
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct Node {
    plane: Option<Plane>,
    front: Option<usize>,
    back: Option<usize>,
    polys: Vec<Poly>,
}

/// Arena-backed BSP tree; node 0 is the root.
#[derive(Debug, Clone)]
struct Tree {
    nodes: Vec<Node>,
}

impl Tree {
    fn new(polys: Vec<Poly>) -> Result<Self, ModelError> {
        let mut t = Self {
            nodes: vec![Node::default()],
        };
        t.build(0, polys)?;
        Ok(t)
    }

    fn build(&mut self, root: usize, polys: Vec<Poly>) -> Result<(), ModelError> {
        let mut stack = vec![(root, polys)];
        while let Some((idx, polys)) = stack.pop() {
            if polys.is_empty() {
                continue;
            }
            let plane = *self.nodes[idx].plane.get_or_insert(polys[0].plane);
            let (mut cf, mut cb, mut f, mut b) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            for p in polys {
                split(plane, p, &mut cf, &mut cb, &mut f, &mut b);
            }
            self.nodes[idx].polys.append(&mut cf);
            self.nodes[idx].polys.append(&mut cb);
            if self.nodes.len() > MAX_POLYGONS {
                return Err(ModelError::new(
                    ErrorCode::KernelError,
                    "boolean is too complex for the faceted backend",
                ));
            }
            if !f.is_empty() {
                let child = self.child(idx, true);
                stack.push((child, f));
            }
            if !b.is_empty() {
                let child = self.child(idx, false);
                stack.push((child, b));
            }
        }
        Ok(())
    }

    fn child(&mut self, idx: usize, front: bool) -> usize {
        let slot = if front {
            self.nodes[idx].front
        } else {
            self.nodes[idx].back
        };
        if let Some(c) = slot {
            return c;
        }
        let c = self.nodes.len();
        self.nodes.push(Node::default());
        if front {
            self.nodes[idx].front = Some(c);
        } else {
            self.nodes[idx].back = Some(c);
        }
        c
    }

    fn invert(&mut self) {
        for n in &mut self.nodes {
            for p in &mut n.polys {
                p.flip();
            }
            n.plane = n.plane.map(Plane::flipped);
            std::mem::swap(&mut n.front, &mut n.back);
        }
    }

    /// Removes the parts of `polys` that are inside this solid.
    fn clip_polygons(&self, polys: Vec<Poly>) -> Vec<Poly> {
        self.clip_view(polys, false, &mut |_| {})
    }

    /// [`Self::clip_polygons`] against this tree, or against its complement when `inverted`
    /// (the tree is read as if [`Self::invert`] had run). `dropped` sees the source index of
    /// every removed fragment.
    fn clip_view(
        &self,
        polys: Vec<Poly>,
        inverted: bool,
        dropped: &mut dyn FnMut(usize),
    ) -> Vec<Poly> {
        let mut out = Vec::new();
        let mut stack = vec![(0usize, polys)];
        while let Some((idx, polys)) = stack.pop() {
            let node = &self.nodes[idx];
            let Some(plane) = node.plane else {
                out.extend(polys);
                continue;
            };
            let (plane, front, back) = if inverted {
                (plane.flipped(), node.back, node.front)
            } else {
                (plane, node.front, node.back)
            };
            let (mut f, mut b) = (Vec::new(), Vec::new());
            let (mut cf, mut cb) = (Vec::new(), Vec::new());
            for p in polys {
                split(plane, p, &mut cf, &mut cb, &mut f, &mut b);
            }
            f.append(&mut cf);
            b.append(&mut cb);
            match front {
                Some(c) => stack.push((c, f)),
                None => out.extend(f),
            }
            match back {
                Some(c) => stack.push((c, b)),
                None => b.iter().for_each(|p| dropped(p.src)),
            }
        }
        out
    }

    /// Clips every polygon in this tree against `other`.
    fn clip_to(&mut self, other: &Tree) {
        for i in 0..self.nodes.len() {
            let polys = std::mem::take(&mut self.nodes[i].polys);
            self.nodes[i].polys = other.clip_polygons(polys);
        }
    }

    fn all_polygons(&self) -> Vec<Poly> {
        self.nodes
            .iter()
            .flat_map(|n| n.polys.iter().cloned())
            .collect()
    }
}

/// Converts a mesh to BSP polygons. Triangles of one coplanar region share the region's plane
/// (area-weighted normal, snapped to the axes when within 1e-12), so long thin triangles do not
/// inject plane noise into the splits.
fn mesh_polys(mesh: &Mesh) -> Vec<Poly> {
    let (v, t) = mesh.to_triangles();
    let pts: Vec<P> = v.iter().map(|p| [p.x, p.y, p.z]).collect();
    let region = super::mesh::planar_regions(mesh);
    let count = region.iter().copied().max().map_or(0, |m| m + 1);
    let mut normal_acc = vec![[0.0; 3]; count];
    for (f, tri) in t.iter().enumerate() {
        let c = cross(sub(pts[tri[1]], pts[tri[0]]), sub(pts[tri[2]], pts[tri[0]]));
        normal_acc[region[f]] = add(normal_acc[region[f]], c);
    }
    let normals: Vec<Option<P>> = normal_acc
        .iter()
        .map(|&n| {
            let l = norm(n);
            if l.is_nan() || l <= 0.0 {
                return None;
            }
            let mut u = scale(n, 1.0 / l);
            for c in &mut u {
                if c.abs() < 1e-12 {
                    *c = 0.0;
                }
            }
            let l = norm(u);
            Some(scale(u, 1.0 / l))
        })
        .collect();
    let mut w_sum = vec![0.0; count];
    let mut w_n = vec![0usize; count];
    for (f, tri) in t.iter().enumerate() {
        if let Some(n) = normals[region[f]] {
            for &i in tri {
                w_sum[region[f]] += dot(n, pts[i]);
                w_n[region[f]] += 1;
            }
        }
    }
    t.iter()
        .enumerate()
        .filter_map(|(f, tri)| {
            let tp = tri.map(|i| pts[i]);
            let own = Plane::from_points(tp[0], tp[1], tp[2])?;
            let r = region[f];
            let plane = match normals[r] {
                Some(n) if w_n[r] > 0 => {
                    let cand = Plane {
                        n,
                        w: w_sum[r] / w_n[r] as f64,
                    };
                    let fits = tp.iter().all(|p| (dot(n, *p) - cand.w).abs() <= EPS * 0.5);
                    if fits && dot(n, own.n) > 0.0 {
                        cand
                    } else {
                        own
                    }
                }
                _ => own,
            };
            Some(Poly {
                v: tp.to_vec(),
                plane,
                src: f,
            })
        })
        .collect()
}

/// BSP boolean of two closed meshes.
pub fn boolean(a: &Mesh, b: &Mesh, kind: BoolKind) -> Result<Mesh, ModelError> {
    let mut ta = Tree::new(mesh_polys(a))?;
    let mut tb = Tree::new(mesh_polys(b))?;
    let polys = match kind {
        BoolKind::Union => {
            ta.clip_to(&tb);
            tb.clip_to(&ta);
            tb.invert();
            tb.clip_to(&ta);
            tb.invert();
            let mut all = ta.all_polygons();
            all.extend(tb.all_polygons());
            all
        }
        BoolKind::Cut => {
            ta.invert();
            ta.clip_to(&tb);
            tb.clip_to(&ta);
            tb.invert();
            tb.clip_to(&ta);
            tb.invert();
            let mut all = ta.all_polygons();
            all.extend(tb.all_polygons());
            for p in &mut all {
                p.flip();
            }
            all
        }
        BoolKind::Intersect => {
            ta.invert();
            tb.clip_to(&ta);
            tb.invert();
            ta.clip_to(&tb);
            tb.clip_to(&ta);
            let mut all = ta.all_polygons();
            all.extend(tb.all_polygons());
            for p in &mut all {
                p.flip();
            }
            all
        }
    };
    if polys.is_empty() {
        return Err(ModelError::new(
            ErrorCode::KernelError,
            format!("{} produced an empty result", kind.name()),
        )
        .with_hint("the operands do not overlap the way this operation needs"));
    }
    polygons_to_mesh(polys, kind.name())
}

/// Localized BSP boolean: only the `active` triangles of each operand are clipped, against BSP
/// trees of the full (unclipped) operands, with [`boolean`]'s keep rules per operation. An
/// active triangle none of whose fragments was removed is emitted as the original triangle
/// (fragments merged back). `fixed` (the kept far triangles, already oriented) pass through
/// verbatim; the call fails closed when a seam would split one of their edges or the result is
/// not a closed manifold, so callers can fall back to the full boolean.
pub(super) fn boolean_local(
    a: &Mesh,
    b: &Mesh,
    kind: BoolKind,
    active: [&[bool]; 2],
    fixed: &[[P; 3]],
) -> Result<Mesh, ModelError> {
    let (pa, pb) = (mesh_polys(a), mesh_polys(b));
    let ta = Tree::new(pa.clone())?;
    let tb = Tree::new(pb.clone())?;
    let pick = |polys: &[Poly], act: &[bool]| -> (Vec<Poly>, Vec<Option<Poly>>) {
        let mut orig = vec![None; act.len()];
        let mut sel = Vec::new();
        for p in polys {
            if act.get(p.src).copied().unwrap_or(false) {
                orig[p.src] = Some(p.clone());
                sel.push(p.clone());
            }
        }
        (sel, orig)
    };
    let (act_a, orig_a) = pick(&pa, active[0]);
    let (act_b, orig_b) = pick(&pb, active[1]);
    let mut drop_a = vec![false; active[0].len()];
    let mut drop_b = vec![false; active[1].len()];
    let flip_all = |mut v: Vec<Poly>| {
        v.iter_mut().for_each(Poly::flip);
        v
    };
    let (out_a, out_b) = {
        let mut da = |s: usize| drop_a[s] = true;
        let mut db = |s: usize| drop_b[s] = true;
        match kind {
            BoolKind::Union => {
                let oa = tb.clip_view(act_a, false, &mut da);
                let ob = ta.clip_view(act_b, false, &mut db);
                let ob = flip_all(ta.clip_view(flip_all(ob), false, &mut db));
                (oa, ob)
            }
            BoolKind::Cut => {
                let oa = flip_all(tb.clip_view(flip_all(act_a), false, &mut da));
                let ob = ta.clip_view(act_b, true, &mut db);
                let ob = ta.clip_view(flip_all(ob), true, &mut db);
                (oa, ob)
            }
            BoolKind::Intersect => {
                let oa = flip_all(tb.clip_view(flip_all(act_a), true, &mut da));
                let ob = ta.clip_view(act_b, true, &mut db);
                let ob = flip_all(ta.clip_view(flip_all(ob), true, &mut db));
                (oa, ob)
            }
        }
    };
    let mut polys = Vec::with_capacity(out_a.len() + out_b.len());
    for (out, orig, dropped) in [(out_a, orig_a, drop_a), (out_b, orig_b, drop_b)] {
        let mut merged = vec![false; dropped.len()];
        for frag in out {
            let s = frag.src;
            match &orig[s] {
                Some(o) if !dropped[s] => {
                    if !merged[s] {
                        merged[s] = true;
                        let mut o = o.clone();
                        if dot(o.plane.n, frag.plane.n) < 0.0 {
                            o.flip();
                        }
                        polys.push(o);
                    }
                }
                _ => polys.push(frag),
            }
        }
    }
    if polys.is_empty() && fixed.is_empty() {
        return Err(ModelError::new(
            ErrorCode::KernelError,
            format!("{} produced an empty result", kind.name()),
        ));
    }
    assemble(fixed, polys, kind.name())
}

/// True when a referenced point at index `>= first_new` lies strictly inside a fixed edge, or
/// when that cannot be certified: points are projected onto the unit edge direction (no squared
/// lengths, which overflow for huge finite coordinates), and a non-finite length or projection,
/// or an edge whose coordinates are too large for [`WELD`] to exceed their rounding, counts as a
/// hit so the caller fails closed.
fn fixed_edge_hit(pts: &[P], first_new: usize, fixed: &[[usize; 3]]) -> bool {
    let mut new: Vec<usize> = (first_new..pts.len()).collect();
    if new.is_empty() {
        return false;
    }
    new.sort_by(|&a, &b| pts[a][0].total_cmp(&pts[b][0]).then(a.cmp(&b)));
    let xs: Vec<f64> = new.iter().map(|&i| pts[i][0]).collect();
    for t in fixed {
        for k in 0..3 {
            let (a, b) = (pts[t[k]], pts[t[(k + 1) % 3]]);
            let mag = a.iter().chain(&b).fold(0.0_f64, |m, c| m.max(c.abs()));
            if mag * 64.0 * f64::EPSILON > WELD || mag.is_nan() {
                return true;
            }
            let d = sub(b, a);
            let len = norm(d);
            if !len.is_finite() {
                return true;
            }
            if len <= WELD {
                continue;
            }
            let u = scale(d, 1.0 / len);
            let (lo, hi) = (a[0].min(b[0]) - WELD, a[0].max(b[0]) + WELD);
            let start = xs.partition_point(|&x| x < lo);
            for &v in &new[start..] {
                if pts[v][0] > hi {
                    break;
                }
                let r = sub(pts[v], a);
                let s = dot(r, u);
                if !s.is_finite() {
                    return true;
                }
                if s <= WELD || len - s <= WELD {
                    continue;
                }
                let off = norm(sub(r, scale(u, s)));
                if off <= WELD || off.is_nan() {
                    return true;
                }
            }
        }
    }
    false
}

/// Spatial-hash vertex welder with tolerance [`WELD`].
struct Welder {
    points: Vec<P>,
    cells: std::collections::HashMap<[i64; 3], Vec<usize>>,
}

impl Welder {
    fn key(p: P) -> [i64; 3] {
        p.map(|c| (c / (WELD * 4.0)).floor() as i64)
    }

    /// Adds `p` as a new point without searching for a near duplicate.
    fn push(&mut self, p: P) -> usize {
        let i = self.points.len();
        self.points.push(p);
        self.cells.entry(Self::key(p)).or_default().push(i);
        i
    }

    fn id(&mut self, p: P) -> usize {
        let k = Self::key(p);
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(ids) = self.cells.get(&[k[0] + dx, k[1] + dy, k[2] + dz]) {
                        for &i in ids {
                            if norm(sub(self.points[i], p)) <= WELD {
                                return i;
                            }
                        }
                    }
                }
            }
        }
        let i = self.points.len();
        self.points.push(p);
        self.cells.entry(k).or_default().push(i);
        i
    }
}

/// Splits a repaired loop at repeated vertices into simple loops, dropping pieces with fewer
/// than three vertices. A loop repeats a vertex when one of its own vertices lies within
/// [`WELD`] of one of its edges (a sliver thinner than the weld tolerance): T-junction repair
/// inserts it into that edge, and the two-vertex pieces it leaves are the collapsed sliver. The
/// neighbours carry the inserted vertex too, so dropping the pieces keeps the surface closed.
fn simple_loops(ids: Vec<usize>) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    let mut stack: Vec<usize> = Vec::with_capacity(ids.len());
    for v in ids {
        if let Some(j) = stack.iter().position(|&u| u == v) {
            let piece = stack.split_off(j + 1);
            if piece.len() >= 2 {
                let mut sub = Vec::with_capacity(piece.len() + 1);
                sub.push(v);
                sub.extend(piece);
                out.push(sub);
            }
        } else {
            stack.push(v);
        }
    }
    out.push(stack);
    out.retain(|l| l.len() >= 3);
    out
}

fn polygons_to_mesh(polys: Vec<Poly>, op: &str) -> Result<Mesh, ModelError> {
    assemble(&[], polys, op)
}

/// Welds `polys` (plus the `fixed` triangles), repairs T-junctions, triangulates and builds the
/// closed mesh. `fixed` triangles are emitted verbatim (exact vertices, same winding) ahead of
/// the polygon triangles; the call fails when a polygon vertex would land inside a fixed edge.
fn assemble(fixed: &[[P; 3]], polys: Vec<Poly>, op: &str) -> Result<Mesh, ModelError> {
    let mut w = Welder {
        points: Vec::new(),
        cells: std::collections::HashMap::new(),
    };
    let mut exact: std::collections::HashMap<[u64; 3], usize> = std::collections::HashMap::new();
    let mut fixed_ids: Vec<[usize; 3]> = Vec::with_capacity(fixed.len());
    for t in fixed {
        fixed_ids.push(t.map(|p| {
            let p = p.map(|c| if c == 0.0 { 0.0 } else { c });
            *exact
                .entry(p.map(f64::to_bits))
                .or_insert_with(|| w.push(p))
        }));
    }
    let fixed_points = w.points.len();
    // Weld and drop repeated consecutive vertices.
    let mut loops: Vec<(Vec<usize>, Plane)> = Vec::with_capacity(polys.len());
    for p in &polys {
        let mut ids: Vec<usize> = Vec::with_capacity(p.v.len());
        for &v in &p.v {
            let id = w.id(v);
            if ids.last() != Some(&id) {
                ids.push(id);
            }
        }
        while ids.len() > 1 && ids.first() == ids.last() {
            ids.pop();
        }
        if ids.len() >= 3 {
            loops.push((ids, p.plane));
        }
    }
    let pts = w.points;
    // T-junction repair: insert welded vertices lying inside polygon edges.
    let mut order: Vec<usize> = (0..pts.len()).collect();
    order.sort_by(|&a, &b| pts[a][0].total_cmp(&pts[b][0]).then(a.cmp(&b)));
    let xs: Vec<f64> = order.iter().map(|&i| pts[i][0]).collect();
    let mut repaired: Vec<(Vec<usize>, Plane)> = Vec::with_capacity(loops.len());
    for (ids, plane) in loops {
        let n = ids.len();
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let (ia, ib) = (ids[i], ids[(i + 1) % n]);
            out.push(ia);
            let (a, b) = (pts[ia], pts[ib]);
            let d = sub(b, a);
            let len = norm(d);
            if len <= WELD {
                continue;
            }
            let (lo, hi) = (a[0].min(b[0]) - WELD, a[0].max(b[0]) + WELD);
            let start = xs.partition_point(|&x| x < lo);
            let mut on_edge: Vec<(f64, usize)> = Vec::new();
            for k in start..order.len() {
                if xs[k] > hi {
                    break;
                }
                let v = order[k];
                if v == ia || v == ib {
                    continue;
                }
                let r = sub(pts[v], a);
                let t = dot(r, d) / (len * len);
                if t * len <= WELD || (1.0 - t) * len <= WELD {
                    continue;
                }
                let off = norm(sub(r, scale(d, t)));
                if off <= WELD {
                    on_edge.push((t, v));
                }
            }
            on_edge.sort_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
            out.extend(on_edge.into_iter().map(|(_, v)| v));
        }
        for sub in simple_loops(out) {
            repaired.push((sub, plane));
        }
    }
    if !fixed_ids.is_empty() && fixed_edge_hit(&pts, fixed_points, &fixed_ids) {
        return Err(ModelError::new(
            ErrorCode::KernelError,
            format!("{op}: localized seam would split a preserved edge"),
        ));
    }
    // Triangulate convex loops: plain fan when every fan triangle is proper, else a centroid fan.
    let mut verts: Vec<P> = pts;
    let mut tris: Vec<[usize; 3]> = fixed_ids;
    for (ids, plane) in repaired {
        let n = ids.len();
        let area = |a: usize, b: usize, c: usize, verts: &[P]| {
            dot(
                cross(sub(verts[b], verts[a]), sub(verts[c], verts[a])),
                plane.n,
            ) * 0.5
        };
        // Zero-area slivers: their edges are already carried by neighbours after T-junction repair.
        let total: f64 = (1..n - 1)
            .map(|i| area(ids[0], ids[i], ids[i + 1], &verts))
            .sum();
        if total <= DEGENERATE_AREA {
            continue;
        }
        let fan_ok = (1..n - 1).all(|i| area(ids[0], ids[i], ids[i + 1], &verts) > WELD * WELD);
        if fan_ok {
            for i in 1..n - 1 {
                tris.push([ids[0], ids[i], ids[i + 1]]);
            }
        } else {
            let mut c = [0.0; 3];
            for &i in &ids {
                c = add(c, verts[i]);
            }
            let c = scale(c, 1.0 / n as f64);
            let ci = verts.len();
            verts.push(c);
            for i in 0..n {
                let (a, b) = (ids[i], ids[(i + 1) % n]);
                if area(ci, a, b, &verts) > DEGENERATE_AREA {
                    tris.push([ci, a, b]);
                }
            }
        }
    }
    // Drop unreferenced vertices to keep the mesh compact and deterministic.
    let mut remap = vec![usize::MAX; verts.len()];
    let mut compact: Vec<Vec3> = Vec::new();
    for t in &mut tris {
        for i in t.iter_mut() {
            if remap[*i] == usize::MAX {
                remap[*i] = compact.len();
                let p = verts[*i];
                compact.push(Vec3::new(p[0], p[1], p[2]));
            }
            *i = remap[*i];
        }
    }
    let mesh = Mesh::from_triangles(compact, &tris).map_err(|e| {
        ModelError::new(
            ErrorCode::KernelError,
            format!("{op}: result mesh rejected: {e}"),
        )
    })?;
    if !mesh.is_watertight() {
        return Err(ModelError::new(
            ErrorCode::KernelError,
            format!("{op}: result is not a closed manifold solid"),
        )
        .with_hint("operands that touch only along an edge or at a point give non-manifold results; overlap them"));
    }
    Ok(mesh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::mesh::{box_mesh, cylinder_mesh, stats};

    fn vol(m: &Mesh) -> f64 {
        stats(m).volume_mm3
    }

    #[test]
    fn sliver_loops_split_at_repeated_vertices() {
        // [a, b, c, b]: b was inserted into its own edge c -> a, the sliver collapses.
        assert!(simple_loops(vec![0, 1, 2, 1]).is_empty());
        // A quad whose vertex 3 also lands on edge 1 -> 2: a triangle survives.
        assert_eq!(simple_loops(vec![0, 1, 3, 2, 3]), vec![vec![0, 1, 3]]);
        assert_eq!(simple_loops(vec![4, 5, 6]), vec![vec![4, 5, 6]]);
    }

    #[test]
    fn fixed_edge_hit_detects_seam_points_and_fails_closed_on_huge_edges() {
        // A fixed edge along x, a new point at its middle and another off it.
        let pts = [
            [0.0; 3],
            [10.0, 0.0, 0.0],
            [0.0, 10.0, 0.0],
            [5.0, 0.0, 0.0],
        ];
        assert!(fixed_edge_hit(&pts, 3, &[[0, 1, 2]]));
        let off = [
            [0.0; 3],
            [10.0, 0.0, 0.0],
            [0.0, 10.0, 0.0],
            [5.0, 1e-3, 0.0],
        ];
        assert!(!fixed_edge_hit(&off, 3, &[[0, 1, 2]]));
        let end = [
            [0.0; 3],
            [10.0, 0.0, 0.0],
            [0.0, 10.0, 0.0],
            [10.0, 0.0, 0.0],
        ];
        assert!(
            !fixed_edge_hit(&end, 3, &[[0, 1, 2]]),
            "endpoints are not inside"
        );
        // At 1e200 the squared length overflows; the guard must still report the hit.
        let huge = [
            [0.0; 3],
            [1e200, 0.0, 0.0],
            [0.0, 1e200, 0.0],
            [5e199, 0.0, 0.0],
        ];
        assert!(fixed_edge_hit(&huge, 3, &[[0, 1, 2]]));
        let inf = [
            [0.0; 3],
            [1.7e308, 0.0, 0.0],
            [-1.7e308, 1.0, 0.0],
            [1.0, 1.0, 1.0],
        ];
        assert!(fixed_edge_hit(&inf, 3, &[[0, 1, 2]]));
    }

    #[test]
    fn assemble_refuses_a_seam_point_on_a_fixed_edge() {
        // Fixed triangle (0,0,0) (10,0,0) (0,10,0); the polygon below it puts a vertex at
        // (5, 0, 0), strictly inside the fixed edge, so the localized result must fail closed.
        let fixed = [[[0.0; 3], [10.0, 0.0, 0.0], [0.0, 10.0, 0.0]]];
        let plane = Plane::from_points([0.0; 3], [5.0, 0.0, 0.0], [5.0, -5.0, 0.0]).unwrap();
        let poly = Poly {
            v: vec![[0.0; 3], [5.0, -5.0, 0.0], [5.0, 0.0, 0.0]],
            plane,
            src: 0,
        };
        let e = assemble(&fixed, vec![poly], "union").unwrap_err();
        assert!(e.message.contains("would split a preserved edge"), "{e}");
    }

    #[test]
    fn flush_boxes_union_cut_intersect() {
        let a = box_mesh([0.0; 3], [10.0, 10.0, 10.0]).unwrap();
        let b = box_mesh([5.0, 0.0, 0.0], [10.0, 10.0, 10.0]).unwrap();
        let u = boolean(&a, &b, BoolKind::Union).unwrap();
        assert!(u.is_watertight());
        assert!((vol(&u) - 1500.0).abs() < 1e-6);
        let c = boolean(&a, &b, BoolKind::Cut).unwrap();
        assert!((vol(&c) - 500.0).abs() < 1e-6);
        let i = boolean(&a, &b, BoolKind::Intersect).unwrap();
        assert!((vol(&i) - 500.0).abs() < 1e-6);
    }

    #[test]
    fn stacked_boxes_merge_through_shared_face() {
        let a = box_mesh([0.0; 3], [80.0, 50.0, 8.0]).unwrap();
        let b = box_mesh([0.0, 0.0, 8.0], [80.0, 8.0, 30.0]).unwrap();
        let u = boolean(&a, &b, BoolKind::Union).unwrap();
        assert!(u.is_watertight());
        assert!((vol(&u) - (80.0 * 50.0 * 8.0 + 80.0 * 8.0 * 30.0)).abs() < 1e-6);
    }

    #[test]
    fn through_hole_and_boss() {
        let plate = box_mesh([0.0; 3], [40.0, 30.0, 5.0]).unwrap();
        let tool = cylinder_mesh([20.0, 15.0, -1.0], 4.0, 7.0).unwrap();
        let cut = boolean(&plate, &tool, BoolKind::Cut).unwrap();
        assert!(cut.is_watertight());
        let tv = vol(&cylinder_mesh([20.0, 15.0, 0.0], 4.0, 5.0).unwrap());
        assert!((vol(&cut) - (6000.0 - tv)).abs() < 1e-6);
        let boss = cylinder_mesh([10.0, 10.0, 5.0], 3.0, 4.0).unwrap();
        let u = boolean(&cut, &boss, BoolKind::Union).unwrap();
        assert!(u.is_watertight());
        assert!(vol(&u) > vol(&cut));
    }
}
