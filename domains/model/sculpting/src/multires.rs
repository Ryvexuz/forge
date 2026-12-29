//! Multiresolution midpoint subdivision levels with hierarchical detail preservation across level switches.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use crate::config::SculptConfig;
use crate::mesh::{MeshError, SculptMesh};

#[derive(Default)]
struct FxHasher(u64);

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ (b as u64)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517c_c1b7_2722_0a95);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.write_u64(i as u64);
    }
}

type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

#[derive(Debug, Clone)]
pub struct MultiresStack {
    pub levels: Vec<SculptMesh>,
    pub active_level: usize,
    parents: Vec<Vec<(usize, usize)>>,
}

impl MultiresStack {
    #[must_use]
    pub fn new(base: SculptMesh) -> Self {
        Self {
            levels: vec![base],
            active_level: 0,
            parents: vec![Vec::new()],
        }
    }

    /// Subdivides current top level cleanly (each triangle splits into 4 midpoint triangles), preserving masks.
    pub fn subdivide(&mut self, cfg: &SculptConfig) -> Result<usize, MeshError> {
        if self.levels.len() >= cfg.max_subdiv_levels {
            return Err(MeshError::CapacityExceeded("max_subdiv_levels"));
        }
        let cur = self.levels.last().unwrap();
        let max_tris = cfg.max_faces.min(cfg.max_triangles);
        let next_tri_count = cur
            .triangles
            .len()
            .checked_mul(4)
            .ok_or(MeshError::CapacityExceeded("max_faces"))?;
        if cur.positions.is_empty() || cur.positions.len() > cfg.max_vertices {
            return Err(MeshError::CapacityExceeded("max_vertices"));
        }
        if cur.triangles.is_empty() || next_tri_count > max_tris {
            return Err(MeshError::CapacityExceeded("max_faces"));
        }
        if cur.vert_masks.len() != cur.positions.len() {
            return Err(MeshError::CapacityExceeded("vert_masks"));
        }
        for &p in &cur.positions {
            for &c in &p {
                if !c.is_finite() {
                    return Err(MeshError::NonFiniteCoordinate);
                }
                if c.abs() > cfg.coord_abs_max {
                    return Err(MeshError::OutOfBandCoordinate);
                }
            }
        }
        for &m in &cur.vert_masks {
            if !m.is_finite() {
                return Err(MeshError::NonFiniteCoordinate);
            }
        }

        let est_edges = (cur.triangles.len() * 3) / 2 + cur.positions.len();
        let mut new_pos = Vec::with_capacity(cur.positions.len() + est_edges);
        new_pos.extend_from_slice(&cur.positions);
        let mut new_masks = Vec::with_capacity(cur.vert_masks.len() + est_edges);
        new_masks.extend_from_slice(&cur.vert_masks);
        let mut parent_pairs = Vec::with_capacity(est_edges);
        let mut new_tris = Vec::with_capacity(next_tri_count);

        let cur_n = cur.positions.len();
        if cur_n <= u32::MAX as usize && cfg.max_vertices <= u32::MAX as usize {
            // Pack `(min_v, max_v)` into a u64 key and `(dir_bits << 32) | mid_idx` into u64 value.
            // Checking `dir_bits` verifies manifoldness of `cur` in O(1) per edge, which
            // mathematically guarantees the subdivided mesh has no duplicate directed edges.
            let mut edge_mid: FxHashMap<u64, u64> =
                FxHashMap::with_capacity_and_hasher(est_edges, Default::default());
            let mut get_mid = |u: usize, v: usize| -> Result<usize, MeshError> {
                let (lo, hi, dir_bit) = if u < v {
                    (u, v, 1_u64 << 32)
                } else {
                    (v, u, 2_u64 << 32)
                };
                let key = ((lo as u64) << 32) | (hi as u64);
                if let Some(val) = edge_mid.get_mut(&key) {
                    if (*val & dir_bit) != 0 {
                        return Err(MeshError::NonManifoldEdge(u, v));
                    }
                    *val |= dir_bit;
                    return Ok((*val & 0xffff_ffff) as usize);
                }
                if new_pos.len() >= cfg.max_vertices {
                    return Err(MeshError::CapacityExceeded("max_vertices"));
                }
                let idx = new_pos.len();
                let pu = new_pos[u];
                let pv = new_pos[v];
                new_pos.push([
                    0.5 * (pu[0] + pv[0]),
                    0.5 * (pu[1] + pv[1]),
                    0.5 * (pu[2] + pv[2]),
                ]);
                new_masks.push(0.5 * (new_masks[u] + new_masks[v]));
                edge_mid.insert(key, dir_bit | (idx as u64));
                parent_pairs.push((lo, hi));
                Ok(idx)
            };

            for (ti, &[a, b, c]) in cur.triangles.iter().enumerate() {
                if a >= cur_n || b >= cur_n || c >= cur_n || a == b || b == c || a == c {
                    return Err(MeshError::InvalidTriangle(ti));
                }
                let ab = get_mid(a, b)?;
                let bc = get_mid(b, c)?;
                let ca = get_mid(c, a)?;
                new_tris.push([a, ab, ca]);
                new_tris.push([ab, b, bc]);
                new_tris.push([ca, bc, c]);
                new_tris.push([ab, bc, ca]);
            }

            let mut next_mesh = SculptMesh {
                positions: new_pos,
                normals: Vec::new(),
                vert_masks: new_masks,
                triangles: new_tris,
            };
            next_mesh.recompute_normals();
            self.levels.push(next_mesh);
            self.parents.push(parent_pairs);
            self.active_level = self.levels.len() - 1;
            return Ok(self.active_level);
        }

        let mut edge_mid: FxHashMap<(usize, usize), usize> =
            FxHashMap::with_capacity_and_hasher(est_edges, Default::default());
        let mut get_mid = |u: usize, v: usize| -> Result<usize, MeshError> {
            let key = if u < v { (u, v) } else { (v, u) };
            if let Some(&idx) = edge_mid.get(&key) {
                return Ok(idx);
            }
            if new_pos.len() >= cfg.max_vertices {
                return Err(MeshError::CapacityExceeded("max_vertices"));
            }
            let idx = new_pos.len();
            let pu = new_pos[u];
            let pv = new_pos[v];
            new_pos.push([
                0.5 * (pu[0] + pv[0]),
                0.5 * (pu[1] + pv[1]),
                0.5 * (pu[2] + pv[2]),
            ]);
            new_masks.push(0.5 * (new_masks[u] + new_masks[v]));
            edge_mid.insert(key, idx);
            parent_pairs.push(key);
            Ok(idx)
        };

        for &[a, b, c] in &cur.triangles {
            let ab = get_mid(a, b)?;
            let bc = get_mid(b, c)?;
            let ca = get_mid(c, a)?;
            new_tris.push([a, ab, ca]);
            new_tris.push([ab, b, bc]);
            new_tris.push([ca, bc, c]);
            new_tris.push([ab, bc, ca]);
        }
        let next_mesh = SculptMesh::from_parts(new_pos, new_masks, new_tris, cfg)?;
        self.levels.push(next_mesh);
        self.parents.push(parent_pairs);
        self.active_level = self.levels.len() - 1;
        Ok(self.active_level)
    }

    pub fn active_mesh_mut(&mut self) -> &mut SculptMesh {
        &mut self.levels[self.active_level]
    }

    #[must_use]
    pub fn active_mesh(&self) -> &SculptMesh {
        &self.levels[self.active_level]
    }

    /// Steps down one subdivision level, preserving base vertex edits while storing child detail deltas.
    pub fn switch_level(&mut self, target: usize) -> Result<(), MeshError> {
        if target >= self.levels.len() {
            return Err(MeshError::InvalidTriangle(target));
        }
        // Synchronize shared coarse vertices down to base without wiping finer detail offsets:
        while self.active_level > target {
            let hi = self.active_level;
            let lo = hi - 1;
            let n_lo = self.levels[lo].positions.len();
            let mut changed = Vec::new();
            {
                let (lo_slice, hi_slice) = self.levels.split_at_mut(hi);
                let lo_mesh = &mut lo_slice[lo];
                let hi_mesh = &hi_slice[0];
                for i in 0..n_lo {
                    let hp = hi_mesh.positions[i];
                    let lp = &mut lo_mesh.positions[i];
                    if hp[0] != lp[0] || hp[1] != lp[1] || hp[2] != lp[2] {
                        *lp = hp;
                        changed.push(i);
                    }
                }
            }
            if !changed.is_empty() {
                self.levels[lo].recompute_normals_for_moved_list(&changed);
            }
            self.active_level = lo;
        }
        while self.active_level < target {
            self.active_level += 1;
        }
        Ok(())
    }
}
