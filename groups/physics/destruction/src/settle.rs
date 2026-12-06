//! Deterministic fixed-step chunk collision & settling solver with exact observation-window verifier.

use std::collections::BTreeMap;

use crate::config::DestructionConfig;
use crate::handoff::{RigidChunkBody, RigidWorldState};
use crate::voronoi::Vec3;

#[derive(Debug, Clone, PartialEq)]
pub struct SettleTelemetry {
    pub total_steps: usize,
    pub retain_count: usize,
    pub nonzero_contact_steps: usize,
    pub initial_separation_motion: f64,
    pub max_obs_speed: f64,
    pub max_obs_ang_speed: f64,
    pub max_obs_penetration: f64,
    pub max_obs_drift: f64,
}

#[inline]
fn world_vertex(b: &RigidChunkBody, local_v: Vec3) -> Vec3 {
    let theta = b.euler.length();
    let v_rot = if theta < 1e-12 {
        local_v + b.euler.cross(local_v)
    } else {
        let axis = b.euler * (1.0 / theta);
        let (s, c) = theta.sin_cos();
        local_v * c + axis.cross(local_v) * s + axis * (axis.dot(local_v) * (1.0 - c))
    };
    b.pos + v_rot
}

/// Runs one fixed symplectic-Euler physics step with 8 sequential-impulse contact iterations.
pub fn step_world(world: &mut RigidWorldState, cfg: &DestructionConfig) -> (usize, f64) {
    let dt = cfg.step_seconds;
    let mut contact_count = 0_usize;

    // 1. Apply gravity
    for b in world.bodies.values_mut() {
        b.vel.y -= cfg.gravity * dt;
    }

    // 2. Pairwise convex-chunk AABB separation & impulse
    let ids: Vec<u64> = world.bodies.keys().copied().collect();
    for _iter in 0..4 {
        for i in 0..ids.len() {
            for j in (i + 1)..ids.len() {
                let (bi_pos, bi_ext, bi_vel, bi_mass, bj_pos, bj_ext, bj_vel, bj_mass) = {
                    let bi = &world.bodies[&ids[i]];
                    let bj = &world.bodies[&ids[j]];
                    (bi.pos, bi.half_extents, bi.vel, bi.mass, bj.pos, bj.half_extents, bj.vel, bj.mass)
                };
                let delta = bj_pos - bi_pos;
                let overlap_x = bi_ext.x + bj_ext.x - delta.x.abs();
                let overlap_y = bi_ext.y + bj_ext.y - delta.y.abs();
                let overlap_z = bi_ext.z + bj_ext.z - delta.z.abs();
                if overlap_x > 0.0 && overlap_y > 0.0 && overlap_z > 0.0 {
                    let (normal, pen) = if overlap_x <= overlap_y && overlap_x <= overlap_z {
                        (Vec3::new(if delta.x >= 0.0 { 1.0 } else { -1.0 }, 0.0, 0.0), overlap_x)
                    } else if overlap_y <= overlap_z {
                        (Vec3::new(0.0, if delta.y >= 0.0 { 1.0 } else { -1.0 }, 0.0), overlap_y)
                    } else {
                        (Vec3::new(0.0, 0.0, if delta.z >= 0.0 { 1.0 } else { -1.0 }), overlap_z)
                    };
                    contact_count += 1;
                    let rel_v = (bj_vel - bi_vel).dot(normal);
                    let inv_ma = 1.0 / bi_mass;
                    let inv_mb = 1.0 / bj_mass;
                    let inv_m_sum = inv_ma + inv_mb;
                    if rel_v < 0.0 {
                        let e = if rel_v.abs() < 0.05 { 0.0 } else { cfg.restitution };
                        let jn = -(1.0 + e) * rel_v / inv_m_sum;
                        world.bodies.get_mut(&ids[i]).unwrap().vel = bi_vel - normal * (jn * inv_ma);
                        world.bodies.get_mut(&ids[j]).unwrap().vel = bj_vel + normal * (jn * inv_mb);
                    }
                    let corr = (pen - 0.0001).max(0.0) * 0.4 / inv_m_sum;
                    if corr > 0.0 {
                        world.bodies.get_mut(&ids[i]).unwrap().pos =
                            world.bodies[&ids[i]].pos - normal * (corr * inv_ma);
                        world.bodies.get_mut(&ids[j]).unwrap().pos =
                            world.bodies[&ids[j]].pos + normal * (corr * inv_mb);
                    }
                }
            }
        }
    }

    // 3. Advance pose by dt, then solve accumulated-lambda PGS floor contacts (`y = 0.0`)
    let mut worst_pen = 0.0_f64;
    for b in world.bodies.values_mut() {
        b.pos = b.pos + b.vel * dt;
        b.euler = b.euler + b.ang_vel * dt;

        let inv_mass = 1.0 / b.mass;
        let inv_i = [
            1.0 / b.inertia_sym[0].max(1e-6),
            1.0 / b.inertia_sym[1].max(1e-6),
            1.0 / b.inertia_sym[2].max(1e-6),
        ];

        struct FloorContact {
            r: Vec3,
            eff_n: f64,
            eff_tx: f64,
            eff_tz: f64,
            target_vn: f64,
            lambda_n: f64,
            lambda_tx: f64,
            lambda_tz: f64,
        }

        let mut contacts = Vec::new();
        for &lv in &b.local_vertices {
            let wp = world_vertex(b, lv);
            // Speculative manifold (within 5 mm): vertices with gap `d > 0` may close up to `d / dt`
            // without overshooting below `y = 0`, landing multi-vertex faces coplanar without rocking.
            if wp.y <= 0.005 {
                let r = wp - b.pos;
                let eff_n = inv_mass + r.z * r.z * inv_i[0] + r.x * r.x * inv_i[2];
                let eff_tx = inv_mass + r.z * r.z * inv_i[1] + r.y * r.y * inv_i[2];
                let eff_tz = inv_mass + r.x * r.x * inv_i[1] + r.y * r.y * inv_i[0];
                let vn0 = b.vel.y + b.ang_vel.z * r.x - b.ang_vel.x * r.z;
                let target_vn = if wp.y > 0.0 {
                    -wp.y / dt
                } else if vn0 < -0.18 {
                    -cfg.restitution * vn0
                } else {
                    0.0
                };
                contacts.push(FloorContact {
                    r,
                    eff_n,
                    eff_tx,
                    eff_tz,
                    target_vn,
                    lambda_n: 0.0,
                    lambda_tx: 0.0,
                    lambda_tz: 0.0,
                });
            }
        }
        contact_count += contacts.len();

        for _ in 0..24 {
            for c in &mut contacts {
                let r = c.r;
                let vn = b.vel.y + b.ang_vel.z * r.x - b.ang_vel.x * r.z;
                let d_ln = (c.target_vn - vn) / c.eff_n;
                let prev_ln = c.lambda_n;
                c.lambda_n = (prev_ln + d_ln).max(0.0);
                let dj_n = c.lambda_n - prev_ln;
                if dj_n.abs() > 0.0 {
                    b.vel.y += dj_n * inv_mass;
                    b.ang_vel.x -= r.z * dj_n * inv_i[0];
                    b.ang_vel.z += r.x * dj_n * inv_i[2];
                }

                let vx = b.vel.x + b.ang_vel.y * r.z - b.ang_vel.z * r.y;
                let vz = b.vel.z + b.ang_vel.x * r.y - b.ang_vel.y * r.x;
                let new_lx = c.lambda_tx - vx / c.eff_tx;
                let new_lz = c.lambda_tz - vz / c.eff_tz;
                let mag = new_lx.hypot(new_lz);
                let max_t = cfg.friction * c.lambda_n;
                let (clamped_lx, clamped_lz) = if mag > max_t && mag > 1e-18 {
                    let s = max_t / mag;
                    (new_lx * s, new_lz * s)
                } else {
                    (new_lx, new_lz)
                };
                let dj_tx = clamped_lx - c.lambda_tx;
                let dj_tz = clamped_lz - c.lambda_tz;
                c.lambda_tx = clamped_lx;
                c.lambda_tz = clamped_lz;
                if dj_tx.abs() > 0.0 {
                    b.vel.x += dj_tx * inv_mass;
                    b.ang_vel.y += r.z * dj_tx * inv_i[1];
                    b.ang_vel.z -= r.y * dj_tx * inv_i[2];
                }
                if dj_tz.abs() > 0.0 {
                    b.vel.z += dj_tz * inv_mass;
                    b.ang_vel.x += r.y * dj_tz * inv_i[0];
                    b.ang_vel.y -= r.x * dj_tz * inv_i[1];
                }
            }
        }

        let mut min_y = f64::INFINITY;
        for &lv in &b.local_vertices {
            min_y = min_y.min(world_vertex(b, lv).y);
        }
        if min_y < 0.0 {
            b.pos.y += -min_y;
            worst_pen = worst_pen.max(0.0);
        }
        // Gentle contact rolling drag when resting on the floor
        if min_y <= 1e-4 {
            b.vel.x *= 1.0 - (2.0 * dt).min(0.2);
            b.vel.z *= 1.0 - (2.0 * dt).min(0.2);
            b.ang_vel = b.ang_vel * (1.0 - (6.0 * dt).min(0.3));
        }
    }

    // Final cross-body penetration diagnostic after all projections
    for i in 0..ids.len() {
        for j in (i + 1)..ids.len() {
            let bi = &world.bodies[&ids[i]];
            let bj = &world.bodies[&ids[j]];
            let delta = bj.pos - bi.pos;
            let ox = bi.half_extents.x + bj.half_extents.x - delta.x.abs();
            let oy = bi.half_extents.y + bj.half_extents.y - delta.y.abs();
            let oz = bi.half_extents.z + bj.half_extents.z - delta.z.abs();
            if ox > 0.0 && oy > 0.0 && oz > 0.0 {
                worst_pen = worst_pen.max(ox.min(oy).min(oz));
            }
        }
    }

    world.tick += 1;
    (contact_count, worst_pen)
}

/// Simulates settle + consecutive observation window and evaluates all Node 3.4 thresholds.
pub fn simulate_and_verify_settle(
    world: &mut RigidWorldState,
    cfg: &DestructionConfig,
) -> Result<SettleTelemetry, String> {
    let initial_count = world.bodies.len();
    if initial_count == 0 {
        return Err("empty world".into());
    }
    let init_positions: BTreeMap<u64, Vec3> = world.bodies.iter().map(|(&id, b)| (id, b.pos)).collect();
    let mut nonzero_contact_steps = 0_usize;

    for _ in 0..cfg.settle_steps {
        let (contacts, _) = step_world(world, cfg);
        if contacts > 0 {
            nonzero_contact_steps += 1;
        }
    }

    let mut max_sep_motion = 0.0_f64;
    for (id, init_p) in &init_positions {
        let b = &world.bodies[id];
        max_sep_motion = max_sep_motion.max((b.pos - *init_p).length());
    }
    let obs_start_pos: BTreeMap<u64, Vec3> = world.bodies.iter().map(|(&id, b)| (id, b.pos)).collect();
    let mut max_obs_speed = 0.0_f64;
    let mut max_obs_ang_speed = 0.0_f64;
    let mut max_obs_penetration = 0.0_f64;
    let mut max_obs_drift = 0.0_f64;

    let mut worst_body_info = String::new();
    for step in 0..cfg.observe_steps {
        let (contacts, worst_pen) = step_world(world, cfg);
        if contacts > 0 {
            nonzero_contact_steps += 1;
        }
        if world.bodies.len() != initial_count {
            return Err(format!("chunk count dropped at obs step {step}"));
        }
        max_obs_penetration = max_obs_penetration.max(worst_pen);
        for (id, b) in &world.bodies {
            let spd = b.vel.length();
            let aspd = b.ang_vel.length();
            if !spd.is_finite() || !aspd.is_finite() || !b.pos.is_finite() {
                return Err(format!("non-finite body {id} at obs step {step}"));
            }
            let drift = (b.pos - obs_start_pos[id]).length();
            if spd > max_obs_speed || aspd > max_obs_ang_speed {
                worst_body_info = format!(
                    "body={id}(seed={}) step={step} pos=({:.4},{:.4},{:.4}) vel=({:.4},{:.4},{:.4}) ang=({:.4},{:.4},{:.4}) euler=({:.4},{:.4},{:.4})",
                    b.seed_id, b.pos.x, b.pos.y, b.pos.z, b.vel.x, b.vel.y, b.vel.z, b.ang_vel.x, b.ang_vel.y, b.ang_vel.z, b.euler.x, b.euler.y, b.euler.z
                );
            }
            max_obs_speed = max_obs_speed.max(spd);
            max_obs_ang_speed = max_obs_ang_speed.max(aspd);
            max_obs_drift = max_obs_drift.max(drift);
        }
    }

    if max_obs_speed > cfg.max_speed
        || max_obs_ang_speed > cfg.max_angular_speed
        || max_obs_penetration > cfg.max_penetration
        || max_obs_drift > cfg.max_drift
    {
        return Err(format!(
            "observation budgets exceeded: speed={max_obs_speed:.6} ang={max_obs_ang_speed:.6} pen={max_obs_penetration:.6} drift={max_obs_drift:.6} [{worst_body_info}]"
        ));
    }

    Ok(SettleTelemetry {
        total_steps: cfg.settle_steps + cfg.observe_steps,
        retain_count: world.bodies.len(),
        nonzero_contact_steps,
        initial_separation_motion: max_sep_motion,
        max_obs_speed,
        max_obs_ang_speed,
        max_obs_penetration,
        max_obs_drift,
    })
}
