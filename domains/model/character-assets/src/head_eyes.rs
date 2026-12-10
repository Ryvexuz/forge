//! Anatomical female head, face, softly parted cupid's-bow lips + inner mouth recess,
//! ears, seamless neck collar, eyeballs (sclera + concave iris + convex refractive cornea dome),
//! upper/lower eyelashes, arched eyebrow hair cards, and sculpted blonde hair scalp/braid base cap.

use std::f64::consts::PI;

use scene::character::{AtlasLayout, AtlasRegionId, PhysicsRole, SubMesh};
use sculpt::brush::SculptDab;

use crate::mesh_ops::{finalize_submesh, CageBuilder, SculptRefinement, SubMeshSpec};
use crate::skeleton_rig::{AnatomicalRig, SkinRegionHint};

const EYE_L_CENTER: [f64; 3] = [0.0315, 1.605, 0.0718];
const EYE_R_CENTER: [f64; 3] = [-0.0315, 1.605, 0.0718];
const EYE_RADIUS: f64 = 0.0102;

fn to_f64_uv(uv: [f32; 2]) -> [f64; 2] {
    [f64::from(uv[0]), f64::from(uv[1])]
}

fn head_face_uv(p: [f64; 3]) -> [f64; 2] {
    if p[2] > -0.015 && p[0].abs() < 0.070 && p[1] >= 1.480 {
        // Landmark-calibrated linear projection:
        // mouth (0, 1.534) -> [0.35, 0.22]
        // eyes (±0.0325, 1.605) -> [0.24, 0.48] and [0.46, 0.48]
        // brows (±0.0325, 1.628) -> [0.24, 0.56] and [0.46, 0.56]
        let u = 0.35 + p[0] * (0.11 / 0.0325);
        let v = 0.22 + (p[1] - 1.534) * (0.26 / 0.071);
        [
            u.clamp(
                f64::from(AtlasLayout::HEAD_FACE_FRONT.u_min) + 0.002,
                f64::from(AtlasLayout::HEAD_FACE_FRONT.u_max) - 0.002,
            ),
            v.clamp(
                f64::from(AtlasLayout::HEAD_FACE_FRONT.v_min) + 0.002,
                f64::from(AtlasLayout::HEAD_FACE_FRONT.v_max) - 0.002,
            ),
        ]
    } else {
        let ang = p[0].atan2(p[2]);
        let u_loc = ((ang / (2.0 * PI)) + 0.5).clamp(0.02, 0.98) as f32;
        let v_loc = ((p[1] - 1.465) / (1.720 - 1.465)).clamp(0.02, 0.98) as f32;
        to_f64_uv(AtlasLayout::HEAD_FACE_NECK.map_uv(u_loc, v_loc))
    }
}

/// Builds `head_face_neck`, `lips`, `eye_sclera`, `eye_iris`, `eye_cornea`, `eyelashes`,
/// `eyebrows`, `hair_scalp_cap`, and `hair_braid_and_locks`.
#[allow(clippy::too_many_arguments)]
pub fn build_head_and_eyes(
    rig: &AnatomicalRig,
    subdiv_levels: usize,
    mat_head: u32,
    mat_lips: u32,
    mat_cornea: u32,
    mat_iris: u32,
    mat_sclera: u32,
    mat_eyelash: u32,
    mat_eyebrow: u32,
    mat_hair_cap: u32,
) -> Vec<SubMesh> {
    let (head_sub, lip_ring_verts, lip_ring_pts) = build_head_cage(rig, subdiv_levels, mat_head);
    let lips_sub = build_lips_submesh(rig, subdiv_levels, mat_lips, &lip_ring_verts, &lip_ring_pts);
    let (sclera_sub, iris_sub, cornea_sub) =
        build_eye_meshes(rig, subdiv_levels, mat_sclera, mat_iris, mat_cornea);
    let lash_sub = build_eyelashes_submesh(rig, mat_eyelash);
    let brow_sub = build_eyebrows_submesh(rig, mat_eyebrow);
    let hair_cap = build_hair_scalp_cap(rig, subdiv_levels.min(2), mat_hair_cap);
    let hair_cards = build_hair_braid_and_locks(rig, subdiv_levels.min(1), mat_hair_cap);

    vec![
        head_sub,
        lips_sub,
        sclera_sub,
        iris_sub,
        cornea_sub,
        lash_sub,
        brow_sub,
        hair_cap,
        hair_cards,
    ]
}

fn build_head_cage(
    rig: &AnatomicalRig,
    subdiv_levels: usize,
    material_id: u32,
) -> (SubMesh, Vec<usize>, Vec<[f64; 3]>) {
    let mut cage = CageBuilder::new();
    let n_col = 32_usize;

    // Softer oval face proportions (chin at 1.496, crown at 1.712, cheekbones wider at 0.072).
    let ring_levels: [f64; 15] = [
        1.470, // 0: neck collar (exact match to body_skin top ring)
        1.488, // 1: upper neck
        1.505, // 2: under-chin / neck-jaw transition
        1.498, // 3: chin tip / soft jawline
        1.522, // 4: lower lip / labiomental
        1.536, // 5: mouth level (lips hole)
        1.554, // 6: upper lip / philtrum / cheek
        1.573, // 7: nose tip / zygomatic cheek
        1.594, // 8: lower orbital rim / nose bridge
        1.608, // 9: eye mid level (eye holes)
        1.624, // 10: upper eyelid / brow ridge
        1.646, // 11: lower forehead
        1.674, // 12: upper forehead / hairline
        1.698, // 13: parietal dome
        1.712, // 14: crown perimeter
    ];

    let mut rings: Vec<Vec<usize>> = Vec::with_capacity(ring_levels.len());
    let mut uvs: Vec<Vec<usize>> = Vec::with_capacity(ring_levels.len());
    let mut pts_grid: Vec<Vec<[f64; 3]>> = Vec::with_capacity(ring_levels.len());

    for (ri, &base_y) in ring_levels.iter().enumerate() {
        let mut r_v = Vec::with_capacity(n_col);
        let mut r_uv = Vec::with_capacity(n_col);
        let mut r_p = Vec::with_capacity(n_col);
        for c in 0..n_col {
            let theta = 2.0 * PI * (c as f64) / (n_col as f64);
            let p = eval_head_surface(ri, base_y, theta);
            r_v.push(cage.add_vertex(p));
            r_uv.push(cage.add_uv(head_face_uv(p)));
            r_p.push(p);
        }
        rings.push(r_v);
        uvs.push(r_uv);
        pts_grid.push(r_p);
    }

    let is_mouth_hole = |r: usize, c: usize| -> bool {
        r == 4 && (c == 30 || c == 31 || c == 0 || c == 1)
    };
    let is_eye_hole = |r: usize, c: usize| -> bool {
        (r == 8 || r == 9) && ((c == 2 || c == 3) || (c == 28 || c == 29))
    };
    let is_ear_patch = |r: usize, c: usize| -> bool {
        (5..=8).contains(&r) && ((8..=9).contains(&c) || (22..=23).contains(&c))
    };

    for r in 0..ring_levels.len() - 1 {
        for c in 0..n_col {
            if is_mouth_hole(r, c) || is_eye_hole(r, c) || is_ear_patch(r, c) {
                continue;
            }
            let cn = (c + 1) % n_col;
            cage.add_quad(
                [rings[r][c], rings[r][cn], rings[r + 1][cn], rings[r + 1][c]],
                [uvs[r][c], uvs[r][cn], uvs[r + 1][cn], uvs[r + 1][c]],
            );
        }
    }

    cap_crown(&mut cage, &rings[14], &pts_grid[14]);

    build_eyelid_socket(
        &mut cage,
        &[
            rings[8][2], rings[8][3], rings[8][4],
            rings[9][4], rings[10][4],
            rings[10][3], rings[10][2],
            rings[9][2],
        ],
        EYE_L_CENTER,
    );
    build_eyelid_socket(
        &mut cage,
        &[
            rings[8][28], rings[8][29], rings[8][30],
            rings[9][30], rings[10][30],
            rings[10][29], rings[10][28],
            rings[9][28],
        ],
        EYE_R_CENTER,
    );

    build_ear(
        &mut cage,
        &[
            rings[5][8], rings[5][9], rings[5][10],
            rings[6][10], rings[7][10], rings[8][10], rings[9][10],
            rings[9][9], rings[9][8],
            rings[8][8], rings[7][8], rings[6][8],
        ],
        true,
    );
    build_ear(
        &mut cage,
        &[
            rings[5][22], rings[5][23], rings[5][24],
            rings[6][24], rings[7][24], rings[8][24], rings[9][24],
            rings[9][23], rings[9][22],
            rings[8][22], rings[7][22], rings[6][22],
        ],
        false,
    );

    let lip_ring_verts = vec![
        rings[4][30], rings[4][31], rings[4][0], rings[4][1], rings[4][2],
        rings[5][2], rings[5][1], rings[5][0], rings[5][31], rings[5][30],
    ];
    let lip_ring_pts = vec![
        pts_grid[4][30], pts_grid[4][31], pts_grid[4][0], pts_grid[4][1], pts_grid[4][2],
        pts_grid[5][2], pts_grid[5][1], pts_grid[5][0], pts_grid[5][31], pts_grid[5][30],
    ];

    let spec = SubMeshSpec {
        name: "head_face_neck",
        material_id,
        atlas_region: AtlasRegionId::HeadFace,
        physics_role: PhysicsRole::SoftTissue,
        layer_id: 0,
        sss_group_id: 1,
        skin_hint: SkinRegionHint::HeadNeckCollar,
        subdiv_levels,
        sculpt: SculptRefinement {
            laplacian_passes: 1,
            laplacian_lambda: 0.16,
            dabs: vec![
                // High sculpted zygomatic cheekbones
                SculptDab {
                    x: 0.044,
                    y: 1.588,
                    z: 0.074,
                    radius: 0.034,
                    strength: 0.0052,
                    pressure: 1.0,
                    spacing: 0.1,
                    stabilizer: 0.0,
                    timestamp_us: 10,
                },
                SculptDab {
                    x: -0.044,
                    y: 1.588,
                    z: 0.074,
                    radius: 0.034,
                    strength: 0.0052,
                    pressure: 1.0,
                    spacing: 0.1,
                    stabilizer: 0.0,
                    timestamp_us: 11,
                },
                // Subtle philtrum dimple below nasal septum
                SculptDab {
                    x: 0.0,
                    y: 1.547,
                    z: 0.095,
                    radius: 0.007,
                    strength: -0.0018,
                    pressure: 1.0,
                    spacing: 0.1,
                    stabilizer: 0.0,
                    timestamp_us: 12,
                },
                // Alar nostril crease indentations framing nasal tip
                SculptDab {
                    x: 0.011,
                    y: 1.564,
                    z: 0.097,
                    radius: 0.0046,
                    strength: -0.0016,
                    pressure: 1.0,
                    spacing: 0.1,
                    stabilizer: 0.0,
                    timestamp_us: 13,
                },
                SculptDab {
                    x: -0.011,
                    y: 1.564,
                    z: 0.097,
                    radius: 0.0046,
                    strength: -0.0016,
                    pressure: 1.0,
                    spacing: 0.1,
                    stabilizer: 0.0,
                    timestamp_us: 14,
                },
                // Subtle malar under-cheek hollow tapering jawline
                SculptDab {
                    x: 0.042,
                    y: 1.542,
                    z: 0.068,
                    radius: 0.026,
                    strength: -0.0032,
                    pressure: 1.0,
                    spacing: 0.1,
                    stabilizer: 0.0,
                    timestamp_us: 15,
                },
                SculptDab {
                    x: -0.042,
                    y: 1.542,
                    z: 0.068,
                    radius: 0.026,
                    strength: -0.0032,
                    pressure: 1.0,
                    spacing: 0.1,
                    stabilizer: 0.0,
                    timestamp_us: 16,
                },
            ],
        },
    };

    let sub = finalize_submesh(
        cage.into_attributed(),
        &spec,
        rig,
        |_, _| 1.0,
        |_, _| false,
    );
    (sub, lip_ring_verts, lip_ring_pts)
}

fn eval_head_surface(ri: usize, base_y: f64, theta: f64) -> [f64; 3] {
    let sx = theta.sin();
    let cz = theta.cos();

    // Sleek V-oval female facial widths & refined tapered jawline matching overview_B.png
    // Ring 0 matches body_skin top collar (0.045, 0.044, 0.048) identically.
    let (rx, rz_f, rz_b, y_adj) = match ri {
        0 => (0.045, 0.044, 0.048, 0.0),
        1 => (0.040, 0.042, 0.045, 0.0),
        2 => (0.038, 0.044, 0.047, 0.0),
        3 => {
            let chin_dip = if cz > 0.0 { -0.004 * cz.powi(2) } else { 0.024 * (-cz) };
            (0.042, 0.083, 0.056, chin_dip)
        }
        4 => (0.050, 0.088, 0.068, if cz < 0.0 { 0.014 * (-cz) } else { 0.0 }),
        5 => (0.058, 0.090, 0.077, if cz < 0.0 { 0.010 * (-cz) } else { 0.0 }),
        6 => (0.064, 0.092, 0.083, 0.0),
        7 => (0.070, 0.091, 0.088, 0.0),
        8 => (0.071, 0.086, 0.092, 0.0),
        9 => (0.071, 0.083, 0.093, 0.0),
        10 => (0.072, 0.086, 0.092, 0.0),
        11 => (0.070, 0.085, 0.088, 0.0),
        12 => (0.063, 0.078, 0.080, 0.0),
        13 => (0.046, 0.058, 0.060, 0.0),
        _ => (0.022, 0.028, 0.030, 0.0),
    };

    let mut x = sx * rx;
    let mut y = base_y + y_adj;
    let mut z = if cz >= 0.0 { cz * rz_f } else { cz * rz_b };

    // Refined chin pad prominence
    if cz > 0.78 && (ri == 3 || ri == 4) {
        let chin_w = ((cz - 0.78) / 0.22).clamp(0.0, 1.0) * (-(x / 0.018).powi(2)).exp();
        z += if ri == 3 { 0.0055 } else { 0.0025 } * chin_w;
    }

    // Anatomical nose bridge, straight dorsum, refined projecting tip & sculpted alar nostrils
    if cz > 0.68 && (6..=10).contains(&ri) {
        let ang_w = ((cz - 0.68) / 0.32).clamp(0.0, 1.0);
        let bridge_w = if ri == 7 { 0.0092 } else { 0.0080 };
        let center_w = (-(x / bridge_w).powi(2)).exp();
        let nose_proj = match ri {
            6 => 0.0040,
            7 => 0.0260,
            8 => 0.0156,
            9 => 0.0086,
            10 => 0.0032,
            _ => 0.0,
        };
        z += nose_proj * center_w * ang_w;
        if ri == 7 {
            let ala_w = (-((x.abs() - 0.0112) / 0.0036).powi(2)).exp();
            z += 0.0084 * ala_w;
            y -= 0.0040 * center_w;
        }
    }

    // Taper lower cheek / jawline smoothly toward heart-oval silhouette matching overview_B.png
    if cz > 0.10 && (3..=5).contains(&ri) {
        let jaw_scale = match ri {
            3 => 0.85,
            4 => 0.87,
            _ => 0.91,
        };
        x *= jaw_scale;
    }

    // Gentle recessed orbital pockets around eye centers + sculpted superciliary brow ridge
    if cz > 0.58 && (ri == 8 || ri == 9) {
        let eye_dx = (x.abs() - 0.0315).abs();
        let orbit_w = (-(eye_dx / 0.020).powi(2)).exp();
        z -= 0.0022 * orbit_w;
    }
    if cz > 0.45 && ri == 10 {
        let eye_x = (x.abs() - 0.0315).abs();
        let brow_w = (-(eye_x / 0.019).powi(2)).exp();
        z += 0.0052 * brow_w;
    }

    [x, y, z]
}

fn cap_crown(cage: &mut CageBuilder, rim: &[usize], rim_pts: &[[f64; 3]]) {
    let mut uv_rim = Vec::with_capacity(rim.len());
    for &p in rim_pts {
        uv_rim.push(cage.add_uv(head_face_uv(p)));
    }
    for j in 0..15 {
        let a = j;
        let b = j + 1;
        let c = 31 - (j + 1);
        let d = 31 - j;
        cage.add_quad(
            [rim[a], rim[b], rim[c], rim[d]],
            [uv_rim[a], uv_rim[b], uv_rim[c], uv_rim[d]],
        );
    }
}

fn build_eyelid_socket(cage: &mut CageBuilder, rim: &[usize], eye_center: [f64; 3]) {
    let mut prev = rim.to_vec();
    let mut prev_uv: Vec<usize> = rim
        .iter()
        .map(|&vi| {
            let p = cage.vertices[vi];
            cage.add_uv(head_face_uv([p.x, p.y, p.z]))
        })
        .collect();

    // Smooth recessed eyelid fold + wider open almond palpebral fissure enclosing sclera completely
    let scales = [(0.92, 0.72, 0.0042), (0.82, 0.56, 0.0022)];
    for &(sx, sy, dz) in &scales {
        let mut cur = Vec::with_capacity(8);
        let mut cur_uv = Vec::with_capacity(8);
        for k in 0..8 {
            let ang = (k as f64) * 2.0 * PI / 8.0 + PI * 1.125;
            let dx = ang.cos() * 0.0138 * sx;
            let s_y = ang.sin();
            let y_mul = if s_y < 0.0 { 0.0068 } else { 0.0098 };
            let corner_pinch = 0.80 + 0.20 * s_y.abs();
            let dy = s_y * y_mul * sy * corner_pinch;
            let px = eye_center[0] + dx;
            let py = eye_center[1] + dy;
            let r2 = dx * dx + dy * dy;
            let z_ball = eye_center[2]
                + (EYE_RADIUS * EYE_RADIUS - r2.min(EYE_RADIUS * EYE_RADIUS * 0.90))
                    .max(0.0)
                    .sqrt();
            let pz = (z_ball + dz + 0.0014).max(eye_center[2] + 0.0056);
            let pt = [px, py, pz];
            cur.push(cage.add_vertex(pt));
            cur_uv.push(cage.add_uv(head_face_uv(pt)));
        }
        for k in 0..8 {
            let kn = (k + 1) % 8;
            cage.add_quad(
                [prev[k], prev[kn], cur[kn], cur[k]],
                [prev_uv[k], prev_uv[kn], cur_uv[kn], cur_uv[k]],
            );
        }
        prev = cur;
        prev_uv = cur_uv;
    }
}

fn build_ear(cage: &mut CageBuilder, rim: &[usize], is_left: bool) {
    let sign = if is_left { 1.0 } else { -1.0 };
    let mut prev = rim.to_vec();
    let mut prev_uv: Vec<usize> = (0..12)
        .map(|k| {
            let u = if is_left { 0.10 } else { 0.55 } + 0.35 * (k as f32 / 12.0);
            cage.add_uv(to_f64_uv(AtlasLayout::HEAD_FACE_EARS.map_uv(u, 0.15)))
        })
        .collect();

    let steps = [(0.009, -0.007, 0.85), (0.014, -0.012, 0.55)];
    for (si, &(dx, dz, scale)) in steps.iter().enumerate() {
        let mut cur = Vec::with_capacity(12);
        let mut cur_uv = Vec::with_capacity(12);
        let mut cx = 0.0;
        let mut cy = 0.0;
        let mut cz = 0.0;
        for &vi in rim {
            let p = cage.vertices[vi];
            cx += p.x / 12.0;
            cy += p.y / 12.0;
            cz += p.z / 12.0;
        }
        for k in 0..12 {
            let p = cage.vertices[rim[k]];
            let pt = [
                cx + (p.x - cx) * scale + sign * dx,
                cy + (p.y - cy) * scale,
                cz + (p.z - cz) * scale + dz,
            ];
            cur.push(cage.add_vertex(pt));
            let u = if is_left { 0.10 } else { 0.55 } + 0.35 * (k as f32 / 12.0);
            let v = 0.35 + (si as f32) * 0.25;
            cur_uv.push(cage.add_uv(to_f64_uv(AtlasLayout::HEAD_FACE_EARS.map_uv(u, v))));
        }
        for k in 0..12 {
            let kn = (k + 1) % 12;
            cage.add_quad(
                [prev[k], prev[kn], cur[kn], cur[k]],
                [prev_uv[k], prev_uv[kn], cur_uv[kn], cur_uv[k]],
            );
        }
        prev = cur;
        prev_uv = cur_uv;
    }

    for j in 0..5 {
        let a = j;
        let b = j + 1;
        let c = 11 - (j + 1);
        let d = 11 - j;
        cage.add_quad(
            [prev[a], prev[b], prev[c], prev[d]],
            [prev_uv[a], prev_uv[b], prev_uv[c], prev_uv[d]],
        );
    }
}

fn build_lips_submesh(
    rig: &AnatomicalRig,
    subdiv_levels: usize,
    material_id: u32,
    _lip_ring_verts: &[usize],
    lip_ring_pts: &[[f64; 3]],
) -> SubMesh {
    // Fuller natural pillowy lips matching crop_front_face.png (razor-thin ~0.35 mm parting slit).
    let mut cage = CageBuilder::new();
    let mut prev = Vec::with_capacity(10);
    let mut prev_uv = Vec::with_capacity(10);
    for &p in lip_ring_pts {
        prev.push(cage.add_vertex(p));
        prev_uv.push(cage.add_uv(head_face_uv(p)));
    }

    let mouth_center = [0.0, 1.535, 0.089];
    let ring_specs: [(f64, f64, f64, f64); 4] = [
        (0.88, 0.0006, 0.0016, 0.0016), // serene natural vermilion crest seated flush on face
        (0.72, 0.0002, 0.0003, 0.00010), // closed soft inner lip seam
        (0.50, -0.0036, 0.0, 0.00005),   // gentle inner seal
        (0.32, -0.0080, 0.0, 0.00002),   // closed inner cavity
    ];

    for (si, &(scale_x, dz, bow_amp, gap_y)) in ring_specs.iter().enumerate() {
        let mut cur = Vec::with_capacity(10);
        let mut cur_uv = Vec::with_capacity(10);
        for (k, &bp) in lip_ring_pts.iter().enumerate().take(10) {
            let x = mouth_center[0] + (bp[0] - mouth_center[0]) * scale_x;
            let is_upper = k >= 5;
            let cupids_bow = if is_upper && si == 0 {
                let ax = x.abs();
                if ax < 0.011 {
                    bow_amp
                        * (0.42
                            + 0.58
                                * (ax / 0.0065).min(1.0)
                                * (1.0 - (ax - 0.0058).abs() * 52.0).max(0.0))
                } else {
                    0.0
                }
            } else {
                0.0
            };
            let corner_t = (1.0 - (x.abs() / 0.022).clamp(0.0, 1.0)).powf(1.15);
            let y = if si == 0 {
                if is_upper {
                    mouth_center[1] + gap_y * corner_t + cupids_bow
                } else {
                    mouth_center[1] - gap_y * 1.25 * corner_t
                }
            } else if is_upper {
                mouth_center[1] + gap_y * corner_t
            } else {
                mouth_center[1] - gap_y * corner_t
            };
            let z = mouth_center[2]
                + dz
                + if si == 0 {
                    (if is_upper { 0.0020 } else { 0.0024 }) * corner_t
                } else {
                    0.0
                };
            let pt = [x, y, z];
            cur.push(cage.add_vertex(pt));
            cur_uv.push(cage.add_uv(head_face_uv(pt)));
        }
        for k in 0..10 {
            let kn = (k + 1) % 10;
            cage.add_quad(
                [prev[kn], prev[k], cur[k], cur[kn]],
                [prev_uv[kn], prev_uv[k], cur_uv[k], cur_uv[kn]],
            );
        }
        prev = cur;
        prev_uv = cur_uv;
    }

    for j in 0..4 {
        let a = j;
        let b = j + 1;
        let c = 9 - (j + 1);
        let d = 9 - j;
        cage.add_quad(
            [prev[d], prev[c], prev[b], prev[a]],
            [prev_uv[d], prev_uv[c], prev_uv[b], prev_uv[a]],
        );
    }

    let spec = SubMeshSpec {
        name: "lips",
        material_id,
        atlas_region: AtlasRegionId::HeadFace,
        physics_role: PhysicsRole::SoftTissue,
        layer_id: 0,
        sss_group_id: 1,
        skin_hint: SkinRegionHint::HeadNeckCollar,
        subdiv_levels,
        sculpt: SculptRefinement {
            laplacian_passes: 2,
            laplacian_lambda: 0.16,
            dabs: Vec::new(),
        },
    };

    finalize_submesh(cage.into_attributed(), &spec, rig, |_, _| 1.0, |_, _| false)
}

fn build_eye_meshes(
    rig: &AnatomicalRig,
    subdiv_levels: usize,
    mat_sclera: u32,
    mat_iris: u32,
    mat_cornea: u32,
) -> (SubMesh, SubMesh, SubMesh) {
    let mut sclera_cage = CageBuilder::new();
    let mut iris_cage = CageBuilder::new();
    let mut cornea_cage = CageBuilder::new();

    for &center in &[EYE_L_CENTER, EYE_R_CENTER] {
        build_single_eye(&mut sclera_cage, &mut iris_cage, &mut cornea_cage, center);
    }

    let sub_div = subdiv_levels.min(2);
    let mut sclera = finalize_submesh(
        sclera_cage.into_attributed(),
        &SubMeshSpec {
            name: "eye_sclera",
            material_id: mat_sclera,
            atlas_region: AtlasRegionId::Eyes,
            physics_role: PhysicsRole::StaticEyeOrLash,
            layer_id: 0,
            sss_group_id: 2,
            skin_hint: SkinRegionHint::LeftEye,
            subdiv_levels: sub_div,
            sculpt: SculptRefinement::default(),
        },
        rig,
        |_, _| 1.0,
        |_, _| false,
    );
    assign_eye_lr_weights(&mut sclera, rig);

    let mut iris = finalize_submesh(
        iris_cage.into_attributed(),
        &SubMeshSpec {
            name: "eye_iris",
            material_id: mat_iris,
            atlas_region: AtlasRegionId::Eyes,
            physics_role: PhysicsRole::StaticEyeOrLash,
            layer_id: 0,
            sss_group_id: 3,
            skin_hint: SkinRegionHint::LeftEye,
            subdiv_levels: sub_div,
            sculpt: SculptRefinement::default(),
        },
        rig,
        |_, _| 1.0,
        |_, _| false,
    );
    assign_eye_lr_weights(&mut iris, rig);

    let mut cornea = finalize_submesh(
        cornea_cage.into_attributed(),
        &SubMeshSpec {
            name: "eye_cornea",
            material_id: mat_cornea,
            atlas_region: AtlasRegionId::Eyes,
            physics_role: PhysicsRole::StaticEyeOrLash,
            layer_id: 0,
            sss_group_id: 4,
            skin_hint: SkinRegionHint::LeftEye,
            subdiv_levels: sub_div,
            sculpt: SculptRefinement::default(),
        },
        rig,
        |_, _| 1.0,
        |_, _| false,
    );
    assign_eye_lr_weights(&mut cornea, rig);

    (sclera, iris, cornea)
}

fn assign_eye_lr_weights(sub: &mut SubMesh, rig: &AnatomicalRig) {
    let b = rig.ids;
    for (vi, p) in sub.positions.iter().enumerate() {
        let bone = if p[0] >= 0.0 { b.eye_l } else { b.eye_r };
        sub.skin_indices[vi] = [bone as u16, 0, 0, 0];
        sub.skin_weights[vi] = [1.0, 0.0, 0.0, 0.0];
    }
}

fn build_single_eye(
    sclera: &mut CageBuilder,
    iris: &mut CageBuilder,
    cornea: &mut CageBuilder,
    center: [f64; 3],
) {
    let n_seg = 16_usize;
    // r_iris = 0.012 * sin(31.11 deg) = 0.00620 m
    let limbus_theta = 31.11_f64.to_radians();

    let sclera_thetas = [160.0_f64, 130.0, 95.0, 60.0, 31.11];
    let mut s_rings = Vec::new();
    let mut s_uvs = Vec::new();
    for (ri, &deg) in sclera_thetas.iter().enumerate() {
        let th = deg.to_radians();
        let r_ring = EYE_RADIUS * th.sin();
        let z_off = EYE_RADIUS * th.cos();
        let v_loc = (ri as f32) / (sclera_thetas.len() as f32);
        let mut ring = Vec::with_capacity(n_seg);
        let mut uvs = Vec::with_capacity(n_seg);
        for k in 0..n_seg {
            let a = (k as f64) * 2.0 * PI / (n_seg as f64);
            ring.push(sclera.add_vertex([
                center[0] + r_ring * a.cos(),
                center[1] + r_ring * a.sin(),
                center[2] + z_off,
            ]));
            let u_loc = 0.05 + 0.90 * (k as f32 / n_seg as f32);
            uvs.push(sclera.add_uv(to_f64_uv(AtlasLayout::EYES_SCLERA_RECT.map_uv(u_loc, v_loc))));
        }
        s_rings.push(ring);
        s_uvs.push(uvs);
    }
    for r in 0..s_rings.len() - 1 {
        for k in 0..n_seg {
            let kn = (k + 1) % n_seg;
            sclera.add_quad(
                [s_rings[r][k], s_rings[r][kn], s_rings[r + 1][kn], s_rings[r + 1][k]],
                [s_uvs[r][k], s_uvs[r][kn], s_uvs[r + 1][kn], s_uvs[r + 1][k]],
            );
        }
    }
    for j in 0..7 {
        let a = j;
        let b = j + 1;
        let c = 15 - (j + 1);
        let d = 15 - j;
        sclera.add_quad(
            [s_rings[0][d], s_rings[0][c], s_rings[0][b], s_rings[0][a]],
            [s_uvs[0][d], s_uvs[0][c], s_uvs[0][b], s_uvs[0][a]],
        );
    }

    let r_limbus = EYE_RADIUS * limbus_theta.sin();
    let z_limbus = EYE_RADIUS * limbus_theta.cos();
    let iris_rings_spec: [(f64, f64, f32); 4] = [
        (1.00, 0.0000, AtlasLayout::EYES_IRIS_RADIUS),
        (0.75, -0.0005, AtlasLayout::EYES_IRIS_RADIUS * 0.75),
        (0.42, -0.0011, AtlasLayout::EYES_IRIS_RADIUS * 0.42),
        (0.28, -0.0014, AtlasLayout::EYES_PUPIL_RADIUS * 0.85),
    ];
    let mut i_rings = Vec::new();
    let mut i_uvs = Vec::new();
    for &(r_sc, dz, r_uv) in &iris_rings_spec {
        let mut ring = Vec::with_capacity(n_seg);
        let mut uvs = Vec::with_capacity(n_seg);
        let rr = r_limbus * r_sc;
        for k in 0..n_seg {
            let a = (k as f64) * 2.0 * PI / (n_seg as f64);
            ring.push(iris.add_vertex([
                center[0] + rr * a.cos(),
                center[1] + rr * a.sin(),
                center[2] + z_limbus + dz,
            ]));
            let uv_x = f64::from(AtlasLayout::EYES_IRIS_CENTER[0]) + f64::from(r_uv) * a.cos();
            let uv_y = f64::from(AtlasLayout::EYES_IRIS_CENTER[1]) + f64::from(r_uv) * a.sin();
            uvs.push(iris.add_uv([uv_x, uv_y]));
        }
        i_rings.push(ring);
        i_uvs.push(uvs);
    }
    for r in 0..i_rings.len() - 1 {
        for k in 0..n_seg {
            let kn = (k + 1) % n_seg;
            iris.add_quad(
                [i_rings[r][k], i_rings[r][kn], i_rings[r + 1][kn], i_rings[r + 1][k]],
                [i_uvs[r][k], i_uvs[r][kn], i_uvs[r + 1][kn], i_uvs[r + 1][k]],
            );
        }
    }
    let last_i = i_rings.len() - 1;
    for j in 0..7 {
        let a = j;
        let b = j + 1;
        let c = 15 - (j + 1);
        let d = 15 - j;
        iris.add_quad(
            [i_rings[last_i][a], i_rings[last_i][b], i_rings[last_i][c], i_rings[last_i][d]],
            [i_uvs[last_i][a], i_uvs[last_i][b], i_uvs[last_i][c], i_uvs[last_i][d]],
        );
    }

    let cornea_rings_spec: [(f64, f64); 4] = [
        (1.01, 0.0001),
        (0.76, 0.0015),
        (0.46, 0.0024),
        (0.18, 0.0028),
    ];
    let mut c_rings = Vec::new();
    let mut c_uvs = Vec::new();
    for &(r_sc, dz) in &cornea_rings_spec {
        let mut ring = Vec::with_capacity(n_seg);
        let mut uvs = Vec::with_capacity(n_seg);
        let rr = r_limbus * r_sc;
        for k in 0..n_seg {
            let a = (k as f64) * 2.0 * PI / (n_seg as f64);
            ring.push(cornea.add_vertex([
                center[0] + rr * a.cos(),
                center[1] + rr * a.sin(),
                center[2] + z_limbus + dz,
            ]));
            let uv_x = f64::from(AtlasLayout::EYES_IRIS_CENTER[0])
                + f64::from(AtlasLayout::EYES_IRIS_RADIUS) * r_sc * a.cos();
            let uv_y = f64::from(AtlasLayout::EYES_IRIS_CENTER[1])
                + f64::from(AtlasLayout::EYES_IRIS_RADIUS) * r_sc * a.sin();
            uvs.push(cornea.add_uv([uv_x, uv_y]));
        }
        c_rings.push(ring);
        c_uvs.push(uvs);
    }
    for r in 0..c_rings.len() - 1 {
        for k in 0..n_seg {
            let kn = (k + 1) % n_seg;
            cornea.add_quad(
                [c_rings[r][k], c_rings[r][kn], c_rings[r + 1][kn], c_rings[r + 1][k]],
                [c_uvs[r][k], c_uvs[r][kn], c_uvs[r + 1][kn], c_uvs[r + 1][k]],
            );
        }
    }
    let last_c = c_rings.len() - 1;
    for j in 0..7 {
        let a = j;
        let b = j + 1;
        let c = 15 - (j + 1);
        let d = 15 - j;
        cornea.add_quad(
            [c_rings[last_c][a], c_rings[last_c][b], c_rings[last_c][c], c_rings[last_c][d]],
            [c_uvs[last_c][a], c_uvs[last_c][b], c_uvs[last_c][c], c_uvs[last_c][d]],
        );
    }
}

fn build_eyelashes_submesh(rig: &AnatomicalRig, material_id: u32) -> SubMesh {
    let mut cage = CageBuilder::new();
    for &(center, sign) in &[(EYE_L_CENTER, 1.0_f64), (EYE_R_CENTER, -1.0_f64)] {
        // Curved alpha-cutout upper eyelash fan strip hugging upper eyelid margin
        let n_seg = 24_usize;
        let mut root_uvs = Vec::with_capacity(n_seg);
        let mut tip_uvs = Vec::with_capacity(n_seg);
        let mut root_vs = Vec::with_capacity(n_seg);
        let mut tip_vs = Vec::with_capacity(n_seg);
        for i in 0..n_seg {
            let t = (i as f64) / ((n_seg - 1) as f64);
            let angle = PI * (0.10 + 0.80 * t);
            let x_local = -sign * angle.cos() * 0.0132;
            let y_local = angle.sin() * 0.0046 + 0.0005;
            let z_local = 0.0138 - 0.0020 * (t - 0.5).powi(2);
            let base = [
                center[0] + x_local,
                center[1] + y_local,
                center[2] + z_local,
            ];
            let lash_len = 0.0026 + 0.0030 * t.powf(0.75) * (1.0 - 0.25 * (t - 0.72).powi(2));
            let dir = [
                sign * (0.12 + 0.45 * t),
                0.70 + 0.24 * t,
                0.68 - 0.16 * t,
            ];
            let d_len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt().max(1e-6);
            let tip = [
                base[0] + dir[0] / d_len * lash_len,
                base[1] + dir[1] / d_len * lash_len,
                base[2] + dir[2] / d_len * lash_len,
            ];
            root_vs.push(cage.add_vertex(base));
            tip_vs.push(cage.add_vertex(tip));
            root_uvs.push(cage.add_uv([t, 0.02]));
            tip_uvs.push(cage.add_uv([t, 0.98]));
        }
        for i in 0..(n_seg - 1) {
            cage.add_quad(
                [root_vs[i], root_vs[i + 1], tip_vs[i + 1], tip_vs[i]],
                [root_uvs[i], root_uvs[i + 1], tip_uvs[i + 1], tip_uvs[i]],
            );
        }

        // Subtle curved lower eyelash ribbon strip hugging lower lid margin
        let mut l_root_vs = Vec::with_capacity(n_seg);
        let mut l_tip_vs = Vec::with_capacity(n_seg);
        let mut l_root_uvs = Vec::with_capacity(n_seg);
        let mut l_tip_uvs = Vec::with_capacity(n_seg);
        for i in 0..n_seg {
            let t = (i as f64) / ((n_seg - 1) as f64);
            let angle = PI * (0.16 + 0.68 * t);
            let x_local = -sign * angle.cos() * 0.0124;
            let y_local = -angle.sin() * 0.0032;
            let z_local = 0.0136 - 0.0018 * (t - 0.5).powi(2);
            let base = [
                center[0] + x_local,
                center[1] + y_local,
                center[2] + z_local,
            ];
            let lash_len = 0.0014 + 0.0010 * (t * (1.0 - t) * 4.0);
            let dir = [sign * 0.18 * t, -0.60, 0.78];
            let d_len = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt().max(1e-6);
            let tip = [
                base[0] + dir[0] / d_len * lash_len,
                base[1] + dir[1] / d_len * lash_len,
                base[2] + dir[2] / d_len * lash_len,
            ];
            l_root_vs.push(cage.add_vertex(base));
            l_tip_vs.push(cage.add_vertex(tip));
            l_root_uvs.push(cage.add_uv([t, 0.02]));
            l_tip_uvs.push(cage.add_uv([t, 0.65]));
        }
        for i in 0..(n_seg - 1) {
            cage.add_quad(
                [l_root_vs[i], l_root_vs[i + 1], l_tip_vs[i + 1], l_tip_vs[i]],
                [l_root_uvs[i], l_root_uvs[i + 1], l_tip_uvs[i + 1], l_tip_uvs[i]],
            );
        }
    }

    finalize_submesh(
        cage.into_attributed(),
        &SubMeshSpec {
            name: "eyelashes",
            material_id,
            atlas_region: AtlasRegionId::HeadFace,
            physics_role: PhysicsRole::StaticEyeOrLash,
            layer_id: 0,
            sss_group_id: 5,
            skin_hint: SkinRegionHint::HeadNeckCollar,
            subdiv_levels: 0,
            sculpt: SculptRefinement::default(),
        },
        rig,
        |_, _| 1.0,
        |_, _| false,
    )
}

fn build_eyebrows_submesh(rig: &AnatomicalRig, material_id: u32) -> SubMesh {
    let mut cage = CageBuilder::new();
    for &sign in &[1.0_f64, -1.0_f64] {
        // Curved feathered eyebrow card cleanly offset +1.6 mm outside brow ridge (zero clipping)
        let n_seg = 24_usize;
        let mut bot_vs = Vec::with_capacity(n_seg);
        let mut top_vs = Vec::with_capacity(n_seg);
        let mut bot_uvs = Vec::with_capacity(n_seg);
        let mut top_uvs = Vec::with_capacity(n_seg);
        for i in 0..n_seg {
            let t = (i as f64) / ((n_seg - 1) as f64);
            let bx = sign * (0.013 + 0.036 * t);
            let arch = (t * PI * 0.85).sin() * 0.0046 - 0.0026 * t * t;
            let by = 1.622 + arch;
            // Sample exact brow surface depth from head curvature + outward offset so card never clips
            let brow_theta = (bx / 0.072).clamp(-0.85, 0.85).asin();
            let surf_p = eval_head_surface(10, 1.624, brow_theta);
            let bz = surf_p[2] + 0.0018;
            let half_h = 0.0032 * (1.0 - 0.55 * t * t);
            bot_vs.push(cage.add_vertex([bx, by - half_h, bz]));
            top_vs.push(cage.add_vertex([bx, by + half_h, bz - 0.0004]));
            bot_uvs.push(cage.add_uv([t, 0.05]));
            top_uvs.push(cage.add_uv([t, 0.95]));
        }
        for i in 0..(n_seg - 1) {
            cage.add_quad(
                [bot_vs[i], bot_vs[i + 1], top_vs[i + 1], top_vs[i]],
                [bot_uvs[i], bot_uvs[i + 1], top_uvs[i + 1], top_uvs[i]],
            );
        }
    }

    finalize_submesh(
        cage.into_attributed(),
        &SubMeshSpec {
            name: "eyebrows",
            material_id,
            atlas_region: AtlasRegionId::HeadFace,
            physics_role: PhysicsRole::StaticEyeOrLash,
            layer_id: 0,
            sss_group_id: 6,
            skin_hint: SkinRegionHint::HeadNeckCollar,
            subdiv_levels: 0,
            sculpt: SculptRefinement::default(),
        },
        rig,
        |_, _| 1.0,
        |_, _| false,
    )
}

fn head_skull_radii_at_y(y: f64) -> (f64, f64, f64) {
    const KNOTS: [(f64, f64, f64, f64); 10] = [
        (1.536, 0.064, 0.090, 0.078),
        (1.554, 0.068, 0.092, 0.084),
        (1.573, 0.072, 0.091, 0.089),
        (1.594, 0.073, 0.088, 0.092),
        (1.608, 0.073, 0.085, 0.093),
        (1.624, 0.073, 0.087, 0.092),
        (1.646, 0.071, 0.086, 0.088),
        (1.674, 0.063, 0.078, 0.080),
        (1.698, 0.046, 0.058, 0.060),
        (1.712, 0.022, 0.028, 0.030),
    ];
    if y <= KNOTS[0].0 {
        return (KNOTS[0].1, KNOTS[0].2, KNOTS[0].3);
    }
    for w in KNOTS.windows(2) {
        if y <= w[1].0 {
            let t = (y - w[0].0) / (w[1].0 - w[0].0);
            return (
                w[0].1 + (w[1].1 - w[0].1) * t,
                w[0].2 + (w[1].2 - w[0].2) * t,
                w[0].3 + (w[1].3 - w[0].3) * t,
            );
        }
    }
    let last = KNOTS[KNOTS.len() - 1];
    (last.1, last.2, last.3)
}

fn hair_chart_uv(u_loc: f64, v_loc: f64) -> [f64; 2] {
    // Dedicated unused hair chart region [0.05..0.65, 0.78..0.97] inside HeadFace
    [
        0.06 + 0.58 * u_loc.clamp(0.0, 1.0),
        0.79 + 0.17 * v_loc.clamp(0.0, 1.0),
    ]
}

/// Sculpted blonde hair scalp cap cleanly offsetting outside `head_face_neck`
/// with natural crown hair volume and champagne-blonde root-to-tip UV mapping (no bald scalp).
fn build_hair_scalp_cap(
    rig: &AnatomicalRig,
    subdiv_levels: usize,
    material_id: u32,
) -> SubMesh {
    let mut cage = CageBuilder::new();
    let n_col = 32_usize;
    let n_row = 10_usize;

    let mut grid = vec![vec![0_usize; n_col]; n_row];
    let mut uvs = vec![vec![0_usize; n_col]; n_row];

    for r in 0..n_row {
        let v_t = (r as f64) / ((n_row - 1) as f64);
        for c in 0..n_col {
            let theta = 2.0 * PI * (c as f64) / (n_col as f64);
            let cz = theta.cos();
            let sx = theta.sin();

            // Forehead hairline (y=1.668 at front), looping cleanly above ears (1.608), down to occiput nape (1.500)
            let y_edge = if cz >= 0.0 {
                1.608 + (1.668 - 1.608) * cz.powf(0.70)
            } else {
                1.608 + (1.500 - 1.608) * (-cz).powf(0.85)
            };
            let y_crown = 1.7200;
            let y = y_edge + (y_crown - y_edge) * v_t;

            let (skull_rx, skull_rz_f, skull_rz_b) = head_skull_radii_at_y(y);
            let part_groove = if v_t > 0.65 && cz > -0.35 && (sx - (-0.08)).abs() < 0.22 {
                -0.0018 * (1.0 - (sx - (-0.08)).abs() / 0.22)
            } else {
                0.0
            };
            let crown_puff = 0.0046 * (v_t * PI).sin();
            let loft = 0.0054 + crown_puff + part_groove;
            let rx = skull_rx + loft;
            let rz = (if cz >= 0.0 { skull_rz_f } else { skull_rz_b }) + loft;

            let p = [sx * rx, y, cz * rz];
            grid[r][c] = cage.add_vertex(p);
            let u_loc = (c as f64) / (n_col as f64);
            // Keep UV inside upper champagne-blonde zone (0.42..0.98) so nape stays warm blonde
            uvs[r][c] = cage.add_uv(hair_chart_uv(u_loc, 0.42 + 0.56 * v_t));
        }
    }

    for r in 0..n_row - 1 {
        for c in 0..n_col {
            let cn = (c + 1) % n_col;
            cage.add_quad(
                [grid[r][c], grid[r][cn], grid[r + 1][cn], grid[r + 1][c]],
                [uvs[r][c], uvs[r][cn], uvs[r + 1][cn], uvs[r + 1][c]],
            );
        }
    }

    // Cap crown perimeter (32 verts -> 15 quads)
    let top = &grid[n_row - 1];
    let top_uv = &uvs[n_row - 1];
    for j in 0..15 {
        let a = j;
        let b = j + 1;
        let c = (n_col - 1) - (j + 1);
        let d = (n_col - 1) - j;
        cage.add_quad(
            [top[a], top[b], top[c], top[d]],
            [top_uv[a], top_uv[b], top_uv[c], top_uv[d]],
        );
    }

    finalize_submesh(
        cage.into_attributed(),
        &SubMeshSpec {
            name: "hair_scalp_cap",
            material_id,
            atlas_region: AtlasRegionId::HeadFace,
            physics_role: PhysicsRole::HairCardOrBraid,
            layer_id: 0,
            sss_group_id: 7,
            skin_hint: SkinRegionHint::HeadNeckCollar,
            subdiv_levels,
            sculpt: SculptRefinement::default(),
        },
        rig,
        |_, _| 1.0,
        |_, _| false,
    )
}

/// Sculpted layered wavy hair-lock ribbons and high-resolution 3-strand occipital crown braid
/// mapped inside the champagne-blonde `[0.05..0.65, 0.78..0.97]` region of `HeadFace`.
fn build_hair_braid_and_locks(
    rig: &AnatomicalRig,
    subdiv_levels: usize,
    material_id: u32,
) -> SubMesh {
    let mut cage = CageBuilder::new();

    // 1. Soft wavy temple framing locks flowing gracefully past temples & cheeks without intersecting scalp
    for &sign in &[1.0_f64, -1.0_f64] {
        for layer in 0..2 {
            let l_f = layer as f64;
            let n_seg = 28_usize;
            let mut centers = Vec::with_capacity(n_seg);
            for k in 0..n_seg {
                let t = (k as f64) / ((n_seg - 1) as f64);
                let arch = (t * 2.4 * PI + l_f * 0.9).sin() * 0.0045 * t;
                let px = sign * (0.014 + 0.068 * t.powf(0.36) + l_f * 0.004) + arch;
                let py = 1.712 - 0.175 * t.powf(1.02) - l_f * 0.005;
                let pz = (0.056 - l_f * 0.016) * (1.0 - t) - 0.018 * t + (t * PI).sin() * 0.016;
                let px_safe = if py < 1.656 && px.abs() < 0.070 {
                    sign * 0.070
                } else {
                    px
                };
                centers.push([px_safe, py, pz]);
            }
            add_ribbon_tube(
                &mut cage,
                &centers,
                0.0028 - l_f * 0.0005,
                0.0014,
                [sign * 0.70, 0.15, 0.70],
                0.46 + l_f * 0.08,
            );
        }
    }

    // 2. Smooth 96-segment 3-strand half-up occipital crown braid (zero zig-zag sawtooth)
    for side_idx in 0..2 {
        let side = if side_idx == 0 { 1.0_f64 } else { -1.0_f64 };
        for plait in 0..3 {
            let phase0 = (plait as f64) * 2.0 * PI / 3.0;
            let n_seg = 96_usize;
            let mut centers = Vec::with_capacity(n_seg);
            for k in 0..n_seg {
                let t = (k as f64) / ((n_seg - 1) as f64);
                let theta = side * (1.42 + (PI - 1.42 + 0.06) * t);
                let cy = 1.624 - 0.010 * t + 0.005 * (t * PI).sin();
                let (rx_k, rz_f, rz_b) = head_skull_radii_at_y(cy);
                let cz = theta.cos();
                let sx = theta.sin();
                let rz_k = if cz >= 0.0 { rz_f } else { rz_b };

                let weave_freq = 4.0 * 2.0 * PI;
                let w_rad = (weave_freq * t + phase0).cos() * 0.0024;
                let w_vert = (weave_freq * t + phase0).sin() * 0.0030;
                centers.push([
                    sx * (rx_k + 0.0062 + w_rad),
                    cy + w_vert,
                    cz * (rz_k + 0.0062 + w_rad),
                ]);
            }
            add_ribbon_tube(
                &mut cage,
                &centers,
                0.0044,
                0.0032,
                [0.0, 1.0, 0.0],
                0.48 + (plait as f64) * 0.08,
            );
        }
    }

    finalize_submesh(
        cage.into_attributed(),
        &SubMeshSpec {
            name: "hair_braid_and_locks",
            material_id,
            atlas_region: AtlasRegionId::HeadFace,
            physics_role: PhysicsRole::HairCardOrBraid,
            layer_id: 0,
            sss_group_id: 7,
            skin_hint: SkinRegionHint::HeadNeckCollar,
            subdiv_levels: subdiv_levels.min(1),
            sculpt: SculptRefinement::default(),
        },
        rig,
        |p, _| if p[1] > 1.56 { 1.0 } else { 0.45 },
        |_, _| false,
    )
}

/// Adds a closed 4-sided volumetric ribbon tube along `centers` mapped inside `[0.05..0.65, 0.78..0.97]`.
fn add_ribbon_tube(
    cage: &mut CageBuilder,
    centers: &[[f64; 3]],
    half_width: f64,
    half_thick: f64,
    out_hint: [f64; 3],
    u_loc: f64,
) {
    let n = centers.len();
    if n < 2 {
        return;
    }
    let mut rings: Vec<[usize; 4]> = Vec::with_capacity(n);
    let mut uvs: Vec<[usize; 4]> = Vec::with_capacity(n);

    for i in 0..n {
        let p_prev = centers[i.saturating_sub(1)];
        let p_next = centers[(i + 1).min(n - 1)];
        let tang = [
            p_next[0] - p_prev[0],
            p_next[1] - p_prev[1],
            p_next[2] - p_prev[2],
        ];
        let side = cross3_norm(out_hint, tang);
        let norm = cross3_norm(tang, side);
        let t_frac = (i as f64) / ((n - 1) as f64);
        let taper = if t_frac > 0.85 {
            1.0 - 0.60 * ((t_frac - 0.85) / 0.15)
        } else {
            1.0
        };
        let w = half_width * taper;
        let th = half_thick * taper;

        let c = centers[i];
        let offsets = [
            [side[0] * w, side[1] * w, side[2] * w],
            [norm[0] * th, norm[1] * th, norm[2] * th],
            [-side[0] * w, -side[1] * w, -side[2] * w],
            [-norm[0] * th, -norm[1] * th, -norm[2] * th],
        ];
        let mut r_arr = [0_usize; 4];
        let mut u_arr = [0_usize; 4];
        for k in 0..4 {
            r_arr[k] = cage.add_vertex([
                c[0] + offsets[k][0],
                c[1] + offsets[k][1],
                c[2] + offsets[k][2],
            ]);
            let u_k = (u_loc + (k as f64 - 1.5) * 0.015).clamp(0.02, 0.98);
            u_arr[k] = cage.add_uv(hair_chart_uv(u_k, 0.48 + 0.48 * (1.0 - t_frac)));
        }
        rings.push(r_arr);
        uvs.push(u_arr);
    }

    for s in 0..n - 1 {
        for k in 0..4 {
            let kn = (k + 1) % 4;
            cage.add_quad(
                [rings[s][k], rings[s][kn], rings[s + 1][kn], rings[s + 1][k]],
                [uvs[s][k], uvs[s][kn], uvs[s + 1][kn], uvs[s + 1][k]],
            );
        }
    }
    cage.add_quad(
        [rings[0][0], rings[0][3], rings[0][2], rings[0][1]],
        [uvs[0][0], uvs[0][3], uvs[0][2], uvs[0][1]],
    );
    let l = n - 1;
    cage.add_quad(
        [rings[l][0], rings[l][1], rings[l][2], rings[l][3]],
        [uvs[l][0], uvs[l][1], uvs[l][2], uvs[l][3]],
    );
}

fn cross3_norm(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    let c = [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ];
    let len = (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt();
    if len > 1e-8 {
        [c[0] / len, c[1] / len, c[2] / len]
    } else {
        [1.0, 0.0, 0.0]
    }
}

