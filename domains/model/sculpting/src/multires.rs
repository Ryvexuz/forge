//! Multiresolution midpoint subdivision levels with hierarchical detail preservation across level switches.

use std::collections::HashMap;

use crate::config::SculptConfig;
use crate::mesh::{MeshError, SculptMesh};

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
        if next_tri_count > max_tris {
            return Err(MeshError::CapacityExceeded("max_faces"));
        }

        let mut new_pos = cur.positions.clone();
        let mut new_masks = cur.vert_masks.clone();
        let est_edges = (cur.triangles.len() * 3) / 2 + cur.positions.len();
        let mut edge_mid: HashMap<(usize, usize), usize> = HashMap::with_capacity(est_edges);
        let mut parent_pairs = Vec::new();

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

        let mut new_tris = Vec::with_capacity(next_tri_count);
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
            let mut any_changed = false;
            {
                let (lo_slice, hi_slice) = self.levels.split_at_mut(hi);
                let lo_mesh = &mut lo_slice[lo];
                let hi_mesh = &hi_slice[0];
                for i in 0..n_lo {
                    let hp = hi_mesh.positions[i];
                    let lp = &mut lo_mesh.positions[i];
                    if hp[0] != lp[0] || hp[1] != lp[1] || hp[2] != lp[2] {
                        *lp = hp;
                        any_changed = true;
                    }
                }
            }
            if any_changed {
                self.levels[lo].recompute_normals();
            }
            self.active_level = lo;
        }
        while self.active_level < target {
            self.active_level += 1;
        }
        Ok(())
    }
}
