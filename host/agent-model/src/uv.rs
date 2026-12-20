//! Deterministic LSCM UV unwrap, automatic chart segmentation, chart packing, UV quality metrics
//! and the OBJ (`v`/`vt`/`f v/vt`) writer.
//!
//! Written from the published mathematics only (least squares conformal maps: minimise the
//! discrete Cauchy-Riemann residual of a piecewise-linear map, with two pinned vertices; seam
//! cutting via a dual spanning tree whose non-tree edges are pruned of dangling branches).
//!
//! Pipeline per part (parts in the given order, triangles in index order):
//!
//! 1. **Validate**: non-empty, finite, in-range, non-degenerate triangles (fails closed).
//! 2. **Seams**: an edge is cut when it is a boundary, non-manifold (three or more triangles),
//!    walked the same way by both triangles (inconsistent winding) or sharper than
//!    `seam_angle_deg` (dihedral angle between face normals).
//! 3. **Charts**: grown breadth-first from the largest unassigned triangle (index tie-break)
//!    across uncut edges while each triangle's normal stays within [`CHART_CONE_DEG`] of the
//!    seed normal. The cone makes closed smooth surfaces (spheres, cylinders) split into patches
//!    that all project onto their seed plane with positive orientation. Vertices are split per
//!    triangle fan, so pinched or non-manifold vertices never join two sheets.
//! 4. **Disk cut**: a breadth-first dual spanning tree is built; non-tree edges are cut and
//!    dangling cuts are pruned back, leaving exactly the seams that connect extra boundary loops
//!    (annuli) or open a closed chart (one kept edge), so every chart is a topological disk
//!    (Euler characteristic 1, one boundary loop). This is checked and fails closed otherwise.
//! 5. **LSCM**: per-triangle isometric frames; two boundary pins on the farthest pair (lowest
//!    original vertex index, farthest from it, farthest from that; ties to the lowest index) at
//!    `(0, 0)` and `(d, 0)`; the SPD normal equations are solved by Jacobi-preconditioned
//!    conjugate gradients in a fixed summation order. A chart whose solve does not converge,
//!    is non-finite or flips more triangles than the orthographic projection onto its seed plane
//!    uses that projection instead (counted in `fallback_charts`). A chart whose better map
//!    still flips or overlaps itself is re-grown with half the cone (down to
//!    [`MIN_SPLIT_CONE_DEG`]), then halved by size, and the pieces are solved again; single
//!    triangles always map exactly, so every chart ends flip- and overlap-free.
//! 6. **Pack**: charts are scaled to their 3D area (uniform texel density), rotated (never
//!    mirrored) so the principal axis and the longer bounding-box side run along `u`, then shelf
//!    packed by height (then area, then index) into `[0, 1]^2` with `margin` around and between
//!    islands, at the largest common scale found by bisection.

use std::collections::VecDeque;
use std::fmt::Write as _;

use agent_api::JsonValue;
use agent_api::mcp::json_obj;

use crate::diff::num;
use crate::error::{ErrorCode, ModelError};
use crate::prov::{V3, cross, dot, norm, perp, sub, unit};
use crate::session::ModelSession;
use crate::threemf::{DEGENERATE_AREA2_MM2, MeshPart, fmt_coord};

/// Default dihedral angle (degrees) above which an edge becomes a seam.
pub const DEFAULT_SEAM_ANGLE_DEG: f64 = 30.0;
/// Default gutter (UV units) around and between packed islands.
pub const DEFAULT_MARGIN: f64 = 0.01;
/// Margins must stay below this (UV units).
pub const MAX_MARGIN: f64 = 0.25;
/// Largest angle (degrees) between a chart triangle's normal and its seed normal.
pub const CHART_CONE_DEG: f64 = 60.0;
/// Largest mesh accepted (triangles per part and in total).
pub const MAX_TRIANGLES: usize = 400_000;
/// Largest coordinate magnitude accepted (mm).
pub const MAX_COORD_MM: f64 = 1e9;
/// Conjugate-gradient relative residual target.
pub const CG_TOL: f64 = 1e-12;
/// Relative residual still accepted when the iteration cap is reached.
pub const CG_ACCEPT: f64 = 1e-7;
/// Iteration cap of the conjugate-gradient solve (also bounded by `8 * unknowns + 200`).
pub const CG_MAX_ITERS: usize = 50_000;
/// `inspect what=uv detail=full` lists UV coordinates only up to this many per atlas.
pub const MAX_JSON_UVS: usize = 20_000;
/// Charts listed in the JSON report.
pub const MAX_JSON_CHARTS: usize = 64;
/// Overlapping UV triangle pairs counted at most.
pub const MAX_OVERLAP_COUNT: usize = 10_000;

const NONE: usize = usize::MAX;

/// Unwrap settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UvOptions {
    /// Dihedral angle (degrees, `0..=180`) above which an edge is a seam.
    pub seam_angle_deg: f64,
    /// Gutter around and between islands (UV units, `0 <= margin < 0.25`).
    pub margin: f64,
}

impl Default for UvOptions {
    fn default() -> Self {
        Self {
            seam_angle_deg: DEFAULT_SEAM_ANGLE_DEG,
            margin: DEFAULT_MARGIN,
        }
    }
}

impl UvOptions {
    pub fn validate(&self) -> Result<(), ModelError> {
        if !(self.seam_angle_deg.is_finite() && (0.0..=180.0).contains(&self.seam_angle_deg)) {
            return Err(
                ModelError::new(ErrorCode::BadArgument, "seam_angle_deg is out of range")
                    .with_hint("use 0..180 degrees (default 30)"),
            );
        }
        if !(self.margin.is_finite() && self.margin >= 0.0 && self.margin < MAX_MARGIN) {
            return Err(
                ModelError::new(ErrorCode::BadArgument, "margin is out of range")
                    .with_hint("use 0 <= margin < 0.25 UV units (default 0.01)"),
            );
        }
        Ok(())
    }
}

fn mesh_err(msg: impl Into<String>) -> ModelError {
    ModelError::new(ErrorCode::KernelError, msg).with_hint("inspect what=print lists mesh defects")
}

/// `x > 0` (false for NaN).
fn is_positive(x: f64) -> bool {
    x > 0.0
}

fn area2(a: V3, b: V3, c: V3) -> V3 {
    cross(sub(b, a), sub(c, a))
}

/// Checks that `part` is a non-empty, finite mesh of in-range, non-degenerate triangles.
pub fn validate_mesh(part: &MeshPart) -> Result<(), ModelError> {
    let name = &part.name;
    if part.vertices.is_empty() || part.triangles.is_empty() {
        return Err(mesh_err(format!("part `{name}` has an empty mesh")));
    }
    if part.triangles.len() > MAX_TRIANGLES {
        return Err(ModelError::new(
            ErrorCode::Unsupported,
            format!(
                "part `{name}` has {} triangles (UV unwrap limit {MAX_TRIANGLES})",
                part.triangles.len()
            ),
        ));
    }
    if let Some(i) = part
        .vertices
        .iter()
        .position(|v| v.iter().any(|c| !c.is_finite() || c.abs() > MAX_COORD_MM))
    {
        return Err(mesh_err(format!(
            "part `{name}` vertex {i} is non-finite or out of range"
        )));
    }
    let n = part.vertices.len();
    for (i, t) in part.triangles.iter().enumerate() {
        if t.iter().any(|&v| v >= n) {
            return Err(mesh_err(format!(
                "part `{name}` triangle {i} indexes past the {n} vertices"
            )));
        }
        let [a, b, c] = t.map(|v| part.vertices[v]);
        let a2 = norm(area2(a, b, c));
        if t[0] == t[1] || t[1] == t[2] || t[0] == t[2] || a2.is_nan() || a2 <= DEGENERATE_AREA2_MM2
        {
            return Err(mesh_err(format!(
                "part `{name}` triangle {i} is degenerate (zero area)"
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Union-find over triangle corners.

struct Dsu(Vec<usize>);

impl Dsu {
    fn new(n: usize) -> Self {
        Self((0..n).collect())
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.0[x] != x {
            self.0[x] = self.0[self.0[x]];
            x = self.0[x];
        }
        x
    }

    /// Joins two sets; the smaller root wins, so the result is order independent.
    fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra != rb {
            let (lo, hi) = if ra < rb { (ra, rb) } else { (rb, ra) };
            self.0[hi] = lo;
        }
    }

    /// Compact class ids numbered by first appearance in index order.
    fn classes(&mut self) -> (Vec<usize>, usize) {
        let n = self.0.len();
        let mut id = vec![NONE; n];
        let mut out = vec![0; n];
        let mut next = 0;
        for (i, o) in out.iter_mut().enumerate() {
            let r = self.find(i);
            if id[r] == NONE {
                id[r] = next;
                next += 1;
            }
            *o = id[r];
        }
        (out, next)
    }
}

// ---------------------------------------------------------------------------------------------
// Single-chart LSCM.

/// A disk chart: vertex positions and its triangles (outward counter-clockwise).
struct Chart<'a> {
    pos: &'a [V3],
    tris: &'a [[usize; 3]],
}

/// Local isometric frame of a triangle: `p0 = (0, 0)`, `p1 = (x1, 0)`, `p2 = (x2, y2)`, `y2 > 0`.
fn local_frame(a: V3, b: V3, c: V3) -> Option<[[f64; 2]; 3]> {
    let e1 = unit(sub(b, a))?;
    let n = unit(area2(a, b, c))?;
    let e2 = cross(n, e1);
    let x1 = norm(sub(b, a));
    let d = sub(c, a);
    let (x2, y2) = (dot(d, e1), dot(d, e2));
    (y2 > 0.0 && x1 > 0.0 && x2.is_finite() && y2.is_finite()).then_some([
        [0.0, 0.0],
        [x1, 0.0],
        [x2, y2],
    ])
}

fn signed_area_uv(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    0.5 * ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]))
}

/// Deterministic farthest-pair pins among `candidates` (sorted ascending): start at the lowest
/// `order_key` (original vertex index), take the farthest from it, then the farthest from that.
fn pick_pins(
    pos: &[V3],
    candidates: &[usize],
    order_key: &[usize],
) -> Result<(usize, usize), ModelError> {
    let start = *candidates
        .iter()
        .min_by_key(|&&c| (order_key[c], c))
        .ok_or_else(|| mesh_err("UV chart has no boundary to pin"))?;
    let farthest = |from: usize| {
        let mut best = (from, -1.0f64);
        for &c in candidates {
            let d = norm(sub(pos[c], pos[from]));
            if d > best.1 {
                best = (c, d);
            }
        }
        best.0
    };
    let p0 = farthest(start);
    let p1 = farthest(p0);
    Ok((p0, p1))
}

/// Outcome of a conjugate-gradient solve.
struct CgOutcome {
    x: Vec<f64>,
    converged: bool,
}

/// Symmetric 2x2-block sparse matrix: block `(a, b)` is `[[p, q], [-q, p]]`.
struct BlockCsr {
    start: Vec<usize>,
    col: Vec<usize>,
    pq: Vec<[f64; 2]>,
    diag: Vec<f64>,
}

impl BlockCsr {
    fn from_triplets(n: usize, mut t: Vec<(usize, usize, [f64; 2])>) -> Self {
        // Stable: equal keys keep triangle order, so the summation order is fixed.
        t.sort_by_key(|&(a, b, _)| (a, b));
        let mut start = vec![0; n + 1];
        let mut col = Vec::new();
        let mut pq: Vec<[f64; 2]> = Vec::new();
        let mut row_of = Vec::new();
        for (a, b, v) in t {
            if row_of.last() == Some(&a) && col.last() == Some(&b) {
                if let Some(last) = pq.last_mut() {
                    last[0] += v[0];
                    last[1] += v[1];
                }
            } else {
                row_of.push(a);
                col.push(b);
                pq.push(v);
            }
        }
        for &r in &row_of {
            start[r + 1] += 1;
        }
        for i in 0..n {
            start[i + 1] += start[i];
        }
        let mut diag = vec![0.0; n];
        for a in 0..n {
            for k in start[a]..start[a + 1] {
                if col[k] == a {
                    diag[a] = pq[k][0];
                }
            }
        }
        Self {
            start,
            col,
            pq,
            diag,
        }
    }

    fn mul(&self, x: &[f64], y: &mut [f64]) {
        for a in 0..self.diag.len() {
            let (mut yu, mut yv) = (0.0, 0.0);
            for k in self.start[a]..self.start[a + 1] {
                let b = self.col[k];
                let [p, q] = self.pq[k];
                let (xu, xv) = (x[2 * b], x[2 * b + 1]);
                yu += p * xu + q * xv;
                yv += -q * xu + p * xv;
            }
            y[2 * a] = yu;
            y[2 * a + 1] = yv;
        }
    }
}

fn dotv(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Jacobi-preconditioned conjugate gradients from `x0`.
fn pcg(m: &BlockCsr, b: &[f64], x0: Vec<f64>) -> CgOutcome {
    let dim = b.len();
    let mut x = x0;
    let inv: Vec<f64> = m
        .diag
        .iter()
        .flat_map(|&d| {
            let i = if d > 0.0 && d.is_finite() {
                1.0 / d
            } else {
                1.0
            };
            [i, i]
        })
        .collect();
    let bn = dotv(b, b).sqrt();
    if !bn.is_finite() {
        return CgOutcome {
            x,
            converged: false,
        };
    }
    if bn == 0.0 {
        return CgOutcome {
            x: vec![0.0; dim],
            converged: true,
        };
    }
    let mut ax = vec![0.0; dim];
    m.mul(&x, &mut ax);
    let mut r: Vec<f64> = b.iter().zip(&ax).map(|(bi, ai)| bi - ai).collect();
    let mut z: Vec<f64> = r.iter().zip(&inv).map(|(ri, ii)| ri * ii).collect();
    let mut p = z.clone();
    let mut rz = dotv(&r, &z);
    let mut ap = vec![0.0; dim];
    let cap = (8 * dim + 200).min(CG_MAX_ITERS);
    let mut rel = dotv(&r, &r).sqrt() / bn;
    for _ in 0..cap {
        if !rel.is_finite() {
            break;
        }
        if rel <= CG_TOL {
            break;
        }
        m.mul(&p, &mut ap);
        let pap = dotv(&p, &ap);
        if !(pap > 0.0 && pap.is_finite()) {
            break;
        }
        let alpha = rz / pap;
        for i in 0..dim {
            x[i] += alpha * p[i];
            r[i] -= alpha * ap[i];
        }
        for i in 0..dim {
            z[i] = r[i] * inv[i];
        }
        let rz_new = dotv(&r, &z);
        let beta = rz_new / rz;
        rz = rz_new;
        for i in 0..dim {
            p[i] = z[i] + beta * p[i];
        }
        rel = dotv(&r, &r).sqrt() / bn;
    }
    let converged = rel.is_finite() && rel <= CG_ACCEPT && x.iter().all(|v| v.is_finite());
    CgOutcome { x, converged }
}

/// Orthographic projection of the chart onto the plane through `pos[origin]` with normal `n`,
/// `u` along the projection of `pos[toward] - pos[origin]` (or any perpendicular).
fn project(c: &Chart, n: V3, origin: usize, toward: usize) -> Option<Vec<[f64; 2]>> {
    let n = unit(n)?;
    let d = sub(c.pos[toward], c.pos[origin]);
    let e1 = unit(sub(d, crate::prov::scale(n, dot(d, n)))).unwrap_or_else(|| perp(n));
    let e2 = cross(n, e1);
    let o = c.pos[origin];
    Some(
        c.pos
            .iter()
            .map(|&p| {
                let q = sub(p, o);
                [dot(q, e1), dot(q, e2)]
            })
            .collect(),
    )
}

fn flips(c: &Chart, uv: &[[f64; 2]]) -> usize {
    c.tris
        .iter()
        .filter(|t| !is_positive(signed_area_uv(uv[t[0]], uv[t[1]], uv[t[2]])))
        .count()
}

/// LSCM on a disk chart with the two pins; `None` when the solve fails or is non-finite.
fn lscm_solve(c: &Chart, pins: (usize, usize)) -> Result<Option<Vec<[f64; 2]>>, ModelError> {
    let n = c.pos.len();
    let (p0, p1) = pins;
    let d = norm(sub(c.pos[p1], c.pos[p0]));
    if p0 == p1 || !(d > 0.0 && d.is_finite()) {
        return Err(mesh_err("UV chart pins coincide"));
    }
    let mut free = vec![NONE; n];
    let mut nf = 0;
    for (j, f) in free.iter_mut().enumerate() {
        if j != p0 && j != p1 {
            *f = nf;
            nf += 1;
        }
    }
    let pinned = |j: usize| -> [f64; 2] { if j == p1 { [d, 0.0] } else { [0.0, 0.0] } };
    let mut trip: Vec<(usize, usize, [f64; 2])> = Vec::with_capacity(9 * c.tris.len());
    let mut rhs = vec![0.0; 2 * nf];
    for t in c.tris {
        let Some(l) = local_frame(c.pos[t[0]], c.pos[t[1]], c.pos[t[2]]) else {
            return Err(mesh_err("UV chart has a degenerate triangle"));
        };
        let area = 0.5 * l[1][0] * l[2][1];
        let w = 1.0 / (2.0 * area.sqrt());
        // Opposite edge e_k = p_{k+2} - p_{k+1}; row1 = sum a_k u_k - b_k v_k, row2 = sum b_k u_k + a_k v_k.
        let mut ab = [[0.0; 2]; 3];
        for k in 0..3 {
            let (pa, pb) = (l[(k + 1) % 3], l[(k + 2) % 3]);
            ab[k] = [w * (pb[0] - pa[0]), w * (pb[1] - pa[1])];
        }
        for k in 0..3 {
            let fa = free[t[k]];
            if fa == NONE {
                continue;
            }
            for m in 0..3 {
                let [ak, bk] = ab[k];
                let [am, bm] = ab[m];
                let p = ak * am + bk * bm;
                let q = bk * am - ak * bm;
                let fb = free[t[m]];
                if fb == NONE {
                    let [pu, pv] = pinned(t[m]);
                    rhs[2 * fa] -= p * pu + q * pv;
                    rhs[2 * fa + 1] -= -q * pu + p * pv;
                } else {
                    trip.push((fa, fb, [p, q]));
                }
            }
        }
    }
    let m = BlockCsr::from_triplets(nf, trip);
    // Initial guess: projection onto the chart's mean plane, pins aligned with u.
    let mut nsum = [0.0; 3];
    for t in c.tris {
        let a = area2(c.pos[t[0]], c.pos[t[1]], c.pos[t[2]]);
        nsum = [nsum[0] + a[0], nsum[1] + a[1], nsum[2] + a[2]];
    }
    let guess = project(c, nsum, p0, p1);
    let mut x0 = vec![0.0; 2 * nf];
    if let Some(g) = &guess {
        for j in 0..n {
            if free[j] != NONE && g[j].iter().all(|v| v.is_finite()) {
                x0[2 * free[j]] = g[j][0];
                x0[2 * free[j] + 1] = g[j][1];
            }
        }
    }
    let out = pcg(&m, &rhs, x0);
    if !out.converged {
        return Ok(None);
    }
    let uv: Vec<[f64; 2]> = (0..n)
        .map(|j| {
            if free[j] == NONE {
                pinned(j)
            } else {
                [out.x[2 * free[j]], out.x[2 * free[j] + 1]]
            }
        })
        .collect();
    Ok(uv.iter().flatten().all(|v| v.is_finite()).then_some(uv))
}

/// Topology of a chart's triangles glued along the sides in `glue` (pairs of corner sides).
struct Topo {
    /// Vertex class per corner (`3 * tri + k`).
    class: Vec<usize>,
    count: usize,
    /// Boundary vertex classes (sorted, unique).
    boundary: Vec<usize>,
    euler: i64,
    loops: usize,
    /// A vertex class has two outgoing boundary sides (pinched).
    pinched: bool,
}

/// `glue`: `(side_a, side_b)` with sides `3 * tri + k` (edge from corner `k` to `k + 1`), the two
/// triangles walking the edge in opposite directions. `open`: sides left open.
fn topology(nt: usize, glue: &[(usize, usize)], open: &[usize]) -> Topo {
    let mut dsu = Dsu::new(3 * nt);
    for &(s, p) in glue {
        let (t1, k1, t2, k2) = (s / 3, s % 3, p / 3, p % 3);
        dsu.union(3 * t1 + k1, 3 * t2 + (k2 + 1) % 3);
        dsu.union(3 * t1 + (k1 + 1) % 3, 3 * t2 + k2);
    }
    let (class, count) = dsu.classes();
    let mut next = vec![NONE; count];
    let mut pinched = false;
    for &s in open {
        let (t, k) = (s / 3, s % 3);
        let from = class[3 * t + k];
        if next[from] != NONE {
            pinched = true;
        }
        next[from] = class[3 * t + (k + 1) % 3];
    }
    let mut boundary: Vec<usize> = (0..count).filter(|&v| next[v] != NONE).collect();
    boundary.sort_unstable();
    let mut seen = vec![false; count];
    let mut loops = 0;
    for &b in &boundary {
        if seen[b] {
            continue;
        }
        loops += 1;
        let mut v = b;
        while v != NONE && !seen[v] {
            seen[v] = true;
            v = next[v];
        }
    }
    let edges = glue.len() + open.len();
    let euler = count as i64 - edges as i64 + nt as i64;
    Topo {
        class,
        count,
        boundary,
        euler,
        loops,
        pinched,
    }
}

impl Topo {
    fn is_disk(&self) -> bool {
        self.euler == 1 && self.loops == 1 && !self.pinched
    }
}

/// Undirected edge groups of a triangle list: each group lists the sides on one vertex pair.
fn edge_groups(tris: &[[usize; 3]]) -> Vec<Vec<usize>> {
    let mut sides: Vec<(usize, usize, usize)> = Vec::with_capacity(3 * tris.len());
    for (t, tri) in tris.iter().enumerate() {
        for k in 0..3 {
            let (a, b) = (tri[k], tri[(k + 1) % 3]);
            sides.push((a.min(b), a.max(b), 3 * t + k));
        }
    }
    sides.sort_unstable();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut prev = None;
    for (a, b, s) in sides {
        if prev == Some((a, b)) {
            if let Some(g) = groups.last_mut() {
                g.push(s);
            }
        } else {
            groups.push(vec![s]);
            prev = Some((a, b));
        }
    }
    groups
}

/// Two sides walk their shared edge in opposite directions.
fn opposite(tris: &[[usize; 3]], s: usize, p: usize) -> bool {
    let (t1, k1, t2, k2) = (s / 3, s % 3, p / 3, p % 3);
    let (a1, b1) = (tris[t1][k1], tris[t1][(k1 + 1) % 3]);
    let (a2, b2) = (tris[t2][k2], tris[t2][(k2 + 1) % 3]);
    t1 != t2 && a1 == b2 && b1 == a2
}

/// LSCM of one chart given as a standalone mesh. Fails closed unless the mesh is a valid,
/// manifold, consistently oriented topological disk with at least three vertices; the result is
/// one UV per input vertex (pins at `(0, 0)` and `(d, 0)`, no packing or rescaling).
pub fn lscm_chart(vertices: &[V3], triangles: &[[usize; 3]]) -> Result<Vec<[f64; 2]>, ModelError> {
    if vertices.len() < 3 {
        return Err(mesh_err("an LSCM chart needs at least three vertices"));
    }
    validate_mesh(&MeshPart {
        name: "chart".into(),
        vertices: vertices.to_vec(),
        triangles: triangles.to_vec(),
    })?;
    let mut glue = Vec::new();
    let mut open = Vec::new();
    for g in edge_groups(triangles) {
        match g.as_slice() {
            [s] => open.push(*s),
            [s, p] if opposite(triangles, *s, *p) => glue.push((*s, *p)),
            _ => {
                return Err(mesh_err(
                    "LSCM chart is non-manifold or inconsistently oriented",
                ));
            }
        }
    }
    let topo = topology(triangles.len(), &glue, &open);
    if !topo.is_disk() {
        return Err(mesh_err(format!(
            "LSCM chart is not a disk (Euler characteristic {}, {} boundary loops)",
            topo.euler, topo.loops
        )));
    }
    // Every vertex must be used exactly once as a class (no isolated or split vertices).
    let mut first = vec![NONE; topo.count];
    for (corner, &cl) in topo.class.iter().enumerate() {
        let v = triangles[corner / 3][corner % 3];
        if first[cl] == NONE {
            first[cl] = v;
        }
    }
    let mut used = vec![false; vertices.len()];
    for &v in &first {
        used[v] = true;
    }
    if topo.count != vertices.len() || used.iter().any(|u| !u) {
        return Err(mesh_err("LSCM chart has unused or pinched vertices"));
    }
    // Class j is vertex first[j]; map back to input order.
    let pos: Vec<V3> = first.iter().map(|&v| vertices[v]).collect();
    let tris: Vec<[usize; 3]> = (0..triangles.len())
        .map(|t| [0, 1, 2].map(|k| topo.class[3 * t + k]))
        .collect();
    let chart = Chart {
        pos: &pos,
        tris: &tris,
    };
    let pins = pick_pins(&pos, &topo.boundary, &first)?;
    let uv = lscm_solve(&chart, pins)?.ok_or_else(|| {
        ModelError::new(ErrorCode::KernelError, "LSCM solve did not converge")
            .with_hint("remesh the chart with better-shaped triangles")
    })?;
    let mut out = vec![[0.0; 2]; vertices.len()];
    for (j, &v) in first.iter().enumerate() {
        out[v] = uv[j];
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Atlas.

/// One part of an unwrapped atlas.
#[derive(Debug, Clone, PartialEq)]
pub struct UvPart {
    pub name: String,
    pub vertices: Vec<V3>,
    pub triangles: Vec<[usize; 3]>,
    /// UV coordinates (`vt`), one per chart vertex: seam vertices have one per chart side.
    pub uvs: Vec<[f64; 2]>,
    /// Per triangle: indices into `uvs`, corner for corner.
    pub tri_uv: Vec<[usize; 3]>,
    /// Per triangle: index into [`UvAtlas::charts`].
    pub tri_chart: Vec<usize>,
    /// Interior 3D edges cut in UV (sharp, non-manifold, inconsistent, chart border, disk cut).
    pub seam_edges: usize,
    pub area_mm2: f64,
}

/// One packed island.
#[derive(Debug, Clone, PartialEq)]
pub struct UvChart {
    pub part: usize,
    pub triangles: usize,
    pub area_mm2: f64,
    pub uv_area: f64,
    /// `[u0, v0, u1, v1]`.
    pub bbox: [f64; 4],
    /// The LSCM solve was replaced by the seed-plane projection.
    pub fallback: bool,
}

/// Distortion and coverage metrics of an atlas.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct UvMetrics {
    pub total_uv_area: f64,
    pub total_area_mm2: f64,
    /// UV units per mm (uniform across charts).
    pub texel_density: f64,
    /// UV area over the bounding box of all islands.
    pub packing_efficiency: f64,
    pub flipped_triangles: usize,
    pub overlap_count: usize,
    /// Area-weighted mean and max of `sigma1 / sigma2` (1 = conformal).
    pub conformal_mean: f64,
    pub conformal_max: f64,
    /// `sigma1 * sigma2` normalised by the texel density (1 = area preserving).
    pub area_min: f64,
    pub area_max: f64,
    pub area_mean: f64,
    /// Area-weighted RMS stretch `sqrt((sigma1^2 + sigma2^2) / 2)` and the largest `sigma1`.
    pub stretch_l2: f64,
    pub stretch_linf: f64,
}

/// A packed UV atlas over one or more parts.
#[derive(Debug, Clone, PartialEq)]
pub struct UvAtlas {
    pub parts: Vec<UvPart>,
    pub charts: Vec<UvChart>,
    pub metrics: UvMetrics,
    pub options: UvOptions,
}

/// A chart before packing: local UVs (mm, area-normalised, rotated, min corner at the origin).
struct Island {
    part: usize,
    tris: Vec<usize>,
    /// Per chart triangle: class indices.
    local: Vec<[usize; 3]>,
    uv: Vec<[f64; 2]>,
    size: [f64; 2],
    area_mm2: f64,
    fallback: bool,
}

struct PartCut {
    seam_edges: usize,
    area_mm2: f64,
    islands: Vec<Island>,
}

fn unwrap_part(pi: usize, part: &MeshPart, opts: &UvOptions) -> Result<PartCut, ModelError> {
    validate_mesh(part)?;
    let v = &part.vertices;
    let tris = &part.triangles;
    let nt = tris.len();
    let normals: Vec<V3> = tris
        .iter()
        .map(|t| unit(area2(v[t[0]], v[t[1]], v[t[2]])).unwrap_or([0.0, 0.0, 1.0]))
        .collect();
    let areas: Vec<f64> = tris
        .iter()
        .map(|t| 0.5 * norm(area2(v[t[0]], v[t[1]], v[t[2]])))
        .collect();
    let area_mm2: f64 = areas.iter().sum();
    let cos_seam = opts.seam_angle_deg.to_radians().cos();
    let groups = edge_groups(tris);
    // Candidate gluing across manifold, consistently oriented, smooth edges.
    let mut adj = vec![NONE; 3 * nt];
    for g in &groups {
        if let [s, p] = g.as_slice()
            && opposite(tris, *s, *p)
        {
            let c = dot(normals[s / 3], normals[p / 3]).clamp(-1.0, 1.0);
            // `angle <= seam_angle` <=> `cos(angle) >= cos(seam_angle)`; 180 keeps everything.
            if opts.seam_angle_deg >= 180.0 || c >= cos_seam {
                adj[*s] = *p;
                adj[*p] = *s;
            }
        }
    }
    let mut ctx = CutCtx {
        part: pi,
        tris,
        v,
        adj: &adj,
        normals: &normals,
        areas: &areas,
        chart_of: vec![NONE; nt],
        next_id: 0,
        local_of: vec![NONE; nt],
        glued_side: vec![false; 3 * nt],
    };
    let all: Vec<usize> = (0..nt).collect();
    let mut islands = Vec::new();
    for (seed, members) in ctx.grow(&all, CHART_CONE_DEG, None) {
        ctx.solve_chart(seed, members, CHART_CONE_DEG, &mut islands)?;
    }
    let glued_side = ctx.glued_side;
    let seam_edges = groups
        .iter()
        .filter(|g| g.len() >= 2 && !(g.len() == 2 && glued_side[g[0]]))
        .count();
    Ok(PartCut {
        seam_edges,
        area_mm2,
        islands,
    })
}

/// Charts whose map flips or overlaps itself are re-grown with half the cone down to this
/// angle (degrees), then split by size.
pub const MIN_SPLIT_CONE_DEG: f64 = 7.5;

/// Per-part state shared by chart growing and cutting.
struct CutCtx<'a> {
    part: usize,
    tris: &'a [[usize; 3]],
    v: &'a [V3],
    /// Candidate partner side per side (`NONE`: cut).
    adj: &'a [usize],
    normals: &'a [V3],
    areas: &'a [f64],
    /// Triangle -> chart id (`NONE`: unassigned).
    chart_of: Vec<usize>,
    next_id: usize,
    /// Triangle -> index within its chart.
    local_of: Vec<usize>,
    /// Sides glued in the final atlas.
    glued_side: Vec<bool>,
}

/// A solved chart and whether its map is free of flips and self-overlaps.
struct Solved {
    island: Island,
    /// Glued sides (global `3 * tri + k`).
    glued: Vec<usize>,
    clean: bool,
}

impl CutCtx<'_> {
    /// Grows charts over `members` (released first) breadth-first from the largest triangle
    /// (index tie-break) across uncut edges while normals stay within `cone_deg` of the seed;
    /// `limit` caps the triangles per chart. Returns `(seed, sorted members)` per chart.
    fn grow(
        &mut self,
        members: &[usize],
        cone_deg: f64,
        limit: Option<usize>,
    ) -> Vec<(usize, Vec<usize>)> {
        for &t in members {
            self.chart_of[t] = NONE;
        }
        let cos_cone = cone_deg.to_radians().cos();
        let mut order = members.to_vec();
        order.sort_by(|&a, &b| self.areas[b].total_cmp(&self.areas[a]).then(a.cmp(&b)));
        let cap = limit.unwrap_or(usize::MAX).max(1);
        let mut out = Vec::new();
        for &seed in &order {
            if self.chart_of[seed] != NONE {
                continue;
            }
            let cid = self.next_id;
            self.next_id += 1;
            let sn = self.normals[seed];
            let mut grown = vec![seed];
            self.chart_of[seed] = cid;
            let mut queue = VecDeque::from([seed]);
            'grow: while let Some(t) = queue.pop_front() {
                for k in 0..3 {
                    let p = self.adj[3 * t + k];
                    if p == NONE {
                        continue;
                    }
                    let t2 = p / 3;
                    if self.chart_of[t2] == NONE && dot(self.normals[t2], sn) >= cos_cone {
                        if grown.len() >= cap {
                            break 'grow;
                        }
                        self.chart_of[t2] = cid;
                        grown.push(t2);
                        queue.push_back(t2);
                    }
                }
            }
            grown.sort_unstable();
            out.push((seed, grown));
        }
        out
    }

    /// Solves one chart; a chart whose best map still flips or overlaps itself is split (half
    /// the cone, else by size) and its pieces solved in turn. Single triangles are always clean.
    fn solve_chart(
        &mut self,
        seed: usize,
        members: Vec<usize>,
        cone_deg: f64,
        out: &mut Vec<Island>,
    ) -> Result<(), ModelError> {
        for (i, &t) in members.iter().enumerate() {
            self.local_of[t] = i;
        }
        let cid = self.chart_of[seed];
        let solved = self.cut_chart(cid, &members, self.normals[seed])?;
        if solved.clean || members.len() == 1 {
            for s in solved.glued {
                self.glued_side[s] = true;
            }
            out.push(solved.island);
            return Ok(());
        }
        let mut next_cone = 0.5 * cone_deg;
        let mut pieces = if cone_deg > MIN_SPLIT_CONE_DEG {
            self.grow(&members, next_cone, None)
        } else {
            Vec::new()
        };
        if pieces.len() < 2 {
            next_cone = cone_deg;
            pieces = self.grow(&members, cone_deg, Some(members.len().div_ceil(2)));
        }
        for (s, m) in pieces {
            self.solve_chart(s, m, next_cone, out)?;
        }
        Ok(())
    }

    /// Cuts one grown chart into a disk, solves LSCM (or the seed-plane projection) and
    /// normalises it.
    fn cut_chart(
        &self,
        cid: usize,
        members: &[usize],
        seed_normal: V3,
    ) -> Result<Solved, ModelError> {
        let (pi, tris, v, adj) = (self.part, self.tris, self.v, self.adj);
        let (chart_of, local_of) = (&self.chart_of, &self.local_of);
        let nt = members.len();
        // Chart-local sides `3 * i + k`; internal edges (lower side first) and open sides.
        let mut internal: Vec<(usize, usize)> = Vec::new();
        let mut edge_of = vec![NONE; 3 * nt];
        let mut boundary = Vec::new();
        for (i, &t) in members.iter().enumerate() {
            for k in 0..3 {
                let p = adj[3 * t + k];
                if p != NONE && chart_of[p / 3] == cid {
                    let ls = 3 * i + k;
                    let lp = 3 * local_of[p / 3] + p % 3;
                    if ls < lp {
                        edge_of[ls] = internal.len();
                        edge_of[lp] = internal.len();
                        internal.push((ls, lp));
                    }
                } else {
                    boundary.push(3 * i + k);
                }
            }
        }
        let ltris: Vec<[usize; 3]> = members.iter().map(|&t| tris[t]).collect();
        // Vertices with every internal edge glued (fans split at pinches).
        let full = topology(nt, &internal, &boundary);
        // Dual breadth-first spanning tree.
        let mut in_tree = vec![false; internal.len()];
        let mut seen = vec![false; nt];
        seen[0] = true;
        let mut queue = VecDeque::from([0usize]);
        while let Some(i) = queue.pop_front() {
            for k in 0..3 {
                let e = edge_of[3 * i + k];
                if e == NONE {
                    continue;
                }
                let (a, b) = internal[e];
                let other = if a / 3 == i { b / 3 } else { a / 3 };
                if !seen[other] {
                    seen[other] = true;
                    in_tree[e] = true;
                    queue.push_back(other);
                }
            }
        }
        if seen.iter().any(|s| !s) {
            return Err(mesh_err(format!("UV chart {cid} is disconnected")));
        }
        // Cut candidates: non-tree edges; prune dangling ones back to the boundary.
        let vid = |side: usize| -> (usize, usize) {
            let (i, k) = (side / 3, side % 3);
            (full.class[3 * i + k], full.class[3 * i + (k + 1) % 3])
        };
        let mut deg = vec![0usize; full.count];
        for &s in &boundary {
            let (a, b) = vid(s);
            deg[a] += 1;
            deg[b] += 1;
        }
        let mut active: Vec<bool> = in_tree.iter().map(|t| !t).collect();
        let mut inc: Vec<Vec<usize>> = vec![Vec::new(); full.count];
        for (e, &(s, _)) in internal.iter().enumerate() {
            if active[e] {
                let (a, b) = vid(s);
                deg[a] += 1;
                deg[b] += 1;
                inc[a].push(e);
                inc[b].push(e);
            }
        }
        // A closed chart keeps one cut edge open so the chart gets a boundary.
        let keep = if boundary.is_empty() {
            active.iter().position(|&a| a).unwrap_or(NONE)
        } else {
            NONE
        };
        let mut q: VecDeque<usize> = (0..full.count).filter(|&x| deg[x] == 1).collect();
        while let Some(x) = q.pop_front() {
            if deg[x] != 1 {
                continue;
            }
            let Some(&e) = inc[x].iter().find(|&&e| active[e]) else {
                continue;
            };
            if e == keep {
                continue;
            }
            active[e] = false;
            let (a, b) = vid(internal[e].0);
            let y = if a == x { b } else { a };
            deg[x] -= 1;
            deg[y] -= 1;
            if deg[y] == 1 {
                q.push_back(y);
            }
        }
        let mut glue = Vec::new();
        let mut glued = Vec::new();
        let mut open = boundary.clone();
        for (e, &(s, p)) in internal.iter().enumerate() {
            if active[e] {
                open.push(s);
                open.push(p);
            } else {
                glue.push((s, p));
                glued.push(3 * members[s / 3] + s % 3);
                glued.push(3 * members[p / 3] + p % 3);
            }
        }
        open.sort_unstable();
        let topo = topology(nt, &glue, &open);
        if !topo.is_disk() {
            return Err(mesh_err(format!(
                "UV chart {cid} is not a disk after seam cutting (Euler {}, {} loops)",
                topo.euler, topo.loops
            )));
        }
        let mut orig = vec![NONE; topo.count];
        for (corner, &cl) in topo.class.iter().enumerate() {
            if orig[cl] == NONE {
                orig[cl] = ltris[corner / 3][corner % 3];
            }
        }
        let pos: Vec<V3> = orig.iter().map(|&o| v[o]).collect();
        let local: Vec<[usize; 3]> = (0..nt)
            .map(|i| [0, 1, 2].map(|k| topo.class[3 * i + k]))
            .collect();
        let chart = Chart {
            pos: &pos,
            tris: &local,
        };
        let pins = pick_pins(&pos, &topo.boundary, &orig)?;
        let solved = lscm_solve(&chart, pins)?;
        let proj = project(&chart, seed_normal, pins.0, pins.1)
            .ok_or_else(|| mesh_err(format!("UV chart {cid} has no seed plane")))?;
        // Score = flipped triangles + self-overlapping pairs; LSCM wins ties.
        let score = |uv: &[[f64; 2]]| flips(&chart, uv) + self_overlaps(uv, &local);
        let lscm = solved.map(|s| (score(&s), s));
        let (mut uv, fallback, best) = match lscm {
            Some((0, s)) => (s, false, 0),
            Some((ls, s)) => {
                let ps = score(&proj);
                if ls <= ps {
                    (s, false, ls)
                } else {
                    (proj, true, ps)
                }
            }
            None => {
                let ps = score(&proj);
                (proj, true, ps)
            }
        };
        let area_mm2: f64 = local
            .iter()
            .map(|t| 0.5 * norm(area2(pos[t[0]], pos[t[1]], pos[t[2]])))
            .sum();
        let size = normalise(&mut uv, &local, area_mm2)
            .ok_or_else(|| mesh_err(format!("UV chart {cid} collapsed to zero area")))?;
        Ok(Solved {
            island: Island {
                part: pi,
                tris: members.to_vec(),
                local,
                uv,
                size,
                area_mm2,
                fallback,
            },
            glued,
            clean: best == 0,
        })
    }
}

/// Overlapping triangle pairs of one chart's map (coordinates scaled into the unit square).
fn self_overlaps(uv: &[[f64; 2]], tris: &[[usize; 3]]) -> usize {
    let mut b = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for p in uv {
        b = [
            b[0].min(p[0]),
            b[1].min(p[1]),
            b[2].max(p[0]),
            b[3].max(p[1]),
        ];
    }
    let ext = (b[2] - b[0]).max(b[3] - b[1]);
    if !(ext > 0.0 && ext.is_finite()) {
        return tris.len().max(1);
    }
    let t: Vec<[[f64; 2]; 3]> = tris
        .iter()
        .map(|t| t.map(|i| [(uv[i][0] - b[0]) / ext, (uv[i][1] - b[1]) / ext]))
        .collect();
    count_overlaps(&t)
}

/// Scales `uv` to `area_mm2`, rotates the principal axis (then the longer side) onto `u`
/// without mirroring and moves the minimum corner to the origin; returns the size.
fn normalise(uv: &mut [[f64; 2]], tris: &[[usize; 3]], area_mm2: f64) -> Option<[f64; 2]> {
    let a: f64 = tris
        .iter()
        .map(|t| signed_area_uv(uv[t[0]], uv[t[1]], uv[t[2]]))
        .sum();
    if !(a > 0.0 && a.is_finite()) {
        return None;
    }
    let s = (area_mm2 / a).sqrt();
    let n = uv.len() as f64;
    let (mut cx, mut cy) = (0.0, 0.0);
    for p in uv.iter() {
        cx += p[0];
        cy += p[1];
    }
    cx /= n;
    cy /= n;
    let (mut sxx, mut sxy, mut syy) = (0.0, 0.0, 0.0);
    for p in uv.iter() {
        let (dx, dy) = (p[0] - cx, p[1] - cy);
        sxx += dx * dx;
        sxy += dx * dy;
        syy += dy * dy;
    }
    let theta = 0.5 * (2.0 * sxy).atan2(sxx - syy);
    let (c, sn) = (theta.cos(), theta.sin());
    for p in uv.iter_mut() {
        let (dx, dy) = ((p[0] - cx) * s, (p[1] - cy) * s);
        // Rotate by -theta.
        *p = [c * dx + sn * dy, -sn * dx + c * dy];
    }
    let bbox = |uv: &[[f64; 2]]| {
        let mut b = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for p in uv {
            b = [
                b[0].min(p[0]),
                b[1].min(p[1]),
                b[2].max(p[0]),
                b[3].max(p[1]),
            ];
        }
        b
    };
    let mut b = bbox(uv);
    if b[3] - b[1] > b[2] - b[0] {
        // Quarter turn counter-clockwise: (x, y) -> (-y, x).
        for p in uv.iter_mut() {
            *p = [-p[1], p[0]];
        }
        b = bbox(uv);
    }
    for p in uv.iter_mut() {
        *p = [p[0] - b[0], p[1] - b[1]];
    }
    let size = [b[2] - b[0], b[3] - b[1]];
    size.iter().all(|x| x.is_finite()).then_some(size)
}

/// Shelf layout of `sizes` (already ordered) at scale `k` in a square of side `avail` with gap
/// `gap`; returns the offsets.
fn shelf(sizes: &[[f64; 2]], k: f64, avail: f64, gap: f64) -> Option<Vec<[f64; 2]>> {
    let mut out = Vec::with_capacity(sizes.len());
    let (mut x, mut y, mut row_h) = (0.0f64, 0.0f64, 0.0f64);
    for s in sizes {
        let (w, h) = (s[0] * k, s[1] * k);
        if w > avail || h > avail {
            return None;
        }
        if x > 0.0 && x + w > avail {
            y += row_h + gap;
            x = 0.0;
            row_h = 0.0;
        }
        out.push([x, y]);
        x += w + gap;
        row_h = row_h.max(h);
    }
    (y + row_h <= avail).then_some(out)
}

/// Packs the islands; returns `(scale, offsets)` in island order.
fn pack(islands: &[Island], margin: f64) -> Result<(f64, Vec<[f64; 2]>), ModelError> {
    let avail = 1.0 - 2.0 * margin;
    let mut order: Vec<usize> = (0..islands.len()).collect();
    order.sort_by(|&a, &b| {
        let (sa, sb) = (islands[a].size, islands[b].size);
        sb[1]
            .total_cmp(&sa[1])
            .then(islands[b].area_mm2.total_cmp(&islands[a].area_mm2))
            .then(a.cmp(&b))
    });
    let sizes: Vec<[f64; 2]> = order.iter().map(|&i| islands[i].size).collect();
    let too_many = || {
        ModelError::new(
            ErrorCode::BadArgument,
            format!(
                "margin {margin} leaves no room for {} UV charts",
                islands.len()
            ),
        )
        .with_hint("use a smaller margin (0 is allowed)")
    };
    shelf(&sizes, 0.0, avail, margin).ok_or_else(too_many)?;
    let biggest = sizes.iter().fold(0.0f64, |m, s| m.max(s[0]).max(s[1]));
    if !(biggest > 0.0 && biggest.is_finite()) {
        return Err(mesh_err("UV charts have no extent"));
    }
    let (mut lo, mut hi) = (0.0, avail / biggest);
    let best = if shelf(&sizes, hi, avail, margin).is_some() {
        hi
    } else {
        for _ in 0..64 {
            let mid = 0.5 * (lo + hi);
            if shelf(&sizes, mid, avail, margin).is_some() {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo
    };
    if !is_positive(best) {
        return Err(too_many());
    }
    let pos = shelf(&sizes, best, avail, margin).ok_or_else(too_many)?;
    let mut offsets = vec![[0.0; 2]; islands.len()];
    for (slot, &i) in order.iter().enumerate() {
        offsets[i] = [margin + pos[slot][0], margin + pos[slot][1]];
    }
    Ok((best, offsets))
}

fn clean(x: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    if x == 0.0 { 0.0 } else { x }
}

/// Unwraps and packs `parts` (in the given order) into one `[0, 1]^2` atlas.
pub fn unwrap_meshes(parts: &[MeshPart], opts: &UvOptions) -> Result<UvAtlas, ModelError> {
    opts.validate()?;
    if parts.is_empty() {
        return Err(
            ModelError::new(ErrorCode::BadArgument, "no parts to unwrap")
                .with_hint("create one with eval first"),
        );
    }
    let total: usize = parts.iter().map(|p| p.triangles.len()).sum();
    if total > MAX_TRIANGLES {
        return Err(ModelError::new(
            ErrorCode::Unsupported,
            format!("{total} triangles exceed the UV unwrap limit {MAX_TRIANGLES}"),
        ));
    }
    let cuts = parts
        .iter()
        .enumerate()
        .map(|(i, p)| unwrap_part(i, p, opts))
        .collect::<Result<Vec<_>, _>>()?;
    let mut islands: Vec<Island> = Vec::new();
    let mut part_meta = Vec::new();
    for c in cuts {
        part_meta.push((c.seam_edges, c.area_mm2));
        islands.extend(c.islands);
    }
    let (k, offsets) = pack(&islands, opts.margin)?;
    let mut out_parts: Vec<UvPart> = parts
        .iter()
        .zip(&part_meta)
        .map(|(p, &(seam_edges, area_mm2))| UvPart {
            name: p.name.clone(),
            vertices: p.vertices.clone(),
            triangles: p.triangles.clone(),
            uvs: Vec::new(),
            tri_uv: vec![[0; 3]; p.triangles.len()],
            tri_chart: vec![NONE; p.triangles.len()],
            seam_edges,
            area_mm2,
        })
        .collect();
    let mut charts = Vec::with_capacity(islands.len());
    for (ci, (isl, off)) in islands.iter().zip(&offsets).enumerate() {
        let part = &mut out_parts[isl.part];
        let base = part.uvs.len();
        let mut bb = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for p in &isl.uv {
            let q = [clean(off[0] + p[0] * k), clean(off[1] + p[1] * k)];
            bb = [
                bb[0].min(q[0]),
                bb[1].min(q[1]),
                bb[2].max(q[0]),
                bb[3].max(q[1]),
            ];
            part.uvs.push(q);
        }
        let mut uv_area = 0.0;
        for (li, &t) in isl.tris.iter().enumerate() {
            let l = isl.local[li];
            part.tri_uv[t] = l.map(|c| base + c);
            part.tri_chart[t] = ci;
            uv_area += signed_area_uv(
                part.uvs[base + l[0]],
                part.uvs[base + l[1]],
                part.uvs[base + l[2]],
            );
        }
        charts.push(UvChart {
            part: isl.part,
            triangles: isl.tris.len(),
            area_mm2: isl.area_mm2,
            uv_area,
            bbox: bb,
            fallback: isl.fallback,
        });
    }
    let metrics = measure(&out_parts, &charts, k);
    let atlas = UvAtlas {
        parts: out_parts,
        charts,
        metrics,
        options: *opts,
    };
    if atlas
        .parts
        .iter()
        .any(|p| p.uvs.iter().flatten().any(|c| !c.is_finite()))
    {
        return Err(mesh_err("UV unwrap produced non-finite coordinates"));
    }
    Ok(atlas)
}

/// Singular values `(sigma1, sigma2)` of `[[a, b], [c, d]]` with `det > 0`.
fn singular_values(a: f64, b: f64, c: f64, d: f64) -> (f64, f64) {
    let e = 0.5 * (a + d);
    let f = 0.5 * (a - d);
    let g = 0.5 * (c + b);
    let h = 0.5 * (c - b);
    let q = (e * e + h * h).sqrt();
    let r = (f * f + g * g).sqrt();
    (q + r, (q - r).abs())
}

fn measure(parts: &[UvPart], charts: &[UvChart], k: f64) -> UvMetrics {
    let mut m = UvMetrics {
        texel_density: k,
        area_min: f64::INFINITY,
        ..UvMetrics::default()
    };
    let mut wsum = 0.0;
    let (mut conf_sum, mut area_sum, mut l2_sum) = (0.0, 0.0, 0.0);
    let mut uv_tris: Vec<[[f64; 2]; 3]> = Vec::new();
    for p in parts {
        m.total_area_mm2 += p.area_mm2;
        for (t, tri) in p.triangles.iter().enumerate() {
            let q = p.tri_uv[t].map(|i| p.uvs[i]);
            uv_tris.push(q);
            let sa = signed_area_uv(q[0], q[1], q[2]);
            m.total_uv_area += sa.abs();
            let pts = tri.map(|i| p.vertices[i]);
            let Some(l) = local_frame(pts[0], pts[1], pts[2]) else {
                continue;
            };
            if !is_positive(sa) {
                m.flipped_triangles += 1;
                continue;
            }
            let (x1, x2, y2) = (l[1][0], l[2][0], l[2][1]);
            let d1 = [(q[1][0] - q[0][0]) / k, (q[1][1] - q[0][1]) / k];
            let d2 = [(q[2][0] - q[0][0]) / k, (q[2][1] - q[0][1]) / k];
            let c1 = [d1[0] / x1, d1[1] / x1];
            let c2 = [(d2[0] - x2 * c1[0]) / y2, (d2[1] - x2 * c1[1]) / y2];
            let (s1, s2) = singular_values(c1[0], c2[0], c1[1], c2[1]);
            let a3 = 0.5 * x1 * y2;
            if !(s2 > 0.0 && s1.is_finite()) {
                m.flipped_triangles += 1;
                continue;
            }
            let conf = s1 / s2;
            let ar = s1 * s2;
            wsum += a3;
            conf_sum += a3 * conf;
            area_sum += a3 * ar;
            l2_sum += a3 * 0.5 * (s1 * s1 + s2 * s2);
            m.conformal_max = m.conformal_max.max(conf);
            m.area_min = m.area_min.min(ar);
            m.area_max = m.area_max.max(ar);
            m.stretch_linf = m.stretch_linf.max(s1);
        }
    }
    if wsum > 0.0 {
        m.conformal_mean = conf_sum / wsum;
        m.area_mean = area_sum / wsum;
        m.stretch_l2 = (l2_sum / wsum).sqrt();
    } else {
        m.area_min = 0.0;
    }
    let mut bb = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for c in charts {
        bb = [
            bb[0].min(c.bbox[0]),
            bb[1].min(c.bbox[1]),
            bb[2].max(c.bbox[2]),
            bb[3].max(c.bbox[3]),
        ];
    }
    let used = (bb[2] - bb[0]) * (bb[3] - bb[1]);
    if used > 0.0 && used.is_finite() {
        m.packing_efficiency = m.total_uv_area / used;
    }
    m.overlap_count = count_overlaps(&uv_tris);
    m
}

/// Triangles whose interiors intersect (separating-axis test with a small tolerance, so
/// triangles that only share an edge or a vertex do not count); capped at
/// [`MAX_OVERLAP_COUNT`].
pub fn count_overlaps(tris: &[[[f64; 2]; 3]]) -> usize {
    let n = tris.len();
    if n < 2 {
        return 0;
    }
    let g = ((n as f64).sqrt().ceil() as usize).clamp(1, 512);
    let cell = |x: f64| ((x.clamp(0.0, 1.0) * g as f64) as usize).min(g - 1);
    let mut bins: Vec<Vec<usize>> = vec![Vec::new(); g * g];
    let boxes: Vec<[f64; 4]> = tris
        .iter()
        .map(|t| {
            let mut b = [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ];
            for p in t {
                b = [
                    b[0].min(p[0]),
                    b[1].min(p[1]),
                    b[2].max(p[0]),
                    b[3].max(p[1]),
                ];
            }
            b
        })
        .collect();
    for (i, b) in boxes.iter().enumerate() {
        for cy in cell(b[1])..=cell(b[3]) {
            for cx in cell(b[0])..=cell(b[2]) {
                bins[cy * g + cx].push(i);
            }
        }
    }
    let mut count = 0;
    for (ci, bin) in bins.iter().enumerate() {
        let (cx, cy) = (ci % g, ci / g);
        for (a_i, &a) in bin.iter().enumerate() {
            for &b in &bin[a_i + 1..] {
                let (ba, bb) = (boxes[a], boxes[b]);
                if ba[2] <= bb[0] || bb[2] <= ba[0] || ba[3] <= bb[1] || bb[3] <= ba[1] {
                    continue;
                }
                // Count each pair once: in the first cell both boxes share.
                if cell(ba[0].max(bb[0])) != cx || cell(ba[1].max(bb[1])) != cy {
                    continue;
                }
                if tri_overlap(&tris[a], &tris[b]) {
                    count += 1;
                    if count >= MAX_OVERLAP_COUNT {
                        return count;
                    }
                }
            }
        }
    }
    count
}

fn tri_overlap(a: &[[f64; 2]; 3], b: &[[f64; 2]; 3]) -> bool {
    let scale = a
        .iter()
        .chain(b.iter())
        .flatten()
        .fold(0.0f64, |m, v| m.max(v.abs()))
        .max(1e-300);
    let eps = 1e-9 * scale;
    for tri in [a, b] {
        for k in 0..3 {
            let (p, q) = (tri[k], tri[(k + 1) % 3]);
            let axis = [q[1] - p[1], p[0] - q[0]];
            let len = (axis[0] * axis[0] + axis[1] * axis[1]).sqrt();
            if !is_positive(len) {
                continue;
            }
            let proj = |t: &[[f64; 2]; 3]| {
                let mut lo = f64::INFINITY;
                let mut hi = f64::NEG_INFINITY;
                for v in t {
                    let d = (v[0] * axis[0] + v[1] * axis[1]) / len;
                    lo = lo.min(d);
                    hi = hi.max(d);
                }
                (lo, hi)
            };
            let (a0, a1) = proj(a);
            let (b0, b1) = proj(b);
            if a1 <= b0 + eps || b1 <= a0 + eps {
                return false;
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------------------------
// Session, JSON and OBJ.

/// Unwraps `part` (default: every part, in name order, as one atlas) of the session.
pub fn unwrap_session(
    session: &ModelSession,
    part: Option<&str>,
    opts: &UvOptions,
) -> Result<UvAtlas, ModelError> {
    opts.validate()?;
    let names = match part {
        Some(p) if p != crate::export::ALL_PARTS => vec![p.to_string()],
        _ => session.part_names(),
    };
    if names.is_empty() {
        return Err(
            ModelError::new(ErrorCode::UnknownName, "the session has no parts")
                .with_hint("create one with eval first"),
        );
    }
    let meshes = names
        .iter()
        .map(|n| {
            let p = session.part(n).ok_or_else(|| {
                ModelError::new(ErrorCode::UnknownName, format!("unknown part `{n}`"))
                    .with_hint(format!("parts: {}", session.part_names().join(", ")))
            })?;
            crate::threemf::body_mesh(n, &p.body)
        })
        .collect::<Result<Vec<_>, _>>()?;
    unwrap_meshes(&meshes, opts)
}

impl UvAtlas {
    /// Deterministic JSON report; `full` adds the UV coordinates and per-corner indices.
    pub fn to_json(&self, full: bool) -> JsonValue {
        let m = &self.metrics;
        let seams: usize = self.parts.iter().map(|p| p.seam_edges).sum();
        let tri_count: usize = self.parts.iter().map(|p| p.triangles.len()).sum();
        let uv_count: usize = self.parts.iter().map(|p| p.uvs.len()).sum();
        let fallback = self.charts.iter().filter(|c| c.fallback).count();
        let per_part = self
            .parts
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let charts = self.charts.iter().filter(|c| c.part == i);
                let (n, uv) = charts.fold((0, 0.0), |(n, a), c| (n + 1, a + c.uv_area));
                json_obj(vec![
                    ("name", JsonValue::String(p.name.clone())),
                    ("chart_count", JsonValue::Int(n as i64)),
                    ("triangle_count", JsonValue::Int(p.triangles.len() as i64)),
                    ("seam_edge_count", JsonValue::Int(p.seam_edges as i64)),
                    ("area_mm2", num(p.area_mm2, 3)),
                    ("uv_area", num(uv, 6)),
                ])
            })
            .collect();
        let charts = self
            .charts
            .iter()
            .take(MAX_JSON_CHARTS)
            .enumerate()
            .map(|(i, c)| {
                json_obj(vec![
                    ("id", JsonValue::Int(i as i64)),
                    ("part", JsonValue::String(self.parts[c.part].name.clone())),
                    ("triangles", JsonValue::Int(c.triangles as i64)),
                    ("area_mm2", num(c.area_mm2, 3)),
                    ("uv_area", num(c.uv_area, 6)),
                    (
                        "bbox",
                        JsonValue::Array(c.bbox.iter().map(|v| num(*v, 6)).collect()),
                    ),
                ])
            })
            .collect();
        let mut out = vec![
            ("chart_count", JsonValue::Int(self.charts.len() as i64)),
            ("seam_edge_count", JsonValue::Int(seams as i64)),
            ("triangle_count", JsonValue::Int(tri_count as i64)),
            ("uv_vertex_count", JsonValue::Int(uv_count as i64)),
            ("total_uv_area", num(m.total_uv_area, 6)),
            ("coverage", num(m.total_uv_area, 6)),
            ("packing_efficiency", num(m.packing_efficiency, 6)),
            ("texel_density", num(m.texel_density, 9)),
            (
                "flipped_triangles",
                JsonValue::Int(m.flipped_triangles as i64),
            ),
            ("overlap", JsonValue::Bool(m.overlap_count > 0)),
            ("overlap_count", JsonValue::Int(m.overlap_count as i64)),
            ("fallback_charts", JsonValue::Int(fallback as i64)),
            (
                "conformal_distortion",
                json_obj(vec![
                    ("mean", num(m.conformal_mean, 6)),
                    ("max", num(m.conformal_max, 6)),
                ]),
            ),
            (
                "area_distortion",
                json_obj(vec![
                    ("min", num(m.area_min, 6)),
                    ("max", num(m.area_max, 6)),
                    ("mean", num(m.area_mean, 6)),
                ]),
            ),
            ("stretch_l2", num(m.stretch_l2, 6)),
            ("stretch_linf", num(m.stretch_linf, 6)),
            (
                "options",
                json_obj(vec![
                    ("seam_angle_deg", num(self.options.seam_angle_deg, 6)),
                    ("margin", num(self.options.margin, 6)),
                ]),
            ),
            ("per_part", JsonValue::Array(per_part)),
            ("charts", JsonValue::Array(charts)),
        ];
        if self.charts.len() > MAX_JSON_CHARTS {
            out.push(("charts_truncated", JsonValue::Bool(true)));
        }
        if full {
            if uv_count <= MAX_JSON_UVS {
                let uv = self
                    .parts
                    .iter()
                    .map(|p| {
                        json_obj(vec![
                            ("name", JsonValue::String(p.name.clone())),
                            (
                                "vt",
                                JsonValue::Array(
                                    p.uvs
                                        .iter()
                                        .map(|q| JsonValue::Array(vec![num(q[0], 6), num(q[1], 6)]))
                                        .collect(),
                                ),
                            ),
                            (
                                "f",
                                JsonValue::Array(
                                    p.tri_uv
                                        .iter()
                                        .map(|t| {
                                            JsonValue::Array(
                                                t.iter()
                                                    .map(|&i| JsonValue::Int(i as i64))
                                                    .collect(),
                                            )
                                        })
                                        .collect(),
                                ),
                            ),
                        ])
                    })
                    .collect();
                out.push(("uv", JsonValue::Array(uv)));
            } else {
                out.push(("uv_omitted", JsonValue::Bool(true)));
            }
        }
        json_obj(out)
    }

    /// Wavefront OBJ text: per part `o <name>`, `v x y z` (mm), `vt u v`, `f v/vt v/vt v/vt`
    /// (1-based, global numbering, counter-clockwise outward). Deterministic, never `-0`.
    pub fn obj_bytes(&self) -> Vec<u8> {
        let mut s = String::new();
        s.push_str("# forge-model OBJ (mm), LSCM UV atlas\n");
        let _ = writeln!(
            s,
            "# parts {} charts {} seam_angle_deg {} margin {}",
            self.parts.len(),
            self.charts.len(),
            fmt_coord(self.options.seam_angle_deg),
            fmt_coord(self.options.margin)
        );
        let (mut vbase, mut tbase) = (1usize, 1usize);
        for p in &self.parts {
            let name: String = p
                .name
                .chars()
                .map(|c| if c.is_ascii_graphic() { c } else { '_' })
                .collect();
            let _ = writeln!(s, "o {}", if name.is_empty() { "part" } else { &name });
            for v in &p.vertices {
                let _ = writeln!(
                    s,
                    "v {} {} {}",
                    fmt_coord(v[0]),
                    fmt_coord(v[1]),
                    fmt_coord(v[2])
                );
            }
            for q in &p.uvs {
                let _ = writeln!(s, "vt {} {}", fmt_uv(q[0]), fmt_uv(q[1]));
            }
            for (t, uvt) in p.triangles.iter().zip(&p.tri_uv) {
                let _ = writeln!(
                    s,
                    "f {}/{} {}/{} {}/{}",
                    t[0] + vbase,
                    uvt[0] + tbase,
                    t[1] + vbase,
                    uvt[1] + tbase,
                    t[2] + vbase,
                    uvt[2] + tbase
                );
            }
            vbase += p.vertices.len();
            tbase += p.uvs.len();
        }
        s.into_bytes()
    }
}

/// UV text: nine decimals, trailing zeros trimmed, never `-0`.
pub fn fmt_uv(v: f64) -> String {
    let mut s = format!("{v:.9}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if s == "-0" { "0".to_string() } else { s }
}

/// `inspect what=uv`: the atlas report for `part` (default every part as one atlas).
pub fn report(
    session: &ModelSession,
    part: Option<&str>,
    opts: &UvOptions,
    full: bool,
) -> Result<JsonValue, ModelError> {
    let atlas = unwrap_session(session, part, opts)?;
    let mut v = atlas.to_json(full);
    if let JsonValue::Object(m) = &mut v {
        m.insert("rev".into(), JsonValue::Int(session.rev() as i64));
        m.insert(
            "parts".into(),
            JsonValue::Array(
                atlas
                    .parts
                    .iter()
                    .map(|p| JsonValue::String(p.name.clone()))
                    .collect(),
            ),
        );
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn singular_values_of_rotation_and_scale() {
        let (a, b) = singular_values(0.0, -2.0, 2.0, 0.0);
        assert!((a - 2.0).abs() < 1e-12 && (b - 2.0).abs() < 1e-12);
        let (a, b) = singular_values(3.0, 0.0, 0.0, 1.0);
        assert!((a - 3.0).abs() < 1e-12 && (b - 1.0).abs() < 1e-12);
    }

    #[test]
    fn overlap_test_ignores_shared_edges() {
        let a = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0]];
        let b = [[1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        assert!(!tri_overlap(&a, &b));
        let c = [[0.2, 0.2], [0.8, 0.2], [0.2, 0.8]];
        assert!(tri_overlap(&a, &c));
    }

    #[test]
    fn options_validate() {
        assert!(UvOptions::default().validate().is_ok());
        for bad in [
            UvOptions {
                seam_angle_deg: f64::NAN,
                ..UvOptions::default()
            },
            UvOptions {
                seam_angle_deg: 181.0,
                ..UvOptions::default()
            },
            UvOptions {
                margin: -0.1,
                ..UvOptions::default()
            },
            UvOptions {
                margin: 0.25,
                ..UvOptions::default()
            },
        ] {
            assert_eq!(bad.validate().unwrap_err().code, ErrorCode::BadArgument);
        }
    }
}
