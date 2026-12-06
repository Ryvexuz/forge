//! Dynamic topology edge split & edge collapse preserving manifoldness, boundaries, and vertex attributes.

use std::collections::{BTreeMap, BTreeSet};

use crate::config::SculptConfig;
use crate::mesh::{MeshError, SculptMesh};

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
    if mesh.triangles.len() + 2 > cfg.max_faces {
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
