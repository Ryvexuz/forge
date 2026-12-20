//! Logical faces and edges of a body, the common ground for selectors, `inspect features` and lint.
//!
//! * OCCT bodies: analytic faces from `OcctShape::inspect_faces` and edges from
//!   `inspect_edges` (seam edges dropped).
//! * Faceted and mesh bodies: edge-connected coplanar triangles form planar regions; regions
//!   that lie on a cylinder or sphere recorded in the body's provenance merge into one curved
//!   face; chains of triangle edges between two logical faces form the logical edges.
//!
//! Every face is attributed (when possible) to the newest feature whose defining surface it lies
//! on, with a `parametric_cad`-style [`TopoRole`].

use std::collections::BTreeMap;

use brep_kernel::brep::TopoRole;
use brep_kernel::occt_native::{OcctEdgeCurve, OcctSurfaceKind};
use mesh_kernel::halfedge::Mesh;

use crate::error::{ErrorCode, ModelError};
use crate::kernel::{Body, Engine};
use crate::prov::{
    FeatGeom, FeatureRec, Role, V3, add, cross, dist, dot, line_dist, norm, scale, sub, unit,
};

/// Edge sample deflection (mm) for OCCT edge inspection.
pub const EDGE_DEFLECTION_MM: f64 = 0.05;

/// Analytic (or recognised) surface of a logical face.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Surf {
    /// Unit outward normal `n`, plane `n . p = d`.
    Plane {
        n: V3,
        d: f64,
    },
    Cyl {
        origin: V3,
        axis: V3,
        r: f64,
        internal: bool,
    },
    Cone {
        origin: V3,
        axis: V3,
        internal: bool,
    },
    Sphere {
        c: V3,
        r: f64,
        internal: bool,
    },
    Torus {
        c: V3,
        axis: V3,
        major: f64,
        minor: f64,
        internal: bool,
    },
    Other,
}

impl Surf {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Plane { .. } => "plane",
            Self::Cyl { .. } => "cylinder",
            Self::Cone { .. } => "cone",
            Self::Sphere { .. } => "sphere",
            Self::Torus { .. } => "torus",
            Self::Other => "other",
        }
    }

    pub fn internal(&self) -> bool {
        match *self {
            Self::Cyl { internal, .. }
            | Self::Cone { internal, .. }
            | Self::Sphere { internal, .. }
            | Self::Torus { internal, .. } => internal,
            Self::Plane { .. } | Self::Other => false,
        }
    }

    /// Radius of a cylinder/sphere, minor radius of a torus.
    pub fn radius(&self) -> Option<f64> {
        match *self {
            Self::Cyl { r, .. } | Self::Sphere { r, .. } => Some(r),
            Self::Torus { minor, .. } => Some(minor),
            _ => None,
        }
    }

    /// Outward unit normal at a point on (or near) the surface.
    pub fn normal_at(&self, p: V3) -> Option<V3> {
        let flip = |v: V3, internal: bool| if internal { scale(v, -1.0) } else { v };
        match *self {
            Self::Plane { n, .. } => Some(n),
            Self::Cyl {
                origin,
                axis,
                internal,
                ..
            }
            | Self::Cone {
                origin,
                axis,
                internal,
            } => {
                let v = sub(p, origin);
                unit(sub(v, scale(axis, dot(v, axis)))).map(|r| flip(r, internal))
            }
            Self::Sphere { c, internal, .. } => unit(sub(p, c)).map(|r| flip(r, internal)),
            Self::Torus {
                c,
                axis,
                major,
                internal,
                ..
            } => {
                let q = sub(p, c);
                let radial = unit(sub(q, scale(axis, dot(q, axis))))?;
                let ring = add(c, scale(radial, major));
                unit(sub(p, ring)).map(|r| flip(r, internal))
            }
            Self::Other => None,
        }
    }
}

/// Attribution of a face to a feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attr {
    /// Index into the body's feature list.
    pub feat: usize,
    pub role: TopoRole,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TFace {
    /// Kernel id (OCCT face id, or region index for triangle bodies).
    pub id: u32,
    pub surf: Surf,
    pub area: f64,
    pub bmin: V3,
    pub bmax: V3,
    /// A point representative of the face (area centroid for triangle bodies).
    pub center: V3,
    /// Cylinder covering less than a full turn.
    pub partial: bool,
    pub attr: Option<Attr>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Curve {
    Line {
        a: V3,
        b: V3,
    },
    Circle {
        center: V3,
        normal: V3,
        r: f64,
        full: bool,
    },
    Poly,
}

impl Curve {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Line { .. } => "line",
            Self::Circle { full: true, .. } => "circle",
            Self::Circle { .. } => "arc",
            Self::Poly => "curve",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TEdge {
    pub id: u32,
    pub curve: Curve,
    pub mid: V3,
    pub len: f64,
    /// Indices into [`Topo::faces`] (one or two).
    pub faces: Vec<usize>,
    /// Polyline through the edge, endpoints first and last.
    pub pts: Vec<V3>,
    /// Outward normals of the adjacent faces at the midpoint (same order as `faces`).
    pub normals: Vec<V3>,
    /// In-face unit directions from the edge into each adjacent face (triangle bodies, and OCCT
    /// straight edges between two planes).
    pub inward: Vec<V3>,
}

impl TEdge {
    /// Canonical position: the center of a full circle (independent of where the kernel starts
    /// the loop), else the midpoint.
    pub fn anchor(&self) -> V3 {
        match self.curve {
            Curve::Circle {
                center, full: true, ..
            } => center,
            _ => self.mid,
        }
    }

    pub fn closed(&self) -> bool {
        self.pts.len() > 2 && dist(self.pts[0], self.pts[self.pts.len() - 1]) <= 1e-6
    }

    /// Dihedral angle between the adjacent faces' normals (radians); 0 for tangent edges.
    pub fn bend(&self) -> Option<f64> {
        match self.normals.as_slice() {
            [a, b] => Some(dot(*a, *b).clamp(-1.0, 1.0).acos()),
            _ => None,
        }
    }

    /// Shortest distance from `p` to the edge polyline.
    pub fn distance_to(&self, p: V3) -> f64 {
        if let Curve::Circle {
            center,
            normal,
            r,
            full: true,
        } = self.curve
        {
            let v = sub(p, center);
            let h = dot(v, normal);
            let radial = norm(sub(v, scale(normal, h)));
            return ((radial - r).powi(2) + h * h).sqrt();
        }
        let mut best = f64::INFINITY;
        for w in self.pts.windows(2) {
            best = best.min(seg_dist(p, w[0], w[1]));
        }
        if self.pts.len() == 1 {
            best = dist(p, self.pts[0]);
        }
        best
    }
}

fn seg_dist(p: V3, a: V3, b: V3) -> f64 {
    let ab = sub(b, a);
    let l2 = dot(ab, ab);
    let t = if l2 <= 0.0 {
        0.0
    } else {
        (dot(sub(p, a), ab) / l2).clamp(0.0, 1.0)
    };
    dist(p, add(a, scale(ab, t)))
}

/// Logical topology of one body.
#[derive(Debug, Clone, PartialEq)]
pub struct Topo {
    pub engine: Engine,
    pub faces: Vec<TFace>,
    pub edges: Vec<TEdge>,
    pub bmin: V3,
    pub bmax: V3,
}

impl Topo {
    /// Scale-aware geometric tolerance (mm).
    pub fn tol(&self) -> f64 {
        let diag = dist(self.bmin, self.bmax);
        (diag * 1e-7).max(1e-6)
    }

    /// Edges adjacent to face `f`.
    pub fn face_edges(&self, f: usize) -> Vec<usize> {
        (0..self.edges.len())
            .filter(|e| self.edges[*e].faces.contains(&f))
            .collect()
    }
}

fn kerr(e: impl std::fmt::Display) -> ModelError {
    ModelError::new(ErrorCode::KernelError, format!("topology inspection: {e}"))
}

/// Builds the logical topology of `body` using its provenance `feats`.
pub fn build(body: &Body, feats: &[FeatureRec]) -> Result<Topo, ModelError> {
    let summary = body.summary()?;
    let mut topo = match body {
        Body::Occt(shape) => from_occt(shape, summary.engine)?,
        Body::Faceted(m) | Body::Mesh(m) => from_mesh(m, feats, summary.engine),
    };
    topo.bmin = summary.bbox_min;
    topo.bmax = summary.bbox_max;
    let tol = topo.tol();
    for f in &mut topo.faces {
        f.attr = attribute(f, feats, tol);
    }
    Ok(topo)
}

fn from_occt(
    shape: &brep_kernel::occt_native::OcctShape,
    engine: Engine,
) -> Result<Topo, ModelError> {
    let infos = shape.inspect_faces().map_err(kerr)?;
    let mut faces = Vec::with_capacity(infos.len());
    let mut by_id = BTreeMap::new();
    for fi in &infos {
        let surf = match fi.surface {
            OcctSurfaceKind::Plane { origin, normal } => {
                let n = unit(normal).unwrap_or(normal);
                Surf::Plane {
                    n,
                    d: dot(n, origin),
                }
            }
            OcctSurfaceKind::Cylinder {
                origin,
                axis,
                radius,
                is_internal,
            } => Surf::Cyl {
                origin,
                axis: unit(axis).unwrap_or(axis),
                r: radius,
                internal: is_internal,
            },
            OcctSurfaceKind::Cone {
                origin,
                axis,
                is_internal,
                ..
            } => Surf::Cone {
                origin,
                axis: unit(axis).unwrap_or(axis),
                internal: is_internal,
            },
            OcctSurfaceKind::Sphere {
                center,
                radius,
                is_internal,
            } => Surf::Sphere {
                c: center,
                r: radius,
                internal: is_internal,
            },
            OcctSurfaceKind::Torus {
                center,
                axis,
                major_radius,
                minor_radius,
                is_internal,
            } => Surf::Torus {
                c: center,
                axis: unit(axis).unwrap_or(axis),
                major: major_radius,
                minor: minor_radius,
                internal: is_internal,
            },
            OcctSurfaceKind::Other => Surf::Other,
        };
        let mut center = scale(add(fi.bbox_min, fi.bbox_max), 0.5);
        if let Surf::Plane { n, d } = surf {
            center = sub(center, scale(n, dot(n, center) - d));
        }
        by_id.insert(fi.face_id, faces.len());
        faces.push(TFace {
            id: fi.face_id,
            surf,
            area: fi.area_mm2,
            bmin: fi.bbox_min,
            bmax: fi.bbox_max,
            center,
            partial: matches!(surf, Surf::Cyl { .. }) && !fi.is_full_cylinder_revolution(),
            attr: None,
        });
    }
    let infos = shape.inspect_edges(EDGE_DEFLECTION_MM).map_err(kerr)?;
    let mut edges = Vec::with_capacity(infos.len());
    for ei in infos {
        if ei.is_seam {
            continue;
        }
        let mut adj: Vec<usize> = ei
            .adjacent_face_ids
            .iter()
            .filter_map(|id| by_id.get(id).copied())
            .collect();
        adj.dedup();
        if adj.len() == 2 && adj[0] == adj[1] {
            adj.pop();
        }
        let (curve, pts) = match &ei.curve {
            OcctEdgeCurve::Line { start, end } => {
                (Curve::Line { a: *start, b: *end }, vec![*start, *end])
            }
            OcctEdgeCurve::Circle {
                center,
                normal,
                x_axis,
                radius,
                start_angle,
                end_angle,
                is_full,
            } => {
                let n = unit(*normal).unwrap_or(*normal);
                let y = cross(n, *x_axis);
                let steps = 32usize;
                let pts = (0..=steps)
                    .map(|k| {
                        let t = start_angle + (end_angle - start_angle) * k as f64 / steps as f64;
                        add(
                            *center,
                            add(scale(*x_axis, radius * t.cos()), scale(y, radius * t.sin())),
                        )
                    })
                    .collect();
                (
                    Curve::Circle {
                        center: *center,
                        normal: n,
                        r: *radius,
                        full: *is_full,
                    },
                    pts,
                )
            }
            OcctEdgeCurve::Polyline { points } => (Curve::Poly, points.clone()),
        };
        let normals = adj
            .iter()
            .filter_map(|f| faces[*f].surf.normal_at(ei.midpoint))
            .collect::<Vec<_>>();
        let normals = if normals.len() == adj.len() {
            normals
        } else {
            Vec::new()
        };
        edges.push(TEdge {
            id: ei.edge_id,
            curve,
            mid: ei.midpoint,
            len: ei.length_mm,
            faces: adj,
            pts,
            normals,
            inward: Vec::new(),
        });
    }
    occt_inward(shape, &faces, &mut edges)?;
    Ok(Topo {
        engine,
        faces,
        edges,
        bmin: [0.0; 3],
        bmax: [0.0; 3],
    })
}

/// Fills [`TEdge::inward`] for straight OCCT edges between two non-parallel planes, so faceted
/// and OCCT blends get the same flat-face room check.
///
/// The in-face direction of face A is `±(n_A x w)`. Which sign points into the face follows
/// from the edge's convexity, probed by classifying a point just off the edge along
/// `d = n_A - n_B`. For any non-parallel pair `d·n_A > 0` and `d·n_B < 0`, so `d` leaves the
/// solid through A's side of a convex edge (outside) and enters the extra material of a
/// concave one (inside). (The bisector `-(n_A + n_B)` is inside for both, so it cannot tell
/// them apart.) The direction into A then points against `n_B` (convex) or along it (concave).
/// A probe on the boundary (thin feature, near-tangent faces) leaves `inward` empty, so the
/// room pre-check skips that edge and OCCT decides.
fn occt_inward(
    shape: &brep_kernel::occt_native::OcctShape,
    faces: &[TFace],
    edges: &mut [TEdge],
) -> Result<(), ModelError> {
    const PROBE_MM: f64 = 1e-3;
    let mut cands: Vec<(usize, [V3; 2], V3)> = Vec::new();
    let mut probes: Vec<V3> = Vec::new();
    for (i, e) in edges.iter().enumerate() {
        let (Curve::Line { a, b }, [fa, fb]) = (e.curve, e.faces.as_slice()) else {
            continue;
        };
        let (Surf::Plane { n: na, .. }, Surf::Plane { n: nb, .. }) =
            (faces[*fa].surf, faces[*fb].surf)
        else {
            continue;
        };
        let (Some(w), Some(dir)) = (unit(sub(b, a)), unit(sub(na, nb))) else {
            continue;
        };
        if norm(cross(na, nb)) <= 1e-9 {
            continue;
        }
        cands.push((i, [na, nb], w));
        probes.push(add(e.mid, scale(dir, PROBE_MM)));
    }
    let states = shape.classify_points(&probes, 1e-7).map_err(kerr)?;
    for ((i, [na, nb], w), st) in cands.into_iter().zip(states) {
        let convex = match st {
            brep_kernel::occt_native::OcctPointState::Outside => true,
            brep_kernel::occt_native::OcctPointState::Inside => false,
            brep_kernel::occt_native::OcctPointState::OnBoundary => continue,
        };
        let into = |n: V3, other: V3| {
            let c = unit(cross(n, w)).unwrap_or([0.0; 3]);
            if (dot(c, other) < 0.0) == convex {
                c
            } else {
                scale(c, -1.0)
            }
        };
        edges[i].inward = vec![into(na, nb), into(nb, na)];
    }
    Ok(())
}

/// Region-level data for triangle bodies.
struct Region {
    n: V3,
    d: f64,
    area: f64,
    centroid_acc: V3,
    bmin: V3,
    bmax: V3,
    verts: Vec<usize>,
}

fn tri_normal_area(m: &Mesh, f: usize) -> (V3, f64, V3, [usize; 3]) {
    let a = &m.halfedges[m.faces[f]];
    let b = &m.halfedges[a.next];
    let c = &m.halfedges[b.next];
    let idx = [a.origin, b.origin, c.origin];
    let p = idx.map(|i| {
        let v = m.vertices[i];
        [v.x, v.y, v.z]
    });
    let cr = cross(sub(p[1], p[0]), sub(p[2], p[0]));
    let l = norm(cr);
    let n = if l > 0.0 {
        scale(cr, 1.0 / l)
    } else {
        [0.0; 3]
    };
    let centroid = scale(add(add(p[0], p[1]), p[2]), 1.0 / 3.0);
    (n, 0.5 * l, centroid, idx)
}

fn vpos(m: &Mesh, i: usize) -> V3 {
    let v = m.vertices[i];
    [v.x, v.y, v.z]
}

/// Largest chord sagitta of a tessellated circle of radius `r`: the faceted generator's segment
/// count, or the OCCT tessellation deflection, whichever is coarser (at most `r / 2`).
fn sagitta(r: f64) -> f64 {
    let n = crate::kernel::mesh::segments_for_radius(r) as f64;
    let generated = r * (1.0 - (std::f64::consts::PI / n).cos());
    generated
        .max(crate::kernel::occt::LIN_DEFLECTION_MM)
        .min(r / 2.0)
}

/// Curved surface of a feature that a planar region of a triangle body may lie on.
fn curved_match(
    region: &Region,
    m: &Mesh,
    feats: &[FeatureRec],
    tol: f64,
) -> Option<(usize, Surf)> {
    for (k, f) in feats.iter().enumerate().rev() {
        match f.geom {
            FeatGeom::Cyl { base, axis, r, h } => {
                if dot(region.n, axis).abs() > 1e-6 {
                    continue;
                }
                let rtol = tol.max(r * 1e-6);
                // Facets are chords: vertices lie between the chord sagitta and the radius
                // (boolean splits add vertices along chords).
                let sag = sagitta(r);
                let on = region.verts.iter().all(|&i| {
                    let (d, t) = line_dist(vpos(m, i), base, axis);
                    d >= r - sag - rtol && d <= r + rtol && t >= -rtol && t <= h + rtol
                });
                let c = scale(region.centroid_acc, 1.0 / region.area.max(1e-300));
                let (_, tc) = line_dist(c, base, axis);
                let radial = sub(c, add(base, scale(axis, tc)));
                let facing = unit(radial).is_some_and(|u| dot(u, region.n).abs() >= 0.99);
                if on && facing {
                    return Some((
                        k,
                        Surf::Cyl {
                            origin: base,
                            axis,
                            r,
                            internal: dot(radial, region.n) < 0.0,
                        },
                    ));
                }
            }
            FeatGeom::Sphere { c, r } => {
                let rtol = tol.max(r * 1e-6);
                let sag = sagitta(r);
                if region.verts.iter().all(|&i| {
                    let d = dist(vpos(m, i), c);
                    d >= r - 2.0 * sag - rtol && d <= r + rtol
                }) {
                    let cc = scale(region.centroid_acc, 1.0 / region.area.max(1e-300));
                    return Some((
                        k,
                        Surf::Sphere {
                            c,
                            r,
                            internal: dot(sub(cc, c), region.n) < 0.0,
                        },
                    ));
                }
            }
            _ => {}
        }
    }
    None
}

fn from_mesh(m: &Mesh, feats: &[FeatureRec], engine: Engine) -> Topo {
    let regions_of = crate::kernel::mesh::planar_regions(m);
    let nreg = regions_of.iter().copied().max().map_or(0, |x| x + 1);
    let mut regions: Vec<Region> = (0..nreg)
        .map(|_| Region {
            n: [0.0; 3],
            d: 0.0,
            area: 0.0,
            centroid_acc: [0.0; 3],
            bmin: [f64::INFINITY; 3],
            bmax: [f64::NEG_INFINITY; 3],
            verts: Vec::new(),
        })
        .collect();
    let mut best = vec![-1.0f64; nreg];
    for (f, &ri) in regions_of.iter().enumerate() {
        let (n, a, c, idx) = tri_normal_area(m, f);
        // The largest triangle defines the region plane (most accurate normal).
        if a > best[ri] {
            best[ri] = a;
            regions[ri].n = n;
            regions[ri].d = dot(n, vpos(m, idx[0]));
        }
        let r = &mut regions[ri];
        r.area += a;
        r.centroid_acc = add(r.centroid_acc, scale(c, a));
        for i in idx {
            let p = vpos(m, i);
            for k in 0..3 {
                r.bmin[k] = r.bmin[k].min(p[k]);
                r.bmax[k] = r.bmax[k].max(p[k]);
            }
            r.verts.push(i);
        }
    }
    for r in &mut regions {
        r.verts.sort_unstable();
        r.verts.dedup();
    }
    let (bmin, bmax) = regions.iter().fold(
        ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]),
        |(lo, hi), r| {
            (
                std::array::from_fn(|k| lo[k].min(r.bmin[k])),
                std::array::from_fn(|k| hi[k].max(r.bmax[k])),
            )
        },
    );
    let tol = (dist(bmin, bmax) * 1e-7).max(1e-6);
    // Region -> logical face (curved regions on the same feature surface merge).
    let mut logical_of = vec![usize::MAX; nreg];
    let mut faces: Vec<TFace> = Vec::new();
    let mut curved_key: BTreeMap<(usize, bool), usize> = BTreeMap::new();
    let mut acc: Vec<V3> = Vec::new();
    for (ri, r) in regions.iter().enumerate() {
        let curved = curved_match(r, m, feats, tol);
        let lf = match curved {
            Some((k, surf)) => {
                let key = (k, surf.internal());
                if let Some(&lf) = curved_key.get(&key) {
                    lf
                } else {
                    curved_key.insert(key, faces.len());
                    faces.push(TFace {
                        id: ri as u32,
                        surf,
                        area: 0.0,
                        bmin: [f64::INFINITY; 3],
                        bmax: [f64::NEG_INFINITY; 3],
                        center: [0.0; 3],
                        partial: false,
                        attr: None,
                    });
                    acc.push([0.0; 3]);
                    faces.len() - 1
                }
            }
            None => {
                faces.push(TFace {
                    id: ri as u32,
                    surf: Surf::Plane { n: r.n, d: r.d },
                    area: 0.0,
                    bmin: [f64::INFINITY; 3],
                    bmax: [f64::NEG_INFINITY; 3],
                    center: [0.0; 3],
                    partial: false,
                    attr: None,
                });
                acc.push([0.0; 3]);
                faces.len() - 1
            }
        };
        logical_of[ri] = lf;
        let f = &mut faces[lf];
        f.area += r.area;
        acc[lf] = add(acc[lf], r.centroid_acc);
        for k in 0..3 {
            f.bmin[k] = f.bmin[k].min(r.bmin[k]);
            f.bmax[k] = f.bmax[k].max(r.bmax[k]);
        }
    }
    for (f, a) in faces.iter_mut().zip(&acc) {
        f.center = if f.area > 0.0 {
            scale(*a, 1.0 / f.area)
        } else {
            scale(add(f.bmin, f.bmax), 0.5)
        };
    }
    let lf_of_tri: Vec<usize> = regions_of.iter().map(|r| logical_of[*r]).collect();
    // Feature-edge segments grouped by face pair.
    let mut groups: BTreeMap<(usize, usize), Vec<Seg>> = BTreeMap::new();
    for (h, he) in m.halfedges.iter().enumerate() {
        let Some(tw) = he.twin else { continue };
        if h > tw {
            continue;
        }
        let (fa, fb) = (lf_of_tri[he.face], lf_of_tri[m.halfedges[tw].face]);
        if fa == fb {
            continue;
        }
        let a = he.origin;
        let b = m.halfedges[he.next].origin;
        let key = (fa.min(fb), fa.max(fb));
        // Triangles on the key's first and second face.
        let tris = if fa == key.0 {
            [he.face, m.halfedges[tw].face]
        } else {
            [m.halfedges[tw].face, he.face]
        };
        groups.entry(key).or_default().push((a, b, tris));
    }
    let mut edges = Vec::new();
    for ((fa, fb), segs) in groups {
        for chain in chains(&segs) {
            let pts: Vec<V3> = chain.iter().map(|&i| vpos(m, i)).collect();
            let (curve, mid, len) = classify_chain(&pts);
            let normals = [fa, fb]
                .iter()
                .map(|&f| faces[f].surf.normal_at(mid).unwrap_or([0.0; 3]))
                .collect();
            let first = segs.iter().find(|s| {
                (s.0 == chain[0] && s.1 == chain[1]) || (s.1 == chain[0] && s.0 == chain[1])
            });
            let inward = match (first, unit(sub(pts[1], pts[0]))) {
                (Some(seg), Some(w)) => seg
                    .2
                    .iter()
                    .map(|&tri| {
                        let (_, _, c, _) = tri_normal_area(m, tri);
                        let v = sub(c, pts[0]);
                        unit(sub(v, scale(w, dot(v, w)))).unwrap_or([0.0; 3])
                    })
                    .collect(),
                _ => Vec::new(),
            };
            edges.push(TEdge {
                id: edges.len() as u32,
                curve,
                mid,
                len,
                faces: vec![fa, fb],
                pts,
                normals,
                inward,
            });
        }
    }
    Topo {
        engine,
        faces,
        edges,
        bmin,
        bmax,
    }
}

/// A triangle edge between two logical faces: vertices and the triangles on each side.
type Seg = (usize, usize, [usize; 2]);

/// Splits segments into vertex chains (open chains end at vertices of degree != 2).
fn chains(segs: &[Seg]) -> Vec<Vec<usize>> {
    let mut adj: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (k, s) in segs.iter().enumerate() {
        adj.entry(s.0).or_default().push(k);
        adj.entry(s.1).or_default().push(k);
    }
    let mut used = vec![false; segs.len()];
    let mut out = Vec::new();
    let walk = |start_v: usize, first: usize, used: &mut Vec<bool>| {
        let mut chain = vec![start_v];
        let mut v = start_v;
        let mut s = first;
        loop {
            used[s] = true;
            let (a, b, _) = segs[s];
            v = if a == v { b } else { a };
            chain.push(v);
            let next = adj[&v].iter().copied().find(|k| !used[*k]);
            match next {
                Some(k) if adj[&v].len() == 2 => s = k,
                _ => break,
            }
        }
        chain
    };
    // Open chains first (start at endpoints), then closed loops.
    for (&v, ks) in &adj {
        if ks.len() != 2 {
            for &k in ks {
                if !used[k] {
                    out.push(walk(v, k, &mut used));
                }
            }
        }
    }
    for k in 0..segs.len() {
        if !used[k] {
            out.push(walk(segs[k].0, k, &mut used));
        }
    }
    out
}

/// Line / circle / polyline classification, midpoint (by arc length) and length.
fn classify_chain(pts: &[V3]) -> (Curve, V3, f64) {
    let len: f64 = pts.windows(2).map(|w| dist(w[0], w[1])).sum();
    let mut mid = pts[0];
    let mut walked = 0.0;
    for w in pts.windows(2) {
        let l = dist(w[0], w[1]);
        if walked + l >= len / 2.0 {
            let t = if l > 0.0 {
                (len / 2.0 - walked) / l
            } else {
                0.0
            };
            mid = add(w[0], scale(sub(w[1], w[0]), t));
            break;
        }
        walked += l;
    }
    let a = pts[0];
    let b = pts[pts.len() - 1];
    let ltol = 1e-6_f64.max(len * 1e-9);
    if let Some(d) = unit(sub(b, a))
        && pts.iter().all(|p| line_dist(*p, a, d).0 <= ltol)
    {
        return (Curve::Line { a, b }, mid, len);
    }
    // Circle fit: area centroid of a closed loop (robust to extra vertices that boolean splits
    // put on chords), or the circumcenter of first/middle/last for open arcs.
    let closed = pts.len() > 3 && dist(a, b) <= 1e-9;
    let center = if closed {
        let mut acc = [0.0; 3];
        let mut nrm = [0.0; 3];
        let mut wsum = 0.0;
        for w in pts.windows(2) {
            let c = cross(sub(w[0], a), sub(w[1], a));
            nrm = add(nrm, c);
        }
        let Some(nu) = unit(nrm) else {
            return (Curve::Poly, mid, len);
        };
        for w in pts.windows(2) {
            let wgt = dot(cross(sub(w[0], a), sub(w[1], a)), nu);
            acc = add(acc, scale(add(add(a, w[0]), w[1]), wgt / 3.0));
            wsum += wgt;
        }
        if wsum.abs() <= 1e-18 {
            return (Curve::Poly, mid, len);
        }
        scale(acc, 1.0 / wsum)
    } else {
        match circumcenter(a, pts[pts.len() / 2], b) {
            Some(c) => c,
            None => return (Curve::Poly, mid, len),
        }
    };
    let r = pts.iter().map(|p| dist(*p, center)).fold(0.0, f64::max);
    let normal = pts
        .windows(2)
        .map(|w| cross(sub(w[0], center), sub(w[1], center)))
        .fold([0.0; 3], add);
    let Some(normal) = unit(normal) else {
        return (Curve::Poly, mid, len);
    };
    let ptol = (r * 1e-6).max(1e-6);
    let lo = r - sagitta(r) - ptol;
    if r > 0.0
        && pts.iter().all(|p| {
            let d = dist(*p, center);
            d >= lo && dot(sub(*p, center), normal).abs() <= ptol
        })
    {
        return (
            Curve::Circle {
                center,
                normal,
                r,
                full: closed,
            },
            mid,
            len,
        );
    }
    (Curve::Poly, mid, len)
}

fn circumcenter(a: V3, b: V3, c: V3) -> Option<V3> {
    let ab = sub(b, a);
    let ac = sub(c, a);
    let n = cross(ab, ac);
    let n2 = dot(n, n);
    if n2 <= 1e-24 {
        return None;
    }
    let t = add(
        scale(cross(n, ab), dot(ac, ac)),
        scale(cross(ac, n), dot(ab, ab)),
    );
    Some(add(a, scale(t, 0.5 / n2)))
}

fn within(bmin: V3, bmax: V3, lo: V3, hi: V3, tol: f64) -> bool {
    (0..3).all(|k| bmin[k] >= lo[k] - tol && bmax[k] <= hi[k] + tol)
}

fn same_dir(a: V3, b: V3) -> bool {
    dot(a, b) >= 1.0 - 1e-6
}

/// Attributes face `f` to the newest feature whose defining surface it lies on.
pub fn attribute(f: &TFace, feats: &[FeatureRec], tol: f64) -> Option<Attr> {
    for (k, rec) in feats.iter().enumerate().rev() {
        if let Some(role) = role_on(f, rec, tol) {
            return Some(Attr { feat: k, role });
        }
    }
    None
}

fn role_on(f: &TFace, rec: &FeatureRec, tol: f64) -> Option<TopoRole> {
    let sign = if rec.role == Role::Cut { -1.0 } else { 1.0 };
    if !matches!(rec.geom, FeatGeom::EdgeSet { .. }) {
        let (lo, hi) = rec.geom.bounds();
        if !within(f.bmin, f.bmax, lo, hi, tol * 10.0) {
            return None;
        }
    }
    match (&rec.geom, f.surf) {
        (FeatGeom::Block { origin, axes, size }, Surf::Plane { n, d }) => {
            // CapStart (-axis2), CapEnd (+axis2), SideWall 0..3 = -axis1, +axis0, +axis1, -axis0.
            let cand: [(V3, f64, TopoRole); 6] = [
                (
                    scale(axes[2], -1.0),
                    dot(scale(axes[2], -1.0), *origin),
                    TopoRole::CapStart,
                ),
                (
                    axes[2],
                    dot(axes[2], add(*origin, scale(axes[2], size[2]))),
                    TopoRole::CapEnd,
                ),
                (
                    scale(axes[1], -1.0),
                    dot(scale(axes[1], -1.0), *origin),
                    TopoRole::SideWall(0),
                ),
                (
                    axes[0],
                    dot(axes[0], add(*origin, scale(axes[0], size[0]))),
                    TopoRole::SideWall(1),
                ),
                (
                    axes[1],
                    dot(axes[1], add(*origin, scale(axes[1], size[1]))),
                    TopoRole::SideWall(2),
                ),
                (
                    scale(axes[0], -1.0),
                    dot(scale(axes[0], -1.0), *origin),
                    TopoRole::SideWall(3),
                ),
            ];
            cand.iter()
                .find(|(cn, cd, _)| {
                    same_dir(n, scale(*cn, sign)) && (d - sign * cd).abs() <= tol * 10.0
                })
                .map(|c| c.2)
        }
        (FeatGeom::Cyl { base, axis, r, h }, Surf::Plane { n, d }) => {
            let top = add(*base, scale(*axis, *h));
            let _ = r;
            if same_dir(n, scale(*axis, -sign)) && (d - dot(n, *base)).abs() <= tol * 10.0 {
                return Some(TopoRole::CapStart);
            }
            if same_dir(n, scale(*axis, sign)) && (d - dot(n, top)).abs() <= tol * 10.0 {
                return Some(TopoRole::CapEnd);
            }
            None
        }
        (
            FeatGeom::Cyl { base, axis, r, .. },
            Surf::Cyl {
                origin,
                axis: fa,
                r: fr,
                internal,
            },
        ) => {
            let parallel = dot(*axis, fa).abs() >= 1.0 - 1e-6;
            let (off, _) = line_dist(origin, *base, *axis);
            if parallel && off <= tol * 10.0 && (fr - r).abs() <= tol * 10.0 + r * 1e-6 {
                let role = match rec.role {
                    Role::Fillet => TopoRole::FilletCyl(0),
                    Role::Chamfer => TopoRole::ChamferBevel(0),
                    _ => TopoRole::SideWall(0),
                };
                // Removed material shows as an internal surface.
                if rec.role == Role::Fillet || internal == (rec.role == Role::Cut) {
                    return Some(role);
                }
            }
            None
        }
        (FeatGeom::Sphere { c, r }, Surf::Sphere { c: fc, r: fr, .. }) => {
            (dist(*c, fc) <= tol * 10.0 && (r - fr).abs() <= tol * 10.0)
                .then_some(TopoRole::SideWall(0))
        }
        (
            FeatGeom::Prism {
                origin,
                u,
                v,
                n: ext,
                profile,
                h,
            },
            Surf::Plane { n, d },
        ) => {
            let start_d = dot(scale(*ext, -1.0), *origin);
            if same_dir(n, scale(*ext, -sign)) && (d - sign * start_d).abs() <= tol * 10.0 {
                return Some(TopoRole::CapStart);
            }
            let top = add(*origin, scale(*ext, *h));
            if same_dir(n, scale(*ext, sign)) && (d - sign * dot(*ext, top)).abs() <= tol * 10.0 {
                return Some(TopoRole::CapEnd);
            }
            for k in 0..profile.len() {
                let a = profile[k];
                let b = profile[(k + 1) % profile.len()];
                let out = [b[1] - a[1], a[0] - b[0]];
                let Some(wn) = unit(add(scale(*u, out[0]), scale(*v, out[1]))) else {
                    continue;
                };
                let pa = add(*origin, add(scale(*u, a[0]), scale(*v, a[1])));
                if same_dir(n, scale(wn, sign)) && (d - sign * dot(wn, pa)).abs() <= tol * 10.0 {
                    return Some(TopoRole::SideWall(k as u32));
                }
            }
            None
        }
        (FeatGeom::EdgeSet { mids, .. }, surf) => {
            let oblique = match surf {
                Surf::Plane { n, .. } => n.iter().filter(|c| c.abs() > 1e-6).count() > 1,
                _ => true,
            };
            if !oblique {
                return None;
            }
            mids.iter()
                .position(|m| within(*m, *m, f.bmin, f.bmax, tol * 10.0))
                .map(|k| match rec.role {
                    Role::Chamfer => TopoRole::ChamferBevel(k as u32),
                    _ => TopoRole::FilletCyl(k as u32),
                })
        }
        _ => None,
    }
}
