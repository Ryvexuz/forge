//! `inspect what=features`: deterministic geometry facts of a part.
//!
//! Planar faces grouped by direction (area, plane offsets), bores (internal cylinders: diameter,
//! axis, center, depth, through), bosses (external cylinders off the silhouette), fillet and
//! chamfer faces, mass properties, topological counts and the Euler characteristic, and a
//! sampled wall thickness (rays cast inward from a deterministic subset of triangles through
//! the `mesh_kernel::spatial` BVH). Reports are cached per part revision by the session.

use std::collections::BTreeMap;

use agent_api::JsonValue;
use agent_api::mcp::json_obj;
use mesh_kernel::halfedge::Mesh;
use mesh_kernel::spatial::{RayCulling, SpatialMeshQuery};
use mesh_kernel::vec3::Vec3;

use crate::diff::num;
use crate::error::{ErrorCode, ModelError};
use crate::kernel::{Body, Engine};
use crate::prov::{V3, add, dot, scale, sub};
use crate::select::topo::{Surf, TFace, Topo};
use crate::select::{is_bore, is_boss, is_chamfer, is_fillet};
use crate::session::Part;

/// Most triangles sampled for wall thickness.
pub const WALL_SAMPLES: usize = 512;
/// Tessellation deflection (mm) used to sample OCCT bodies.
pub const WALL_DEFLECTION_MM: f64 = 0.1;

/// Sampled wall thickness (mm).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Wall {
    pub min: f64,
    pub p01: f64,
    pub median: f64,
    pub samples: usize,
    /// Sample point of the thinnest wall.
    pub at_min: V3,
}

fn sample_mesh(body: &Body) -> Result<std::borrow::Cow<'_, Mesh>, ModelError> {
    match body {
        Body::Occt(s) => Ok(std::borrow::Cow::Owned(crate::kernel::occt::to_mesh(
            s,
            WALL_DEFLECTION_MM,
        )?)),
        Body::Faceted(m) | Body::Mesh(m) => Ok(std::borrow::Cow::Borrowed(m.as_ref())),
    }
}

/// Wall thickness from inward rays at the centroids of every k-th triangle.
pub fn wall_thickness(body: &Body) -> Result<Option<Wall>, ModelError> {
    let mesh = sample_mesh(body)?;
    if !mesh.is_watertight() {
        return Ok(None);
    }
    // Non-finite coordinates make the BVH fail; lint reports those as `invalid_shape` instead.
    let (v, t) = mesh.to_triangles();
    if t.is_empty()
        || v.iter()
            .any(|p| !(p.x.is_finite() && p.y.is_finite() && p.z.is_finite()))
    {
        return Ok(None);
    }
    let q = SpatialMeshQuery::from_mesh_oriented(&mesh)
        .map_err(|e| ModelError::new(ErrorCode::KernelError, format!("wall thickness BVH: {e}")))?;
    let (lo, hi) = q.aabb();
    let diag = (hi - lo).length();
    let offset = (diag * 1e-6).max(1e-4);
    let stride = t.len().div_ceil(WALL_SAMPLES).max(1);
    let mut samples: Vec<(f64, V3)> = Vec::new();
    for tri in t.iter().step_by(stride) {
        let (a, b, c) = (v[tri[0]], v[tri[1]], v[tri[2]]);
        let n = (b - a).cross(c - a);
        let len = n.length();
        if len <= 1e-12 {
            continue;
        }
        let n = n * (1.0 / len);
        let centroid = (a + b + c) * (1.0 / 3.0);
        let origin = centroid - n * offset;
        let dir = Vec3::new(-n.x, -n.y, -n.z);
        if let Some(hit) = q.cast_ray(origin, dir, f64::INFINITY, false, RayCulling::TwoSided) {
            let th = hit.time_of_impact + offset;
            if th.is_finite() && th > 0.0 {
                samples.push((th, [centroid.x, centroid.y, centroid.z]));
            }
        }
    }
    if samples.is_empty() {
        return Ok(None);
    }
    samples.sort_by(|x, y| {
        x.0.total_cmp(&y.0)
            .then(x.1.partial_cmp(&y.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    let n = samples.len();
    Ok(Some(Wall {
        min: samples[0].0,
        p01: samples[(n - 1) / 100].0,
        median: samples[n / 2].0,
        samples: n,
        at_min: samples[0].1,
    }))
}

fn tri(v: V3) -> JsonValue {
    JsonValue::Array(v.iter().map(|c| num(*c, 3)).collect())
}

/// `+x`, `-z`... for axis-aligned directions, else the rounded vector.
pub fn dir_label(n: V3) -> JsonValue {
    for (k, name) in ["x", "y", "z"].iter().enumerate() {
        if n[k].abs() >= 1.0 - 1e-9 {
            let s = if n[k] > 0.0 { "+" } else { "-" };
            return JsonValue::String(format!("{s}{name}"));
        }
    }
    tri(n)
}

/// Axial extent `(t0, t1)` of a face's bounding box along the line `(o, axis)`.
pub fn axial_extent(f: &TFace, o: V3, axis: V3) -> (f64, f64) {
    corners(f.bmin, f.bmax)
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), c| {
            let t = dot(sub(*c, o), axis);
            (lo.min(t), hi.max(t))
        })
}

pub fn corners(lo: V3, hi: V3) -> [V3; 8] {
    std::array::from_fn(|k| {
        [
            if k & 1 == 0 { lo[0] } else { hi[0] },
            if k & 2 == 0 { lo[1] } else { hi[1] },
            if k & 4 == 0 { lo[2] } else { hi[2] },
        ]
    })
}

/// A bore/boss record: `(d, axis, center, length, through)`.
pub struct Round {
    pub d: f64,
    pub axis: V3,
    pub center: V3,
    pub len: f64,
    pub through: bool,
}

/// Cylinder facts for face `fi`. A bore is blind when a flat face that fits inside its radius
/// (the hole bottom) borders it.
pub fn round_of(t: &Topo, fi: usize) -> Option<Round> {
    let f = &t.faces[fi];
    let Surf::Cyl {
        origin, axis, r, ..
    } = f.surf
    else {
        return None;
    };
    let (t0, t1) = axial_extent(f, origin, axis);
    let tol = t.tol() * 10.0;
    let capped = t.face_edges(fi).iter().any(|e| {
        t.edges[*e].faces.iter().any(|g| {
            let g = &t.faces[*g];
            let Surf::Plane { n, .. } = g.surf else {
                return false;
            };
            dot(n, axis).abs() >= 1.0 - 1e-6
                && corners(g.bmin, g.bmax).iter().all(|c| {
                    crate::prov::line_dist(*c, origin, axis).0 <= r * std::f64::consts::SQRT_2 + tol
                })
        })
    });
    Some(Round {
        d: 2.0 * r,
        axis,
        center: add(origin, scale(axis, 0.5 * (t0 + t1))),
        len: t1 - t0,
        through: !capped,
    })
}

/// Builds the features report for `part`.
pub fn report(name: &str, part: &Part, t: &Topo, wall: Option<Wall>) -> JsonValue {
    let s = &part.summary;
    let mut planar: BTreeMap<String, (JsonValue, usize, f64, Vec<i64>)> = BTreeMap::new();
    let mut bores = Vec::new();
    let mut bosses = Vec::new();
    let mut fillets: BTreeMap<i64, usize> = BTreeMap::new();
    let (mut chamfers, mut chamfer_area) = (0usize, 0.0);
    let mut faces: Vec<(usize, &TFace)> = t.faces.iter().enumerate().collect();
    faces.sort_by_key(|(_, f)| {
        (
            (f.center[2] * 1e6).round() as i64,
            (f.center[1] * 1e6).round() as i64,
            (f.center[0] * 1e6).round() as i64,
            f.id,
        )
    });
    for (fi, f) in faces {
        if is_fillet(f) {
            if let Some(r) = f.surf.radius() {
                *fillets.entry((r * 1000.0).round() as i64).or_default() += 1;
            }
            continue;
        }
        if is_chamfer(f) {
            chamfers += 1;
            chamfer_area += f.area;
            continue;
        }
        match f.surf {
            Surf::Plane { n, d } => {
                let label = dir_label(n);
                let key = crate::diff::to_text(&label);
                let e = planar.entry(key).or_insert((label, 0, 0.0, Vec::new()));
                e.1 += 1;
                e.2 += f.area;
                let off = (d * 1000.0).round() as i64;
                if !e.3.contains(&off) {
                    e.3.push(off);
                }
            }
            Surf::Cyl { .. } if is_bore(f) || is_boss(t, f) => {
                let Some(rd) = round_of(t, fi) else { continue };
                let mut m = vec![
                    ("d", num(rd.d, 3)),
                    ("axis", dir_label(rd.axis)),
                    ("at", tri(rd.center)),
                ];
                if is_bore(f) {
                    if rd.through {
                        m.push(("through", JsonValue::Bool(true)));
                    } else {
                        m.push(("depth", num(rd.len, 3)));
                    }
                    bores.push(json_obj(m));
                } else {
                    m.push(("h", num(rd.len, 3)));
                    bosses.push(json_obj(m));
                }
            }
            _ => {}
        }
    }
    let planar_json: Vec<JsonValue> = planar
        .into_values()
        .map(|(label, count, area, mut offs)| {
            offs.sort_unstable();
            offs.truncate(16);
            json_obj(vec![
                ("dir", label),
                ("faces", JsonValue::Int(count as i64)),
                ("area", num(area, 1)),
                (
                    "at",
                    JsonValue::Array(offs.iter().map(|o| num(*o as f64 / 1000.0, 3)).collect()),
                ),
            ])
        })
        .collect();
    let euler = match (&part.body, s.euler) {
        (_, Some(e)) => Some(e),
        (Body::Occt(sh), None) => sh
            .counts()
            .ok()
            .map(|c| i64::from(c.vertices) - i64::from(c.edges) + i64::from(c.faces)),
        _ => None,
    };
    let mut counts = vec![
        ("faces", JsonValue::Int(t.faces.len() as i64)),
        ("edges", JsonValue::Int(t.edges.len() as i64)),
        ("solids", JsonValue::Int(s.solids as i64)),
    ];
    if let Some(e) = euler {
        counts.push(("euler", JsonValue::Int(e)));
    }
    let mut out = vec![
        ("part", JsonValue::String(name.into())),
        (
            "kernel",
            JsonValue::String(s.engine.kernel().as_str().into()),
        ),
        ("backend", JsonValue::String(s.engine.backend_name().into())),
        (
            "bbox_mm",
            JsonValue::Array(vec![tri(s.bbox_min), tri(s.bbox_max)]),
        ),
        ("volume_mm3", num(s.volume_mm3, 1)),
        ("area_mm2", num(s.area_mm2, 1)),
        ("counts", json_obj(counts)),
        ("planar", JsonValue::Array(planar_json)),
    ];
    if !bores.is_empty() {
        out.push(("bores", JsonValue::Array(bores)));
    }
    if !bosses.is_empty() {
        out.push(("bosses", JsonValue::Array(bosses)));
    }
    if !fillets.is_empty() {
        out.push((
            "fillets",
            JsonValue::Array(
                fillets
                    .into_iter()
                    .map(|(r, n)| {
                        json_obj(vec![
                            ("r", num(r as f64 / 1000.0, 3)),
                            ("faces", JsonValue::Int(n as i64)),
                        ])
                    })
                    .collect(),
            ),
        ));
    }
    if chamfers > 0 {
        out.push((
            "chamfers",
            json_obj(vec![
                ("faces", JsonValue::Int(chamfers as i64)),
                ("area", num(chamfer_area, 2)),
            ]),
        ));
    }
    if let Some(w) = wall {
        out.push((
            "wall_mm",
            json_obj(vec![
                ("min", num(w.min, 3)),
                ("p01", num(w.p01, 3)),
                ("median", num(w.median, 3)),
                ("samples", JsonValue::Int(w.samples as i64)),
            ]),
        ));
    }
    if s.engine == Engine::Mesh {
        out.push((
            "note",
            JsonValue::String(
                "mesh faces are planar regions; curved faces are recognised from recorded features"
                    .into(),
            ),
        ));
    }
    json_obj(out)
}
