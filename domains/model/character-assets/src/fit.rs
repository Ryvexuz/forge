//! `fit-reference` anatomical landmark & silhouette fitting using smooth C1 manifold
//! cross-section deformation fields and reference silhouette profiles.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use scene::character::{CharacterBundle, PhysicsRole, SubMesh};

use crate::mesh_ops::recompute_submesh_tangents_and_normals;
use crate::weld_boundary_pair;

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

/// Cross-section silhouette ratios extracted from a reference turnaround image (`overview_B.png`).
#[derive(Debug, Clone, PartialEq)]
pub struct ReferenceSilhouetteProfile {
    pub waist_half_width_m: f64,
    pub hip_half_width_m: f64,
    pub bust_front_z_m: f64,
    pub bust_back_z_m: f64,
    pub shoulder_half_width_m: f64,
    pub head_half_width_m: f64,
    pub slices: Vec<(f64, f64, f64, f64)>,
}

impl ReferenceSilhouetteProfile {
    pub fn from_profile_str(raw: &str) -> Result<Self, String> {
        let mut scalars = BTreeMap::new();
        let mut slices = Vec::new();
        for (li, line) in raw.lines().enumerate() {
            let t = line.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let Some((k, v)) = t.split_once('=') else {
                return Err(format!("malformed profile line {}", li + 1));
            };
            let key = k.trim();
            let val_s = v.trim();
            if key == "slice" {
                let parts: Vec<&str> = val_s.split(',').collect();
                if parts.len() != 4 {
                    return Err(format!("malformed slice on line {}", li + 1));
                }
                let h = parts[0].parse::<f64>().map_err(|_| format!("bad slice h line {}", li + 1))?;
                let hw = parts[1].parse::<f64>().map_err(|_| format!("bad slice hw line {}", li + 1))?;
                let zf = parts[2].parse::<f64>().map_err(|_| format!("bad slice zf line {}", li + 1))?;
                let zb = parts[3].parse::<f64>().map_err(|_| format!("bad slice zb line {}", li + 1))?;
                if h.is_finite() && hw.is_finite() && zf.is_finite() && zb.is_finite() {
                    slices.push((h, hw, zf, zb));
                }
            } else if let Ok(f) = val_s.parse::<f64>()
                && f.is_finite()
            {
                scalars.insert(key.to_owned(), f);
            }
        }
        let sample_hw = |h_lo: f64, h_hi: f64, fallback: f64| -> f64 {
            let vals: Vec<f64> = slices
                .iter()
                .filter(|&&(h, _, _, _)| h >= h_lo && h <= h_hi)
                .map(|&(_, hw, _, _)| hw)
                .collect();
            if vals.is_empty() {
                fallback
            } else {
                vals.iter().sum::<f64>() / (vals.len() as f64)
            }
        };
        let waist_raw = scalars.get("waist_half_width_m").copied().unwrap_or(0.116);
        let waist_slice = sample_hw(1.00, 1.07, waist_raw);
        let hip_raw = scalars.get("hip_half_width_m").copied().unwrap_or(0.180);
        let hip_slice = sample_hw(0.85, 0.92, hip_raw);
        Ok(Self {
            waist_half_width_m: waist_raw.min(waist_slice).clamp(0.106, 0.138),
            hip_half_width_m: hip_raw.max(hip_slice).clamp(0.166, 0.204),
            bust_front_z_m: scalars.get("bust_front_z_m").copied().unwrap_or(0.175).clamp(0.140, 0.220),
            bust_back_z_m: scalars.get("bust_back_z_m").copied().unwrap_or(0.120).clamp(0.080, 0.165),
            shoulder_half_width_m: scalars.get("shoulder_half_width_m").copied().unwrap_or(0.156).clamp(0.145, 0.178),
            head_half_width_m: (scalars.get("head_half_width_m").copied().unwrap_or(0.095) * 0.69).clamp(0.064, 0.072),
            slices,
        })
    }

    pub fn load_file(path: &Path) -> Result<Self, String> {
        let text = fs::read_to_string(path).map_err(|e| e.to_string())?;
        Self::from_profile_str(&text)
    }

    /// Converts image-extracted proportions into an anatomically bounded [`FitTargetConfig`].
    #[must_use]
    pub fn to_fit_target_config(&self, current: &LandmarkMetrics) -> FitTargetConfig {
        // Blend extracted silhouette proportions with current skeletal frame while ensuring smooth natural curves
        let target_waist = self.waist_half_width_m.clamp(0.106, 0.124).min(current.waist_half_width_m + 0.004);
        let target_hip = self.hip_half_width_m.clamp(0.176, 0.192);
        let target_bust_z = (self.bust_front_z_m + 0.014).clamp(0.168, 0.178);
        let target_glute_z = -(self.bust_back_z_m).clamp(0.120, 0.130);
        FitTargetConfig {
            waist_half_width_m: target_waist,
            hip_half_width_m: target_hip,
            bust_projection_z_m: target_bust_z,
            glute_projection_z_m: target_glute_z,
            shoulder_half_width_m: self.shoulder_half_width_m.clamp(0.150, 0.170),
            head_half_width_m: self.head_half_width_m.clamp(0.065, 0.071),
            sculpt_strength: 1.0,
        }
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

/// Smooth C1 bell kernel on `[-1, 1]` (`0` outside).
#[inline]
fn c1_bell(dist: f64, radius: f64) -> f64 {
    let t = (dist.abs() / radius.max(1e-6)).clamp(0.0, 1.0);
    let u = 1.0 - t;
    u * u * (3.0 - 2.0 * u)
}

/// Applies smooth C1 Hermite cross-section & landmark manifold deformation fields to `body_skin`,
/// `head_face_neck`, `lips`, and garments, keeping arm skin/hands unpinched and cloth clearances positive.
#[deprecated(
    note = "Section 14: procedural trig-cage anatomy iteration is deprecated in favor of open artist .glb/.vrm ingestion (`character_assets::open_human`)"
)]
pub fn fit_bundle_to_reference(
    bundle: &mut CharacterBundle,
    cfg: &FitTargetConfig,
) -> Result<FitReport, String> {
    let before = measure_landmarks(bundle);
    let mut displaced_vertices = 0_usize;
    let strength = cfg.sculpt_strength.clamp(0.0, 1.0);
    if strength <= 1e-6 {
        return Ok(FitReport {
            before,
            after: before,
            displaced_vertices: 0,
        });
    }

    let r_waist_x = 1.0
        + ((cfg.waist_half_width_m / before.waist_half_width_m.max(0.05)) - 1.0).clamp(-0.22, 0.22)
            * strength;
    let r_hip_x = 1.0
        + ((cfg.hip_half_width_m / before.hip_half_width_m.max(0.05)) - 1.0).clamp(-0.20, 0.25)
            * strength;
    let r_bust_z = 1.0
        + ((cfg.bust_projection_z_m / before.bust_max_z_m.max(0.08)) - 1.0).clamp(-0.20, 0.28)
            * strength;
    let r_glute_z = 1.0
        + ((cfg.glute_projection_z_m.abs() / before.glute_min_z_m.abs().max(0.06)) - 1.0)
            .clamp(-0.20, 0.25)
            * strength;
    let r_head_x = 1.0
        + ((cfg.head_half_width_m / before.head_half_width_m.max(0.04)) - 1.0).clamp(-0.14, 0.14)
            * strength;

    let warp_torso_point = |p: [f32; 3], allow_x: bool| -> [f32; 3] {
        let x = f64::from(p[0]);
        let y = f64::from(p[1]);
        let z = f64::from(p[2]);

        let w_waist = c1_bell(y - 1.068, 0.115);
        let w_hip = c1_bell(y - 0.898, 0.185);
        let w_bust = c1_bell(y - 1.186, 0.130);

        let sx = if allow_x {
            let s = 1.0 + (r_waist_x - 1.0) * w_waist + (r_hip_x - 1.0) * w_hip;
            s.clamp(0.78, 1.28)
        } else {
            1.0
        };
        let sz_f = if z > 0.0 {
            let z_mask = (z / 0.040).clamp(0.0, 1.0);
            1.0 + (r_bust_z - 1.0) * w_bust * z_mask + (r_waist_x - 1.0) * 0.35 * w_waist * z_mask
        } else {
            1.0
        };
        let sz_b = if z < 0.0 {
            let z_mask = ((-z) / 0.045).clamp(0.0, 1.0);
            1.0 + (r_glute_z - 1.0) * w_hip * z_mask + (r_waist_x - 1.0) * 0.35 * w_waist * z_mask
        } else {
            1.0
        };
        let sz = if z >= 0.0 { sz_f } else { sz_b };

        [(x * sx) as f32, p[1], (z * sz) as f32]
    };

    for sub in &mut bundle.submeshes {
        match sub.name.as_str() {
            "body_skin" => {
                for vi in 0..sub.positions.len() {
                    if !is_torso_bone(sub.skin_indices[vi][0]) {
                        continue;
                    }
                    let old_p = sub.positions[vi];
                    // Exclude lateral deltoid armhole ring so abducted arms never shear
                    let allow_x = old_p[1] < 1.24 || old_p[0].abs() < 0.135;
                    let new_p = warp_torso_point(old_p, allow_x);
                    if (new_p[0] - old_p[0]).abs()
                        + (new_p[1] - old_p[1]).abs()
                        + (new_p[2] - old_p[2]).abs()
                        > 1e-6
                    {
                        sub.positions[vi] = new_p;
                        displaced_vertices += 1;
                    }
                }
                recompute_submesh_tangents_and_normals(sub);
            }
            "camisole_top" | "leggings" => {
                for vi in 0..sub.positions.len() {
                    let old_p = sub.positions[vi];
                    let allow_x = old_p[1] < 1.24 || old_p[0].abs() < 0.145;
                    let new_p = warp_torso_point(old_p, allow_x);
                    if (new_p[0] - old_p[0]).abs()
                        + (new_p[1] - old_p[1]).abs()
                        + (new_p[2] - old_p[2]).abs()
                        > 1e-6
                    {
                        sub.positions[vi] = new_p;
                        displaced_vertices += 1;
                    }
                }
                recompute_submesh_tangents_and_normals(sub);
            }
            "head_face_neck" | "lips" => {
                if (r_head_x - 1.0).abs() > 1e-5 {
                    for p in &mut sub.positions {
                        let y = f64::from(p[1]);
                        let neck_blend = ((y - 1.495) / 0.055).clamp(0.0, 1.0);
                        let sx = 1.0 + (r_head_x - 1.0) * neck_blend;
                        let new_x = (f64::from(p[0]) * sx) as f32;
                        if (new_x - p[0]).abs() > 1e-6 {
                            p[0] = new_x;
                            displaced_vertices += 1;
                        }
                    }
                    recompute_submesh_tangents_and_normals(sub);
                }
            }
            _ => {}
        }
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
                    PhysicsRole::ClothLeggings => 0.0022,
                    PhysicsRole::ClothTop => 0.0044,
                    PhysicsRole::ClothStrap => 0.0030,
                    _ => continue,
                };
                for p in &mut sub.positions {
                    *p = push_outside_verts(&body_ref, *p, clearance);
                }
                recompute_submesh_tangents_and_normals(sub);
            }
        }
    }

    weld_boundary_pair(&mut bundle.submeshes, "body_skin", "head_face_neck", 0.008, true);
    weld_boundary_pair(&mut bundle.submeshes, "head_face_neck", "lips", 0.008, true);

    let after = measure_landmarks(bundle);
    Ok(FitReport {
        before,
        after,
        displaced_vertices,
    })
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
