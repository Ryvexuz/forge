//! Adapts real mesh geometry from live model documents to the DCC LOD chain bridge.

use std::path::Path;

use adaptive_geom::SourceMesh;
use asset_db::AssetDb;
use scene::scene::Scene;
use sculpt_model::mesh::SculptMesh;
use sculpt_model::model_scene::ModelScene;

use crate::dcc_lod_bridge::{
    DccLodBridgeError, DccLodBridgeReport, DccLodLevel, DccMeshLodSpec, build_lod_chain_from_mesh,
    run_dcc_lod_bridge_from_mesh,
};

/// Real triangle mesh extracted from a live model document in world space.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq)]
pub struct LiveModelMesh {
    /// World-space vertex positions.
    pub positions: Vec<[f64; 3]>,
    /// Outward-wound triangle indices into `positions`.
    pub triangles: Vec<[u32; 3]>,
}

fn linear_det3(m: &[[f32; 4]; 4]) -> f64 {
    let a = [f64::from(m[0][0]), f64::from(m[0][1]), f64::from(m[0][2])];
    let b = [f64::from(m[1][0]), f64::from(m[1][1]), f64::from(m[1][2])];
    let c = [f64::from(m[2][0]), f64::from(m[2][1]), f64::from(m[2][2])];
    let bc = [
        b[1] * c[2] - b[2] * c[1],
        b[2] * c[0] - b[0] * c[2],
        b[0] * c[1] - b[1] * c[0],
    ];
    a[0] * bc[0] + a[1] * bc[1] + a[2] * bc[2]
}

fn transform_point_f64(m: &[[f32; 4]; 4], p: [f32; 3]) -> Option<[f64; 3]> {
    if !p.iter().all(|c| c.is_finite()) {
        return None;
    }
    let (x, y, z) = (f64::from(p[0]), f64::from(p[1]), f64::from(p[2]));
    let out = [
        f64::from(m[0][0]) * x
            + f64::from(m[0][1]) * y
            + f64::from(m[0][2]) * z
            + f64::from(m[0][3]),
        f64::from(m[1][0]) * x
            + f64::from(m[1][1]) * y
            + f64::from(m[1][2]) * z
            + f64::from(m[1][3]),
        f64::from(m[2][0]) * x
            + f64::from(m[2][1]) * y
            + f64::from(m[2][2]) * z
            + f64::from(m[2][3]),
    ];
    if out.iter().all(|c| c.is_finite()) {
        Some(out)
    } else {
        None
    }
}

/// Extracts world-space positions and outward-wound triangles from a live [`ModelScene`].
#[allow(dead_code)]
pub fn extract_from_model_scene(model: &ModelScene) -> Result<LiveModelMesh, DccLodBridgeError> {
    extract_from_scene(&model.file().scene)
}

/// Extracts world-space positions and outward-wound triangles from all mesh-bearing nodes
/// in a [`Scene`], preserving deterministic node order and flipping triangle winding for
/// negative-determinant transforms.
#[allow(dead_code)]
pub fn extract_from_scene(scene: &Scene) -> Result<LiveModelMesh, DccLodBridgeError> {
    let world_matrices = scene.hierarchy.world_matrices().map_err(|e| {
        DccLodBridgeError::Geometry(format!("model hierarchy transform failure: {e:?}"))
    })?;

    let mut positions: Vec<[f64; 3]> = Vec::new();
    let mut triangles: Vec<[u32; 3]> = Vec::new();
    let mut mesh_nodes = 0_usize;

    for (node_idx, node) in scene.hierarchy.nodes.iter().enumerate() {
        let Some(mesh_idx) = node.mesh else {
            continue;
        };
        mesh_nodes += 1;
        let mesh = scene.meshes.get(mesh_idx as usize).ok_or_else(|| {
            DccLodBridgeError::Geometry(format!(
                "model node {node_idx} references missing mesh index {mesh_idx}"
            ))
        })?;
        if mesh.positions.is_empty() {
            return Err(DccLodBridgeError::Geometry(format!(
                "model mesh {mesh_idx} has no vertices"
            )));
        }
        if mesh.indices.is_empty() || !mesh.indices.len().is_multiple_of(3) {
            return Err(DccLodBridgeError::Geometry(format!(
                "model mesh {mesh_idx} has invalid triangle index count {}",
                mesh.indices.len()
            )));
        }

        let world = world_matrices[node_idx];
        let det = linear_det3(&world.m);
        if !det.is_finite() || det == 0.0 {
            return Err(DccLodBridgeError::Geometry(format!(
                "model node {node_idx} has singular or non-finite world transform"
            )));
        }
        let flip_winding = det < 0.0;

        let base_vertex = u32::try_from(positions.len()).map_err(|_| {
            DccLodBridgeError::Geometry("extracted model vertex count exceeds u32".into())
        })?;
        let local_vert_count = mesh.positions.len();
        positions.reserve(local_vert_count);
        for (vi, &p) in mesh.positions.iter().enumerate() {
            let world_p = transform_point_f64(&world.m, p).ok_or_else(|| {
                DccLodBridgeError::Geometry(format!(
                    "model mesh {mesh_idx} vertex {vi} produced non-finite world position"
                ))
            })?;
            positions.push(world_p);
        }

        let (faces, remainder) = mesh.indices.as_chunks::<3>();
        if !remainder.is_empty() {
            return Err(DccLodBridgeError::Geometry(format!(
                "model mesh {mesh_idx} has trailing indices"
            )));
        }
        triangles.reserve(faces.len());
        for (ti, &[a, b, c]) in faces.iter().enumerate() {
            for idx in [a, b, c] {
                if idx as usize >= local_vert_count {
                    return Err(DccLodBridgeError::Geometry(format!(
                        "model mesh {mesh_idx} triangle {ti} index {idx} out of range (vertex count {local_vert_count})"
                    )));
                }
            }
            let mut tri = [
                base_vertex.checked_add(a).ok_or_else(|| {
                    DccLodBridgeError::Geometry("extracted vertex index overflows u32".into())
                })?,
                base_vertex.checked_add(b).ok_or_else(|| {
                    DccLodBridgeError::Geometry("extracted vertex index overflows u32".into())
                })?,
                base_vertex.checked_add(c).ok_or_else(|| {
                    DccLodBridgeError::Geometry("extracted vertex index overflows u32".into())
                })?,
            ];
            if flip_winding {
                tri.swap(1, 2);
            }
            triangles.push(tri);
        }
    }

    if mesh_nodes == 0 {
        return Err(DccLodBridgeError::Geometry(
            "live model scene has no mesh-bearing node".into(),
        ));
    }

    Ok(LiveModelMesh {
        positions,
        triangles,
    })
}

/// Extracts positions and triangles from a [`SculptMesh`].
#[allow(dead_code)]
pub fn extract_from_sculpt_mesh(mesh: &SculptMesh) -> Result<LiveModelMesh, DccLodBridgeError> {
    if mesh.positions.is_empty() {
        return Err(DccLodBridgeError::Geometry(
            "sculpt mesh has no vertices".into(),
        ));
    }
    if mesh.triangles.is_empty() {
        return Err(DccLodBridgeError::Geometry(
            "sculpt mesh has no triangles".into(),
        ));
    }
    if u32::try_from(mesh.positions.len()).is_err() {
        return Err(DccLodBridgeError::Geometry(
            "sculpt mesh vertex count exceeds u32".into(),
        ));
    }
    for (vi, p) in mesh.positions.iter().enumerate() {
        if p.iter().any(|c| !c.is_finite()) {
            return Err(DccLodBridgeError::Geometry(format!(
                "sculpt mesh vertex {vi} has non-finite coordinate"
            )));
        }
    }
    let mut triangles = Vec::with_capacity(mesh.triangles.len());
    for (ti, &[a, b, c]) in mesh.triangles.iter().enumerate() {
        let mut tri = [0_u32; 3];
        for (slot, idx) in tri.iter_mut().zip([a, b, c]) {
            if idx >= mesh.positions.len() {
                return Err(DccLodBridgeError::Geometry(format!(
                    "sculpt mesh triangle {ti} index {idx} out of range (vertex count {})",
                    mesh.positions.len()
                )));
            }
            *slot = u32::try_from(idx).map_err(|_| {
                DccLodBridgeError::Geometry("sculpt mesh vertex index exceeds u32".into())
            })?;
        }
        triangles.push(tri);
    }
    Ok(LiveModelMesh {
        positions: mesh.positions.clone(),
        triangles,
    })
}

/// Extracts double-precision positions and triangles from an imported or preview [`SourceMesh`].
#[allow(dead_code)]
pub fn extract_from_source_mesh(mesh: &SourceMesh) -> Result<LiveModelMesh, DccLodBridgeError> {
    if mesh.positions.is_empty() {
        return Err(DccLodBridgeError::Geometry(
            "source mesh has no vertices".into(),
        ));
    }
    if mesh.indices.is_empty() {
        return Err(DccLodBridgeError::Geometry(
            "source mesh has no triangles".into(),
        ));
    }
    if u32::try_from(mesh.positions.len()).is_err() {
        return Err(DccLodBridgeError::Geometry(
            "source mesh vertex count exceeds u32".into(),
        ));
    }
    let mut positions = Vec::with_capacity(mesh.positions.len());
    for (vi, &p) in mesh.positions.iter().enumerate() {
        if !p.iter().all(|c| c.is_finite()) {
            return Err(DccLodBridgeError::Geometry(format!(
                "source mesh vertex {vi} has non-finite coordinate"
            )));
        }
        positions.push([f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]);
    }
    for (ti, &t) in mesh.indices.iter().enumerate() {
        for idx in t {
            if idx as usize >= positions.len() {
                return Err(DccLodBridgeError::Geometry(format!(
                    "source mesh triangle {ti} index {idx} out of range (vertex count {})",
                    positions.len()
                )));
            }
        }
    }
    Ok(LiveModelMesh {
        positions,
        triangles: mesh.indices.clone(),
    })
}

/// Builds an in-memory LOD chain from the live [`ModelScene`] document.
#[allow(dead_code)]
pub fn build_lod_chain_for_model_scene(
    model: &ModelScene,
    spec: &DccMeshLodSpec,
) -> Result<Vec<DccLodLevel>, DccLodBridgeError> {
    let extracted = extract_from_model_scene(model)?;
    build_lod_chain_from_mesh(spec, &extracted.positions, &extracted.triangles)
}

/// Extracts the live [`ModelScene`] geometry and publishes its LOD chain through the DCC LOD bridge.
#[allow(dead_code)]
pub fn run_lod_bridge_for_model_scene(
    model: &ModelScene,
    spec: &DccMeshLodSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<DccLodBridgeReport, DccLodBridgeError> {
    let extracted = extract_from_model_scene(model)?;
    run_dcc_lod_bridge_from_mesh(
        spec,
        &extracted.positions,
        &extracted.triangles,
        out_dir,
        db,
    )
}

/// Extracts geometry from a [`Scene`] and publishes its LOD chain through the DCC LOD bridge.
#[allow(dead_code)]
pub fn run_lod_bridge_for_scene(
    scene: &Scene,
    spec: &DccMeshLodSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<DccLodBridgeReport, DccLodBridgeError> {
    let extracted = extract_from_scene(scene)?;
    run_dcc_lod_bridge_from_mesh(
        spec,
        &extracted.positions,
        &extracted.triangles,
        out_dir,
        db,
    )
}

/// Extracts geometry from a [`SculptMesh`] and publishes its LOD chain through the DCC LOD bridge.
#[allow(dead_code)]
pub fn run_lod_bridge_for_sculpt_mesh(
    mesh: &SculptMesh,
    spec: &DccMeshLodSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<DccLodBridgeReport, DccLodBridgeError> {
    let extracted = extract_from_sculpt_mesh(mesh)?;
    run_dcc_lod_bridge_from_mesh(
        spec,
        &extracted.positions,
        &extracted.triangles,
        out_dir,
        db,
    )
}

/// Extracts geometry from a [`SourceMesh`] and publishes its LOD chain through the DCC LOD bridge.
#[allow(dead_code)]
pub fn run_lod_bridge_for_source_mesh(
    mesh: &SourceMesh,
    spec: &DccMeshLodSpec,
    out_dir: &Path,
    db: &mut AssetDb,
) -> Result<DccLodBridgeReport, DccLodBridgeError> {
    let extracted = extract_from_source_mesh(mesh)?;
    run_dcc_lod_bridge_from_mesh(
        spec,
        &extracted.positions,
        &extracted.triangles,
        out_dir,
        db,
    )
}
