//! Dynamic topology edge split & edge collapse preserving manifoldness, boundaries, and vertex attributes.
//! Includes both full-mesh reference operations and O(local) chunk-accelerated operations for 5M+ meshes.

use std::collections::{BTreeMap, BTreeSet};

use crate::config::SculptConfig;
use crate::mesh::{ChunkGrid, MeshError, SculptMesh};

/// Splits interior edge `(u, v)` shared by two triangles into 4 triangles with midpoint average coords/masks.
pub fn split_interior_edge(
    mesh: &mut SculptMesh,
    u: usize,
    v: usize,
    cfg: &SculptConfig,
) -> Result<usize, MeshError> {
    if mesh.positions.len() >= cfg.max_vertices {
        return Err(MeshError::CapacityExceeded("max_vertices"));
    }
    if mesh.triangles.len() + 2 > cfg.max_faces.min(cfg.max_triangles) {
        return Err(MeshError::CapacityExceeded("max_faces"));
    }
    let mut adj_tris: Vec<(usize, usize)> = Vec::new(); // (tri_idx, opposite_vert)
    for (ti, &[a, b, c]) in mesh.triangles.iter().enumerate() {
        let edges = [(a, b, c), (b, c, a), (c, a, b)];
        for (e0, e1, opp) in edges {
            if (e0 == u && e1 == v) || (e0 == v && e1 == u) {
                adj_tris.push((ti, opp));
            }
        }
    }
    if adj_tris.len() != 2 {
        return Err(MeshError::NonManifoldEdge(u, v));
    }

    let mid = [
        0.5 * (mesh.positions[u][0] + mesh.positions[v][0]),
        0.5 * (mesh.positions[u][1] + mesh.positions[v][1]),
        0.5 * (mesh.positions[u][2] + mesh.positions[v][2]),
    ];
    let mid_mask = 0.5 * (mesh.vert_masks[u] + mesh.vert_masks[v]);

    let mut staged = mesh.clone();
    let mid_idx = staged.positions.len();
    staged.positions.push(mid);
    staged.vert_masks.push(mid_mask);

    // Replace each of the 2 adjacent triangles carefully preserving CCW winding `(e0, e1, opp)`.
    let mut remove_set = BTreeSet::new();
    let mut added = Vec::with_capacity(4);
    for &(ti, _) in &adj_tris {
        remove_set.insert(ti);
        let [a, b, c] = staged.triangles[ti];
        for (e0, e1, opp) in [(a, b, c), (b, c, a), (c, a, b)] {
            if (e0 == u && e1 == v) || (e0 == v && e1 == u) {
                added.push([e0, mid_idx, opp]);
                added.push([mid_idx, e1, opp]);
                break;
            }
        }
    }
    let mut new_tris = Vec::with_capacity(staged.triangles.len() + 2);
    for (ti, tri) in staged.triangles.iter().enumerate() {
        if !remove_set.contains(&ti) {
            new_tris.push(*tri);
        }
    }
    new_tris.extend(added);
    *mesh = SculptMesh::from_parts(staged.positions, staged.vert_masks, new_tris, cfg)?;
    Ok(mid_idx)
}

/// Collapses an interior edge `(u, v)` into vertex `u` cleanly, refusing if endpoints sit on open boundary or create fold.
pub fn collapse_interior_edge(
    mesh: &mut SculptMesh,
    u: usize,
    v: usize,
    cfg: &SculptConfig,
) -> Result<(), MeshError> {
    let mut dir: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    for &[a, b, c] in &mesh.triangles {
        for (e0, e1) in [(a, b), (b, c), (c, a)] {
            *dir.entry((e0, e1)).or_insert(0) += 1;
        }
    }
    if !dir.contains_key(&(u, v)) || !dir.contains_key(&(v, u)) {
        return Err(MeshError::NonManifoldEdge(u, v));
    }
    // Preserve boundary vertices: refuse if u or v lies on an open boundary half-edge.
    for &(e0, e1) in dir.keys() {
        if !dir.contains_key(&(e1, e0)) && (e0 == u || e1 == u || e0 == v || e1 == v) {
            return Err(MeshError::NonManifoldEdge(e0, e1));
        }
    }

    // Also verify link condition: exact 2 common neighbors opposite edge (u, v).
    let mut nbr_u = BTreeSet::new();
    let mut nbr_v = BTreeSet::new();
    for &[a, b, c] in &mesh.triangles {
        let verts = [a, b, c];
        if verts.contains(&u) {
            for &x in &verts {
                if x != u {
                    nbr_u.insert(x);
                }
            }
        }
        if verts.contains(&v) {
            for &x in &verts {
                if x != v {
                    nbr_v.insert(x);
                }
            }
        }
    }
    if nbr_u.intersection(&nbr_v).count() != 2 {
        return Err(MeshError::NonManifoldEdge(u, v));
    }

    let mut next = mesh.clone();
    next.positions[u] = [
        0.5 * (mesh.positions[u][0] + mesh.positions[v][0]),
        0.5 * (mesh.positions[u][1] + mesh.positions[v][1]),
        0.5 * (mesh.positions[u][2] + mesh.positions[v][2]),
    ];
    next.vert_masks[u] = 0.5 * (mesh.vert_masks[u] + mesh.vert_masks[v]);

    let mut new_tris = Vec::with_capacity(next.triangles.len());
    for &[a, b, c] in &next.triangles {
        let mapped = [
            if a == v { u } else { a },
            if b == v { u } else { b },
            if c == v { u } else { c },
        ];
        if mapped[0] == mapped[1] || mapped[1] == mapped[2] || mapped[0] == mapped[2] {
            continue;
        }
        new_tris.push(mapped);
    }

    // Compact vertex buffer cleanly
    let mut remap: BTreeMap<usize, usize> = BTreeMap::new();
    let mut comp_pos = Vec::with_capacity(next.positions.len());
    let mut comp_mask = Vec::with_capacity(next.vert_masks.len());
    for tri in &mut new_tris {
        for idx in tri.iter_mut() {
            let new_idx = *remap.entry(*idx).or_insert_with(|| {
                let id = comp_pos.len();
                comp_pos.push(next.positions[*idx]);
                comp_mask.push(next.vert_masks[*idx]);
                id
            });
            *idx = new_idx;
        }
    }

    *mesh = SculptMesh::from_parts(comp_pos, comp_mask, new_tris, cfg)?;
    Ok(())
}

#[derive(Debug, Clone)]
pub struct DyntopoChunkEdit {
    pub new_vertex: Option<usize>,
    pub updated_tris: Vec<(usize, [u32; 3])>,
    pub active_tri_count: usize,
    pub dirty_vert_spans: Vec<(u32, u32)>,
}

fn push_tri_to_chunks(grid: &mut ChunkGrid, ti: usize, tri: [usize; 3]) {
    let cs = [
        grid.vert_chunk[tri[0]] as usize,
        grid.vert_chunk[tri[1]] as usize,
        grid.vert_chunk[tri[2]] as usize,
    ];
    let ti32 = ti as u32;
    for &c in &cs {
        if !grid.chunks[c].incident_tris.contains(&ti32) {
            grid.chunks[c].incident_tris.push(ti32);
        }
    }
    for &c0 in &cs {
        for &c1 in &cs {
            if c0 != c1 && !grid.chunks[c0].neighbor_chunks.contains(&c1) {
                grid.chunks[c0].neighbor_chunks.push(c1);
            }
        }
    }
}

fn replace_tri_idx_in_chunks(grid: &mut ChunkGrid, tri: [usize; 3], old_ti: u32, new_ti: u32) {
    let cs = [
        grid.vert_chunk[tri[0]] as usize,
        grid.vert_chunk[tri[1]] as usize,
        grid.vert_chunk[tri[2]] as usize,
    ];
    for &c in &cs {
        for entry in &mut grid.chunks[c].incident_tris {
            if *entry == old_ti {
                *entry = new_ti;
            }
        }
    }
}

fn remove_tri_idx_from_chunks(grid: &mut ChunkGrid, tri: [usize; 3], ti: u32) {
    let cs = [
        grid.vert_chunk[tri[0]] as usize,
        grid.vert_chunk[tri[1]] as usize,
        grid.vert_chunk[tri[2]] as usize,
    ];
    for &c in &cs {
        grid.chunks[c].incident_tris.retain(|&x| x != ti);
    }
}

/// O(local) interior edge split using [`ChunkGrid`] without cloning or scanning the whole mesh.
pub fn split_interior_edge_chunked(
    mesh: &mut SculptMesh,
    grid: &mut ChunkGrid,
    u: usize,
    v: usize,
    cfg: &SculptConfig,
) -> Result<DyntopoChunkEdit, MeshError> {
    if u >= mesh.positions.len() || v >= mesh.positions.len() || u == v {
        return Err(MeshError::NonManifoldEdge(u, v));
    }
    if mesh.positions.len() >= cfg.max_vertices {
        return Err(MeshError::CapacityExceeded("max_vertices"));
    }
    if mesh.triangles.len() + 2 > cfg.max_faces.min(cfg.max_triangles) {
        return Err(MeshError::CapacityExceeded("max_faces"));
    }

    let cu = grid.vert_chunk[u] as usize;
    let mut adj: Vec<(usize, usize, usize, usize)> = Vec::new();
    for &ti_u32 in &grid.chunks[cu].incident_tris {
        let ti = ti_u32 as usize;
        let [a, b, c] = mesh.triangles[ti];
        for (e0, e1, opp) in [(a, b, c), (b, c, a), (c, a, b)] {
            if (e0 == u && e1 == v) || (e0 == v && e1 == u) {
                adj.push((ti, e0, e1, opp));
            }
        }
    }
    if adj.len() != 2 {
        return Err(MeshError::NonManifoldEdge(u, v));
    }

    let mid = [
        0.5 * (mesh.positions[u][0] + mesh.positions[v][0]),
        0.5 * (mesh.positions[u][1] + mesh.positions[v][1]),
        0.5 * (mesh.positions[u][2] + mesh.positions[v][2]),
    ];
    if mid.iter().any(|c| !c.is_finite() || c.abs() > cfg.coord_abs_max) {
        return Err(MeshError::OutOfBandCoordinate);
    }
    let mid_mask = 0.5 * (mesh.vert_masks[u] + mesh.vert_masks[v]);

    let mid_idx = mesh.positions.len();
    mesh.positions.push(mid);
    mesh.vert_masks.push(mid_mask);
    mesh.normals.push([0.0, 1.0, 0.0]);
    grid.register_new_vertex(mid_idx, mid, cu);

    let (ti0, e0_0, e1_0, opp0) = adj[0];
    let (ti1, e0_1, e1_1, opp1) = adj[1];

    let t0 = [e0_0, mid_idx, opp0];
    let t1 = [e0_1, mid_idx, opp1];
    let t2 = [mid_idx, e1_0, opp0];
    let t3 = [mid_idx, e1_1, opp1];

    mesh.triangles[ti0] = t0;
    mesh.triangles[ti1] = t1;
    let ti2 = mesh.triangles.len();
    mesh.triangles.push(t2);
    let ti3 = mesh.triangles.len();
    mesh.triangles.push(t3);

    push_tri_to_chunks(grid, ti0, t0);
    push_tri_to_chunks(grid, ti1, t1);
    push_tri_to_chunks(grid, ti2, t2);
    push_tri_to_chunks(grid, ti3, t3);

    let mut dirty_verts = vec![u, v, opp0, opp1, mid_idx];
    dirty_verts.sort_unstable();
    dirty_verts.dedup();
    let dirty_vert_spans = grid.recompute_normals_for_vertices(mesh, &dirty_verts);

    let to_u32 = |t: [usize; 3]| [t[0] as u32, t[1] as u32, t[2] as u32];
    Ok(DyntopoChunkEdit {
        new_vertex: Some(mid_idx),
        updated_tris: vec![
            (ti0, to_u32(t0)),
            (ti1, to_u32(t1)),
            (ti2, to_u32(t2)),
            (ti3, to_u32(t3)),
        ],
        active_tri_count: mesh.triangles.len(),
        dirty_vert_spans,
    })
}

/// O(local) interior edge collapse using [`ChunkGrid`] without whole-mesh scanning or cloning.
pub fn collapse_interior_edge_chunked(
    mesh: &mut SculptMesh,
    grid: &mut ChunkGrid,
    u: usize,
    v: usize,
    cfg: &SculptConfig,
) -> Result<DyntopoChunkEdit, MeshError> {
    if u >= mesh.positions.len() || v >= mesh.positions.len() || u == v {
        return Err(MeshError::NonManifoldEdge(u, v));
    }

    let cu = grid.vert_chunk[u] as usize;
    let cv = grid.vert_chunk[v] as usize;

    let mut local_tris = Vec::new();
    for &ti_u32 in &grid.chunks[cu].incident_tris {
        let tri = mesh.triangles[ti_u32 as usize];
        if tri.contains(&u) || tri.contains(&v) {
            local_tris.push(ti_u32 as usize);
        }
    }
    if cv != cu {
        for &ti_u32 in &grid.chunks[cv].incident_tris {
            let ti = ti_u32 as usize;
            let tri = mesh.triangles[ti];
            if (tri.contains(&u) || tri.contains(&v)) && !local_tris.contains(&ti) {
                local_tris.push(ti);
            }
        }
    }

    let mut dir: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut nbr_u = BTreeSet::new();
    let mut nbr_v = BTreeSet::new();
    let mut collapsed_tris = Vec::new();

    for &ti in &local_tris {
        let [a, b, c] = mesh.triangles[ti];
        for (e0, e1) in [(a, b), (b, c), (c, a)] {
            *dir.entry((e0, e1)).or_insert(0) += 1;
        }
        let verts = [a, b, c];
        if verts.contains(&u) {
            for &x in &verts {
                if x != u {
                    nbr_u.insert(x);
                }
            }
        }
        if verts.contains(&v) {
            for &x in &verts {
                if x != v {
                    nbr_v.insert(x);
                }
            }
        }
        if verts.contains(&u) && verts.contains(&v) {
            collapsed_tris.push(ti);
        }
    }

    if !dir.contains_key(&(u, v)) || !dir.contains_key(&(v, u)) || collapsed_tris.len() != 2 {
        return Err(MeshError::NonManifoldEdge(u, v));
    }
    for &(e0, e1) in dir.keys() {
        if (e0 == u || e1 == u || e0 == v || e1 == v) && !dir.contains_key(&(e1, e0)) {
            return Err(MeshError::NonManifoldEdge(e0, e1));
        }
    }
    if nbr_u.intersection(&nbr_v).count() != 2 {
        return Err(MeshError::NonManifoldEdge(u, v));
    }

    let mid = [
        0.5 * (mesh.positions[u][0] + mesh.positions[v][0]),
        0.5 * (mesh.positions[u][1] + mesh.positions[v][1]),
        0.5 * (mesh.positions[u][2] + mesh.positions[v][2]),
    ];
    if mid.iter().any(|c| !c.is_finite() || c.abs() > cfg.coord_abs_max) {
        return Err(MeshError::OutOfBandCoordinate);
    }
    mesh.positions[u] = mid;
    mesh.vert_masks[u] = 0.5 * (mesh.vert_masks[u] + mesh.vert_masks[v]);

    let mut updated_tris = Vec::new();
    for &ti in &local_tris {
        if collapsed_tris.contains(&ti) {
            continue;
        }
        let tri = mesh.triangles[ti];
        if tri.contains(&v) {
            let mapped = [
                if tri[0] == v { u } else { tri[0] },
                if tri[1] == v { u } else { tri[1] },
                if tri[2] == v { u } else { tri[2] },
            ];
            mesh.triangles[ti] = mapped;
            push_tri_to_chunks(grid, ti, mapped);
            updated_tris.push((ti, [mapped[0] as u32, mapped[1] as u32, mapped[2] as u32]));
        }
    }

    // Remove the 2 collapsed triangles by swap_remove in descending index order.
    collapsed_tris.sort_unstable_by(|a, b| b.cmp(a));
    for ti in collapsed_tris {
        let removed_tri = mesh.triangles[ti];
        remove_tri_idx_from_chunks(grid, removed_tri, ti as u32);
        let last_idx = mesh.triangles.len() - 1;
        mesh.triangles.swap_remove(ti);
        if ti != last_idx {
            let moved_tri = mesh.triangles[ti];
            replace_tri_idx_in_chunks(grid, moved_tri, last_idx as u32, ti as u32);
            updated_tris.push((
                ti,
                [moved_tri[0] as u32, moved_tri[1] as u32, moved_tri[2] as u32],
            ));
        }
    }

    let mut dirty_verts: Vec<usize> = Vec::with_capacity(1 + nbr_u.len() + nbr_v.len());
    dirty_verts.push(u);
    dirty_verts.extend(nbr_u.iter().copied());
    dirty_verts.extend(nbr_v.iter().copied().filter(|&x| x != v));
    dirty_verts.sort_unstable();
    dirty_verts.dedup();
    let dirty_vert_spans = grid.recompute_normals_for_vertices(mesh, &dirty_verts);

    Ok(DyntopoChunkEdit {
        new_vertex: None,
        updated_tris,
        active_tri_count: mesh.triangles.len(),
        dirty_vert_spans,
    })
}
