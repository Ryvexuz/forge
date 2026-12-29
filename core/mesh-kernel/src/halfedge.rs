//! Indexed triangle topology. Boundary and non-manifold input is representable;
//! `is_watertight` is the separate, fail-closed topology predicate.

use crate::vec3::Vec3;
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::hash::{BuildHasherDefault, Hasher};

/// Fast deterministic non-cryptographic hasher for internal topology/welding maps.
#[derive(Default)]
pub(crate) struct FxHasher {
    hash: u64,
}

impl FxHasher {
    const K: u64 = 0x517c_c1b7_2722_0a95;

    #[inline]
    fn add_word(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(Self::K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (chunks, rest) = bytes.as_chunks::<8>();
        for c in chunks {
            self.add_word(u64::from_ne_bytes(*c));
        }
        if !rest.is_empty() {
            let mut tail = 0_u64;
            for (i, &b) in rest.iter().enumerate() {
                tail |= u64::from(b) << (i * 8);
            }
            self.add_word(tail);
        }
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add_word(i as u64);
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_word(i);
    }
}

pub(crate) type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
pub(crate) type FxHashSet<K> = std::collections::HashSet<K, BuildHasherDefault<FxHasher>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HalfEdge {
    pub origin: usize,
    pub next: usize,
    pub twin: Option<usize>,
    pub face: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mesh {
    pub vertices: Vec<Vec3>,
    pub halfedges: Vec<HalfEdge>,
    /// One representative half-edge per triangular face.
    pub faces: Vec<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshError {
    NonFinitePosition,
    InvalidIndex,
    RepeatedVertex,
    CountOverflow,
}

impl fmt::Display for MeshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for MeshError {}

impl Mesh {
    pub fn from_triangles(
        vertices: Vec<Vec3>,
        triangles: &[[usize; 3]],
    ) -> Result<Self, MeshError> {
        if vertices
            .iter()
            .any(|v| !v.x.is_finite() || !v.y.is_finite() || !v.z.is_finite())
        {
            return Err(MeshError::NonFinitePosition);
        }
        triangles
            .len()
            .checked_mul(3)
            .ok_or(MeshError::CountOverflow)?;
        for &[a, b, c] in triangles {
            if [a, b, c].iter().any(|&i| i >= vertices.len()) {
                return Err(MeshError::InvalidIndex);
            }
            if a == b || b == c || c == a {
                return Err(MeshError::RepeatedVertex);
            }
        }
        let mut mesh = Self {
            vertices,
            halfedges: Vec::with_capacity(triangles.len() * 3),
            faces: Vec::with_capacity(triangles.len()),
        };
        // Track up to two halfedges per undirected edge: (first, second) with usize::MAX sentinel.
        // A third incident halfedge marks first = usize::MAX (non-manifold -> no twins linked).
        let mut edges: FxHashMap<(usize, usize), (usize, usize)> =
            FxHashMap::with_capacity_and_hasher(triangles.len() * 2, Default::default());
        for (face, triangle) in triangles.iter().enumerate() {
            let base = mesh.halfedges.len();
            mesh.faces.push(base);
            for offset in 0..3 {
                let a = triangle[offset];
                let b = triangle[(offset + 1) % 3];
                let key = (a.min(b), a.max(b));
                let he = base + offset;
                edges
                    .entry(key)
                    .and_modify(|pair| {
                        if pair.1 == usize::MAX {
                            pair.1 = he;
                        } else {
                            pair.0 = usize::MAX;
                        }
                    })
                    .or_insert((he, usize::MAX));
                mesh.halfedges.push(HalfEdge {
                    origin: a,
                    next: base + (offset + 1) % 3,
                    twin: None,
                    face,
                });
            }
        }
        for &(a, b) in edges.values() {
            if a != usize::MAX
                && b != usize::MAX
                && mesh.halfedges[a].origin != mesh.halfedges[b].origin
            {
                mesh.halfedges[a].twin = Some(b);
                mesh.halfedges[b].twin = Some(a);
            }
        }
        Ok(mesh)
    }

    /// Preserves input vertex and face order for unmodified meshes.
    pub fn to_triangles(&self) -> (Vec<Vec3>, Vec<[usize; 3]>) {
        let triangles = self
            .faces
            .iter()
            .map(|&start| {
                let a = &self.halfedges[start];
                let b = &self.halfedges[a.next];
                let c = &self.halfedges[b.next];
                [a.origin, b.origin, c.origin]
            })
            .collect();
        (self.vertices.clone(), triangles)
    }

    pub fn is_watertight(&self) -> bool {
        if self.faces.is_empty() || self.faces.len().checked_mul(3) != Some(self.halfedges.len()) {
            return false;
        }
        let vcount = self.vertices.len();
        let mut visited = vec![false; self.halfedges.len()];
        let mut outgoing_first = vec![usize::MAX; vcount];
        let mut outgoing_count = vec![0_u32; vcount];
        let mut edges: FxHashMap<(usize, usize), u8> =
            FxHashMap::with_capacity_and_hasher(self.faces.len() * 2, Default::default());
        for (face, &start) in self.faces.iter().enumerate() {
            let mut current = start;
            let mut corners = [0_usize; 3];
            for corner in &mut corners {
                let Some(h) = self.halfedges.get(current) else {
                    return false;
                };
                if visited[current] || h.face != face || h.origin >= vcount {
                    return false;
                }
                visited[current] = true;
                *corner = h.origin;
                if outgoing_first[h.origin] == usize::MAX {
                    outgoing_first[h.origin] = current;
                }
                outgoing_count[h.origin] += 1;
                let Some(next) = self.halfedges.get(h.next) else {
                    return false;
                };
                let Some(twin) = h.twin.and_then(|t| self.halfedges.get(t)) else {
                    return false;
                };
                if twin.twin != Some(current)
                    || twin.origin != next.origin
                    || self.halfedges.get(twin.next).map(|n| n.origin) != Some(h.origin)
                {
                    return false;
                }
                let entry = edges
                    .entry((h.origin.min(next.origin), h.origin.max(next.origin)))
                    .or_insert(0);
                *entry = entry.saturating_add(1);
                current = h.next;
            }
            if current != start
                || corners[0] == corners[1]
                || corners[1] == corners[2]
                || corners[2] == corners[0]
            {
                return false;
            }
        }
        if edges.values().any(|&count| count != 2) {
            return false;
        }
        for v in 0..vcount {
            let start = outgoing_first[v];
            if start == usize::MAX {
                return false;
            }
            let count = outgoing_count[v] as usize;
            let mut current = start;
            for step in 0..count {
                // All half-edges and twin links have been validated above.
                let Some(twin) = self.halfedges[current].twin else {
                    return false;
                };
                current = self.halfedges[twin].next;
                if current == start && step + 1 != count {
                    return false;
                }
            }
            if current != start {
                return false;
            }
        }
        true
    }

    /// V - E + F, counting distinct undirected indexed edges.
    pub fn euler_characteristic(&self) -> i128 {
        let edges: BTreeSet<_> = self
            .halfedges
            .iter()
            .map(|h| {
                let end = self.halfedges[h.next].origin;
                (h.origin.min(end), h.origin.max(end))
            })
            .collect();
        self.vertices.len() as i128 - edges.len() as i128 + self.faces.len() as i128
    }

    /// Canonical stream: u64 vertex count, u64 face count, xyz f64 positions,
    /// then three u64 indices per face, all little-endian in input order.
    pub fn to_bytes(&self) -> Vec<u8> {
        let (vertices, triangles) = self.to_triangles();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&(vertices.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&(triangles.len() as u64).to_le_bytes());
        for v in vertices {
            for coordinate in [v.x, v.y, v.z] {
                bytes.extend_from_slice(&coordinate.to_le_bytes());
            }
        }
        for triangle in triangles {
            for index in triangle {
                bytes.extend_from_slice(&(index as u64).to_le_bytes());
            }
        }
        bytes
    }
}
