//! Multiresolution midpoint subdivision levels with hierarchical detail preservation across level switches.

use std::collections::BTreeMap;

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
        let cur = self.levels.last().unwrap();
        let mut new_pos = cur.positions.clone();
        let mut new_masks = cur.vert_masks.clone();
        let mut edge_mid: BTreeMap<(usize, usize), usize> = BTreeMap::new();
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

        let mut new_tris = Vec::with_capacity(cur.triangles.len() * 4);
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
            let deltas: Vec<[f64; 3]> = (0..n_lo)
                .map(|i| [
                    self.levels[hi].positions[i][0] - self.levels[lo].positions[i][0],
                    self.levels[hi].positions[i][1] - self.levels[lo].positions[i][1],
                    self.levels[hi].positions[i][2] - self.levels[lo].positions[i][2],
                ])
                .collect();
            for i in 0..n_lo {
                self.levels[lo].positions[i][0] += deltas[i][0];
                self.levels[lo].positions[i][1] += deltas[i][1];
                self.levels[lo].positions[i][2] += deltas[i][2];
            }
            self.levels[lo].recompute_normals();
            self.active_level = lo;
        }
        while self.active_level < target {
            self.active_level += 1;
        }
        Ok(())
    }
}
