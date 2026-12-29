//! Source meshes, Morton-code spatial clusterizer, and quantized meshlet clusters.

use std::collections::HashMap;

use crate::trig::sin_cos;

use crate::quant::{
    compute_aabb, compute_bounding_sphere, compute_normal_cone, compute_scale_inv, cross3,
    decode_oct_normal, dequantize_pos, dot3, encode_oct_normal, len_sq3, normalize3_or,
    quantize_pos, scale3, sub3,
};

/// Maximum triangles per cluster.
pub const MAX_CLUSTER_TRIS: usize = 128;

/// Maximum vertices per cluster.
pub const MAX_CLUSTER_VERTS: usize = 128;

/// Input triangle mesh with per-vertex attributes.
#[derive(Clone, Debug)]
pub struct SourceMesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub colors: Vec<[f32; 3]>,
    pub indices: Vec<[u32; 3]>,
    pub is_foliage: bool,
}

impl SourceMesh {
    /// Builds a triangle-mesh heightfield grid (`(ncols-1)*(nrows-1)*2` triangles) from row-major
    /// heights (`iz * ncols + ix`), computing smooth area-weighted normals and alpine elevation colors.
    pub fn from_heightfield(
        ncols: usize,
        nrows: usize,
        heights: &[f32],
        world_size: f32,
        elevation_scale: f32,
    ) -> Result<Self, String> {
        Self::from_heightfield_rect(
            ncols,
            nrows,
            heights,
            world_size,
            world_size,
            elevation_scale,
        )
    }

    /// Builds a rectangular triangle-mesh heightfield grid spanning `world_size_x` along X and
    /// `world_size_z` along Z, centred on the origin.
    pub fn from_heightfield_rect(
        ncols: usize,
        nrows: usize,
        heights: &[f32],
        world_size_x: f32,
        world_size_z: f32,
        elevation_scale: f32,
    ) -> Result<Self, String> {
        if ncols < 2 || nrows < 2 || ncols > 1024 || nrows > 1024 {
            return Err(format!(
                "heightfield dimensions {ncols}x{nrows} must be within 2..=1024"
            ));
        }
        let expected = ncols * nrows;
        if heights.len() != expected {
            return Err(format!(
                "heightfield length {} does not match {ncols}x{nrows} ({expected})",
                heights.len()
            ));
        }
        if !world_size_x.is_finite() || world_size_x <= 0.0 {
            return Err(format!(
                "world_size_x {world_size_x} must be finite and > 0"
            ));
        }
        if !world_size_z.is_finite() || world_size_z <= 0.0 {
            return Err(format!(
                "world_size_z {world_size_z} must be finite and > 0"
            ));
        }
        if !elevation_scale.is_finite() || elevation_scale <= 0.0 {
            return Err(format!(
                "elevation_scale {elevation_scale} must be finite and > 0"
            ));
        }

        let mut positions = Vec::with_capacity(expected);
        let mut normals = vec![[0.0_f32; 3]; expected];
        let mut colors = Vec::with_capacity(expected);
        let half_x = world_size_x * 0.5;
        let half_z = world_size_z * 0.5;
        let inv_nx = 1.0 / (ncols - 1) as f32;
        let inv_nz = 1.0 / (nrows - 1) as f32;

        let mut min_h = f32::INFINITY;
        let mut max_h = f32::NEG_INFINITY;
        for iz in 0..nrows {
            let z = -half_z + (iz as f32 * inv_nz) * world_size_z;
            for ix in 0..ncols {
                let x = -half_x + (ix as f32 * inv_nx) * world_size_x;
                let y = heights[iz * ncols + ix];
                if !y.is_finite() {
                    return Err(format!("non-finite height at ({ix}, {iz})"));
                }
                min_h = min_h.min(y);
                max_h = max_h.max(y);
                positions.push([x, y, z]);
                colors.push([0.2, 0.45, 0.2]);
            }
        }

        let mut indices = Vec::with_capacity((ncols - 1) * (nrows - 1) * 2);
        for iz in 0..(nrows - 1) {
            for ix in 0..(ncols - 1) {
                let i00 = (iz * ncols + ix) as u32;
                let i10 = i00 + 1;
                let i01 = ((iz + 1) * ncols + ix) as u32;
                let i11 = i01 + 1;
                indices.push([i00, i01, i10]);
                indices.push([i10, i01, i11]);
            }
        }

        for &[a, b, c] in &indices {
            let pa = positions[a as usize];
            let pb = positions[b as usize];
            let pc = positions[c as usize];
            let fn_raw = cross3(sub3(pb, pa), sub3(pc, pa));
            for &vi in &[a as usize, b as usize, c as usize] {
                normals[vi][0] += fn_raw[0];
                normals[vi][1] += fn_raw[1];
                normals[vi][2] += fn_raw[2];
            }
        }

        let base_h = min_h.min(0.0);
        let span_h = (max_h - base_h).max(elevation_scale).max(1e-4);
        for i in 0..expected {
            let n = normalize3_or(normals[i], [0.0, 1.0, 0.0]);
            normals[i] = n;
            let elev = ((positions[i][1] - base_h) / span_h).clamp(0.0, 1.0);
            colors[i] = Self::alpine_color(elev, n[1]);
        }

        Ok(Self {
            positions,
            normals,
            colors,
            indices,
            is_foliage: false,
        })
    }

    /// Heightfield color for a normalized elevation and the vertical component
    /// of its unit normal. A palette change can reuse it without rebuilding geometry.
    pub fn alpine_color(elevation: f32, normal_y: f32) -> [f32; 3] {
        let slope = 1.0 - normal_y.clamp(0.0, 1.0);
        if elevation > 0.72 && slope < 0.35 {
            [0.88, 0.91, 0.95]
        } else if slope > 0.25 || elevation > 0.55 {
            [0.42, 0.41, 0.44]
        } else {
            [0.16 + 0.14 * elevation, 0.38 + 0.12 * elevation, 0.14]
        }
    }

    /// Generates a smooth undulating alpine terrain grid with `nx * nz * 2` triangles.
    pub fn terrain_grid(nx: usize, nz: usize, world_size: f32, height_scale: f32) -> Self {
        if nx == 0 || nz == 0 {
            return Self {
                positions: Vec::new(),
                normals: Vec::new(),
                colors: Vec::new(),
                indices: Vec::new(),
                is_foliage: false,
            };
        }

        let vx = nx + 1;
        let vz = nz + 1;
        let mut heights = Vec::with_capacity(vx * vz);
        let inv_nx = 1.0 / nx as f32;
        let inv_nz = 1.0 / nz as f32;

        for iz in 0..vz {
            let tz = iz as f32 * inv_nz;
            for ix in 0..vx {
                let tx = ix as f32 * inv_nx;
                let u = tx * std::f32::consts::TAU;
                let v = tz * std::f32::consts::TAU;
                let h = 0.50 * (u * 1.3 + 0.4).sin() * (v * 1.1 - 0.2).cos()
                    + 0.30 * ((u * 2.7 + v * 1.9).sin() + 0.5 * (v * 3.1).cos())
                    + 0.20 * (u * 5.3 - 0.7).cos() * (v * 4.7 + 0.9).sin();
                heights.push((h * 0.5 + 0.5) * height_scale);
            }
        }

        Self::from_heightfield(vx, vz, &heights, world_size, height_scale.max(1e-4))
            .expect("valid procedural terrain_grid parameters")
    }

    /// Parses a Wavefront `.obj` mesh (`v` + `f` polygons with positive or negative indices),
    /// fan-triangulates quads/ngons, and computes area-weighted vertex normals.
    pub fn from_obj_str(obj_text: &str) -> Result<Self, String> {
        let mut positions: Vec<[f32; 3]> = Vec::new();
        let mut indices: Vec<[u32; 3]> = Vec::new();

        for (line_idx, raw_line) in obj_text.lines().enumerate() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            match parts.next() {
                Some("v") => {
                    let coords: Vec<&str> = parts.collect();
                    if coords.len() < 3 {
                        return Err(format!("OBJ line {}: `v` requires 3 coordinates", line_idx + 1));
                    }
                    let mut v = [0.0_f32; 3];
                    for (k, tok) in coords[..3].iter().enumerate() {
                        let val: f32 = tok.parse().map_err(|_| {
                            format!("OBJ line {}: invalid coordinate '{tok}'", line_idx + 1)
                        })?;
                        if !val.is_finite() {
                            return Err(format!("OBJ line {}: non-finite vertex coordinate", line_idx + 1));
                        }
                        v[k] = val;
                    }
                    positions.push(v);
                }
                Some("f") => {
                    let mut poly = Vec::new();
                    for tok in parts {
                        let v_tok = tok.split('/').next().unwrap_or("");
                        let raw_idx: isize = v_tok.parse().map_err(|_| {
                            format!("OBJ line {}: invalid face vertex index '{tok}'", line_idx + 1)
                        })?;
                        let resolved = if raw_idx > 0 {
                            (raw_idx - 1) as usize
                        } else if raw_idx < 0 {
                            let back = (-raw_idx) as usize;
                            positions.len().checked_sub(back).ok_or_else(|| {
                                format!("OBJ line {}: negative index {raw_idx} out of bounds", line_idx + 1)
                            })?
                        } else {
                            return Err(format!("OBJ line {}: zero vertex index is invalid", line_idx + 1));
                        };
                        if resolved >= positions.len() {
                            return Err(format!(
                                "OBJ line {}: vertex index {resolved} >= vertex count {}",
                                line_idx + 1,
                                positions.len()
                            ));
                        }
                        poly.push(resolved as u32);
                    }
                    if poly.len() < 3 {
                        return Err(format!("OBJ line {}: face must have >= 3 vertices", line_idx + 1));
                    }
                    for k in 1..(poly.len() - 1) {
                        indices.push([poly[0], poly[k], poly[k + 1]]);
                    }
                }
                _ => {}
            }
        }

        if positions.is_empty() || indices.is_empty() {
            return Err("OBJ contains no vertices or faces".to_string());
        }

        let mut normals = vec![[0.0_f32; 3]; positions.len()];
        for &[a, b, c] in &indices {
            let pa = positions[a as usize];
            let pb = positions[b as usize];
            let pc = positions[c as usize];
            let fn_raw = cross3(sub3(pb, pa), sub3(pc, pa));
            for &vi in &[a as usize, b as usize, c as usize] {
                normals[vi][0] += fn_raw[0];
                normals[vi][1] += fn_raw[1];
                normals[vi][2] += fn_raw[2];
            }
        }
        for n in &mut normals {
            *n = normalize3_or(*n, [0.0, 1.0, 0.0]);
        }
        let colors = vec![[0.68, 0.70, 0.74]; positions.len()];

        Ok(Self {
            positions,
            normals,
            colors,
            indices,
            is_foliage: false,
        })
    }

    /// Reads and parses a Wavefront `.obj` file (bounded to 64 MiB).
    pub fn from_obj_path(path: &std::path::Path) -> Result<Self, String> {
        const MAX_OBJ_BYTES: u64 = 64 * 1024 * 1024;
        let meta = std::fs::metadata(path)
            .map_err(|e| format!("failed to stat OBJ {}: {e}", path.display()))?;
        if meta.len() > MAX_OBJ_BYTES {
            return Err(format!(
                "OBJ file {} ({} bytes) exceeds 64 MiB limit",
                path.display(),
                meta.len()
            ));
        }
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read OBJ {}: {e}", path.display()))?;
        Self::from_obj_str(&text)
    }

    /// Generates a recursively subdivided icosphere with `20 * 4^subdiv` triangles.
    pub fn icosphere(subdiv: u32, radius: f32) -> Self {
        let phi = (1.0 + 5.0_f32.sqrt()) * 0.5;
        let base_verts = [
            [-1.0, phi, 0.0],
            [1.0, phi, 0.0],
            [-1.0, -phi, 0.0],
            [1.0, -phi, 0.0],
            [0.0, -1.0, phi],
            [0.0, 1.0, phi],
            [0.0, -1.0, -phi],
            [0.0, 1.0, -phi],
            [phi, 0.0, -1.0],
            [phi, 0.0, 1.0],
            [-phi, 0.0, -1.0],
            [-phi, 0.0, 1.0],
        ];

        let mut dirs: Vec<[f32; 3]> = base_verts
            .iter()
            .map(|&v| normalize3_or(v, [0.0, 1.0, 0.0]))
            .collect();

        let mut tris: Vec<[u32; 3]> = vec![
            [0, 11, 5],
            [0, 5, 1],
            [0, 1, 7],
            [0, 7, 10],
            [0, 10, 11],
            [1, 5, 9],
            [5, 11, 4],
            [11, 10, 2],
            [10, 7, 6],
            [7, 1, 8],
            [3, 9, 4],
            [3, 4, 2],
            [3, 2, 6],
            [3, 6, 8],
            [3, 8, 9],
            [4, 9, 5],
            [2, 4, 11],
            [6, 2, 10],
            [8, 6, 7],
            [9, 8, 1],
        ];

        for _ in 0..subdiv {
            let mut mid_cache: HashMap<(u32, u32), u32> = HashMap::new();
            let mut next_tris = Vec::with_capacity(tris.len() * 4);

            let mut get_mid = |a: u32, b: u32, dirs: &mut Vec<[f32; 3]>| -> u32 {
                let key = if a < b { (a, b) } else { (b, a) };
                if let Some(&idx) = mid_cache.get(&key) {
                    return idx;
                }
                let mid = normalize3_or(
                    [
                        0.5 * (dirs[a as usize][0] + dirs[b as usize][0]),
                        0.5 * (dirs[a as usize][1] + dirs[b as usize][1]),
                        0.5 * (dirs[a as usize][2] + dirs[b as usize][2]),
                    ],
                    [0.0, 1.0, 0.0],
                );
                let idx = dirs.len() as u32;
                dirs.push(mid);
                mid_cache.insert(key, idx);
                idx
            };

            for &[a, b, c] in &tris {
                let ab = get_mid(a, b, &mut dirs);
                let bc = get_mid(b, c, &mut dirs);
                let ca = get_mid(c, a, &mut dirs);
                next_tris.push([a, ab, ca]);
                next_tris.push([b, bc, ab]);
                next_tris.push([c, ca, bc]);
                next_tris.push([ab, bc, ca]);
            }
            tris = next_tris;
        }

        let positions: Vec<[f32; 3]> = dirs.iter().map(|&d| scale3(d, radius)).collect();
        let normals = dirs.clone();
        let colors: Vec<[f32; 3]> = dirs
            .iter()
            .map(|&n| [0.5 + 0.35 * n[0], 0.5 + 0.35 * n[1], 0.5 + 0.35 * n[2]])
            .collect();

        Self {
            positions,
            normals,
            colors,
            indices: tris,
            is_foliage: false,
        }
    }

    /// Generates a deterministic forest of `trees` canopy crowns (`is_foliage = true`),
    /// each built from 64 crossed foliage leaf quads (128 triangles per tree).
    pub fn canopy_forest(trees: usize, seed: u64) -> Self {
        const QUADS_PER_TREE: usize = 64;
        let mut positions = Vec::with_capacity(trees * QUADS_PER_TREE * 4);
        let mut normals = Vec::with_capacity(trees * QUADS_PER_TREE * 4);
        let mut colors = Vec::with_capacity(trees * QUADS_PER_TREE * 4);
        let mut indices = Vec::with_capacity(trees * QUADS_PER_TREE * 2);

        let mut rng = SplitMix64::new(seed ^ 0x9E37_79B9_7F4A_7C15);
        let span = ((trees.max(1) as f32).sqrt() * 14.0).max(24.0);

        for _ in 0..trees {
            let tx = (rng.next_f32() - 0.5) * span;
            let tz = (rng.next_f32() - 0.5) * span;
            let ty = 14.0 + rng.next_f32() * 18.0;
            let crown_r = 3.2 + rng.next_f32() * 2.8;

            for q in 0..QUADS_PER_TREE {
                let u = rng.next_f32() * std::f32::consts::TAU;
                let z_cos = rng.next_f32() * 2.0 - 1.0;
                let r_xy = (1.0 - z_cos * z_cos).max(0.0).sqrt();
                let rad = crown_r * (0.35 + 0.65 * rng.next_f32().cbrt());
                let cx = tx + rad * r_xy * u.cos();
                let cy = ty + rad * (0.75 * z_cos + 0.15);
                let cz = tz + rad * r_xy * u.sin();

                // Build a tilted leaf card centered at (cx, cy, cz).
                let yaw = rng.next_f32() * std::f32::consts::TAU;
                let pitch = (rng.next_f32() - 0.5) * 1.1;
                let leaf_size = 0.65 + rng.next_f32() * 0.55;

                let (sy, cy_a) = yaw.sin_cos();
                let (sp, cp) = pitch.sin_cos();
                let tangent = [cy_a, sp * 0.4, sy];
                let bitangent = [-sy * cp, cp, cy_a * cp];
                let n = normalize3_or(
                    cross3(tangent, bitangent),
                    normalize3_or([cx - tx, cy - ty + 0.5, cz - tz], [0.0, 1.0, 0.0]),
                );

                let t_s = scale3(tangent, leaf_size);
                let b_s = scale3(bitangent, leaf_size * 0.85);
                let base_v = positions.len() as u32;

                let p0 = [cx - t_s[0] - b_s[0], cy - t_s[1] - b_s[1], cz - t_s[2] - b_s[2]];
                let p1 = [cx + t_s[0] - b_s[0], cy + t_s[1] - b_s[1], cz + t_s[2] - b_s[2]];
                let p2 = [cx + t_s[0] + b_s[0], cy + t_s[1] + b_s[1], cz + t_s[2] + b_s[2]];
                let p3 = [cx - t_s[0] + b_s[0], cy - t_s[1] + b_s[1], cz - t_s[2] + b_s[2]];

                let shade = 0.72 + 0.28 * ((q % 5) as f32 / 4.0);
                let tint = rng.next_f32();
                let col = [
                    (0.11 + 0.09 * tint) * shade,
                    (0.36 + 0.22 * (1.0 - tint)) * shade,
                    (0.09 + 0.06 * tint) * shade,
                ];

                positions.extend_from_slice(&[p0, p1, p2, p3]);
                normals.extend_from_slice(&[n, n, n, n]);
                colors.extend_from_slice(&[col, col, col, col]);
                indices.push([base_v, base_v + 1, base_v + 2]);
                indices.push([base_v, base_v + 2, base_v + 3]);
            }
        }

        Self {
            positions,
            normals,
            colors,
            indices,
            is_foliage: true,
        }
    }

    /// Generates a watertight manifold triangle mesh from parametric CAD dimensions (meters)
    /// and fillet/chamfer parameters (`fillet_r >= 0.0`, `segments >= 2`).
    pub fn parametric_solid(
        kind: ParametricSolidKind,
        dims: [f32; 3],
        fillet_r: f32,
        segments: usize,
    ) -> Result<Self, String> {
        for (axis, &d) in dims.iter().enumerate() {
            if !d.is_finite() || d <= 1e-4 {
                return Err(format!(
                    "parametric_solid dims[{axis}] ({d}) must be finite and > 1e-4"
                ));
            }
        }
        if !fillet_r.is_finite() || fillet_r < 0.0 {
            return Err(format!(
                "parametric_solid fillet_r ({fillet_r}) must be finite and >= 0.0"
            ));
        }
        if segments < 2 {
            return Err(format!(
                "parametric_solid segments ({segments}) must be >= 2"
            ));
        }
        let min_dim = dims[0].min(dims[1]).min(dims[2]);
        if fillet_r * 2.0 >= min_dim {
            return Err(format!(
                "parametric_solid fillet_r ({fillet_r}) * 2 must be < min dimension ({min_dim})"
            ));
        }

        let (positions, indices, base_color) = match kind {
            ParametricSolidKind::ChamferedBlock => {
                let (p, i) = build_chamfered_block(dims, fillet_r, segments);
                (p, i, [0.58, 0.64, 0.72])
            }
            ParametricSolidKind::FilletedBracket => {
                let (p, i) = build_filleted_bracket(dims, fillet_r, segments);
                (p, i, [0.62, 0.66, 0.70])
            }
            ParametricSolidKind::FlangedPlate => {
                let (p, i) = build_flanged_plate(dims, fillet_r, segments);
                (p, i, [0.54, 0.60, 0.68])
            }
        };

        let normals = compute_smooth_vertex_normals(&positions, &indices);
        let colors = vec![base_color; positions.len()];

        Ok(Self {
            positions,
            normals,
            colors,
            indices,
            is_foliage: false,
        })
    }

    /// Generates a biome-styled 3D prop mesh (pine/redwood/basalt) suitable for instanced `DagScene` placement.
    pub fn biome_prop(kind: BiomePropKind, seed: u64) -> Self {
        let mut rng = SplitMix64::new(seed ^ 0x517C_C1B7_2722_0A95);
        let mut positions = Vec::new();
        let mut colors = Vec::new();
        let mut indices = Vec::new();

        match kind {
            BiomePropKind::AlpinePine => {
                let total_h = 6.2 + rng.next_f32() * 2.4;
                let trunk_h = total_h * 0.62;
                let trunk_r0 = 0.24 + rng.next_f32() * 0.08;
                let trunk_r1 = trunk_r0 * 0.35;
                let bark = [0.28, 0.19, 0.12];
                append_closed_frustum(
                    &mut positions,
                    &mut colors,
                    &mut indices,
                    [0.0, 0.0, 0.0],
                    trunk_r0,
                    trunk_r1,
                    trunk_h,
                    10,
                    bark,
                );

                let tiers = 4;
                for t in 0..tiers {
                    let frac = t as f32 / (tiers - 1) as f32;
                    let base_y = total_h * (0.24 + frac * 0.46);
                    let tier_h = total_h * (0.34 - frac * 0.08);
                    let r_bot = (1.85 - frac * 0.95) * (0.9 + 0.2 * rng.next_f32());
                    let r_top = if t + 1 == tiers { 0.02 } else { r_bot * 0.12 };
                    let green = [
                        0.09 + 0.03 * frac,
                        0.28 + 0.10 * frac,
                        0.12 + 0.03 * frac,
                    ];
                    append_closed_frustum(
                        &mut positions,
                        &mut colors,
                        &mut indices,
                        [0.0, base_y, 0.0],
                        r_bot,
                        r_top,
                        tier_h,
                        12,
                        green,
                    );
                }
            }
            BiomePropKind::RedwoodTrunkCanopy => {
                let total_h = 12.0 + rng.next_f32() * 3.5;
                let trunk_h = total_h * 0.84;
                let trunk_r0 = 0.85 + rng.next_f32() * 0.25;
                let trunk_r1 = trunk_r0 * 0.42;
                let bark = [0.38, 0.18, 0.11];
                append_closed_frustum(
                    &mut positions,
                    &mut colors,
                    &mut indices,
                    [0.0, 0.0, 0.0],
                    trunk_r0,
                    trunk_r1,
                    trunk_h * 0.45,
                    12,
                    bark,
                );
                append_closed_frustum(
                    &mut positions,
                    &mut colors,
                    &mut indices,
                    [0.0, trunk_h * 0.42, 0.0],
                    trunk_r0 * 0.72,
                    trunk_r1,
                    trunk_h * 0.58,
                    12,
                    bark,
                );

                for t in 0..3 {
                    let frac = t as f32 / 2.0;
                    let base_y = total_h * (0.58 + frac * 0.17);
                    let tier_h = total_h * (0.24 - frac * 0.04);
                    let r_bot = (2.8 - frac * 0.85) * (0.92 + 0.16 * rng.next_f32());
                    let ox = (rng.next_f32() - 0.5) * 0.35;
                    let oz = (rng.next_f32() - 0.5) * 0.35;
                    let canopy_col = [0.11 + 0.03 * frac, 0.33 + 0.07 * frac, 0.13];
                    append_closed_frustum(
                        &mut positions,
                        &mut colors,
                        &mut indices,
                        [ox, base_y, oz],
                        r_bot,
                        r_bot * 0.25,
                        tier_h,
                        14,
                        canopy_col,
                    );
                }
            }
            BiomePropKind::BasaltPillar => {
                let center_h = 3.8 + rng.next_f32() * 1.6;
                let cols: [(f32, f32, f32, f32); 7] = [
                    (0.0, 0.0, 0.62, center_h),
                    (0.85, 0.22, 0.48, center_h * (0.58 + 0.18 * rng.next_f32())),
                    (-0.78, 0.40, 0.46, center_h * (0.50 + 0.22 * rng.next_f32())),
                    (-0.22, -0.82, 0.50, center_h * (0.65 + 0.15 * rng.next_f32())),
                    (0.55, -0.68, 0.42, center_h * (0.42 + 0.20 * rng.next_f32())),
                    (0.18, 0.92, 0.44, center_h * (0.48 + 0.18 * rng.next_f32())),
                    (-0.92, -0.35, 0.38, center_h * (0.36 + 0.16 * rng.next_f32())),
                ];
                for (idx, &(ox, oz, rad, h)) in cols.iter().enumerate() {
                    let shade = 0.20 + 0.02 * idx as f32;
                    let col = [shade, shade + 0.01, shade + 0.035];
                    let shaft_h = h * 0.88;
                    append_closed_frustum(
                        &mut positions,
                        &mut colors,
                        &mut indices,
                        [ox, 0.0, oz],
                        rad,
                        rad * 0.96,
                        shaft_h,
                        6,
                        col,
                    );
                    append_closed_frustum(
                        &mut positions,
                        &mut colors,
                        &mut indices,
                        [ox, shaft_h * 0.98, oz],
                        rad * 0.95,
                        rad * 0.72,
                        h * 0.14,
                        6,
                        [shade + 0.03, shade + 0.04, shade + 0.06],
                    );
                }
            }
        }

        let normals = compute_smooth_vertex_normals(&positions, &indices);
        Self {
            positions,
            normals,
            colors,
            indices,
            is_foliage: false,
        }
    }
}

/// Parametric CAD solid shape categories supported by `SourceMesh::parametric_solid`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParametricSolidKind {
    FilletedBracket,
    FlangedPlate,
    ChamferedBlock,
}

/// Biome-styled 3D prop categories supported by `SourceMesh::biome_prop`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BiomePropKind {
    AlpinePine,
    RedwoodTrunkCanopy,
    BasaltPillar,
}

fn compute_smooth_vertex_normals(positions: &[[f32; 3]], indices: &[[u32; 3]]) -> Vec<[f32; 3]> {
    let mut normals = vec![[0.0_f32; 3]; positions.len()];
    for &[a, b, c] in indices {
        let pa = positions[a as usize];
        let pb = positions[b as usize];
        let pc = positions[c as usize];
        let fn_raw = cross3(sub3(pb, pa), sub3(pc, pa));
        for &vi in &[a as usize, b as usize, c as usize] {
            normals[vi][0] += fn_raw[0];
            normals[vi][1] += fn_raw[1];
            normals[vi][2] += fn_raw[2];
        }
    }
    for n in &mut normals {
        *n = normalize3_or(*n, [0.0, 1.0, 0.0]);
    }
    normals
}

#[allow(clippy::too_many_arguments)]
fn append_closed_frustum(
    positions: &mut Vec<[f32; 3]>,
    colors: &mut Vec<[f32; 3]>,
    indices: &mut Vec<[u32; 3]>,
    base_center: [f32; 3],
    r_bot: f32,
    r_top: f32,
    height: f32,
    sides: usize,
    color: [f32; 3],
) {
    let sides = sides.max(3);
    let r_bot = r_bot.max(1e-3);
    let r_top = r_top.max(1e-3);
    let height = height.max(1e-3);

    let bot_center_idx = positions.len() as u32;
    positions.push(base_center);
    colors.push(color);

    let top_center_idx = positions.len() as u32;
    positions.push([base_center[0], base_center[1] + height, base_center[2]]);
    colors.push(color);

    let bot_ring_start = positions.len() as u32;
    for i in 0..sides {
        // CCW around +Y when viewed from +Y: angle decreases or uses (cos, -sin)
        let theta = (i as f32 / sides as f32) * std::f32::consts::TAU;
        let (st, ct) = sin_cos(theta);
        positions.push([
            base_center[0] + r_bot * ct,
            base_center[1],
            base_center[2] - r_bot * st,
        ]);
        colors.push(color);
    }

    let top_ring_start = positions.len() as u32;
    for i in 0..sides {
        let theta = (i as f32 / sides as f32) * std::f32::consts::TAU;
        let (st, ct) = sin_cos(theta);
        positions.push([
            base_center[0] + r_top * ct,
            base_center[1] + height,
            base_center[2] - r_top * st,
        ]);
        colors.push(color);
    }

    for i in 0..sides {
        let next = (i + 1) % sides;
        let b0 = bot_ring_start + i as u32;
        let b1 = bot_ring_start + next as u32;
        let t0 = top_ring_start + i as u32;
        let t1 = top_ring_start + next as u32;

        // Side wall (outward CCW)
        indices.push([b0, b1, t1]);
        indices.push([b0, t1, t0]);
        // Top cap (+Y)
        indices.push([top_center_idx, t0, t1]);
        // Bottom cap (-Y)
        indices.push([bot_center_idx, b1, b0]);
    }
}

fn build_chamfered_block(
    dims: [f32; 3],
    fillet_r: f32,
    segments: usize,
) -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
    let min_dim = dims[0].min(dims[1]).min(dims[2]);
    let eps_len = min_dim * 1e-5;
    let half = [dims[0] * 0.5, dims[1] * 0.5, dims[2] * 0.5];
    if fillet_r <= eps_len {
        let [hx, hy, hz] = half;
        let positions = vec![
            [-hx, -hy, -hz],
            [hx, -hy, -hz],
            [hx, hy, -hz],
            [-hx, hy, -hz],
            [-hx, -hy, hz],
            [hx, -hy, hz],
            [hx, hy, hz],
            [-hx, hy, hz],
        ];
        let indices = vec![
            [4, 5, 6],
            [4, 6, 7], // +Z
            [1, 0, 3],
            [1, 3, 2], // -Z
            [5, 1, 2],
            [5, 2, 6], // +X
            [0, 4, 7],
            [0, 7, 3], // -X
            [7, 6, 2],
            [7, 2, 3], // +Y
            [0, 1, 5],
            [0, 5, 4], // -Y
        ];
        return (positions, indices);
    }

    let inner = [
        (half[0] - fillet_r).max(half[0] * 1e-4),
        (half[1] - fillet_r).max(half[1] * 1e-4),
        (half[2] - fillet_r).max(half[2] * 1e-4),
    ];
    let m = 2 * segments + 1;

    let axis_param = |idx: usize, inner_h: f32| -> (f32, f32) {
        if idx <= segments {
            let u = -((segments - idx) as f32 / segments as f32);
            (-inner_h, u)
        } else {
            let u = (idx - segments - 1) as f32 / segments as f32;
            (inner_h, u)
        }
    };

    let mut positions = Vec::new();
    let mut vert_map: HashMap<(usize, usize, usize), u32> = HashMap::new();
    let mut get_vert = |ix: usize, iy: usize, iz: usize| -> u32 {
        if let Some(&vi) = vert_map.get(&(ix, iy, iz)) {
            return vi;
        }
        let (px, ux) = axis_param(ix, inner[0]);
        let (py, uy) = axis_param(iy, inner[1]);
        let (pz, uz) = axis_param(iz, inner[2]);
        let d = normalize3_or([ux, uy, uz], [0.0, 1.0, 0.0]);
        let p = [
            px + d[0] * fillet_r,
            py + d[1] * fillet_r,
            pz + d[2] * fillet_r,
        ];
        let vi = positions.len() as u32;
        positions.push(p);
        vert_map.insert((ix, iy, iz), vi);
        vi
    };

    let mut indices = Vec::with_capacity(6 * m * m * 2);

    // +Z and -Z faces
    for iy in 0..m {
        for ix in 0..m {
            let p00 = get_vert(ix, iy, m);
            let p10 = get_vert(ix + 1, iy, m);
            let p11 = get_vert(ix + 1, iy + 1, m);
            let p01 = get_vert(ix, iy + 1, m);
            indices.push([p00, p10, p11]);
            indices.push([p00, p11, p01]);

            let q00 = get_vert(ix, iy, 0);
            let q10 = get_vert(ix + 1, iy, 0);
            let q11 = get_vert(ix + 1, iy + 1, 0);
            let q01 = get_vert(ix, iy + 1, 0);
            indices.push([q00, q11, q10]);
            indices.push([q00, q01, q11]);
        }
    }

    // +X and -X faces
    for iy in 0..m {
        for iz in 0..m {
            let p00 = get_vert(m, iy, iz);
            let p10 = get_vert(m, iy, iz + 1);
            let p11 = get_vert(m, iy + 1, iz + 1);
            let p01 = get_vert(m, iy + 1, iz);
            indices.push([p00, p01, p11]);
            indices.push([p00, p11, p10]);

            let q00 = get_vert(0, iy, iz);
            let q10 = get_vert(0, iy, iz + 1);
            let q11 = get_vert(0, iy + 1, iz + 1);
            let q01 = get_vert(0, iy + 1, iz);
            indices.push([q00, q10, q11]);
            indices.push([q00, q11, q01]);
        }
    }

    // +Y and -Y faces
    for iz in 0..m {
        for ix in 0..m {
            let p00 = get_vert(ix, m, iz);
            let p10 = get_vert(ix + 1, m, iz);
            let p11 = get_vert(ix + 1, m, iz + 1);
            let p01 = get_vert(ix, m, iz + 1);
            indices.push([p00, p01, p11]);
            indices.push([p00, p11, p10]);

            let q00 = get_vert(ix, 0, iz);
            let q10 = get_vert(ix + 1, 0, iz);
            let q11 = get_vert(ix + 1, 0, iz + 1);
            let q01 = get_vert(ix, 0, iz + 1);
            indices.push([q00, q10, q11]);
            indices.push([q00, q11, q01]);
        }
    }

    (positions, indices)
}

fn build_filleted_bracket(
    dims: [f32; 3],
    fillet_r: f32,
    segments: usize,
) -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
    let [sx, sy, sz] = dims;
    let hx = sx * 0.5;
    let hy = sy * 0.5;
    let hz = sz * 0.5;
    let tx = sx * 0.36;
    let ty = sy * 0.36;

    let corners: [[f32; 2]; 6] = [
        [-hx, -hy],
        [hx, -hy],
        [hx, -hy + ty],
        [-hx + tx, -hy + ty],
        [-hx + tx, hy],
        [-hx, hy],
    ];

    let min_dim = sx.min(sy).min(sz);
    let eps_len = min_dim * 1e-5;
    let r_xy = fillet_r.min(tx * 0.42).min(ty * 0.42);
    let mut ring: Vec<[f32; 2]> = Vec::new();
    if r_xy <= eps_len {
        ring.extend_from_slice(&corners);
    } else {
        let dedup_dist_sq = (r_xy * 1e-4).powi(2);
        for i in 0..6 {
            let prev = corners[(i + 5) % 6];
            let cur = corners[i];
            let next = corners[(i + 1) % 6];
            let din = normalize2([cur[0] - prev[0], cur[1] - prev[1]]);
            let dout = normalize2([next[0] - cur[0], next[1] - cur[1]]);
            let center = [
                cur[0] - din[0] * r_xy + dout[0] * r_xy,
                cur[1] - din[1] * r_xy + dout[1] * r_xy,
            ];
            for s in 0..=segments {
                let ang = (s as f32 / segments as f32) * std::f32::consts::FRAC_PI_2;
                let (sa, ca) = sin_cos(ang);
                let pt = [
                    center[0] - dout[0] * (r_xy * ca) + din[0] * (r_xy * sa),
                    center[1] - dout[1] * (r_xy * ca) + din[1] * (r_xy * sa),
                ];
                if let Some(&last) = ring.last() {
                    let dx = pt[0] - last[0];
                    let dy = pt[1] - last[1];
                    if dx * dx + dy * dy < dedup_dist_sq {
                        continue;
                    }
                }
                ring.push(pt);
            }
        }
        if ring.len() > 2 {
            let first = ring[0];
            let last = *ring.last().expect("non-empty ring");
            if (first[0] - last[0]).powi(2) + (first[1] - last[1]).powi(2) < dedup_dist_sq {
                ring.pop();
            }
        }
    }

    let cap_tris = ear_clip_ccw(&ring);
    let n = ring.len();
    let z_slices = if r_xy > eps_len { segments.max(2) } else { 1 };
    let mut positions = Vec::with_capacity(n * (z_slices + 1));
    for sz_i in 0..=z_slices {
        let tz = sz_i as f32 / z_slices as f32;
        let z = -hz + tz * sz;
        for &[x, y] in &ring {
            positions.push([x, y, z]);
        }
    }

    let mut indices = Vec::with_capacity(n * z_slices * 2 + cap_tris.len() * 2);
    for sz_i in 0..z_slices {
        let base0 = (sz_i * n) as u32;
        let base1 = ((sz_i + 1) * n) as u32;
        for i in 0..n {
            let next = (i + 1) % n;
            let p00 = base0 + i as u32;
            let p10 = base0 + next as u32;
            let p11 = base1 + next as u32;
            let p01 = base1 + i as u32;
            indices.push([p00, p10, p11]);
            indices.push([p00, p11, p01]);
        }
    }

    // Back cap (-Z)
    for &[a, b, c] in &cap_tris {
        indices.push([a as u32, c as u32, b as u32]);
    }
    // Front cap (+Z)
    let front_base = (z_slices * n) as u32;
    for &[a, b, c] in &cap_tris {
        indices.push([front_base + a as u32, front_base + b as u32, front_base + c as u32]);
    }

    (positions, indices)
}

fn normalize2(v: [f32; 2]) -> [f32; 2] {
    let l = (v[0] * v[0] + v[1] * v[1]).sqrt();
    if l > 1e-20 {
        [v[0] / l, v[1] / l]
    } else {
        [1.0, 0.0]
    }
}

fn ear_clip_ccw(ring: &[[f32; 2]]) -> Vec<[usize; 3]> {
    let n = ring.len();
    if n < 3 {
        return Vec::new();
    }
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for &[x, y] in ring {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    let span = (max_x - min_x).max(max_y - min_y).max(1e-12);
    let area_scale = span * span;
    let eps_ear = area_scale * 1e-9;
    let eps_in = -area_scale * 1e-7;

    let mut rem: Vec<usize> = (0..n).collect();
    let mut tris = Vec::with_capacity(n - 2);

    let cross2 = |a: [f32; 2], b: [f32; 2], c: [f32; 2]| -> f32 {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    let in_tri = |p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]| -> bool {
        let c1 = cross2(a, b, p);
        let c2 = cross2(b, c, p);
        let c3 = cross2(c, a, p);
        c1 >= eps_in && c2 >= eps_in && c3 >= eps_in
    };

    let mut guard = 0usize;
    let max_iters = n * n + 8;
    while rem.len() > 3 && guard < max_iters {
        guard += 1;
        let m = rem.len();
        let mut clipped = false;
        for i in 0..m {
            let ip = rem[(i + m - 1) % m];
            let ic = rem[i];
            let inxt = rem[(i + 1) % m];
            let a = ring[ip];
            let b = ring[ic];
            let c = ring[inxt];
            if cross2(a, b, c) <= eps_ear {
                continue;
            }
            let any_inside = rem
                .iter()
                .copied()
                .any(|k| k != ip && k != ic && k != inxt && in_tri(ring[k], a, b, c));
            if !any_inside {
                tris.push([ip, ic, inxt]);
                rem.remove(i);
                clipped = true;
                break;
            }
        }
        if !clipped {
            break;
        }
    }
    if rem.len() == 3 {
        tris.push([rem[0], rem[1], rem[2]]);
    }
    tris
}

fn build_flanged_plate(
    dims: [f32; 3],
    fillet_r: f32,
    segments: usize,
) -> (Vec<[f32; 3]>, Vec<[u32; 3]>) {
    let [sx, sy, sz] = dims;
    let base_hx = sx * 0.5;
    let base_hz = sz * 0.5;
    let boss_hx = sx * 0.27;
    let boss_hz = sz * 0.27;

    let y_bot = -sy * 0.5;
    let y_flange = y_bot + sy * 0.36;
    let y_top = sy * 0.5;

    let min_dim = sx.min(sy).min(sz);
    let eps_len = min_dim * 1e-5;

    let make_ring_xz = |hx: f32, hz: f32, y: f32, r_c: f32| -> Vec<[f32; 3]> {
        if r_c <= eps_len {
            vec![
                [hx, y, hz],
                [hx, y, -hz],
                [-hx, y, -hz],
                [-hx, y, hz],
            ]
        } else {
            let ix = (hx - r_c).max(hx * 1e-4);
            let iz = (hz - r_c).max(hz * 1e-4);
            let mut pts = Vec::with_capacity(4 * (segments + 1));
            // 4 corners in CCW order when viewed from +Y: (+X,+Z), (+X,-Z), (-X,-Z), (-X,+Z)
            let corner_defs: [(f32, f32, f32); 4] = [
                (ix, iz, 0.0),
                (ix, -iz, std::f32::consts::FRAC_PI_2),
                (-ix, -iz, std::f32::consts::PI),
                (-ix, iz, 3.0 * std::f32::consts::FRAC_PI_2),
            ];
            for (cx, cz, start_ang) in corner_defs {
                for s in 0..=segments {
                    let ang = start_ang + (s as f32 / segments as f32) * std::f32::consts::FRAC_PI_2;
                    let (sa, ca) = sin_cos(ang);
                    pts.push([cx + r_c * sa, y, cz + r_c * ca]);
                }
            }
            pts
        }
    };

    let use_fillet = fillet_r > eps_len;
    let r_base_c = if use_fillet {
        fillet_r.min(0.42 * sx).min(0.42 * sz)
    } else {
        0.0
    };
    let r_boss_c = if use_fillet {
        fillet_r.min(0.42 * (boss_hx * 2.0)).min(0.42 * (boss_hz * 2.0))
    } else {
        0.0
    };

    let mut rings: Vec<Vec<[f32; 3]>> = Vec::new();
    rings.push(make_ring_xz(base_hx, base_hz, y_bot, r_base_c));
    rings.push(make_ring_xz(base_hx, base_hz, y_flange, r_base_c));

    if use_fillet {
        let r_step = fillet_r.min(0.24 * sy).min(0.18 * sx).min(0.18 * sz);
        for k in 1..=segments {
            let t = k as f32 / segments as f32;
            let ang = t * std::f32::consts::FRAC_PI_2;
            let (sa, ca) = sin_cos(ang);
            let w_x = 1.0 - sa;
            let w_y = 1.0 - ca;
            let hx = boss_hx + (base_hx - boss_hx) * w_x;
            let hz = boss_hz + (base_hz - boss_hz) * w_x;
            let rc = r_boss_c + (r_base_c - r_boss_c) * w_x;
            let y = y_flange + r_step * w_y;
            rings.push(make_ring_xz(hx, hz, y, rc));
        }
    } else {
        rings.push(make_ring_xz(boss_hx, boss_hz, y_flange, 0.0));
    }
    rings.push(make_ring_xz(boss_hx, boss_hz, y_top, r_boss_c));

    let n_ring = rings[0].len();
    let mut positions = Vec::with_capacity(2 + rings.len() * n_ring);
    let bot_center_idx = 0u32;
    positions.push([0.0, y_bot, 0.0]);
    let top_center_idx = 1u32;
    positions.push([0.0, y_top, 0.0]);

    let ring_starts: Vec<u32> = rings
        .iter()
        .map(|ring| {
            let start = positions.len() as u32;
            positions.extend_from_slice(ring);
            start
        })
        .collect();

    let mut indices = Vec::with_capacity(rings.len() * n_ring * 2 + 2 * n_ring);
    for r in 0..(rings.len() - 1) {
        let s0 = ring_starts[r];
        let s1 = ring_starts[r + 1];
        for i in 0..n_ring {
            let next = (i + 1) % n_ring;
            let p00 = s0 + i as u32;
            let p10 = s0 + next as u32;
            let p11 = s1 + next as u32;
            let p01 = s1 + i as u32;
            indices.push([p00, p10, p11]);
            indices.push([p00, p11, p01]);
        }
    }

    let bot_s = ring_starts[0];
    let top_s = *ring_starts.last().expect("rings non-empty");
    for i in 0..n_ring {
        let next = (i + 1) % n_ring;
        indices.push([bot_center_idx, bot_s + next as u32, bot_s + i as u32]);
        indices.push([top_center_idx, top_s + i as u32, top_s + next as u32]);
    }

    (positions, indices)
}

/// Deterministic 64-bit SplitMix PRNG.
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / ((1u64 << 24) as f32)
    }
}

/// A quantized meshlet cluster (`<= 128` triangles, `<= 128` vertices).
#[derive(Clone, Debug)]
pub struct Cluster {
    pub id: usize,
    pub level: usize,
    pub verts_q: Vec<[u16; 3]>,
    pub normals_oct: Vec<[u16; 2]>,
    pub colors: Vec<[f32; 3]>,
    pub tris: Vec<[u8; 3]>,
    pub origin: [f32; 3],
    pub extent: [f32; 3],
    pub sphere_center: [f32; 3],
    pub sphere_radius: f32,
    pub cone_axis: [f32; 3],
    pub cone_cos_half_angle: f32,
    pub child_error: f32,
    pub parent_error: f32,
    pub source_tri_count: u32,
    pub voxel_brick_idx: Option<usize>,
    pub chunk_coord: Option<[u32; 2]>,
    pub is_foliage: bool,
    pub child_group: Option<usize>,
    pub parent_group: Option<usize>,
    pub source_vert_indices: Vec<u32>,
}

impl Cluster {
    /// Decodes a cluster-local vertex position back into world space.
    #[inline]
    pub fn decode_vertex_pos(&self, idx: usize) -> [f32; 3] {
        dequantize_pos(self.verts_q[idx], self.origin, self.extent)
    }

    /// Decodes a cluster-local octahedral vertex normal back into a unit vector.
    #[inline]
    pub fn decode_vertex_normal(&self, idx: usize) -> [f32; 3] {
        decode_oct_normal(self.normals_oct[idx])
    }

    /// Returns all boundary half-edges `[a, b]` (edges belonging to only one triangle in this cluster).
    pub fn boundary_edges(&self) -> Vec<[u8; 2]> {
        let mut edge_counts: HashMap<(u8, u8), (u32, [u8; 2])> =
            HashMap::with_capacity(self.tris.len() * 3);
        for &[a, b, c] in &self.tris {
            for (u, v) in [(a, b), (b, c), (c, a)] {
                let key = if u < v { (u, v) } else { (v, u) };
                edge_counts
                    .entry(key)
                    .and_modify(|e| e.0 += 1)
                    .or_insert((1, [u, v]));
            }
        }
        let mut out: Vec<[u8; 2]> = edge_counts
            .into_values()
            .filter_map(|(count, edge)| if count == 1 { Some(edge) } else { None })
            .collect();
        out.sort_unstable();
        out
    }

    /// Builds a `Cluster` from decoded world-space vertex data and local `u8` triangles.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_local_data(
        id: usize,
        level: usize,
        positions: &[[f32; 3]],
        normals: &[[f32; 3]],
        colors: Vec<[f32; 3]>,
        tris: Vec<[u8; 3]>,
        source_vert_indices: Vec<u32>,
        is_foliage: bool,
        chunk_coord: Option<[u32; 2]>,
    ) -> Self {
        let (min, max) = compute_aabb(positions);
        let extent = [
            (max[0] - min[0]).max(0.0),
            (max[1] - min[1]).max(0.0),
            (max[2] - min[2]).max(0.0),
        ];
        let scale_inv = compute_scale_inv(extent);

        let verts_q: Vec<[u16; 3]> = positions
            .iter()
            .map(|&p| quantize_pos(p, min, scale_inv))
            .collect();
        let normals_oct: Vec<[u16; 2]> = normals.iter().map(|&n| encode_oct_normal(n)).collect();

        let decoded: Vec<[f32; 3]> = verts_q
            .iter()
            .map(|&q| dequantize_pos(q, min, extent))
            .collect();
        let (sphere_center, sphere_radius) = compute_bounding_sphere(&decoded);

        let (cone_axis, cone_cos_half_angle) =
            compute_cluster_cone(&decoded, normals, &tris, is_foliage);

        let source_tri_count = tris.len() as u32;
        Self {
            id,
            level,
            verts_q,
            normals_oct,
            colors,
            tris,
            origin: min,
            extent,
            sphere_center,
            sphere_radius,
            cone_axis,
            cone_cos_half_angle,
            child_error: 0.0,
            parent_error: 0.0,
            source_tri_count,
            voxel_brick_idx: None,
            chunk_coord,
            is_foliage,
            child_group: None,
            parent_group: None,
            source_vert_indices,
        }
    }

    /// Re-quantizes vertex positions and normals in-place, updating bounds, sphere, and normal cone.
    pub(crate) fn refit_vertices(&mut self, positions: &[[f32; 3]], normals: &[[f32; 3]]) {
        debug_assert_eq!(positions.len(), self.verts_q.len());
        debug_assert_eq!(normals.len(), self.normals_oct.len());

        let (min, max) = compute_aabb(positions);
        let extent = [
            (max[0] - min[0]).max(0.0),
            (max[1] - min[1]).max(0.0),
            (max[2] - min[2]).max(0.0),
        ];
        self.refit_in_frame(positions, normals, min, extent);
    }

    pub(crate) fn refit_in_frame(
        &mut self,
        positions: &[[f32; 3]],
        normals: &[[f32; 3]],
        min: [f32; 3],
        extent: [f32; 3],
    ) {
        let scale_inv = compute_scale_inv(extent);

        self.origin = min;
        self.extent = extent;
        for (i, &p) in positions.iter().enumerate() {
            self.verts_q[i] = quantize_pos(p, min, scale_inv);
            self.normals_oct[i] = encode_oct_normal(normals[i]);
        }

        let decoded: Vec<[f32; 3]> = self
            .verts_q
            .iter()
            .map(|&q| dequantize_pos(q, min, extent))
            .collect();
        let (sc, sr) = compute_bounding_sphere(&decoded);
        self.sphere_center = sc;
        self.sphere_radius = sr;

        let (ca, cc) = compute_cluster_cone(&decoded, normals, &self.tris, self.is_foliage);
        self.cone_axis = ca;
        self.cone_cos_half_angle = cc;
    }
}

/// Computes the backface normal cone for a cluster's triangles.
pub(crate) fn compute_cluster_cone(
    positions: &[[f32; 3]],
    vertex_normals: &[[f32; 3]],
    tris: &[[u8; 3]],
    is_foliage: bool,
) -> ([f32; 3], f32) {
    if is_foliage || tris.is_empty() {
        return ([0.0, 1.0, 0.0], -1.0);
    }
    let mut face_normals = Vec::with_capacity(tris.len());
    for &[a, b, c] in tris {
        let pa = positions[a as usize];
        let pb = positions[b as usize];
        let pc = positions[c as usize];
        let cross = cross3(sub3(pb, pa), sub3(pc, pa));
        if len_sq3(cross) > 1e-18 {
            face_normals.push(normalize3_or(cross, [0.0, 1.0, 0.0]));
        } else {
            face_normals.push(normalize3_or(vertex_normals[a as usize], [0.0, 1.0, 0.0]));
        }
    }
    compute_normal_cone(&face_normals)
}

/// A DAG group combining `2..=4` spatially adjacent child clusters into simplified parent cluster(s).
#[derive(Clone, Debug)]
pub struct ClusterGroup {
    pub id: usize,
    pub level: usize,
    pub child_clusters: Vec<usize>,
    pub parent_clusters: Vec<usize>,
    pub sphere_center: [f32; 3],
    pub sphere_radius: f32,
    pub parent_error: f32,
    pub voxel_brick_idx: Option<usize>,
}

#[inline]
fn expand_bits_10(mut v: u32) -> u32 {
    v &= 0x0000_03FF;
    v = (v ^ (v << 16)) & 0x0300_00FF;
    v = (v ^ (v << 8)) & 0x0300_F00F;
    v = (v ^ (v << 4)) & 0x030C_30C3;
    v = (v ^ (v << 2)) & 0x0924_9249;
    v
}

/// Computes a 30-bit 3D Morton code for point `p` inside `(min, scale_inv)`.
#[inline]
pub fn morton_code_3d(p: [f32; 3], min: [f32; 3], scale_inv: [f32; 3]) -> u32 {
    let x = (((p[0] - min[0]) * scale_inv[0]).clamp(0.0, 1.0) * 1023.0).round() as u32;
    let y = (((p[1] - min[1]) * scale_inv[1]).clamp(0.0, 1.0) * 1023.0).round() as u32;
    let z = (((p[2] - min[2]) * scale_inv[2]).clamp(0.0, 1.0) * 1023.0).round() as u32;
    expand_bits_10(x) | (expand_bits_10(y) << 1) | (expand_bits_10(z) << 2)
}

/// Partitions `mesh` into spatial Morton-ordered clusters of `<= 128` tris and `<= 128` verts.
pub fn clusterize_mesh(mesh: &SourceMesh) -> Vec<Cluster> {
    clusterize_mesh_internal(mesh, None)
}

/// Partitions `mesh` into chunk-aligned Morton-ordered clusters (`chunks_x x chunks_z`).
pub fn clusterize_mesh_chunked(mesh: &SourceMesh, chunks_x: u32, chunks_z: u32) -> Vec<Cluster> {
    clusterize_mesh_internal(mesh, Some((chunks_x.max(1), chunks_z.max(1))))
}

fn clusterize_mesh_internal(
    mesh: &SourceMesh,
    chunk_dims: Option<(u32, u32)>,
) -> Vec<Cluster> {
    if mesh.indices.is_empty() || mesh.positions.is_empty() {
        return Vec::new();
    }

    if chunk_dims.is_none() {
        let opt_indices =
            crate::optimize::optimize_mesh_vertex_cache(&mesh.indices, mesh.positions.len());
        let batch = crate::optimize::build_meshlets(
            &mesh.positions,
            &opt_indices,
            MAX_CLUSTER_VERTS,
            MAX_CLUSTER_TRIS,
            if mesh.is_foliage { 0.0 } else { 0.25 },
        );
        let build_one = |cid: usize| {
            let desc = &batch.descriptors[cid];
            let v0 = desc.vertex_offset as usize;
            let v1 = v0 + desc.vertex_count as usize;
            let t0 = desc.triangle_offset as usize;
            let t1 = t0 + desc.triangle_count as usize;
            let src_verts = batch.vertex_indices[v0..v1].to_vec();
            let mut local_positions = Vec::with_capacity(src_verts.len());
            let mut local_normals = Vec::with_capacity(src_verts.len());
            let mut local_colors = Vec::with_capacity(src_verts.len());
            for &sv in &src_verts {
                let vi = sv as usize;
                local_positions.push(mesh.positions[vi]);
                local_normals.push(mesh.normals.get(vi).copied().unwrap_or([0.0, 1.0, 0.0]));
                local_colors.push(mesh.colors.get(vi).copied().unwrap_or([0.7, 0.7, 0.7]));
            }
            let local_tris = batch.triangle_indices[t0..t1].to_vec();
            Cluster::from_local_data(
                cid,
                0,
                &local_positions,
                &local_normals,
                local_colors,
                local_tris,
                src_verts,
                mesh.is_foliage,
                None,
            )
        };
        let count = batch.descriptors.len();
        return if count >= 32 {
            threads::each(count, build_one)
        } else {
            (0..count).map(build_one).collect()
        };
    }

    let (min, max) = compute_aabb(&mesh.positions);
    let extent = [
        (max[0] - min[0]).max(0.0),
        (max[1] - min[1]).max(0.0),
        (max[2] - min[2]).max(0.0),
    ];
    let scale_inv = compute_scale_inv(extent);

    // Sort triangles by (chunk_key, morton_code, tri_idx).
    let mut tri_keys: Vec<(u64, u32, usize)> = Vec::with_capacity(mesh.indices.len());
    for (ti, &[a, b, c]) in mesh.indices.iter().enumerate() {
        let pa = mesh.positions[a as usize];
        let pb = mesh.positions[b as usize];
        let pc = mesh.positions[c as usize];
        let centroid = [
            (pa[0] + pb[0] + pc[0]) / 3.0,
            (pa[1] + pb[1] + pc[1]) / 3.0,
            (pa[2] + pb[2] + pc[2]) / 3.0,
        ];
        let morton = morton_code_3d(centroid, min, scale_inv);
        let chunk_key = if let Some((cx_cnt, cz_cnt)) = chunk_dims {
            let tx = ((centroid[0] - min[0]) * scale_inv[0]).clamp(0.0, 0.999_999);
            let tz = ((centroid[2] - min[2]) * scale_inv[2]).clamp(0.0, 0.999_999);
            let cx = (tx * cx_cnt as f32) as u64;
            let cz = (tz * cz_cnt as f32) as u64;
            (cz << 32) | cx
        } else {
            0
        };
        tri_keys.push((chunk_key, morton, ti));
    }
    tri_keys.sort_unstable();

    let vcount = mesh.positions.len();
    let mut stamp = vec![0u32; vcount];
    let mut local_map = vec![0u8; vcount];
    let mut cur_stamp = 1u32;

    let mut local_positions: Vec<[f32; 3]> = Vec::with_capacity(MAX_CLUSTER_VERTS);
    let mut local_normals: Vec<[f32; 3]> = Vec::with_capacity(MAX_CLUSTER_VERTS);
    let mut local_colors: Vec<[f32; 3]> = Vec::with_capacity(MAX_CLUSTER_VERTS);
    let mut local_src_verts: Vec<u32> = Vec::with_capacity(MAX_CLUSTER_VERTS);
    let mut local_tris: Vec<[u8; 3]> = Vec::with_capacity(MAX_CLUSTER_TRIS);

    let mut clusters = Vec::new();
    let mut cur_chunk_key = tri_keys[0].0;

    let flush_cluster = |clusters: &mut Vec<Cluster>,
                         local_positions: &mut Vec<[f32; 3]>,
                         local_normals: &mut Vec<[f32; 3]>,
                         local_colors: &mut Vec<[f32; 3]>,
                         local_src_verts: &mut Vec<u32>,
                         local_tris: &mut Vec<[u8; 3]>,
                         chunk_key: u64| {
        if local_tris.is_empty() {
            return;
        }
        let chunk_coord = chunk_dims.map(|_| [(chunk_key & 0xFFFF_FFFF) as u32, (chunk_key >> 32) as u32]);
        let cid = clusters.len();
        let c = Cluster::from_local_data(
            cid,
            0,
            local_positions,
            local_normals,
            std::mem::take(local_colors),
            std::mem::take(local_tris),
            std::mem::take(local_src_verts),
            mesh.is_foliage,
            chunk_coord,
        );
        clusters.push(c);
        local_positions.clear();
        local_normals.clear();
    };

    for &(chunk_key, _, ti) in &tri_keys {
        if chunk_dims.is_some() && chunk_key != cur_chunk_key {
            flush_cluster(
                &mut clusters,
                &mut local_positions,
                &mut local_normals,
                &mut local_colors,
                &mut local_src_verts,
                &mut local_tris,
                cur_chunk_key,
            );
            cur_chunk_key = chunk_key;
            cur_stamp += 1;
        }

        let tri = mesh.indices[ti];
        // Count distinct new vertices needed by this triangle.
        let mut new_verts = 0usize;
        for i in 0..3 {
            let vi = tri[i] as usize;
            let seen_in_tri = (0..i).any(|j| tri[j] as usize == vi);
            if !seen_in_tri && stamp[vi] != cur_stamp {
                new_verts += 1;
            }
        }

        if local_tris.len() + 1 > MAX_CLUSTER_TRIS
            || local_positions.len() + new_verts > MAX_CLUSTER_VERTS
        {
            flush_cluster(
                &mut clusters,
                &mut local_positions,
                &mut local_normals,
                &mut local_colors,
                &mut local_src_verts,
                &mut local_tris,
                cur_chunk_key,
            );
            cur_stamp += 1;
        }

        let mut ltri = [0u8; 3];
        for i in 0..3 {
            let vi = tri[i] as usize;
            if stamp[vi] != cur_stamp {
                let li = local_positions.len() as u8;
                stamp[vi] = cur_stamp;
                local_map[vi] = li;
                local_positions.push(mesh.positions[vi]);
                local_normals.push(
                    mesh.normals
                        .get(vi)
                        .copied()
                        .unwrap_or([0.0, 1.0, 0.0]),
                );
                local_colors.push(
                    mesh.colors
                        .get(vi)
                        .copied()
                        .unwrap_or([0.7, 0.7, 0.7]),
                );
                local_src_verts.push(tri[i]);
            }
            ltri[i] = local_map[vi];
        }
        local_tris.push(ltri);
    }

    flush_cluster(
        &mut clusters,
        &mut local_positions,
        &mut local_normals,
        &mut local_colors,
        &mut local_src_verts,
        &mut local_tris,
        cur_chunk_key,
    );

    clusters
}

/// Validates that a cluster respects `MAX_CLUSTER_TRIS` and `MAX_CLUSTER_VERTS` and valid indices.
pub(crate) fn debug_assert_cluster_valid(c: &Cluster) {
    debug_assert!(c.tris.len() <= MAX_CLUSTER_TRIS);
    debug_assert!(c.verts_q.len() <= MAX_CLUSTER_VERTS);
    debug_assert_eq!(c.verts_q.len(), c.normals_oct.len());
    debug_assert_eq!(c.verts_q.len(), c.colors.len());
    let n = c.verts_q.len();
    for &[a, b, d] in &c.tris {
        debug_assert!((a as usize) < n);
        debug_assert!((b as usize) < n);
        debug_assert!((d as usize) < n);
    }
    let _ = dot3(c.cone_axis, c.cone_axis);
}
