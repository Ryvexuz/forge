//! `inspect what=lint`: deterministic, rule-based design checks (no ML).
//!
//! Each finding is `{ rule, severity, part, where: [x,y,z], value, limit, hint }`; a clean
//! session returns `{"clean": true}`. Limits are fixed constants (listed in topic `lint_rules`).

use agent_api::JsonValue;
use agent_api::mcp::json_obj;
use mesh_kernel::halfedge::Mesh;

use crate::diff::num;
use crate::features::{Wall, round_of};
use crate::kernel::{Body, Engine};
use crate::prov::{V3, dot, sub};
use crate::select::topo::{Surf, Topo};
use crate::select::{is_bore, is_fillet};
use crate::session::Part;

/// Faces smaller than this are `tiny_face` (mm^2).
pub const TINY_FACE_MM2: f64 = 0.01;
/// Edges shorter than this are `tiny_edge` (mm).
pub const TINY_EDGE_MM: f64 = 0.01;
/// Faces with isoperimetric ratio `4*pi*A/P^2` below this are `sliver_face`.
pub const SLIVER_RATIO: f64 = 0.01;
/// Walls thinner than this are `thin_wall` (mm).
pub const MIN_WALL_MM: f64 = 0.8;
/// Minimum material between a hole and the part boundary or another hole: the larger of this
/// (mm) and half the smaller hole diameter.
pub const MIN_LIGAMENT_MM: f64 = 1.0;
/// Faces below this fraction of the part's surface area are `small_feature`.
pub const SMALL_FEATURE_FRACTION: f64 = 1e-4;
/// Most findings listed per call.
pub const MAX_FINDINGS: usize = 32;

#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub rule: &'static str,
    pub severity: &'static str,
    pub part: String,
    pub at: Option<V3>,
    pub value: Option<f64>,
    pub limit: Option<f64>,
    pub hint: String,
}

impl Finding {
    pub fn to_json(&self) -> JsonValue {
        let mut m = vec![
            ("rule", JsonValue::String(self.rule.into())),
            ("severity", JsonValue::String(self.severity.into())),
            ("part", JsonValue::String(self.part.clone())),
        ];
        if let Some(p) = self.at {
            m.push((
                "where",
                JsonValue::Array(p.iter().map(|c| num(*c, 3)).collect()),
            ));
        }
        if let Some(v) = self.value {
            m.push(("value", num(v, 3)));
        }
        if let Some(l) = self.limit {
            m.push(("limit", num(l, 3)));
        }
        m.push(("hint", JsonValue::String(self.hint.clone())));
        json_obj(m)
    }
}

/// Vertices whose triangle fan is split into more than one cycle (non-manifold vertices).
pub fn non_manifold_vertices(m: &Mesh) -> Vec<usize> {
    let mut out_he: Vec<Vec<usize>> = vec![Vec::new(); m.vertices.len()];
    for (h, he) in m.halfedges.iter().enumerate() {
        if let Some(v) = out_he.get_mut(he.origin) {
            v.push(h);
        }
    }
    let prev = |h: usize| m.halfedges[m.halfedges[h].next].next;
    let mut bad = Vec::new();
    for (v, hs) in out_he.iter().enumerate() {
        if hs.is_empty() {
            continue;
        }
        let mut seen = vec![false; hs.len()];
        let mut fans = 0;
        for start in 0..hs.len() {
            if seen[start] {
                continue;
            }
            fans += 1;
            // Rotate both ways around the vertex from this outgoing half-edge.
            let mut stack = vec![hs[start]];
            while let Some(h) = stack.pop() {
                let Some(k) = hs.iter().position(|x| *x == h) else {
                    continue;
                };
                if seen[k] {
                    continue;
                }
                seen[k] = true;
                if let Some(t) = m.halfedges[prev(h)].twin {
                    stack.push(t);
                }
                if let Some(t) = m.halfedges[h].twin {
                    stack.push(m.halfedges[t].next);
                }
            }
        }
        if fans > 1 {
            bad.push(v);
        }
    }
    bad
}

fn f(
    rule: &'static str,
    severity: &'static str,
    part: &str,
    at: Option<V3>,
    value: Option<f64>,
    limit: Option<f64>,
    hint: &str,
) -> Finding {
    Finding {
        rule,
        severity,
        part: part.to_string(),
        at,
        value,
        limit,
        hint: hint.to_string(),
    }
}

/// One bore (hole) for the spacing rules: center, radius, canonical axis and axial span
/// `[s0, s1]` measured as `dot(p, axis)`.
struct Bore {
    center: V3,
    r: f64,
    axis: V3,
    s0: f64,
    s1: f64,
}

/// Bores of `t`; one hole split into several faces along its axis is merged into one span.
fn bore_records(t: &Topo) -> Vec<Bore> {
    let mut bores: Vec<Bore> = Vec::new();
    for i in 0..t.faces.len() {
        if !is_bore(&t.faces[i]) {
            continue;
        }
        let Some(rd) = round_of(t, i) else { continue };
        // Canonical axis direction (largest component positive) so spans compare.
        let k = (0..3)
            .max_by(|a, b| rd.axis[*a].abs().total_cmp(&rd.axis[*b].abs()))
            .unwrap_or(2);
        let axis = if rd.axis[k] < 0.0 {
            rd.axis.map(|c| -c)
        } else {
            rd.axis
        };
        let mid = dot(rd.center, axis);
        let (s0, s1) = (mid - 0.5 * rd.len, mid + 0.5 * rd.len);
        let r = rd.d / 2.0;
        let dup = bores.iter_mut().find(|b| {
            let v = sub(rd.center, b.center);
            let along = dot(v, b.axis);
            (b.r - r).abs() <= 1e-6
                && dot(b.axis, axis).abs() >= 1.0 - 1e-6
                && (dot(v, v) - along * along).max(0.0).sqrt() <= 1e-6
        });
        match dup {
            Some(b) => {
                b.s0 = b.s0.min(s0);
                b.s1 = b.s1.max(s1);
            }
            None => bores.push(Bore {
                center: rd.center,
                r,
                axis,
                s0,
                s1,
            }),
        }
    }
    bores
}

/// Local wall behind planar face `g` at the fillet `fillet`: the distance from `g` to the nearest
/// opposite-facing planar face behind it whose extent overlaps the fillet across the wall. Falls
/// back to the part's extent along an axis-aligned normal when no such face exists.
fn local_wall(
    t: &Topo,
    g: usize,
    fillet: &crate::select::topo::TFace,
    s: &crate::kernel::Summary,
) -> Option<f64> {
    let Surf::Plane { n, .. } = t.faces[g].surf else {
        return None;
    };
    let tol = t.tol() * 10.0;
    let origin = t.faces[g].center;
    let mut best: Option<f64> = None;
    for (hi, h) in t.faces.iter().enumerate() {
        if hi == g {
            continue;
        }
        let Surf::Plane { n: m, .. } = h.surf else {
            continue;
        };
        if dot(n, m) > -1.0 + 1e-6 {
            continue;
        }
        let d = dot(sub(origin, h.center), n);
        if d <= tol {
            continue;
        }
        // Overlap across the wall: compare extents in the directions perpendicular to `n`.
        let overlaps = (0..3).all(|k| {
            n[k].abs() >= 1.0 - 1e-9
                || (h.bmin[k] <= fillet.bmax[k] + tol && fillet.bmin[k] <= h.bmax[k] + tol)
        });
        if overlaps {
            best = Some(best.map_or(d, |b: f64| b.min(d)));
        }
    }
    best.or_else(|| {
        (0..3)
            .find(|k| n[*k].abs() >= 1.0 - 1e-9)
            .map(|k| s.bbox_max[k] - s.bbox_min[k])
    })
}

/// Runs every rule on one part.
pub fn lint_part(name: &str, part: &Part, t: &Topo, wall: Option<Wall>) -> Vec<Finding> {
    let s = &part.summary;
    let mut out = Vec::new();
    let center = std::array::from_fn(|k| 0.5 * (s.bbox_min[k] + s.bbox_max[k]));
    // Validity and closedness.
    if !s.valid {
        let hint = if s.engine == Engine::Occt {
            "the B-rep check failed; undo the last operation or change its dimensions"
        } else {
            "the mesh has non-finite coordinates; undo the last operation"
        };
        out.push(f(
            "invalid_shape",
            "error",
            name,
            Some(center),
            None,
            None,
            hint,
        ));
    }
    if !s.closed {
        let rule = if s.engine == Engine::Occt {
            "not_closed"
        } else {
            "not_watertight"
        };
        out.push(f(
            rule,
            "error",
            name,
            Some(center),
            None,
            None,
            "the body has open boundaries; check booleans whose operands only touch",
        ));
    }
    if s.volume_mm3.is_nan() || s.volume_mm3 <= 0.0 {
        out.push(f(
            "non_positive_volume",
            "error",
            name,
            Some(center),
            Some(s.volume_mm3),
            Some(0.0),
            "the solid is inside-out or empty",
        ));
    }
    if s.degenerate > 0 {
        out.push(f(
            "degenerate_triangles",
            "error",
            name,
            Some(center),
            Some(s.degenerate as f64),
            Some(0.0),
            "zero-area triangles; avoid coincident vertices or remesh",
        ));
    }
    if let Body::Faceted(m) | Body::Mesh(m) = &part.body {
        let nm = non_manifold_vertices(m);
        if let Some(v) = nm.first() {
            let p = m.vertices[*v];
            out.push(f(
                "non_manifold",
                "error",
                name,
                Some([p.x, p.y, p.z]),
                Some(nm.len() as f64),
                Some(0.0),
                "solids touch at a single vertex; overlap or separate them",
            ));
        }
    }
    // Small and badly shaped faces and edges.
    for face in &t.faces {
        if face.area < TINY_FACE_MM2 {
            out.push(f("tiny_face", "warn", name, Some(face.center), Some(face.area), Some(TINY_FACE_MM2), "a face below 0.01 mm^2 usually comes from nearly coincident geometry; snap dimensions"));
        } else if face.area < SMALL_FEATURE_FRACTION * s.area_mm2 {
            out.push(f(
                "small_feature",
                "info",
                name,
                Some(face.center),
                Some(face.area),
                Some(SMALL_FEATURE_FRACTION * s.area_mm2),
                "very small relative to the part; it may not survive manufacturing",
            ));
        }
    }
    for (fi, face) in t.faces.iter().enumerate() {
        if !matches!(face.surf, Surf::Plane { .. }) || face.area < TINY_FACE_MM2 {
            continue;
        }
        let perimeter: f64 = t.face_edges(fi).iter().map(|e| t.edges[*e].len).sum();
        if perimeter <= 0.0 {
            continue;
        }
        let ratio = 4.0 * std::f64::consts::PI * face.area / (perimeter * perimeter);
        if ratio < SLIVER_RATIO {
            out.push(f(
                "sliver_face",
                "warn",
                name,
                Some(face.center),
                Some(ratio),
                Some(SLIVER_RATIO),
                "long thin face; align nearly coincident faces or widen the feature",
            ));
        }
    }
    for e in &t.edges {
        if e.len < TINY_EDGE_MM {
            out.push(f(
                "tiny_edge",
                "warn",
                name,
                Some(e.mid),
                Some(e.len),
                Some(TINY_EDGE_MM),
                "an edge below 0.01 mm comes from nearly coincident geometry; snap dimensions",
            ));
        }
    }
    // Walls.
    if let Some(w) = wall
        && w.min < MIN_WALL_MM
    {
        out.push(f(
            "thin_wall",
            "warn",
            name,
            Some(w.at_min),
            Some(w.min),
            Some(MIN_WALL_MM),
            "thicken the wall or move nearby features apart",
        ));
    }
    // Holes: distance to the part boundary and to each other.
    let bores = bore_records(t);
    for h in &bores {
        let (c, r, axis) = (h.center, h.r, h.axis);
        let Some(k) = (0..3).find(|k| axis[*k].abs() >= 1.0 - 1e-9) else {
            continue;
        };
        let lig = (0..3)
            .filter(|i| *i != k)
            .map(|i| (c[i] - r - s.bbox_min[i]).min(s.bbox_max[i] - c[i] - r))
            .fold(f64::INFINITY, f64::min);
        let limit = MIN_LIGAMENT_MM.max(r);
        if lig < limit - 1e-9 {
            out.push(f(
                "hole_near_edge",
                "warn",
                name,
                Some(c),
                Some(lig),
                Some(limit),
                "move the hole inward or reduce its diameter",
            ));
        }
    }
    for i in 0..bores.len() {
        for j in i + 1..bores.len() {
            let (hi, hj) = (&bores[i], &bores[j]);
            let v = sub(hj.center, hi.center);
            let along = dot(v, hi.axis);
            let perp = (dot(v, v) - along * along).max(0.0).sqrt();
            if perp <= 1e-6 || dot(hi.axis, hj.axis).abs() < 1.0 - 1e-6 {
                continue;
            }
            // Material between the two bores: radial clearance, and when their axial spans do
            // not overlap (stacked at different heights) the 3D distance across the axial gap.
            let radial = perp - hi.r - hj.r;
            let axial = (hj.s0 - hi.s1).max(hi.s0 - hj.s1);
            let lig = if axial > 1e-9 {
                radial.max(0.0).hypot(axial)
            } else {
                radial
            };
            let limit = MIN_LIGAMENT_MM.max(hi.r.min(hj.r));
            if lig < limit - 1e-9 {
                let mid = std::array::from_fn(|k| 0.5 * (hi.center[k] + hj.center[k]));
                out.push(f(
                    "holes_too_close",
                    "warn",
                    name,
                    Some(mid),
                    Some(lig),
                    Some(limit),
                    "space the holes further apart or make them smaller",
                ));
            }
        }
    }
    // Fillets larger than the walls they blend.
    for (fi, face) in t.faces.iter().enumerate() {
        if !is_fillet(face) {
            continue;
        }
        let Some(r) = face.surf.radius() else {
            continue;
        };
        let mut wall_limit = f64::INFINITY;
        for e in t.face_edges(fi) {
            for g in &t.edges[e].faces {
                if *g != fi
                    && let Some(w) = local_wall(t, *g, face, s)
                {
                    wall_limit = wall_limit.min(w);
                }
            }
        }
        if r > wall_limit + 1e-9 {
            out.push(f(
                "fillet_too_large",
                "warn",
                name,
                Some(face.center),
                Some(r),
                Some(wall_limit),
                "use a fillet radius smaller than the adjacent wall",
            ));
        }
    }
    out
}

/// Sorts findings deterministically: severity, rule, part, then position (z, y, x).
pub fn sort_findings(findings: &mut [Finding]) {
    let sev = |s: &str| match s {
        "error" => 0,
        "warn" => 1,
        _ => 2,
    };
    let q = |v: f64| (v * 1e6).round() as i64;
    findings.sort_by_key(|x| {
        let p = x.at.unwrap_or([0.0; 3]);
        (
            sev(x.severity),
            x.rule,
            x.part.clone(),
            q(p[2]),
            q(p[1]),
            q(p[0]),
        )
    });
}

/// Sorts findings deterministically (severity, rule, position) and renders the payload.
pub fn render(mut findings: Vec<Finding>) -> JsonValue {
    if findings.is_empty() {
        return json_obj(vec![("clean", JsonValue::Bool(true))]);
    }
    sort_findings(&mut findings);
    let total = findings.len();
    let mut out = vec![
        ("clean", JsonValue::Bool(false)),
        (
            "findings",
            JsonValue::Array(
                findings
                    .iter()
                    .take(MAX_FINDINGS)
                    .map(Finding::to_json)
                    .collect(),
            ),
        ),
    ];
    if total > MAX_FINDINGS {
        out.push(("more", JsonValue::Int((total - MAX_FINDINGS) as i64)));
    }
    json_obj(out)
}
