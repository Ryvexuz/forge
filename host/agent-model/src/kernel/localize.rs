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
//! (`csg::boolean_local`) runs; below [`LOCAL_BSP_MIN_TRIANGLES`] the full BSP runs first and the
//! localized one only rescues what it cannot close, so small chains keep their long-standing
//! triangulation. Whenever the localized BSP cannot keep the far edges intact, the full boolean
//! runs. Disjoint boxes and nested operands (no contact at all) never split anything.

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
/// Operand triangle total from which the localized BSP runs before the full BSP. Below it the
/// full BSP costs little, and its result (the long-standing coplanar fallback) is kept.
pub const LOCAL_BSP_MIN_TRIANGLES: usize = 2048;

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

/// Stats of the last triangle boolean evaluated on this thread (for tests and diagnostics).
pub fn last_stats() -> Option<CsgStats> {
    LAST.with(Cell::get)
}

pub(super) fn set_last(stats: CsgStats) {
    LAST.with(|c| c.set(Some(stats)));
}

/// The full boolean: `mesh_kernel::boolean` (exact predicates) first; when it refuses a coplanar
/// or touching configuration, the BSP polygon CSG handles it.
pub fn boolean_full(a: &Mesh, b: &Mesh, kind: BoolKind) -> Result<Mesh, ModelError> {
    match mesh::boolean_op(a, b, kind) {
        Ok(m) => Ok(m),
        Err(first) => csg::boolean(a, b, kind).map_err(|second| {
            ModelError::new(
                ErrorCode::KernelError,
                format!("{}; coplanar fallback: {}", first.message, second.message),
            )
            .with_hint(second.hint.or(first.hint).unwrap_or_default())
        }),
    }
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

fn area(pts: &[P], t: [usize; 3]) -> f64 {
    let (a, b, c) = (pts[t[0]], pts[t[1]], pts[t[2]]);
    let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let n = [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ];
    0.5 * (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt()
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
    // split face in place of it), so results match the full exact boolean bit for bit.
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
            // Pieces of face `g` tile it: take them until their area covers it.
            let target = area(&part.pts, part.tris[g]) * (1.0 - 1e-9);
            let mut acc = 0.0;
            let mut first = true;
            while k < faces.len() && (first || acc < target) {
                first = false;
                acc += area(&v, faces[k]);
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
    let full = |st: CsgStats| boolean_full(a, b, kind).map(|m| (m, st));
    if !a.is_watertight() || !b.is_watertight() {
        return full(st);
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
        return full(st);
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
        return full(st);
    }
    let mut parts = Vec::with_capacity(2);
    for (mesh, pts, tris, active, solid, is_a) in [
        (a, pa, ta, active_a, b, true),
        (b, pb, tb, active_b, a, false),
    ] {
        let (comp, count) = far_components(mesh, &active);
        let Some(inside) = classify_far(&pts, &tris, &comp, count, solid) else {
            return full(st);
        };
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
    let (part_b, part_a) = (parts.pop(), parts.pop());
    let (Some(part_a), Some(part_b)) = (part_a, part_b) else {
        return full(st);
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
    if let Ok(m) = local_exact(a, b, &part_a, &part_b, &pairs, kind) {
        st.path = CsgPath::LocalExact;
        return Ok((m, st));
    }
    let fixed: Vec<[P; 3]> = [&part_a, &part_b]
        .iter()
        .flat_map(|p| p.far.iter().map(|(_, t)| t.map(|i| p.pts[i])))
        .collect();
    let local_bsp = || csg::boolean_local(a, b, kind, [&part_a.active, &part_b.active], &fixed);
    let mut full_st = st;
    full_st.path = CsgPath::Full;
    full_st.a_active = st.a_triangles;
    full_st.b_active = st.b_triangles;
    full_st.a_far_kept = 0;
    full_st.b_far_kept = 0;
    full_st.a_far_dropped = 0;
    full_st.b_far_dropped = 0;
    st.path = CsgPath::LocalBsp;
    if st.a_triangles + st.b_triangles < LOCAL_BSP_MIN_TRIANGLES {
        // Small operands: the full BSP is cheap, so it runs first and the localized BSP only
        // rescues configurations it cannot close.
        match boolean_full(a, b, kind) {
            Ok(m) => Ok((m, full_st)),
            Err(e) => local_bsp().map(|m| (m, st)).map_err(|_| e),
        }
    } else {
        match local_bsp() {
            Ok(m) => Ok((m, st)),
            Err(_) => full(full_st),
        }
    }
}
