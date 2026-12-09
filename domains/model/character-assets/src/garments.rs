//! Tailored camisole top (sweetheart neckline binding, princess seams, curved waist hem,
//! straight back hem, and waist compression folds), spaghetti straps + attachment tabs, and
//! high-waisted compression leggings aligned to `AtlasLayout::CamisoleTop` and `AtlasLayout::Leggings`,
//! with strict non-folding post-subdivision clearance projection outside `body_skin`.

use std::f64::consts::PI;

use scene::character::{AtlasLayout, AtlasRegionId, PhysicsRole, SubMesh};

use crate::body::{compute_leg_loop_angles, torso_profile};
use crate::mesh_ops::{
    finalize_submesh, recompute_submesh_tangents_and_normals, CageBuilder, SculptRefinement,
    SubMeshSpec,
};
use crate::skeleton_rig::{AnatomicalRig, SkinRegionHint};

fn to_f64_uv(uv: [f32; 2]) -> [f64; 2] {
    [f64::from(uv[0]), f64::from(uv[1])]
}

fn filter_torso_leg_tris(body_skin: &SubMesh) -> Vec<[u32; 3]> {
    body_skin
        .indices
        .iter()
        .copied()
        .filter(|&[a, b, c]| {
            let is_arm_v = |vi: u32| -> bool {
                let bi = body_skin.skin_indices[vi as usize][0];
                (14..=30).contains(&bi)
            };
            !(is_arm_v(a) && is_arm_v(b) && is_arm_v(c))
        })
        .collect()
}

/// Builds `camisole_top`, `camisole_straps`, and `leggings`, enforcing strictly positive
/// post-subdivision clearance outside `body_skin` without vertex folding.
pub fn build_garment_submeshes(
    rig: &AnatomicalRig,
    body_skin: &SubMesh,
    subdiv_levels: usize,
    mat_camisole: u32,
    mat_leggings: u32,
) -> (SubMesh, SubMesh, SubMesh) {
    let torso_leg_tris = filter_torso_leg_tris(body_skin);
    let leggings = build_leggings(rig, body_skin, &torso_leg_tris, subdiv_levels, mat_leggings);
    let camisole = build_camisole_top(
        rig,
        body_skin,
        &torso_leg_tris,
        &leggings,
        subdiv_levels,
        mat_camisole,
    );
    let straps = build_camisole_straps(rig, body_skin, &torso_leg_tris, mat_camisole);
    (camisole, straps, leggings)
}

fn build_camisole_top(
    rig: &AnatomicalRig,
    body_skin: &SubMesh,
    torso_tris: &[[u32; 3]],
    leggings: &SubMesh,
    subdiv_levels: usize,
    material_id: u32,
) -> SubMesh {
    let mut cage = CageBuilder::new();
    let n_col = 56_usize;
    let n_row = 16_usize;

    let mut grid_v = vec![vec![0_usize; n_col]; n_row];
    let mut front_uv = vec![vec![0_usize; n_col]; n_row];
    let mut back_uv = vec![vec![0_usize; n_col]; n_row];

    for c in 0..n_col {
        let theta = 2.0 * PI * (c as f64) / (n_col as f64);
        let mut ang = theta;
        if ang > PI {
            ang -= 2.0 * PI;
        }

        // Smooth curved bottom waist hem overlapping leggings waistband
        let y_bot = 0.985 - 0.015 * ang.cos() + 0.008 * (2.0 * ang).cos().max(0.0);

        // Rounded sweetheart bust scoop neckline matching overview_B.png:
        // curved center cleavage dip (1.202) -> cup strap apex (1.278) -> soft underarm curve (1.216).
        let a_abs = ang.abs();
        let y_top = if a_abs <= 1.04 {
            let t = a_abs / 1.04;
            let s = (t * PI * 0.5).sin().powf(1.35);
            1.202 + (1.278 - 1.202) * s.clamp(0.0, 1.0)
        } else if a_abs <= 1.58 {
            let t = (a_abs - 1.04) / (1.58 - 1.04);
            let s = t * t * (3.0 - 2.0 * t);
            1.278 + (1.214 - 1.278) * s
        } else if a_abs <= 2.05 {
            let t = (a_abs - 1.58) / (2.05 - 1.58);
            let s = t * t * (3.0 - 2.0 * t);
            1.214 + (1.236 - 1.214) * s
        } else {
            1.236
        };

        let u_front = (0.30 + (ang / (PI * 0.5)) * 0.25).clamp(
            f64::from(AtlasLayout::CAMISOLE_FRONT_BODICE.u_min),
            f64::from(AtlasLayout::CAMISOLE_FRONT_BODICE.u_max),
        );
        let back_ang = if ang >= 0.0 { PI - ang } else { -PI - ang };
        let u_back_loc = ((back_ang / PI) + 0.5).clamp(0.0, 1.0) as f32;

        for r in 0..n_row {
            let v_t = (r as f64) / ((n_row - 1) as f64);
            let y = y_bot + (y_top - y_bot) * v_t;

            // Smooth bust-conforming torso surface + subtle waist compression folds + safe clearance
            let mut base_p = sample_smooth_camisole_surface(y, theta);
            if (1.01..=1.13).contains(&y) {
                let band = (-( (y - 1.07) / 0.045 ).powi(2)).exp();
                let fold = ((y * 145.0 + (theta * 2.0).cos() * 1.4).sin() * 0.5 + 0.5) * 0.0018 * band;
                let r_xz = base_p[0].hypot(base_p[2]).max(1e-6);
                base_p[0] += (base_p[0] / r_xz) * fold;
                base_p[2] += (base_p[2] / r_xz) * fold;
            }
            let min_clear = if y > 1.12 { 0.0066 } else { 0.0056 };
            let p_skin = push_outside_safe(body_skin, torso_tris, base_p, min_clear, y < 1.11);
            let p_final = push_outside_safe(leggings, &leggings.indices, p_skin, 0.0032, true);
            grid_v[r][c] = cage.add_vertex(p_final);

            let v_front = f64::from(AtlasLayout::CAMISOLE_CURVED_BOTTOM_HEM_V)
                + (f64::from(AtlasLayout::CAMISOLE_SWEETHEART_NECKLINE_V)
                    - f64::from(AtlasLayout::CAMISOLE_CURVED_BOTTOM_HEM_V))
                    * v_t;
            front_uv[r][c] = cage.add_uv([u_front, v_front]);
            back_uv[r][c] = cage.add_uv(to_f64_uv(
                AtlasLayout::CAMISOLE_BACK_PANEL.map_uv(u_back_loc, v_t as f32),
            ));
        }
    }

    for r in 0..n_row - 1 {
        for c in 0..n_col {
            let cn = (c + 1) % n_col;
            let is_front = c < n_col / 4 || c >= (3 * n_col) / 4;
            let uv_g = if is_front { &front_uv } else { &back_uv };
            cage.add_quad(
                [grid_v[r][c], grid_v[r][cn], grid_v[r + 1][cn], grid_v[r + 1][c]],
                [uv_g[r][c], uv_g[r][cn], uv_g[r + 1][cn], uv_g[r + 1][c]],
            );
            if r == 0 {
                cage.add_crease(grid_v[0][c], grid_v[0][cn]);
            }
            if r == n_row - 2 {
                cage.add_crease(grid_v[n_row - 1][c], grid_v[n_row - 1][cn]);
            }
        }
    }

    // Continuous folded neckline edge (no protruding detached double-wire lip).
    let _ = &grid_v;

    let spec = SubMeshSpec {
        name: "camisole_top",
        material_id,
        atlas_region: AtlasRegionId::CamisoleTop,
        physics_role: PhysicsRole::ClothTop,
        layer_id: 2,
        sss_group_id: 0,
        skin_hint: SkinRegionHint::CamisoleTop,
        subdiv_levels,
        sculpt: SculptRefinement {
            laplacian_passes: 2,
            laplacian_lambda: 0.22,
            dabs: Vec::new(),
        },
    };

    let mut sub = finalize_submesh(
        cage.into_attributed(),
        &spec,
        rig,
        |p, uv| {
            if uv[1] > 0.68 {
                0.35
            } else if p[1] > 1.26 {
                0.25
            } else {
                0.05
            }
        },
        |_p, uv| {
            let u = uv[0];
            let v = uv[1];
            let near_cf = (u - AtlasLayout::CAMISOLE_CENTER_FRONT_SEAM_U).abs() < 0.015
                && v <= 0.65;
            let near_lp = (u - AtlasLayout::CAMISOLE_LEFT_PRINCESS_SEAM_U).abs() < 0.015
                && v <= 0.65;
            let near_rp = (u - AtlasLayout::CAMISOLE_RIGHT_PRINCESS_SEAM_U).abs() < 0.015
                && v <= 0.65;
            let near_neck = (v - AtlasLayout::CAMISOLE_SWEETHEART_NECKLINE_V).abs() < 0.015;
            let near_hem = (v - AtlasLayout::CAMISOLE_CURVED_BOTTOM_HEM_V).abs() < 0.015;
            near_cf || near_lp || near_rp || near_neck || near_hem
        },
    );

    // Post-subdivision & post-sculpt clearance projection: guarantee >= 6.0 mm on bust / >= 5.2 mm torso
    // and >= 2.8 mm outside leggings without vertical row folding.
    for i in 0..sub.positions.len() {
        let p = to_f64_p(sub.positions[i]);
        let req_clear = if p[1] > 1.12 && p[2] > 0.08 { 0.0062 } else { 0.0052 };
        let p_skin = push_outside_safe(body_skin, torso_tris, p, req_clear, p[1] < 1.11);
        let p_leg = push_outside_safe(leggings, &leggings.indices, p_skin, 0.0028, true);
        sub.positions[i] = [p_leg[0] as f32, p_leg[1] as f32, p_leg[2] as f32];
    }
    smooth_tangential_preserving_clearance(&mut sub, body_skin, torso_tris, 0.0056, 2);
    recompute_submesh_tangents_and_normals(&mut sub);
    sub
}


fn build_camisole_straps(
    rig: &AnatomicalRig,
    body_skin: &SubMesh,
    torso_tris: &[[u32; 3]],
    material_id: u32,
) -> SubMesh {
    let mut cage = CageBuilder::new();
    let n_tube = 8_usize;
    let n_seg = 36_usize;

    for &sign in &[1.0_f64, -1.0_f64] {
        let mut spine = Vec::with_capacity(n_seg);
        for s in 0..n_seg {
            let t = (s as f64) / ((n_seg - 1) as f64);
            let mut p = eval_strap_curve(sign, t);
            // Only snap the upper shoulder-clavicle arc (0.28..0.85); keep front cup/back attachment smooth
            if (0.28..=0.85).contains(&t) {
                let q = push_closest_outside(body_skin, torso_tris, p, 0.0020);
                // Preserve clean sagittal X alignment so deltoid crease cannot pull the strap sideways
                p = [p[0] * 0.75 + q[0] * 0.25, q[1], q[2]];
            }
            spine.push(p);
        }
        // Heavy Laplacian smoothing along spine ensures monotonic, kink-free curves on both sides
        for _ in 0..10 {
            let prev_spine = spine.clone();
            for s in 1..(n_seg - 1) {
                for c in 0..3 {
                    spine[s][c] = 0.25 * prev_spine[s - 1][c]
                        + 0.50 * prev_spine[s][c]
                        + 0.25 * prev_spine[s + 1][c];
                }
            }
        }
        for s in 1..(n_seg - 1) {
            spine[s] = push_outside_safe(body_skin, torso_tris, spine[s], 0.0018, false);
        }

        let mut rings = Vec::with_capacity(n_seg);
        let mut uvs = Vec::with_capacity(n_seg);
        for s in 0..n_seg {
            let t = (s as f64) / ((n_seg - 1) as f64);
            let center_on_body = spine[s];
            let next_c = spine[(s + 1).min(n_seg - 1)];
            let prev_c = spine[s.saturating_sub(1)];
            let tang = [
                next_c[0] - prev_c[0],
                next_c[1] - prev_c[1],
                next_c[2] - prev_c[2],
            ];
            let tl = (tang[0] * tang[0] + tang[1] * tang[1] + tang[2] * tang[2])
                .sqrt()
                .max(1e-9);
            let td = [tang[0] / tl, tang[1] / tl, tang[2] / tl];
            let up_hint = [sign * 0.25, 0.70, if t < 0.5 { 0.65 } else { -0.65 }];
            let binorm = cross_norm(td, up_hint);
            let norm = cross_norm(binorm, td);

            let tab_flare = if t < 0.08 || t > 0.92 { 1.35 } else { 1.0 };
            let half_w = 0.0022 * tab_flare;
            let half_h = 0.0011;

            let mut ring = Vec::with_capacity(n_tube);
            let mut r_uv = Vec::with_capacity(n_tube);
            for k in 0..n_tube {
                let a = (k as f64) * 2.0 * PI / (n_tube as f64);
                let bw = a.cos() * half_w;
                let bh = a.sin() * half_h;
                let pt = [
                    center_on_body[0] + binorm[0] * bw + norm[0] * bh,
                    center_on_body[1] + binorm[1] * bw + norm[1] * bh,
                    center_on_body[2] + binorm[2] * bw + norm[2] * bh,
                ];
                ring.push(cage.add_vertex(pt));
                let u_loc = if sign > 0.0 { 0.1 } else { 0.6 } + 0.3 * (k as f32 / n_tube as f32);
                r_uv.push(cage.add_uv(to_f64_uv(
                    AtlasLayout::CAMISOLE_STRAPS_BINDING.map_uv(u_loc, t as f32),
                )));
            }
            rings.push(ring);
            uvs.push(r_uv);
        }

        for s in 0..n_seg - 1 {
            for k in 0..n_tube {
                let kn = (k + 1) % n_tube;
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
        cage.add_quad(
            [rings[0][0], rings[0][5], rings[0][4], rings[0][3]],
            [uvs[0][0], uvs[0][5], uvs[0][4], uvs[0][3]],
        );
        let l = n_seg - 1;
        cage.add_quad(
            [rings[l][0], rings[l][1], rings[l][2], rings[l][3]],
            [uvs[l][0], uvs[l][1], uvs[l][2], uvs[l][3]],
        );
        cage.add_quad(
            [rings[l][0], rings[l][3], rings[l][4], rings[l][5]],
            [uvs[l][0], uvs[l][3], uvs[l][4], uvs[l][5]],
        );
    }

    let mut sub = finalize_submesh(
        cage.into_attributed(),
        &SubMeshSpec {
            name: "camisole_straps",
            material_id,
            atlas_region: AtlasRegionId::CamisoleTop,
            physics_role: PhysicsRole::ClothStrap,
            layer_id: 2,
            sss_group_id: 0,
            skin_hint: SkinRegionHint::CamisoleStraps,
            subdiv_levels: 1,
            sculpt: SculptRefinement::default(),
        },
        rig,
        |_p, uv| {
            let t = ((uv[1] - 0.70) / 0.25).clamp(0.0, 1.0);
            if t < 0.10 || t > 0.90 {
                0.85
            } else {
                0.15
            }
        },
        |_, _| true,
    );

    for i in 0..sub.positions.len() {
        let p = to_f64_p(sub.positions[i]);
        let p_out = push_outside_safe(body_skin, torso_tris, p, 0.0012, false);
        sub.positions[i] = [p_out[0] as f32, p_out[1] as f32, p_out[2] as f32];
    }
    recompute_submesh_tangents_and_normals(&mut sub);
    sub
}

fn eval_strap_curve(sign: f64, t: f64) -> [f64; 3] {
    // Multi-segment Catmull/piecewise anatomical curve from cup apex -> clavicle -> shoulder -> back hem
    let pts = [
        [sign * 0.104, 1.264, 0.142], // 0: anchored directly into top rim of bust cup
        [sign * 0.106, 1.356, 0.072], // 1: hugging front clavicle
        [sign * 0.106, 1.412, -0.006], // 2: flush over shoulder trap ridge
        [sign * 0.096, 1.326, -0.086], // 3: hugging upper back scapula
        [sign * 0.090, 1.230, -0.096], // 4: anchored into back camisole hem
    ];
    let scaled = t.clamp(0.0, 1.0) * 4.0;
    let idx = (scaled.floor() as usize).min(3);
    let f = scaled - (idx as f64);
    let a = pts[idx];
    let b = pts[idx + 1];
    [
        a[0] + (b[0] - a[0]) * f,
        a[1] + (b[1] - a[1]) * f,
        a[2] + (b[2] - a[2]) * f,
    ]
}

/// Snaps `c` toward the closest skin point on `tris` plus `clearance` outward so straps hug
/// shoulders/clavicles flush without floating off into empty space.
fn push_closest_outside(
    target: &SubMesh,
    tris: &[[u32; 3]],
    p: [f64; 3],
    clearance: f64,
) -> [f64; 3] {
    let mut best_d2 = f64::INFINITY;
    let mut best_q = p;
    let mut best_n = [0.0_f64, 1.0, 0.0];
    for &[i0, i1, i2] in tris {
        let a = to_f64_p(target.positions[i0 as usize]);
        let b = to_f64_p(target.positions[i1 as usize]);
        let c = to_f64_p(target.positions[i2 as usize]);
        let max_y = a[1].max(b[1]).max(c[1]);
        let min_y = a[1].min(b[1]).min(c[1]);
        if p[1] > max_y + 0.06 || p[1] < min_y - 0.06 {
            continue;
        }
        let q = closest_point_on_tri(p, a, b, c);
        let dx = p[0] - q[0];
        let dy = p[1] - q[1];
        let dz = p[2] - q[2];
        let d2 = dx * dx + dy * dy + dz * dz;
        if d2 < best_d2 {
            best_d2 = d2;
            best_q = q;
            let n0 = target.normals[i0 as usize];
            let n1 = target.normals[i1 as usize];
            let n2 = target.normals[i2 as usize];
            let nx = f64::from(n0[0] + n1[0] + n2[0]);
            let ny = f64::from(n0[1] + n1[1] + n2[1]);
            let nz = f64::from(n0[2] + n1[2] + n2[2]);
            let nl = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-9);
            best_n = [nx / nl, ny / nl, nz / nl];
        }
    }
    if best_d2.is_finite() {
        [
            best_q[0] + best_n[0] * clearance,
            best_q[1] + best_n[1] * clearance,
            best_q[2] + best_n[2] * clearance,
        ]
    } else {
        p
    }
}

fn build_leggings(
    rig: &AnatomicalRig,
    body_skin: &SubMesh,
    torso_tris: &[[u32; 3]],
    subdiv_levels: usize,
    material_id: u32,
) -> SubMesh {
    let mut cage = CageBuilder::new();
    let n_ring = 34_usize;

    let waist_ys: [f64; 5] = [0.855, 0.895, 0.935, 0.975, 1.012];
    let mut waist_rings = Vec::with_capacity(waist_ys.len());
    let mut waist_uvs = Vec::with_capacity(waist_ys.len());

    for (ri, &y) in waist_ys.iter().enumerate() {
        let mut ring = Vec::with_capacity(n_ring);
        let mut r_uv = Vec::with_capacity(n_ring);
        let is_band = ri >= 3;
        for c in 0..n_ring {
            let theta = 2.0 * PI * (c as f64) / (n_ring as f64);
            let p_raw = sample_waist_hip_point(y, theta);
            let p_out = push_outside_safe(body_skin, torso_tris, p_raw, 0.0050, true);
            ring.push(cage.add_vertex(p_out));

            let u_loc = (c as f32) / (n_ring as f32);
            let uv = if is_band {
                let v_b = if ri == 3 { 0.05 } else { 0.95 };
                AtlasLayout::LEGGINGS_WAISTBAND.map_uv(u_loc, v_b)
            } else if c <= 17 {
                let u = 0.05 + (0.48 - 0.05) * (1.0 - (c as f32 / 17.0));
                let v = 0.72 + 0.10 * (ri as f32 / 2.0);
                [u, v]
            } else {
                let u = 0.52 + (0.95 - 0.52) * ((c - 17) as f32 / 17.0);
                let v = 0.72 + 0.10 * (ri as f32 / 2.0);
                [u, v]
            };
            r_uv.push(cage.add_uv(to_f64_uv(uv)));
        }
        waist_rings.push(ring);
        waist_uvs.push(r_uv);
    }

    for r in 0..waist_ys.len() - 1 {
        for c in 0..n_ring {
            let cn = (c + 1) % n_ring;
            cage.add_quad(
                [
                    waist_rings[r][c],
                    waist_rings[r][cn],
                    waist_rings[r + 1][cn],
                    waist_rings[r + 1][c],
                ],
                [
                    waist_uvs[r][c],
                    waist_uvs[r][cn],
                    waist_uvs[r + 1][cn],
                    waist_uvs[r + 1][c],
                ],
            );
            if r == waist_ys.len() - 2 {
                cage.add_crease(waist_rings[r + 1][c], waist_rings[r + 1][cn]);
            }
        }
    }

    let bot = &waist_rings[0];
    let bot_uv = &waist_uvs[0];
    let m1 = cage.add_vertex(push_outside_safe(body_skin, torso_tris, [0.0, 0.828, 0.028], 0.0046, false));
    let m2 = cage.add_vertex(push_outside_safe(body_skin, torso_tris, [0.0, 0.828, -0.036], 0.0046, false));
    let l_in1 = cage.add_vertex(push_outside_safe(body_skin, torso_tris, [0.014, 0.818, 0.034], 0.0046, false));
    let l_in2 = cage.add_vertex(push_outside_safe(body_skin, torso_tris, [0.014, 0.818, -0.042], 0.0046, false));
    let r_in1 = cage.add_vertex(push_outside_safe(body_skin, torso_tris, [-0.014, 0.818, 0.034], 0.0046, false));
    let r_in2 = cage.add_vertex(push_outside_safe(body_skin, torso_tris, [-0.014, 0.818, -0.042], 0.0046, false));

    let uv_l = cage.add_uv(to_f64_uv(AtlasLayout::LEGGINGS_LEFT_LEG.map_uv(0.95, 0.88)));
    let uv_r = cage.add_uv(to_f64_uv(AtlasLayout::LEGGINGS_RIGHT_LEG.map_uv(0.05, 0.88)));

    cage.add_quad([bot[1], bot[0], m1, l_in1], [bot_uv[1], bot_uv[0], uv_l, uv_l]);
    cage.add_quad([l_in1, m1, m2, l_in2], [uv_l, uv_l, uv_l, uv_l]);
    cage.add_quad([l_in2, m2, bot[17], bot[16]], [uv_l, uv_l, bot_uv[17], bot_uv[16]]);

    cage.add_quad([bot[0], bot[33], r_in1, m1], [bot_uv[0], bot_uv[33], uv_r, uv_r]);
    cage.add_quad([m1, r_in1, r_in2, m2], [uv_r, uv_r, uv_r, uv_r]);
    cage.add_quad([m2, r_in2, bot[18], bot[17]], [uv_r, uv_r, bot_uv[18], bot_uv[17]]);

    let mut left_top: Vec<usize> = (1..=16).map(|i| bot[i]).collect();
    left_top.push(l_in2);
    left_top.push(l_in1);
    let mut left_top_uv: Vec<usize> = (1..=16).map(|i| bot_uv[i]).collect();
    left_top_uv.push(uv_l);
    left_top_uv.push(uv_l);

    let mut right_top: Vec<usize> = (18..=33).map(|i| bot[i]).collect();
    right_top.push(r_in1);
    right_top.push(r_in2);
    let mut right_top_uv: Vec<usize> = (18..=33).map(|i| bot_uv[i]).collect();
    right_top_uv.push(uv_r);
    right_top_uv.push(uv_r);

    build_legging_leg(&mut cage, body_skin, torso_tris, &left_top, &left_top_uv, true);
    build_legging_leg(&mut cage, body_skin, torso_tris, &right_top, &right_top_uv, false);

    let spec = SubMeshSpec {
        name: "leggings",
        material_id,
        atlas_region: AtlasRegionId::Leggings,
        physics_role: PhysicsRole::ClothLeggings,
        layer_id: 1,
        sss_group_id: 0,
        skin_hint: SkinRegionHint::Leggings,
        subdiv_levels,
        sculpt: SculptRefinement {
            laplacian_passes: 1,
            laplacian_lambda: 0.14,
            dabs: Vec::new(),
        },
    };

    let mut sub = finalize_submesh(
        cage.into_attributed(),
        &spec,
        rig,
        |_p, uv| {
            if uv[1] > 0.92 {
                0.30
            } else if uv[1] < 0.06 {
                0.20
            } else {
                0.04
            }
        },
        |_p, uv| {
            let u = uv[0];
            let v = uv[1];
            let near_waist = v >= 0.845;
            let near_rise = (u - AtlasLayout::LEGGINGS_LEFT_RISE_SEAM_U).abs() < 0.015
                || (u - AtlasLayout::LEGGINGS_RIGHT_RISE_SEAM_U).abs() < 0.015;
            let near_cuff =
                (AtlasLayout::LEGGINGS_ANKLE_CUFF_V_MIN..=AtlasLayout::LEGGINGS_ANKLE_CUFF_V_MAX)
                    .contains(&v);
            near_waist || near_rise || near_cuff
        },
    );

    for i in 0..sub.positions.len() {
        let p = to_f64_p(sub.positions[i]);
        let p_out = push_outside_safe(body_skin, torso_tris, p, 0.0046, true);
        sub.positions[i] = [p_out[0] as f32, p_out[1] as f32, p_out[2] as f32];
    }
    recompute_submesh_tangents_and_normals(&mut sub);
    sub
}

fn build_legging_leg(
    cage: &mut CageBuilder,
    body_skin: &SubMesh,
    torso_tris: &[[u32; 3]],
    top_loop: &[usize],
    top_uv: &[usize],
    is_left: bool,
) {
    let sign = if is_left { 1.0 } else { -1.0 };
    let angles = compute_leg_loop_angles(cage, top_loop, sign * 0.098, -0.005);

    let stations: [(f64, f64, f64, f64, f64, f64); 9] = [
        (0.790, sign * 0.098, -0.005, 0.094, 0.094, 0.106),
        (0.700, sign * 0.094, 0.000, 0.087, 0.088, 0.094),
        (0.600, sign * 0.089, 0.003, 0.076, 0.077, 0.080),
        (0.500, sign * 0.086, 0.005, 0.062, 0.064, 0.062),
        (0.455, sign * 0.084, 0.008, 0.057, 0.059, 0.057),
        (0.365, sign * 0.082, -0.004, 0.059, 0.055, 0.067),
        (0.285, sign * 0.080, -0.008, 0.057, 0.051, 0.065),
        (0.180, sign * 0.078, -0.004, 0.045, 0.045, 0.049),
        (0.095, sign * 0.077, 0.002, 0.038, 0.040, 0.042),
    ];
    let n = top_loop.len();
    let chart = if is_left {
        AtlasLayout::LEGGINGS_LEFT_LEG
    } else {
        AtlasLayout::LEGGINGS_RIGHT_LEG
    };

    let mut prev_ring = top_loop.to_vec();
    let mut prev_uv: Vec<usize> = top_uv.to_vec();

    for (si, &(y, cx, cz, rx, rz_f, rz_b)) in stations.iter().enumerate() {
        let v_loc = 0.90 * (1.0 - (si as f32 / (stations.len() - 1) as f32));
        let mut ring = Vec::with_capacity(n);
        let mut uvs = Vec::with_capacity(n);
        for (k, &ang) in angles.iter().enumerate().take(n) {
            let px = cx + ang.sin() * rx;
            let cos_a = ang.cos();
            let pz = cz + if cos_a >= 0.0 { cos_a * rz_f } else { cos_a * rz_b };
            let p_out = push_outside_safe(body_skin, torso_tris, [px, y, pz], 0.0048, true);
            ring.push(cage.add_vertex(p_out));
            uvs.push(cage.add_uv(to_f64_uv(chart.map_uv(k as f32 / n as f32, v_loc))));
        }

        for k in 0..n {
            let kn = (k + 1) % n;
            cage.add_quad(
                [prev_ring[kn], prev_ring[k], ring[k], ring[kn]],
                [prev_uv[kn], prev_uv[k], uvs[k], uvs[kn]],
            );
            if si == stations.len() - 1 {
                cage.add_crease(ring[k], ring[kn]);
            }
        }
        prev_ring = ring;
        prev_uv = uvs;
    }
}

/// Smooth spherical-globe surface matching the body torso + pendulous L/R bust domes.
fn sample_smooth_camisole_surface(y: f64, theta: f64) -> [f64; 3] {
    let sx = theta.sin();
    let cz = theta.cos();
    let base = sample_waist_hip_point(y, theta);
    if cz > 0.05 && y > 1.090 {
        let x0 = base[0];
        let mut z_boost = 0.0_f64;
        for sign in [1.0_f64, -1.0_f64] {
            let dx = (x0 - sign * 0.080) / 0.092;
            let ry = if y >= 1.186 { 0.108 } else { 0.094 };
            let dy = (y - 1.186) / ry;
            let r2 = dx * dx + dy * dy;
            if r2 < 1.0 {
                // Broad spherical cap matching body.rs rounded globe
                z_boost = z_boost.max(0.096 * (1.0 - r2).powf(0.54));
            }
        }
        let z_final = base[2] + z_boost * cz.powf(0.35);
        return [base[0] + sx * 0.005, y, z_final];
    }
    base
}

fn sample_waist_hip_point(y: f64, theta: f64) -> [f64; 3] {
    let sx = theta.sin();
    let cz = theta.cos();
    let (rx, rz_f, rz_b) = torso_profile(y);
    let mut x = sx * (rx + 0.004);
    let mut z = if cz >= 0.0 {
        cz * (rz_f + 0.004)
    } else {
        cz * (rz_b + 0.004)
    };
    if (0.84..=0.99).contains(&y) && cz < 0.1 {
        let glute_t = (1.0 - ((y - 0.90) / 0.08).powi(2)).max(0.0);
        let lat_w = (sx.abs() * (-cz).max(0.0)).powf(0.8);
        z -= 0.018 * glute_t * lat_w;
        x *= 1.0 + 0.02 * glute_t * sx.abs();
    }
    [x, y, z]
}

/// Pushes `p` strictly outside `tris` by `clearance`, using a tight `±0.028 m` Y band and
/// optional horizontal-clamp (`lock_y`) so waist/hip vertices never fold vertically under overhangs.
fn push_outside_safe(
    target: &SubMesh,
    tris: &[[u32; 3]],
    p: [f64; 3],
    clearance: f64,
    lock_y: bool,
) -> [f64; 3] {
    let mut best_d2 = f64::INFINITY;
    let mut best_q = p;
    let mut best_n = [0.0_f64, 0.0, 1.0];

    for &[i0, i1, i2] in tris {
        let a = to_f64_p(target.positions[i0 as usize]);
        let b = to_f64_p(target.positions[i1 as usize]);
        let c = to_f64_p(target.positions[i2 as usize]);
        let max_y = a[1].max(b[1]).max(c[1]);
        let min_y = a[1].min(b[1]).min(c[1]);
        if p[1] > max_y + 0.028 || p[1] < min_y - 0.028 {
            continue;
        }
        let q = closest_point_on_tri(p, a, b, c);
        let dx = p[0] - q[0];
        let dy = p[1] - q[1];
        let dz = p[2] - q[2];
        let d2 = dx * dx + dy * dy + dz * dz;
        if d2 < best_d2 {
            best_d2 = d2;
            best_q = q;
            let n0 = target.normals[i0 as usize];
            let n1 = target.normals[i1 as usize];
            let n2 = target.normals[i2 as usize];
            let nx = f64::from(n0[0] + n1[0] + n2[0]);
            let ny = f64::from(n0[1] + n1[1] + n2[1]);
            let nz = f64::from(n0[2] + n1[2] + n2[2]);
            let nl = (nx * nx + ny * ny + nz * nz).sqrt().max(1e-9);
            best_n = [nx / nl, ny / nl, nz / nl];
        }
    }

    if !best_d2.is_finite() {
        return p;
    }

    let vx = p[0] - best_q[0];
    let vy = p[1] - best_q[1];
    let vz = p[2] - best_q[2];
    let signed_dist = vx * best_n[0] + vy * best_n[1] + vz * best_n[2];
    if signed_dist < clearance {
        let push = clearance - signed_dist;
        let mut dir = best_n;
        if lock_y {
            dir[1] = 0.0;
            let dl = dir[0].hypot(dir[2]);
            if dl > 1e-6 {
                dir[0] /= dl;
                dir[2] /= dl;
            } else {
                let r_xz = p[0].hypot(p[2]).max(1e-6);
                dir = [p[0] / r_xz, 0.0, p[2] / r_xz];
            }
        }
        [p[0] + dir[0] * push, p[1] + dir[1] * push, p[2] + dir[2] * push]
    } else {
        p
    }
}

/// Gentle tangential smoothing on subdivided cloth after clearance push, re-enforcing minimum clearance.
fn smooth_tangential_preserving_clearance(
    sub: &mut SubMesh,
    body_skin: &SubMesh,
    torso_tris: &[[u32; 3]],
    min_clearance: f64,
    passes: usize,
) {
    let n = sub.positions.len();
    let mut nbrs: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut edge_cnt: std::collections::BTreeMap<(usize, usize), usize> = std::collections::BTreeMap::new();
    for &[a, b, c] in &sub.indices {
        let tri = [a as usize, b as usize, c as usize];
        for k in 0..3 {
            let u = tri[k];
            let v = tri[(k + 1) % 3];
            *edge_cnt.entry((u.min(v), u.max(v))).or_insert(0) += 1;
            if !nbrs[u].contains(&v) {
                nbrs[u].push(v);
            }
            if !nbrs[v].contains(&u) {
                nbrs[v].push(u);
            }
        }
    }
    let mut is_boundary = vec![false; n];
    for (&(u, v), &cnt) in &edge_cnt {
        if cnt == 1 {
            is_boundary[u] = true;
            is_boundary[v] = true;
        }
    }

    for _ in 0..passes {
        let prev = sub.positions.clone();
        for i in 0..n {
            if is_boundary[i] || nbrs[i].is_empty() {
                continue;
            }
            let mut avg = [0.0_f64; 3];
            for &j in &nbrs[i] {
                avg[0] += f64::from(prev[j][0]);
                avg[1] += f64::from(prev[j][1]);
                avg[2] += f64::from(prev[j][2]);
            }
            let k = nbrs[i].len() as f64;
            let p = to_f64_p(prev[i]);
            let cand = [
                p[0] * 0.72 + (avg[0] / k) * 0.28,
                p[1] * 0.72 + (avg[1] / k) * 0.28,
                p[2] * 0.72 + (avg[2] / k) * 0.28,
            ];
            let safe = push_outside_safe(body_skin, torso_tris, cand, min_clearance, cand[1] < 1.11);
            sub.positions[i] = [safe[0] as f32, safe[1] as f32, safe[2] as f32];
        }
    }
}

fn to_f64_p(p: [f32; 3]) -> [f64; 3] {
    [f64::from(p[0]), f64::from(p[1]), f64::from(p[2])]
}

fn closest_point_on_tri(p: [f64; 3], a: [f64; 3], b: [f64; 3], c: [f64; 3]) -> [f64; 3] {
    let ab = sub3(b, a);
    let ac = sub3(c, a);
    let ap = sub3(p, a);
    let d1 = dot3(ab, ap);
    let d2 = dot3(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = sub3(p, b);
    let d3 = dot3(ab, bp);
    let d4 = dot3(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return add3(a, scale3(ab, v));
    }
    let cp = sub3(p, c);
    let d5 = dot3(ab, cp);
    let d6 = dot3(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return add3(a, scale3(ac, w));
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return add3(b, scale3(sub3(c, b), w));
    }
    let denom = 1.0 / (va + vb + vc).max(1e-18);
    let v = vb * denom;
    let w = vc * denom;
    add3(a, add3(scale3(ab, v), scale3(ac, w)))
}

fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scale3(a: [f64; 3], s: f64) -> [f64; 3] {
    [a[0] * s, a[1] * s, a[2] * s]
}

fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross_norm(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    let cx = a[1] * b[2] - a[2] * b[1];
    let cy = a[2] * b[0] - a[0] * b[2];
    let cz = a[0] * b[1] - a[1] * b[0];
    let l = (cx * cx + cy * cy + cz * cz).sqrt().max(1e-9);
    [cx / l, cy / l, cz / l]
}
