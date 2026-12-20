//! Localized CSG: booleans that only touch the triangles near the other operand.
//!
//! Each operand's triangles are partitioned against the overlap of the two bounding boxes
//! (padded by [`pad_for`]): a triangle is in *contact* when its padded box meets the padded box
//! of some triangle of the other operand (sort-and-sweep over the overlap window), and *active*
//! when it shares a vertex with a contact triangle (a one-ring safety margin). Everything else
//! is *far*: it cannot meet the other surface, so each edge-connected far component lies wholly
//! inside or outside the other solid and is kept or dropped wholesale after one exact ray-parity
//! test of a representative triangle (`mesh_kernel::classify`). Kept far triangles are emitted
//! with their original coordinates and winding (reversed only where the boolean flips them).
//!
//! The active subsets are cut with `mesh_kernel`'s exact triangle intersection and constrained
//! splitting, and the split pieces are classified against the full other solid. Cut points land
//! only where the other surface crosses a triangle, and a far triangle never meets that surface,
//! so no Steiner vertex can land on a far/active edge: the seam stays on original edges and the
//! result conforms without T-junction repair. Faces are emitted in `mesh_kernel::boolean`'s
//! order, so the exact local result is bit-identical to the full exact boolean.
//!
//! When the exact kernel refuses (near-coincident or tangent faces), the localized BSP path
//! (`csg::boolean_local`) runs on every operand size; whenever it cannot keep the far edges intact
//! the full BSP runs. Disjoint boxes and nested operands (no contact at all) never split anything.
//!
//! Every result that cut something must be a closed solid whose shells do not touch: shells that
//! meet at a point or along a line (zero-volume contact) are refused with the same structured
//! error wherever the contact lands (face interior, edge or vertex), see [`touching_shells`].

use std::cell::Cell;

use mesh_kernel::classify::{Side, classify_faces, classify_regions};
use mesh_kernel::halfedge::Mesh;
use mesh_kernel::intersect::{TaggedIntersection, intersect_triangles_tagged};
use mesh_kernel::split::split_faces_tagged;
use mesh_kernel::vec3::Vec3;

use super::csg;
use super::mesh::{self, BoolKind};
use crate::error::{ErrorCode, ModelError};

type P = [f64; 3];

/// Absolute contact padding (mm): ten times the BSP weld tolerance.
const PAD_ABS: f64 = 1e-5;
/// Relative contact padding (fraction of the largest coordinate magnitude).
const PAD_REL: f64 = 1e-9;
/// Triangles at or below this area (mm^2) cannot represent a far component.
const REP_AREA: f64 = 1e-12;
/// Coordinates beyond this magnitude (mm) are not localized: the BSP weld tolerance (1e-6 mm)
/// is then below a few ulps and seam checks cannot be certified, so the full boolean runs.
const LOCAL_MAX_COORD: f64 = 1e9;
/// Distance (mm) at which two result shells count as touching: the BSP weld tolerance.
const TOUCH: f64 = 1e-6;

/// Which path produced a localized boolean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CsgPath {
    /// The full (non-localized) boolean: exact kernel, then BSP fallback.
    #[default]
    Full,
    /// Bounding boxes are disjoint: concatenate, keep A, or empty.
    Disjoint,
    /// Boxes overlap but no triangles are in contact: components kept or dropped wholesale.
    Nested,
    /// Exact intersection and splitting on the active subsets only.
    LocalExact,
    /// BSP clipping of the active subsets only (coplanar or touching contact).
    LocalBsp,
}

/// Localization counters of one boolean (triangle counts are per operand).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CsgStats {
    pub path: CsgPath,
    pub disjoint_fast_path: bool,
    pub a_triangles: usize,
    pub b_triangles: usize,
    /// Triangles within the padded contact band or its one-ring margin.
    pub a_active: usize,
    pub b_active: usize,
    /// Far triangles emitted verbatim.
    pub a_far_kept: usize,
    pub b_far_kept: usize,
    /// Far triangles dropped wholesale.
    pub a_far_dropped: usize,
    pub b_far_dropped: usize,
}

thread_local! {
    static LAST: Cell<Option<CsgStats>> = const { Cell::new(None) };
}

/// Stats of the last triangle boolean evaluated on this thread (for tests and diagnostics);
/// `None` when it failed.
pub fn last_stats() -> Option<CsgStats> {
    LAST.with(Cell::get)
}

pub(super) fn set_last(stats: CsgStats) {
    LAST.with(|c| c.set(Some(stats)));
}

pub(super) fn clear_last() {
    LAST.with(|c| c.set(None));
}

/// The full boolean: `mesh_kernel::boolean` (exact predicates) first; when it refuses a coplanar
/// or touching configuration, the BSP polygon CSG handles it. Results whose shells touch are
/// refused (see [`touching_shells`]).
pub fn boolean_full(a: &Mesh, b: &Mesh, kind: BoolKind) -> Result<Mesh, ModelError> {
    match mesh::boolean_op(a, b, kind) {
        Ok(m) => checked(m, kind),
        Err(first) => bsp_fallback(a, b, kind, &first),
    }
}

/// The full BSP after the exact kernel refused with `first`.
fn bsp_fallback(
    a: &Mesh,
    b: &Mesh,
    kind: BoolKind,
    first: &ModelError,
) -> Result<Mesh, ModelError> {
    csg::boolean(a, b, kind)
        .and_then(|m| checked(m, kind))
        .map_err(|second| {
            ModelError::new(
                ErrorCode::KernelError,
                format!("{}; coplanar fallback: {}", first.message, second.message),
            )
            .with_hint(second.hint.or(first.hint.clone()).unwrap_or_default())
        })
}

/// `m` unless two of its shells touch.
fn checked(m: Mesh, kind: BoolKind) -> Result<Mesh, ModelError> {
    if touching_shells(&m) {
        return Err(ModelError::new(
            ErrorCode::KernelError,
            format!("{}: result shells touch with zero volume", kind.name()),
        )
        .with_hint("operands that touch only along an edge or at a point give non-manifold results; overlap them"));
    }
    Ok(m)
}

/// Contact padding (mm) for operands whose coordinates reach `max_abs`.
pub fn pad_for(max_abs: f64) -> f64 {
    PAD_ABS + PAD_REL * max_abs
}

fn empty(kind: BoolKind) -> ModelError {
    ModelError::new(
        ErrorCode::KernelError,
        format!("{} produced an empty result", kind.name()),
    )
    .with_hint("the operands do not overlap")
}

fn points(m: &Mesh) -> Option<Vec<P>> {
    let v: Vec<P> = m.vertices.iter().map(|p| [p.x, p.y, p.z]).collect();
    v.iter().flatten().all(|c| c.is_finite()).then_some(v)
}

fn bounds(pts: &[P], tris: &[[usize; 3]]) -> (P, P) {
    let mut lo = [f64::INFINITY; 3];
    let mut hi = [f64::NEG_INFINITY; 3];
    for t in tris {
        for &i in t {
            for k in 0..3 {
                lo[k] = lo[k].min(pts[i][k]);
                hi[k] = hi[k].max(pts[i][k]);
            }
        }
    }
    (lo, hi)
}

fn tri_box(pts: &[P], t: [usize; 3], pad: f64) -> (P, P) {
    let mut lo = pts[t[0]];
    let mut hi = pts[t[0]];
    for &i in &t[1..] {
        for k in 0..3 {
            lo[k] = lo[k].min(pts[i][k]);
            hi[k] = hi[k].max(pts[i][k]);
        }
    }
    (lo.map(|c| c - pad), hi.map(|c| c + pad))
}

fn boxes_meet(a: &(P, P), b: &(P, P)) -> bool {
    (0..3).all(|k| a.0[k] <= b.1[k] && b.0[k] <= a.1[k])
}

/// Sorted, unique `(face_a, face_b)` pairs whose padded boxes meet, among faces whose padded
/// box meets the `window`. Sort-and-sweep along x; deterministic.
fn contact_pairs(
    pa: &[P],
    ta: &[[usize; 3]],
    pb: &[P],
    tb: &[[usize; 3]],
    window: &(P, P),
    pad: f64,
) -> Vec<(usize, usize)> {
    let collect = |pts: &[P], tris: &[[usize; 3]], side: u8| {
        tris.iter()
            .enumerate()
            .map(|(i, &t)| (tri_box(pts, t, pad), side, i))
            .filter(|(bx, _, _)| boxes_meet(bx, window))
            .collect::<Vec<_>>()
    };
    let mut items = collect(pa, ta, 0);
    items.extend(collect(pb, tb, 1));
    items.sort_by(|x, y| {
        x.0.0[0]
            .total_cmp(&y.0.0[0])
            .then(x.1.cmp(&y.1))
            .then(x.2.cmp(&y.2))
    });
    let mut open: [Vec<usize>; 2] = [Vec::new(), Vec::new()];
    let mut pairs = Vec::new();
    for (idx, (bx, side, face)) in items.iter().enumerate() {
        let other = usize::from(1 - *side);
        open[other].retain(|&j| items[j].0.1[0] >= bx.0[0]);
        for &j in &open[other] {
            if boxes_meet(bx, &items[j].0) {
                let f = items[j].2;
                pairs.push(if *side == 0 { (*face, f) } else { (f, *face) });
            }
        }
        open[usize::from(*side)].push(idx);
    }
    pairs.sort_unstable();
    pairs.dedup();
    pairs
}

/// Contact faces plus every face sharing a vertex with one.
fn ring(tris: &[[usize; 3]], nverts: usize, contact: &[bool]) -> Vec<bool> {
    let mut hot = vec![false; nverts];
    for (t, &c) in tris.iter().zip(contact) {
        if c {
            t.iter().for_each(|&v| hot[v] = true);
        }
    }
    tris.iter().map(|t| t.iter().any(|&v| hot[v])).collect()
}

/// Edge-connected components of the far faces (`!active`); `None` for active faces.
fn far_components(m: &Mesh, active: &[bool]) -> (Vec<Option<usize>>, usize) {
    let mut comp = vec![None; m.faces.len()];
    let mut count = 0;
    for seed in 0..m.faces.len() {
        if active[seed] || comp[seed].is_some() {
            continue;
        }
        comp[seed] = Some(count);
        let mut stack = vec![seed];
        while let Some(f) = stack.pop() {
            let mut h = m.faces[f];
            for _ in 0..3 {
                let he = &m.halfedges[h];
                if let Some(tw) = he.twin {
                    let g = m.halfedges[tw].face;
                    if !active[g] && comp[g].is_none() {
                        comp[g] = Some(count);
                        stack.push(g);
                    }
                }
                h = he.next;
            }
        }
        count += 1;
    }
    (comp, count)
}

/// Triangle area, overflow-safe: the cross product is taken of edge vectors scaled to unit
/// magnitude, so huge finite coordinates give a finite (or `+inf`, never NaN) area.
fn area(pts: &[P], t: [usize; 3]) -> f64 {
    let (a, b, c) = (pts[t[0]], pts[t[1]], pts[t[2]]);
    let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let su = u.iter().fold(0.0_f64, |m, x| m.max(x.abs()));
    let sv = v.iter().fold(0.0_f64, |m, x| m.max(x.abs()));
    if !(su > 0.0 && sv > 0.0) {
        return 0.0;
    }
    let (u, v) = (u.map(|x| x / su), v.map(|x| x / sv));
    let n = [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ];
    0.5 * (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt() * su * sv
}

/// Inside/outside of each far component against `solid`, by one representative per component
/// (its lowest-index non-degenerate face). `None` when some component has no usable face or a
/// representative reports a boundary contact (which a far face cannot have).
fn classify_far(
    pts: &[P],
    tris: &[[usize; 3]],
    comp: &[Option<usize>],
    count: usize,
    solid: &Mesh,
) -> Option<Vec<bool>> {
    let mut rep = vec![None; count];
    for (f, c) in comp.iter().enumerate() {
        if let Some(c) = *c
            && rep[c].is_none()
            && area(pts, tris[f]) > REP_AREA
        {
            rep[c] = Some(f);
        }
    }
    let mut verts = Vec::with_capacity(count * 3);
    let mut faces = Vec::with_capacity(count);
    for r in &rep {
        let f = (*r)?;
        let base = verts.len();
        for &i in &tris[f] {
            verts.push(Vec3::new(pts[i][0], pts[i][1], pts[i][2]));
        }
        faces.push([base, base + 1, base + 2]);
    }
    if faces.is_empty() {
        return Some(Vec::new());
    }
    let probe = Mesh::from_triangles(verts, &faces).ok()?;
    classify_faces(&probe, solid)
        .into_iter()
        .map(|s| match s {
            Side::Inside => Some(true),
            Side::Outside => Some(false),
            Side::OnBoundarySame | Side::OnBoundaryOpposite => None,
        })
        .collect()
}

/// Fate of a far (wholly inside or outside) component: `Some(reverse)` keeps it.
fn keep_far(kind: BoolKind, is_a: bool, inside: bool) -> Option<bool> {
    match (kind, is_a, inside) {
        (BoolKind::Union, _, false) | (BoolKind::Cut, true, false) => Some(false),
        (BoolKind::Intersect, _, true) => Some(false),
        (BoolKind::Cut, false, true) => Some(true),
        _ => None,
    }
}

/// Fate of a split active face by side, mirroring `mesh_kernel::boolean`'s keep table.
fn keep_side(kind: BoolKind, is_a: bool, side: Side) -> Option<bool> {
    match (kind, is_a, side) {
        (BoolKind::Union, true, Side::Outside | Side::OnBoundarySame)
        | (BoolKind::Union, false, Side::Outside)
        | (BoolKind::Intersect, true, Side::Inside | Side::OnBoundarySame)
        | (BoolKind::Intersect, false, Side::Inside)
        | (BoolKind::Cut, true, Side::Outside | Side::OnBoundaryOpposite) => Some(false),
        (BoolKind::Cut, false, Side::Inside) => Some(true),
        _ => None,
    }
}

/// One operand's partition.
struct Part {
    pts: Vec<P>,
    tris: Vec<[usize; 3]>,
    active: Vec<bool>,
    /// Kept far faces and their triangles (original vertex indices, final winding), in order.
    far: Vec<(usize, [usize; 3])>,
    far_dropped: usize,
}

/// Mesh builder that welds by exact (canonical-zero) coordinates only.
#[derive(Default)]
struct Out {
    verts: Vec<Vec3>,
    index: std::collections::HashMap<[u64; 3], usize>,
    tris: Vec<[usize; 3]>,
}

impl Out {
    fn id(&mut self, p: P) -> usize {
        let p = p.map(|c| if c == 0.0 { 0.0 } else { c });
        *self.index.entry(p.map(f64::to_bits)).or_insert_with(|| {
            self.verts.push(Vec3::new(p[0], p[1], p[2]));
            self.verts.len() - 1
        })
    }

    fn tri(&mut self, t: [P; 3]) {
        let t = t.map(|p| self.id(p));
        self.tris.push(t);
    }

    fn finish(self, kind: BoolKind) -> Result<Mesh, ModelError> {
        if self.tris.is_empty() {
            return Err(empty(kind));
        }
        let m = Mesh::from_triangles(self.verts, &self.tris).map_err(|e| {
            ModelError::new(
                ErrorCode::KernelError,
                format!("{}: result mesh rejected: {e}", kind.name()),
            )
        })?;
        if !m.is_watertight() {
            return Err(ModelError::new(
                ErrorCode::KernelError,
                format!("{}: result is not a closed manifold solid", kind.name()),
            ));
        }
        Ok(m)
    }
}

/// Submesh of the active faces (vertex order of each triangle preserved) and its face map.
fn active_mesh(p: &Part) -> Result<(Mesh, Vec<usize>), ModelError> {
    let mut remap = vec![usize::MAX; p.pts.len()];
    let mut verts = Vec::new();
    let mut tris = Vec::new();
    let mut faces = Vec::new();
    for (f, t) in p.tris.iter().enumerate() {
        if !p.active[f] {
            continue;
        }
        tris.push(t.map(|i| {
            if remap[i] == usize::MAX {
                remap[i] = verts.len();
                verts.push(Vec3::new(p.pts[i][0], p.pts[i][1], p.pts[i][2]));
            }
            remap[i]
        }));
        faces.push(f);
    }
    let m = Mesh::from_triangles(verts, &tris)
        .map_err(|e| ModelError::new(ErrorCode::KernelError, format!("active subset: {e}")))?;
    Ok((m, faces))
}

fn refused(what: &str, e: impl std::fmt::Display) -> ModelError {
    ModelError::new(ErrorCode::KernelError, format!("localized {what}: {e}"))
}

/// Exact localized boolean on the active subsets.
fn local_exact(
    a: &Mesh,
    b: &Mesh,
    pa: &Part,
    pb: &Part,
    pairs: &[(usize, usize)],
    kind: BoolKind,
) -> Result<Mesh, ModelError> {
    let (sa, fa) = active_mesh(pa)?;
    let (sb, fb) = active_mesh(pb)?;
    let mut local_a = vec![usize::MAX; pa.tris.len()];
    fa.iter().enumerate().for_each(|(l, &g)| local_a[g] = l);
    let mut local_b = vec![usize::MAX; pb.tris.len()];
    fb.iter().enumerate().for_each(|(l, &g)| local_b[g] = l);
    let mut cuts_a = vec![Vec::new(); fa.len()];
    let mut cuts_b = vec![Vec::new(); fb.len()];
    let v3 = |pts: &[P], t: [usize; 3]| t.map(|i| Vec3::new(pts[i][0], pts[i][1], pts[i][2]));
    for &(i, j) in pairs {
        // Same candidate set as `mesh_kernel::boolean`: unpadded, touching boxes.
        if !boxes_meet(
            &tri_box(&pa.pts, pa.tris[i], 0.0),
            &tri_box(&pb.pts, pb.tris[j], 0.0),
        ) {
            continue;
        }
        let cut = intersect_triangles_tagged(v3(&pa.pts, pa.tris[i]), v3(&pb.pts, pb.tris[j]))
            .map_err(|e| refused("intersect", e))?;
        if cut != TaggedIntersection::None {
            cuts_b[local_b[j]].push(cut.swapped());
            cuts_a[local_a[i]].push(cut);
        }
    }
    let (split_a, seams_a) = split_faces_tagged(&sa, &cuts_a).map_err(|e| refused("split", e))?;
    let (split_b, seams_b) = split_faces_tagged(&sb, &cuts_b).map_err(|e| refused("split", e))?;
    let sides_a = classify_regions(&split_a, &seams_a, b);
    let sides_b = classify_regions(&split_b, &seams_b, a);
    // Emit in `mesh_kernel::boolean`'s order (each operand's faces in order, the pieces of a
    // split face in place of it), so results match the full exact boolean bit for bit. The split
    // keeps each face's pieces contiguous and in face order; their areas mark where a face ends.
    // Ordering only affects triangle order, never geometry: every piece is emitted exactly once.
    let mut out = Out::default();
    for (part, split, sides, subs, is_a) in [
        (pa, &split_a, sides_a, &fa, true),
        (pb, &split_b, sides_b, &fb, false),
    ] {
        let (v, faces) = split.to_triangles();
        let v: Vec<P> = v.iter().map(|p| [p.x, p.y, p.z]).collect();
        let mut far = part.far.iter().peekable();
        let mut k = 0;
        let piece = |k: usize, out: &mut Out| {
            if let Some(reverse) = keep_side(kind, is_a, sides[k]) {
                let mut t = faces[k];
                if reverse {
                    t.swap(1, 2);
                }
                out.tri(t.map(|i| v[i]));
            }
        };
        for &g in subs.iter() {
            while let Some(&&(f, t)) = far.peek()
                && f < g
            {
                out.tri(t.map(|i| part.pts[i]));
                far.next();
            }
            // Pieces of face `g` tile it: take them until their area covers it, but never a piece
            // that would overshoot it (that one starts the next face).
            let whole = area(&part.pts, part.tris[g]);
            let (lo, hi) = (whole * (1.0 - 1e-9), whole * (1.0 + 1e-6) + REP_AREA);
            let mut acc = 0.0;
            let mut first = true;
            while k < faces.len() {
                let a = area(&v, faces[k]);
                if !first && (acc >= lo || acc + a > hi) {
                    break;
                }
                first = false;
                acc += a;
                piece(k, &mut out);
                k += 1;
            }
        }
        while k < faces.len() {
            piece(k, &mut out);
            k += 1;
        }
        for &(_, t) in far {
            out.tri(t.map(|i| part.pts[i]));
        }
    }
    out.finish(kind)
}

/// One operand's points, triangles and active flags.
type Operand = (Vec<P>, Vec<[usize; 3]>, Vec<bool>);

/// Both operands' partitions: far components classified against the other solid and kept
/// (with the boolean's winding) or dropped. `None` when a component cannot be classified.
fn far_parts(a: &Mesh, b: &Mesh, kind: BoolKind, ops: [Operand; 2]) -> Option<(Part, Part)> {
    let [(pa, ta, active_a), (pb, tb, active_b)] = ops;
    let mut parts = Vec::with_capacity(2);
    for (mesh, pts, tris, active, solid, is_a) in [
        (a, pa, ta, active_a, b, true),
        (b, pb, tb, active_b, a, false),
    ] {
        let (comp, count) = far_components(mesh, &active);
        let inside = classify_far(&pts, &tris, &comp, count, solid)?;
        let mut far = Vec::new();
        let mut far_dropped = 0;
        for (f, c) in comp.iter().enumerate() {
            let Some(c) = *c else { continue };
            match keep_far(kind, is_a, inside[c]) {
                Some(rev) => {
                    let t = tris[f];
                    far.push((f, if rev { [t[0], t[2], t[1]] } else { t }));
                }
                None => far_dropped += 1,
            }
        }
        parts.push(Part {
            pts,
            tris,
            active,
            far,
            far_dropped,
        });
    }
    let part_b = parts.pop()?;
    Some((parts.pop()?, part_b))
}

/// Localized boolean with stats. Disjoint and nested operands never split anything; otherwise
/// only the active subsets are cut. Falls back to [`boolean_full`] (stats path `Full`) for open
/// operands, unrepresentable extents, configurations with no far triangles, and whenever the
/// localized result cannot be proven closed with intact far edges.
pub fn boolean_localized(
    a: &Mesh,
    b: &Mesh,
    kind: BoolKind,
) -> Result<(Mesh, CsgStats), ModelError> {
    let (Some(pa), Some(pb)) = (points(a), points(b)) else {
        return Err(ModelError::new(
            ErrorCode::KernelError,
            format!("{}: operand has non-finite coordinates", kind.name()),
        ));
    };
    let (ta, tb) = (a.to_triangles().1, b.to_triangles().1);
    let mut st = CsgStats {
        a_triangles: ta.len(),
        b_triangles: tb.len(),
        ..CsgStats::default()
    };
    // Stats of the full boolean: every triangle active, nothing far.
    let full_st = CsgStats {
        a_active: st.a_triangles,
        b_active: st.b_triangles,
        ..st
    };
    let full = |st: CsgStats| boolean_full(a, b, kind).map(|m| (m, st));
    if !a.is_watertight() || !b.is_watertight() {
        return full(full_st);
    }
    let (amin, amax) = bounds(&pa, &ta);
    let (bmin, bmax) = bounds(&pb, &tb);
    let max_abs = [amin, amax, bmin, bmax]
        .iter()
        .flatten()
        .fold(0.0_f64, |m, c| m.max(c.abs()));
    let pad = pad_for(max_abs);
    let extents_ok =
        (0..3).all(|k| (amax[k] - amin[k]).is_finite() && (bmax[k] - bmin[k]).is_finite());
    if !pad.is_finite() || !extents_ok || !(max_abs + 4.0 * pad).is_finite() {
        return full(full_st);
    }
    if (0..3).any(|k| amin[k] > bmax[k] + pad || bmin[k] > amax[k] + pad) {
        st.path = CsgPath::Disjoint;
        st.disjoint_fast_path = true;
        let m = match kind {
            BoolKind::Union => {
                st.a_far_kept = ta.len();
                st.b_far_kept = tb.len();
                let mut out = Out::default();
                for (pts, tris) in [(&pa, &ta), (&pb, &tb)] {
                    tris.iter().for_each(|t| out.tri(t.map(|i| pts[i])));
                }
                out.finish(kind)?
            }
            BoolKind::Cut => {
                st.a_far_kept = ta.len();
                st.b_far_dropped = tb.len();
                let mut out = Out::default();
                ta.iter().for_each(|t| out.tri(t.map(|i| pa[i])));
                out.finish(kind)?
            }
            BoolKind::Intersect => return Err(empty(kind)),
        };
        return Ok((m, st));
    }
    // Concatenation is exact at any finite scale; cutting is not localized beyond
    // `LOCAL_MAX_COORD`, where seam checks lose their precision.
    if max_abs > LOCAL_MAX_COORD {
        return full(full_st);
    }
    let window = (
        std::array::from_fn(|k| amin[k].max(bmin[k]) - pad),
        std::array::from_fn(|k| amax[k].min(bmax[k]) + pad),
    );
    let pairs = contact_pairs(&pa, &ta, &pb, &tb, &window, pad);
    let mut contact_a = vec![false; ta.len()];
    let mut contact_b = vec![false; tb.len()];
    for &(i, j) in &pairs {
        contact_a[i] = true;
        contact_b[j] = true;
    }
    let active_a = ring(&ta, pa.len(), &contact_a);
    let active_b = ring(&tb, pb.len(), &contact_b);
    st.a_active = active_a.iter().filter(|&&x| x).count();
    st.b_active = active_b.iter().filter(|&&x| x).count();
    if !pairs.is_empty() && st.a_active == ta.len() && st.b_active == tb.len() {
        return full(full_st);
    }
    let Some((part_a, part_b)) = far_parts(a, b, kind, [(pa, ta, active_a), (pb, tb, active_b)])
    else {
        return full(full_st);
    };
    st.a_far_kept = part_a.far.len();
    st.b_far_kept = part_b.far.len();
    st.a_far_dropped = part_a.far_dropped;
    st.b_far_dropped = part_b.far_dropped;
    if pairs.is_empty() {
        st.path = CsgPath::Nested;
        let mut out = Out::default();
        for p in [&part_a, &part_b] {
            p.far.iter().for_each(|(_, t)| out.tri(t.map(|i| p.pts[i])));
        }
        return out.finish(kind).map(|m| (m, st));
    }
    // The exact local boolean reproduces the full exact one, so when it refuses, the full exact
    // kernel would too: the localized BSP runs next, then (once) the full BSP.
    let first = match local_exact(a, b, &part_a, &part_b, &pairs, kind) {
        Ok(m) => {
            st.path = CsgPath::LocalExact;
            return checked(m, kind).map(|m| (m, st));
        }
        Err(e) => e,
    };
    let fixed: Vec<[P; 3]> = [&part_a, &part_b]
        .iter()
        .flat_map(|p| p.far.iter().map(|(_, t)| t.map(|i| p.pts[i])))
        .collect();
    st.path = CsgPath::LocalBsp;
    match csg::boolean_local(a, b, kind, [&part_a.active, &part_b.active], &fixed) {
        // A touching result is a property of the operands, not of the localization: no retry.
        Ok(m) => checked(m, kind).map(|m| (m, st)),
        Err(_) => bsp_fallback(a, b, kind, &first).map(|m| (m, full_st)),
    }
}

/// True when two edge-connected shells of `m` come within [`TOUCH`] of each other (a vertex on
/// a face or edge of the other shell, or two edges meeting), or when that cannot be decided
/// (non-finite distances): the solid would be pinched at a point or along a line. A single
/// shell, or shells apart (a cavity, separate bodies), passes.
pub(super) fn touching_shells(m: &Mesh) -> bool {
    let (comp, count) = far_components(m, &vec![false; m.faces.len()]);
    if count < 2 {
        return false;
    }
    let pts: Vec<P> = m.vertices.iter().map(|p| [p.x, p.y, p.z]).collect();
    let tris = m.to_triangles().1;
    let mut items: Vec<((P, P), usize, usize)> = tris
        .iter()
        .enumerate()
        .map(|(f, &t)| (tri_box(&pts, t, TOUCH), comp[f].unwrap_or(0), f))
        .collect();
    items.sort_by(|x, y| x.0.0[0].total_cmp(&y.0.0[0]).then(x.2.cmp(&y.2)));
    let mut open: Vec<usize> = Vec::new();
    for idx in 0..items.len() {
        let (bx, c, f) = items[idx];
        open.retain(|&j| items[j].0.1[0] >= bx.0[0]);
        for &j in &open {
            let (by, cj, g) = items[j];
            if cj != c && boxes_meet(&bx, &by) {
                let d = tri_distance(tris[f].map(|i| pts[i]), tris[g].map(|i| pts[i]));
                if d <= TOUCH || d.is_nan() {
                    return true;
                }
            }
        }
        open.push(idx);
    }
    false
}

fn sub3(a: P, b: P) -> P {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot3(a: P, b: P) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn lerp(a: P, d: P, t: f64) -> P {
    [a[0] + d[0] * t, a[1] + d[1] * t, a[2] + d[2] * t]
}

fn dist(a: P, b: P) -> f64 {
    let d = sub3(a, b);
    dot3(d, d).sqrt()
}

/// Closest point of triangle `t` to `p` (Voronoi-region walk).
fn closest_on_triangle(p: P, t: [P; 3]) -> P {
    let [a, b, c] = t;
    let (ab, ac, ap) = (sub3(b, a), sub3(c, a), sub3(p, a));
    let (d1, d2) = (dot3(ab, ap), dot3(ac, ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = sub3(p, b);
    let (d3, d4) = (dot3(ab, bp), dot3(ac, bp));
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return lerp(a, ab, d1 / (d1 - d3));
    }
    let cp = sub3(p, c);
    let (d5, d6) = (dot3(ab, cp), dot3(ac, cp));
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return lerp(a, ac, d2 / (d2 - d6));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        return lerp(b, sub3(c, b), (d4 - d3) / ((d4 - d3) + (d5 - d6)));
    }
    let denom = 1.0 / (va + vb + vc);
    let (v, w) = (vb * denom, vc * denom);
    lerp(lerp(a, ab, v), ac, w)
}

/// Distance between segments `p0 p1` and `q0 q1`.
fn segment_distance(p0: P, p1: P, q0: P, q1: P) -> f64 {
    let (d1, d2, r) = (sub3(p1, p0), sub3(q1, q0), sub3(p0, q0));
    let (a, e, f) = (dot3(d1, d1), dot3(d2, d2), dot3(d2, r));
    let (s, t) = if a <= 0.0 && e <= 0.0 {
        (0.0, 0.0)
    } else if a <= 0.0 {
        (0.0, (f / e).clamp(0.0, 1.0))
    } else {
        let c = dot3(d1, r);
        if e <= 0.0 {
            ((-c / a).clamp(0.0, 1.0), 0.0)
        } else {
            let b = dot3(d1, d2);
            let denom = a * e - b * b;
            let mut s = if denom > 0.0 {
                ((b * f - c * e) / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mut t = (b * s + f) / e;
            if t < 0.0 {
                t = 0.0;
                s = (-c / a).clamp(0.0, 1.0);
            } else if t > 1.0 {
                t = 1.0;
                s = ((b - c) / a).clamp(0.0, 1.0);
            }
            (s, t)
        }
    };
    dist(lerp(p0, d1, s), lerp(q0, d2, t))
}

/// Distance between two non-crossing triangles: the least vertex-to-triangle and edge-to-edge
/// distance (NaN propagates, so undecidable inputs never pass as apart).
fn tri_distance(x: [P; 3], y: [P; 3]) -> f64 {
    let mut d = f64::INFINITY;
    let mut take = |v: f64| {
        d = if d.is_nan() || v.is_nan() {
            f64::NAN
        } else {
            d.min(v)
        }
    };
    for (p, t) in x.iter().map(|&p| (p, y)).chain(y.iter().map(|&p| (p, x))) {
        take(dist(p, closest_on_triangle(p, t)));
    }
    for i in 0..3 {
        for j in 0..3 {
            take(segment_distance(x[i], x[(i + 1) % 3], y[j], y[(j + 1) % 3]));
        }
    }
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Closed box with every face subdivided into `n x n` cells (two triangles each).
    fn grid_box(origin: P, size: f64, n: usize) -> Mesh {
        let mut index = std::collections::BTreeMap::new();
        let mut verts = Vec::new();
        let mut tris = Vec::new();
        for ax in 0..3 {
            let (u, v) = ((ax + 1) % 3, (ax + 2) % 3);
            for side in [0, n] {
                for i in 0..n {
                    for j in 0..n {
                        let mut id = |di: usize, dj: usize| {
                            let mut l = [0; 3];
                            (l[ax], l[u], l[v]) = (side, i + di, j + dj);
                            *index.entry(l).or_insert_with(|| {
                                let p: P = std::array::from_fn(|k| {
                                    origin[k] + size * l[k] as f64 / n as f64
                                });
                                verts.push(Vec3::new(p[0], p[1], p[2]));
                                verts.len() - 1
                            })
                        };
                        let (a, b, c, d) = (id(0, 0), id(1, 0), id(1, 1), id(0, 1));
                        if side == 0 {
                            tris.extend([[a, c, b], [a, d, c]]);
                        } else {
                            tris.extend([[a, b, c], [a, c, d]]);
                        }
                    }
                }
            }
        }
        Mesh::from_triangles(verts, &tris).unwrap()
    }

    #[test]
    fn local_bsp_refuses_high_poly_edge_contact() {
        // Two subdivided boxes sharing only an edge: the union is pinched along that edge.
        let a = grid_box([0.0; 3], 10.0, 8);
        let b = grid_box([10.0, 10.0, 0.0], 10.0, 8);
        assert!(a.is_watertight() && b.is_watertight());
        let (pa, pb) = (points(&a).unwrap(), points(&b).unwrap());
        let (ta, tb) = (a.to_triangles().1, b.to_triangles().1);
        let pad = pad_for(20.0);
        let window = (
            [10.0 - pad, 10.0 - pad, -pad],
            [10.0 + pad, 10.0 + pad, 10.0 + pad],
        );
        let pairs = contact_pairs(&pa, &ta, &pb, &tb, &window, pad);
        assert!(!pairs.is_empty());
        let mut contact = (vec![false; ta.len()], vec![false; tb.len()]);
        for &(i, j) in &pairs {
            (contact.0[i], contact.1[j]) = (true, true);
        }
        let active_a = ring(&ta, pa.len(), &contact.0);
        let active_b = ring(&tb, pb.len(), &contact.1);
        let n_active = active_a.iter().filter(|&&x| x).count();
        assert!(n_active > 0 && n_active < ta.len());
        let (part_a, part_b) = far_parts(
            &a,
            &b,
            BoolKind::Union,
            [(pa, ta, active_a), (pb, tb, active_b)],
        )
        .unwrap();
        assert_eq!(part_a.far.len() + n_active, part_a.tris.len(), "far A kept");
        let fixed: Vec<[P; 3]> = [&part_a, &part_b]
            .iter()
            .flat_map(|p| p.far.iter().map(|(_, t)| t.map(|i| p.pts[i])))
            .collect();
        let active = [&part_a.active[..], &part_b.active[..]];
        let e = csg::boolean_local(&a, &b, BoolKind::Union, active, &fixed).unwrap_err();
        assert_eq!(e.code, ErrorCode::KernelError);
        assert!(e.message.contains("closed manifold"), "{e}");
        // The whole boolean fails closed the same way.
        let e = boolean_localized(&a, &b, BoolKind::Union).unwrap_err();
        assert!(e.hint.as_deref().is_some_and(|h| h.contains("edge")), "{e}");
    }

    #[test]
    fn shell_contact_detection() {
        let big = super::mesh::box_mesh([0.0; 3], [10.0; 3]).unwrap();
        let resting = super::mesh::box_mesh([3.0, 3.0, 10.0], [2.0; 3]).unwrap();
        let apart = super::mesh::box_mesh([3.0, 3.0, 10.1], [2.0; 3]).unwrap();
        let join = |x: &Mesh, y: &Mesh| {
            let mut out = Out::default();
            for m in [x, y] {
                let (v, t) = m.to_triangles();
                t.iter()
                    .for_each(|t| out.tri(t.map(|i| [v[i].x, v[i].y, v[i].z])));
            }
            out.finish(BoolKind::Union).unwrap()
        };
        assert!(!touching_shells(&big));
        assert!(touching_shells(&join(&big, &resting)), "face contact");
        assert!(!touching_shells(&join(&big, &apart)), "0.1 mm apart");
        // Edge-on contact without any shared vertex: a box whose edge crosses the top face.
        let on_edge = super::mesh::box_mesh([10.0, 3.0, 10.0], [2.0; 3]).unwrap();
        assert!(touching_shells(&join(&big, &on_edge)), "edge contact");
        assert!(
            tri_distance(
                [[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                [[f64::NAN; 3]; 3]
            )
            .is_nan()
        );
    }

    #[test]
    fn area_is_overflow_safe() {
        let pts = [
            [0.0; 3],
            [1e200, 0.0, 0.0],
            [0.0, 1e200, 0.0],
            [1.0, 0.0, 0.0],
            [0.0, 2.0, 0.0],
        ];
        assert!(area(&pts, [0, 1, 2]).is_infinite());
        assert!(!area(&pts, [0, 1, 2]).is_nan());
        assert!((area(&pts, [0, 3, 4]) - 1.0).abs() < 1e-15);
        assert_eq!(area(&pts, [0, 0, 4]), 0.0);
    }
}
