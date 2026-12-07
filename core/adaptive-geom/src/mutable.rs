//! Spatial chunk-mapped mutable Cluster DAG for O(dirty chunks) incremental refitting.

use crate::cluster::SourceMesh;
use crate::dag::{ClusterDag, refit_parent_cluster_bounds};
use crate::quant::merge_bounding_spheres;
use crate::voxel::VoxelBrickLod;

/// Default spatial chunk grid resolution matching broadsword terrain/crash-sim chunks (`32 x 32`).
pub const DEFAULT_CHUNKS_X: u32 = 32;
pub const DEFAULT_CHUNKS_Z: u32 = 32;

/// Summary counts returned by `MutableClusterGrid::refit_dirty_chunks`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RefitStats {
    pub clusters_updated: usize,
    pub verts_updated: usize,
}

/// Owns a `SourceMesh`, its chunk-aligned `ClusterDag`, and a `(chunk_x, chunk_z)` index
/// allowing O(dirty chunks) leaf re-quantization and upward bound refitting.
#[derive(Clone, Debug)]
pub struct MutableClusterGrid {
    pub mesh: SourceMesh,
    pub dag: ClusterDag,
    pub chunks_x: u32,
    pub chunks_z: u32,
    pub chunk_to_clusters: Vec<Vec<usize>>,
}

impl MutableClusterGrid {
    /// Builds a `MutableClusterGrid` using the default `32 x 32` chunk layout.
    pub fn new(mesh: SourceMesh) -> Self {
        Self::with_chunks(mesh, DEFAULT_CHUNKS_X, DEFAULT_CHUNKS_Z)
    }

    /// Builds a `MutableClusterGrid` with an explicit `chunks_x x chunks_z` layout.
    pub fn with_chunks(mesh: SourceMesh, chunks_x: u32, chunks_z: u32) -> Self {
        let cx_cnt = chunks_x.max(1);
        let cz_cnt = chunks_z.max(1);
        let dag = ClusterDag::build_chunked(&mesh, cx_cnt, cz_cnt);

        let mut chunk_to_clusters = vec![Vec::new(); (cx_cnt as usize) * (cz_cnt as usize)];
        if let Some(level0) = dag.levels.first() {
            for &cid in &level0.cluster_ids {
                if let Some([cx, cz]) = dag.clusters[cid].chunk_coord
                    && cx < cx_cnt
                    && cz < cz_cnt
                {
                    let idx = (cz as usize) * (cx_cnt as usize) + (cx as usize);
                    chunk_to_clusters[idx].push(cid);
                }
            }
        }

        Self {
            mesh,
            dag,
            chunks_x: cx_cnt,
            chunks_z: cz_cnt,
            chunk_to_clusters,
        }
    }

    /// Returns leaf cluster IDs mapped to chunk `(cx, cz)`.
    pub fn clusters_in_chunk(&self, cx: u32, cz: u32) -> &[usize] {
        if cx >= self.chunks_x || cz >= self.chunks_z {
            return &[];
        }
        let idx = (cz as usize) * (self.chunks_x as usize) + (cx as usize);
        &self.chunk_to_clusters[idx]
    }

    /// Refits only the leaf clusters inside `dirty_chunks` from `new_positions` and `new_normals`,
    /// then propagates bounding spheres upward through ancestor groups in O(dirty chunks) time.
    pub fn refit_dirty_chunks(
        &mut self,
        dirty_chunks: &[[u32; 2]],
        new_positions: &[[f32; 3]],
        new_normals: &[[f32; 3]],
    ) -> RefitStats {
        if dirty_chunks.is_empty() {
            return RefitStats::default();
        }

        let mut unique_chunks = dirty_chunks.to_vec();
        unique_chunks.sort_unstable();
        unique_chunks.dedup();

        let mut stats = RefitStats::default();
        let mut cur_dirty_groups: Vec<usize> = Vec::new();
        let mut pos_buf: Vec<[f32; 3]> = Vec::with_capacity(128);
        let mut norm_buf: Vec<[f32; 3]> = Vec::with_capacity(128);

        for &[cx, cz] in &unique_chunks {
            if cx >= self.chunks_x || cz >= self.chunks_z {
                continue;
            }
            let chunk_idx = (cz as usize) * (self.chunks_x as usize) + (cx as usize);
            for &cid in &self.chunk_to_clusters[chunk_idx] {
                let cluster = &mut self.dag.clusters[cid];
                pos_buf.clear();
                norm_buf.clear();

                for (li, &src_vi) in cluster.source_vert_indices.iter().enumerate() {
                    let si = src_vi as usize;
                    let p = new_positions
                        .get(si)
                        .copied()
                        .unwrap_or_else(|| cluster.decode_vertex_pos(li));
                    let n = new_normals
                        .get(si)
                        .copied()
                        .unwrap_or_else(|| cluster.decode_vertex_normal(li));
                    if let Some(mp) = self.mesh.positions.get_mut(si) {
                        *mp = p;
                    }
                    if let Some(mn) = self.mesh.normals.get_mut(si) {
                        *mn = n;
                    }
                    pos_buf.push(p);
                    norm_buf.push(n);
                }

                cluster.refit_vertices(&pos_buf, &norm_buf);
                if let Some(bi) = cluster.voxel_brick_idx
                    && let Some(slot) = self.dag.voxels.get_mut(bi)
                {
                    *slot = VoxelBrickLod::from_cluster(cluster);
                }

                stats.clusters_updated += 1;
                stats.verts_updated += cluster.verts_q.len();

                if let Some(gid) = cluster.parent_group {
                    cur_dirty_groups.push(gid);
                }
            }
        }

        cur_dirty_groups.sort_unstable();
        cur_dirty_groups.dedup();

        let mut next_dirty_groups: Vec<usize> = Vec::new();
        let mut child_spheres: Vec<([f32; 3], f32)> = Vec::with_capacity(4);

        while !cur_dirty_groups.is_empty() {
            next_dirty_groups.clear();
            for &gid in &cur_dirty_groups {
                child_spheres.clear();
                for &cid in &self.dag.groups[gid].child_clusters {
                    let c = &self.dag.clusters[cid];
                    child_spheres.push((c.sphere_center, c.sphere_radius));
                }
                let (gc, gr) = merge_bounding_spheres(&child_spheres);
                self.dag.groups[gid].sphere_center = gc;
                self.dag.groups[gid].sphere_radius = gr;

                for &pid in &self.dag.groups[gid].parent_clusters {
                    refit_parent_cluster_bounds(&mut self.dag.clusters[pid], (gc, gr));
                    if let Some(pgid) = self.dag.clusters[pid].parent_group {
                        next_dirty_groups.push(pgid);
                    }
                }
            }
            next_dirty_groups.sort_unstable();
            next_dirty_groups.dedup();
            std::mem::swap(&mut cur_dirty_groups, &mut next_dirty_groups);
        }

        stats
    }
}
