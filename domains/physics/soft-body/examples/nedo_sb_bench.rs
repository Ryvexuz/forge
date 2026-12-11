use std::collections::BTreeMap;
use std::time::Instant;

use gpu::NedoComputeTier;
use numerics::nedo::compute_free_rms;
use soft_body::{
    ClothMatParams, NedoExecMode, NedoSoftBodyBackend, NedoSoftBodyConfig, NedoSoftBodyProblem,
};

struct BenchRow {
    workload: String,
    ratio: u32,
    solver: String,
    ms_per_step: f64,
    e_init: f64,
    e_final: f64,
    grad_init: f32,
    grad_final: f32,
    mem_mb: f64,
}

fn build_unique_edges(prob: &NedoSoftBodyProblem) -> Vec<(usize, usize, f32)> {
    let mut map = BTreeMap::new();
    for &[a, b, c] in &prob.tris {
        for (u, v) in [(a, b), (b, c), (c, a)] {
            let key = if u < v { (u as usize, v as usize) } else { (v as usize, u as usize) };
            map.entry(key).or_insert_with(|| {
                let pa = prob.rest_pos[key.0];
                let pb = prob.rest_pos[key.1];
                let dx = pb[0] - pa[0];
                let dy = pb[1] - pa[1];
                let dz = pb[2] - pa[2];
                (dx * dx + dy * dy + dz * dz).sqrt()
            });
        }
    }
    map.into_iter().map(|((a, b), l)| (a, b, l)).collect()
}

fn run_cpu_xpbd(
    prob: &NedoSoftBodyProblem,
    cfg: &NedoSoftBodyConfig,
    stiffness_ratio: u32,
    frames: usize,
) -> (f64, f64, f64, f32, f32) {
    let eval_ref = NedoSoftBodyBackend::new(prob.clone(), cfg.clone(), NedoExecMode::Cpu).unwrap();
    let n = prob.n_verts();
    let edges = build_unique_edges(prob);
    let dt_sub = cfg.dt / cfg.substeps as f32;
    let inv_dt2 = 1.0 / (dt_sub * dt_sub);
    let compliance = 1.0 / ((prob.tri_mat[0].k_warp * 0.002).max(1.0) * (dt_sub * dt_sub));

    let mut pos = prob.rest_pos.clone();
    let mut vel = vec![[0.0_f32; 3]; n];
    let mut prev = pos.clone();
    let mut x_pred = pos.clone();
    let mut grad = vec![[0.0_f32; 3]; n];
    let mut hess = vec![0.0_f32; n];

    let mut e_init = 0.0;
    let mut g_init = 0.0;
    let mut t_total = 0.0;
    let mut e_final = 0.0;
    let mut g_final = 0.0;
    let _ = stiffness_ratio;

    for f in 0..frames {
        for i in 0..n {
            if prob.inv_mass[i] > 0.0 {
                x_pred[i] = [
                    pos[i][0] + vel[i][0] * dt_sub + cfg.gravity[0] * dt_sub * dt_sub,
                    pos[i][1] + vel[i][1] * dt_sub + cfg.gravity[1] * dt_sub * dt_sub,
                    pos[i][2] + vel[i][2] * dt_sub + cfg.gravity[2] * dt_sub * dt_sub,
                ];
            } else {
                x_pred[i] = pos[i];
            }
        }
        if f == 0 {
            e_init = eval_ref.eval_energy_grad_hess(&x_pred, &x_pred, inv_dt2, &mut grad, &mut hess);
            g_init = compute_free_rms(&grad, &prob.inv_mass.iter().map(|&im| im <= 0.0).collect::<Vec<_>>());
        }
        let t0 = Instant::now();
        for _sub in 0..cfg.substeps {
            prev.copy_from_slice(&pos);
            for i in 0..n {
                if prob.inv_mass[i] > 0.0 {
                    pos[i] = [
                        pos[i][0] + vel[i][0] * dt_sub + cfg.gravity[0] * dt_sub * dt_sub,
                        pos[i][1] + vel[i][1] * dt_sub + cfg.gravity[1] * dt_sub * dt_sub,
                        pos[i][2] + vel[i][2] * dt_sub + cfg.gravity[2] * dt_sub * dt_sub,
                    ];
                }
            }
            for _it in 0..cfg.iters_per_substep {
                for &(a, b, rest_len) in &edges {
                    let wa = prob.inv_mass[a];
                    let wb = prob.inv_mass[b];
                    let wsum = wa + wb + compliance;
                    if wsum <= 1.0e-12 {
                        continue;
                    }
                    let dx = pos[b][0] - pos[a][0];
                    let dy = pos[b][1] - pos[a][1];
                    let dz = pos[b][2] - pos[a][2];
                    let len = (dx * dx + dy * dy + dz * dz).sqrt();
                    if len <= 1.0e-8 {
                        continue;
                    }
                    let c = len - rest_len;
                    let scale = c / (len * wsum);
                    if wa > 0.0 {
                        pos[a][0] += wa * scale * dx;
                        pos[a][1] += wa * scale * dy;
                        pos[a][2] += wa * scale * dz;
                    }
                    if wb > 0.0 {
                        pos[b][0] -= wb * scale * dx;
                        pos[b][1] -= wb * scale * dy;
                        pos[b][2] -= wb * scale * dz;
                    }
                }
                if let Some(gy) = cfg.ground_y {
                    for p in &mut pos {
                        if p[1] < gy {
                            p[1] = gy;
                        }
                    }
                }
            }
            for i in 0..n {
                if prob.inv_mass[i] > 0.0 {
                    vel[i] = [
                        cfg.damping * (pos[i][0] - prev[i][0]) / dt_sub,
                        cfg.damping * (pos[i][1] - prev[i][1]) / dt_sub,
                        cfg.damping * (pos[i][2] - prev[i][2]) / dt_sub,
                    ];
                }
            }
        }
        t_total += t0.elapsed().as_secs_f64();
        if f + 1 == frames {
            e_final = eval_ref.eval_energy_grad_hess(&pos, &x_pred, inv_dt2, &mut grad, &mut hess);
            g_final = compute_free_rms(&grad, &prob.inv_mass.iter().map(|&im| im <= 0.0).collect::<Vec<_>>());
        }
    }
    ((t_total / frames as f64) * 1.0e3, e_init, e_final, g_init, g_final)
}

fn estimate_mem_mb(prob: &NedoSoftBodyProblem, solver: &str) -> f64 {
    let n = prob.n_verts();
    let e_tri = prob.tris.len();
    let base_bytes = n * (4 * 16) + e_tri * 48;
    let extra = match solver {
        "CPU-XPBD" => e_tri * 24,
        "CPU-NeDO" => n * (6 * 16) + 500_000,
        "GPU-NeDO-F32" => n * (6 * 16 + 6 * 16 + 96 * 3 * 4) + e_tri * 64 + 500_000,
        "GPU-NeDO-F16" => n * (6 * 16 + 6 * 16 + 96 * 2 * 2) + e_tri * 64 + 300_000,
        _ => 0,
    };
    (base_bytes + extra) as f64 / (1024.0 * 1024.0)
}

fn main() {
    let workloads = [(32usize, 32usize, "1K"), (100, 100, "10K"), (212, 213, "45K")];
    let ratios = [1u32, 100u32];
    let mut rows: Vec<BenchRow> = Vec::new();

    for &(nx, ny, label) in &workloads {
        for &ratio in &ratios {
            let mut prob = NedoSoftBodyProblem::cloth_grid(
                nx,
                ny,
                1.0,
                1.0,
                0.5,
                0.5,
                ClothMatParams::default(),
                0.02,
                true,
            );
            prob.scale_stiffness(ratio as f32);
            let cfg = NedoSoftBodyConfig {
                substeps: 2,
                iters_per_substep: 15,
                ground_y: Some(0.0),
                ..Default::default()
            };
            let frames = if nx * ny > 20_000 { 2 } else { 4 };

            let (ms_xpbd, ei, ef, gi, gf) = run_cpu_xpbd(&prob, &cfg, ratio, frames);
            rows.push(BenchRow {
                workload: format!("{label}({})", prob.n_verts()),
                ratio,
                solver: "CPU-XPBD".to_string(),
                ms_per_step: ms_xpbd,
                e_init: ei,
                e_final: ef,
                grad_init: gi,
                grad_final: gf,
                mem_mb: estimate_mem_mb(&prob, "CPU-XPBD"),
            });

            // Skip slow 45K CPU-NeDO multi-frame loop? No, run 1-2 frames honestly if fast enough,
            // or 2 frames at 45K so every cell has a measured number!
            let cpu_frames = if prob.n_verts() > 20_000 { 1 } else { frames };
            let mut cpu_sb = NedoSoftBodyBackend::new(prob.clone(), cfg.clone(), NedoExecMode::Cpu).unwrap();
            let mut sum_ms = 0.0;
            let (mut ei_c, mut ef_c, mut gi_c, mut gf_c) = (0.0, 0.0, 0.0, 0.0);
            for f in 0..cpu_frames {
                let r = cpu_sb.step_frame().unwrap();
                if f == 0 {
                    ei_c = r.initial_energy;
                    gi_c = r.initial_grad_rms;
                }
                ef_c = r.final_energy;
                gf_c = r.final_grad_rms;
                sum_ms += r.elapsed_secs * 1.0e3;
            }
            rows.push(BenchRow {
                workload: format!("{label}({})", prob.n_verts()),
                ratio,
                solver: "CPU-NeDO".to_string(),
                ms_per_step: sum_ms / cpu_frames as f64,
                e_init: ei_c,
                e_final: ef_c,
                grad_init: gi_c,
                grad_final: gf_c,
                mem_mb: estimate_mem_mb(&prob, "CPU-NeDO"),
            });

            for (tier, s_name) in [
                (NedoComputeTier::PortableF32, "GPU-NeDO-F32"),
                (NedoComputeTier::F16Subgroup, "GPU-NeDO-F16"),
            ] {
                if let Ok(mut g_sb) =
                    NedoSoftBodyBackend::new(prob.clone(), cfg.clone(), NedoExecMode::Gpu(tier))
                {
                    let warm = g_sb.step_frame().unwrap();
                    let mut t_sum = 0.0;
                    let mut last_r = warm.clone();
                    for _ in 0..frames {
                        last_r = g_sb.step_frame().unwrap();
                        t_sum += last_r.elapsed_secs * 1.0e3;
                    }
                    rows.push(BenchRow {
                        workload: format!("{label}({})", prob.n_verts()),
                        ratio,
                        solver: s_name.to_string(),
                        ms_per_step: t_sum / frames as f64,
                        e_init: warm.initial_energy,
                        e_final: last_r.final_energy,
                        grad_init: warm.initial_grad_rms,
                        grad_final: last_r.final_grad_rms,
                        mem_mb: estimate_mem_mb(&prob, s_name),
                    });
                }
            }
        }
    }

    println!(
        "{:<12} {:>5} {:<14} {:>10} {:>11} {:>11} {:>11} {:>11} {:>10}",
        "Workload", "Ratio", "Solver", "ms/step", "E_init", "E_final", "g_init", "g_final", "EstMem(MB)"
    );
    for r in &rows {
        println!(
            "{:<12} {:>4}:1 {:<14} {:>10.3} {:>11.3e} {:>11.3e} {:>11.3e} {:>11.3e} {:>10.2}",
            r.workload,
            r.ratio,
            r.solver,
            r.ms_per_step,
            r.e_init,
            r.e_final,
            r.grad_init,
            r.grad_final,
            r.mem_mb
        );
    }
}
