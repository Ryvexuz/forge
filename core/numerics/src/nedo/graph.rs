//! Domain-agnostic 1-ring CSR graph builder (with self-loops) and greedy vertex coloring.

use std::collections::BTreeSet;

use crate::NumericsError;

/// Compressed sparse row 1-ring graph with guaranteed self-loops for NeDO mean aggregation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshGraphCsr {
    pub n_verts: usize,
    pub offsets: Vec<u32>,
    pub neighbors: Vec<u32>,
}

impl MeshGraphCsr {
    /// Builds a 1-ring undirected CSR graph (including self-loop `v in N(v)`) from edge pairs.
    pub fn from_edges(n_verts: usize, edges: &[[u32; 2]]) -> Result<Self, NumericsError> {
        Self::from_elements(n_verts, &[], &[], edges)
    }

    /// Builds a 1-ring undirected CSR graph (with self-loops) from triangle indices.
    pub fn from_triangles(n_verts: usize, tris: &[[u32; 3]]) -> Result<Self, NumericsError> {
        Self::from_elements(n_verts, tris, &[], &[])
    }

    /// Builds a 1-ring undirected CSR graph (with self-loops) from tetrahedron indices.
    pub fn from_tetrahedra(n_verts: usize, tets: &[[u32; 4]]) -> Result<Self, NumericsError> {
        Self::from_elements(n_verts, &[], tets, &[])
    }

    /// Builds a 1-ring undirected CSR graph (with self-loops) from triangles, tets, and extra edges.
    pub fn from_elements(
        n_verts: usize,
        tris: &[[u32; 3]],
        tets: &[[u32; 4]],
        extra_edges: &[[u32; 2]],
    ) -> Result<Self, NumericsError> {
        if n_verts == 0 {
            return Err(NumericsError::InvalidInput("graph must have at least one vertex"));
        }
        let mut adj: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); n_verts];
        for (i, set) in adj.iter_mut().enumerate() {
            set.insert(i as u32); // self-loop ensures isolated vertices have degree 1
        }
        let mut add_edge = |a: u32, b: u32| -> Result<(), NumericsError> {
            let ua = a as usize;
            let ub = b as usize;
            if ua >= n_verts || ub >= n_verts {
                return Err(NumericsError::InvalidInput("graph vertex index out of range"));
            }
            adj[ua].insert(b);
            adj[ub].insert(a);
            Ok(())
        };

        for tri in tris {
            add_edge(tri[0], tri[1])?;
            add_edge(tri[1], tri[2])?;
            add_edge(tri[2], tri[0])?;
        }
        for tet in tets {
            for i in 0..4 {
                for j in (i + 1)..4 {
                    add_edge(tet[i], tet[j])?;
                }
            }
        }
        for &[a, b] in extra_edges {
            add_edge(a, b)?;
        }

        let mut offsets = Vec::with_capacity(n_verts + 1);
        let mut neighbors = Vec::new();
        offsets.push(0);
        for set in adj {
            neighbors.extend(set);
            offsets.push(neighbors.len() as u32);
        }
        Ok(Self {
            n_verts,
            offsets,
            neighbors,
        })
    }

    /// Degree of vertex `v` (always `>= 1` because self-loops are included).
    #[inline]
    #[must_use]
    pub fn degree(&self, v: usize) -> usize {
        (self.offsets[v + 1] - self.offsets[v]) as usize
    }

    /// Slice of 1-ring neighbor indices (including `v` itself) for vertex `v`.
    #[inline]
    #[must_use]
    pub fn row(&self, v: usize) -> &[u32] {
        let s = self.offsets[v] as usize;
        let e = self.offsets[v + 1] as usize;
        &self.neighbors[s..e]
    }

    /// Packs `[offsets(n+1), neighbors(E)]` into one contiguous `u32` buffer for GPU upload.
    #[must_use]
    pub fn pack_u32_words(&self) -> (Vec<u32>, u32) {
        let mut words = Vec::with_capacity(self.offsets.len() + self.neighbors.len());
        words.extend_from_slice(&self.offsets);
        let nbr_off = words.len() as u32;
        words.extend_from_slice(&self.neighbors);
        (words, nbr_off)
    }
}

/// Result of greedy largest-first vertex graph coloring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VertexColoring {
    pub num_colors: usize,
    pub color_offsets: Vec<u32>,
    pub color_verts: Vec<u32>,
    pub vert_colors: Vec<u32>,
}

/// Computes a greedy largest-first coloring over arbitrary vertex cliques (triangles, hinges, tets, edges).
pub fn greedy_graph_coloring<'a, I>(n_verts: usize, cliques: I) -> Result<VertexColoring, NumericsError>
where
    I: IntoIterator<Item = &'a [u32]>,
{
    if n_verts == 0 {
        return Err(NumericsError::InvalidInput("coloring requires at least one vertex"));
    }
    let mut adj: Vec<Vec<u32>> = vec![Vec::new(); n_verts];
    for clique in cliques {
        for (i, &a) in clique.iter().enumerate() {
            if a as usize >= n_verts {
                return Err(NumericsError::InvalidInput("coloring vertex index out of range"));
            }
            for &b in clique.iter().skip(i + 1) {
                if b as usize >= n_verts {
                    return Err(NumericsError::InvalidInput("coloring vertex index out of range"));
                }
                if a != b {
                    adj[a as usize].push(b);
                    adj[b as usize].push(a);
                }
            }
        }
    }
    for row in &mut adj {
        row.sort_unstable();
        row.dedup();
    }

    let mut order: Vec<u32> = (0..n_verts as u32).collect();
    order.sort_unstable_by(|&a, &b| {
        adj[b as usize]
            .len()
            .cmp(&adj[a as usize].len())
            .then_with(|| a.cmp(&b))
    });

    let mut vert_colors = vec![u32::MAX; n_verts];
    let mut used_stamp: Vec<u32> = Vec::new();
    let mut stamp = 0u32;
    let mut max_color = 0usize;

    for &v in &order {
        stamp += 1;
        for &nb in &adj[v as usize] {
            let c = vert_colors[nb as usize];
            if c != u32::MAX {
                let ci = c as usize;
                if ci >= used_stamp.len() {
                    used_stamp.resize(ci + 1, 0);
                }
                used_stamp[ci] = stamp;
            }
        }
        let mut chosen = 0usize;
        while chosen < used_stamp.len() && used_stamp[chosen] == stamp {
            chosen += 1;
        }
        vert_colors[v as usize] = chosen as u32;
        max_color = max_color.max(chosen + 1);
    }

    let num_colors = max_color.max(1);
    let mut buckets: Vec<Vec<u32>> = vec![Vec::new(); num_colors];
    for (v, &c) in vert_colors.iter().enumerate() {
        buckets[c as usize].push(v as u32);
    }
    let mut color_offsets = Vec::with_capacity(num_colors + 1);
    let mut color_verts = Vec::with_capacity(n_verts);
    color_offsets.push(0);
    for b in buckets {
        color_verts.extend_from_slice(&b);
        color_offsets.push(color_verts.len() as u32);
    }

    Ok(VertexColoring {
        num_colors,
        color_offsets,
        color_verts,
        vert_colors,
    })
}
