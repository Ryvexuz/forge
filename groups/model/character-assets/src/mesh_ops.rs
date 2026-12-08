//! Mesh subdivision (`try_catmull_clark_open_uv`), `SculptMesh` refinement/smoothing,
//! UV seam splitting, and MikkTSpace-style corner tangent finalization.

use std::collections::{BTreeMap, BTreeSet};

use mesh_kernel::subdiv::{try_catmull_clark_open_uv, AttributedPolyMesh};
use mesh_kernel::tangent::compute_corner_tangents;
use mesh_kernel::vec3::Vec3 as MkVec3;
use scene::character::{AtlasRegionId, PhysicsRole, SubMesh};
use sculpt::brush::{apply_dab, SculptDab};
use sculpt::config::SculptConfig;
use sculpt::mesh::SculptMesh;

use crate::skeleton_rig::{compute_anatomical_skin_weights, AnatomicalRig, SkinRegionHint};

/// Default `SculptConfig` with capacity generous enough for subdivided character meshes.
pub fn character_sculpt_config() -> SculptConfig {
    SculptConfig {
        max_config_bytes: 65536,
        max_vertices: 2_000_000,
        max_faces: 4_000_000,
        max_triangles: 4_000_000,
        max_subdiv_levels: 8,
        max_dabs: 100_000,
        max_undo_steps: 64,
        coord_abs_max: 100.0,
        radius_min: 1e-4,
        radius_max: 10.0,
        strength_max: 1.0,
        displacement_atol: 1e-7,
        bench_faces: 10_000,
        artifact_subdir: "sculpt".to_owned(),
        suite_manifest: "suite.md".to_owned(),
    }
}

/// Builder for open/closed quad-and-polygon control cages with per-corner UVs and crease/seam tags.
#[derive(Debug, Clone)]
pub struct CageBuilder {
    pub vertices: Vec<MkVec3>,
    pub uvs: Vec<[f64; 2]>,
    pub faces: Vec<Vec<usize>>,
    pub uv_faces: Vec<Vec<usize>>,
    pub crease_edges: BTreeSet<(usize, usize)>,
}

impl CageBuilder {
    pub fn new() -> Self {
        Self {
            vertices: Vec::new(),
            uvs: Vec::new(),
            faces: Vec::new(),
            uv_faces: Vec::new(),
            crease_edges: BTreeSet::new(),
        }
    }

    pub fn add_vertex(&mut self, p: [f64; 3]) -> usize {
        let idx = self.vertices.len();
        self.vertices.push(MkVec3::new(p[0], p[1], p[2]));
        idx
    }

    pub fn add_uv(&mut self, uv: [f64; 2]) -> usize {
        let idx = self.uvs.len();
        self.uvs.push(uv);
        idx
    }

    pub fn add_quad(&mut self, v: [usize; 4], uv: [usize; 4]) {
        self.faces.push(v.to_vec());
        self.uv_faces.push(uv.to_vec());
    }

    pub fn add_tri(&mut self, v: [usize; 3], uv: [usize; 3]) {
        self.faces.push(v.to_vec());
        self.uv_faces.push(uv.to_vec());
    }

    pub fn add_crease(&mut self, a: usize, b: usize) {
        if a != b {
            self.crease_edges.insert((a.min(b), a.max(b)));
        }
    }

    /// Removes unreferenced vertices (e.g. interior vertices of skipped patch cutouts)
    /// and remaps face & crease indices.
    pub fn compact_unused_vertices(&mut self) {
        let mut remap = vec![usize::MAX; self.vertices.len()];
        let mut new_verts = Vec::with_capacity(self.vertices.len());
        for face in &mut self.faces {
            for v in face.iter_mut() {
                if remap[*v] == usize::MAX {
                    remap[*v] = new_verts.len();
                    new_verts.push(self.vertices[*v]);
                }
                *v = remap[*v];
            }
        }
        self.vertices = new_verts;
        let old_creases = std::mem::take(&mut self.crease_edges);
        for (a, b) in old_creases {
            let na = remap[a];
            let nb = remap[b];
            if na != usize::MAX && nb != usize::MAX && na != nb {
                self.crease_edges.insert((na.min(nb), na.max(nb)));
            }
        }
    }

    pub fn into_attributed(mut self) -> AttributedPolyMesh {
        self.compact_unused_vertices();
        let mut dir_edges: BTreeMap<(usize, usize), usize> = BTreeMap::new();
        for (fi, face) in self.faces.iter().enumerate() {
            for k in 0..face.len() {
                let u = face[k];
                let v = face[(k + 1) % face.len()];
                if let Some(prev_fi) = dir_edges.insert((u, v), fi) {
                    panic!(
                        "CageBuilder duplicate directed edge ({u}, {v}) in faces {prev_fi} ({:?}) and {fi} ({:?}) pos={:?}",
                        self.faces[prev_fi], face, self.vertices[u]
                    );
                }
            }
        }
        AttributedPolyMesh {
            vertices: self.vertices,
            uvs: self.uvs,
            faces: self.faces,
            uv_faces: self.uv_faces,
            crease_edges: self.crease_edges,
        }
    }
}

impl Default for CageBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Optional sculpt specification applied in `SculptMesh` space after subdivision.
#[derive(Debug, Clone)]
pub struct SculptRefinement {
    pub laplacian_passes: usize,
    pub laplacian_lambda: f64,
    pub dabs: Vec<SculptDab>,
}

impl Default for SculptRefinement {
    fn default() -> Self {
        Self {
            laplacian_passes: 0,
            laplacian_lambda: 0.0,
            dabs: Vec::new(),
        }
    }
}

pub struct SubMeshSpec<'a> {
    pub name: &'a str,
    pub material_id: u32,
    pub atlas_region: AtlasRegionId,
    pub physics_role: PhysicsRole,
    pub layer_id: u8,
    pub sss_group_id: u32,
    pub skin_hint: SkinRegionHint,
    pub subdiv_levels: usize,
    pub sculpt: SculptRefinement,
}

/// Subdivides `cage` with `try_catmull_clark_open_uv`, refines geometry & smooth normals via
/// `SculptMesh`, splits UV seams into per-vertex attributes, computes per-corner tangents via
/// `compute_corner_tangents`, and binds skin weights.
pub fn finalize_submesh(
    cage: AttributedPolyMesh,
    spec: &SubMeshSpec<'_>,
    rig: &AnatomicalRig,
    pin_fn: impl Fn([f32; 3], [f32; 2]) -> f32,
    seam_fn: impl Fn([f32; 3], [f32; 2]) -> bool,
) -> SubMesh {
    let sub = try_catmull_clark_open_uv(&cage, spec.subdiv_levels)
        .unwrap_or_else(|e| panic!("subdivision failed for {}: {e}", spec.name));

    // Triangulate quads/polygons while tracking per-corner UV indices.
    let mut tris: Vec<[usize; 3]> = Vec::with_capacity(sub.faces.len() * 2);
    let mut tri_uvs: Vec<[usize; 3]> = Vec::with_capacity(sub.faces.len() * 2);
    let has_uvs = !sub.uv_faces.is_empty();

    for (fi, face) in sub.faces.iter().enumerate() {
        let uvf = if has_uvs { &sub.uv_faces[fi] } else { face };
        if face.len() == 4 {
            let d02 = (sub.vertices[face[0]] - sub.vertices[face[2]]).length();
            let d13 = (sub.vertices[face[1]] - sub.vertices[face[3]]).length();
            if d02 <= d13 {
                tris.push([face[0], face[1], face[2]]);
                tris.push([face[0], face[2], face[3]]);
                tri_uvs.push([uvf[0], uvf[1], uvf[2]]);
                tri_uvs.push([uvf[0], uvf[2], uvf[3]]);
            } else {
                tris.push([face[1], face[2], face[3]]);
                tris.push([face[1], face[3], face[0]]);
                tri_uvs.push([uvf[1], uvf[2], uvf[3]]);
                tri_uvs.push([uvf[1], uvf[3], uvf[0]]);
            }
        } else {
            for k in 1..face.len() - 1 {
                tris.push([face[0], face[k], face[k + 1]]);
                tri_uvs.push([uvf[0], uvf[k], uvf[k + 1]]);
            }
        }
    }

    // Load into SculptMesh to apply optional smoothing & anatomical sculpt dabs, and compute smooth normals.
    let sculpt_cfg = character_sculpt_config();
    let sculpt_pos: Vec<[f64; 3]> = sub.vertices.iter().map(|v| [v.x, v.y, v.z]).collect();
    let masks = vec![1.0_f64; sculpt_pos.len()];
    let mut sm = SculptMesh::from_parts(sculpt_pos, masks, tris.clone(), &sculpt_cfg)
        .unwrap_or_else(|e| panic!("SculptMesh failed for {}: {e}", spec.name));

    if spec.sculpt.laplacian_passes > 0 && spec.sculpt.laplacian_lambda > 0.0 {
        smooth_sculpt_mesh(&mut sm, spec.sculpt.laplacian_passes, spec.sculpt.laplacian_lambda);
    }
    for dab in &spec.sculpt.dabs {
        let _ = apply_dab(&mut sm, dab, &sculpt_cfg);
    }
    sm.recompute_normals();

    // Split vertices at distinct (geom_vert, uv_vert) pairs so UV seams have clean per-vertex UVs
    // while preserving the continuous SculptMesh surface normal across UV seams.
    let mut pair_to_vert: BTreeMap<(usize, usize), u32> = BTreeMap::new();
    let mut out_pos_f64: Vec<MkVec3> = Vec::new();
    let mut out_norm_f64: Vec<MkVec3> = Vec::new();
    let mut out_uv_f64: Vec<[f64; 2]> = Vec::new();
    let mut out_tris_usize: Vec<[usize; 3]> = Vec::with_capacity(tris.len());
    let mut out_indices: Vec<[u32; 3]> = Vec::with_capacity(tris.len());
    let mut orig_crease_verts: BTreeSet<usize> = BTreeSet::new();
    for &(a, b) in &sub.crease_edges {
        orig_crease_verts.insert(a);
        orig_crease_verts.insert(b);
    }
    let mut vert_on_crease: Vec<bool> = Vec::new();

    for (ti, &tri) in tris.iter().enumerate() {
        let uv_tri = tri_uvs[ti];
        let mut new_tri = [0_u32; 3];
        let mut new_tri_u = [0_usize; 3];
        for k in 0..3 {
            let gv = tri[k];
            let uv_idx = if has_uvs { uv_tri[k] } else { gv };
            let key = (gv, uv_idx);
            let vi = *pair_to_vert.entry(key).or_insert_with(|| {
                let id = out_pos_f64.len() as u32;
                let p = sm.positions[gv];
                let n = sm.normals[gv];
                out_pos_f64.push(MkVec3::new(p[0], p[1], p[2]));
                out_norm_f64.push(MkVec3::new(n[0], n[1], n[2]));
                let uv = if has_uvs { sub.uvs[uv_idx] } else { [0.5, 0.5] };
                out_uv_f64.push(uv);
                vert_on_crease.push(orig_crease_verts.contains(&gv));
                id
            });
            new_tri[k] = vi;
            new_tri_u[k] = vi as usize;
        }
        out_indices.push(new_tri);
        out_tris_usize.push(new_tri_u);
    }

    // Compute MikkTSpace-style per-corner tangents, then reduce to per-vertex [f32; 4].
    let corner_tangents = compute_corner_tangents(
        &out_pos_f64,
        &out_norm_f64,
        &out_uv_f64,
        &out_tris_usize,
    )
    .unwrap_or_else(|e| panic!("compute_corner_tangents failed for {}: {e}", spec.name));

    let v_count = out_pos_f64.len();
    let mut t_accum = vec![MkVec3::default(); v_count];
    let mut w_accum = vec![0.0_f64; v_count];
    for (ti, &tri) in out_tris_usize.iter().enumerate() {
        for k in 0..3 {
            let ct = corner_tangents[ti * 3 + k];
            let v = tri[k];
            t_accum[v] = t_accum[v] + MkVec3::new(ct[0], ct[1], ct[2]);
            w_accum[v] += ct[3];
        }
    }

    let mut positions = Vec::with_capacity(v_count);
    let mut normals = Vec::with_capacity(v_count);
    let mut uvs = Vec::with_capacity(v_count);
    let mut tangents = Vec::with_capacity(v_count);

    for vi in 0..v_count {
        let p = out_pos_f64[vi];
        let n = out_norm_f64[vi].normalized();
        let n_unit = if n == MkVec3::default() {
            MkVec3::new(0.0, 1.0, 0.0)
        } else {
            n
        };
        let t_raw = t_accum[vi];
        let t_ortho = t_raw - n_unit * t_raw.dot(n_unit);
        let t_unit = if t_ortho.length() > 1e-10 {
            t_ortho.normalized()
        } else {
            let axis = if n_unit.x.abs() < 0.9 {
                MkVec3::new(1.0, 0.0, 0.0)
            } else {
                MkVec3::new(0.0, 1.0, 0.0)
            };
            n_unit.cross(axis).normalized()
        };
        let w = if w_accum[vi] < 0.0 { -1.0_f32 } else { 1.0_f32 };

        positions.push([p.x as f32, p.y as f32, p.z as f32]);
        normals.push([n_unit.x as f32, n_unit.y as f32, n_unit.z as f32]);
        uvs.push([out_uv_f64[vi][0] as f32, out_uv_f64[vi][1] as f32]);
        tangents.push([t_unit.x as f32, t_unit.y as f32, t_unit.z as f32, w]);
    }

    let (skin_indices, skin_weights) =
        compute_anatomical_skin_weights(rig, &positions, spec.skin_hint);

    let pin_weights: Vec<f32> = positions
        .iter()
        .zip(uvs.iter())
        .map(|(&p, &uv)| pin_fn(p, uv).clamp(0.0, 1.0))
        .collect();

    // Build unique seam_edges from subdivided crease edges or seam predicate.
    let mut seam_set: BTreeSet<[u32; 2]> = BTreeSet::new();
    for &[a, b, c] in &out_indices {
        for (u, v) in [(a, b), (b, c), (c, a)] {
            let ua = u as usize;
            let ub = v as usize;
            let is_crease = vert_on_crease[ua] && vert_on_crease[ub];
            let is_seam = is_crease
                || (seam_fn(positions[ua], uvs[ua]) && seam_fn(positions[ub], uvs[ub]));
            if is_seam {
                seam_set.insert([u.min(v), u.max(v)]);
            }
        }
    }

    SubMesh {
        name: spec.name.to_owned(),
        material_id: spec.material_id,
        atlas_region: spec.atlas_region,
        physics_role: spec.physics_role,
        layer_id: spec.layer_id,
        sss_group_id: spec.sss_group_id,
        positions,
        normals,
        uvs,
        tangents,
        indices: out_indices,
        skin_indices,
        skin_weights,
        pin_weights,
        seam_edges: seam_set.into_iter().collect(),
        tet_elements: Vec::new(),
    }
}

/// Recomputes smooth area-weighted vertex normals and MikkTSpace per-corner tangents
/// after post-subdivision vertex projection/offsetting.
pub fn recompute_submesh_tangents_and_normals(sub: &mut SubMesh) {
    let v_count = sub.positions.len();
    let mut acc_n = vec![MkVec3::default(); v_count];
    let mut pos_f64 = Vec::with_capacity(v_count);
    let mut uv_f64 = Vec::with_capacity(v_count);
    for i in 0..v_count {
        let p = sub.positions[i];
        let uv = sub.uvs[i];
        pos_f64.push(MkVec3::new(f64::from(p[0]), f64::from(p[1]), f64::from(p[2])));
        uv_f64.push([f64::from(uv[0]), f64::from(uv[1])]);
    }
    let mut tris_usize = Vec::with_capacity(sub.indices.len());
    for &[a, b, c] in &sub.indices {
        let ia = a as usize;
        let ib = b as usize;
        let ic = c as usize;
        tris_usize.push([ia, ib, ic]);
        let e1 = pos_f64[ib] - pos_f64[ia];
        let e2 = pos_f64[ic] - pos_f64[ia];
        let cr = e1.cross(e2);
        acc_n[ia] = acc_n[ia] + cr;
        acc_n[ib] = acc_n[ib] + cr;
        acc_n[ic] = acc_n[ic] + cr;
    }
    let mut norm_f64 = Vec::with_capacity(v_count);
    for (i, n) in acc_n.into_iter().enumerate() {
        let nu = n.normalized();
        let nu = if nu == MkVec3::default() {
            MkVec3::new(0.0, 1.0, 0.0)
        } else {
            nu
        };
        sub.normals[i] = [nu.x as f32, nu.y as f32, nu.z as f32];
        norm_f64.push(nu);
    }
    if let Ok(corner_tangents) = compute_corner_tangents(&pos_f64, &norm_f64, &uv_f64, &tris_usize) {
        let mut t_accum = vec![MkVec3::default(); v_count];
        let mut w_accum = vec![0.0_f64; v_count];
        for (ti, &tri) in tris_usize.iter().enumerate() {
            for k in 0..3 {
                let ct = corner_tangents[ti * 3 + k];
                let v = tri[k];
                t_accum[v] = t_accum[v] + MkVec3::new(ct[0], ct[1], ct[2]);
                w_accum[v] += ct[3];
            }
        }
        for vi in 0..v_count {
            let n_unit = norm_f64[vi];
            let t_raw = t_accum[vi];
            let t_ortho = t_raw - n_unit * t_raw.dot(n_unit);
            let t_unit = if t_ortho.length() > 1e-10 {
                t_ortho.normalized()
            } else {
                let axis = if n_unit.x.abs() < 0.9 {
                    MkVec3::new(1.0, 0.0, 0.0)
                } else {
                    MkVec3::new(0.0, 1.0, 0.0)
                };
                n_unit.cross(axis).normalized()
            };
            let w = if w_accum[vi] < 0.0 { -1.0_f32 } else { 1.0_f32 };
            sub.tangents[vi] = [t_unit.x as f32, t_unit.y as f32, t_unit.z as f32, w];
        }
    }
}

/// Boundary-preserving Laplacian smoothing inside `SculptMesh` to remove facet creases.
fn smooth_sculpt_mesh(sm: &mut SculptMesh, passes: usize, lambda: f64) {
    let n = sm.positions.len();
    let mut edge_counts: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    let mut nbrs: Vec<Vec<usize>> = vec![Vec::new(); n];
    for &[a, b, c] in &sm.triangles {
        for (u, v) in [(a, b), (b, c), (c, a)] {
            let e = (u.min(v), u.max(v));
            *edge_counts.entry(e).or_insert(0) += 1;
            if !nbrs[u].contains(&v) {
                nbrs[u].push(v);
            }
            if !nbrs[v].contains(&u) {
                nbrs[v].push(u);
            }
        }
    }
    let mut is_boundary = vec![false; n];
    for (&(a, b), &cnt) in &edge_counts {
        if cnt == 1 {
            is_boundary[a] = true;
            is_boundary[b] = true;
        }
    }

    let mut next_pos = sm.positions.clone();
    for _ in 0..passes {
        for i in 0..n {
            if is_boundary[i] || nbrs[i].is_empty() {
                continue;
            }
            let mut avg = [0.0_f64; 3];
            for &j in &nbrs[i] {
                avg[0] += sm.positions[j][0];
                avg[1] += sm.positions[j][1];
                avg[2] += sm.positions[j][2];
            }
            let k = nbrs[i].len() as f64;
            let w = lambda * sm.vert_masks[i];
            next_pos[i] = [
                sm.positions[i][0] * (1.0 - w) + (avg[0] / k) * w,
                sm.positions[i][1] * (1.0 - w) + (avg[1] / k) * w,
                sm.positions[i][2] * (1.0 - w) + (avg[2] / k) * w,
            ];
        }
        sm.positions.copy_from_slice(&next_pos);
    }
}
