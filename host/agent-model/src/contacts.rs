//! `inspect what=contacts`: pairwise classification of the session's placed parts.
//!
//! Every unordered pair (sorted by name) is one of:
//! - `INTERFERING`: the solids overlap by more than the contact tolerance. Pairs of OCCT parts use
//!   `assemblies_drawings::interference::check_occt_assembly_interference` (exact common volume);
//!   any other pair uses a triangle test: a sample point (vertex, edge midpoint or triangle
//!   centroid) of one part lies inside the other deeper than the tolerance, or an edge of one
//!   crosses a face of the other transversally. The overlap volume is reported when the kernel
//!   boolean can compute it.
//! - `CONTACT`: no interference and the closest distance is within the contact tolerance.
//! - `NEAR_GAP`: the clearance is within the near-gap threshold.
//! - `DISJOINT`: separated further than the near-gap threshold.
//!
//! Distances are exact triangle-to-triangle distances on the bodies' triangles (OCCT parts are
//! tessellated at half the contact tolerance), so results are deterministic.

use std::collections::BTreeMap;

use agent_api::JsonValue;
use agent_api::mcp::json_obj;
use assemblies_drawings::{
    Assembly, InterferenceOptions, PartId, PartShape, RigidPart, Se3, SolverOptions,
    check_occt_assembly_interference, solve_assembly,
};

use crate::diff::num;
use crate::error::{ErrorCode, ModelError};
use crate::kernel::{Body, BoolKind, Engine};
use crate::prov::{V3, add, cross, dot, scale, sub};
use crate::session::{ModelSession, Part};

/// Default largest clearance reported as `NEAR_GAP` (mm).
pub const NEAR_GAP_MM: f64 = 1.0;
/// Default contact tolerance (mm): closer than this is touching, shallower overlap is contact.
pub const CONTACT_TOL_MM: f64 = 0.01;
/// Upper bound for a caller-supplied near-gap threshold (mm).
pub const MAX_NEAR_GAP_MM: f64 = 1000.0;
/// Most parts classified in one call (pairs grow quadratically).
pub const MAX_PARTS: usize = 64;
/// Most triangle-pair tests per part pair before distances fall back to bounding boxes.
pub const MAX_PAIR_TESTS: usize = 50_000_000;

/// Pair classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ContactKind {
    Interfering,
    Contact,
    NearGap,
    Disjoint,
}

impl ContactKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interfering => "INTERFERING",
            Self::Contact => "CONTACT",
            Self::NearGap => "NEAR_GAP",
            Self::Disjoint => "DISJOINT",
        }
    }
}

/// Result for one pair (`a < b`).
#[derive(Debug, Clone, PartialEq)]
pub struct PairContact {
    pub a: String,
    pub b: String,
    pub kind: ContactKind,
    /// Closest distance (mm); `None` for interfering pairs.
    pub gap_mm: Option<f64>,
    /// True when `gap_mm` is the bounding-box lower bound (meshes too large for exact checks).
    pub approx: bool,
    /// Overlap volume (mm^3) when known.
    pub volume_mm3: Option<f64>,
    /// Transversal edge/face crossings found by the triangle test.
    pub crossings: Option<usize>,
    /// `occt` (exact common volume) or `mesh` (triangle test).
    pub method: &'static str,
}

impl PairContact {
    pub fn to_json(&self) -> JsonValue {
        let mut m = vec![
            ("a", JsonValue::String(self.a.clone())),
            ("b", JsonValue::String(self.b.clone())),
            ("kind", JsonValue::String(self.kind.as_str().into())),
        ];
        if let Some(g) = self.gap_mm {
            m.push(("gap_mm", num(g, 3)));
        }
        if self.approx {
            m.push(("approx", JsonValue::Bool(true)));
        }
        if let Some(v) = self.volume_mm3 {
            m.push(("volume_mm3", num(v, 1)));
        }
        if let Some(c) = self.crossings {
            m.push(("crossings", JsonValue::Int(c as i64)));
        }
        m.push(("method", JsonValue::String(self.method.into())));
        json_obj(m)
    }
}

/// Thresholds for [`classify`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContactOptions {
    pub near_gap_mm: f64,
    pub contact_tol_mm: f64,
}

impl Default for ContactOptions {
    fn default() -> Self {
        Self {
            near_gap_mm: NEAR_GAP_MM,
            contact_tol_mm: CONTACT_TOL_MM,
        }
    }
}

impl ContactOptions {
    pub fn validate(&self) -> Result<(), ModelError> {
        let ok = self.contact_tol_mm.is_finite()
            && self.contact_tol_mm > 0.0
            && self.near_gap_mm.is_finite()
            && self.near_gap_mm >= self.contact_tol_mm
            && self.near_gap_mm <= MAX_NEAR_GAP_MM;
        if ok {
            Ok(())
        } else {
            Err(ModelError::new(
                ErrorCode::BadArgument,
                format!(
                    "near_gap {} mm must lie in [{}, {MAX_NEAR_GAP_MM}]",
                    self.near_gap_mm, self.contact_tol_mm
                ),
            )
            .with_hint("near_gap is the largest clearance reported as NEAR_GAP (default 1 mm)"))
        }
    }
}

type Tri = [V3; 3];

struct PartGeom<'a> {
    name: &'a str,
    body: &'a Body,
    lo: V3,
    hi: V3,
    tris: Vec<Tri>,
}

fn aabb_gap(alo: V3, ahi: V3, blo: V3, bhi: V3) -> f64 {
    let mut s = 0.0;
    for k in 0..3 {
        let g = (alo[k] - bhi[k]).max(blo[k] - ahi[k]).max(0.0);
        s += g * g;
    }
    s.sqrt()
}

fn tri_box(t: &Tri) -> (V3, V3) {
    let mut lo = t[0];
    let mut hi = t[0];
    for p in &t[1..] {
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
    }
    (lo, hi)
}

fn len(v: V3) -> f64 {
    dot(v, v).sqrt()
}

/// Closest point on triangle `t` to `p` (Ericson, Real-Time Collision Detection 5.1.5).
fn closest_on_tri(p: V3, t: &Tri) -> V3 {
    let [a, b, c] = *t;
    let (ab, ac, ap) = (sub(b, a), sub(c, a), sub(p, a));
    let (d1, d2) = (dot(ab, ap), dot(ac, ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = sub(p, b);
    let (d3, d4) = (dot(ab, bp), dot(ac, bp));
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return add(a, scale(ab, d1 / (d1 - d3)));
    }
    let cp = sub(p, c);
    let (d5, d6) = (dot(ab, cp), dot(ac, cp));
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return add(a, scale(ac, d2 / (d2 - d6)));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        return add(b, scale(sub(c, b), (d4 - d3) / ((d4 - d3) + (d5 - d6))));
    }
    let denom = va + vb + vc;
    if denom.abs() < 1e-300 {
        return a;
    }
    let (v, w) = (vb / denom, vc / denom);
    add(a, add(scale(ab, v), scale(ac, w)))
}

/// Distance between segments `p0p1` and `q0q1`.
fn seg_seg(p0: V3, p1: V3, q0: V3, q1: V3) -> f64 {
    let (d1, d2, r) = (sub(p1, p0), sub(q1, q0), sub(p0, q0));
    let (a, e, f) = (dot(d1, d1), dot(d2, d2), dot(d2, r));
    let (s, t) = if a <= 1e-300 && e <= 1e-300 {
        (0.0, 0.0)
    } else if a <= 1e-300 {
        (0.0, (f / e).clamp(0.0, 1.0))
    } else {
        let c = dot(d1, r);
        if e <= 1e-300 {
            ((-c / a).clamp(0.0, 1.0), 0.0)
        } else {
            let b = dot(d1, d2);
            let denom = a * e - b * b;
            let mut s = if denom > 1e-300 {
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
    len(sub(add(p0, scale(d1, s)), add(q0, scale(d2, t))))
}

/// Distance between two triangles that do not cross (crossings are handled separately).
fn tri_tri(a: &Tri, b: &Tri) -> f64 {
    let mut best = f64::INFINITY;
    for p in a {
        best = best.min(len(sub(*p, closest_on_tri(*p, b))));
    }
    for p in b {
        best = best.min(len(sub(*p, closest_on_tri(*p, a))));
    }
    for i in 0..3 {
        for j in 0..3 {
            best = best.min(seg_seg(a[i], a[(i + 1) % 3], b[j], b[(j + 1) % 3]));
        }
    }
    best
}

/// Smallest distance between the two triangle sets, stopping early at `floor`.
fn min_distance(a: &PartGeom<'_>, b: &PartGeom<'_>, floor: f64) -> f64 {
    let bboxes: Vec<(V3, V3)> = b.tris.iter().map(tri_box).collect();
    let mut best = f64::INFINITY;
    for ta in &a.tris {
        let (alo, ahi) = tri_box(ta);
        if aabb_gap(alo, ahi, b.lo, b.hi) >= best {
            continue;
        }
        for (tb, (blo, bhi)) in b.tris.iter().zip(&bboxes) {
            if aabb_gap(alo, ahi, *blo, *bhi) >= best {
                continue;
            }
            best = best.min(tri_tri(ta, tb));
            if best <= floor {
                return best;
            }
        }
    }
    best
}

/// Generalised winding number of `p` with respect to the closed triangle set (about 1 inside).
fn winding(p: V3, tris: &[Tri]) -> f64 {
    let mut total = 0.0;
    for t in tris {
        let (a, b, c) = (sub(t[0], p), sub(t[1], p), sub(t[2], p));
        let (la, lb, lc) = (len(a), len(b), len(c));
        let num = dot(a, cross(b, c));
        let den = la * lb * lc + dot(a, b) * lc + dot(b, c) * la + dot(c, a) * lb;
        total += 2.0 * num.atan2(den);
    }
    total / (4.0 * std::f64::consts::PI)
}

fn dist_to_surface(p: V3, tris: &[Tri], stop_below: f64) -> f64 {
    let mut best = f64::INFINITY;
    for t in tris {
        best = best.min(len(sub(p, closest_on_tri(p, t))));
        if best <= stop_below {
            break;
        }
    }
    best
}

/// Whether some sample point of `a` lies inside `b` deeper than `tol`.
fn sample_inside(a: &PartGeom<'_>, b: &PartGeom<'_>, tol: f64) -> bool {
    let inside_box = |p: V3| (0..3).all(|k| p[k] > b.lo[k] + tol && p[k] < b.hi[k] - tol);
    for t in &a.tris {
        let centroid = scale(add(add(t[0], t[1]), t[2]), 1.0 / 3.0);
        let mids = [
            scale(add(t[0], t[1]), 0.5),
            scale(add(t[1], t[2]), 0.5),
            scale(add(t[2], t[0]), 0.5),
        ];
        for p in std::iter::once(centroid)
            .chain(t.iter().copied())
            .chain(mids)
        {
            if inside_box(p) && dist_to_surface(p, &b.tris, tol) > tol && winding(p, &b.tris) > 0.5
            {
                return true;
            }
        }
    }
    false
}

/// Whether a probe just inside a face of `a` (inset along the face normal, toward `a`'s
/// interior) lies inside `b` deeper than `tol`. Coincident or partly coincident solids share
/// faces, so they give no strict edge crossing and no strictly interior sample; their overlap
/// still shows up here. Face-touching solids do not: the inset probe stays on `a`'s side.
fn inset_inside(a: &PartGeom<'_>, b: &PartGeom<'_>, tol: f64) -> bool {
    let depth = 4.0 * tol;
    let inside_box = |p: V3| (0..3).all(|k| p[k] > b.lo[k] + tol && p[k] < b.hi[k] - tol);
    for t in &a.tris {
        let nrm = cross(sub(t[1], t[0]), sub(t[2], t[0]));
        let l = len(nrm);
        if l <= 1e-300 {
            continue;
        }
        let centroid = scale(add(add(t[0], t[1]), t[2]), 1.0 / 3.0);
        for side in [-1.0, 1.0] {
            let p = add(centroid, scale(nrm, side * depth / l));
            // Cheapest test first: the distance scan stops early near `b`'s surface, while
            // each winding number visits every triangle.
            if inside_box(p)
                && dist_to_surface(p, &b.tris, tol) > tol
                && winding(p, &b.tris) > 0.5
                && winding(p, &a.tris) > 0.5
            {
                return true;
            }
        }
    }
    false
}

/// Whether the boxes of `a` and `b` overlap by more than `tol` on every axis.
fn boxes_overlap(a: &PartGeom<'_>, b: &PartGeom<'_>, tol: f64) -> bool {
    (0..3).all(|k| a.hi[k].min(b.hi[k]) - a.lo[k].max(b.lo[k]) > tol)
}

/// Edges of `a` that pass through the interior of a face of `b` with both ends beyond `tol`.
fn crossings(a: &PartGeom<'_>, b: &PartGeom<'_>, tol: f64) -> usize {
    let mut n = 0;
    for tb in &b.tris {
        let nrm = cross(sub(tb[1], tb[0]), sub(tb[2], tb[0]));
        let l = len(nrm);
        if l <= 1e-300 {
            continue;
        }
        let nrm = scale(nrm, 1.0 / l);
        let (blo, bhi) = tri_box(tb);
        for ta in &a.tris {
            let (alo, ahi) = tri_box(ta);
            if aabb_gap(alo, ahi, blo, bhi) > 0.0 {
                continue;
            }
            for i in 0..3 {
                let (p, q) = (ta[i], ta[(i + 1) % 3]);
                let (dp, dq) = (dot(sub(p, tb[0]), nrm), dot(sub(q, tb[0]), nrm));
                if !((dp > tol && dq < -tol) || (dp < -tol && dq > tol)) {
                    continue;
                }
                let x = add(p, scale(sub(q, p), dp / (dp - dq)));
                // Strictly inside the face: farther than `tol` from each of its edges.
                let inside = (0..3).all(|j| {
                    let (u, v) = (tb[j], tb[(j + 1) % 3]);
                    let side = dot(cross(sub(v, u), sub(x, u)), nrm);
                    let el = len(sub(v, u));
                    el > 0.0 && side / el > tol
                });
                if inside {
                    n += 1;
                }
            }
        }
    }
    n
}

/// Overlap volume through the kernel boolean (`None` when it cannot be computed).
fn mesh_overlap_volume(a: &Body, b: &Body) -> Option<f64> {
    let to_tri = |x: &Body| match x.engine() {
        Engine::Occt => x.to_mesh(crate::kernel::occt::LIN_DEFLECTION_MM).ok(),
        _ => Some(x.clone()),
    };
    let (mut ma, mut mb) = (to_tri(a)?, to_tri(b)?);
    if ma.engine() != mb.engine() {
        ma = ma.to_mesh(crate::kernel::occt::LIN_DEFLECTION_MM).ok()?;
        mb = mb.to_mesh(crate::kernel::occt::LIN_DEFLECTION_MM).ok()?;
    }
    let common = ma.boolean(&mb, BoolKind::Intersect).ok()?;
    let v = common.summary().ok()?.volume_mm3;
    (v.is_finite() && v > 0.0).then_some(v)
}

/// Exact OCCT overlap volumes for every pair of OCCT parts, keyed by part indices.
fn occt_clashes(parts: &[PartGeom<'_>]) -> Option<BTreeMap<(usize, usize), f64>> {
    let occt: Vec<usize> = (0..parts.len())
        .filter(|i| parts[*i].body.engine() == Engine::Occt)
        .collect();
    if occt.len() < 2 {
        return Some(BTreeMap::new());
    }
    let mut asm = Assembly::new();
    let mut shapes = BTreeMap::new();
    for (k, i) in occt.iter().enumerate() {
        let p = &parts[*i];
        let id = PartId(k as u64 + 1);
        let shape = p.body.occt_shape()?;
        // The solver only needs a placeholder shape; the interference check uses `shapes`.
        let (mut lo, mut hi) = (p.lo, p.hi);
        for d in 0..3 {
            if hi[d] - lo[d] < 1e-6 {
                lo[d] -= 5e-7;
                hi[d] += 5e-7;
            }
        }
        asm.add_part(RigidPart {
            id,
            name: p.name.to_string(),
            grounded: true,
            initial_pose: Se3::identity(),
            shape: PartShape::Box { min: lo, max: hi },
        })
        .ok()?;
        shapes.insert(id, shape);
    }
    let solved = solve_assembly(&asm, &SolverOptions::default()).ok()?;
    let opts = InterferenceOptions {
        min_overlap_volume_mm3: 1e-6,
        ..InterferenceOptions::default()
    };
    let report = check_occt_assembly_interference(&solved, &shapes, &opts).ok()?;
    let index = |id: PartId| {
        occt.get(usize::try_from(id.0).ok()?.checked_sub(1)?)
            .copied()
    };
    let mut out = BTreeMap::new();
    for c in report.clashes {
        let (Some(a), Some(b)) = (index(c.part_a), index(c.part_b)) else {
            return None;
        };
        out.insert((a.min(b), a.max(b)), c.overlap_volume_mm3);
    }
    Some(out)
}

/// Classifies every unordered pair of the named parts (all parts when `names` is empty); with
/// `focus`, only the pairs that involve that part.
pub fn classify(
    parts_map: &BTreeMap<String, Part>,
    names: &[String],
    focus: Option<&str>,
    opts: &ContactOptions,
) -> Result<Vec<PairContact>, ModelError> {
    opts.validate()?;
    let all: Vec<String> = parts_map.keys().cloned().collect();
    let mut names: Vec<String> = if names.is_empty() {
        all.clone()
    } else {
        names.to_vec()
    };
    names.sort();
    names.dedup();
    if names.len() > MAX_PARTS {
        return Err(ModelError::new(
            ErrorCode::BadArgument,
            format!("contacts handles at most {MAX_PARTS} parts"),
        )
        .with_hint("name the parts to check"));
    }
    let defl = (opts.contact_tol_mm * 0.5).clamp(1e-3, crate::kernel::occt::LIN_DEFLECTION_MM);
    let mut parts = Vec::with_capacity(names.len());
    for n in &names {
        let p = parts_map.get(n).ok_or_else(|| {
            ModelError::new(ErrorCode::UnknownName, format!("unknown part `{n}`"))
                .with_hint(format!("parts: {}", all.join(", ")))
        })?;
        parts.push(PartGeom {
            name: n,
            body: &p.body,
            lo: p.summary.bbox_min,
            hi: p.summary.bbox_max,
            tris: Vec::new(),
        });
    }
    if let Some(f) = focus
        && !names.iter().any(|n| n == f)
    {
        return Err(
            ModelError::new(ErrorCode::UnknownName, format!("unknown part `{f}`"))
                .with_hint(format!("parts: {}", all.join(", "))),
        );
    }
    let wanted = |i: usize, j: usize| focus.is_none_or(|f| names[i] == f || names[j] == f);
    // Tessellate lazily: only parts whose boxes come within the near-gap need triangles.
    let mut needs = vec![false; parts.len()];
    for i in 0..parts.len() {
        for j in i + 1..parts.len() {
            if wanted(i, j)
                && aabb_gap(parts[i].lo, parts[i].hi, parts[j].lo, parts[j].hi) <= opts.near_gap_mm
            {
                needs[i] = true;
                needs[j] = true;
            }
        }
    }
    for (p, need) in parts.iter_mut().zip(&needs) {
        if *need {
            p.tris = p.body.triangle_soup(defl)?;
        }
    }
    let exact = occt_clashes(&parts);
    let tol = opts.contact_tol_mm;
    let mut out = Vec::new();
    for i in 0..parts.len() {
        for j in i + 1..parts.len() {
            if !wanted(i, j) {
                continue;
            }
            let (a, b) = (&parts[i], &parts[j]);
            let bgap = aabb_gap(a.lo, a.hi, b.lo, b.hi);
            let mut rec = PairContact {
                a: a.name.to_string(),
                b: b.name.to_string(),
                kind: ContactKind::Disjoint,
                gap_mm: Some(bgap),
                approx: false,
                volume_mm3: None,
                crossings: None,
                method: "mesh",
            };
            if bgap > opts.near_gap_mm {
                // Boxes farther apart than the threshold: the exact gap is at least this.
                rec.approx = true;
                out.push(rec);
                continue;
            }
            let both_occt = a.body.engine() == Engine::Occt && b.body.engine() == Engine::Occt;
            let occt_result = if both_occt { exact.as_ref() } else { None };
            let interfering = match occt_result {
                Some(clashes) => {
                    rec.method = "occt";
                    match clashes.get(&(i, j)) {
                        Some(v) => {
                            rec.volume_mm3 = Some(*v);
                            true
                        }
                        None => false,
                    }
                }
                None => {
                    let n = crossings(a, b, tol) + crossings(b, a, tol);
                    let hit = n > 0
                        || sample_inside(a, b, tol)
                        || sample_inside(b, a, tol)
                        || (boxes_overlap(a, b, tol)
                            && (inset_inside(a, b, tol) || inset_inside(b, a, tol)));
                    if hit {
                        rec.crossings = Some(n);
                        rec.volume_mm3 = mesh_overlap_volume(a.body, b.body);
                    }
                    hit
                }
            };
            if interfering {
                rec.kind = ContactKind::Interfering;
                rec.gap_mm = None;
                out.push(rec);
                continue;
            }
            if a.tris.len().saturating_mul(b.tris.len()) > MAX_PAIR_TESTS {
                rec.approx = true;
            } else {
                rec.gap_mm = Some(min_distance(a, b, 0.0));
            }
            let g = rec.gap_mm.unwrap_or(bgap);
            rec.kind = if g <= tol {
                ContactKind::Contact
            } else if g <= opts.near_gap_mm {
                ContactKind::NearGap
            } else {
                ContactKind::Disjoint
            };
            out.push(rec);
        }
    }
    Ok(out)
}

/// The `inspect what=contacts` payload: `{rev, near_gap_mm, contact_tol_mm, pairs, counts}`.
pub fn report(
    session: &ModelSession,
    focus: Option<&str>,
    opts: &ContactOptions,
) -> Result<JsonValue, ModelError> {
    let pairs = classify(&session.state().parts, &[], focus, opts)?;
    let mut counts: BTreeMap<String, JsonValue> = BTreeMap::new();
    for k in [
        ContactKind::Interfering,
        ContactKind::Contact,
        ContactKind::NearGap,
        ContactKind::Disjoint,
    ] {
        let n = pairs.iter().filter(|p| p.kind == k).count();
        counts.insert(k.as_str().into(), JsonValue::Int(n as i64));
    }
    Ok(json_obj(vec![
        ("rev", JsonValue::Int(session.rev() as i64)),
        ("near_gap_mm", num(opts.near_gap_mm, 3)),
        ("contact_tol_mm", num(opts.contact_tol_mm, 3)),
        (
            "pairs",
            JsonValue::Array(pairs.iter().map(PairContact::to_json).collect()),
        ),
        ("counts", JsonValue::Object(counts)),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triangle_distance_primitives() {
        let t: Tri = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let p = closest_on_tri([0.25, 0.25, 2.0], &t);
        assert!(len(sub(p, [0.25, 0.25, 0.0])) < 1e-12);
        assert!(
            (seg_seg([0.0; 3], [1.0, 0.0, 0.0], [0.5, 1.0, 1.0], [0.5, -1.0, 1.0]) - 1.0).abs()
                < 1e-12
        );
        let u: Tri = [[0.0, 0.0, 3.0], [1.0, 0.0, 3.0], [0.0, 1.0, 3.0]];
        assert!((tri_tri(&t, &u) - 3.0).abs() < 1e-12);
    }
}
