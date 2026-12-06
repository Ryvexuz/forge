//! Validated manifold triangle mesh with per-vertex attributes, canonical snapshot bytes, and undo history.

use std::collections::BTreeMap;
use std::fmt;

use crate::config::SculptConfig;

#[derive(Debug, Clone, PartialEq)]
pub struct SculptMesh {
    pub positions: Vec<[f64; 3]>,
    pub normals: Vec<[f64; 3]>,
    pub vert_masks: Vec<f64>,
    pub triangles: Vec<[usize; 3]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeshError {
    CapacityExceeded(&'static str),
    NonFiniteCoordinate,
    OutOfBandCoordinate,
    InvalidTriangle(usize),
    NonManifoldEdge(usize, usize),
}

impl fmt::Display for MeshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CapacityExceeded(k) => write!(f, "mesh exceeds `{k}`"),
            Self::NonFiniteCoordinate => write!(f, "non-finite vertex/attribute value"),
            Self::OutOfBandCoordinate => write!(f, "coordinate exceeds coord_abs_max"),
            Self::InvalidTriangle(i) => write!(f, "invalid/degenerate triangle {i}"),
            Self::NonManifoldEdge(a, b) => write!(f, "non-manifold edge ({a},{b})"),
        }
    }
}

impl std::error::Error for MeshError {}

impl SculptMesh {
    pub fn from_parts(
        positions: Vec<[f64; 3]>,
        vert_masks: Vec<f64>,
        triangles: Vec<[usize; 3]>,
        cfg: &SculptConfig,
    ) -> Result<Self, MeshError> {
        if positions.is_empty() || positions.len() > cfg.max_vertices {
            return Err(MeshError::CapacityExceeded("max_vertices"));
        }
        if triangles.is_empty() || triangles.len() > cfg.max_faces {
            return Err(MeshError::CapacityExceeded("max_faces"));
        }
        if vert_masks.len() != positions.len() {
            return Err(MeshError::CapacityExceeded("vert_masks"));
        }
        for &p in &positions {
            for &c in &p {
                if !c.is_finite() {
                    return Err(MeshError::NonFiniteCoordinate);
                }
                if c.abs() > cfg.coord_abs_max {
                    return Err(MeshError::OutOfBandCoordinate);
                }
            }
        }
        for &m in &vert_masks {
            if !m.is_finite() {
                return Err(MeshError::NonFiniteCoordinate);
            }
        }
        let mut dir_edges: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        for (ti, &tri) in triangles.iter().enumerate() {
            let [a, b, c] = tri;
            if a >= positions.len() || b >= positions.len() || c >= positions.len() || a == b || b == c || a == c {
                return Err(MeshError::InvalidTriangle(ti));
            }
            for (u, v) in [(a, b), (b, c), (c, a)] {
                let cnt = dir_edges.entry((u, v)).or_insert(0);
                *cnt += 1;
                if *cnt > 1 {
                    return Err(MeshError::NonManifoldEdge(u, v));
                }
            }
        }
        let mut mesh = Self {
            positions,
            normals: vec![[0.0, 1.0, 0.0]; 1],
            vert_masks,
            triangles,
        };
        mesh.recompute_normals();
        Ok(mesh)
    }

    pub fn recompute_normals(&mut self) {
        self.normals = vec![[0.0, 0.0, 0.0]; self.positions.len()];
        for &[a, b, c] in &self.triangles {
            let pa = self.positions[a];
            let pb = self.positions[b];
            let pc = self.positions[c];
            let e1 = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
            let e2 = [pc[0] - pa[0], pc[1] - pa[1], pc[2] - pa[2]];
            let cr = [
                e1[1] * e2[2] - e1[2] * e2[1],
                e1[2] * e2[0] - e1[0] * e2[2],
                e1[0] * e2[1] - e1[1] * e2[0],
            ];
            for vi in [a, b, c] {
                self.normals[vi][0] += cr[0];
                self.normals[vi][1] += cr[1];
                self.normals[vi][2] += cr[2];
            }
        }
        for n in &mut self.normals {
            let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if l > 1e-15 {
                n[0] /= l;
                n[1] /= l;
                n[2] /= l;
            } else {
                *n = [0.0, 1.0, 0.0];
            }
        }
    }

    /// Generates an indexed `nx * nz` planar heightfield quad grid split cleanly into `2 * nx * nz` triangles.
    pub fn planar_grid(nx: usize, nz: usize, span: f64, cfg: &SculptConfig) -> Result<Self, MeshError> {
        if nx == 0 || nz == 0 || !span.is_finite() || span <= 0.0 {
            return Err(MeshError::InvalidTriangle(0));
        }
        let vx = nx + 1;
        let vz = nz + 1;
        let nv = vx.checked_mul(vz).ok_or(MeshError::CapacityExceeded("max_vertices"))?;
        let nf = nx
            .checked_mul(nz)
            .and_then(|v| v.checked_mul(2))
            .ok_or(MeshError::CapacityExceeded("max_faces"))?;
        if nv > cfg.max_vertices {
            return Err(MeshError::CapacityExceeded("max_vertices"));
        }
        if nf > cfg.max_faces {
            return Err(MeshError::CapacityExceeded("max_faces"));
        }
        let mut positions = Vec::with_capacity(nv);
        for iz in 0..vz {
            let z = -span * 0.5 + span * (iz as f64) / (nz as f64);
            for ix in 0..vx {
                let x = -span * 0.5 + span * (ix as f64) / (nx as f64);
                positions.push([x, 0.0, z]);
            }
        }
        let mut triangles = Vec::with_capacity(nf);
        for iz in 0..nz {
            for ix in 0..nx {
                let a = iz * vx + ix;
                let b = a + 1;
                let c = a + vx;
                let d = c + 1;
                // Consistent CCW (+Y normal)
                triangles.push([a, c, b]);
                triangles.push([b, c, d]);
            }
        }
        Self::from_parts(positions, vec![1.0; nv], triangles, cfg)
    }

    /// Counts open boundary half-edges and checks manifold invariants.
    pub fn boundary_edge_count(&self) -> Result<usize, MeshError> {
        let mut dir: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        for (ti, &[a, b, c]) in self.triangles.iter().enumerate() {
            if a == b || b == c || a == c {
                return Err(MeshError::InvalidTriangle(ti));
            }
            for (u, v) in [(a, b), (b, c), (c, a)] {
                let cnt = dir.entry((u, v)).or_insert(0);
                *cnt += 1;
                if *cnt > 1 {
                    return Err(MeshError::NonManifoldEdge(u, v));
                }
            }
        }
        let mut open = 0_usize;
        for &(u, v) in dir.keys() {
            if !dir.contains_key(&(v, u)) {
                open += 1;
            }
        }
        Ok(open)
    }

    #[must_use]
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let norm = |v: f64| if v == 0.0 { 0.0_f64.to_bits() } else { v.to_bits() };
        let mut out = Vec::with_capacity(16 + self.positions.len() * 32 + self.triangles.len() * 24);
        out.extend_from_slice(&(self.positions.len() as u64).to_le_bytes());
        out.extend_from_slice(&(self.triangles.len() as u64).to_le_bytes());
        for (p, &m) in self.positions.iter().zip(&self.vert_masks) {
            out.extend_from_slice(&norm(p[0]).to_le_bytes());
            out.extend_from_slice(&norm(p[1]).to_le_bytes());
            out.extend_from_slice(&norm(p[2]).to_le_bytes());
            out.extend_from_slice(&norm(m).to_le_bytes());
        }
        for t in &self.triangles {
            out.extend_from_slice(&(t[0] as u64).to_le_bytes());
            out.extend_from_slice(&(t[1] as u64).to_le_bytes());
            out.extend_from_slice(&(t[2] as u64).to_le_bytes());
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct SculptHistory {
    undo: Vec<SculptMesh>,
    redo: Vec<SculptMesh>,
    cap: usize,
}

impl SculptHistory {
    #[must_use]
    pub fn new(cap: usize) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            cap: cap.max(1),
        }
    }

    pub fn push_before(&mut self, before: &SculptMesh) {
        if self.undo.len() == self.cap {
            self.undo.remove(0);
        }
        self.undo.push(before.clone());
        self.redo.clear();
    }

    pub fn undo(&mut self, current: &mut SculptMesh) -> bool {
        if let Some(prev) = self.undo.pop() {
            self.redo.push(current.clone());
            *current = prev;
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self, current: &mut SculptMesh) -> bool {
        if let Some(next) = self.redo.pop() {
            self.undo.push(current.clone());
            *current = next;
            true
        } else {
            false
        }
    }
}
