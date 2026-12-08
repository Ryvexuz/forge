//! Bounded indexed closed-box mesh operations, watertight manifold validator, and exact rational oracle.

use std::collections::BTreeMap;
use std::fmt;

use crate::config::ProceduralConfig;

#[derive(Debug, Clone, PartialEq)]
pub struct IndexedMesh {
    pub positions: Vec<[f64; 3]>,
    pub faces: Vec<[usize; 4]>,
    pub face_floors: Vec<i64>,
    pub face_materials: Vec<String>,
    pub face_tags: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MeshError {
    NonFiniteValue,
    OutOfBandDimension(&'static str),
    CapacityExceeded(&'static str),
    InvalidTopology(String),
}

impl fmt::Display for MeshError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonFiniteValue => write!(f, "non-finite geometry coordinate or scalar"),
            Self::OutOfBandDimension(k) => write!(f, "geometry `{k}` out of configured band"),
            Self::CapacityExceeded(k) => write!(f, "geometry exceeds limit `{k}`"),
            Self::InvalidTopology(m) => write!(f, "invalid mesh topology: {m}"),
        }
    }
}

impl std::error::Error for MeshError {}

fn check_pos(p: [f64; 3], coord_abs_max: f64) -> Result<(), MeshError> {
    for c in p {
        if !c.is_finite() {
            return Err(MeshError::NonFiniteValue);
        }
        if c.abs() > coord_abs_max {
            return Err(MeshError::OutOfBandDimension("coord_abs_max"));
        }
    }
    Ok(())
}

/// Creates a closed 8-vertex, 6-quad watertight box centered in X/Z with base at `y0`.
pub fn make_box(
    width: f64,
    height: f64,
    depth: f64,
    y0: f64,
    floor_idx: i64,
    material_tag: &str,
    cfg: &ProceduralConfig,
) -> Result<IndexedMesh, MeshError> {
    for &v in &[width, height, depth, y0] {
        if !v.is_finite() {
            return Err(MeshError::NonFiniteValue);
        }
    }
    for &d in &[width, height, depth] {
        if d < cfg.dim_min || d > cfg.dim_max {
            return Err(MeshError::OutOfBandDimension("dim_band"));
        }
    }
    let hx = width * 0.5;
    let hz = depth * 0.5;
    let y1 = y0 + height;
    let positions = vec![
        [-hx, y0, -hz], // 0
        [hx, y0, -hz],  // 1
        [hx, y1, -hz],  // 2
        [-hx, y1, -hz], // 3
        [-hx, y0, hz],  // 4
        [hx, y0, hz],   // 5
        [hx, y1, hz],   // 6
        [-hx, y1, hz],  // 7
    ];
    for &p in &positions {
        check_pos(p, cfg.coord_abs_max)?;
    }
    // Consistently outward-wound quads (each directed half-edge pairs with its reverse).
    let faces = vec![
        [0, 3, 2, 1], // -Z
        [4, 5, 6, 7], // +Z
        [0, 4, 7, 3], // -X
        [1, 2, 6, 5], // +X
        [0, 1, 5, 4], // -Y
        [3, 7, 6, 2], // +Y
    ];
    Ok(IndexedMesh {
        positions,
        faces,
        face_floors: vec![floor_idx; 6],
        face_materials: vec![material_tag.to_string(); 6],
        face_tags: vec!["untagged".to_string(); 6],
    })
}

pub fn translate_mesh(mesh: &IndexedMesh, delta: [f64; 3], cfg: &ProceduralConfig) -> Result<IndexedMesh, MeshError> {
    check_pos(delta, cfg.coord_abs_max)?;
    let mut out = mesh.clone();
    for p in &mut out.positions {
        p[0] += delta[0];
        p[1] += delta[1];
        p[2] += delta[2];
        check_pos(*p, cfg.coord_abs_max)?;
    }
    Ok(out)
}

pub fn merge_meshes(meshes: &[IndexedMesh], cfg: &ProceduralConfig) -> Result<IndexedMesh, MeshError> {
    let total_v: usize = meshes.iter().try_fold(0_usize, |acc, m| {
        acc.checked_add(m.positions.len()).ok_or(MeshError::CapacityExceeded("max_vertices"))
    })?;
    let total_f: usize = meshes.iter().try_fold(0_usize, |acc, m| {
        acc.checked_add(m.faces.len()).ok_or(MeshError::CapacityExceeded("max_faces"))
    })?;
    if total_v > cfg.max_vertices {
        return Err(MeshError::CapacityExceeded("max_vertices"));
    }
    if total_f > cfg.max_faces {
        return Err(MeshError::CapacityExceeded("max_faces"));
    }
    let mut positions = Vec::with_capacity(total_v);
    let mut faces = Vec::with_capacity(total_f);
    let mut face_floors = Vec::with_capacity(total_f);
    let mut face_materials = Vec::with_capacity(total_f);
    let mut face_tags = Vec::with_capacity(total_f);

    for m in meshes {
        let base = positions.len();
        positions.extend_from_slice(&m.positions);
        for &f in &m.faces {
            faces.push([f[0] + base, f[1] + base, f[2] + base, f[3] + base]);
        }
        face_floors.extend_from_slice(&m.face_floors);
        face_materials.extend_from_slice(&m.face_materials);
        face_tags.extend_from_slice(&m.face_tags);
    }

    Ok(IndexedMesh {
        positions,
        faces,
        face_floors,
        face_materials,
        face_tags,
    })
}

/// Repeats `unit` `floors` times vertically by `step_y`, setting per-floor indices.
pub fn repeat_floors(
    unit: &IndexedMesh,
    floors: usize,
    step_y: f64,
    cfg: &ProceduralConfig,
) -> Result<IndexedMesh, MeshError> {
    if floors < cfg.floors_min || floors > cfg.floors_max {
        return Err(MeshError::OutOfBandDimension("floors"));
    }
    if !step_y.is_finite() || step_y < cfg.dim_min || step_y > cfg.dim_max {
        return Err(MeshError::OutOfBandDimension("step_y"));
    }
    let total_v = unit
        .positions
        .len()
        .checked_mul(floors)
        .ok_or(MeshError::CapacityExceeded("max_vertices"))?;
    let total_f = unit
        .faces
        .len()
        .checked_mul(floors)
        .ok_or(MeshError::CapacityExceeded("max_faces"))?;
    if total_v > cfg.max_vertices {
        return Err(MeshError::CapacityExceeded("max_vertices"));
    }
    if total_f > cfg.max_faces {
        return Err(MeshError::CapacityExceeded("max_faces"));
    }
    let mut parts = Vec::with_capacity(floors);
    for floor in 0..floors {
        let mut copy = translate_mesh(unit, [0.0, (floor as f64) * step_y, 0.0], cfg)?;
        copy.face_floors.fill(floor as i64);
        parts.push(copy);
    }
    merge_meshes(&parts, cfg)
}

/// Verifies every face index is valid and every half-edge has its exact matching opposite twin (closed 2-manifold components).
pub fn validate_watertight(mesh: &IndexedMesh) -> Result<usize, MeshError> {
    let nv = mesh.positions.len();
    let nf = mesh.faces.len();
    if nv == 0 || nf == 0 {
        return Err(MeshError::InvalidTopology("empty mesh".into()));
    }
    if mesh.face_floors.len() != nf || mesh.face_materials.len() != nf || mesh.face_tags.len() != nf {
        return Err(MeshError::InvalidTopology("attribute length mismatch".into()));
    }
    let mut directed: BTreeMap<(usize, usize), usize> = BTreeMap::new();
    for (fi, &face) in mesh.faces.iter().enumerate() {
        for &vi in &face {
            if vi >= nv {
                return Err(MeshError::InvalidTopology(format!("face {fi} index {vi} >= {nv}")));
            }
        }
        for k in 0..4 {
            let a = face[k];
            let b = face[(k + 1) % 4];
            if a == b {
                return Err(MeshError::InvalidTopology(format!("degenerate edge at face {fi}")));
            }
            *directed.entry((a, b)).or_insert(0) += 1;
        }
    }
    for (&(a, b), &cnt) in &directed {
        if cnt != 1 {
            return Err(MeshError::InvalidTopology(format!("non-manifold directed edge ({a},{b}) count={cnt}")));
        }
        if directed.get(&(b, a)).copied() != Some(1) {
            return Err(MeshError::InvalidTopology(format!("open boundary edge ({a},{b})")));
        }
    }
    Ok(nv / 8)
}

/// Independent exact-rational (`num / den`) building geometry oracle for stacked boxes.
#[derive(Debug, Clone, PartialEq)]
pub struct RationalBuildingOracle {
    pub box_count: usize,
    pub vertex_count: usize,
    pub face_count: usize,
    pub min_bounds: [f64; 3],
    pub max_bounds: [f64; 3],
    pub positions: Vec<[f64; 3]>,
}

#[must_use]
pub fn oracle_stacked_building(
    width_num: i64,
    width_den: i64,
    fh_num: i64,
    fh_den: i64,
    floors: usize,
) -> RationalBuildingOracle {
    let w = (width_num as f64) / (width_den as f64);
    let fh = (fh_num as f64) / (fh_den as f64);
    let hx = w * 0.5;
    let mut positions = Vec::with_capacity(floors * 8);
    for fl in 0..floors {
        let y0 = ((fl as i64 * fh_num) as f64) / (fh_den as f64);
        let y1 = (((fl as i64 + 1) * fh_num) as f64) / (fh_den as f64);
        positions.extend_from_slice(&[
            [-hx, y0, -hx],
            [hx, y0, -hx],
            [hx, y1, -hx],
            [-hx, y1, -hx],
            [-hx, y0, hx],
            [hx, y0, hx],
            [hx, y1, hx],
            [-hx, y1, hx],
        ]);
    }
    RationalBuildingOracle {
        box_count: floors,
        vertex_count: floors * 8,
        face_count: floors * 6,
        min_bounds: [-hx, 0.0, -hx],
        max_bounds: [hx, (floors as f64) * fh, hx],
        positions,
    }
}

#[must_use]
pub fn format_obj_and_attrs(mesh: &IndexedMesh) -> (String, String) {
    use std::fmt::Write;
    let mut obj = String::new();
    for p in &mesh.positions {
        let _ = writeln!(&mut obj, "v {:.6} {:.6} {:.6}", p[0], p[1], p[2]);
    }
    for f in &mesh.faces {
        let _ = writeln!(&mut obj, "f {} {} {} {}", f[0] + 1, f[1] + 1, f[2] + 1, f[3] + 1);
    }
    let mut attrs = String::new();
    let _ = writeln!(&mut attrs, "faces={}", mesh.faces.len());
    for i in 0..mesh.faces.len() {
        let _ = writeln!(
            &mut attrs,
            "face={} floor={} mat={} tag={}",
            i, mesh.face_floors[i], mesh.face_materials[i], mesh.face_tags[i]
        );
    }
    (obj, attrs)
}
