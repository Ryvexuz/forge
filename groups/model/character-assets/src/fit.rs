//! `fit-reference` anatomical landmark & silhouette fitting using `sculpt::SculptMesh`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use scene::character::{CharacterBundle, PhysicsRole, SubMesh};
use sculpt::brush::{apply_dab, SculptDab};
use sculpt::mesh::SculptMesh;

use crate::mesh_ops::character_sculpt_config;

#[derive(Debug, Clone, PartialEq)]
pub struct FitTargetConfig {
    pub waist_half_width_m: f64,
    pub hip_half_width_m: f64,
    pub bust_projection_z_m: f64,
    pub glute_projection_z_m: f64,
    pub shoulder_half_width_m: f64,
    pub head_half_width_m: f64,
    pub sculpt_strength: f64,
}

impl Default for FitTargetConfig {
    fn default() -> Self {
        Self {
            waist_half_width_m: 0.112,
            hip_half_width_m: 0.204,
            bust_projection_z_m: 0.238,
            glute_projection_z_m: -0.148,
            shoulder_half_width_m: 0.180,
            head_half_width_m: 0.071,
            sculpt_strength: 1.0,
        }
    }
}

impl FitTargetConfig {
    pub fn from_toml_str(raw: &str) -> Result<Self, String> {
        let mut map = BTreeMap::new();
        for (li, line) in raw.lines().enumerate() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') || t.starts_with('[') {
                continue;
            }
            let Some((k, v)) = t.split_once('=') else {
                return Err(format!("malformed line {}", li + 1));
            };
            let val_str = v.split('#').next().unwrap_or("").trim();
            let val: f64 = val_str
                .parse()
                .map_err(|_| format!("invalid float on line {}", li + 1))?;
            if !val.is_finite() {
                return Err(format!("non-finite float on line {}", li + 1));
            }
            map.insert(k.trim().to_owned(), val);
        }
        let mut cfg = Self::default();
        if let Some(&v) = map.get("waist_half_width_m") {
            cfg.waist_half_width_m = v.clamp(0.08, 0.20);
        }
        if let Some(&v) = map.get("hip_half_width_m") {
            cfg.hip_half_width_m = v.clamp(0.14, 0.28);
        }
        if let Some(&v) = map.get("bust_projection_z_m") {
            cfg.bust_projection_z_m = v.clamp(0.12, 0.32);
        }
        if let Some(&v) = map.get("glute_projection_z_m") {
            cfg.glute_projection_z_m = v.clamp(-0.24, -0.08);
        }
        if let Some(&v) = map.get("shoulder_half_width_m") {
            cfg.shoulder_half_width_m = v.clamp(0.13, 0.24);
        }
        if let Some(&v) = map.get("head_half_width_m") {
            cfg.head_half_width_m = v.clamp(0.055, 0.095);
        }
        if let Some(&v) = map.get("sculpt_strength") {
            cfg.sculpt_strength = v.clamp(0.0, 1.0);
        }
        Ok(cfg)
    }

    pub fn load_file(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
        Self::from_toml_str(&text)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LandmarkMetrics {
    pub waist_half_width_m: f64,
    pub hip_half_width_m: f64,
    pub bust_max_z_m: f64,
    pub glute_min_z_m: f64,
    pub head_half_width_m: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FitReport {
    pub before: LandmarkMetrics,
    pub after: LandmarkMetrics,
    pub displaced_vertices: usize,
}

fn is_torso_bone(bone_idx: u16) -> bool {
    matches!(bone_idx, 0..=4 | 11 | 12 | 39 | 40)
}

pub fn measure_landmarks(bundle: &CharacterBundle) -> LandmarkMetrics {
    let mut waist_x = 0.0_f64;
    let mut hip_x = 0.0_f64;
    let mut bust_z = 0.0_f64;
    let mut glute_z = 0.0_f64;
    let mut head_x = 0.0_f64;

    for sub in &bundle.submeshes {
        if sub.name == "body_skin" {
            for (vi, p) in sub.positions.iter().enumerate() {
                if !is_torso_bone(sub.skin_indices[vi][0]) {
                    continue;
                }
                let x = f64::from(p[0]);
                let y = f64::from(p[1]);
                let z = f64::from(p[2]);
                if (1.05..=1.09).contains(&y) {
                    waist_x = waist_x.max(x.abs());
                }
                if (0.87..=0.93).contains(&y) {
                    hip_x = hip_x.max(x.abs());
                    glute_z = glute_z.min(z);
                }
                if (1.13..=1.25).contains(&y) {
                    bust_z = bust_z.max(z);
                }
            }
        } else if sub.name == "head_face_neck" {
            for p in &sub.positions {
                let x = f64::from(p[0]);
                let y = f64::from(p[1]);
                if (1.56..=1.64).contains(&y) {
                    head_x = head_x.max(x.abs());
                }
            }
        }
    }

    LandmarkMetrics {
        waist_half_width_m: waist_x,
        hip_half_width_m: hip_x,
        bust_max_z_m: bust_z,
        glute_min_z_m: glute_z,
        head_half_width_m: head_x,
    }
}

/// Applies `sculpt`-guided landmark fitting displacements to `body_skin` and `head_face_neck`,
/// then re-projects garment vertices to maintain layered cloth clearance.
pub fn fit_bundle_to_reference(
    bundle: &mut CharacterBundle,
    cfg: &FitTargetConfig,
) -> Result<FitReport, String> {
    let before = measure_landmarks(bundle);
    let mut displaced_vertices = 0_usize;

    let d_waist = (cfg.waist_half_width_m - before.waist_half_width_m) * cfg.sculpt_strength;
    let d_hip = (cfg.hip_half_width_m - before.hip_half_width_m) * cfg.sculpt_strength;
    let d_bust = (cfg.bust_projection_z_m - before.bust_max_z_m) * cfg.sculpt_strength;
    let d_glute = (cfg.glute_projection_z_m - before.glute_min_z_m) * cfg.sculpt_strength;
    let d_head = (cfg.head_half_width_m - before.head_half_width_m) * cfg.sculpt_strength;

    let sculpt_cfg = character_sculpt_config();

    if let Some(body) = bundle.submeshes.iter_mut().find(|s| s.name == "body_skin") {
        // Apply dabs on lateral waist/hips, bust apices, and glute apices via SculptMesh
        // masking out arms/legs so torso dabs never touch adjacent forearms/wrists.
        let torso_masks: Vec<f64> = body
            .skin_indices
            .iter()
            .map(|idx| if is_torso_bone(idx[0]) { 1.0 } else { 0.0 })
            .collect();
        let mut sm = submesh_to_sculpt_mesh(body, torso_masks, &sculpt_cfg)?;
        let dabs = [
            // Waist L & R pinch/relax
            SculptDab {
                x: before.waist_half_width_m,
                y: 1.07,
                z: 0.0,
                radius: 0.11,
                strength: d_waist.clamp(-0.04, 0.04),
                pressure: 1.0,
                spacing: 0.1,
                stabilizer: 0.0,
                timestamp_us: 1,
            },
            SculptDab {
                x: -before.waist_half_width_m,
                y: 1.07,
                z: 0.0,
                radius: 0.11,
                strength: d_waist.clamp(-0.04, 0.04),
                pressure: 1.0,
                spacing: 0.1,
                stabilizer: 0.0,
                timestamp_us: 2,
            },
            // Hip L & R contour
            SculptDab {
                x: before.hip_half_width_m,
                y: 0.90,
                z: 0.0,
                radius: 0.12,
                strength: d_hip.clamp(-0.05, 0.05),
                pressure: 1.0,
                spacing: 0.1,
                stabilizer: 0.0,
                timestamp_us: 3,
            },
            SculptDab {
                x: -before.hip_half_width_m,
                y: 0.90,
                z: 0.0,
                radius: 0.12,
                strength: d_hip.clamp(-0.05, 0.05),
                pressure: 1.0,
                spacing: 0.1,
                stabilizer: 0.0,
                timestamp_us: 4,
            },
            // Bust L & R projection
            SculptDab {
                x: 0.095,
                y: 1.178,
                z: before.bust_max_z_m,
                radius: 0.11,
                strength: d_bust.clamp(-0.05, 0.05),
                pressure: 1.0,
                spacing: 0.1,
                stabilizer: 0.0,
                timestamp_us: 5,
            },
            SculptDab {
                x: -0.095,
                y: 1.178,
                z: before.bust_max_z_m,
                radius: 0.11,
                strength: d_bust.clamp(-0.05, 0.05),
                pressure: 1.0,
                spacing: 0.1,
                stabilizer: 0.0,
                timestamp_us: 6,
            },
            // Glute L & R projection
            SculptDab {
                x: 0.090,
                y: 0.895,
                z: before.glute_min_z_m,
                radius: 0.11,
                strength: (-d_glute).clamp(-0.04, 0.04),
                pressure: 1.0,
                spacing: 0.1,
                stabilizer: 0.0,
                timestamp_us: 7,
            },
            SculptDab {
                x: -0.090,
                y: 0.895,
                z: before.glute_min_z_m,
                radius: 0.11,
                strength: (-d_glute).clamp(-0.04, 0.04),
                pressure: 1.0,
                spacing: 0.1,
                stabilizer: 0.0,
                timestamp_us: 8,
            },
        ];
        for dab in &dabs {
            if dab.strength.abs() > 1e-6 {
                displaced_vertices += apply_dab(&mut sm, dab, &sculpt_cfg).map_err(|e| e.to_string())?;
            }
        }
        apply_sculpt_back_to_submesh(&sm, body);
    }

    if let Some(head) = bundle.submeshes.iter_mut().find(|s| s.name == "head_face_neck")
        && d_head.abs() > 1e-6
    {
        let masks = vec![1.0_f64; head.positions.len()];
        let mut sm = submesh_to_sculpt_mesh(head, masks, &sculpt_cfg)?;
        for sign in [1.0, -1.0] {
            let dab = SculptDab {
                x: sign * before.head_half_width_m,
                y: 1.59,
                z: 0.01,
                radius: 0.06,
                strength: d_head.clamp(-0.02, 0.02),
                pressure: 1.0,
                spacing: 0.1,
                stabilizer: 0.0,
                timestamp_us: 20,
            };
            displaced_vertices += apply_dab(&mut sm, &dab, &sculpt_cfg).map_err(|e| e.to_string())?;
        }
        apply_sculpt_back_to_submesh(&sm, head);
    }

    // Re-fit garments around displaced body_skin so cloth clearance stays strictly positive.
    if displaced_vertices > 0 {
        let body_clone = bundle
            .submeshes
            .iter()
            .find(|s| s.name == "body_skin")
            .cloned();
        if let Some(body_ref) = body_clone {
            for sub in &mut bundle.submeshes {
                let clearance = match sub.physics_role {
                    PhysicsRole::ClothLeggings => 0.0020,
                    PhysicsRole::ClothTop => 0.0038,
                    PhysicsRole::ClothStrap => 0.0030,
                    _ => continue,
                };
                for p in &mut sub.positions {
                    let out = push_outside_verts(&body_ref, *p, clearance);
                    *p = out;
                }
            }
        }
    }

    let after = measure_landmarks(bundle);
    Ok(FitReport {
        before,
        after,
        displaced_vertices,
    })
}

fn submesh_to_sculpt_mesh(
    sub: &SubMesh,
    masks: Vec<f64>,
    cfg: &sculpt::config::SculptConfig,
) -> Result<SculptMesh, String> {
    let pos: Vec<[f64; 3]> = sub
        .positions
        .iter()
        .map(|p| [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])])
        .collect();
    let tris: Vec<[usize; 3]> = sub
        .indices
        .iter()
        .map(|&[a, b, c]| [a as usize, b as usize, c as usize])
        .collect();
    SculptMesh::from_parts(pos, masks, tris, cfg).map_err(|e| e.to_string())
}

fn apply_sculpt_back_to_submesh(sm: &SculptMesh, sub: &mut SubMesh) {
    for (i, p) in sm.positions.iter().enumerate() {
        sub.positions[i] = [p[0] as f32, p[1] as f32, p[2] as f32];
    }
    for (i, n) in sm.normals.iter().enumerate() {
        sub.normals[i] = [n[0] as f32, n[1] as f32, n[2] as f32];
    }
}

fn push_outside_verts(body: &SubMesh, p: [f32; 3], clearance: f32) -> [f32; 3] {
    let mut best_d2 = f32::INFINITY;
    let mut best_vi = 0_usize;
    for (vi, &bp) in body.positions.iter().enumerate() {
        if (bp[1] - p[1]).abs() > 0.08 {
            continue;
        }
        let dx = p[0] - bp[0];
        let dy = p[1] - bp[1];
        let dz = p[2] - bp[2];
        let d2 = dx * dx + dy * dy + dz * dz;
        if d2 < best_d2 {
            best_d2 = d2;
            best_vi = vi;
        }
    }
    if !best_d2.is_finite() {
        return p;
    }
    let bp = body.positions[best_vi];
    let bn = body.normals[best_vi];
    let sd = (p[0] - bp[0]) * bn[0] + (p[1] - bp[1]) * bn[1] + (p[2] - bp[2]) * bn[2];
    if sd < clearance {
        let push = clearance - sd;
        [p[0] + bn[0] * push, p[1] + bn[1] * push, p[2] + bn[2] * push]
    } else {
        p
    }
}
