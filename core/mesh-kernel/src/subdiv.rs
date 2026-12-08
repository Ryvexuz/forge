//! Catmull--Clark subdivision (Catmull and Clark, Computer-Aided Design 10(6),
//! 1978, pp. 350--355, "Recursively generated B-spline surfaces on arbitrary
//! topological meshes").
//!
//! Face points are the mean of the face corners. An interior edge point is
//! (P0 + P1 + F0 + F1)/4. At an interior vertex of valence n, the new point is
//! (F + 2R + (n-3)P)/n, where F is the mean incident face point and R the mean
//! incident edge midpoint. Each old corner produces a quad. This implementation
//! accepts closed manifold surfaces only; boundary rules are not inferred.
//! Coordinates must be finite. Weighted sums are evaluated after scaling by
//! their largest coordinate, avoiding intermediate overflow; subnormal rounding
//! still follows IEEE 754. Output positions are checked before being returned.

use crate::halfedge::{Mesh, MeshError};
use crate::vec3::Vec3;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PolyMesh {
    pub vertices: Vec<Vec3>,
    pub faces: Vec<Vec<usize>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubdivError {
    Mesh(MeshError),
    InvalidFace,
    NotClosedManifold,
    NonFinitePosition,
}

impl std::fmt::Display for SubdivError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for SubdivError {}

impl PolyMesh {
    /// Convert an unmodified, valid indexed triangle mesh.
    pub fn from_mesh(mesh: &Mesh) -> Self {
        let (vertices, triangles) = mesh.to_triangles();
        Self {
            vertices,
            faces: triangles.into_iter().map(Vec::from).collect(),
        }
    }

    /// Fan triangulation preserves winding; faces should be convex for a
    /// geometric (rather than merely topological) triangulation.
    pub fn to_mesh(&self) -> Result<Mesh, SubdivError> {
        let mut triangles = Vec::new();
        for face in &self.faces {
            if face.len() < 3 || face.iter().copied().collect::<BTreeSet<_>>().len() != face.len() {
                return Err(SubdivError::InvalidFace);
            }
            for i in 1..face.len() - 1 {
                triangles.push([face[0], face[i], face[i + 1]]);
            }
        }
        Mesh::from_triangles(self.vertices.clone(), &triangles).map_err(SubdivError::Mesh)
    }
}

fn edge(a: usize, b: usize) -> (usize, usize) {
    (a.min(b), a.max(b))
}

fn weighted(points: &[(Vec3, f64)]) -> Result<Vec3, SubdivError> {
    let coordinate = |axis: fn(Vec3) -> f64| {
        let scale = points
            .iter()
            .map(|&(p, _)| axis(p).abs())
            .fold(0.0_f64, f64::max);
        if scale == 0.0 {
            return 0.0;
        }
        let sum = points
            .iter()
            .map(|&(p, w)| (axis(p) / scale) * w)
            .sum::<f64>();
        // All callers supply convex weights. Clamp roundoff at the convex hull.
        sum.clamp(-1.0, 1.0) * scale
    };
    let p = Vec3::new(
        coordinate(|p| p.x),
        coordinate(|p| p.y),
        coordinate(|p| p.z),
    );
    if !p.x.is_finite() || !p.y.is_finite() || !p.z.is_finite() {
        return Err(SubdivError::NonFinitePosition);
    }
    Ok(p)
}

fn mean(points: &[Vec3]) -> Result<Vec3, SubdivError> {
    weighted(
        &points
            .iter()
            .map(|&p| (p, 1.0 / points.len() as f64))
            .collect::<Vec<_>>(),
    )
}

/// Checked subdivision; rejects invalid indices, non-finite coordinates and
/// non-closed topology, even when `levels` is zero. Input is never modified.
pub fn try_catmull_clark(mesh: &PolyMesh, levels: usize) -> Result<PolyMesh, SubdivError> {
    if !mesh.to_mesh()?.is_watertight() {
        return Err(SubdivError::NotClosedManifold);
    }
    let mut mesh = mesh.clone();
    for _ in 0..levels {
        let mut edges: BTreeMap<(usize, usize), Vec<usize>> = BTreeMap::new();
        let mut incident = vec![Vec::new(); mesh.vertices.len()];
        let mut face_points = Vec::new();
        for (fi, face) in mesh.faces.iter().enumerate() {
            face_points.push(mean(
                &face.iter().map(|&v| mesh.vertices[v]).collect::<Vec<_>>(),
            )?);
            for i in 0..face.len() {
                incident[face[i]].push(fi);
                edges
                    .entry(edge(face[i], face[(i + 1) % face.len()]))
                    .or_default()
                    .push(fi);
            }
        }
        let mut neighbors = vec![Vec::new(); mesh.vertices.len()];
        for &(a, b) in edges.keys() {
            let midpoint = mean(&[mesh.vertices[a], mesh.vertices[b]])?;
            neighbors[a].push(midpoint);
            neighbors[b].push(midpoint);
        }
        let mut vertices = Vec::new();
        for (i, &p) in mesh.vertices.iter().enumerate() {
            let n = incident[i].len() as f64;
            if n < 3.0 || incident[i].len() != neighbors[i].len() {
                return Err(SubdivError::NotClosedManifold);
            }
            let f = mean(
                &incident[i]
                    .iter()
                    .map(|&j| face_points[j])
                    .collect::<Vec<_>>(),
            )?;
            let r = mean(&neighbors[i])?;
            vertices.push(weighted(&[(f, 1.0 / n), (r, 2.0 / n), (p, (n - 3.0) / n)])?);
        }
        let mut edge_indices = BTreeMap::new();
        for (&(a, b), faces) in &edges {
            if faces.len() != 2 {
                return Err(SubdivError::NotClosedManifold);
            }
            edge_indices.insert((a, b), vertices.len());
            vertices.push(mean(&[
                mesh.vertices[a],
                mesh.vertices[b],
                face_points[faces[0]],
                face_points[faces[1]],
            ])?);
        }
        let face_start = vertices.len();
        vertices.extend(face_points);
        let mut faces = Vec::new();
        for (fi, face) in mesh.faces.iter().enumerate() {
            for i in 0..face.len() {
                faces.push(vec![
                    face[i],
                    edge_indices[&edge(face[i], face[(i + 1) % face.len()])],
                    face_start + fi,
                    edge_indices[&edge(face[(i + face.len() - 1) % face.len()], face[i])],
                ]);
            }
        }
        mesh = PolyMesh { vertices, faces };
    }
    Ok(mesh)
}

/// Subdivide a closed manifold. Panics with a named error for invalid input;
/// use `try_catmull_clark` when handling untrusted geometry.
pub fn catmull_clark(mesh: &PolyMesh, levels: usize) -> PolyMesh {
    try_catmull_clark(mesh, levels).expect("Catmull-Clark input validation failed")
}

/// Polygonal mesh with per-corner UV indices and crease edges, supporting open boundaries.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AttributedPolyMesh {
    pub vertices: Vec<Vec3>,
    pub uvs: Vec<[f64; 2]>,
    pub faces: Vec<Vec<usize>>,
    pub uv_faces: Vec<Vec<usize>>,
    pub crease_edges: BTreeSet<(usize, usize)>,
}

fn uv_weighted(points: &[([f64; 2], f64)]) -> Result<[f64; 2], SubdivError> {
    let coord = |idx: usize| {
        let scale = points
            .iter()
            .map(|&(p, _)| p[idx].abs())
            .fold(0.0_f64, f64::max);
        if scale == 0.0 {
            return 0.0;
        }
        let sum = points
            .iter()
            .map(|&(p, w)| (p[idx] / scale) * w)
            .sum::<f64>();
        sum.clamp(-1.0, 1.0) * scale
    };
    let uv = [coord(0), coord(1)];
    if !uv[0].is_finite() || !uv[1].is_finite() {
        return Err(SubdivError::NonFinitePosition);
    }
    Ok(uv)
}

fn uv_mean(points: &[[f64; 2]]) -> Result<[f64; 2], SubdivError> {
    uv_weighted(
        &points
            .iter()
            .map(|&p| (p, 1.0 / points.len() as f64))
            .collect::<Vec<_>>(),
    )
}

fn validate_attributed(mesh: &AttributedPolyMesh) -> Result<(), SubdivError> {
    if mesh.vertices.is_empty() || mesh.faces.is_empty() {
        return Err(SubdivError::InvalidFace);
    }
    if mesh
        .vertices
        .iter()
        .any(|v| !v.x.is_finite() || !v.y.is_finite() || !v.z.is_finite())
    {
        return Err(SubdivError::NonFinitePosition);
    }
    if mesh
        .uvs
        .iter()
        .any(|uv| !uv[0].is_finite() || !uv[1].is_finite())
    {
        return Err(SubdivError::NonFinitePosition);
    }
    let has_uvs = !mesh.uv_faces.is_empty() || !mesh.uvs.is_empty();
    if has_uvs && mesh.uv_faces.len() != mesh.faces.len() {
        return Err(SubdivError::InvalidFace);
    }
    for &(a, b) in &mesh.crease_edges {
        if a >= mesh.vertices.len() || b >= mesh.vertices.len() || a == b {
            return Err(SubdivError::InvalidFace);
        }
    }
    let mut edge_counts: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut used_vertices = vec![false; mesh.vertices.len()];
    for (fi, face) in mesh.faces.iter().enumerate() {
        if face.len() < 3 {
            return Err(SubdivError::InvalidFace);
        }
        let mut seen = BTreeSet::new();
        for &v in face {
            if v >= mesh.vertices.len() || !seen.insert(v) {
                return Err(SubdivError::InvalidFace);
            }
            used_vertices[v] = true;
        }
        if has_uvs {
            let uv_face = &mesh.uv_faces[fi];
            if uv_face.len() != face.len() || uv_face.iter().any(|&u| u >= mesh.uvs.len()) {
                return Err(SubdivError::InvalidFace);
            }
        }
        for i in 0..face.len() {
            let e = edge(face[i], face[(i + 1) % face.len()]);
            let c = edge_counts.entry(e).or_insert(0);
            *c += 1;
            if *c > 2 {
                return Err(SubdivError::NotClosedManifold);
            }
        }
    }
    if used_vertices.iter().any(|&used| !used) {
        return Err(SubdivError::NotClosedManifold);
    }
    Ok(())
}

/// Checked open-boundary Catmull-Clark subdivision with crease preservation and UV interpolation.
///
/// Boundary and crease edges use `(P0 + P1) / 2`. Smooth boundary vertices and smooth interior
/// crease vertices use `(P_prev + 6*P + P_next) / 8`. Boundary corners (valence-2 / 1 incident face,
/// or >=3 sharp edges) and crease corners (>=3 crease edges) are pinned (`P' = P`).
/// UV boundaries and UV seams keep fixed boundary vertices and linear `(UV0 + UV1) / 2` edge points,
/// while smooth interior UV vertices use Catmull-Clark weighting.
pub fn try_catmull_clark_open_uv(
    mesh: &AttributedPolyMesh,
    levels: usize,
) -> Result<AttributedPolyMesh, SubdivError> {
    validate_attributed(mesh)?;
    let mut current = mesh.clone();
    current.crease_edges = current
        .crease_edges
        .iter()
        .map(|&(a, b)| edge(a, b))
        .collect();

    for _ in 0..levels {
        let has_uvs = !current.uv_faces.is_empty();
        let mut edges: BTreeMap<(usize, usize), Vec<usize>> = BTreeMap::new();
        let mut incident_faces = vec![Vec::new(); current.vertices.len()];
        let mut face_points = Vec::with_capacity(current.faces.len());

        for (fi, face) in current.faces.iter().enumerate() {
            face_points.push(mean(
                &face.iter().map(|&v| current.vertices[v]).collect::<Vec<_>>(),
            )?);
            for i in 0..face.len() {
                incident_faces[face[i]].push(fi);
                edges
                    .entry(edge(face[i], face[(i + 1) % face.len()]))
                    .or_default()
                    .push(fi);
            }
        }

        let mut neighbors = vec![Vec::new(); current.vertices.len()];
        let mut boundary_neighbors = vec![Vec::new(); current.vertices.len()];
        let mut crease_neighbors = vec![Vec::new(); current.vertices.len()];

        for (&(a, b), inc_f) in &edges {
            if inc_f.is_empty() || inc_f.len() > 2 {
                return Err(SubdivError::NotClosedManifold);
            }
            let midpoint = mean(&[current.vertices[a], current.vertices[b]])?;
            neighbors[a].push(midpoint);
            neighbors[b].push(midpoint);
            if inc_f.len() == 1 {
                boundary_neighbors[a].push(current.vertices[b]);
                boundary_neighbors[b].push(current.vertices[a]);
            } else if current.crease_edges.contains(&(a, b)) {
                crease_neighbors[a].push(current.vertices[b]);
                crease_neighbors[b].push(current.vertices[a]);
            }
        }

        let mut vertices = Vec::with_capacity(
            current.vertices.len() + edges.len() + current.faces.len(),
        );
        for (i, &p) in current.vertices.iter().enumerate() {
            let b_len = boundary_neighbors[i].len();
            let c_len = crease_neighbors[i].len();
            let f_len = incident_faces[i].len();
            if b_len != 0 && b_len != 2 {
                return Err(SubdivError::NotClosedManifold);
            }
            if b_len == 2 {
                if f_len == 1 || c_len > 0 {
                    // Corner vertex on boundary or boundary/crease junction.
                    vertices.push(p);
                } else {
                    vertices.push(weighted(&[
                        (boundary_neighbors[i][0], 0.125),
                        (p, 0.75),
                        (boundary_neighbors[i][1], 0.125),
                    ])?);
                }
            } else {
                if f_len < 3 || f_len != neighbors[i].len() {
                    return Err(SubdivError::NotClosedManifold);
                }
                if c_len >= 3 {
                    vertices.push(p);
                } else if c_len == 2 {
                    vertices.push(weighted(&[
                        (crease_neighbors[i][0], 0.125),
                        (p, 0.75),
                        (crease_neighbors[i][1], 0.125),
                    ])?);
                } else {
                    let n = f_len as f64;
                    let f = mean(
                        &incident_faces[i]
                            .iter()
                            .map(|&j| face_points[j])
                            .collect::<Vec<_>>(),
                    )?;
                    let r = mean(&neighbors[i])?;
                    vertices.push(weighted(&[(f, 1.0 / n), (r, 2.0 / n), (p, (n - 3.0) / n)])?);
                }
            }
        }

        let mut edge_indices = BTreeMap::new();
        let mut next_creases = BTreeSet::new();
        for (&(a, b), inc_f) in &edges {
            let e_idx = vertices.len();
            edge_indices.insert((a, b), e_idx);
            let is_crease = current.crease_edges.contains(&(a, b));
            if inc_f.len() == 1 || is_crease {
                vertices.push(mean(&[current.vertices[a], current.vertices[b]])?);
                if is_crease {
                    next_creases.insert(edge(a, e_idx));
                    next_creases.insert(edge(b, e_idx));
                }
            } else {
                vertices.push(mean(&[
                    current.vertices[a],
                    current.vertices[b],
                    face_points[inc_f[0]],
                    face_points[inc_f[1]],
                ])?);
            }
        }

        let face_start = vertices.len();
        vertices.extend(face_points);

        let mut faces = Vec::with_capacity(current.faces.iter().map(Vec::len).sum());
        for (fi, face) in current.faces.iter().enumerate() {
            let m = face.len();
            for i in 0..m {
                faces.push(vec![
                    face[i],
                    edge_indices[&edge(face[i], face[(i + 1) % m])],
                    face_start + fi,
                    edge_indices[&edge(face[(i + m - 1) % m], face[i])],
                ]);
            }
        }

        let (uvs, uv_faces) = if has_uvs {
            let mut uv_edges: BTreeMap<(usize, usize), Vec<usize>> = BTreeMap::new();
            let mut uv_edge_on_sharp = BTreeSet::new();
            let mut uv_inc_faces = vec![Vec::new(); current.uvs.len()];
            let mut uv_face_points = Vec::with_capacity(current.uv_faces.len());

            for (fi, (face, uv_face)) in current
                .faces
                .iter()
                .zip(&current.uv_faces)
                .enumerate()
            {
                uv_face_points.push(uv_mean(
                    &uv_face.iter().map(|&u| current.uvs[u]).collect::<Vec<_>>(),
                )?);
                let m = uv_face.len();
                for i in 0..m {
                    uv_inc_faces[uv_face[i]].push(fi);
                    let ue = edge(uv_face[i], uv_face[(i + 1) % m]);
                    uv_edges.entry(ue).or_default().push(fi);
                    let ge = edge(face[i], face[(i + 1) % m]);
                    if edges[&ge].len() == 1 || current.crease_edges.contains(&ge) {
                        uv_edge_on_sharp.insert(ue);
                    }
                }
            }

            let mut uv_neighbors = vec![Vec::new(); current.uvs.len()];
            let mut uv_pinned = vec![false; current.uvs.len()];
            for (&(ua, ub), inc_f) in &uv_edges {
                let mid = uv_mean(&[current.uvs[ua], current.uvs[ub]])?;
                uv_neighbors[ua].push(mid);
                uv_neighbors[ub].push(mid);
                if ua == ub || inc_f.len() != 2 || uv_edge_on_sharp.contains(&(ua, ub)) {
                    uv_pinned[ua] = true;
                    uv_pinned[ub] = true;
                }
            }

            let mut next_uvs =
                Vec::with_capacity(current.uvs.len() + uv_edges.len() + uv_face_points.len());
            for (ui, &uv) in current.uvs.iter().enumerate() {
                let f_len = uv_inc_faces[ui].len();
                if uv_pinned[ui] || f_len < 3 || f_len != uv_neighbors[ui].len() {
                    next_uvs.push(uv);
                } else {
                    let n = f_len as f64;
                    let f = uv_mean(
                        &uv_inc_faces[ui]
                            .iter()
                            .map(|&j| uv_face_points[j])
                            .collect::<Vec<_>>(),
                    )?;
                    let r = uv_mean(&uv_neighbors[ui])?;
                    next_uvs.push(uv_weighted(&[
                        (f, 1.0 / n),
                        (r, 2.0 / n),
                        (uv, (n - 3.0) / n),
                    ])?);
                }
            }

            let mut uv_edge_indices = BTreeMap::new();
            for (&(ua, ub), inc_f) in &uv_edges {
                uv_edge_indices.insert((ua, ub), next_uvs.len());
                if ua == ub || inc_f.len() != 2 || uv_edge_on_sharp.contains(&(ua, ub)) {
                    next_uvs.push(uv_mean(&[current.uvs[ua], current.uvs[ub]])?);
                } else {
                    next_uvs.push(uv_mean(&[
                        current.uvs[ua],
                        current.uvs[ub],
                        uv_face_points[inc_f[0]],
                        uv_face_points[inc_f[1]],
                    ])?);
                }
            }

            let uv_face_start = next_uvs.len();
            next_uvs.extend(uv_face_points);

            let mut next_uv_faces = Vec::with_capacity(faces.len());
            for (fi, uv_face) in current.uv_faces.iter().enumerate() {
                let m = uv_face.len();
                for i in 0..m {
                    next_uv_faces.push(vec![
                        uv_face[i],
                        uv_edge_indices[&edge(uv_face[i], uv_face[(i + 1) % m])],
                        uv_face_start + fi,
                        uv_edge_indices[&edge(uv_face[(i + m - 1) % m], uv_face[i])],
                    ]);
                }
            }
            (next_uvs, next_uv_faces)
        } else {
            (Vec::new(), Vec::new())
        };

        current = AttributedPolyMesh {
            vertices,
            uvs,
            faces,
            uv_faces,
            crease_edges: next_creases,
        };
    }

    Ok(current)
}
