//! `inspect what=print`: deterministic, rule-based 3D-printability checks (no ML).
//!
//! Works on the indexed triangle mesh every kernel produces (OCCT bodies are tessellated at the
//! export deflection, so the checks see exactly what a 3MF export writes) for one part or a whole
//! assembly. Rules:
//!
//! - **mesh**: boundary edges (`not_watertight`), edges shared by more than two triangles
//!   (`non_manifold`), shared edges walked the same way twice (`inconsistent_winding`),
//!   degenerate or non-finite triangles, shells with negative signed volume (`inverted_shell`;
//!   positive for voids, i.e. shells inside an odd number of closed shells by winding number)
//!   and closed shells whose Euler characteristic `V - E + F` is odd (`bad_euler`).
//! - **overhang**: downward faces not on the build plate steeper than `overhang_deg` from vertical.
//! - **thin_wall**: a ray from each face centroid into the material that first meets an opposing
//!   face (`dot(n1, n2) < -0.7`) closer than `min_wall_mm` (BVH accelerated).
//! - **bed / volume**: bounds against `build_volume_mm`, contact area on `z = min_z`, and
//!   components floating above the bed with nothing touching them from below.
//!
//! Findings use the [`crate::lint::Finding`] shape and ordering.

use std::collections::BTreeMap;

use agent_api::JsonValue;
use agent_api::mcp::json_obj;

use crate::diff::num;
use crate::error::{ErrorCode, ModelError};
use crate::lint::{Finding, MAX_FINDINGS, sort_findings};
use crate::prov::{V3, add, cross, dot, norm, scale, sub};
use crate::session::ModelSession;
use crate::threemf::{DEGENERATE_AREA2_MM2, MeshPart};

/// Faces within this distance (mm) of the lowest point rest on the build plate.
pub const PLATE_EPS_MM: f64 = 0.01;
/// Opposing faces closer than this (mm) are treated as coplanar, not as a wall.
pub const COPLANAR_EPS_MM: f64 = 1e-4;
/// `dot(n1, n2)` below which two faces oppose each other across a wall.
pub const OPPOSING_DOT: f64 = -0.7;
/// Bed contact below this fraction of the footprint (bounding box XY area) is `low_bed_contact`.
pub const MIN_CONTACT_FRACTION: f64 = 0.05;
/// Height over `sqrt(contact area)` above which a part is `low_bed_contact` (tipping risk).
pub const MAX_HEIGHT_PER_CONTACT: f64 = 10.0;
/// Part name used for findings about the whole selection (bounds, bed contact).
pub const ALL: &str = "*";

/// Print-check settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PrintCheckOptions {
    /// Largest overhang (degrees from vertical: 0 = wall, 90 = horizontal ceiling).
    pub overhang_deg: f64,
    /// Thinnest acceptable wall (mm).
    pub min_wall_mm: f64,
    /// Printer build volume `[x, y, z]` (mm).
    pub build_volume_mm: [f64; 3],
}

impl Default for PrintCheckOptions {
    fn default() -> Self {
        Self {
            overhang_deg: 45.0,
            min_wall_mm: 0.8,
            build_volume_mm: [256.0, 256.0, 256.0],
        }
    }
}

impl PrintCheckOptions {
    pub fn validate(&self) -> Result<(), ModelError> {
        let bad = |what: &str, hint: &str| {
            Err(
                ModelError::new(ErrorCode::BadArgument, format!("{what} is out of range"))
                    .with_hint(hint),
            )
        };
        if !(self.overhang_deg.is_finite() && (0.0..=90.0).contains(&self.overhang_deg)) {
            return bad(
                "overhang_deg",
                "use 0..90 degrees from vertical (default 45)",
            );
        }
        if !(self.min_wall_mm.is_finite() && self.min_wall_mm >= 0.0) {
            return bad(
                "min_wall_mm",
                "use a non-negative wall thickness in mm (default 0.8)",
            );
        }
        if !self
            .build_volume_mm
            .iter()
            .all(|v| v.is_finite() && *v > 0.0)
        {
            return bad(
                "build_volume_mm",
                "use three positive sizes in mm, e.g. [256, 256, 256]",
            );
        }
        Ok(())
    }
}

/// Printability verdict and metrics.
#[derive(Debug, Clone, PartialEq)]
pub struct PrintReport {
    /// No `error` findings.
    pub printable: bool,
    pub watertight: bool,
    pub manifold: bool,
    pub overhang_area_mm2: f64,
    pub overhang_triangles: usize,
    pub worst_overhang_deg: f64,
    /// Thinnest wall seen between opposing faces (`None`: no opposing pair found).
    pub min_wall_mm: Option<f64>,
    pub bed_contact_area_mm2: f64,
    pub bounds_mm: [f64; 3],
    pub build_volume_mm: [f64; 3],
    pub component_count: usize,
    pub floating_components: usize,
    /// Sorted like `inspect what=lint`.
    pub findings: Vec<Finding>,
}

impl PrintReport {
    pub fn to_json(&self) -> JsonValue {
        let arr = |v: &[f64; 3]| JsonValue::Array(v.iter().map(|c| num(*c, 3)).collect());
        let mut out = vec![
            ("printable", JsonValue::Bool(self.printable)),
            ("watertight", JsonValue::Bool(self.watertight)),
            ("manifold", JsonValue::Bool(self.manifold)),
            ("overhang_area_mm2", num(self.overhang_area_mm2, 3)),
            (
                "overhang_triangles",
                JsonValue::Int(self.overhang_triangles as i64),
            ),
            ("worst_overhang_deg", num(self.worst_overhang_deg, 3)),
            (
                "min_wall_mm",
                self.min_wall_mm.map_or(JsonValue::Null, |w| num(w, 3)),
            ),
            ("bed_contact_area_mm2", num(self.bed_contact_area_mm2, 3)),
            ("bounds_mm", arr(&self.bounds_mm)),
            ("build_volume_mm", arr(&self.build_volume_mm)),
            (
                "component_count",
                JsonValue::Int(self.component_count as i64),
            ),
            (
                "floating_components",
                JsonValue::Int(self.floating_components as i64),
            ),
            (
                "findings",
                JsonValue::Array(
                    self.findings
                        .iter()
                        .take(MAX_FINDINGS)
                        .map(Finding::to_json)
                        .collect(),
                ),
            ),
        ];
        if self.findings.len() > MAX_FINDINGS {
            out.push((
                "more",
                JsonValue::Int((self.findings.len() - MAX_FINDINGS) as i64),
            ));
        }
        json_obj(out)
    }
}

fn finding(
    rule: &'static str,
    severity: &'static str,
    part: &str,
    at: Option<V3>,
    value: Option<f64>,
    limit: Option<f64>,
    hint: impl Into<String>,
) -> Finding {
    Finding {
        rule,
        severity,
        part: part.to_string(),
        at,
        value,
        limit,
        hint: hint.into(),
    }
}

/// A valid (finite, in-range, non-degenerate) triangle.
#[derive(Debug, Clone, Copy)]
struct Tri {
    v: [usize; 3],
    p: [V3; 3],
    /// Unit normal.
    n: V3,
    area: f64,
}

impl Tri {
    fn centroid(&self) -> V3 {
        scale(add(add(self.p[0], self.p[1]), self.p[2]), 1.0 / 3.0)
    }
}

/// A connected set of triangles (sharing vertices) within one part.
#[derive(Debug, Clone)]
struct Component {
    part: usize,
    lo: V3,
    hi: V3,
    volume: f64,
    closed: bool,
    /// Lowest vertex (for reporting).
    low_point: V3,
    /// A shell enclosed by an odd number of closed shells of the same part (an internal void).
    cavity: bool,
    /// Indices into the part's valid triangles.
    tris: Vec<usize>,
    /// Global indices of the closed shells of the same part that enclose this one.
    enclosers: Vec<usize>,
}

struct PartData<'a> {
    name: &'a str,
    tris: Vec<Tri>,
}

fn union_find_root(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

/// Generalized winding number of `p` against the triangles `idx` (van Oosterom-Strackee solid
/// angles): `+-1` inside a closed shell (sign follows its orientation), `0` outside. `None` when
/// `p` lies on one of the triangles, where the solid angle is undefined.
fn winding(p: V3, tris: &[Tri], idx: &[usize]) -> Option<f64> {
    let mut sum = 0.0;
    for &k in idx {
        let [a, b, c] = tris[k].p.map(|q| sub(q, p));
        let (la, lb, lc) = (norm(a), norm(b), norm(c));
        let det = dot(a, cross(b, c));
        let den = la * lb * lc + dot(a, b) * lc + dot(b, c) * la + dot(c, a) * lb;
        // Coplanar with the triangle and within its angle (or at a vertex): on the surface.
        if det.abs() <= 1e-9 * la * lb * lc && den <= 1e-12 * la * lb * lc {
            return None;
        }
        sum += 2.0 * det.atan2(den);
    }
    Some(sum / (4.0 * std::f64::consts::PI))
}

/// Whether the closed shell `outer` geometrically encloses `inner`: the winding number of a
/// point of `inner` clearly off `outer`'s surface (the first triangle centroid not on it).
fn encloses(tris: &[Tri], outer: &Component, inner: &Component) -> bool {
    let boxed = (0..3).all(|k| {
        inner.lo[k] >= outer.lo[k] - PLATE_EPS_MM && inner.hi[k] <= outer.hi[k] + PLATE_EPS_MM
    });
    boxed
        && inner
            .tris
            .iter()
            .filter_map(|&k| winding(tris[k].centroid(), tris, &outer.tris))
            .map(f64::abs)
            .find(|w| (w - 0.5).abs() > 0.25)
            .is_some_and(|w| w > 0.5)
}

/// A 2D point in the XY plane.
type P2 = [f64; 2];

/// The part of triangle `p` inside the slab `z0 - eps <= z <= z0 + eps`, projected to XY: a
/// convex polygon of up to 5 vertices (collinear for vertical triangles, one point for a vertex
/// touch), empty when the triangle misses the slab.
fn slab_slice(p: &[V3; 3], z0: f64, eps: f64) -> Vec<P2> {
    let mut poly: Vec<V3> = p.to_vec();
    for (sign, bound) in [(1.0, z0 - eps), (-1.0, z0 + eps)] {
        let mut out = Vec::with_capacity(poly.len() + 1);
        for (i, &a) in poly.iter().enumerate() {
            let b = poly[(i + 1) % poly.len()];
            let (da, db) = (sign * (a[2] - bound), sign * (b[2] - bound));
            if da >= 0.0 {
                out.push(a);
            }
            if (da >= 0.0) != (db >= 0.0) {
                out.push(add(a, scale(sub(b, a), da / (da - db))));
            }
        }
        poly = out;
        if poly.is_empty() {
            break;
        }
    }
    poly.iter().map(|q| [q[0], q[1]]).collect()
}

/// The XY slices (see [`slab_slice`]) of the triangles `idx` of `tris` that meet the slab around
/// `z0`, each with its XY bounding box.
fn slices(tris: &[Tri], idx: &[usize], z0: f64, eps: f64) -> Vec<(Vec<P2>, P2, P2)> {
    idx.iter()
        .map(|&k| slab_slice(&tris[k].p, z0, eps))
        .filter(|s| !s.is_empty())
        .map(|s| {
            let lo = [0, 1].map(|d| s.iter().map(|q| q[d]).fold(f64::INFINITY, f64::min));
            let hi = [0, 1].map(|d| s.iter().map(|q| q[d]).fold(f64::NEG_INFINITY, f64::max));
            (s, lo, hi)
        })
        .collect()
}

fn cross2(o: P2, a: P2, b: P2) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

fn point_seg_dist(p: P2, a: P2, b: P2) -> f64 {
    let ab = [b[0] - a[0], b[1] - a[1]];
    let len2 = ab[0] * ab[0] + ab[1] * ab[1];
    let t = if len2 > 0.0 {
        (((p[0] - a[0]) * ab[0] + (p[1] - a[1]) * ab[1]) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p[0] - a[0] - t * ab[0]).hypot(p[1] - a[1] - t * ab[1])
}

/// Distance between segments `a0 a1` and `b0 b1` (either may be a point).
fn seg_dist(a0: P2, a1: P2, b0: P2, b1: P2) -> f64 {
    let (d1, d2) = (cross2(a0, a1, b0), cross2(a0, a1, b1));
    let (d3, d4) = (cross2(b0, b1, a0), cross2(b0, b1, a1));
    if d1 * d2 < 0.0 && d3 * d4 < 0.0 {
        return 0.0;
    }
    point_seg_dist(a0, b0, b1)
        .min(point_seg_dist(a1, b0, b1))
        .min(point_seg_dist(b0, a0, a1))
        .min(point_seg_dist(b1, a0, a1))
}

/// Whether `p` lies inside the convex polygon `poly` (either winding; never for degenerate ones,
/// whose edges [`convex_near`] tests directly).
fn in_convex(p: P2, poly: &[P2]) -> bool {
    if poly.len() < 3 {
        return false;
    }
    let area2: f64 = (1..poly.len() - 1)
        .map(|i| cross2(poly[0], poly[i], poly[i + 1]))
        .sum();
    let scale2 = poly
        .iter()
        .map(|q| (q[0] - poly[0][0]).abs() + (q[1] - poly[0][1]).abs())
        .fold(0.0, f64::max);
    if area2.abs() <= 1e-12 * scale2 * scale2 {
        return false;
    }
    (0..poly.len()).all(|i| area2.signum() * cross2(poly[i], poly[(i + 1) % poly.len()], p) >= 0.0)
}

/// Whether convex polygons (or segments, or points) `a` and `b` are within `eps` of each other.
fn convex_near(a: &[P2], b: &[P2], eps: f64) -> bool {
    if in_convex(a[0], b) || in_convex(b[0], a) {
        return true;
    }
    let edges = |s: &[P2]| -> Vec<(P2, P2)> {
        (0..s.len()).map(|i| (s[i], s[(i + 1) % s.len()])).collect()
    };
    let eb = edges(b);
    edges(a)
        .iter()
        .any(|&(a0, a1)| eb.iter().any(|&(b0, b1)| seg_dist(a0, a1, b0, b1) <= eps))
}

/// Whether supported component `s` touches `c` at `c`'s lowest level `z0`, so `c` rests on it:
/// some slice of `s` in the slab `z0 +- PLATE_EPS_MM` is within `PLATE_EPS_MM` (in XY) of a slice
/// of `c` there (its actual bottom footprint). Flat, edge and point contacts count; sloped or
/// vertical walls that merely span `z0` beside `c` (e.g. a diagonal through-hole) do not.
fn rests_on(s: &Component, s_tris: &[Tri], c: &Component, c_tris: &[Tri]) -> bool {
    let (z0, eps) = (c.lo[2], PLATE_EPS_MM);
    let overlaps = |alo: P2, ahi: P2, blo: P2, bhi: P2| {
        (0..2).all(|d| alo[d] <= bhi[d] + eps && blo[d] <= ahi[d] + eps)
    };
    let (clo, chi) = ([c.lo[0], c.lo[1]], [c.hi[0], c.hi[1]]);
    if !overlaps([s.lo[0], s.lo[1]], [s.hi[0], s.hi[1]], clo, chi)
        || s.lo[2] > z0 + eps
        || s.hi[2] < z0 - eps
    {
        return false;
    }
    let ss = slices(s_tris, &s.tris, z0, eps);
    let ss: Vec<_> = ss
        .into_iter()
        .filter(|(_, lo, hi)| overlaps(*lo, *hi, clo, chi))
        .collect();
    if ss.is_empty() {
        return false;
    }
    let cs = slices(c_tris, &c.tris, z0, eps);
    ss.iter().any(|(sp, slo, shi)| {
        cs.iter()
            .any(|(cp, clo, chi)| overlaps(*slo, *shi, *clo, *chi) && convex_near(sp, cp, eps))
    })
}

/// Mesh-integrity findings for one part; returns its components (global indices from `base`).
fn check_topology(
    base: usize,
    pi: usize,
    part: &MeshPart,
    tris: &[Tri],
    degenerate: &[usize],
    findings: &mut Vec<Finding>,
) -> Vec<Component> {
    let name = part.name.as_str();
    if let Some(&i) = degenerate.first() {
        let at = part.triangles[i]
            .iter()
            .filter_map(|&v| part.vertices.get(v))
            .find(|p| p.iter().all(|c| c.is_finite()))
            .copied();
        findings.push(finding(
            "degenerate_triangles",
            "error",
            name,
            at,
            Some(degenerate.len() as f64),
            Some(0.0),
            "zero-area, non-finite or out-of-range triangles; rebuild the part from clean solids",
        ));
    }
    // Edge use: [forward (a<b), backward] traversal counts per undirected edge.
    let mut edges: BTreeMap<(usize, usize), [u32; 2]> = BTreeMap::new();
    for t in tris {
        for k in 0..3 {
            let (a, b) = (t.v[k], t.v[(k + 1) % 3]);
            let e = edges.entry((a.min(b), a.max(b))).or_insert([0, 0]);
            e[usize::from(a > b)] += 1;
        }
    }
    let point = |v: usize| part.vertices[v];
    let mid = |e: (usize, usize)| scale(add(point(e.0), point(e.1)), 0.5);
    let (mut boundary, mut nonman, mut flipped) = (Vec::new(), Vec::new(), Vec::new());
    for (&e, c) in &edges {
        match c[0] + c[1] {
            1 => boundary.push(e),
            2 if c[0] != 1 => flipped.push(e),
            n if n > 2 => nonman.push(e),
            _ => {}
        }
    }
    for (list, rule, hint) in [
        (
            &boundary,
            "not_watertight",
            "open edges: close the surface so it bounds a solid",
        ),
        (
            &nonman,
            "non_manifold",
            "edges shared by more than two faces: separate or union the touching bodies",
        ),
        (
            &flipped,
            "inconsistent_winding",
            "neighbouring faces disagree on orientation: flip the reversed faces",
        ),
    ] {
        if let Some(&e) = list.first() {
            findings.push(finding(
                rule,
                "error",
                name,
                Some(mid(e)),
                Some(list.len() as f64),
                Some(0.0),
                hint,
            ));
        }
    }

    // Connected components over vertices.
    let mut parent: Vec<usize> = (0..part.vertices.len()).collect();
    for t in tris {
        for k in 1..3 {
            let (a, b) = (
                union_find_root(&mut parent, t.v[0]),
                union_find_root(&mut parent, t.v[k]),
            );
            if a != b {
                parent[a.max(b)] = a.min(b);
            }
        }
    }
    struct Acc {
        lo: V3,
        hi: V3,
        low_point: V3,
        volume: f64,
        faces: usize,
        verts: std::collections::BTreeSet<usize>,
        edges: usize,
        open: bool,
        tris: Vec<usize>,
    }
    let mut comps: BTreeMap<usize, Acc> = BTreeMap::new();
    for (ti, t) in tris.iter().enumerate() {
        let r = union_find_root(&mut parent, t.v[0]);
        let a = comps.entry(r).or_insert_with(|| Acc {
            lo: [f64::INFINITY; 3],
            hi: [f64::NEG_INFINITY; 3],
            low_point: t.p[0],
            volume: 0.0,
            faces: 0,
            verts: Default::default(),
            edges: 0,
            open: false,
            tris: Vec::new(),
        });
        a.tris.push(ti);
        for (k, p) in t.p.iter().enumerate() {
            for d in 0..3 {
                a.lo[d] = a.lo[d].min(p[d]);
                a.hi[d] = a.hi[d].max(p[d]);
            }
            if p[2] < a.low_point[2] {
                a.low_point = *p;
            }
            a.verts.insert(t.v[k]);
        }
        a.volume += dot(t.p[0], cross(t.p[1], t.p[2])) / 6.0;
        a.faces += 1;
    }
    for (&e, c) in &edges {
        let r = union_find_root(&mut parent, e.0);
        if let Some(a) = comps.get_mut(&r) {
            a.edges += 1;
            if c[0] + c[1] != 2 || c[0] != 1 {
                a.open = true;
            }
        }
    }
    let mut out: Vec<Component> = Vec::new();
    for a in comps.values() {
        let closed = !a.open;
        let euler = a.verts.len() as i64 - a.edges as i64 + a.faces as i64;
        if closed && euler % 2 != 0 {
            findings.push(finding(
                "bad_euler",
                "error",
                name,
                Some(a.low_point),
                Some(euler as f64),
                Some(2.0),
                "closed shell with an odd Euler characteristic V-E+F: the surface is not a valid solid",
            ));
        }
        out.push(Component {
            part: pi,
            lo: a.lo,
            hi: a.hi,
            volume: a.volume,
            closed,
            low_point: a.low_point,
            cavity: false,
            tris: a.tris.clone(),
            enclosers: Vec::new(),
        });
    }
    // A shell inside an odd number of closed shells of the same part is a void (a solid island
    // in a void is inside two); open shells enclose nothing. A void's negative volume is correct
    // orientation, a free shell's is not.
    let enclosers: Vec<Vec<usize>> = (0..out.len())
        .map(|i| {
            (0..out.len())
                .filter(|&j| j != i && out[j].closed && encloses(tris, &out[j], &out[i]))
                .map(|j| base + j)
                .collect()
        })
        .collect();
    for (c, e) in out.iter_mut().zip(enclosers) {
        c.cavity = e.len() % 2 == 1;
        c.enclosers = e;
    }
    for c in &out {
        let inverted = if c.cavity {
            c.volume > 0.0
        } else {
            c.volume < 0.0
        };
        if c.closed && inverted {
            findings.push(finding(
                "inverted_shell",
                "error",
                name,
                Some(c.low_point),
                Some(c.volume),
                Some(0.0),
                "the shell is inside out (normals point inward): reverse its triangle winding",
            ));
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// BVH for thin-wall rays.

struct Node {
    lo: V3,
    hi: V3,
    /// Leaf: `(start, count)` into the index list; inner: `count == 0` and `start` is the right
    /// child (left child is the next node).
    start: usize,
    count: usize,
}

struct Bvh {
    nodes: Vec<Node>,
    idx: Vec<usize>,
}

const LEAF: usize = 4;

impl Bvh {
    fn build(tris: &[Tri]) -> Self {
        let mut b = Bvh {
            nodes: Vec::with_capacity(tris.len() * 2 / LEAF + 1),
            idx: (0..tris.len()).collect(),
        };
        let cents: Vec<V3> = tris.iter().map(Tri::centroid).collect();
        if !tris.is_empty() {
            b.split(tris, &cents, 0, tris.len());
        }
        b
    }

    fn split(&mut self, tris: &[Tri], cents: &[V3], start: usize, end: usize) {
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        let (mut clo, mut chi) = (lo, hi);
        for &i in &self.idx[start..end] {
            for p in &tris[i].p {
                for k in 0..3 {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
            }
            for k in 0..3 {
                clo[k] = clo[k].min(cents[i][k]);
                chi[k] = chi[k].max(cents[i][k]);
            }
        }
        let node = self.nodes.len();
        self.nodes.push(Node {
            lo,
            hi,
            start,
            count: end - start,
        });
        if end - start <= LEAF {
            return;
        }
        let axis = (0..3)
            .max_by(|&a, &b| (chi[a] - clo[a]).total_cmp(&(chi[b] - clo[b])))
            .unwrap_or(0);
        let mid = (start + end) / 2;
        self.idx[start..end].select_nth_unstable_by(mid - start, |&a, &b| {
            cents[a][axis].total_cmp(&cents[b][axis]).then(a.cmp(&b))
        });
        self.split(tris, cents, start, mid);
        let right = self.nodes.len();
        self.split(tris, cents, mid, end);
        self.nodes[node].start = right;
        self.nodes[node].count = 0;
    }

    /// Nearest triangle other than `skip` hit by the ray `o + t d` with `t > tmin`.
    fn nearest(&self, tris: &[Tri], o: V3, d: V3, tmin: f64, skip: usize) -> Option<(usize, f64)> {
        if self.nodes.is_empty() {
            return None;
        }
        let inv = d.map(|c| 1.0 / c);
        let mut best: Option<(usize, f64)> = None;
        let mut stack = vec![0usize];
        while let Some(n) = stack.pop() {
            let node = &self.nodes[n];
            let tmax = best.map_or(f64::INFINITY, |b| b.1);
            if !slab(node.lo, node.hi, o, inv, tmax) {
                continue;
            }
            if node.count > 0 {
                for &i in &self.idx[node.start..node.start + node.count] {
                    if i == skip {
                        continue;
                    }
                    if let Some(t) = ray_tri(o, d, &tris[i].p)
                        && t > tmin
                        && best.is_none_or(|b| t < b.1 || (t == b.1 && i < b.0))
                    {
                        best = Some((i, t));
                    }
                }
            } else {
                stack.push(node.start);
                stack.push(n + 1);
            }
        }
        best
    }
}

fn slab(lo: V3, hi: V3, o: V3, inv: V3, tmax: f64) -> bool {
    let (mut t0, mut t1) = (0.0f64, tmax);
    for k in 0..3 {
        let a = (lo[k] - PLATE_EPS_MM - o[k]) * inv[k];
        let b = (hi[k] + PLATE_EPS_MM - o[k]) * inv[k];
        let (a, b) = if a.is_nan() || b.is_nan() {
            // Ray parallel to the slab with the origin on its plane.
            (f64::NEG_INFINITY, f64::INFINITY)
        } else {
            (a.min(b), a.max(b))
        };
        t0 = t0.max(a);
        t1 = t1.min(b);
        if t0 > t1 {
            return false;
        }
    }
    true
}

/// Möller–Trumbore ray/triangle intersection (two-sided); returns `t`.
fn ray_tri(o: V3, d: V3, p: &[V3; 3]) -> Option<f64> {
    let e1 = sub(p[1], p[0]);
    let e2 = sub(p[2], p[0]);
    let h = cross(d, e2);
    let a = dot(e1, h);
    if a.abs() < 1e-14 {
        return None;
    }
    let f = 1.0 / a;
    let s = sub(o, p[0]);
    let u = f * dot(s, h);
    if !(-1e-9..=1.0 + 1e-9).contains(&u) {
        return None;
    }
    let q = cross(s, e1);
    let v = f * dot(d, q);
    if v < -1e-9 || u + v > 1.0 + 1e-9 {
        return None;
    }
    Some(f * dot(e2, q))
}

// ---------------------------------------------------------------------------------------------

/// Runs every print check on `parts` (one part or an assembly placed on a shared build plate).
pub fn check_meshes(
    parts: &[MeshPart],
    opts: &PrintCheckOptions,
) -> Result<PrintReport, ModelError> {
    opts.validate()?;
    if parts.is_empty() {
        return Err(ModelError::new(ErrorCode::BadArgument, "no parts to check")
            .with_hint("create one with eval first"));
    }
    let mut findings = Vec::new();
    let mut data = Vec::with_capacity(parts.len());
    let mut comps = Vec::new();
    for (pi, part) in parts.iter().enumerate() {
        let mut tris = Vec::with_capacity(part.triangles.len());
        let mut degenerate = Vec::new();
        for (i, t) in part.triangles.iter().enumerate() {
            let ok_idx = t.iter().all(|&v| v < part.vertices.len())
                && t[0] != t[1]
                && t[1] != t[2]
                && t[0] != t[2];
            if !ok_idx {
                degenerate.push(i);
                continue;
            }
            let p = t.map(|v| part.vertices[v]);
            if p.iter().flatten().any(|c| !c.is_finite()) {
                degenerate.push(i);
                continue;
            }
            let nrm = cross(sub(p[1], p[0]), sub(p[2], p[0]));
            let a2 = norm(nrm);
            if a2 <= DEGENERATE_AREA2_MM2 || !a2.is_finite() {
                degenerate.push(i);
                continue;
            }
            tris.push(Tri {
                v: *t,
                p,
                n: scale(nrm, 1.0 / a2),
                area: 0.5 * a2,
            });
        }
        if tris.is_empty() {
            findings.push(finding(
                "empty_mesh",
                "error",
                &part.name,
                None,
                None,
                None,
                "the part has no usable triangles",
            ));
        }
        comps.extend(check_topology(
            comps.len(),
            pi,
            part,
            &tris,
            &degenerate,
            &mut findings,
        ));
        data.push(PartData {
            name: &part.name,
            tris,
        });
    }

    // Global bounds.
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for t in data.iter().flat_map(|d| &d.tris) {
        for p in &t.p {
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
    }
    let has_geom = lo[0].is_finite();
    let bounds = if has_geom {
        [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]]
    } else {
        [0.0; 3]
    };
    let min_z = lo[2];
    let on_plate = |t: &Tri| t.p.iter().all(|p| p[2] <= min_z + PLATE_EPS_MM);

    // Overhangs.
    let limit_sin = opts.overhang_deg.to_radians().sin();
    let (mut oh_area, mut oh_count, mut worst) = (0.0, 0usize, 0.0f64);
    for d in &data {
        let (mut area, mut count, mut part_worst, mut at) = (0.0, 0usize, 0.0f64, None);
        for t in &d.tris {
            if t.n[2] >= 0.0 || on_plate(t) {
                continue;
            }
            let s = (-t.n[2]).clamp(0.0, 1.0);
            if s <= limit_sin + 1e-12 {
                continue;
            }
            let ang = s.asin().to_degrees();
            area += t.area;
            count += 1;
            if ang > part_worst + 1e-9 {
                part_worst = ang;
                at = Some(t.centroid());
            }
        }
        if count > 0 {
            findings.push(finding(
                "overhang",
                "warn",
                d.name,
                at,
                Some(part_worst),
                Some(opts.overhang_deg),
                format!(
                    "{count} faces ({area:.1} mm^2) overhang past {} deg: add supports, chamfer to the limit or reorient",
                    opts.overhang_deg
                ),
            ));
        }
        oh_area += area;
        oh_count += count;
        worst = worst.max(part_worst);
    }

    // Thin walls.
    let mut min_wall: Option<f64> = None;
    for d in &data {
        let bvh = Bvh::build(&d.tris);
        let mut part_min: Option<(f64, V3)> = None;
        for (i, t) in d.tris.iter().enumerate() {
            let c = t.centroid();
            let dir = scale(t.n, -1.0);
            if let Some((j, dist)) = bvh.nearest(&d.tris, c, dir, COPLANAR_EPS_MM, i)
                && dot(t.n, d.tris[j].n) < OPPOSING_DOT
                && part_min.is_none_or(|m| dist < m.0)
            {
                part_min = Some((dist, c));
            }
        }
        if let Some((w, at)) = part_min {
            min_wall = Some(min_wall.map_or(w, |m: f64| m.min(w)));
            if w < opts.min_wall_mm {
                findings.push(finding(
                    "thin_wall",
                    "warn",
                    d.name,
                    Some(at),
                    Some(w),
                    Some(opts.min_wall_mm),
                    "wall thinner than the nozzle can print reliably: thicken it or scale the part",
                ));
            }
        }
    }

    // Build volume.
    let whole = if parts.len() == 1 {
        parts[0].name.as_str()
    } else {
        ALL
    };
    if has_geom
        && let Some(k) = (0..3)
            .filter(|&k| bounds[k] > opts.build_volume_mm[k] + 1e-9)
            .max_by(|&a, &b| {
                (bounds[a] / opts.build_volume_mm[a])
                    .total_cmp(&(bounds[b] / opts.build_volume_mm[b]))
            })
    {
        findings.push(finding(
            "exceeds_build_volume",
            "error",
            whole,
            Some(hi),
            Some(bounds[k]),
            Some(opts.build_volume_mm[k]),
            format!(
                "{} extent exceeds the build volume: rotate, scale or split the model",
                ["x", "y", "z"][k]
            ),
        ));
    }

    // Bed contact.
    let contact: f64 = data
        .iter()
        .flat_map(|d| &d.tris)
        .filter(|t| t.n[2] < -0.99 && on_plate(t))
        .map(|t| t.area)
        .sum();
    if has_geom {
        let footprint = bounds[0] * bounds[1];
        let bottom = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5, lo[2]];
        if contact <= 1e-9 {
            findings.push(finding(
                "no_bed_contact",
                "warn",
                whole,
                Some(bottom),
                Some(0.0),
                None,
                "no flat face rests on the bed: add a flat base or a brim, or reorient",
            ));
        } else if contact < MIN_CONTACT_FRACTION * footprint
            || bounds[2] > MAX_HEIGHT_PER_CONTACT * contact.sqrt()
        {
            findings.push(finding(
                "low_bed_contact",
                "warn",
                whole,
                Some(bottom),
                Some(contact),
                Some(MIN_CONTACT_FRACTION * footprint),
                "little bed contact for the footprint or height: add a brim, widen the base or reorient",
            ));
        }
    }

    // Floating components: not on the plate and not touching a supported component from below.
    // A void is supported with the material around it, so islands can rest on its floor.
    let solid: Vec<usize> = (0..comps.len()).filter(|&i| !comps[i].cavity).collect();
    let mut supported: Vec<bool> = comps
        .iter()
        .map(|c| c.lo[2] <= min_z + PLATE_EPS_MM)
        .collect();
    loop {
        let mut changed = false;
        for i in 0..comps.len() {
            if supported[i] {
                continue;
            }
            let c = &comps[i];
            let rests = if c.cavity {
                // Only the innermost encloser (the most deeply nested one) holds the void: a void
                // inside a floating island is not supported by the material around that island.
                c.enclosers
                    .iter()
                    .copied()
                    .max_by_key(|&j| comps[j].enclosers.len())
                    .is_some_and(|j| supported[j])
            } else {
                (0..comps.len()).any(|j| {
                    j != i
                        && supported[j]
                        && rests_on(&comps[j], &data[comps[j].part].tris, c, &data[c.part].tris)
                })
            };
            if rests {
                supported[i] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut floating = 0;
    for &i in &solid {
        if supported[i] {
            continue;
        }
        floating += 1;
        let c = &comps[i];
        findings.push(finding(
            "floating_component",
            "error",
            data[c.part].name,
            Some(c.low_point),
            Some(c.lo[2] - min_z),
            Some(PLATE_EPS_MM),
            "a body floats above the bed with nothing under it: move it down to the bed, join it to the model, or plan supports",
        ));
    }

    sort_findings(&mut findings);
    let printable = !findings.iter().any(|f| f.severity == "error");
    let rule = |r: &str| findings.iter().any(|f| f.rule == r);
    Ok(PrintReport {
        printable,
        watertight: !rule("not_watertight") && !rule("degenerate_triangles") && !rule("empty_mesh"),
        manifold: !rule("non_manifold") && !rule("inconsistent_winding") && !rule("bad_euler"),
        overhang_area_mm2: oh_area,
        overhang_triangles: oh_count,
        worst_overhang_deg: worst,
        min_wall_mm: min_wall,
        bed_contact_area_mm2: contact,
        bounds_mm: bounds,
        build_volume_mm: opts.build_volume_mm,
        component_count: comps.len(),
        floating_components: floating,
        findings,
    })
}

/// `inspect what=print`: checks `part` (default: every part, as one assembly on the plate).
pub fn check_session(
    session: &ModelSession,
    part: Option<&str>,
    opts: &PrintCheckOptions,
) -> Result<JsonValue, ModelError> {
    opts.validate()?;
    let names = match part {
        Some(p) => vec![p.to_string()],
        None => session.part_names(),
    };
    let meshes = names
        .iter()
        .filter_map(|n| {
            session
                .part(n)
                .map(|p| crate::threemf::body_mesh(n, &p.body))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if meshes.is_empty() {
        return Err(
            ModelError::new(ErrorCode::UnknownName, "the session has no parts")
                .with_hint("create one with eval first"),
        );
    }
    let mut v = check_meshes(&meshes, opts)?.to_json();
    if let JsonValue::Object(m) = &mut v {
        m.insert("rev".into(), JsonValue::Int(session.rev() as i64));
        m.insert(
            "parts".into(),
            JsonValue::Array(names.into_iter().map(JsonValue::String).collect()),
        );
        m.insert(
            "limits".into(),
            json_obj(vec![
                ("overhang_deg", num(opts.overhang_deg, 3)),
                ("min_wall_mm", num(opts.min_wall_mm, 3)),
            ]),
        );
    }
    Ok(v)
}
