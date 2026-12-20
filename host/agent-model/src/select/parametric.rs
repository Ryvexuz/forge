//! Mapping between DSL selectors / attributed topology and `parametric_cad` semantic references.
//!
//! * Faces attributed to a feature map to `SemanticRef::FaceByProvenance { owner_feature, role,
//!   local_id }`; edges between two attributed faces map to `SemanticRef::EdgeBySharedFaces`.
//!   Their text form (`boss/cap_end`, `base/side_wall:1&base/cap_end`) is what dry runs report
//!   as `ref`: it names geometry by the feature that made it, so it survives dimension edits.
//! * Edge selectors map onto `parametric_cad::model::EdgeSelector` where an equivalent exists
//!   (`all` -> `AllEdges`, `near(..)` -> `NearPoint`, `feature(c).base_junction` on a cylinder ->
//!   `CircularJunction`, `vertical` on a single prism -> `PrismSideEdges`). Fillets and chamfers
//!   resolve such selectors through the feature's defining dimensions, the same way
//!   `parametric_cad` re-resolves `FilletSet` selectors after an edit.

use brep_kernel::brep::TopoRole;
use parametric_cad::model::{CylinderEnd, EdgeSelector, FeatureId, SemanticRef};

use super::topo::{Curve, TEdge, TFace, Topo};
use super::{NEAR_TOL_MM, Sel, nearest_within};
use crate::prov::{FeatGeom, FeatureRec, Role, V3, add, dist, scale};

fn fid(k: usize) -> FeatureId {
    FeatureId(k as u64 + 1)
}

/// Index of feature `k` among the features sharing its name.
fn local_id(feats: &[FeatureRec], k: usize) -> u32 {
    feats[..k]
        .iter()
        .filter(|f| f.name == feats[k].name)
        .count() as u32
}

/// `FaceByProvenance` for an attributed face.
pub fn face_semantic_ref(feats: &[FeatureRec], f: &TFace) -> Option<SemanticRef> {
    let a = f.attr?;
    Some(SemanticRef::FaceByProvenance {
        owner_feature: fid(a.feat),
        role: a.role,
        local_id: local_id(feats, a.feat),
    })
}

/// `EdgeBySharedFaces` for an edge whose two faces are attributed.
pub fn edge_semantic_ref(topo: &Topo, feats: &[FeatureRec], e: &TEdge) -> Option<SemanticRef> {
    let [a, b] = e.faces.as_slice() else {
        return None;
    };
    let fa = face_semantic_ref(feats, &topo.faces[*a])?;
    let fb = face_semantic_ref(feats, &topo.faces[*b])?;
    Some(SemanticRef::EdgeBySharedFaces {
        face_a: Box::new(fa),
        face_b: Box::new(fb),
        tag: None,
    })
}

fn role_text(r: TopoRole) -> String {
    match r {
        TopoRole::CapStart => "cap_start".into(),
        TopoRole::CapEnd => "cap_end".into(),
        TopoRole::SideWall(i) => format!("side_wall:{i}"),
        TopoRole::RevolveStep(i) => format!("revolve_step:{i}"),
        TopoRole::RevolveOuter(i) => format!("revolve_outer:{i}"),
        TopoRole::FilletCyl(i) => format!("fillet:{i}"),
        TopoRole::ChamferBevel(i) => format!("chamfer:{i}"),
        TopoRole::BossWall(i) => format!("boss_wall:{i}"),
        TopoRole::BossTop => "boss_top".into(),
        TopoRole::Imported(i) => format!("imported:{i}"),
    }
}

fn ref_text(feats: &[FeatureRec], r: &SemanticRef) -> Option<String> {
    match r {
        SemanticRef::FaceByProvenance {
            owner_feature,
            role,
            local_id,
        } => {
            let k = usize::try_from(owner_feature.0.checked_sub(1)?).ok()?;
            let f = feats.get(k)?;
            let shared = feats.iter().filter(|g| g.name == f.name).count() > 1;
            Some(if shared {
                format!("{}#{local_id}/{}", f.name, role_text(*role))
            } else {
                format!("{}/{}", f.name, role_text(*role))
            })
        }
        SemanticRef::EdgeBySharedFaces { face_a, face_b, .. } => {
            let mut parts = [ref_text(feats, face_a)?, ref_text(feats, face_b)?];
            parts.sort();
            Some(parts.join("&"))
        }
        SemanticRef::EdgeByProvenance { .. } => None,
    }
}

pub fn face_ref_text(feats: &[FeatureRec], f: &TFace) -> Option<String> {
    ref_text(feats, &face_semantic_ref(feats, f)?)
}

pub fn edge_ref_text(topo: &Topo, feats: &[FeatureRec], e: &TEdge) -> Option<String> {
    ref_text(feats, &edge_semantic_ref(topo, feats, e)?)
}

fn newest(feats: &[FeatureRec], name: &str) -> Option<usize> {
    feats.iter().rposition(|f| f.name == name)
}

fn prism_like_vertical(f: &FeatureRec) -> bool {
    f.role == Role::Add
        && matches!(f.geom, FeatGeom::Block { .. } | FeatGeom::Prism { .. })
        && f.geom.up().is_some_and(|u| u[2].abs() >= 1.0 - 1e-9)
}

/// The `parametric_cad` edge selector equivalent to `sel`, when one exists.
pub fn edge_selector(sel: &Sel, feats: &[FeatureRec]) -> Option<EdgeSelector> {
    match sel {
        Sel::Word(w) if w == "all" => Some(EdgeSelector::AllEdges),
        Sel::Near { p, tol } => Some(EdgeSelector::NearPoint {
            point_mm: *p,
            tol_mm: tol.unwrap_or(NEAR_TOL_MM),
        }),
        Sel::Word(w) if w == "vertical" => {
            let solids: Vec<usize> = feats
                .iter()
                .enumerate()
                // Features that can contribute straight edges (cut cylinders only add circles).
                .filter(|(_, f)| {
                    !matches!(f.geom, FeatGeom::EdgeSet { .. })
                        && !(f.role == Role::Cut && matches!(f.geom, FeatGeom::Cyl { .. }))
                })
                .map(|(i, _)| i)
                .collect();
            match solids.as_slice() {
                [k] if prism_like_vertical(&feats[*k]) => Some(EdgeSelector::PrismSideEdges {
                    prism_feature: fid(*k),
                }),
                _ => None,
            }
        }
        Sel::Chain(a, b) => {
            let (Sel::Feature(name), Sel::Word(w)) = (a.as_ref(), b.as_ref()) else {
                return None;
            };
            let k = newest(feats, name)?;
            match (w.as_str(), &feats[k].geom) {
                ("base_junction", FeatGeom::Cyl { .. }) if feats[k].role == Role::Add => {
                    Some(EdgeSelector::CircularJunction {
                        cylinder_feature: fid(k),
                        end: CylinderEnd::Start,
                    })
                }
                ("vertical", _) if prism_like_vertical(&feats[k]) => {
                    Some(EdgeSelector::PrismSideEdges {
                        prism_feature: fid(k),
                    })
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Text form of an edge selector for dry runs.
pub fn describe(es: &EdgeSelector) -> String {
    let n = crate::eval::fmt_num;
    match es {
        EdgeSelector::AllEdges => "AllEdges".into(),
        EdgeSelector::CircularJunction {
            cylinder_feature,
            end,
        } => format!("CircularJunction(f{}, {end:?})", cylinder_feature.0),
        EdgeSelector::PrismSideEdges { prism_feature } => {
            format!("PrismSideEdges(f{})", prism_feature.0)
        }
        EdgeSelector::NearPoint {
            point_mm: p,
            tol_mm,
        } => format!(
            "NearPoint(({}, {}, {}), {})",
            n(p[0]),
            n(p[1]),
            n(p[2]),
            n(*tol_mm)
        ),
    }
}

/// Matching tolerance used by `parametric_cad` when it re-resolves edge selectors (mm).
const PARAM_TOL_MM: f64 = 1e-2;

fn feature(feats: &[FeatureRec], id: FeatureId) -> Option<&FeatureRec> {
    usize::try_from(id.0.checked_sub(1)?)
        .ok()
        .and_then(|k| feats.get(k))
}

/// Resolves an edge selector through the defining dimensions of its feature.
///
/// Returns edge indices (unordered); empty when the feature's edges are no longer present.
pub fn resolve_edge_selector(es: &EdgeSelector, topo: &Topo, feats: &[FeatureRec]) -> Vec<usize> {
    let all = 0..topo.edges.len();
    match es {
        EdgeSelector::AllEdges => all.collect(),
        // Same rule as `inspect what=select`: the edges nearest the point, if within `tol_mm`.
        EdgeSelector::NearPoint { point_mm, tol_mm } => {
            nearest_within(all, |i| topo.edges[i].distance_to(*point_mm), *tol_mm)
                .into_iter()
                .collect()
        }
        EdgeSelector::CircularJunction {
            cylinder_feature,
            end,
        } => {
            let Some(FeatGeom::Cyl { base, axis, r, h }) =
                feature(feats, *cylinder_feature).map(|f| &f.geom)
            else {
                return Vec::new();
            };
            let target = match end {
                CylinderEnd::Start => *base,
                CylinderEnd::End => add(*base, scale(*axis, *h)),
            };
            all.filter(|i| {
                matches!(topo.edges[*i].curve, Curve::Circle { center, r: er, .. }
                    if dist(center, target) <= PARAM_TOL_MM && (er - r).abs() <= PARAM_TOL_MM)
            })
            .collect()
        }
        EdgeSelector::PrismSideEdges { prism_feature } => {
            let Some(f) = feature(feats, *prism_feature) else {
                return Vec::new();
            };
            let expected: Vec<V3> = match &f.geom {
                FeatGeom::Block { origin, axes, size } => (0..4)
                    .map(|k| {
                        let mut p = add(*origin, scale(axes[2], size[2] / 2.0));
                        if k == 1 || k == 2 {
                            p = add(p, scale(axes[0], size[0]));
                        }
                        if k >= 2 {
                            p = add(p, scale(axes[1], size[1]));
                        }
                        p
                    })
                    .collect(),
                FeatGeom::Prism {
                    origin,
                    u,
                    v,
                    n,
                    profile,
                    h,
                } => profile
                    .iter()
                    .map(|q| {
                        add(
                            add(*origin, add(scale(*u, q[0]), scale(*v, q[1]))),
                            scale(*n, h / 2.0),
                        )
                    })
                    .collect(),
                _ => return Vec::new(),
            };
            let mut out = Vec::new();
            for e in expected {
                if let Some(i) = all
                    .clone()
                    .find(|i| dist(topo.edges[*i].mid, e) <= PARAM_TOL_MM && !out.contains(i))
                {
                    out.push(i);
                }
            }
            out
        }
    }
}
