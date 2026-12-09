//! Blonde wavy hair groom generator (`HairStrandSet`): center-slightly-left part,
//! smooth face-framing temple tendrils, 3-strand half-up occipital crown braid (`braid_group = Some(1)`),
//! layered S-wave cascade locks, and soft flyaway wisps with warm cream-blonde melanin.

use std::f64::consts::PI;

use scene::character::{HairStrand, HairStrandSet};

struct Rng64(u64);

impl Rng64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_f64(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64) / ((1_u64 << 53) as f64)
    }

    fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.next_f64()
    }
}

/// Generates a deterministic warm cream-blonde wavy hair groom with `total_strands` strands.
pub fn build_hair_groom(total_strands: usize, material_id: u32) -> HairStrandSet {
    let total = total_strands.max(120);
    let mut rng = Rng64(0x5EED_B10D_E001_CAFE);

    let n_braid = (total * 10 / 100).max(36);
    let n_tendrils = (total * 12 / 100).max(24);
    let n_crown_pull = (total * 24 / 100).max(30);
    let n_flyaways = (total * 5 / 100).max(12);
    let n_cascade = total.saturating_sub(n_braid + n_tendrils + n_crown_pull + n_flyaways);

    let mut strands = Vec::with_capacity(total);

    // 1. Face-framing temple tendrils draping cleanly OUTSIDE |x| >= 0.058 m below y = 1.64 (never blocking eyes/nose/lips)
    let tendril_clumps = 8_usize;
    for i in 0..n_tendrils {
        let side = if i % 2 == 0 { 1.0_f64 } else { -1.0_f64 };
        let clump_id = (i / 2) % tendril_clumps;
        let cf = (clump_id as f64) / ((tendril_clumps - 1).max(1) as f64);

        let x0 = side * (0.012 + 0.032 * cf) + rng.range(-0.002, 0.002);
        let y0 = 1.694 - 0.018 * cf + rng.range(-0.002, 0.002);
        let z0 = 0.058 - 0.038 * cf + rng.range(-0.002, 0.002);

        let len_drop = 0.25 + 0.07 * cf + rng.range(-0.012, 0.012);
        let n_pts = 14_usize;
        let wave_phase = cf * 2.8 + side * 0.6;
        let mut points = Vec::with_capacity(n_pts);
        let mut radii = Vec::with_capacity(n_pts);
        let mut uvs = Vec::with_capacity(n_pts);
        let mut pins = Vec::with_capacity(n_pts);

        for k in 0..n_pts {
            let t = (k as f64) / ((n_pts - 1) as f64);
            // Rapid temple sweep out past |x| >= 0.060 ABOVE eye level (by t=0.22 -> y~1.64)
            let arch_t = (t / 0.26).min(1.0);
            let s_arch = arch_t * arch_t * (3.0 - 2.0 * arch_t);
            let arch_x = side * (0.052 + 0.018 * (1.0 - cf)) * s_arch;
            let wave_x = (t * 2.4 * PI + wave_phase).sin() * 0.004 * t;
            let wave_z = (t * 2.4 * PI + wave_phase).cos() * 0.004 * t;

            let mut px = x0 + arch_x + wave_x + rng.range(-0.0005, 0.0005) * t;
            let py = y0 - len_drop * t.powf(1.02);
            let pz = z0 - 0.036 * t + wave_z + rng.range(-0.0005, 0.0005) * t;
            if py < 1.645 && px.abs() < 0.058 {
                px = side * 0.058;
            }

            let mut safe = push_outside_head_neck([px, py, pz], 0.0050);
            if safe[1] < 1.645 && safe[0].abs() < 0.058 {
                safe[0] = side * 0.058;
            }
            points.push([safe[0] as f32, safe[1] as f32, safe[2] as f32]);
            radii.push((0.00050 * (1.0 - 0.40 * t)) as f32);
            uvs.push([((i % 16) as f32) / 16.0, t as f32]);
            pins.push(if k == 0 {
                1.0
            } else if k <= 3 {
                0.92 - 0.14 * (k as f32)
            } else {
                (0.45 * (1.0 - t)) as f32
            });
        }

        strands.push(HairStrand {
            points,
            radii,
            uvs,
            pin_weights: pins,
            braid_group: None,
            melanin: rng.range(0.040, 0.072) as f32,
            pheomelanin: rng.range(0.140, 0.210) as f32,
            roughness: rng.range(0.28, 0.35) as f32,
            material_id,
        });
    }

    // 2. Full crown pulled-back strands (covering top & parietal sides tightly within 3-8 mm of skull)
    for i in 0..n_crown_pull {
        let side = if i % 2 == 0 { 1.0_f64 } else { -1.0_f64 };
        let s = (i as f64) / ((n_crown_pull - 1).max(1) as f64);
        let z0 = 0.054 - 0.095 * s + rng.range(-0.003, 0.003);
        let lat = ((i / 2) % 5) as f64 / 4.0;
        let x0 = side * (0.003 + 0.054 * lat + rng.range(-0.003, 0.003));
        let y0 = 1.702 - 0.036 * lat * lat + 0.008 * (1.0 - (s - 0.45).abs() * 1.4).max(0.0);

        let x_end = side * rng.range(0.0, 0.052);
        let y_end = 1.620 + rng.range(-0.003, 0.003);
        let z_end = -0.096 + (x_end.abs() * 0.30);

        let n_pts = 10_usize;
        let mut points = Vec::with_capacity(n_pts);
        let mut radii = Vec::with_capacity(n_pts);
        let mut uvs = Vec::with_capacity(n_pts);
        let mut pins = Vec::with_capacity(n_pts);

        for k in 0..n_pts {
            let t = (k as f64) / ((n_pts - 1) as f64);
            let mut px = x0 * (1.0 - t) + x_end * t + side * (t * PI).sin() * 0.012 * (1.0 - s * 0.5);
            let py = y0 * (1.0 - t) + y_end * t + (t * PI).sin() * 0.005;
            let pz = z0 * (1.0 - t) + z_end * t - (t * PI).sin() * 0.006;
            if py < 1.645 && pz > 0.015 && px.abs() < 0.058 {
                px = side * 0.058;
            }
            let safe = push_outside_head_neck([px, py, pz], 0.0045);
            points.push([safe[0] as f32, safe[1] as f32, safe[2] as f32]);
            radii.push(0.00050);
            uvs.push([0.5, t as f32]);
            pins.push((0.98 - 0.10 * t) as f32);
        }

        strands.push(HairStrand {
            points,
            radii,
            uvs,
            pin_weights: pins,
            braid_group: Some(1),
            melanin: rng.range(0.044, 0.078) as f32,
            pheomelanin: rng.range(0.145, 0.218) as f32,
            roughness: rng.range(0.30, 0.36) as f32,
            material_id,
        });
    }

    // 3. Occipital 3-strand half-up crown braid hugging skull within 3-8 mm (zero ear wings)
    let half_braid = n_braid / 2;
    for side_idx in 0..2 {
        let side = if side_idx == 0 { 1.0_f64 } else { -1.0_f64 };
        let count = if side_idx == 0 { half_braid } else { n_braid - half_braid };
        for i in 0..count {
            let plait_strand = i % 3;
            let phase0 = (plait_strand as f64) * 2.0 * PI / 3.0;
            let sub_off_a = rng.range(-0.0014, 0.0014);
            let sub_off_b = rng.range(-0.0014, 0.0014);

            let n_pts = 22_usize;
            let mut points = Vec::with_capacity(n_pts);
            let mut radii = Vec::with_capacity(n_pts);
            let mut uvs = Vec::with_capacity(n_pts);
            let mut pins = Vec::with_capacity(n_pts);

            for k in 0..n_pts {
                let t = (k as f64) / ((n_pts - 1) as f64);
                let theta = side * (1.44 + (PI - 1.44 + 0.08) * t);
                let r_head_x = 0.074;
                let r_head_z = 0.094;
                let cx = theta.sin() * r_head_x;
                let cz = theta.cos() * r_head_z;
                let cy = 1.622 - 0.010 * t + 0.004 * (t * PI).sin();

                let weave_freq = 4.5 * 2.0 * PI;
                let w_rad = (weave_freq * t + phase0).cos() * 0.0030;
                let w_vert = (2.0 * (weave_freq * t + phase0)).sin() * 0.0024
                    + (weave_freq * t + phase0).sin() * 0.0042;

                let nx = theta.sin();
                let nz = theta.cos();
                let px = cx + nx * (0.0045 + w_rad + sub_off_a);
                let py = cy + w_vert + sub_off_b;
                let pz = cz + nz * (0.0045 + w_rad + sub_off_a);

                let safe = push_outside_head_neck([px, py, pz], 0.0040);
                points.push([safe[0] as f32, safe[1] as f32, safe[2] as f32]);
                radii.push(0.00050);
                uvs.push([(plait_strand as f32) / 3.0, t as f32]);
                pins.push(1.0);
            }

            strands.push(HairStrand {
                points,
                radii,
                uvs,
                pin_weights: pins,
                braid_group: Some(1),
                melanin: rng.range(0.045, 0.078) as f32,
                pheomelanin: rng.range(0.148, 0.220) as f32,
                roughness: rng.range(0.30, 0.36) as f32,
                material_id,
            });
        }
    }

    // 4. Layered S-wave cascade locks strictly behind ears (theta >= 2.02 rad) down to mid-scapula
    let num_clumps = 64_usize;
    let mut clump_params = Vec::with_capacity(num_clumps);
    for c in 0..num_clumps {
        let frac = (c as f64) / ((num_clumps - 1).max(1) as f64);
        // Stay strictly behind ear/shoulder colliders (theta >= 2.06 rad) so soft_body_sim never spikes laterally
        let theta = (2.06 + frac * (2.0 * PI - 4.12)) % (2.0 * PI);
        let layer = (c % 3) as f64;
        let wave_phase = rng.range(0.0, 2.0 * PI);
        let wave_amp = rng.range(0.0110, 0.0185);
        let wave_freq = rng.range(3.0, 4.2) * PI;
        let len = rng.range(0.31, 0.38) - layer * 0.014;
        clump_params.push((theta, layer, wave_phase, wave_amp, wave_freq, len));
    }

    for i in 0..n_cascade {
        let &(theta0, layer, wave_phase, wave_amp, wave_freq, len) = &clump_params[i % num_clumps];
        let theta = theta0 + rng.range(-0.04, 0.04);
        let y0 = 1.614 - layer * 0.013 + rng.range(-0.004, 0.004);
        let r_x = 0.075 + layer * 0.003;
        let r_z = 0.095 + layer * 0.003;
        let x0 = theta.sin() * r_x;
        let z0 = theta.cos() * r_z;

        let n_pts = 20_usize;
        let mut points = Vec::with_capacity(n_pts);
        let mut radii = Vec::with_capacity(n_pts);
        let mut uvs = Vec::with_capacity(n_pts);
        let mut pins = Vec::with_capacity(n_pts);

        for k in 0..n_pts {
            let t = (k as f64) / ((n_pts - 1) as f64);
            let env = (t * 1.15).min(1.0);
            let sx = (wave_freq * t + wave_phase).sin() * wave_amp * env;
            let sz = (wave_freq * t + wave_phase + 0.9).cos() * (wave_amp * 0.55) * env;
            let flare = 1.0 + 0.16 * t.powf(0.85) + layer * 0.04 * t;

            let px = x0 * flare + sx + rng.range(-0.0012, 0.0012) * t;
            let py = y0 - len * t;
            let pz = z0 * (1.0 + 0.14 * t + layer * 0.04 * t) + sz + rng.range(-0.0012, 0.0012) * t;

            let safe = push_outside_head_neck([px, py, pz], 0.0062);
            points.push([safe[0] as f32, safe[1] as f32, safe[2] as f32]);
            radii.push((0.00055 * (1.0 - 0.42 * t)) as f32);
            uvs.push([((i % 32) as f32) / 32.0, t as f32]);
            pins.push(if k == 0 {
                1.0
            } else {
                // Smooth root-to-mid curl retention so wavy strands keep S-waves under gravity while tips drape freely
                ((1.0 - t).powf(2.2) * 0.85) as f32
            });
        }

        strands.push(HairStrand {
            points,
            radii,
            uvs,
            pin_weights: pins,
            braid_group: None,
            melanin: rng.range(0.045, 0.070) as f32,
            pheomelanin: rng.range(0.135, 0.175) as f32,
            roughness: rng.range(0.32, 0.40) as f32,
            material_id,
        });
    }

    // 5. Fine wispy flyaways draping smoothly down rear silhouette (strictly behind ears, zero lateral ear spikes)
    for i in 0..n_flyaways {
        let theta = rng.range(2.12, 2.0 * PI - 2.12);
        let y0 = rng.range(1.59, 1.68);
        let x0 = theta.sin() * 0.076;
        let z0 = theta.cos() * 0.096;
        let len = rng.range(0.15, 0.27);
        let n_pts = 10_usize;
        let phase = rng.range(0.0, 2.0 * PI);

        let mut points = Vec::with_capacity(n_pts);
        let mut radii = Vec::with_capacity(n_pts);
        let mut uvs = Vec::with_capacity(n_pts);
        let mut pins = Vec::with_capacity(n_pts);

        for k in 0..n_pts {
            let t = (k as f64) / ((n_pts - 1) as f64);
            let px = x0 * (1.0 + 0.12 * t) + (t * 2.8 * PI + phase).sin() * 0.005 * t;
            let py = y0 - len * t;
            let pz = z0 * (1.0 + 0.14 * t) + (t * 2.6 * PI + phase).cos() * 0.005 * t;
            let safe = push_outside_head_neck([px, py, pz], 0.0058);
            points.push([safe[0] as f32, safe[1] as f32, safe[2] as f32]);
            radii.push((0.00030 * (1.0 - 0.4 * t)) as f32);
            uvs.push([((i % 8) as f32) / 8.0, t as f32]);
            pins.push(if k == 0 { 1.0 } else if k == 1 { 0.65 } else { 0.0 });
        }

        strands.push(HairStrand {
            points,
            radii,
            uvs,
            pin_weights: pins,
            braid_group: None,
            melanin: rng.range(0.040, 0.070) as f32,
            pheomelanin: rng.range(0.140, 0.205) as f32,
            roughness: rng.range(0.26, 0.34) as f32,
            material_id,
        });
    }

    HairStrandSet { strands }
}

fn push_outside_head_neck(p: [f64; 3], margin: f64) -> [f64; 3] {
    let mut out = p;
    // Match head ellipsoid (center [0, 1.610, 0.008], radii [0.068, 0.098, 0.084]) + margin
    let hc = [0.0, 1.610, 0.008];
    let hr = [0.072 + margin, 0.104 + margin, 0.090 + margin];
    let dx = (out[0] - hc[0]) / hr[0];
    let dy = (out[1] - hc[1]) / hr[1];
    let dz = (out[2] - hc[2]) / hr[2];
    let d2 = dx * dx + dy * dy + dz * dz;
    if d2 < 1.0 && d2 > 1e-12 {
        let s = 1.0 / d2.sqrt();
        out[0] = hc[0] + dx * s * hr[0];
        out[1] = hc[1] + dy * s * hr[1];
        out[2] = hc[2] + dz * s * hr[2];
    }

    if out[1] < 1.52 && out[1] > 1.41 {
        let t = ((1.52 - out[1]) / 0.11).clamp(0.0, 1.0);
        let rx = 0.046 + 0.110 * t + margin;
        let rz = 0.049 + 0.055 * t + margin;
        let r2 = (out[0] / rx).powi(2) + (out[2] / rz).powi(2);
        if r2 < 1.0 && r2 > 1e-12 {
            let s = 1.0 / r2.sqrt();
            out[0] *= s;
            out[2] *= s;
        }
    } else if out[1] <= 1.41 {
        let rx = 0.168 + margin;
        let rz = 0.104 + margin;
        let r2 = (out[0] / rx).powi(2) + (out[2] / rz).powi(2);
        if r2 < 1.0 && r2 > 1e-12 {
            let s = 1.0 / r2.sqrt();
            out[0] *= s;
            out[2] *= s;
        }
    }

    out
}
