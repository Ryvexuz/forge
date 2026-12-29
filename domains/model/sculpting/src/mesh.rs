//! Validated manifold triangle mesh with per-vertex attributes, spatial chunk partitioning,
//! canonical snapshot bytes, and compact chunk-delta + snapshot undo history.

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
        let max_tris = cfg.max_faces.min(cfg.max_triangles);
        if triangles.is_empty() || triangles.len() > max_tris {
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

        if positions.len() <= u32::MAX as usize {
            let mut dir_edges = Vec::with_capacity(triangles.len() * 3);
            for (ti, &tri) in triangles.iter().enumerate() {
                let [a, b, c] = tri;
                if a >= positions.len()
                    || b >= positions.len()
                    || c >= positions.len()
                    || a == b
                    || b == c
                    || a == c
                {
                    return Err(MeshError::InvalidTriangle(ti));
                }
                for (u, v) in [(a, b), (b, c), (c, a)] {
                    dir_edges.push(((u as u64) << 32) | (v as u64));
                }
            }
            dir_edges.sort_unstable();
            for pair in dir_edges.windows(2) {
                if pair[0] == pair[1] {
                    let u = (pair[0] >> 32) as usize;
                    let v = (pair[0] & 0xffff_ffff) as usize;
                    return Err(MeshError::NonManifoldEdge(u, v));
                }
            }
        } else {
            let mut dir_edges: BTreeMap<(usize, usize), usize> = BTreeMap::new();
            for (ti, &tri) in triangles.iter().enumerate() {
                let [a, b, c] = tri;
                if a >= positions.len()
                    || b >= positions.len()
                    || c >= positions.len()
                    || a == b
                    || b == c
                    || a == c
                {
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
        }

        let mut mesh = Self {
            positions,
            normals: Vec::new(),
            vert_masks,
            triangles,
        };
        mesh.recompute_normals();
        Ok(mesh)
    }

    pub fn recompute_normals(&mut self) {
        self.normals.clear();
        self.normals.resize(self.positions.len(), [0.0, 0.0, 0.0]);
        let positions = &self.positions;
        let normals = &mut self.normals;
        for &[a, b, c] in &self.triangles {
            let pa = positions[a];
            let pb = positions[b];
            let pc = positions[c];
            let e1 = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
            let e2 = [pc[0] - pa[0], pc[1] - pa[1], pc[2] - pa[2]];
            let cr = [
                e1[1] * e2[2] - e1[2] * e2[1],
                e1[2] * e2[0] - e1[0] * e2[2],
                e1[0] * e2[1] - e1[1] * e2[0],
            ];
            normals[a][0] += cr[0];
            normals[a][1] += cr[1];
            normals[a][2] += cr[2];
            normals[b][0] += cr[0];
            normals[b][1] += cr[1];
            normals[b][2] += cr[2];
            normals[c][0] += cr[0];
            normals[c][1] += cr[1];
            normals[c][2] += cr[2];
        }
        for n in normals.iter_mut() {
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

    /// Recomputes normals bit-identically to [`Self::recompute_normals`] when only the
    /// vertices in `moved_verts` changed position since normals were last computed.
    pub fn recompute_normals_for_moved_list(&mut self, moved_verts: &[usize]) {
        if moved_verts.is_empty() {
            return;
        }
        let n = self.positions.len();
        if self.normals.len() != n || moved_verts.len().saturating_mul(4) >= n {
            self.recompute_normals();
            return;
        }
        let positions = &self.positions;
        let normals = &mut self.normals;
        let triangles = &self.triangles;

        // Ultra-fast path for a single moved vertex (e.g. localized coarse multires edit):
        // avoids allocating an O(n) byte mask and skips 99%+ of triangles via a range check.
        if moved_verts.len() == 1 {
            let v = moved_verts[0];
            let mut dirty = Vec::with_capacity(16);
            dirty.push(v);
            for &[a, b, c] in triangles {
                if a == v || b == v || c == v {
                    dirty.push(a);
                    dirty.push(b);
                    dirty.push(c);
                }
            }
            dirty.sort_unstable();
            dirty.dedup();
            let min_v = dirty[0];
            let span = dirty[dirty.len() - 1] - min_v;
            for &vi in &dirty {
                normals[vi] = [0.0, 0.0, 0.0];
            }
            for &[a, b, c] in triangles {
                let in_a = a.wrapping_sub(min_v) <= span;
                let in_b = b.wrapping_sub(min_v) <= span;
                let in_c = c.wrapping_sub(min_v) <= span;
                if !(in_a || in_b || in_c) {
                    continue;
                }
                let ha = in_a && dirty.contains(&a);
                let hb = in_b && dirty.contains(&b);
                let hc = in_c && dirty.contains(&c);
                if !(ha || hb || hc) {
                    continue;
                }
                let pa = positions[a];
                let pb = positions[b];
                let pc = positions[c];
                let e1 = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
                let e2 = [pc[0] - pa[0], pc[1] - pa[1], pc[2] - pa[2]];
                let cr = [
                    e1[1] * e2[2] - e1[2] * e2[1],
                    e1[2] * e2[0] - e1[0] * e2[2],
                    e1[0] * e2[1] - e1[1] * e2[0],
                ];
                if ha {
                    normals[a][0] += cr[0];
                    normals[a][1] += cr[1];
                    normals[a][2] += cr[2];
                }
                if hb {
                    normals[b][0] += cr[0];
                    normals[b][1] += cr[1];
                    normals[b][2] += cr[2];
                }
                if hc {
                    normals[c][0] += cr[0];
                    normals[c][1] += cr[1];
                    normals[c][2] += cr[2];
                }
            }
            for &vi in &dirty {
                let norm = &mut normals[vi];
                let l = (norm[0] * norm[0] + norm[1] * norm[1] + norm[2] * norm[2]).sqrt();
                if l > 1e-15 {
                    norm[0] /= l;
                    norm[1] /= l;
                    norm[2] /= l;
                } else {
                    *norm = [0.0, 1.0, 0.0];
                }
            }
            return;
        }

        // General sparse path: bit 1 = moved, bit 2 = needs normal recomputation.
        let mut flags = vec![0u8; n];
        for &v in moved_verts {
            flags[v] = 3;
        }
        for &[a, b, c] in triangles {
            if ((flags[a] | flags[b] | flags[c]) & 1) != 0 {
                flags[a] |= 2;
                flags[b] |= 2;
                flags[c] |= 2;
            }
        }
        let mut dirty = Vec::with_capacity(moved_verts.len() * 2);
        for (vi, &f) in flags.iter().enumerate() {
            if (f & 2) != 0 {
                normals[vi] = [0.0, 0.0, 0.0];
                dirty.push(vi);
            }
        }
        for &[a, b, c] in triangles {
            let fa = flags[a] & 2;
            let fb = flags[b] & 2;
            let fc = flags[c] & 2;
            if (fa | fb | fc) == 0 {
                continue;
            }
            let pa = positions[a];
            let pb = positions[b];
            let pc = positions[c];
            let e1 = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
            let e2 = [pc[0] - pa[0], pc[1] - pa[1], pc[2] - pa[2]];
            let cr = [
                e1[1] * e2[2] - e1[2] * e2[1],
                e1[2] * e2[0] - e1[0] * e2[2],
                e1[0] * e2[1] - e1[1] * e2[0],
            ];
            if fa != 0 {
                normals[a][0] += cr[0];
                normals[a][1] += cr[1];
                normals[a][2] += cr[2];
            }
            if fb != 0 {
                normals[b][0] += cr[0];
                normals[b][1] += cr[1];
                normals[b][2] += cr[2];
            }
            if fc != 0 {
                normals[c][0] += cr[0];
                normals[c][1] += cr[1];
                normals[c][2] += cr[2];
            }
        }
        for &vi in &dirty {
            let norm = &mut normals[vi];
            let l = (norm[0] * norm[0] + norm[1] * norm[1] + norm[2] * norm[2]).sqrt();
            if l > 1e-15 {
                norm[0] /= l;
                norm[1] /= l;
                norm[2] /= l;
            } else {
                *norm = [0.0, 1.0, 0.0];
            }
        }
    }

    /// Generates an indexed `nx * nz` planar heightfield quad grid split cleanly into `2 * nx * nz` triangles.
    pub fn planar_grid(nx: usize, nz: usize, span: f64, cfg: &SculptConfig) -> Result<Self, MeshError> {
        if nx == 0 || nz == 0 || !span.is_finite() || span <= 0.0 {
            return Err(MeshError::InvalidTriangle(0));
        }
        if span * 0.5 > cfg.coord_abs_max {
            return Err(MeshError::OutOfBandCoordinate);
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
        if nf > cfg.max_faces.min(cfg.max_triangles) {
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
        Ok(Self {
            positions,
            normals: vec![[0.0, 1.0, 0.0]; nv],
            vert_masks: vec![1.0; nv],
            triangles,
        })
    }

    /// Counts open boundary half-edges and checks manifold invariants.
    pub fn boundary_edge_count(&self) -> Result<usize, MeshError> {
        const MAX_PACKED_VERT: usize = 1_usize << 31;
        if self.positions.len() < MAX_PACKED_VERT
            && self
                .triangles
                .iter()
                .all(|&[a, b, c]| a < MAX_PACKED_VERT && b < MAX_PACKED_VERT && c < MAX_PACKED_VERT)
        {
            let mut edges = Vec::with_capacity(self.triangles.len() * 3);
            for (ti, &[a, b, c]) in self.triangles.iter().enumerate() {
                if a == b || b == c || a == c {
                    return Err(MeshError::InvalidTriangle(ti));
                }
                for (u, v) in [(a, b), (b, c), (c, a)] {
                    let (lo, hi, dir) = if u < v { (u, v, 0_u64) } else { (v, u, 1_u64) };
                    edges.push(((lo as u64) << 33) | ((hi as u64) << 1) | dir);
                }
            }
            edges.sort_unstable();
            let mut open = 0_usize;
            let mut i = 0_usize;
            let len = edges.len();
            while i < len {
                let e = edges[i];
                if i + 1 < len && edges[i + 1] == e {
                    let lo = (e >> 33) as usize;
                    let hi = ((e >> 1) & 0xffff_ffff) as usize;
                    let (u, v) = if (e & 1) == 0 { (lo, hi) } else { (hi, lo) };
                    return Err(MeshError::NonManifoldEdge(u, v));
                }
                let undir = e >> 1;
                if i + 1 < len && (edges[i + 1] >> 1) == undir {
                    // Paired opposite half-edges; check if a third duplicate follows.
                    if i + 2 < len && edges[i + 2] == edges[i + 1] {
                        let e2 = edges[i + 1];
                        let lo = (e2 >> 33) as usize;
                        let hi = ((e2 >> 1) & 0xffff_ffff) as usize;
                        let (u, v) = if (e2 & 1) == 0 { (lo, hi) } else { (hi, lo) };
                        return Err(MeshError::NonManifoldEdge(u, v));
                    }
                    i += 2;
                } else {
                    open += 1;
                    i += 1;
                }
            }
            return Ok(open);
        }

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

    pub fn reserve_extra(&mut self, extra_verts: usize, extra_tris: usize) {
        self.positions.reserve(extra_verts);
        self.normals.reserve(extra_verts);
        self.vert_masks.reserve(extra_verts);
        self.triangles.reserve(extra_tris);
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

/// One spatial cell in a [`ChunkGrid`] owning a disjoint subset of mesh vertices and
/// all triangles incident to any vertex it owns.
#[derive(Debug, Clone)]
pub struct SculptChunk {
    pub id: usize,
    pub aabb_min: [f64; 3],
    pub aabb_max: [f64; 3],
    pub vert_indices: Vec<u32>,
    pub gpu_vert_spans: Vec<(u32, u32)>,
    pub incident_tris: Vec<u32>,
    pub neighbor_chunks: Vec<usize>,
}

impl SculptChunk {
    /// Squared distance from `point` to this chunk's axis-aligned bounding box.
    #[must_use]
    pub fn dist_sq_to_aabb(&self, point: [f64; 3]) -> f64 {
        let mut d2 = 0.0_f64;
        for k in 0..3 {
            if point[k] < self.aabb_min[k] {
                let d = self.aabb_min[k] - point[k];
                d2 += d * d;
            } else if point[k] > self.aabb_max[k] {
                let d = point[k] - self.aabb_max[k];
                d2 += d * d;
            }
        }
        d2
    }

    pub fn refresh_aabb(&mut self, positions: &[[f64; 3]]) {
        if self.vert_indices.is_empty() {
            self.aabb_min = [0.0; 3];
            self.aabb_max = [0.0; 3];
            return;
        }
        let mut lo = [f64::INFINITY; 3];
        let mut hi = [f64::NEG_INFINITY; 3];
        for &vi in &self.vert_indices {
            let p = positions[vi as usize];
            for k in 0..3 {
                lo[k] = lo[k].min(p[k]);
                hi[k] = hi[k].max(p[k]);
            }
        }
        self.aabb_min = lo;
        self.aabb_max = hi;
    }
}

/// Spatial `cols x rows` chunk partition for O(local) brush evaluation, normal updates,
/// GPU partial buffer uploads, and local dynamic-topology queries on 5M+ polygon meshes.
#[derive(Debug, Clone)]
pub struct ChunkGrid {
    pub chunks: Vec<SculptChunk>,
    pub vert_chunk: Vec<u32>,
    pub cols: usize,
    pub rows: usize,
}

impl ChunkGrid {
    /// Partitions `mesh` into `cols x rows` spatial XZ chunks (defaulting to `32 x 32` for large meshes).
    #[must_use]
    pub fn from_mesh(mesh: &SculptMesh, cols: usize, rows: usize) -> Self {
        let cols = cols.max(1);
        let rows = rows.max(1);
        let n_chunks = cols * rows;

        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_z = f64::INFINITY;
        let mut max_z = f64::NEG_INFINITY;
        for &p in &mesh.positions {
            min_x = min_x.min(p[0]);
            max_x = max_x.max(p[0]);
            min_z = min_z.min(p[2]);
            max_z = max_z.max(p[2]);
        }
        let span_x = (max_x - min_x).max(1e-9);
        let span_z = (max_z - min_z).max(1e-9);

        let mut chunks: Vec<SculptChunk> = (0..n_chunks)
            .map(|id| SculptChunk {
                id,
                aabb_min: [f64::INFINITY; 3],
                aabb_max: [f64::NEG_INFINITY; 3],
                vert_indices: Vec::new(),
                gpu_vert_spans: Vec::new(),
                incident_tris: Vec::new(),
                neighbor_chunks: Vec::new(),
            })
            .collect();

        let mut vert_chunk = Vec::with_capacity(mesh.positions.len());
        for (vi, &p) in mesh.positions.iter().enumerate() {
            let fx = ((p[0] - min_x) / span_x).clamp(0.0, 0.999_999_999);
            let fz = ((p[2] - min_z) / span_z).clamp(0.0, 0.999_999_999);
            let cx = (fx * cols as f64) as usize;
            let cz = (fz * rows as f64) as usize;
            let cid = cz * cols + cx;
            vert_chunk.push(cid as u32);
            let ch = &mut chunks[cid];
            ch.vert_indices.push(vi as u32);
            for k in 0..3 {
                ch.aabb_min[k] = ch.aabb_min[k].min(p[k]);
                ch.aabb_max[k] = ch.aabb_max[k].max(p[k]);
            }
        }

        for ch in &mut chunks {
            if ch.vert_indices.is_empty() {
                ch.aabb_min = [0.0; 3];
                ch.aabb_max = [0.0; 3];
            } else {
                ch.gpu_vert_spans = coalesce_sorted_indices(&ch.vert_indices);
            }
        }

        for (ti, &[a, b, c]) in mesh.triangles.iter().enumerate() {
            let ca = vert_chunk[a] as usize;
            let cb = vert_chunk[b] as usize;
            let cc = vert_chunk[c] as usize;
            let ti32 = ti as u32;
            chunks[ca].incident_tris.push(ti32);
            if cb != ca {
                chunks[cb].incident_tris.push(ti32);
            }
            if cc != ca && cc != cb {
                chunks[cc].incident_tris.push(ti32);
            }
            if ca != cb || cb != cc || ca != cc {
                let cs = [ca, cb, cc];
                for &c0 in &cs {
                    for &c1 in &cs {
                        if c0 != c1 && !chunks[c0].neighbor_chunks.contains(&c1) {
                            chunks[c0].neighbor_chunks.push(c1);
                        }
                    }
                }
            }
        }

        Self {
            chunks,
            vert_chunk,
            cols,
            rows,
        }
    }

    #[must_use]
    pub fn default_for_mesh(mesh: &SculptMesh) -> Self {
        let side = if mesh.triangles.len() >= 100_000 { 32 } else { 8 };
        Self::from_mesh(mesh, side, side)
    }

    /// Recomputes vertex normals (and AABBs for displaced chunks) ONLY across `displaced_chunks`
    /// and their immediate 1-ring boundary neighbor chunks. Returns `(all_normal_chunks, coalesced_gpu_spans)`.
    pub fn recompute_normals_for_dirty_chunks(
        &mut self,
        mesh: &mut SculptMesh,
        displaced_chunks: &[usize],
    ) -> (Vec<usize>, Vec<(u32, u32)>) {
        if displaced_chunks.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let mut is_displaced = vec![false; self.chunks.len()];
        let mut is_normal_dirty = vec![false; self.chunks.len()];
        let mut normal_chunks = Vec::with_capacity(displaced_chunks.len() * 4);

        for &cid in displaced_chunks {
            if !is_displaced[cid] {
                is_displaced[cid] = true;
            }
            if !is_normal_dirty[cid] {
                is_normal_dirty[cid] = true;
                normal_chunks.push(cid);
            }
            for &nbr in &self.chunks[cid].neighbor_chunks {
                if !is_normal_dirty[nbr] {
                    is_normal_dirty[nbr] = true;
                    normal_chunks.push(nbr);
                }
            }
        }

        for &cid in &normal_chunks {
            let ch = &mut self.chunks[cid];
            if is_displaced[cid] {
                ch.refresh_aabb(&mesh.positions);
            }
            for &vi in &ch.vert_indices {
                mesh.normals[vi as usize] = [0.0, 0.0, 0.0];
            }
            for &ti in &ch.incident_tris {
                let [a, b, c] = mesh.triangles[ti as usize];
                let pa = mesh.positions[a];
                let pb = mesh.positions[b];
                let pc = mesh.positions[c];
                let e1 = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
                let e2 = [pc[0] - pa[0], pc[1] - pa[1], pc[2] - pa[2]];
                let cr = [
                    e1[1] * e2[2] - e1[2] * e2[1],
                    e1[2] * e2[0] - e1[0] * e2[2],
                    e1[0] * e2[1] - e1[1] * e2[0],
                ];
                if self.vert_chunk[a] as usize == cid {
                    mesh.normals[a][0] += cr[0];
                    mesh.normals[a][1] += cr[1];
                    mesh.normals[a][2] += cr[2];
                }
                if self.vert_chunk[b] as usize == cid {
                    mesh.normals[b][0] += cr[0];
                    mesh.normals[b][1] += cr[1];
                    mesh.normals[b][2] += cr[2];
                }
                if self.vert_chunk[c] as usize == cid {
                    mesh.normals[c][0] += cr[0];
                    mesh.normals[c][1] += cr[1];
                    mesh.normals[c][2] += cr[2];
                }
            }
            for &vi in &ch.vert_indices {
                let n = &mut mesh.normals[vi as usize];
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

        let spans = self.coalesced_spans_for_chunks(&normal_chunks);
        (normal_chunks, spans)
    }

    /// Recomputes normals ONLY for vertices in `displaced_verts` and their immediate 1-ring
    /// neighbors within `displaced_chunks` + 1-ring neighbor chunks, returning the exact same
    /// `normal_chunks` list for undo plus tight GPU vertex spans covering only changed vertices.
    pub(crate) fn recompute_normals_for_displaced_verts(
        &mut self,
        mesh: &mut SculptMesh,
        displaced_chunks: &[usize],
        displaced_verts: &[VertexDelta],
    ) -> (Vec<usize>, Vec<(u32, u32)>) {
        if displaced_chunks.is_empty() || displaced_verts.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let mut chunk_flags = vec![0u8; self.chunks.len()];
        let mut normal_chunks = Vec::with_capacity(displaced_chunks.len() * 4);

        for &cid in displaced_chunks {
            chunk_flags[cid] |= 1;
            if (chunk_flags[cid] & 2) == 0 {
                chunk_flags[cid] |= 2;
                normal_chunks.push(cid);
            }
            for &nbr in &self.chunks[cid].neighbor_chunks {
                if (chunk_flags[nbr] & 2) == 0 {
                    chunk_flags[nbr] |= 2;
                    normal_chunks.push(nbr);
                }
            }
        }

        let mut min_v = usize::MAX;
        let mut max_v = 0_usize;
        for &cid in &normal_chunks {
            let ch = &mut self.chunks[cid];
            if (chunk_flags[cid] & 1) != 0 {
                ch.refresh_aabb(&mesh.positions);
            }
            if let (Some(&(s0, _)), Some(&(s1, l1))) =
                (ch.gpu_vert_spans.first(), ch.gpu_vert_spans.last())
            {
                min_v = min_v.min(s0 as usize);
                max_v = max_v.max((s1 + l1) as usize);
            }
        }
        if min_v >= max_v {
            return (normal_chunks, Vec::new());
        }
        let span = max_v - min_v;
        // Fall back to full dirty-chunk recomputation if vertex indices are widely scattered.
        if span > 1_048_576 {
            return self.recompute_normals_for_dirty_chunks(mesh, displaced_chunks);
        }

        // bit 1 = moved, bit 2 = needs normal recomputation & GPU upload
        let mut flags = vec![0u8; span];
        for vd in displaced_verts {
            let vi = vd.index as usize;
            if vi >= min_v && vi < max_v {
                flags[vi - min_v] = 3;
            }
        }

        let triangles = &mesh.triangles;
        for &cid in displaced_chunks {
            for &ti in &self.chunks[cid].incident_tris {
                let [a, b, c] = triangles[ti as usize];
                if a < min_v || a >= max_v || b < min_v || b >= max_v || c < min_v || c >= max_v {
                    return self.recompute_normals_for_dirty_chunks(mesh, displaced_chunks);
                }
                let fa = flags[a - min_v];
                let fb = flags[b - min_v];
                let fc = flags[c - min_v];
                if ((fa | fb | fc) & 1) != 0 {
                    flags[a - min_v] = fa | 2;
                    flags[b - min_v] = fb | 2;
                    flags[c - min_v] = fc | 2;
                }
            }
        }

        let positions = &mesh.positions;
        let normals = &mut mesh.normals;
        let vert_chunk = &self.vert_chunk;
        let mut dirty_verts: Vec<u32> = Vec::with_capacity(displaced_verts.len() + 2048);

        for &cid in &normal_chunks {
            let ch = &self.chunks[cid];
            let start_len = dirty_verts.len();
            for &vi in &ch.vert_indices {
                let idx = vi as usize;
                if (flags[idx - min_v] & 2) != 0 {
                    normals[idx] = [0.0, 0.0, 0.0];
                    dirty_verts.push(vi);
                }
            }
            if dirty_verts.len() == start_len {
                continue;
            }
            let cid_u32 = cid as u32;
            for &ti in &ch.incident_tris {
                let [a, b, c] = triangles[ti as usize];
                let fa = if a >= min_v && a < max_v {
                    flags[a - min_v] & 2
                } else {
                    0
                };
                let fb = if b >= min_v && b < max_v {
                    flags[b - min_v] & 2
                } else {
                    0
                };
                let fc = if c >= min_v && c < max_v {
                    flags[c - min_v] & 2
                } else {
                    0
                };
                if (fa | fb | fc) == 0 {
                    continue;
                }
                let pa = positions[a];
                let pb = positions[b];
                let pc = positions[c];
                let e1 = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
                let e2 = [pc[0] - pa[0], pc[1] - pa[1], pc[2] - pa[2]];
                let cr = [
                    e1[1] * e2[2] - e1[2] * e2[1],
                    e1[2] * e2[0] - e1[0] * e2[2],
                    e1[0] * e2[1] - e1[1] * e2[0],
                ];
                if fa != 0 && vert_chunk[a] == cid_u32 {
                    normals[a][0] += cr[0];
                    normals[a][1] += cr[1];
                    normals[a][2] += cr[2];
                }
                if fb != 0 && vert_chunk[b] == cid_u32 {
                    normals[b][0] += cr[0];
                    normals[b][1] += cr[1];
                    normals[b][2] += cr[2];
                }
                if fc != 0 && vert_chunk[c] == cid_u32 {
                    normals[c][0] += cr[0];
                    normals[c][1] += cr[1];
                    normals[c][2] += cr[2];
                }
            }
            for &vi in &dirty_verts[start_len..] {
                let n = &mut normals[vi as usize];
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

        dirty_verts.sort_unstable();
        let spans = coalesce_sorted_indices(&dirty_verts);
        (normal_chunks, spans)
    }

    /// Recomputes normals ONLY on an explicit list of chunks (already including 1-ring).
    pub fn recompute_normals_on_chunks(
        &mut self,
        mesh: &mut SculptMesh,
        chunks: &[usize],
    ) -> Vec<(u32, u32)> {
        if chunks.is_empty() {
            return Vec::new();
        }
        for &cid in chunks {
            let ch = &mut self.chunks[cid];
            ch.refresh_aabb(&mesh.positions);
            for &vi in &ch.vert_indices {
                mesh.normals[vi as usize] = [0.0, 0.0, 0.0];
            }
            for &ti in &ch.incident_tris {
                let [a, b, c] = mesh.triangles[ti as usize];
                let pa = mesh.positions[a];
                let pb = mesh.positions[b];
                let pc = mesh.positions[c];
                let e1 = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
                let e2 = [pc[0] - pa[0], pc[1] - pa[1], pc[2] - pa[2]];
                let cr = [
                    e1[1] * e2[2] - e1[2] * e2[1],
                    e1[2] * e2[0] - e1[0] * e2[2],
                    e1[0] * e2[1] - e1[1] * e2[0],
                ];
                if self.vert_chunk[a] as usize == cid {
                    mesh.normals[a][0] += cr[0];
                    mesh.normals[a][1] += cr[1];
                    mesh.normals[a][2] += cr[2];
                }
                if self.vert_chunk[b] as usize == cid {
                    mesh.normals[b][0] += cr[0];
                    mesh.normals[b][1] += cr[1];
                    mesh.normals[b][2] += cr[2];
                }
                if self.vert_chunk[c] as usize == cid {
                    mesh.normals[c][0] += cr[0];
                    mesh.normals[c][1] += cr[1];
                    mesh.normals[c][2] += cr[2];
                }
            }
            for &vi in &ch.vert_indices {
                let n = &mut mesh.normals[vi as usize];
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
        self.coalesced_spans_for_chunks(chunks)
    }

    /// Recomputes vertex normals ONLY for an explicit small slice of vertex indices
    /// (e.g. the 1-ring of a dyntopo split/collapse), returning tight `(vi, 1)` GPU spans.
    pub fn recompute_normals_for_vertices(
        &self,
        mesh: &mut SculptMesh,
        verts: &[usize],
    ) -> Vec<(u32, u32)> {
        let mut unique_chunks: Vec<usize> = Vec::new();
        for &vi in verts {
            let cid = self.vert_chunk[vi] as usize;
            if !unique_chunks.contains(&cid) {
                unique_chunks.push(cid);
            }
            mesh.normals[vi] = [0.0, 0.0, 0.0];
        }
        for &cid in &unique_chunks {
            for &ti in &self.chunks[cid].incident_tris {
                let [a, b, c] = mesh.triangles[ti as usize];
                let hit_a = verts.contains(&a);
                let hit_b = verts.contains(&b);
                let hit_c = verts.contains(&c);
                if !(hit_a || hit_b || hit_c) {
                    continue;
                }
                let pa = mesh.positions[a];
                let pb = mesh.positions[b];
                let pc = mesh.positions[c];
                let e1 = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
                let e2 = [pc[0] - pa[0], pc[1] - pa[1], pc[2] - pa[2]];
                let cr = [
                    e1[1] * e2[2] - e1[2] * e2[1],
                    e1[2] * e2[0] - e1[0] * e2[2],
                    e1[0] * e2[1] - e1[1] * e2[0],
                ];
                if hit_a && self.vert_chunk[a] as usize == cid {
                    mesh.normals[a][0] += cr[0];
                    mesh.normals[a][1] += cr[1];
                    mesh.normals[a][2] += cr[2];
                }
                if hit_b && self.vert_chunk[b] as usize == cid {
                    mesh.normals[b][0] += cr[0];
                    mesh.normals[b][1] += cr[1];
                    mesh.normals[b][2] += cr[2];
                }
                if hit_c && self.vert_chunk[c] as usize == cid {
                    mesh.normals[c][0] += cr[0];
                    mesh.normals[c][1] += cr[1];
                    mesh.normals[c][2] += cr[2];
                }
            }
        }
        for &vi in verts {
            let n = &mut mesh.normals[vi];
            let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if l > 1e-15 {
                n[0] /= l;
                n[1] /= l;
                n[2] /= l;
            } else {
                *n = [0.0, 1.0, 0.0];
            }
        }
        let mut sorted: Vec<u32> = verts.iter().map(|&v| v as u32).collect();
        sorted.sort_unstable();
        sorted.dedup();
        coalesce_sorted_indices(&sorted)
    }

    #[must_use]
    pub fn coalesced_spans_for_chunks(&self, chunk_ids: &[usize]) -> Vec<(u32, u32)> {
        let mut raw = Vec::new();
        for &cid in chunk_ids {
            raw.extend_from_slice(&self.chunks[cid].gpu_vert_spans);
        }
        coalesce_spans(raw)
    }

    pub fn reserve_extra_verts(&mut self, extra_verts: usize) {
        self.vert_chunk.reserve(extra_verts);
    }

    /// Registers a newly appended vertex (e.g. from localized dyntopo split) into `cid`.
    pub fn register_new_vertex(&mut self, vi: usize, pos: [f64; 3], cid: usize) {
        if vi == self.vert_chunk.len() {
            self.vert_chunk.push(cid as u32);
        } else if vi < self.vert_chunk.len() {
            self.vert_chunk[vi] = cid as u32;
        }
        let ch = &mut self.chunks[cid];
        ch.vert_indices.push(vi as u32);
        let v32 = vi as u32;
        if let Some(last) = ch.gpu_vert_spans.last_mut()
            && last.0 + last.1 == v32
        {
            last.1 += 1;
        } else {
            ch.gpu_vert_spans.push((v32, 1));
        }
        for k in 0..3 {
            ch.aabb_min[k] = ch.aabb_min[k].min(pos[k]);
            ch.aabb_max[k] = ch.aabb_max[k].max(pos[k]);
        }
    }
}

#[must_use]
pub fn coalesce_sorted_indices(sorted: &[u32]) -> Vec<(u32, u32)> {
    if sorted.is_empty() {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let mut start = sorted[0];
    let mut len = 1_u32;
    for &idx in &sorted[1..] {
        if idx == start + len {
            len += 1;
        } else {
            spans.push((start, len));
            start = idx;
            len = 1;
        }
    }
    spans.push((start, len));
    spans
}

#[must_use]
pub fn coalesce_spans(mut raw: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    if raw.is_empty() {
        return raw;
    }
    raw.sort_unstable_by_key(|&(s, _)| s);
    let mut merged = Vec::with_capacity(raw.len());
    let mut cur = raw[0];
    for &(s, l) in &raw[1..] {
        let cur_end = cur.0 + cur.1;
        if s <= cur_end {
            let next_end = s + l;
            if next_end > cur_end {
                cur.1 = next_end - cur.0;
            }
        } else {
            merged.push(cur);
            cur = (s, l);
        }
    }
    merged.push(cur);
    merged
}

#[derive(Debug, Clone)]
pub struct VertexDelta {
    pub index: u32,
    pub old_pos: [f64; 3],
    pub new_pos: [f64; 3],
}

/// Compact per-dab undo/redo delta storing only displaced vertices and dirty normal chunk IDs.
#[derive(Debug, Clone)]
pub struct SculptDelta {
    pub verts: Vec<VertexDelta>,
    pub normal_chunks: Vec<usize>,
}

/// Bounded undo/redo stack using compact [`SculptDelta`] records for 5M+ polygon meshes.
#[derive(Debug, Clone)]
pub struct ChunkUndoHistory {
    undo: Vec<SculptDelta>,
    redo: Vec<SculptDelta>,
    cap: usize,
}

impl ChunkUndoHistory {
    #[must_use]
    pub fn new(cap: usize) -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            cap: cap.max(1),
        }
    }

    pub fn push_delta(&mut self, delta: SculptDelta) {
        if self.undo.len() == self.cap {
            self.undo.remove(0);
        }
        self.undo.push(delta);
        self.redo.clear();
    }

    #[must_use]
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    #[must_use]
    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    /// Reverts the most recent dab delta and returns dirty GPU vertex spans to re-upload.
    pub fn undo(&mut self, mesh: &mut SculptMesh, grid: &mut ChunkGrid) -> Option<Vec<(u32, u32)>> {
        let delta = self.undo.pop()?;
        for vd in &delta.verts {
            mesh.positions[vd.index as usize] = vd.old_pos;
        }
        let spans = grid.recompute_normals_on_chunks(mesh, &delta.normal_chunks);
        self.redo.push(delta);
        Some(spans)
    }

    /// Re-applies the most recently undone dab delta and returns dirty GPU vertex spans.
    pub fn redo(&mut self, mesh: &mut SculptMesh, grid: &mut ChunkGrid) -> Option<Vec<(u32, u32)>> {
        let delta = self.redo.pop()?;
        for vd in &delta.verts {
            mesh.positions[vd.index as usize] = vd.new_pos;
        }
        let spans = grid.recompute_normals_on_chunks(mesh, &delta.normal_chunks);
        self.undo.push(delta);
        Some(spans)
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
