//! Faceted B-rep: turns a closed triangle mesh into a planar-faced `brep_kernel::brep::Solid`.
//!
//! This is the `brep` kernel's backend when the OCCT native bridge cannot be loaded. Edge-connected
//! coplanar triangles are merged into one planar face (outer loop + inner loops for holes); a
//! region whose boundary cannot be chained unambiguously falls back to one face per triangle.
//! The resulting solid passes `Solid::validate` and is written with `brep_kernel::step`.

use std::collections::BTreeMap;

use brep_kernel::brep::{
    CurveGeom, Edge, EdgeId, EdgeLoop, Face, FaceId, OrientedEdge, Solid, SolidId, SurfaceGeom,
    Vertex, VertexId,
};
use brep_kernel::config::{BrepConfig, BrepLimits};
use mesh_kernel::halfedge::Mesh;

use super::mesh::planar_regions;
use crate::error::{ErrorCode, ModelError};

/// Shortest edge a faceted solid may keep (mm); also the weld tolerance after faceted blends.
pub const MIN_EDGE_MM: f64 = 1e-7;

/// Kernel configuration for faceted solids (generous counts; 1e-5 mm incidence tolerance).
pub fn faceted_config() -> Result<BrepConfig, ModelError> {
    BrepConfig::from_limits(BrepLimits {
        max_input_bytes: 64 * 1024 * 1024,
        max_output_bytes: 256 * 1024 * 1024,
        max_entities: 8_000_000,
        max_faces: 1_000_000,
        max_edges: 2_000_000,
        max_vertices: 1_000_000,
        max_nurbs_degree: 12,
        max_nurbs_poles: 256,
        coord_abs_max_mm: 1e6,
        length_min_mm: MIN_EDGE_MM,
        length_max_mm: 1e6,
        radius_min_mm: 1e-4,
        radius_max_mm: 1e6,
        weight_min: 1e-6,
        weight_max: 1e6,
        length_tol_mm: 1e-5,
        normal_tol: 1e-6,
        volume_abs_tol_mm3: 1e-4,
        volume_rel_tol: 1e-8,
        area_abs_tol_mm2: 1e-4,
        area_rel_tol: 1e-8,
        seed: 1,
    })
    .map_err(ModelError::from)
}

type P = [f64; 3];

fn sub(a: P, b: P) -> P {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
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
fn unit(a: P) -> Option<P> {
    let l = dot(a, a).sqrt();
    (l > 0.0 && l.is_finite()).then(|| [a[0] / l, a[1] / l, a[2] / l])
}
fn any_perpendicular(n: P) -> P {
    let helper = if n[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    unit(cross(n, helper)).unwrap_or([1.0, 0.0, 0.0])
}

struct Builder<'a> {
    mesh: &'a Mesh,
    edges: BTreeMap<(usize, usize), EdgeId>,
    edge_list: Vec<Edge>,
    used_vertices: BTreeMap<usize, VertexId>,
}

impl Builder<'_> {
    fn point(&self, v: usize) -> P {
        let p = self.mesh.vertices[v];
        [p.x, p.y, p.z]
    }

    fn vertex(&mut self, v: usize) -> VertexId {
        *self
            .used_vertices
            .entry(v)
            .or_insert(VertexId(v as u64 + 1))
    }

    /// Oriented edge for the directed mesh edge `a -> b`.
    fn oriented(&mut self, a: usize, b: usize) -> Result<OrientedEdge, ModelError> {
        let key = (a.min(b), a.max(b));
        let id = if let Some(id) = self.edges.get(&key) {
            *id
        } else {
            let id = EdgeId(self.edge_list.len() as u64 + 1);
            let (s, e) = key;
            let ps = self.point(s);
            let d = sub(self.point(e), ps);
            let len = dot(d, d).sqrt();
            let dir = unit(d).ok_or_else(|| {
                ModelError::new(
                    ErrorCode::KernelError,
                    "faceted B-rep has a zero-length edge",
                )
            })?;
            let start = self.vertex(s);
            let end = self.vertex(e);
            self.edge_list.push(Edge {
                id,
                start,
                end,
                curve: CurveGeom::Line { origin: ps, dir },
                t_start: 0.0,
                t_end: len,
                tag: None,
            });
            self.edges.insert(key, id);
            id
        };
        Ok(OrientedEdge {
            edge_id: id,
            forward: a < b,
        })
    }

    fn edge_loop(&mut self, verts: &[usize]) -> Result<EdgeLoop, ModelError> {
        let n = verts.len();
        let mut edges = Vec::with_capacity(n);
        for i in 0..n {
            edges.push(self.oriented(verts[i], verts[(i + 1) % n])?);
        }
        Ok(EdgeLoop { edges })
    }
}

fn tri_vertices(mesh: &Mesh, f: usize) -> [usize; 3] {
    let a = &mesh.halfedges[mesh.faces[f]];
    let b = &mesh.halfedges[a.next];
    let c = &mesh.halfedges[b.next];
    [a.origin, b.origin, c.origin]
}

/// Chains a region's boundary half-edges into vertex loops; `None` when ambiguous.
fn region_loops(mesh: &Mesh, region: &[usize], faces: &[usize]) -> Option<Vec<Vec<usize>>> {
    let rid = region[faces[0]];
    let mut outgoing: BTreeMap<usize, usize> = BTreeMap::new();
    for &f in faces {
        let mut h = mesh.faces[f];
        for _ in 0..3 {
            let he = &mesh.halfedges[h];
            let boundary = match he.twin {
                Some(tw) => region[mesh.halfedges[tw].face] != rid,
                None => true,
            };
            if boundary && outgoing.insert(he.origin, h).is_some() {
                return None;
            }
            h = he.next;
        }
    }
    let mut loops = Vec::new();
    let mut remaining = outgoing.clone();
    while let Some((&start_v, _)) = remaining.iter().next() {
        let mut lp = Vec::new();
        let mut v = start_v;
        loop {
            let h = remaining.remove(&v)?;
            lp.push(v);
            v = mesh.halfedges[mesh.halfedges[h].next].origin;
            if v == start_v {
                break;
            }
            if lp.len() > outgoing.len() {
                return None;
            }
        }
        loops.push(lp);
    }
    Some(loops)
}

fn loop_area(points: &[P], n: P, u: P) -> f64 {
    let v = cross(n, u);
    let m = points.len();
    let mut s = 0.0;
    for i in 0..m {
        let a = points[i];
        let b = points[(i + 1) % m];
        s += dot(a, u) * dot(b, v) - dot(b, u) * dot(a, v);
    }
    0.5 * s
}

/// Builds a validated faceted solid from a closed, outward-oriented mesh.
pub fn mesh_to_solid(mesh: &Mesh, config: &BrepConfig) -> Result<Solid, ModelError> {
    if !mesh.is_watertight() {
        return Err(ModelError::new(
            ErrorCode::KernelError,
            "faceted B-rep needs a watertight mesh",
        ));
    }
    let region = planar_regions(mesh);
    let mut by_region: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (f, &r) in region.iter().enumerate() {
        by_region.entry(r).or_default().push(f);
    }
    let mut b = Builder {
        mesh,
        edges: BTreeMap::new(),
        edge_list: Vec::new(),
        used_vertices: BTreeMap::new(),
    };
    let mut faces = Vec::new();
    let tol = config.length_tol_mm * 0.5;
    for faces_in in by_region.values() {
        let merged = merged_face(&mut b, &region, faces_in, tol, faces.len())?;
        match merged {
            Some(face) => faces.push(face),
            None => {
                for &f in faces_in {
                    let tv = tri_vertices(mesh, f);
                    let pts = tv.map(|v| b.point(v));
                    let Some(n) = unit(cross(sub(pts[1], pts[0]), sub(pts[2], pts[0]))) else {
                        return Err(ModelError::new(
                            ErrorCode::KernelError,
                            "faceted B-rep has a degenerate triangle",
                        ));
                    };
                    let outer = b.edge_loop(&tv)?;
                    faces.push(Face {
                        id: FaceId(faces.len() as u64 + 1),
                        surface: SurfaceGeom::Plane {
                            origin: pts[0],
                            normal: n,
                            ref_dir: any_perpendicular(n),
                        },
                        same_sense: true,
                        outer_loop: outer,
                        inner_loops: Vec::new(),
                        tag: None,
                    });
                }
            }
        }
    }
    let vertices = b
        .used_vertices
        .iter()
        .map(|(&v, &id)| Vertex {
            id,
            point: b.point(v),
        })
        .collect();
    Solid::from_parts(SolidId(1), 1, vertices, b.edge_list, faces, config).map_err(|e| {
        ModelError::new(
            ErrorCode::KernelError,
            format!("faceted B-rep failed validation: {e}"),
        )
    })
}

fn merged_face(
    b: &mut Builder<'_>,
    region: &[usize],
    faces_in: &[usize],
    tol: f64,
    face_index: usize,
) -> Result<Option<Face>, ModelError> {
    let mesh = b.mesh;
    // Area-weighted normal of the region.
    let mut acc = [0.0; 3];
    for &f in faces_in {
        let p = tri_vertices(mesh, f).map(|v| b.point(v));
        let c = cross(sub(p[1], p[0]), sub(p[2], p[0]));
        acc = [acc[0] + c[0], acc[1] + c[1], acc[2] + c[2]];
    }
    let Some(n) = unit(acc) else {
        return Ok(None);
    };
    let Some(loops) = region_loops(mesh, region, faces_in) else {
        return Ok(None);
    };
    let origin = b.point(loops[0][0]);
    for &f in faces_in {
        for v in tri_vertices(mesh, f) {
            if dot(sub(b.point(v), origin), n).abs() > tol {
                return Ok(None);
            }
        }
    }
    let u = any_perpendicular(n);
    let mut outer: Option<Vec<usize>> = None;
    let mut inner = Vec::new();
    for lp in loops {
        let pts: Vec<P> = lp.iter().map(|&v| b.point(v)).collect();
        if loop_area(&pts, n, u) > 0.0 {
            if outer.is_some() {
                return Ok(None);
            }
            outer = Some(lp);
        } else {
            inner.push(lp);
        }
    }
    let Some(outer) = outer else {
        return Ok(None);
    };
    let outer_loop = b.edge_loop(&outer)?;
    let mut inner_loops = Vec::with_capacity(inner.len());
    for lp in &inner {
        inner_loops.push(b.edge_loop(lp)?);
    }
    Ok(Some(Face {
        id: FaceId(face_index as u64 + 1),
        surface: SurfaceGeom::Plane {
            origin,
            normal: n,
            ref_dir: u,
        },
        same_sense: true,
        outer_loop,
        inner_loops,
        tag: None,
    }))
}

/// AP214 (`AUTOMOTIVE_DESIGN`) STEP text for a faceted solid, via `brep_kernel::step`.
pub fn step_bytes(mesh: &Mesh) -> Result<Vec<u8>, ModelError> {
    let config = faceted_config()?;
    let solid = mesh_to_solid(mesh, &config)?;
    let text = brep_kernel::step::export_step_solid(&solid, &config)?;
    Ok(text.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::mesh::{BoolKind, boolean_op, box_mesh, cylinder_mesh};

    #[test]
    fn box_becomes_six_planar_faces_and_round_trips_step() {
        let m = box_mesh([0.0; 3], [10.0, 20.0, 5.0]).unwrap();
        let cfg = faceted_config().unwrap();
        let solid = mesh_to_solid(&m, &cfg).unwrap();
        assert_eq!(solid.faces().len(), 6);
        assert_eq!(solid.edges().len(), 12);
        let vol = solid.mass_properties().unwrap().volume_mm3;
        assert!((vol - 1000.0).abs() < 1e-6);
        let text = brep_kernel::step::export_step_solid(&solid, &cfg).unwrap();
        let back = brep_kernel::step::import_step_solid(&text, &cfg).unwrap();
        let back_vol = back.solid.mass_properties().unwrap().volume_mm3;
        assert!((back_vol - 1000.0).abs() < 1e-6);
    }

    #[test]
    fn plate_with_hole_keeps_inner_loops() {
        let plate = box_mesh([0.0; 3], [40.0, 30.0, 5.0]).unwrap();
        let tool = cylinder_mesh([20.0, 15.0, -1.0], 4.0, 7.0).unwrap();
        let cut = boolean_op(&plate, &tool, BoolKind::Cut).unwrap();
        let cfg = faceted_config().unwrap();
        let solid = mesh_to_solid(&cut, &cfg).unwrap();
        let with_holes = solid
            .faces()
            .iter()
            .filter(|f| !f.inner_loops.is_empty())
            .count();
        assert_eq!(with_holes, 2, "top and bottom faces carry the hole rim");
        let text = brep_kernel::step::export_step_solid(&solid, &cfg).unwrap();
        assert!(text.starts_with("ISO-10303-21;"));
    }
}
