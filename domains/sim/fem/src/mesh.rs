//! 1D beam and 3D 5-tet conformal hexahedral-split tetrahedral mesh generator,
//! plus validation of imported unstructured tetrahedral meshes.

pub use foundation::vec::DVec3 as Vec3;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;

/// Reasons an unstructured tetrahedral mesh is rejected by [`TetMesh::from_validated`].
#[derive(Debug, Clone, PartialEq)]
pub enum MeshError {
    /// No nodes or no tetrahedra.
    Empty,
    /// A node coordinate is NaN or infinite.
    NonFiniteNode { node: usize },
    /// A tetrahedron references a node index `>= nodes.len()`.
    IndexOutOfRange { tet: usize, node: usize },
    /// A tetrahedron repeats a node or has (relatively) zero volume.
    DegenerateTet { tet: usize },
    /// A tetrahedron has a negative Jacobian (`tet_det6 < 0`).
    InvertedTet { tet: usize, det6: f64 },
    /// Two tetrahedra use the same four nodes.
    DuplicateTet { tet: usize, first: usize },
    /// A triangular face is shared by more than two tetrahedra.
    NonManifoldFace { face: [usize; 3] },
    /// A boundary edge is not shared by exactly two consistently oriented boundary faces.
    NonManifoldEdge { edge: [usize; 2] },
    /// The boundary faces around a node form more than one fan (e.g. tets touching at a point).
    NonManifoldVertex { node: usize },
    /// A node is not used by any tetrahedron.
    UnreferencedNode { node: usize },
}

impl fmt::Display for MeshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(f, "mesh has no nodes or no tetrahedra"),
            Self::NonFiniteNode { node } => write!(f, "node {node} has a non-finite coordinate"),
            Self::IndexOutOfRange { tet, node } => {
                write!(f, "tet {tet} references out-of-range node {node}")
            }
            Self::DegenerateTet { tet } => write!(f, "tet {tet} is degenerate (zero volume)"),
            Self::InvertedTet { tet, det6 } => {
                write!(f, "tet {tet} is inverted (6 x signed volume = {det6:e})")
            }
            Self::DuplicateTet { tet, first } => write!(f, "tet {tet} duplicates tet {first}"),
            Self::NonManifoldFace { face } => {
                write!(f, "face {face:?} is shared by more than two tets")
            }
            Self::NonManifoldEdge { edge } => {
                write!(
                    f,
                    "boundary edge {edge:?} is not shared by exactly two boundary faces"
                )
            }
            Self::NonManifoldVertex { node } => write!(f, "node {node} is a non-manifold vertex"),
            Self::UnreferencedNode { node } => write!(f, "node {node} is not used by any tet"),
        }
    }
}

impl std::error::Error for MeshError {}

#[derive(Debug, Clone, PartialEq)]
pub struct TetMesh {
    pub nodes: Vec<Vec3>,
    pub tets: Vec<[usize; 4]>,
}

impl TetMesh {
    /// Builds a mesh from arbitrary (e.g. imported) nodes and tetrahedra after checking it.
    ///
    /// Rejects non-finite coordinates, out-of-range indices, unreferenced nodes, repeated
    /// nodes, zero-volume or inverted tets (non-positive Jacobian), duplicate tets, faces
    /// shared by more than two tets, and a boundary surface that is not a closed,
    /// consistently oriented 2-manifold (every boundary edge in exactly two boundary faces,
    /// one fan of boundary faces around every boundary node).
    pub fn from_validated(nodes: Vec<Vec3>, tets: Vec<[usize; 4]>) -> Result<Self, MeshError> {
        let mesh = Self { nodes, tets };
        mesh.validate()?;
        Ok(mesh)
    }

    /// Runs the [`TetMesh::from_validated`] checks on an existing mesh.
    pub fn validate(&self) -> Result<(), MeshError> {
        if self.nodes.is_empty() || self.tets.is_empty() {
            return Err(MeshError::Empty);
        }
        if let Some(node) = self.nodes.iter().position(|p| !p.is_finite()) {
            return Err(MeshError::NonFiniteNode { node });
        }
        let mut used = vec![false; self.nodes.len()];
        let mut seen = HashMap::with_capacity(self.tets.len());
        for (tet, &t) in self.tets.iter().enumerate() {
            for &node in &t {
                if node >= self.nodes.len() {
                    return Err(MeshError::IndexOutOfRange { tet, node });
                }
                used[node] = true;
            }
            let mut key = t;
            key.sort_unstable();
            if key.windows(2).any(|w| w[0] == w[1]) {
                return Err(MeshError::DegenerateTet { tet });
            }
            if let Some(&first) = seen.get(&key) {
                return Err(MeshError::DuplicateTet { tet, first });
            }
            seen.insert(key, tet);
            let det6 = tet_det6(&self.nodes, t);
            let mut longest = 0.0_f64;
            for i in 0..4 {
                for j in i + 1..4 {
                    longest = longest.max((self.nodes[t[i]] - self.nodes[t[j]]).length_sq());
                }
            }
            // Relative to the cube of the longest edge, so the check is scale free.
            if !det6.is_finite() || det6.abs() <= 1e-12 * longest * longest.sqrt() {
                return Err(MeshError::DegenerateTet { tet });
            }
            if det6 < 0.0 {
                return Err(MeshError::InvertedTet { tet, det6 });
            }
        }
        if let Some(node) = used.iter().position(|&u| !u) {
            return Err(MeshError::UnreferencedNode { node });
        }

        // Outward-oriented faces of a positive tet [a, b, c, d].
        let mut faces: HashMap<[usize; 3], ([usize; 3], u32)> =
            HashMap::with_capacity(2 * self.tets.len());
        for &[a, b, c, d] in &self.tets {
            for face in [[a, c, b], [a, b, d], [a, d, c], [b, c, d]] {
                let mut key = face;
                key.sort_unstable();
                let entry = faces.entry(key).or_insert((face, 0));
                entry.1 += 1;
                if entry.1 > 2 {
                    return Err(MeshError::NonManifoldFace { face: key });
                }
            }
        }
        let mut boundary: Vec<[usize; 3]> = faces
            .into_values()
            .filter(|&(_, count)| count == 1)
            .map(|(face, _)| face)
            .collect();
        boundary.sort_unstable();

        // A closed oriented surface uses every directed edge once in each direction.
        let mut edges: BTreeMap<[usize; 2], (u32, u32)> = BTreeMap::new();
        for &[a, b, c] in &boundary {
            for (u, v) in [(a, b), (b, c), (c, a)] {
                let entry = edges.entry([u.min(v), u.max(v)]).or_default();
                if u < v {
                    entry.0 += 1;
                } else {
                    entry.1 += 1;
                }
            }
        }
        if let Some((&edge, _)) = edges.iter().find(|&(_, &counts)| counts != (1, 1)) {
            return Err(MeshError::NonManifoldEdge { edge });
        }

        // With the edge check passed, the link of each boundary node is a permutation of its
        // boundary neighbours. A manifold node has a single cycle (one fan of faces).
        let mut links: BTreeMap<usize, HashMap<usize, usize>> = BTreeMap::new();
        for &[a, b, c] in &boundary {
            links.entry(a).or_default().insert(b, c);
            links.entry(b).or_default().insert(c, a);
            links.entry(c).or_default().insert(a, b);
        }
        for (&node, link) in &links {
            let Some(&start) = link.keys().next() else {
                continue;
            };
            let mut visited = HashSet::with_capacity(link.len());
            let mut cur = start;
            while visited.insert(cur) {
                match link.get(&cur) {
                    Some(&next) => cur = next,
                    None => return Err(MeshError::NonManifoldVertex { node }),
                }
            }
            if visited.len() != link.len() {
                return Err(MeshError::NonManifoldVertex { node });
            }
        }
        Ok(())
    }

    /// Sum of the signed tetrahedron volumes.
    #[must_use]
    pub fn volume(&self) -> f64 {
        self.tets
            .iter()
            .map(|&t| tet_det6(&self.nodes, t) / 6.0)
            .sum()
    }

    /// Generates a conformal 5-tet-per-hex box mesh `[0..lx] x [0..ly] x [0..lz]`.
    #[must_use]
    pub fn structured_box(lx: f64, ly: f64, lz: f64, nx: usize, ny: usize, nz: usize) -> Self {
        let mut nodes = Vec::with_capacity((nx + 1) * (ny + 1) * (nz + 1));
        for k in 0..=nz {
            let z = lz * (k as f64 / nz as f64);
            for j in 0..=ny {
                let y = ly * (j as f64 / ny as f64);
                for i in 0..=nx {
                    let x = lx * (i as f64 / nx as f64);
                    nodes.push(Vec3::new(x, y, z));
                }
            }
        }
        let idx = |i: usize, j: usize, k: usize| (k * (ny + 1) + j) * (nx + 1) + i;
        let mut tets = Vec::with_capacity(nx * ny * nz * 5);
        for k in 0..nz {
            for j in 0..ny {
                for i in 0..nx {
                    let c000 = idx(i, j, k);
                    let c100 = idx(i + 1, j, k);
                    let c110 = idx(i + 1, j + 1, k);
                    let c010 = idx(i, j + 1, k);
                    let c001 = idx(i, j, k + 1);
                    let c101 = idx(i + 1, j, k + 1);
                    let c111 = idx(i + 1, j + 1, k + 1);
                    let c011 = idx(i, j + 1, k + 1);

                    let raw_5 = if (i + j + k).is_multiple_of(2) {
                        [
                            [c000, c100, c110, c101],
                            [c000, c110, c010, c011],
                            [c000, c001, c101, c011],
                            [c111, c110, c101, c011],
                            [c000, c110, c101, c011],
                        ]
                    } else {
                        [
                            [c100, c110, c010, c111],
                            [c000, c100, c010, c001],
                            [c100, c101, c111, c001],
                            [c010, c111, c011, c001],
                            [c100, c010, c111, c001],
                        ]
                    };
                    for mut t in raw_5 {
                        if tet_det6(&nodes, t) < 0.0 {
                            t.swap(2, 3);
                        }
                        tets.push(t);
                    }
                }
            }
        }
        Self { nodes, tets }
    }
}

#[inline]
#[must_use]
pub fn tet_det6(nodes: &[Vec3], t: [usize; 4]) -> f64 {
    let p0 = nodes[t[0]];
    let e1 = nodes[t[1]] - p0;
    let e2 = nodes[t[2]] - p0;
    let e3 = nodes[t[3]] - p0;
    e1.dot(e2.cross(e3))
}
