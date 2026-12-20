//! Triangle-mesh adapter over `mesh_kernel`.
//!
//! Primitive generators (box, prism, lathe, sphere), rigid transforms, booleans through
//! `mesh_kernel::boolean`, closed-mesh statistics and a binary STL writer. Everything here
//! is deterministic: generators derive segment counts from the requested dimensions only.

use mesh_kernel::boolean;
use mesh_kernel::halfedge::Mesh;
use mesh_kernel::vec3::Vec3;

use crate::error::{ErrorCode, ModelError};

/// Chord tolerance (mm) used to pick polygon segment counts for round primitives.
pub const CHORD_TOL_MM: f64 = 0.02;
const MIN_SEGMENTS: usize = 24;
const MAX_SEGMENTS: usize = 128;

/// Deterministic segment count for a circle of `radius_mm` at [`CHORD_TOL_MM`].
pub fn segments_for_radius(radius_mm: f64) -> usize {
    let ratio = (1.0 - CHORD_TOL_MM / radius_mm).clamp(-1.0, 1.0);
    let half_angle = ratio.acos();
    if !half_angle.is_finite() || half_angle <= 0.0 {
        return MAX_SEGMENTS;
    }
    let n = (std::f64::consts::PI / half_angle).ceil();
    (n as usize).clamp(MIN_SEGMENTS, MAX_SEGMENTS)
}

fn mesh_err(context: &str, err: impl std::fmt::Display) -> ModelError {
    ModelError::new(ErrorCode::KernelError, format!("{context}: {err}"))
}

fn build(
    vertices: Vec<[f64; 3]>,
    triangles: &[[usize; 3]],
    context: &str,
) -> Result<Mesh, ModelError> {
    let verts = vertices
        .into_iter()
        .map(|p| Vec3::new(p[0], p[1], p[2]))
        .collect();
    let mesh = Mesh::from_triangles(verts, triangles).map_err(|e| mesh_err(context, e))?;
    Ok(orient_outward(mesh))
}

/// Flips every triangle when the signed volume is negative so solids face outward.
fn orient_outward(mesh: Mesh) -> Mesh {
    if signed_volume(&mesh) >= 0.0 {
        return mesh;
    }
    let (verts, tris) = mesh.to_triangles();
    let flipped: Vec<[usize; 3]> = tris.iter().map(|t| [t[0], t[2], t[1]]).collect();
    // Same vertices and a pure winding flip cannot introduce new construction errors.
    Mesh::from_triangles(verts, &flipped).unwrap_or(mesh)
}

/// Axis-aligned box with minimum corner `origin` and extents `size`.
pub fn box_mesh(origin: [f64; 3], size: [f64; 3]) -> Result<Mesh, ModelError> {
    let [x0, y0, z0] = origin;
    let [x1, y1, z1] = [x0 + size[0], y0 + size[1], z0 + size[2]];
    let v = vec![
        [x0, y0, z0],
        [x1, y0, z0],
        [x1, y1, z0],
        [x0, y1, z0],
        [x0, y0, z1],
        [x1, y0, z1],
        [x1, y1, z1],
        [x0, y1, z1],
    ];
    let t = [
        [0, 2, 1],
        [0, 3, 2],
        [4, 5, 6],
        [4, 6, 7],
        [0, 1, 5],
        [0, 5, 4],
        [1, 2, 6],
        [1, 6, 5],
        [2, 3, 7],
        [2, 7, 6],
        [3, 0, 4],
        [3, 4, 7],
    ];
    build(v, &t, "box")
}

/// Signed area of a 2D polygon (positive when counter-clockwise).
pub fn polygon_area(points: &[[f64; 2]]) -> f64 {
    let n = points.len();
    let mut sum = 0.0;
    for i in 0..n {
        let a = points[i];
        let b = points[(i + 1) % n];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * sum
}

fn cross2(o: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}

fn point_in_triangle(p: [f64; 2], a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> bool {
    cross2(a, b, p) >= 0.0 && cross2(b, c, p) >= 0.0 && cross2(c, a, p) >= 0.0
}

/// Ear-clipping triangulation of a simple counter-clockwise polygon.
pub fn triangulate_ccw(points: &[[f64; 2]]) -> Result<Vec<[usize; 3]>, ModelError> {
    let n = points.len();
    if n < 3 {
        return Err(ModelError::new(
            ErrorCode::BadArgument,
            "profile needs at least 3 points",
        ));
    }
    let mut idx: Vec<usize> = (0..n).collect();
    let mut out = Vec::with_capacity(n - 2);
    let mut guard = 0usize;
    while idx.len() > 3 {
        let m = idx.len();
        let mut clipped = false;
        for i in 0..m {
            let ia = idx[(i + m - 1) % m];
            let ib = idx[i];
            let ic = idx[(i + 1) % m];
            let (a, b, c) = (points[ia], points[ib], points[ic]);
            if cross2(a, b, c) <= 1e-12 {
                continue;
            }
            let blocked = idx
                .iter()
                .any(|&j| j != ia && j != ib && j != ic && point_in_triangle(points[j], a, b, c));
            if blocked {
                continue;
            }
            out.push([ia, ib, ic]);
            idx.remove(i);
            clipped = true;
            break;
        }
        guard += 1;
        if !clipped || guard > n * n {
            return Err(ModelError::new(
                ErrorCode::BadArgument,
                "profile polygon is not simple (self-intersecting or collinear)",
            )
            .with_hint("list profile points in order around the outline without crossings"));
        }
    }
    if cross2(points[idx[0]], points[idx[1]], points[idx[2]]) <= 1e-12 {
        return Err(ModelError::new(
            ErrorCode::BadArgument,
            "profile polygon is degenerate",
        ));
    }
    out.push([idx[0], idx[1], idx[2]]);
    Ok(out)
}

/// Normalizes a profile to counter-clockwise order and validates it.
pub fn ccw_profile(points: &[[f64; 2]]) -> Result<Vec<[f64; 2]>, ModelError> {
    if points.len() < 3 {
        return Err(ModelError::new(
            ErrorCode::BadArgument,
            "profile needs at least 3 points",
        ));
    }
    if points.iter().flatten().any(|v| !v.is_finite()) {
        return Err(ModelError::new(
            ErrorCode::BadArgument,
            "profile has non-finite coordinates",
        ));
    }
    let area = polygon_area(points);
    if area.abs() <= 1e-9 {
        return Err(ModelError::new(
            ErrorCode::BadArgument,
            "profile has zero area",
        ));
    }
    let mut pts = points.to_vec();
    if area < 0.0 {
        pts.reverse();
    }
    Ok(pts)
}

/// Extrudes a planar XY profile from `z0` to `z0 + height`.
pub fn prism_mesh(profile: &[[f64; 2]], z0: f64, height: f64) -> Result<Mesh, ModelError> {
    let pts = ccw_profile(profile)?;
    let n = pts.len();
    let caps = triangulate_ccw(&pts)?;
    let mut v = Vec::with_capacity(2 * n);
    for p in &pts {
        v.push([p[0], p[1], z0]);
    }
    for p in &pts {
        v.push([p[0], p[1], z0 + height]);
    }
    let mut t = Vec::with_capacity(2 * caps.len() + 2 * n);
    for c in &caps {
        t.push([c[0], c[2], c[1]]);
        t.push([c[0] + n, c[1] + n, c[2] + n]);
    }
    for i in 0..n {
        let j = (i + 1) % n;
        t.push([i, j, j + n]);
        t.push([i, j + n, i + n]);
    }
    build(v, &t, "extrude")
}

/// Regular polygon approximating a circle (counter-clockwise).
pub fn circle_points(center: [f64; 2], radius: f64) -> Vec<[f64; 2]> {
    let n = segments_for_radius(radius);
    (0..n)
        .map(|i| {
            let a = std::f64::consts::TAU * (i as f64) / (n as f64);
            [center[0] + radius * a.cos(), center[1] + radius * a.sin()]
        })
        .collect()
}

/// Z-axis cylinder with base center `base` (x, y, z).
pub fn cylinder_mesh(base: [f64; 3], radius: f64, height: f64) -> Result<Mesh, ModelError> {
    prism_mesh(&circle_points([base[0], base[1]], radius), base[2], height)
}

/// Sphere approximated by a level-3 icosphere scaled to `radius`.
pub fn sphere_mesh(center: [f64; 3], radius: f64) -> Result<Mesh, ModelError> {
    let ico = mesh_kernel::r#gen::icosphere(3).map_err(|e| mesh_err("sphere", e))?;
    let v = ico
        .vertices
        .iter()
        .map(|p| {
            [
                center[0] + radius * p[0],
                center[1] + radius * p[1],
                center[2] + radius * p[2],
            ]
        })
        .collect();
    build(v, &ico.triangles, "sphere")
}

/// Revolves an `(r, z)` profile (r >= 0) about the world Z axis by `angle_deg`.
pub fn lathe_mesh(profile_rz: &[[f64; 2]], angle_deg: f64) -> Result<Mesh, ModelError> {
    if profile_rz.iter().any(|p| p[0] < 0.0) {
        return Err(ModelError::new(
            ErrorCode::BadArgument,
            "revolve profile must have r >= 0 (it may touch but not cross the Z axis)",
        ));
    }
    let pts = ccw_profile(profile_rz)?;
    let full = (angle_deg - 360.0).abs() < 1e-9;
    let max_r = pts.iter().map(|p| p[0]).fold(0.0_f64, f64::max);
    if max_r <= 0.0 {
        return Err(ModelError::new(
            ErrorCode::BadArgument,
            "revolve profile lies on the axis",
        ));
    }
    let total = angle_deg.to_radians();
    let full_segments = segments_for_radius(max_r);
    let segs = ((full_segments as f64) * angle_deg / 360.0).ceil().max(3.0) as usize;
    let rings = if full { segs } else { segs + 1 };
    let mut v: Vec<[f64; 3]> = Vec::new();
    // ring_index[i][j] -> vertex index of profile point i at angle step j.
    let mut ring_index: Vec<Vec<usize>> = Vec::with_capacity(pts.len());
    for p in &pts {
        if p[0] <= 1e-12 {
            let id = v.len();
            v.push([0.0, 0.0, p[1]]);
            ring_index.push(vec![id; rings]);
        } else {
            let mut ids = Vec::with_capacity(rings);
            for j in 0..rings {
                let a = total * (j as f64) / (segs as f64);
                ids.push(v.len());
                v.push([p[0] * a.cos(), p[0] * a.sin(), p[1]]);
            }
            ring_index.push(ids);
        }
    }
    let n = pts.len();
    let mut t = Vec::new();
    for i in 0..n {
        let k = (i + 1) % n;
        for j in 0..segs {
            let jn = if full { (j + 1) % segs } else { j + 1 };
            let a = ring_index[i][j];
            let b = ring_index[k][j];
            let c = ring_index[k][jn];
            let d = ring_index[i][jn];
            for tri in [[a, c, b], [a, d, c]] {
                if tri[0] != tri[1] && tri[1] != tri[2] && tri[0] != tri[2] {
                    t.push(tri);
                }
            }
        }
    }
    if !full {
        let caps = triangulate_ccw(&pts)?;
        for c in &caps {
            t.push([
                ring_index[c[0]][0],
                ring_index[c[1]][0],
                ring_index[c[2]][0],
            ]);
            let e = segs;
            t.push([
                ring_index[c[0]][e],
                ring_index[c[2]][e],
                ring_index[c[1]][e],
            ]);
        }
    }
    build(v, &t, "revolve")
}

/// Applies `f` to every vertex.
pub fn map_vertices(mesh: &Mesh, f: impl Fn([f64; 3]) -> [f64; 3]) -> Result<Mesh, ModelError> {
    let (verts, tris) = mesh.to_triangles();
    let moved = verts
        .into_iter()
        .map(|p| {
            let q = f([p.x, p.y, p.z]);
            Vec3::new(q[0], q[1], q[2])
        })
        .collect();
    Mesh::from_triangles(moved, &tris).map_err(|e| mesh_err("transform", e))
}

/// Maps local `(x, y, z)` to `origin + x*u + y*v + z*w` (a right-handed frame keeps orientation).
pub fn frame_map(
    mesh: &Mesh,
    origin: [f64; 3],
    u: [f64; 3],
    v: [f64; 3],
    w: [f64; 3],
) -> Result<Mesh, ModelError> {
    map_vertices(mesh, |p| {
        std::array::from_fn(|i| origin[i] + p[0] * u[i] + p[1] * v[i] + p[2] * w[i])
    })
}

/// Reflection across the plane `coord[axis] = at`, with triangle winding flipped so the
/// solid still faces outward.
pub fn reflect(mesh: &Mesh, axis: usize, at: f64) -> Result<Mesh, ModelError> {
    let (verts, tris) = mesh.to_triangles();
    let moved = verts
        .into_iter()
        .map(|p| {
            let mut q = [p.x, p.y, p.z];
            q[axis] = 2.0 * at - q[axis];
            Vec3::new(q[0], q[1], q[2])
        })
        .collect();
    let flipped: Vec<[usize; 3]> = tris.iter().map(|t| [t[0], t[2], t[1]]).collect();
    Mesh::from_triangles(moved, &flipped).map_err(|e| mesh_err("mirror", e))
}

/// Rodrigues rotation of `p` about the axis through `origin` with unit direction `axis`.
pub fn rotate_point(p: [f64; 3], origin: [f64; 3], axis: [f64; 3], angle_rad: f64) -> [f64; 3] {
    let (s, c) = angle_rad.sin_cos();
    let v = [p[0] - origin[0], p[1] - origin[1], p[2] - origin[2]];
    let k = axis;
    let kxv = [
        k[1] * v[2] - k[2] * v[1],
        k[2] * v[0] - k[0] * v[2],
        k[0] * v[1] - k[1] * v[0],
    ];
    let kdv = k[0] * v[0] + k[1] * v[1] + k[2] * v[2];
    let mut out = [0.0; 3];
    for i in 0..3 {
        out[i] = origin[i] + v[i] * c + kxv[i] * s + k[i] * kdv * (1.0 - c);
    }
    out
}

/// Boolean operation selector shared by both kernels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoolKind {
    Union,
    Cut,
    Intersect,
}

impl BoolKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Union => "union",
            Self::Cut => "cut",
            Self::Intersect => "intersect",
        }
    }
}

/// Runs a `mesh_kernel` boolean and maps its error into a structured kernel error.
pub fn boolean_op(a: &Mesh, b: &Mesh, kind: BoolKind) -> Result<Mesh, ModelError> {
    let res = match kind {
        BoolKind::Union => boolean::union(a, b),
        BoolKind::Cut => boolean::difference(a, b),
        BoolKind::Intersect => boolean::intersection(a, b),
    };
    let mesh = res.map_err(|e| {
        let hint = match e {
            boolean::BooleanError::Split { .. } | boolean::BooleanError::Intersect { .. } => {
                "mesh booleans reject exactly coplanar or touching faces; overlap the operands slightly (e.g. sink a boss 0.01 into its base)"
            }
            boolean::BooleanError::EmptyResult => "the operands do not overlap the way this operation needs",
            _ => "check that both operands are closed solids",
        };
        mesh_err(kind.name(), e).with_hint(hint)
    })?;
    if mesh.faces.is_empty() {
        return Err(ModelError::new(
            ErrorCode::KernelError,
            format!("{} produced an empty result", kind.name()),
        )
        .with_hint("the operands do not overlap"));
    }
    Ok(mesh)
}

/// Area below which a triangle counts as degenerate (mm^2).
pub const DEGENERATE_AREA_MM2: f64 = 1e-12;

fn tri_area(v: &[Vec3], t: [usize; 3]) -> f64 {
    0.5 * (v[t[1]] - v[t[0]]).cross(v[t[2]] - v[t[0]]).length()
}

/// Welds vertices closer than `tol` (mm), dropping triangles that collapse and cancelling
/// back-to-back fin pairs. Returns the input unchanged unless the result is still watertight.
pub fn weld_close(mesh: Mesh, tol: f64) -> Mesh {
    let (v, tris) = mesh.to_triangles();
    let cell = tol * 4.0;
    let key = |p: Vec3| {
        [
            (p.x / cell).floor() as i64,
            (p.y / cell).floor() as i64,
            (p.z / cell).floor() as i64,
        ]
    };
    let mut cells: std::collections::HashMap<[i64; 3], Vec<usize>> =
        std::collections::HashMap::new();
    let mut remap = vec![0usize; v.len()];
    let mut merged = false;
    for (i, &p) in v.iter().enumerate() {
        let k = key(p);
        let mut found = None;
        'search: for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(ids) = cells.get(&[k[0] + dx, k[1] + dy, k[2] + dz]) {
                        for &j in ids {
                            if (v[j] - p).length() <= tol {
                                found = Some(j);
                                break 'search;
                            }
                        }
                    }
                }
            }
        }
        match found {
            Some(j) => {
                remap[i] = j;
                merged = true;
            }
            None => {
                remap[i] = i;
                cells.entry(k).or_default().push(i);
            }
        }
    }
    if !merged {
        return mesh;
    }
    let mut out: Vec<[usize; 3]> = tris
        .iter()
        .map(|t| t.map(|i| remap[i]))
        .filter(|t| t[0] != t[1] && t[1] != t[2] && t[0] != t[2])
        .collect();
    // Cancel fins: a triangle and its exact reverse.
    let canon = |t: [usize; 3]| {
        let m = (0..3).min_by_key(|&k| t[k]).unwrap_or(0);
        [t[m], t[(m + 1) % 3], t[(m + 2) % 3]]
    };
    let mut seen: std::collections::BTreeMap<[usize; 3], usize> = std::collections::BTreeMap::new();
    for (i, t) in out.iter().enumerate() {
        seen.insert(canon(*t), i);
    }
    let mut keep = vec![true; out.len()];
    for (i, t) in out.iter().enumerate() {
        if let Some(&j) = seen.get(&canon([t[0], t[2], t[1]])) {
            keep[i] = false;
            keep[j] = false;
        }
    }
    let mut k = 0;
    out.retain(|_| {
        let r = keep[k];
        k += 1;
        r
    });
    let (verts, tris) = compact(&v, &out);
    match Mesh::from_triangles(verts, &tris) {
        Ok(m) if m.is_watertight() => m,
        _ => mesh,
    }
}

/// Drops unreferenced vertices (first-use order) and reindexes triangles.
fn compact(v: &[Vec3], tris: &[[usize; 3]]) -> (Vec<Vec3>, Vec<[usize; 3]>) {
    let mut remap = vec![usize::MAX; v.len()];
    let mut verts = Vec::new();
    let out = tris
        .iter()
        .map(|t| {
            t.map(|i| {
                if remap[i] == usize::MAX {
                    remap[i] = verts.len();
                    verts.push(v[i]);
                }
                remap[i]
            })
        })
        .collect();
    (verts, out)
}

/// Removes zero-area "cap" triangles (third vertex on the longest edge) by flipping that edge.
///
/// The surface is unchanged: the cap and its neighbour across the long edge are replaced by two
/// triangles that tile the neighbour exactly. Caps whose flip would duplicate an existing edge,
/// and needles (coincident vertices), are left for the invariant gate to report.
pub fn remove_caps(mesh: Mesh) -> Mesh {
    let (v, mut tris) = mesh.to_triangles();
    let mut changed = false;
    for _round in 0..8 {
        let mut edge_owner: std::collections::BTreeMap<(usize, usize), usize> =
            std::collections::BTreeMap::new();
        for (i, t) in tris.iter().enumerate() {
            for k in 0..3 {
                edge_owner.insert((t[k], t[(k + 1) % 3]), i);
            }
        }
        let mut dead = vec![false; tris.len()];
        let mut flipped = false;
        for i in 0..tris.len() {
            if dead[i] || tri_area(&v, tris[i]) > DEGENERATE_AREA_MM2 {
                continue;
            }
            let t = tris[i];
            // Longest edge p->q with opposite vertex r.
            let k = (0..3)
                .max_by(|&a, &b| {
                    let la = (v[t[(a + 1) % 3]] - v[t[a]]).length();
                    let lb = (v[t[(b + 1) % 3]] - v[t[b]]).length();
                    la.total_cmp(&lb)
                })
                .unwrap_or(0);
            let (p, q, r) = (t[k], t[(k + 1) % 3], t[(k + 2) % 3]);
            let pq = v[q] - v[p];
            let len2 = pq.dot(pq);
            if len2 <= 0.0 {
                continue;
            }
            let along = (v[r] - v[p]).dot(pq) / len2;
            if !(along > 1e-9 && along < 1.0 - 1e-9) {
                continue;
            }
            let Some(&j) = edge_owner.get(&(q, p)) else {
                continue;
            };
            if dead[j] || j == i {
                continue;
            }
            let tj = tris[j];
            let Some(s_idx) = (0..3).find(|&m| tj[m] != q && tj[m] != p) else {
                continue;
            };
            let sv = tj[s_idx];
            if edge_owner.contains_key(&(r, sv)) || edge_owner.contains_key(&(sv, r)) {
                continue;
            }
            let a = [q, r, sv];
            let b = [r, p, sv];
            if tri_area(&v, a) <= DEGENERATE_AREA_MM2 || tri_area(&v, b) <= DEGENERATE_AREA_MM2 {
                continue;
            }
            tris[i] = a;
            tris[j] = b;
            dead[i] = true;
            dead[j] = true;
            flipped = true;
        }
        if !flipped {
            break;
        }
        changed = true;
    }
    if !changed {
        return mesh;
    }
    match Mesh::from_triangles(v, &tris) {
        Ok(m) if m.is_watertight() => m,
        _ => mesh,
    }
}

/// Signed enclosed volume (mm^3).
pub fn signed_volume(mesh: &Mesh) -> f64 {
    let (v, t) = mesh.to_triangles();
    let mut sum6 = 0.0;
    for tri in &t {
        let a = v[tri[0]];
        let b = v[tri[1]];
        let c = v[tri[2]];
        sum6 += a.dot(b.cross(c));
    }
    sum6 / 6.0
}

/// Closed-mesh statistics used by the invariant gate and the spatial diff.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeshStats {
    pub volume_mm3: f64,
    pub area_mm2: f64,
    pub bbox_min: [f64; 3],
    pub bbox_max: [f64; 3],
    pub triangles: usize,
    pub vertices: usize,
    pub degenerate: usize,
    pub watertight: bool,
    pub finite: bool,
    pub euler: i128,
}

pub fn stats(mesh: &Mesh) -> MeshStats {
    let (v, t) = mesh.to_triangles();
    let mut bmin = [f64::INFINITY; 3];
    let mut bmax = [f64::NEG_INFINITY; 3];
    let mut finite = true;
    for p in &v {
        for (i, c) in [p.x, p.y, p.z].into_iter().enumerate() {
            finite &= c.is_finite();
            bmin[i] = bmin[i].min(c);
            bmax[i] = bmax[i].max(c);
        }
    }
    if v.is_empty() {
        bmin = [0.0; 3];
        bmax = [0.0; 3];
    }
    let mut area = 0.0;
    let mut degenerate = 0;
    for tri in &t {
        let a = v[tri[0]];
        let b = v[tri[1]];
        let c = v[tri[2]];
        let ar = 0.5 * (b - a).cross(c - a).length();
        if ar <= DEGENERATE_AREA_MM2 {
            degenerate += 1;
        }
        area += ar;
    }
    MeshStats {
        volume_mm3: signed_volume(mesh),
        area_mm2: area,
        bbox_min: bmin,
        bbox_max: bmax,
        triangles: t.len(),
        vertices: v.len(),
        degenerate,
        watertight: mesh.is_watertight(),
        finite,
        euler: mesh.euler_characteristic(),
    }
}

/// Binary STL (little-endian, millimeters) with per-facet normals.
pub fn to_binary_stl(mesh: &Mesh) -> Vec<u8> {
    let (v, t) = mesh.to_triangles();
    let mut out = Vec::with_capacity(84 + t.len() * 50);
    let mut header = [0_u8; 80];
    let tag = b"Forge agent-model binary STL (mm)";
    header[..tag.len()].copy_from_slice(tag);
    out.extend_from_slice(&header);
    out.extend_from_slice(&(t.len() as u32).to_le_bytes());
    for tri in &t {
        let a = v[tri[0]];
        let b = v[tri[1]];
        let c = v[tri[2]];
        let n = (b - a).cross(c - a);
        let len = n.length();
        let n = if len > 1e-15 {
            n * (1.0 / len)
        } else {
            Vec3::new(0.0, 0.0, 1.0)
        };
        for p in [n, a, b, c] {
            out.extend_from_slice(&(p.x as f32).to_le_bytes());
            out.extend_from_slice(&(p.y as f32).to_le_bytes());
            out.extend_from_slice(&(p.z as f32).to_le_bytes());
        }
        out.extend_from_slice(&0_u16.to_le_bytes());
    }
    out
}

/// Number of coplanar triangle regions and feature edges between them.
///
/// Used as the "faces"/"edges" counts for faceted bodies so diffs read like B-rep counts.
pub fn planar_region_counts(mesh: &Mesh) -> (usize, usize) {
    let regions = planar_regions(mesh);
    let mut feature_edges = 0usize;
    for (h, he) in mesh.halfedges.iter().enumerate() {
        if let Some(tw) = he.twin
            && h < tw
            && regions[he.face] != regions[mesh.halfedges[tw].face]
        {
            feature_edges += 1;
        }
    }
    let count = regions.iter().copied().max().map_or(0, |m| m + 1);
    (count, feature_edges)
}

/// Unit normal and plane offset of triangle `f`.
pub fn face_plane(mesh: &Mesh, f: usize) -> ([f64; 3], f64) {
    let a = &mesh.halfedges[mesh.faces[f]];
    let b = &mesh.halfedges[a.next];
    let c = &mesh.halfedges[b.next];
    let (pa, pb, pc) = (
        mesh.vertices[a.origin],
        mesh.vertices[b.origin],
        mesh.vertices[c.origin],
    );
    let n = (pb - pa).cross(pc - pa);
    let len = n.length();
    if len <= 0.0 || !len.is_finite() {
        return ([0.0, 0.0, 0.0], 0.0);
    }
    let n = n * (1.0 / len);
    ([n.x, n.y, n.z], n.dot(pa))
}

/// Groups edge-connected coplanar triangles; returns a region id per face (ids in face order).
pub fn planar_regions(mesh: &Mesh) -> Vec<usize> {
    const NORMAL_TOL: f64 = 1e-9;
    const OFFSET_TOL: f64 = 1e-6;
    let planes: Vec<([f64; 3], f64)> = (0..mesh.faces.len()).map(|f| face_plane(mesh, f)).collect();
    let mut region = vec![usize::MAX; mesh.faces.len()];
    let mut next = 0usize;
    for seed in 0..mesh.faces.len() {
        if region[seed] != usize::MAX {
            continue;
        }
        region[seed] = next;
        let (n0, d0) = planes[seed];
        let mut stack = vec![seed];
        while let Some(f) = stack.pop() {
            let start = mesh.faces[f];
            let mut h = start;
            for _ in 0..3 {
                let he = &mesh.halfedges[h];
                if let Some(tw) = he.twin {
                    let g = mesh.halfedges[tw].face;
                    if region[g] == usize::MAX {
                        let (n1, d1) = planes[g];
                        let dot = n0[0] * n1[0] + n0[1] * n1[1] + n0[2] * n1[2];
                        if dot >= 1.0 - NORMAL_TOL && (d1 - d0).abs() <= OFFSET_TOL {
                            region[g] = next;
                            stack.push(g);
                        }
                    }
                }
                h = he.next;
            }
        }
        next += 1;
    }
    region
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitives_are_closed_and_outward() {
        let b = box_mesh([0.0; 3], [2.0, 3.0, 4.0]).unwrap();
        let s = stats(&b);
        assert!(s.watertight);
        assert!((s.volume_mm3 - 24.0).abs() < 1e-9);
        assert_eq!(planar_region_counts(&b), (6, 12));

        let c = cylinder_mesh([0.0; 3], 5.0, 10.0).unwrap();
        let cs = stats(&c);
        assert!(cs.watertight && cs.volume_mm3 > 0.0);
        let exact = std::f64::consts::PI * 25.0 * 10.0;
        assert!((cs.volume_mm3 - exact).abs() / exact < 0.01);

        let l = lathe_mesh(&[[0.0, 0.0], [5.0, 0.0], [5.0, 10.0], [0.0, 10.0]], 360.0).unwrap();
        let ls = stats(&l);
        assert!(ls.watertight && ls.volume_mm3 > 0.0);
        assert!((ls.volume_mm3 - exact).abs() / exact < 0.01);

        let half = lathe_mesh(&[[1.0, 0.0], [5.0, 0.0], [5.0, 10.0], [1.0, 10.0]], 90.0).unwrap();
        let hs = stats(&half);
        assert!(hs.watertight && hs.volume_mm3 > 0.0);

        let sp = sphere_mesh([1.0, 2.0, 3.0], 4.0).unwrap();
        assert!(stats(&sp).watertight);
    }

    #[test]
    fn triangulation_handles_concave_profiles() {
        let l = [
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 2.0],
            [2.0, 2.0],
            [2.0, 10.0],
            [0.0, 10.0],
        ];
        let tris = triangulate_ccw(&l).unwrap();
        assert_eq!(tris.len(), 4);
        let p = prism_mesh(&l, 0.0, 5.0).unwrap();
        let s = stats(&p);
        assert!(s.watertight);
        assert!((s.volume_mm3 - 36.0 * 5.0).abs() < 1e-9);
    }

    #[test]
    fn stl_has_header_and_facets() {
        let b = box_mesh([0.0; 3], [1.0, 1.0, 1.0]).unwrap();
        let stl = to_binary_stl(&b);
        assert_eq!(stl.len(), 84 + 12 * 50);
        assert_eq!(u32::from_le_bytes([stl[80], stl[81], stl[82], stl[83]]), 12);
    }
}
