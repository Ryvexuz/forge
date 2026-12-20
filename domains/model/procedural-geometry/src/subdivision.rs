//! Catmull-Clark and Loop subdivision surfaces over a self-contained polygon mesh.
//!
//! Both schemes are deterministic: the edge map is a [`BTreeMap`] keyed by the sorted vertex
//! pair, every accumulation runs in a fixed order, and no hashing or platform-dependent math
//! is involved, so output is bit-identical across runs and platforms.
//!
//! Inputs are validated fail-closed before any work: non-finite positions, out-of-range
//! indices, degenerate faces, non-manifold edges or vertices, inconsistent winding and
//! outputs that would exceed [`MAX_OUTPUT_FACES`] are rejected with a [`SubdivError`].

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fmt;

/// Upper bound on the number of faces any subdivision call may emit.
pub const MAX_OUTPUT_FACES: usize = 1 << 22;

/// Indexed polygon mesh: shared positions plus faces as vertex index loops.
///
/// Faces are wound consistently (each interior edge appears once in each direction).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PolyMesh {
    /// Vertex positions.
    pub positions: Vec<[f64; 3]>,
    /// Faces as loops of indices into `positions`, at least three distinct vertices each.
    pub faces: Vec<Vec<u32>>,
}

/// Boundary handling for Catmull-Clark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BoundaryRule {
    /// Boundary vertices use the 1/8-6/8-1/8 curve rule, corners included.
    #[default]
    Smooth,
    /// As [`BoundaryRule::Smooth`], but corner vertices of valence 2 stay pinned.
    Crease,
}

/// Errors reported by mesh validation and subdivision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubdivError {
    /// The mesh has no faces.
    EmptyMesh,
    /// The mesh has more vertices than `u32` indices can address.
    TooManyVertices {
        /// Number of positions supplied.
        count: usize,
    },
    /// A position component is NaN or infinite.
    NonFinitePosition {
        /// Offending vertex.
        vertex: usize,
    },
    /// A face references a vertex that does not exist.
    IndexOutOfRange {
        /// Offending face.
        face: usize,
        /// Offending index.
        index: u32,
        /// Number of positions in the mesh.
        vertex_count: usize,
    },
    /// A face has fewer than three vertices or repeats a vertex.
    DegenerateFace {
        /// Offending face.
        face: usize,
    },
    /// An edge is shared by more than two faces.
    NonManifoldEdge {
        /// Smaller vertex index of the edge.
        a: u32,
        /// Larger vertex index of the edge.
        b: u32,
    },
    /// Two faces traverse the same edge in the same direction.
    InconsistentWinding {
        /// Smaller vertex index of the edge.
        a: u32,
        /// Larger vertex index of the edge.
        b: u32,
    },
    /// The faces around a vertex do not form a single fan.
    NonManifoldVertex {
        /// Offending vertex.
        vertex: u32,
    },
    /// Loop subdivision was given a face that is not a triangle.
    NotTriangles {
        /// Offending face.
        face: usize,
        /// Number of vertices in that face.
        valence: usize,
    },
    /// The requested levels would exceed [`MAX_OUTPUT_FACES`] or `u32` vertex indices.
    OutputTooLarge {
        /// Requested subdivision levels.
        levels: u32,
    },
    /// Subdivision produced a non-finite position (input magnitudes overflowed).
    NumericOverflow {
        /// Level (1-based) at which the overflow occurred.
        level: u32,
    },
}

impl fmt::Display for SubdivError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyMesh => write!(f, "mesh has no faces"),
            Self::TooManyVertices { count } => {
                write!(f, "{count} vertices exceed the u32 index range")
            }
            Self::NonFinitePosition { vertex } => {
                write!(f, "vertex {vertex} has a non-finite position")
            }
            Self::IndexOutOfRange {
                face,
                index,
                vertex_count,
            } => write!(
                f,
                "face {face} references vertex {index}, but the mesh has {vertex_count} vertices"
            ),
            Self::DegenerateFace { face } => {
                write!(f, "face {face} has fewer than three distinct vertices")
            }
            Self::NonManifoldEdge { a, b } => {
                write!(f, "edge ({a}, {b}) is shared by more than two faces")
            }
            Self::InconsistentWinding { a, b } => {
                write!(
                    f,
                    "edge ({a}, {b}) is traversed twice in the same direction"
                )
            }
            Self::NonManifoldVertex { vertex } => {
                write!(f, "faces around vertex {vertex} do not form a single fan")
            }
            Self::NotTriangles { face, valence } => {
                write!(
                    f,
                    "face {face} has {valence} vertices; Loop subdivision needs triangles"
                )
            }
            Self::OutputTooLarge { levels } => write!(
                f,
                "{levels} subdivision levels would exceed {MAX_OUTPUT_FACES} faces or u32 indices"
            ),
            Self::NumericOverflow { level } => {
                write!(
                    f,
                    "subdivision level {level} produced a non-finite position"
                )
            }
        }
    }
}

impl std::error::Error for SubdivError {}

/// Result alias for subdivision operations.
pub type Result<T> = std::result::Result<T, SubdivError>;

impl PolyMesh {
    /// Creates a mesh from positions and faces without validating it.
    pub fn new(positions: Vec<[f64; 3]>, faces: Vec<Vec<u32>>) -> Self {
        Self { positions, faces }
    }

    /// Checks that the mesh is a finite, oriented, manifold polygon mesh.
    pub fn validate(&self) -> Result<()> {
        Topology::build(self).map(|_| ())
    }

    /// Number of unique undirected edges. Validates the mesh first.
    pub fn edge_count(&self) -> Result<usize> {
        Topology::build(self).map(|t| t.edges.len())
    }

    /// Euler characteristic V - E + F. Validates the mesh first.
    pub fn euler_characteristic(&self) -> Result<i64> {
        let topo = Topology::build(self)?;
        // Counts were checked against u32 limits in `Topology::build`, so they fit in i64.
        let v = self.positions.len() as i64;
        let e = topo.edges.len() as i64;
        let f = self.faces.len() as i64;
        Ok(v - e + f)
    }
}

/// Faces on either side of an undirected edge `(a, b)` with `a < b`.
#[derive(Debug, Clone, Copy, Default)]
struct EdgeInfo {
    /// Rank of the edge in key order; edge points are emitted in this order.
    index: u32,
    /// Number of face sides using this edge.
    uses: u32,
    /// Face traversing `a -> b`, with the face vertex preceding `a` in that face.
    forward: Option<(u32, u32)>,
    /// Face traversing `b -> a`, with the face vertex preceding `b` in that face.
    backward: Option<(u32, u32)>,
    /// Set when two faces traverse the edge in the same direction.
    same_direction: bool,
}

impl EdgeInfo {
    fn is_boundary(&self) -> bool {
        self.forward.is_none() || self.backward.is_none()
    }
}

/// Validated connectivity of a [`PolyMesh`].
struct Topology {
    edges: BTreeMap<(u32, u32), EdgeInfo>,
    /// Undirected edge keys incident to each vertex, in key order.
    vert_edges: Vec<Vec<(u32, u32)>>,
}

fn edge_key(a: u32, b: u32) -> (u32, u32) {
    if a < b { (a, b) } else { (b, a) }
}

impl Topology {
    fn build(mesh: &PolyMesh) -> Result<Self> {
        if mesh.faces.is_empty() {
            return Err(SubdivError::EmptyMesh);
        }
        let nv = mesh.positions.len();
        if u32::try_from(nv).is_err() {
            return Err(SubdivError::TooManyVertices { count: nv });
        }
        if let Some(vertex) = mesh
            .positions
            .iter()
            .position(|p| p.iter().any(|c| !c.is_finite()))
        {
            return Err(SubdivError::NonFinitePosition { vertex });
        }
        if u32::try_from(mesh.faces.len()).is_err() {
            return Err(SubdivError::OutputTooLarge { levels: 0 });
        }

        let mut edges: BTreeMap<(u32, u32), EdgeInfo> = BTreeMap::new();
        let mut seen = vec![false; nv];
        for (fi, face) in mesh.faces.iter().enumerate() {
            for &index in face {
                if index as usize >= nv {
                    return Err(SubdivError::IndexOutOfRange {
                        face: fi,
                        index,
                        vertex_count: nv,
                    });
                }
            }
            if face.len() < 3 {
                return Err(SubdivError::DegenerateFace { face: fi });
            }
            for &index in face {
                if seen[index as usize] {
                    return Err(SubdivError::DegenerateFace { face: fi });
                }
                seen[index as usize] = true;
            }
            for &index in face {
                seen[index as usize] = false;
            }

            let k = face.len();
            // `fi` fits in u32: checked above.
            let face_id = fi as u32;
            for i in 0..k {
                let u = face[i];
                let w = face[(i + 1) % k];
                let prev = face[(i + k - 1) % k];
                let info = edges.entry(edge_key(u, w)).or_default();
                info.uses += 1;
                let slot = if u < w {
                    &mut info.forward
                } else {
                    &mut info.backward
                };
                if slot.is_some() {
                    info.same_direction = true;
                } else {
                    *slot = Some((face_id, prev));
                }
            }
        }

        let mut vert_edges: Vec<Vec<(u32, u32)>> = vec![Vec::new(); nv];
        for (rank, (&(a, b), info)) in edges.iter_mut().enumerate() {
            if info.uses > 2 {
                return Err(SubdivError::NonManifoldEdge { a, b });
            }
            if info.same_direction {
                return Err(SubdivError::InconsistentWinding { a, b });
            }
            info.index =
                u32::try_from(rank).map_err(|_| SubdivError::OutputTooLarge { levels: 0 })?;
            vert_edges[a as usize].push((a, b));
            vert_edges[b as usize].push((a, b));
        }

        let topo = Self { edges, vert_edges };
        topo.check_vertex_fans()?;
        Ok(topo)
    }

    /// Rejects vertices whose incident faces split into more than one edge-connected fan.
    fn check_vertex_fans(&self) -> Result<()> {
        let mut local: Vec<u32> = Vec::new();
        let mut parent: Vec<usize> = Vec::new();
        for (v, keys) in self.vert_edges.iter().enumerate() {
            if keys.is_empty() {
                continue;
            }
            local.clear();
            for key in keys {
                let info = &self.edges[key];
                for (f, _) in info.forward.iter().chain(info.backward.iter()) {
                    local.push(*f);
                }
            }
            local.sort_unstable();
            local.dedup();
            parent.clear();
            parent.extend(0..local.len());
            for key in keys {
                let info = &self.edges[key];
                if let (Some((f0, _)), Some((f1, _))) = (info.forward, info.backward) {
                    let (Ok(i0), Ok(i1)) = (local.binary_search(&f0), local.binary_search(&f1))
                    else {
                        continue;
                    };
                    let r0 = find_root(&mut parent, i0);
                    let r1 = find_root(&mut parent, i1);
                    if r0 != r1 {
                        parent[r0.max(r1)] = r0.min(r1);
                    }
                }
            }
            let mut roots = 0usize;
            for i in 0..parent.len() {
                if find_root(&mut parent, i) == i {
                    roots += 1;
                }
            }
            if roots > 1 {
                // `v` fits in u32: vertex count was checked in `build`.
                return Err(SubdivError::NonManifoldVertex { vertex: v as u32 });
            }
        }
        Ok(())
    }

    /// Edge index for the directed face edge `u -> w`; the edge exists by construction.
    fn edge_index(&self, u: u32, w: u32) -> u32 {
        self.edges[&edge_key(u, w)].index
    }

    /// The two boundary neighbours of `v`, or `None` for interior and isolated vertices.
    fn boundary_neighbours(&self, v: u32) -> Option<(u32, u32)> {
        let mut found = self.vert_edges[v as usize]
            .iter()
            .filter(|key| self.edges[key].is_boundary())
            .map(|&(a, b)| if a == v { b } else { a });
        // A single manifold fan has either zero or exactly two boundary edges.
        let first = found.next()?;
        let second = found.next()?;
        Some((first, second))
    }
}

fn find_root(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

fn add(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn midpoint(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    scale(add(a, b), 0.5)
}

/// 1/8-6/8-1/8 boundary curve rule.
fn boundary_vertex(p: [f64; 3], a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    add(scale(p, 0.75), scale(add(a, b), 0.125))
}

fn ensure_finite(positions: &[[f64; 3]], level: u32) -> Result<()> {
    if positions.iter().all(|p| p.iter().all(|c| c.is_finite())) {
        Ok(())
    } else {
        Err(SubdivError::NumericOverflow { level })
    }
}

/// Faces after `levels` rounds where the first round emits `first` faces and each later
/// round multiplies by four; `None` when the total exceeds [`MAX_OUTPUT_FACES`].
fn projected_faces(first: usize, levels: u32) -> Option<usize> {
    let mut faces = first;
    for _ in 1..levels {
        faces = faces.checked_mul(4)?;
        if faces > MAX_OUTPUT_FACES {
            return None;
        }
    }
    (faces <= MAX_OUTPUT_FACES).then_some(faces)
}

/// Subdivides `mesh` with Catmull-Clark `levels` times.
///
/// Output vertices are ordered as original (vertex) points, then edge points in edge-key
/// order, then face points in face order. Every input face of valence `k` becomes `k` quads
/// `[v_i, e(v_i, v_i+1), f, e(v_i-1, v_i)]`, which preserves the input winding. `levels == 0`
/// returns a validated clone.
pub fn catmull_clark(mesh: &PolyMesh, levels: u32, boundary: BoundaryRule) -> Result<PolyMesh> {
    let mut topo = Topology::build(mesh)?;
    if levels == 0 {
        return Ok(mesh.clone());
    }
    let corners: usize = mesh.faces.iter().map(Vec::len).sum();
    if projected_faces(corners, levels).is_none() {
        return Err(SubdivError::OutputTooLarge { levels });
    }
    let mut current = catmull_clark_level(mesh, &topo, boundary, 1, levels)?;
    for level in 2..=levels {
        topo = Topology::build(&current)?;
        current = catmull_clark_level(&current, &topo, boundary, level, levels)?;
    }
    Ok(current)
}

fn catmull_clark_level(
    mesh: &PolyMesh,
    topo: &Topology,
    rule: BoundaryRule,
    level: u32,
    levels: u32,
) -> Result<PolyMesh> {
    let nv = mesh.positions.len();
    let ne = topo.edges.len();
    let nf = mesh.faces.len();
    let total = nv
        .checked_add(ne)
        .and_then(|n| n.checked_add(nf))
        .filter(|&n| u32::try_from(n).is_ok())
        .ok_or(SubdivError::OutputTooLarge { levels })?;
    let pos = &mesh.positions;

    let face_points: Vec<[f64; 3]> = mesh
        .faces
        .iter()
        .map(|face| {
            let sum = face
                .iter()
                .fold([0.0; 3], |acc, &v| add(acc, pos[v as usize]));
            scale(sum, 1.0 / face.len() as f64)
        })
        .collect();

    let mut out: Vec<[f64; 3]> = Vec::with_capacity(total);
    for v in 0..nv {
        let p = pos[v];
        let keys = &topo.vert_edges[v];
        // `v` fits in u32: vertex count was checked in `Topology::build`.
        let point = if keys.is_empty() {
            p
        } else if let Some((a, b)) = topo.boundary_neighbours(v as u32) {
            if rule == BoundaryRule::Crease && keys.len() == 2 {
                p
            } else {
                boundary_vertex(p, pos[a as usize], pos[b as usize])
            }
        } else {
            let n = keys.len() as f64;
            let mut mid_sum = [0.0; 3];
            let mut face_sum = [0.0; 3];
            for key in keys {
                let info = &topo.edges[key];
                mid_sum = add(mid_sum, midpoint(pos[key.0 as usize], pos[key.1 as usize]));
                // Interior: both sides present. Each incident face is reached via two edges.
                for (f, _) in info.forward.iter().chain(info.backward.iter()) {
                    face_sum = add(face_sum, face_points[*f as usize]);
                }
            }
            let q = scale(face_sum, 1.0 / (2.0 * n));
            let r = scale(mid_sum, 1.0 / n);
            scale(add(add(q, scale(r, 2.0)), scale(p, n - 3.0)), 1.0 / n)
        };
        out.push(point);
    }

    for (&(a, b), info) in &topo.edges {
        let pa = pos[a as usize];
        let pb = pos[b as usize];
        let point = match (info.forward, info.backward) {
            (Some((f0, _)), Some((f1, _))) => scale(
                add(
                    add(pa, pb),
                    add(face_points[f0 as usize], face_points[f1 as usize]),
                ),
                0.25,
            ),
            _ => midpoint(pa, pb),
        };
        out.push(point);
    }

    out.extend_from_slice(&face_points);
    ensure_finite(&out, level)?;

    // Indices fit in u32: `total` was checked above.
    let edge_base = nv as u32;
    let face_base = (nv + ne) as u32;
    let mut faces = Vec::with_capacity(mesh.faces.iter().map(Vec::len).sum());
    for (fi, face) in mesh.faces.iter().enumerate() {
        let k = face.len();
        let centre = face_base + fi as u32;
        for i in 0..k {
            let v = face[i];
            let next = face[(i + 1) % k];
            let prev = face[(i + k - 1) % k];
            faces.push(vec![
                v,
                edge_base + topo.edge_index(v, next),
                centre,
                edge_base + topo.edge_index(prev, v),
            ]);
        }
    }

    Ok(PolyMesh {
        positions: out,
        faces,
    })
}

/// Warren's simplified Loop weight.
fn loop_beta(n: usize) -> f64 {
    if n > 3 {
        3.0 / (8.0 * n as f64)
    } else {
        3.0 / 16.0
    }
}

/// Subdivides a triangle mesh with Loop's scheme `levels` times.
///
/// Output vertices are ordered as original (vertex) points, then edge points in edge-key
/// order. Each triangle `(a, b, c)` becomes `[a, ab, ca]`, `[ab, b, bc]`, `[ca, bc, c]`,
/// `[ab, bc, ca]`. Boundary edges use midpoints and boundary vertices the 1/8-6/8-1/8 rule.
/// `levels == 0` returns a validated clone.
pub fn loop_subdivide(mesh: &PolyMesh, levels: u32) -> Result<PolyMesh> {
    let mut topo = Topology::build(mesh)?;
    if let Some((face, f)) = mesh.faces.iter().enumerate().find(|(_, f)| f.len() != 3) {
        return Err(SubdivError::NotTriangles {
            face,
            valence: f.len(),
        });
    }
    if levels == 0 {
        return Ok(mesh.clone());
    }
    let first = mesh
        .faces
        .len()
        .checked_mul(4)
        .ok_or(SubdivError::OutputTooLarge { levels })?;
    if projected_faces(first, levels).is_none() {
        return Err(SubdivError::OutputTooLarge { levels });
    }
    let mut current = loop_level(mesh, &topo, 1, levels)?;
    for level in 2..=levels {
        topo = Topology::build(&current)?;
        current = loop_level(&current, &topo, level, levels)?;
    }
    Ok(current)
}

fn loop_level(mesh: &PolyMesh, topo: &Topology, level: u32, levels: u32) -> Result<PolyMesh> {
    let nv = mesh.positions.len();
    let ne = topo.edges.len();
    let total = nv
        .checked_add(ne)
        .filter(|&n| u32::try_from(n).is_ok())
        .ok_or(SubdivError::OutputTooLarge { levels })?;
    let pos = &mesh.positions;

    let mut out: Vec<[f64; 3]> = Vec::with_capacity(total);
    for v in 0..nv {
        let p = pos[v];
        let keys = &topo.vert_edges[v];
        // `v` fits in u32: vertex count was checked in `Topology::build`.
        let point = if keys.is_empty() {
            p
        } else if let Some((a, b)) = topo.boundary_neighbours(v as u32) {
            boundary_vertex(p, pos[a as usize], pos[b as usize])
        } else {
            let n = keys.len();
            let beta = loop_beta(n);
            let mut sum = [0.0; 3];
            for &(a, b) in keys {
                let other = if a as usize == v { b } else { a };
                sum = add(sum, pos[other as usize]);
            }
            add(scale(p, 1.0 - n as f64 * beta), scale(sum, beta))
        };
        out.push(point);
    }

    for (&(a, b), info) in &topo.edges {
        let pa = pos[a as usize];
        let pb = pos[b as usize];
        // For a triangle, the vertex preceding an edge's start is the opposite vertex.
        let point = match (info.forward, info.backward) {
            (Some((_, c)), Some((_, d))) => add(
                scale(add(pa, pb), 0.375),
                scale(add(pos[c as usize], pos[d as usize]), 0.125),
            ),
            _ => midpoint(pa, pb),
        };
        out.push(point);
    }
    ensure_finite(&out, level)?;

    // Indices fit in u32: `total` was checked above.
    let edge_base = nv as u32;
    let mut faces = Vec::with_capacity(mesh.faces.len() * 4);
    for tri in &mesh.faces {
        let (a, b, c) = (tri[0], tri[1], tri[2]);
        let ab = edge_base + topo.edge_index(a, b);
        let bc = edge_base + topo.edge_index(b, c);
        let ca = edge_base + topo.edge_index(c, a);
        faces.push(vec![a, ab, ca]);
        faces.push(vec![ab, b, bc]);
        faces.push(vec![ca, bc, c]);
        faces.push(vec![ab, bc, ca]);
    }

    Ok(PolyMesh {
        positions: out,
        faces,
    })
}
