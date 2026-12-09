//! Continuous quad-manifold female body cage (torso, natural-pendulous bust with cleavage,
//! hourglass waist, iliac hips & rounded glutes, athletic thighs/calves/ankles/feet, arms,
//! and 5-finger articulated hands), subdivided with `try_catmull_clark_open_uv` and refined
//! via `SculptMesh`.

use std::f64::consts::PI;

use scene::character::{AtlasLayout, AtlasRegionId, PhysicsRole, SubMesh};
use sculpt::brush::SculptDab;

use crate::mesh_ops::{finalize_submesh, CageBuilder, SculptRefinement, SubMeshSpec};
use crate::skeleton_rig::{AnatomicalRig, SkinRegionHint};

/// Builds the `body_skin` SubMesh + interior soft-tissue anchor vertices and `tet_elements`.
pub fn build_body_submesh(
    rig: &AnatomicalRig,
    subdiv_levels: usize,
    material_id: u32,
) -> SubMesh {
    let mut cage = CageBuilder::new();
    let n_ring = 34_usize;

    let ring_ys: [f64; 14] = [
        0.855, // 0: crotch / glute fold
        0.900, // 1: mid-hip / trochanter
        0.955, // 2: iliac crest
        1.015, // 3: lower waist
        1.070, // 4: pinched waist
        1.125, // 5: lower ribcage / underbust
        1.175, // 6: mid-bust / axilla bottom
        1.230, // 7: upper-mid chest
        1.285, // 8: upper chest / breast root top
        1.340, // 9: axillary fold / shoulder base
        1.385, // 10: deltoid / shoulder crest
        1.410, // 11: horizontal clavicle / trap transition
        1.435, // 12: slender neck base
        1.470, // 13: neck collar (matches head_face_neck base)
    ];

    let mut torso_rings: Vec<Vec<usize>> = Vec::with_capacity(ring_ys.len());
    for &y in &ring_ys {
        let mut ring = Vec::with_capacity(n_ring);
        for i in 0..n_ring {
            let theta = 2.0 * PI * (i as f64) / (n_ring as f64);
            let p = eval_torso_surface(y, theta);
            ring.push(cage.add_vertex(p));
        }
        torso_rings.push(ring);
    }

    let mut front_uvs: Vec<Vec<usize>> = vec![vec![0; n_ring]; ring_ys.len()];
    let mut back_uvs: Vec<Vec<usize>> = vec![vec![0; n_ring]; ring_ys.len()];
    for (ri, &y) in ring_ys.iter().enumerate() {
        let v_norm = ((y - 0.84) / (1.47 - 0.84)).clamp(0.0, 1.0) as f32;
        for i in 0..n_ring {
            let mut ang = 2.0 * PI * (i as f64) / (n_ring as f64);
            if ang > PI {
                ang -= 2.0 * PI;
            }
            let u_front_local = ((ang / PI) + 0.5).clamp(0.0, 1.0) as f32;
            front_uvs[ri][i] =
                cage.add_uv(to_f64_uv(AtlasLayout::BODY_FRONT_TORSO.map_uv(u_front_local, v_norm)));

            let back_ang = if ang >= 0.0 { PI - ang } else { -PI - ang };
            let u_back_local = ((back_ang / PI) + 0.5).clamp(0.0, 1.0) as f32;
            back_uvs[ri][i] =
                cage.add_uv(to_f64_uv(AtlasLayout::BODY_BACK_TORSO.map_uv(u_back_local, v_norm)));
        }
    }

    let is_arm_patch = |r: usize, c: usize| -> bool {
        (8..=10).contains(&r) && ((6..=10).contains(&c) || (23..=27).contains(&c))
    };
    let is_bust_patch = |r: usize, c: usize| -> bool {
        (5..=7).contains(&r) && ((1..=3).contains(&c) || (30..=32).contains(&c))
    };

    for r in 0..ring_ys.len() - 1 {
        for c in 0..n_ring {
            if is_arm_patch(r, c) || is_bust_patch(r, c) {
                continue;
            }
            let c_next = (c + 1) % n_ring;
            let v = [
                torso_rings[r][c],
                torso_rings[r][c_next],
                torso_rings[r + 1][c_next],
                torso_rings[r + 1][c],
            ];
            let is_front = !(8..26).contains(&c);
            let uv_grid = if is_front { &front_uvs } else { &back_uvs };
            let uv = [
                uv_grid[r][c],
                uv_grid[r][c_next],
                uv_grid[r + 1][c_next],
                uv_grid[r + 1][c],
            ];
            cage.add_quad(v, uv);
        }
    }

    build_breast_dome(
        &mut cage,
        &torso_rings,
        &front_uvs,
        true,
        [1, 2, 3, 4],
        [5, 6, 7, 8],
    );
    build_breast_dome(
        &mut cage,
        &torso_rings,
        &front_uvs,
        false,
        [30, 31, 32, 33],
        [5, 6, 7, 8],
    );

    // --- 3-quad crotch perineum bridge closing inner thigh naturally -> 18-vert twist-free leg loops ---
    let bot = &torso_rings[0];
    let m1 = cage.add_vertex([0.0, 0.832, 0.028]);
    let m2 = cage.add_vertex([0.0, 0.832, -0.036]);
    let l_in1 = cage.add_vertex([0.015, 0.822, 0.034]);
    let l_in2 = cage.add_vertex([0.015, 0.822, -0.042]);
    let r_in1 = cage.add_vertex([-0.015, 0.822, 0.034]);
    let r_in2 = cage.add_vertex([-0.015, 0.822, -0.042]);

    let uv_m1 = cage.add_uv(to_f64_uv(AtlasLayout::BODY_FRONT_TORSO.map_uv(0.50, 0.02)));
    let uv_m2 = cage.add_uv(to_f64_uv(AtlasLayout::BODY_BACK_TORSO.map_uv(0.50, 0.02)));
    let uv_lin1 = cage.add_uv(to_f64_uv(AtlasLayout::BODY_FRONT_TORSO.map_uv(0.54, 0.02)));
    let uv_lin2 = cage.add_uv(to_f64_uv(AtlasLayout::BODY_BACK_TORSO.map_uv(0.46, 0.02)));
    let uv_rin1 = cage.add_uv(to_f64_uv(AtlasLayout::BODY_FRONT_TORSO.map_uv(0.46, 0.02)));
    let uv_rin2 = cage.add_uv(to_f64_uv(AtlasLayout::BODY_BACK_TORSO.map_uv(0.54, 0.02)));

    // Left 3-quad bridge
    cage.add_quad(
        [bot[1], bot[0], m1, l_in1],
        [front_uvs[0][1], front_uvs[0][0], uv_m1, uv_lin1],
    );
    cage.add_quad([l_in1, m1, m2, l_in2], [uv_lin1, uv_m1, uv_m2, uv_lin2]);
    cage.add_quad(
        [l_in2, m2, bot[17], bot[16]],
        [uv_lin2, uv_m2, back_uvs[0][17], back_uvs[0][16]],
    );

    // Right 3-quad bridge
    cage.add_quad(
        [bot[0], bot[33], r_in1, m1],
        [front_uvs[0][0], front_uvs[0][33], uv_rin1, uv_m1],
    );
    cage.add_quad([m1, r_in1, r_in2, m2], [uv_m1, uv_rin1, uv_rin2, uv_m2]);
    cage.add_quad(
        [m2, r_in2, bot[18], bot[17]],
        [uv_m2, uv_rin2, back_uvs[0][18], back_uvs[0][17]],
    );

    let mut left_leg_top: Vec<usize> = (1..=16).map(|i| bot[i]).collect();
    left_leg_top.push(l_in2);
    left_leg_top.push(l_in1);

    let mut right_leg_top: Vec<usize> = (18..=33).map(|i| bot[i]).collect();
    right_leg_top.push(r_in1);
    right_leg_top.push(r_in2);

    build_leg(&mut cage, &left_leg_top, true);
    build_leg(&mut cage, &right_leg_top, false);

    // --- Left & Right 16-vert Armholes + Arms + 5-Finger Hands ---
    let left_arm_loop = vec![
        torso_rings[8][6],
        torso_rings[8][7],
        torso_rings[8][8],
        torso_rings[8][9],
        torso_rings[8][10],
        torso_rings[8][11],
        torso_rings[9][11],
        torso_rings[10][11],
        torso_rings[11][11],
        torso_rings[11][10],
        torso_rings[11][9],
        torso_rings[11][8],
        torso_rings[11][7],
        torso_rings[11][6],
        torso_rings[10][6],
        torso_rings[9][6],
    ];
    let right_arm_loop = vec![
        torso_rings[8][23],
        torso_rings[8][24],
        torso_rings[8][25],
        torso_rings[8][26],
        torso_rings[8][27],
        torso_rings[8][28],
        torso_rings[9][28],
        torso_rings[10][28],
        torso_rings[11][28],
        torso_rings[11][27],
        torso_rings[11][26],
        torso_rings[11][25],
        torso_rings[11][24],
        torso_rings[11][23],
        torso_rings[10][23],
        torso_rings[9][23],
    ];
    build_arm_and_hand(&mut cage, &left_arm_loop, true);
    build_arm_and_hand(&mut cage, &right_arm_loop, false);

    let spec = SubMeshSpec {
        name: "body_skin",
        material_id,
        atlas_region: AtlasRegionId::BodySkin,
        physics_role: PhysicsRole::SoftTissue,
        layer_id: 0,
        sss_group_id: 1,
        skin_hint: SkinRegionHint::BodySkin,
        subdiv_levels,
        sculpt: SculptRefinement {
            laplacian_passes: 2,
            laplacian_lambda: 0.22,
            dabs: vec![
                SculptDab {
                    x: 0.0,
                    y: 1.405,
                    z: 0.065,
                    radius: 0.036,
                    strength: -0.004,
                    pressure: 1.0,
                    spacing: 0.1,
                    stabilizer: 0.0,
                    timestamp_us: 1,
                },
                SculptDab {
                    x: 0.0,
                    y: 1.01,
                    z: -0.076,
                    radius: 0.050,
                    strength: -0.003,
                    pressure: 1.0,
                    spacing: 0.1,
                    stabilizer: 0.0,
                    timestamp_us: 2,
                },
            ],
        },
    };

    let mut submesh = finalize_submesh(
        cage.into_attributed(),
        &spec,
        rig,
        |p, _uv| compute_body_pin_weight(p),
        |_, _| false,
    );

    add_soft_tissue_tets(&mut submesh, rig);
    submesh
}

fn to_f64_uv(uv: [f32; 2]) -> [f64; 2] {
    [f64::from(uv[0]), f64::from(uv[1])]
}

fn eval_torso_surface(y: f64, theta: f64) -> [f64; 3] {
    let sx = theta.sin();
    let cz = theta.cos();
    let (rx, rz_f, rz_b) = torso_profile(y);

    let mut x = sx * rx;
    let mut z = if cz >= 0.0 { cz * rz_f } else { cz * rz_b };

    // Sternum / cleavage valley in front chest
    if cz > 0.45 && y > 1.13 && y < 1.38 {
        let mid_weight = ((cz - 0.45) / 0.55).powi(2);
        let y_w = ((y - 1.13) / 0.12).min(1.0) * ((1.38 - y) / 0.12).min(1.0);
        z -= 0.014 * mid_weight * y_w;
    }

    // Back spine furrow & gluteal cleft
    if cz < -0.55 {
        let back_w = ((-cz - 0.55) / 0.45).powi(2);
        if (0.96..=1.38).contains(&y) {
            z += 0.009 * back_w;
        } else if y < 0.96 {
            z += 0.024 * back_w;
        }
    }

    // Iliac hip / glute fullness
    if (0.84..=0.99).contains(&y) && cz < 0.1 {
        let glute_t = (1.0 - ((y - 0.90) / 0.08).powi(2)).max(0.0);
        let lat_w = (sx.abs() * (-cz).max(0.0)).powf(0.8);
        z -= 0.018 * glute_t * lat_w;
        x *= 1.0 + 0.02 * glute_t * sx.abs();
    }

    // Clavicle subtle ridge at y ~ 1.40
    if cz > 0.25 && y > 1.380 && y < 1.420 {
        let cl_t = 1.0 - ((y - 1.400) / 0.020).powi(2);
        let x_w = ((sx.abs() - 0.14) / 0.55).clamp(0.0, 1.0);
        z += 0.005 * cl_t.max(0.0) * x_w;
    }

    [x, y, z]
}

pub(crate) fn torso_profile(y: f64) -> (f64, f64, f64) {
    // Slender feminine shoulders (~0.156 m half-width) + smooth continuous hourglass hip S-curve
    const KNOTS: [(f64, f64, f64, f64); 14] = [
        (0.855, 0.180, 0.100, 0.142),
        (0.900, 0.184, 0.100, 0.144),
        (0.955, 0.166, 0.088, 0.116),
        (1.015, 0.136, 0.076, 0.090),
        (1.070, 0.114, 0.068, 0.078),
        (1.125, 0.125, 0.078, 0.085),
        (1.175, 0.140, 0.090, 0.095),
        (1.230, 0.148, 0.094, 0.100),
        (1.285, 0.154, 0.090, 0.100),
        (1.340, 0.158, 0.082, 0.095),
        (1.385, 0.156, 0.070, 0.082),
        (1.410, 0.128, 0.056, 0.068),
        (1.435, 0.054, 0.047, 0.054),
        (1.470, 0.045, 0.044, 0.048),
    ];

    if y <= KNOTS[0].0 {
        return (KNOTS[0].1, KNOTS[0].2, KNOTS[0].3);
    }
    for w in KNOTS.windows(2) {
        if y <= w[1].0 {
            let t = (y - w[0].0) / (w[1].0 - w[0].0);
            let s = t * t * (3.0 - 2.0 * t);
            return (
                w[0].1 + (w[1].1 - w[0].1) * s,
                w[0].2 + (w[1].2 - w[0].2) * s,
                w[0].3 + (w[1].3 - w[0].3) * s,
            );
        }
    }
    let last = KNOTS[KNOTS.len() - 1];
    (last.1, last.2, last.3)
}

fn build_breast_dome(
    cage: &mut CageBuilder,
    torso_rings: &[Vec<usize>],
    front_uvs: &[Vec<usize>],
    is_left: bool,
    cols: [usize; 4],
    rows: [usize; 4],
) {
    let b_verts = [
        torso_rings[rows[0]][cols[0]],
        torso_rings[rows[0]][cols[1]],
        torso_rings[rows[0]][cols[2]],
        torso_rings[rows[0]][cols[3]],
        torso_rings[rows[1]][cols[3]],
        torso_rings[rows[2]][cols[3]],
        torso_rings[rows[3]][cols[3]],
        torso_rings[rows[3]][cols[2]],
        torso_rings[rows[3]][cols[1]],
        torso_rings[rows[3]][cols[0]],
        torso_rings[rows[2]][cols[0]],
        torso_rings[rows[1]][cols[0]],
    ];
    let b_uvs = [
        front_uvs[rows[0]][cols[0]],
        front_uvs[rows[0]][cols[1]],
        front_uvs[rows[0]][cols[2]],
        front_uvs[rows[0]][cols[3]],
        front_uvs[rows[1]][cols[3]],
        front_uvs[rows[2]][cols[3]],
        front_uvs[rows[3]][cols[3]],
        front_uvs[rows[3]][cols[2]],
        front_uvs[rows[3]][cols[1]],
        front_uvs[rows[3]][cols[0]],
        front_uvs[rows[2]][cols[0]],
        front_uvs[rows[1]][cols[0]],
    ];

    let sign = if is_left { 1.0 } else { -1.0 };
    // Broad, smoothly rounded natural pendulous teardrop globe (no pointed cone).
    let dome_center = [sign * 0.082, 1.186, 0.174];
    let base_center = [sign * 0.072, 1.202, 0.086];
    let u0 = cage.uvs[front_uvs[rows[1]][cols[1]]];
    let u1 = cage.uvs[front_uvs[rows[2]][cols[2]]];
    let center_uv = [0.5 * (u0[0] + u1[0]), 0.5 * (u0[1] + u1[1])];

    let mut prev_v = b_verts.to_vec();
    let mut prev_uv = b_uvs.to_vec();

    // Spherical-cap parameterization: wide radii near apex + cos(phi) front curvature.
    let ring_params: [(f64, f64, f64); 4] = [
        (0.92, 0.030, -0.006),
        (0.76, 0.056, -0.012),
        (0.56, 0.076, -0.016),
        (0.35, 0.086, -0.018),
    ];

    for (k, &(rad_scale, z_push, y_sag)) in ring_params.iter().enumerate() {
        let mut cur_v = Vec::with_capacity(12);
        let mut cur_uv = Vec::with_capacity(12);
        let lat_flare = 1.0 + 0.38 * (1.0 - rad_scale) * rad_scale;
        for j in 0..12 {
            let bp = cage.vertices[b_verts[j]];
            let dx = bp.x - base_center[0];
            let dy = bp.y - base_center[1];
            let dz = bp.z - base_center[2];
            let lower_full = if dy < 0.0 { 1.12 } else { 0.94 };
            let z_extra = if dy < 0.0 {
                0.008 * ((k + 1) as f64 / 4.0) * (-dy / 0.08).min(1.0)
            } else {
                0.0
            };
            let cx_blend = base_center[0] + (dome_center[0] - base_center[0]) * (1.0 - rad_scale);
            let px = cx_blend + dx * rad_scale * lat_flare;
            let py = base_center[1] + dy * rad_scale * lower_full + y_sag;
            let pz = base_center[2] + dz * rad_scale + z_push + z_extra;
            cur_v.push(cage.add_vertex([px, py, pz]));

            let bu = cage.uvs[b_uvs[j]];
            cur_uv.push(cage.add_uv([
                center_uv[0] + (bu[0] - center_uv[0]) * rad_scale,
                center_uv[1] + (bu[1] - center_uv[1]) * rad_scale,
            ]));
        }

        for j in 0..12 {
            let jn = (j + 1) % 12;
            cage.add_quad(
                [prev_v[j], prev_v[jn], cur_v[jn], cur_v[j]],
                [prev_uv[j], prev_uv[jn], cur_uv[jn], cur_uv[j]],
            );
        }
        prev_v = cur_v;
        prev_uv = cur_uv;
    }

    let mut inner_grid_v = [[0_usize; 4]; 4];
    let mut inner_grid_uv = [[0_usize; 4]; 4];
    let perim_map: [(usize, usize); 12] = [
        (0, 0), (0, 1), (0, 2), (0, 3),
        (1, 3), (2, 3), (3, 3),
        (3, 2), (3, 1), (3, 0),
        (2, 0), (1, 0),
    ];
    for (j, &(r, c)) in perim_map.iter().enumerate() {
        inner_grid_v[r][c] = prev_v[j];
        inner_grid_uv[r][c] = prev_uv[j];
    }
    for r in 1..=2 {
        for c in 1..=2 {
            // Wide gentle inner dome cap (0.022 m separation, minimal +0.002 m delta ahead of ring 4)
            let u_f = (c as f64 - 1.5) * 0.020;
            let v_f = (r as f64 - 1.5) * 0.020;
            inner_grid_v[r][c] = cage.add_vertex([
                dome_center[0] + u_f,
                dome_center[1] - 0.008 + v_f,
                dome_center[2] + 0.002,
            ]);
            inner_grid_uv[r][c] = cage.add_uv([
                center_uv[0] + (c as f64 - 1.5) * 0.012,
                center_uv[1] + (r as f64 - 1.5) * 0.012,
            ]);
        }
    }
    for r in 0..3 {
        for c in 0..3 {
            cage.add_quad(
                [
                    inner_grid_v[r][c],
                    inner_grid_v[r][c + 1],
                    inner_grid_v[r + 1][c + 1],
                    inner_grid_v[r + 1][c],
                ],
                [
                    inner_grid_uv[r][c],
                    inner_grid_uv[r][c + 1],
                    inner_grid_uv[r + 1][c + 1],
                    inner_grid_uv[r + 1][c],
                ],
            );
        }
    }
}

/// Computes exact per-vertex angles around the leg center from the 18-vert `top_loop`
/// so lower leg rings align cleanly with ZERO glute/thigh twist.
pub(crate) fn compute_leg_loop_angles(cage: &CageBuilder, top_loop: &[usize], cx0: f64, cz0: f64) -> Vec<f64> {
    top_loop
        .iter()
        .map(|&vi| {
            let p = cage.vertices[vi];
            (p.x - cx0).atan2(p.z - cz0)
        })
        .collect()
}

fn build_leg(cage: &mut CageBuilder, top_loop: &[usize], is_left: bool) {
    let sign = if is_left { 1.0 } else { -1.0 };
    let angles = compute_leg_loop_angles(cage, top_loop, sign * 0.098, -0.005);

    let leg_knots: [(f64, f64, f64, f64, f64, f64); 11] = [
        (0.790, sign * 0.098, -0.005, 0.090, 0.090, 0.102),
        (0.700, sign * 0.094, 0.000, 0.083, 0.084, 0.090),
        (0.600, sign * 0.089, 0.003, 0.072, 0.073, 0.076),
        (0.500, sign * 0.086, 0.005, 0.058, 0.060, 0.058),
        (0.455, sign * 0.084, 0.008, 0.053, 0.055, 0.053),
        (0.365, sign * 0.082, -0.004, 0.055, 0.051, 0.063),
        (0.285, sign * 0.080, -0.008, 0.053, 0.047, 0.061),
        (0.180, sign * 0.078, -0.004, 0.041, 0.041, 0.045),
        (0.085, sign * 0.077, 0.002, 0.034, 0.036, 0.038),
        (0.036, sign * 0.077, 0.022, 0.038, 0.068, 0.042),
        (0.001, sign * 0.077, 0.046, 0.042, 0.096, 0.044),
    ];

    let n = top_loop.len(); // 18
    let mut prev_ring = top_loop.to_vec();
    let mut prev_uv: Vec<usize> = (0..n)
        .map(|k| {
            let u_local = if is_left {
                0.05 + 0.42 * (k as f32 / n as f32)
            } else {
                0.53 + 0.42 * (k as f32 / n as f32)
            };
            cage.add_uv(to_f64_uv(AtlasLayout::BODY_LEGS_ANKLES.map_uv(u_local, 0.98)))
        })
        .collect();

    for &(y, cx, cz, rx, rz_f, rz_b) in &leg_knots {
        let v_local = (y / 0.855).clamp(0.0, 1.0) as f32;
        let mut ring = Vec::with_capacity(n);
        let mut uvs = Vec::with_capacity(n);
        for (k, &ang) in angles.iter().enumerate().take(n) {
            let px = cx + ang.sin() * rx;
            let cos_a = ang.cos();
            let pz = cz + if cos_a >= 0.0 { cos_a * rz_f } else { cos_a * rz_b };
            ring.push(cage.add_vertex([px, y, pz]));

            let u_local = if is_left {
                0.05 + 0.42 * (k as f32 / n as f32)
            } else {
                0.53 + 0.42 * (k as f32 / n as f32)
            };
            uvs.push(cage.add_uv(to_f64_uv(AtlasLayout::BODY_LEGS_ANKLES.map_uv(u_local, v_local))));
        }

        for k in 0..n {
            let kn = (k + 1) % n;
            cage.add_quad(
                [prev_ring[kn], prev_ring[k], ring[k], ring[kn]],
                [prev_uv[kn], prev_uv[k], uvs[k], uvs[kn]],
            );
        }
        prev_ring = ring;
        prev_uv = uvs;
    }

    // Cap 18-vert foot sole with 8 quads
    for j in 0..8 {
        let a = j;
        let b = j + 1;
        let c = 17 - (j + 1);
        let d = 17 - j;
        cage.add_quad(
            [prev_ring[d], prev_ring[c], prev_ring[b], prev_ring[a]],
            [prev_uv[d], prev_uv[c], prev_uv[b], prev_uv[a]],
        );
    }
}

fn build_arm_and_hand(cage: &mut CageBuilder, arm_loop: &[usize], is_left: bool) {
    let sign = if is_left { 1.0 } else { -1.0 };

    // Arms in ~18.5 deg rest A-pose from narrower shoulder (0.156 m) matching skeleton_rig.rs,
    // keeping hands clearly inside Panel 0 and Panel 2 edges while clearing hips > 12 cm.
    let arm_stations: [(f64, f64, f64, f64, f64); 9] = [
        (sign * 0.164, 1.365, -0.004, 0.046, 0.048), // 0: deltoid cap
        (sign * 0.186, 1.305, -0.006, 0.040, 0.042), // 1: upper bicep
        (sign * 0.214, 1.215, -0.008, 0.036, 0.038), // 2: mid bicep
        (sign * 0.242, 1.124, -0.008, 0.033, 0.035), // 3: elbow
        (sign * 0.270, 1.040, -0.002, 0.034, 0.035), // 4: upper forearm
        (sign * 0.296, 0.958, 0.002, 0.026, 0.028),  // 5: mid forearm
        (sign * 0.319, 0.895, 0.004, 0.021, 0.025),  // 6: wrist
        (sign * 0.331, 0.857, 0.004, 0.015, 0.034),  // 7: mid palm
        (sign * 0.341, 0.819, 0.004, 0.012, 0.036),  // 8: distal palm
    ];

    let mut prev_ring = arm_loop.to_vec();
    let u_base = if is_left { 0.05_f32 } else { 0.52_f32 };
    let mut prev_uv: Vec<usize> = (0..16)
        .map(|k| {
            let u = u_base + 0.42 * (k as f32 / 16.0);
            cage.add_uv(to_f64_uv(AtlasLayout::BODY_ARMS_HANDS.map_uv(u, 0.96)))
        })
        .collect();

    let mut mid_palm_ring = Vec::new();
    let mut mid_palm_uv = Vec::new();
    let mut prox_palm_ring = Vec::new();
    let mut prox_palm_uv = Vec::new();

    // Rotate cross-section local radial axis perpendicular to the 18.5-deg arm axis
    let cos18 = 18.5_f64.to_radians().cos();
    let sin18 = 18.5_f64.to_radians().sin();

    for (si, &(cx, cy, cz, rx, rz)) in arm_stations.iter().enumerate() {
        let v_local = 0.92 - (si as f32) * 0.08;
        let mut ring = Vec::with_capacity(16);
        let mut uvs = Vec::with_capacity(16);

        for k in 0..16 {
            let ang = ((k as f64) - 2.5) * 2.0 * PI / 16.0;
            let rad_local = -sign * ang.cos() * rx;
            let dx = rad_local * cos18;
            let dy_tilt = sign * rad_local * sin18;
            let dz = -ang.sin() * rz;

            let (px, py, pz) = if si >= 7 {
                let (flat_x, flat_z) = palm_cross_section(k, rx, rz, sign);
                (cx + flat_x * cos18, cy + sign * flat_x * sin18, cz + flat_z)
            } else if si == 0 {
                let b = &cage.vertices[arm_loop[k]];
                (
                    b.x * 0.50 + (cx + dx) * 0.50 + sign * 0.010,
                    b.y * 0.45 + (cy + dy_tilt - 0.015 * ang.cos()) * 0.55,
                    b.z * 0.55 + (cz + dz) * 0.45,
                )
            } else {
                (cx + dx, cy + dy_tilt, cz + dz)
            };

            ring.push(cage.add_vertex([px, py, pz]));
            let u = u_base + 0.42 * (k as f32 / 16.0);
            uvs.push(cage.add_uv(to_f64_uv(AtlasLayout::BODY_ARMS_HANDS.map_uv(u, v_local))));
        }

        for k in 0..16 {
            if si == 7 && k == 15 {
                continue;
            }
            let kn = (k + 1) % 16;
            cage.add_quad(
                [prev_ring[k], prev_ring[kn], ring[kn], ring[k]],
                [prev_uv[k], prev_uv[kn], uvs[kn], uvs[k]],
            );
        }

        if si == 6 {
            prox_palm_ring = ring.clone();
            prox_palm_uv = uvs.clone();
        }
        if si == 7 {
            mid_palm_ring = ring.clone();
            mid_palm_uv = uvs.clone();
        }
        prev_ring = ring;
        prev_uv = uvs;
    }

    let thumb_base = [
        prox_palm_ring[15],
        prox_palm_ring[0],
        mid_palm_ring[0],
        mid_palm_ring[15],
    ];
    let thumb_base_uv = [
        prox_palm_uv[15],
        prox_palm_uv[0],
        mid_palm_uv[0],
        mid_palm_uv[15],
    ];
    extrude_finger(
        cage,
        &thumb_base,
        &thumb_base_uv,
        [sign * 0.326, 0.873, 0.041],
        [sign * 0.005, -0.052, 0.025],
        0.0085,
        u_base + 0.04,
        0.20,
    );

    let d_idx = [14, 13, 12, 11, 10, 9, 8, 7];
    let p_idx = [6, 5, 4, 3, 2, 1, 0, 15];
    let mut r = [0_usize; 16];
    let mut r_uv = [0_usize; 16];
    for i in 0..8 {
        r[i] = prev_ring[d_idx[i]];
        r_uv[i] = prev_uv[d_idx[i]];
        r[8 + i] = prev_ring[p_idx[i]];
        r_uv[8 + i] = prev_uv[p_idx[i]];
    }

    cage.add_quad([r[2], r[1], r[14], r[13]], [r_uv[2], r_uv[1], r_uv[14], r_uv[13]]);
    cage.add_quad([r[4], r[3], r[12], r[11]], [r_uv[4], r_uv[3], r_uv[12], r_uv[11]]);
    cage.add_quad([r[6], r[5], r[10], r[9]], [r_uv[6], r_uv[5], r_uv[10], r_uv[9]]);

    type FingerSpec = ([usize; 4], [f64; 3], [f64; 3], f64, f32);
    let finger_specs: [FingerSpec; 4] = [
        (
            [r[1], r[0], r[15], r[14]],
            [sign * 0.341, 0.819, 0.027],
            [sign * 0.011, -0.070, 0.004],
            0.0078,
            0.12,
        ),
        (
            [r[3], r[2], r[13], r[12]],
            [sign * 0.341, 0.819, 0.011],
            [sign * 0.010, -0.076, 0.000],
            0.0080,
            0.18,
        ),
        (
            [r[5], r[4], r[11], r[10]],
            [sign * 0.341, 0.819, -0.006],
            [sign * 0.009, -0.071, -0.002],
            0.0076,
            0.24,
        ),
        (
            [r[7], r[6], r[9], r[8]],
            [sign * 0.341, 0.819, -0.021],
            [sign * 0.007, -0.056, -0.004],
            0.0064,
            0.30,
        ),
    ];
    let finger_uvs_base: [[usize; 4]; 4] = [
        [r_uv[1], r_uv[0], r_uv[15], r_uv[14]],
        [r_uv[3], r_uv[2], r_uv[13], r_uv[12]],
        [r_uv[5], r_uv[4], r_uv[11], r_uv[10]],
        [r_uv[7], r_uv[6], r_uv[9], r_uv[8]],
    ];

    for (fi, &(base, origin, dir, rad, u_off)) in finger_specs.iter().enumerate() {
        extrude_finger(
            cage,
            &base,
            &finger_uvs_base[fi],
            origin,
            dir,
            rad,
            u_base + u_off,
            0.16,
        );
    }
}

fn palm_cross_section(k: usize, rx: f64, rz: f64, sign: f64) -> (f64, f64) {
    match k {
        14 => (sign * rx * 0.65, rz),
        13 => (sign * rx, rz * 0.75),
        12 => (sign * rx, rz * 0.45),
        11 => (sign * rx, rz * 0.15),
        10 => (sign * rx, -rz * 0.15),
        9 => (sign * rx, -rz * 0.45),
        8 => (sign * rx, -rz * 0.75),
        7 => (sign * rx * 0.65, -rz),
        15 => (-sign * rx * 0.65, rz),
        0 => (-sign * rx, rz * 0.75),
        1 => (-sign * rx, rz * 0.45),
        2 => (-sign * rx, rz * 0.15),
        3 => (-sign * rx, -rz * 0.15),
        4 => (-sign * rx, -rz * 0.45),
        5 => (-sign * rx, -rz * 0.75),
        6 => (-sign * rx * 0.65, -rz),
        _ => (0.0, 0.0),
    }
}

#[allow(clippy::too_many_arguments)]
fn extrude_finger(
    cage: &mut CageBuilder,
    base: &[usize; 4],
    base_uv: &[usize; 4],
    origin: [f64; 3],
    delta: [f64; 3],
    radius: f64,
    u_center: f32,
    v_start: f32,
) {
    let mut prev = *base;
    let mut prev_uv = *base_uv;

    let fracs = [0.34_f64, 0.66, 0.90, 1.0];
    let scales = [0.96_f64, 0.91, 0.81, 0.50];

    for (si, (&t, &sc)) in fracs.iter().zip(scales.iter()).enumerate() {
        let curl = t * t * 0.014;
        let knuckle_swell = if si == 0 || si == 1 { 1.05 } else { 1.0 };
        let cx = origin[0] + delta[0] * t - origin[0].signum() * curl;
        let cy = origin[1] + delta[1] * t;
        let cz = origin[2] + delta[2] * t;
        let r = radius * sc * knuckle_swell;

        let mut ring = [0_usize; 4];
        let mut ring_uv = [0_usize; 4];
        let base_c = {
            let mut s = [0.0; 3];
            for &vi in base {
                let p = cage.vertices[vi];
                s[0] += p.x * 0.25;
                s[1] += p.y * 0.25;
                s[2] += p.z * 0.25;
            }
            s
        };
        for j in 0..4 {
            let bv = cage.vertices[base[j]];
            let vx = bv.x - base_c[0];
            let vz = bv.z - base_c[2];
            let vl = (vx * vx + vz * vz).sqrt().max(1e-6);
            ring[j] = cage.add_vertex([
                cx + (vx / vl) * r * 1.15,
                cy,
                cz + (vz / vl) * r * 1.15,
            ]);
            let v_uv = (v_start - (si as f32 + 1.0) * 0.03).max(0.02);
            ring_uv[j] = cage.add_uv(to_f64_uv(
                AtlasLayout::BODY_ARMS_HANDS.map_uv(u_center + (j as f32 - 1.5) * 0.01, v_uv),
            ));
        }

        for j in 0..4 {
            let jn = (j + 1) % 4;
            cage.add_quad(
                [prev[j], prev[jn], ring[jn], ring[j]],
                [prev_uv[j], prev_uv[jn], ring_uv[jn], ring_uv[j]],
            );
        }
        prev = ring;
        prev_uv = ring_uv;
    }

    cage.add_quad(
        [prev[0], prev[1], prev[2], prev[3]],
        [prev_uv[0], prev_uv[1], prev_uv[2], prev_uv[3]],
    );
}

fn compute_body_pin_weight(p: [f32; 3]) -> f32 {
    if p[2] > 0.09 && p[1] > 1.10 && p[1] < 1.33 && p[0].abs() < 0.165 {
        let proj = ((p[2] - 0.09) / 0.145).clamp(0.0, 1.0);
        return (1.0 - proj * 0.62).clamp(0.38, 1.0);
    }
    if p[2] < -0.08 && p[1] > 0.80 && p[1] < 0.98 && p[0].abs() < 0.175 {
        let proj = ((-p[2] - 0.08) / 0.075).clamp(0.0, 1.0);
        return (1.0 - proj * 0.55).clamp(0.45, 1.0);
    }
    1.0
}

fn add_soft_tissue_tets(sub: &mut SubMesh, rig: &AnatomicalRig) {
    let b = rig.ids;
    let anchors: [([f32; 3], u16); 4] = [
        ([0.085, 1.205, 0.055], b.chest as u16),
        ([-0.085, 1.205, 0.055], b.chest as u16),
        ([0.088, 0.895, -0.025], b.pelvis as u16),
        ([-0.088, 0.895, -0.025], b.pelvis as u16),
    ];
    let mut anchor_idx = [0_u32; 4];
    for (ai, &(pos, bone)) in anchors.iter().enumerate() {
        let vi = sub.positions.len() as u32;
        sub.positions.push(pos);
        sub.normals.push([0.0, 0.0, 1.0]);
        sub.uvs.push([0.26, 0.26]);
        sub.tangents.push([1.0, 0.0, 0.0, 1.0]);
        sub.skin_indices.push([bone, 0, 0, 0]);
        sub.skin_weights.push([1.0, 0.0, 0.0, 0.0]);
        sub.pin_weights.push(1.0);
        anchor_idx[ai] = vi;
    }

    let mut tets = Vec::new();
    for &[i0, i1, i2] in &sub.indices {
        let p0 = sub.positions[i0 as usize];
        let p1 = sub.positions[i1 as usize];
        let p2 = sub.positions[i2 as usize];
        let cx = (p0[0] + p1[0] + p2[0]) / 3.0;
        let cy = (p0[1] + p1[1] + p2[1]) / 3.0;
        let cz = (p0[2] + p1[2] + p2[2]) / 3.0;

        let anchor = if cz > 0.115 && cy > 1.10 && cy < 1.33 {
            if cx >= 0.0 {
                Some(anchor_idx[0])
            } else {
                Some(anchor_idx[1])
            }
        } else if cz < -0.095 && cy > 0.82 && cy < 0.98 {
            if cx >= 0.0 {
                Some(anchor_idx[2])
            } else {
                Some(anchor_idx[3])
            }
        } else {
            None
        };

        if let Some(anc) = anchor {
            let pa = sub.positions[anc as usize];
            let vol6 = signed_tet_vol6(p0, p1, p2, pa);
            if vol6.abs() > 1e-10 {
                if vol6 > 0.0 {
                    tets.push([i0, i1, i2, anc]);
                } else {
                    tets.push([i0, i2, i1, anc]);
                }
            }
        }
    }
    sub.tet_elements = tets;
}

fn signed_tet_vol6(a: [f32; 3], b: [f32; 3], c: [f32; 3], d: [f32; 3]) -> f32 {
    let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let ad = [d[0] - a[0], d[1] - a[1], d[2] - a[2]];
    let cr = [
        ab[1] * ac[2] - ab[2] * ac[1],
        ab[2] * ac[0] - ab[0] * ac[2],
        ab[0] * ac[1] - ab[1] * ac[0],
    ];
    cr[0] * ad[0] + cr[1] * ad[1] + cr[2] * ad[2]
}
