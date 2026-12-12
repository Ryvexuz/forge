//! Upgraded physical diagnostic prototype for frontal rigid-barrier crash correlation.
//!
//! Augments a frozen two-stage `.bsn` vehicle body (`validation_wall.bsn` / `validation_wall_b.bsn`)
//! programmatically (without altering the committed `.bsn` fixtures) with:
//! 1. **Separated engine/powertrain mass lump** (`node 48`): shifts powertrain mass from Station 3
//!    lower firewall nodes into the front bay with compliant 3D engine-mount beams, preserving total
//!    vehicle mass identically.
//! 2. **Unilateral engine-to-firewall bulkhead contact**: penalty gap contact engages when
//!    `(x_engine - x_firewall) < clearance`, transferring late powertrain inertia into the cabin.
//! 3. **Calibrated plastic unloading (`sim/unload.rs`)**: `unload_return` hysteresis on `crush_front`
//!    and `crush_rear` calibrated strictly on Test A (held out from Test B).
//! 4. **Gravity enabled (`9.81 m/s^2`)** with flush ground-start suspension length (`+0.20 m` rest)
//!    and explicit accounting of gravitational potential energy + unloading dissipation in the energy
//!    conservation ledger.

use crash_sim_core::collide;
use crash_sim_core::cora::{score_iso18571, CoraConfig, CoraScore};
use crate::format::{Body, BodyBeam, Material, Node};
use crash_sim_core::pulse::{cfc_filter, delta_v, duration, olc, peak};
use crash_sim_core::reference::{load_meta, load_pulse, resample_at, Pulse};
use crash_sim_core::solver::{Solver, State, SymplecticEuler};
use crash_sim_core::vec3::Vec3;
use crash_sim_core::vehicle::{Substep, AIR_DENSITY};
use crash_sim_core::{Config, Sim};
use std::path::Path;

/// Calibrated physical upgrade parameters (tuned solely on Test A, applied blindly to Test B).
#[derive(Debug, Clone, Copy)]
pub struct ProtoParams {
    pub engine_mass_kg: f64,
    pub engine_offset_from_front_m: f64,
    pub engine_mount_stiffness: f64,
    pub engine_mount_damping: f64,
    pub engine_mount_yield_strain: f64,
    pub firewall_clearance_m: f64,
    pub firewall_stiffness: f64,
    pub firewall_damping: f64,
    pub crush_unload_return: f64,
    pub suspension_rest_shift_m: f64,
    pub gravity: f64,
}

impl Default for ProtoParams {
    fn default() -> Self {
        Self {
            engine_mass_kg: 172.0,
            engine_offset_from_front_m: 0.22,
            engine_mount_stiffness: 1.8e5,
            engine_mount_damping: 600.0,
            engine_mount_yield_strain: 0.05,
            firewall_clearance_m: 0.44,
            firewall_stiffness: 1.2e7,
            firewall_damping: 4000.0,
            crush_unload_return: 0.12,
            suspension_rest_shift_m: 0.20,
            gravity: 9.81,
        }
    }
}

/// Complete physical metrics, ISO 18571 / CORA scores, and energy conservation ledger.
#[derive(Debug, Clone)]
pub struct ProtoEval {
    pub label: String,
    pub total_mass_before_kg: f64,
    pub total_mass_after_kg: f64,
    pub contact_s: f64,
    pub ground_contacts_in_window: usize,
    pub sim_dv: f64,
    pub ref_dv: f64,
    pub sim_peak: f64,
    pub ref_peak: f64,
    pub sim_peak_time_s: f64,
    pub ref_peak_time_s: f64,
    pub sim_dur: f64,
    pub ref_dur: f64,
    pub sim_olc: f64,
    pub ref_olc: f64,
    pub static_crush_m: f64,
    pub ref_static_crush_m: f64,
    pub cora: CoraScore,
    pub initial_ke_j: f64,
    pub initial_total_e_j: f64,
    pub final_total_e_j: f64,
    pub yield_loss_j: f64,
    pub unload_loss_j: f64,
    pub beam_damp_loss_j: f64,
    pub firewall_damp_loss_j: f64,
    pub car_loss_j: f64,
    pub aero_loss_j: f64,
    pub collision_loss_j: f64,
    pub max_abs_residual_j: f64,
    pub max_rel_residual: f64,
    pub max_firewall_contact_force_n: f64,
}

const FIREWALL_LOWER_IDS: [u32; 4] = [24, 26, 28, 30];
const FIREWALL_UPPER_IDS: [u32; 2] = [25, 31];
const SUBFRAME_RAIL_IDS: [u32; 4] = [32, 34, 36, 38];
const ENGINE_NODE_ID: u32 = 48;

pub fn body_total_mass(body: &Body) -> f64 {
    let nodes: f64 = body.nodes.iter().map(|n| n.mass).sum();
    let wheels: f64 = body.wheels.iter().map(|w| w.mass).sum();
    nodes + wheels
}

/// Programmatically upgrades a baseline 48-node `validation_wall*.bsn` `Body` without mutating
/// the on-disk fixture: adds node 48 (powertrain lump), compliant mounts, `unload_return` on
/// crush stages, and flushes suspension rest length for `gravity = 9.81`.
pub fn upgrade_body(base: &Body, p: &ProtoParams) -> Result<Body, String> {
    if base.node_index(ENGINE_NODE_ID).is_some() {
        return Err("body already contains engine node 48".into());
    }
    let mut b = base.clone();
    let share = p.engine_mass_kg / (FIREWALL_LOWER_IDS.len() as f64);
    for id in FIREWALL_LOWER_IDS {
        let idx = b
            .node_index(id)
            .ok_or_else(|| format!("missing firewall lower node {id}"))?;
        if b.nodes[idx].mass <= share + 1.0 {
            return Err(format!("node {id} mass {:.2} too small", b.nodes[idx].mass));
        }
        b.nodes[idx].mass -= share;
    }

    let front_group = b
        .groups
        .iter()
        .find(|g| g.name == "front")
        .ok_or("missing front group")?;
    let front_x = front_group
        .nodes
        .iter()
        .map(|id| b.nodes[b.node_index(*id).unwrap()].pos.x)
        .sum::<f64>()
        / (front_group.nodes.len() as f64);

    b.nodes.push(Node {
        id: ENGINE_NODE_ID,
        pos: Vec3::new(front_x - p.engine_offset_from_front_m, 0.58, 0.0),
        mass: p.engine_mass_kg,
    });

    for m in &mut b.materials {
        if m.name == "crush_front" || m.name == "crush_rear" {
            m.unload_return = Some(p.crush_unload_return);
        } else if m.name == "chassis" {
            m.unload_return = Some(0.45);
        }
    }
    b.materials.push(Material {
        name: "engine_mount".to_string(),
        stiffness: p.engine_mount_stiffness,
        damping: p.engine_mount_damping,
        yield_strain: Some(p.engine_mount_yield_strain),
        break_strain: None,
        unload_return: Some(0.35),
        fail_force: None,
    });

    let rest_len = |body: &Body, a: u32, c: u32| -> f64 {
        let pa = body.nodes[body.node_index(a).unwrap()].pos;
        let pc = body.nodes[body.node_index(c).unwrap()].pos;
        (pc - pa).length()
    };

    for &id in &FIREWALL_LOWER_IDS {
        let r = rest_len(&b, id, ENGINE_NODE_ID);
        b.beams.push(BodyBeam {
            a: id,
            b: ENGINE_NODE_ID,
            material: "engine_mount".to_string(),
            rest: r,
        });
    }
    for &id in &SUBFRAME_RAIL_IDS {
        let r = rest_len(&b, id, ENGINE_NODE_ID);
        b.beams.push(BodyBeam {
            a: id,
            b: ENGINE_NODE_ID,
            material: "engine_mount".to_string(),
            rest: r,
        });
    }
    for &id in &FIREWALL_UPPER_IDS {
        let r = rest_len(&b, id, ENGINE_NODE_ID);
        b.beams.push(BodyBeam {
            a: id,
            b: ENGINE_NODE_ID,
            material: "engine_mount".to_string(),
            rest: r,
        });
    }

    if let Some(all_g) = b.groups.iter_mut().find(|g| g.name == "all") {
        all_g.nodes.push(ENGINE_NODE_ID);
    }

    for s in &mut b.suspensions {
        s.rest += p.suspension_rest_shift_m;
        s.travel_min += p.suspension_rest_shift_m;
        s.travel_max += p.suspension_rest_shift_m;
    }

    Ok(b)
}

#[inline]
fn beam_stored(sim: &Sim) -> f64 {
    sim.beams
        .iter()
        .zip(&sim.broken)
        .filter(|(_, &brk)| !brk)
        .map(|(b, _)| {
            let d = (sim.pos[b.b] - sim.pos[b.a]).length() - b.rest;
            0.5 * b.stiffness * d * d
        })
        .sum()
}

#[inline]
fn midpoint_v(a: Vec3, b: Vec3) -> Vec3 {
    (a + b) * 0.5
}

#[inline]
fn firewall_gap_and_vel(sim: &Sim, fw_ix: &[usize; 4], eng_ix: usize) -> (f64, f64) {
    let fw_x = fw_ix.iter().map(|&i| sim.pos[i].x).sum::<f64>() * 0.25;
    let fw_vx = fw_ix.iter().map(|&i| sim.vel[i].x).sum::<f64>() * 0.25;
    (sim.pos[eng_ix].x - fw_x, sim.vel[eng_ix].x - fw_vx)
}

#[inline]
fn firewall_elastic(sim: &Sim, fw_ix: &[usize; 4], eng_ix: usize, p: &ProtoParams) -> f64 {
    let (gap, _) = firewall_gap_and_vel(sim, fw_ix, eng_ix);
    let pen = p.firewall_clearance_m - gap;
    if pen > 0.0 {
        0.5 * p.firewall_stiffness * pen * pen
    } else {
        0.0
    }
}

/// Evaluates either baseline (`params = None`, `gravity = 0`) or upgraded prototype
/// (`params = Some(...)`) against a NHTSA `.pulse.csv` / `.meta` pair with full step-by-step
/// energy conservation auditing.
pub fn run_diagnostic(
    label: &str,
    bsn_path: &Path,
    pulse_path: &Path,
    meta_path: &Path,
    proto: Option<&ProtoParams>,
) -> Result<ProtoEval, String> {
    let text = std::fs::read_to_string(bsn_path)
        .map_err(|e| format!("read {}: {e}", bsn_path.display()))?;
    let base_body = crate::format::parse(&text).map_err(|e| e.to_string())?;
    let mass_before = body_total_mass(&base_body);

    let body = match proto {
        Some(p) => upgrade_body(&base_body, p)?,
        None => base_body,
    };
    let mass_after = body_total_mass(&body);

    let refp = load_pulse(pulse_path).map_err(|e| e.to_string())?;
    let meta = load_meta(meta_path).map_err(|e| e.to_string())?;

    let h = 0.000025_f64;
    let total_s = 0.25_f64;
    let gravity = proto.map_or(0.0, |p| p.gravity);
    let cfg = Config {
        dt: 0.0001,
        substeps: 4,
        duration: total_s,
        gravity,
        ..Config::default()
    };
    let mut sim = Sim::from_car(cfg, &body).map_err(|e| e.to_string())?;
    let mut solver = SymplecticEuler::default();

    let group_ix = |name: &str| -> Result<Vec<usize>, String> {
        let g = body
            .groups
            .iter()
            .find(|g| g.name == name)
            .ok_or_else(|| format!("missing group `{name}`"))?;
        g.nodes
            .iter()
            .map(|id| body.node_index(*id).ok_or_else(|| format!("missing node {id}")))
            .collect()
    };
    let sensor = group_ix("sensor")?;
    let rear = group_ix("rear")?;
    let front = group_ix("front")?;

    let fw_ix: Option<[usize; 4]> = proto
        .map(|_| {
            Ok::<_, String>([
                body.node_index(FIREWALL_LOWER_IDS[0]).ok_or("fw0")?,
                body.node_index(FIREWALL_LOWER_IDS[1]).ok_or("fw1")?,
                body.node_index(FIREWALL_LOWER_IDS[2]).ok_or("fw2")?,
                body.node_index(FIREWALL_LOWER_IDS[3]).ok_or("fw3")?,
            ])
        })
        .transpose()?;
    let eng_ix = proto.and_then(|_| body.node_index(ENGINE_NODE_ID));

    let group_u = |s: &Sim| -> f64 {
        let (mut p, mut m) = (0.0, 0.0);
        for &i in &sensor {
            p += s.mass[i] * s.vel[i].x;
            m += s.mass[i];
        }
        p / m
    };
    let mean_x = |s: &Sim, ix: &[usize]| -> f64 {
        ix.iter().map(|&i| s.pos[i].x).sum::<f64>() / ix.len() as f64
    };

    let fw_e = |s: &Sim| -> f64 {
        match (proto, fw_ix, eng_ix) {
            (Some(p), Some(fw), Some(eng)) => firewall_elastic(s, &fw, eng, p),
            _ => 0.0,
        }
    };

    let ke_initial = sim.vel.iter().zip(&sim.mass).map(|(v, &m)| 0.5 * m * v.dot(*v)).sum::<f64>()
        + sim.car.as_ref().map_or(0.0, |c| {
            c.wheels
                .iter()
                .map(|w| 0.5 * w.p.mass * w.vel.dot(w.vel) + 0.5 * w.p.inertia * w.spin * w.spin)
                .sum::<f64>()
        });
    let initial_total_e = sim.total_energy() + fw_e(&sim);

    let l0 = (mean_x(&sim, &front) - mean_x(&sim, &rear)).abs();
    let n_sub = (total_s / h).round() as usize;
    let mut u = Vec::with_capacity(n_sub + 1);
    let mut len = Vec::with_capacity(n_sub + 1);
    let mut ground = Vec::with_capacity(n_sub + 1);
    let mut contact: Option<usize> = None;
    u.push(group_u(&sim));
    len.push(l0);
    ground.push(false);

    let mut yield_loss_j = 0.0_f64;
    let mut unload_loss_j = 0.0_f64;
    let mut beam_damp_loss_j = 0.0_f64;
    let mut firewall_damp_loss_j = 0.0_f64;
    let mut car_loss_j = 0.0_f64;
    let mut aero_loss_j = 0.0_f64;
    let mut collision_loss_j = 0.0_f64;
    let mut max_abs_residual_j = 0.0_f64;
    let mut max_fw_force_n = 0.0_f64;

    let mut beam_spring_forces: Vec<Vec3> = Vec::with_capacity(sim.beams.len());
    let mut beam_damp_forces: Vec<Vec3> = Vec::with_capacity(sim.beams.len());

    for k in 1..=n_sub {
        let gv = sim.gravity_vector();
        let vel_old = sim.vel.clone();
        let e_beam_start = beam_stored(&sim);

        // Record pre-step beam spring and damper forces for exact discrete midpoint work.
        beam_spring_forces.clear();
        beam_damp_forces.clear();
        for b in &sim.beams {
            let d = sim.pos[b.b] - sim.pos[b.a];
            let l = d.length();
            let dir = if l < 1e-12 { Vec3::ZERO } else { d * (1.0 / l) };
            let v_rel = (vel_old[b.b] - vel_old[b.a]).dot(dir);
            beam_spring_forces.push(dir * (b.stiffness * (l - b.rest)));
            beam_damp_forces.push(dir * (b.damping * v_rel));
        }

        // Build `extra`: tilted x-gravity + vehicle pre_step + unilateral firewall contact + aero.
        let mut extra: Vec<Vec3> = sim.mass.iter().map(|&m| Vec3::new(m * gv.x, 0.0, 0.0)).collect();
        let mut aero_extra = vec![Vec3::ZERO; sim.mass.len()];
        let cda = sim.car.as_ref().map_or(0.0, |c| c.drag_area);
        if cda > 0.0 {
            let total_m: f64 = sim.mass.iter().sum();
            let p_cm: Vec3 = sim
                .vel
                .iter()
                .zip(&sim.mass)
                .fold(Vec3::ZERO, |acc, (v, &m)| acc + *v * m);
            let v_cm = p_cm * (1.0 / total_m);
            let f_aero = v_cm * (-0.5 * AIR_DENSITY * cda * v_cm.length());
            for (i, &m) in sim.mass.iter().enumerate() {
                aero_extra[i] = f_aero * (m / total_m);
            }
        }

        let extra_before_car = extra.clone();
        if let Some(car) = sim.car.as_mut() {
            car.pre_step(
                &sim.pos,
                &sim.vel,
                &sim.mass,
                &sim.planes,
                Substep { gravity: gv, h },
                &mut extra,
            );
        }
        let car_node_forces: Vec<Vec3> = extra
            .iter()
            .zip(&extra_before_car)
            .zip(&aero_extra)
            .map(|((&a, &b), &ae)| a - b - ae)
            .collect();

        let mut fw_damp_force_x = 0.0_f64;
        if let (Some(p), Some(fw), Some(eng)) = (proto, fw_ix, eng_ix) {
            let (gap, v_rel_x) = firewall_gap_and_vel(&sim, &fw, eng);
            let pen = p.firewall_clearance_m - gap;
            if pen > 0.0 {
                let fs = p.firewall_stiffness * pen;
                let fd = if v_rel_x < 0.0 {
                    -p.firewall_damping * v_rel_x
                } else {
                    0.0
                };
                let f_tot = (fs + fd).max(0.0);
                max_fw_force_n = max_fw_force_n.max(f_tot);
                fw_damp_force_x = (f_tot - fs).max(0.0);
                extra[eng].x += f_tot;
                let share_f = 0.25 * f_tot;
                for &i in &fw {
                    extra[i].x -= share_f;
                }
            }
        }

        solver.step_with_forces(
            State {
                pos: &mut sim.pos,
                vel: &mut sim.vel,
                beams: &sim.beams,
                mass: &sim.mass,
                gravity: -gv.y,
            },
            &extra,
            h,
        );
        if let Some(err) = solver.check() {
            return Err(format!("{label}: solver error at substep {k}: {err}"));
        }

        let mut w_beam_spring_j = 0.0_f64;
        for (i, b) in sim.beams.iter().enumerate() {
            let fs = beam_spring_forces[i];
            let fd = beam_damp_forces[i];
            let va_avg = midpoint_v(vel_old[b.a], sim.vel[b.a]);
            let vb_avg = midpoint_v(vel_old[b.b], sim.vel[b.b]);
            let dv_avg = vb_avg - va_avg;
            // Force on `a` is `+f`, force on `b` is `-f`, so work on `(a, b)` is `-f . dv_avg * h`.
            w_beam_spring_j -= fs.dot(dv_avg) * h;
            beam_damp_loss_j += fd.dot(dv_avg) * h;
        }
        if fw_damp_force_x != 0.0 {
            if let (Some(fw), Some(eng)) = (fw_ix, eng_ix) {
                let fw_vx_old = fw.iter().map(|&i| vel_old[i].x).sum::<f64>() * 0.25;
                let fw_vx_new = fw.iter().map(|&i| sim.vel[i].x).sum::<f64>() * 0.25;
                let v_rel_avg = 0.5 * ((vel_old[eng].x - fw_vx_old) + (sim.vel[eng].x - fw_vx_new));
                firewall_damp_loss_j -= fw_damp_force_x * v_rel_avg * h;
            }
        }
        let mut w_car_nodes_j = 0.0_f64;
        for (i, (&fc, &fa)) in car_node_forces.iter().zip(&aero_extra).enumerate() {
            let v_avg = midpoint_v(vel_old[i], sim.vel[i]);
            w_car_nodes_j += fc.dot(v_avg) * h;
            if fa != Vec3::ZERO {
                aero_loss_j -= fa.dot(v_avg) * h;
            }
        }

        let e_before_post = sim.total_energy() + fw_e(&sim);
        if let Some(car) = sim.car.as_mut() {
            car.post_step(&mut sim.pos, &mut sim.vel, &sim.mass, &sim.planes, h);
        }
        let e_after_post = sim.total_energy() + fw_e(&sim);
        car_loss_j += (e_before_post - e_after_post) - w_car_nodes_j;

        let e_before_col = sim.total_energy() + fw_e(&sim);
        collide::apply(&mut sim.pos, &mut sim.vel, &sim.planes, h);
        let e_after_col = sim.total_energy() + fw_e(&sim);
        collision_loss_j += e_before_col - e_after_col;

        sim.apply_yield();
        let e_after_yield = beam_stored(&sim);
        // Discrete force-work plastic loss: `-W_beam_spring - (E_beam_after_yield - E_beam_start)`
        // (equals physical plastic dissipation minus explicit Euler spring defect, matching budget.rs).
        yield_loss_j += -w_beam_spring_j - (e_after_yield - e_beam_start);

        sim.apply_unload(h);
        let e_after_unload = beam_stored(&sim);
        unload_loss_j += e_after_yield - e_after_unload;

        sim.step += 1;
        if let Err(e) = sim.check() {
            return Err(format!("{label}: unstable at substep {k}: {e}"));
        }

        let e_now = sim.total_energy() + fw_e(&sim);
        let accounted = e_now
            + yield_loss_j
            + unload_loss_j
            + beam_damp_loss_j
            + firewall_damp_loss_j
            + car_loss_j
            + aero_loss_j
            + collision_loss_j;
        max_abs_residual_j = max_abs_residual_j.max((accounted - initial_total_e).abs());

        u.push(group_u(&sim));
        len.push((mean_x(&sim, &front) - mean_x(&sim, &rear)).abs());
        let g_hit = sim.pos.iter().any(|p| (*p - sim.planes[0].point).dot(sim.planes[0].normal) <= 0.0);
        ground.push(g_hit);
        if contact.is_none()
            && sim.planes[1..]
                .iter()
                .any(|pl| sim.pos.iter().any(|p| (*p - pl.point).dot(pl.normal) <= 0.0))
        {
            contact = Some(k);
        }
    }

    let kc = contact.ok_or_else(|| format!("{label}: no barrier contact"))?;
    let v0 = u[kc - 1];
    let ref_v0 = meta.speed_kmh / 3.6;
    let n_win = (0.15 / h * (1.0 + 1e-9)).floor() as usize + 1;
    let tail_steps = (0.02 / h * (1.0 + 1e-9)).floor() as usize;
    let static_end = kc + n_win - 1;
    let tail_start = static_end.saturating_sub(tail_steps);
    let mean_len_tail = len[tail_start..=static_end].iter().sum::<f64>()
        / ((static_end - tail_start + 1) as f64);
    let static_crush_m = l0 - mean_len_tail;

    let ground_contacts_in_window = ground[kc..kc + n_win].iter().filter(|&&g| g).count();

    let accel: Vec<f64> = u.windows(2).map(|w| (w[1] - w[0]) / h).collect();
    let s60_all = cfc_filter(&accel, h, 60.0).map_err(|e| e.to_string())?;
    let s180_all = cfc_filter(&accel, h, 180.0).map_err(|e| e.to_string())?;
    // Subsample filtered 40 kHz pulses down to 10 kHz (dt = 0.0001 s) for ISO 18571 / CORA parity.
    let h_out = 0.0001_f64;
    let stride = 4_usize;
    let n_win_out = (0.15 / h_out * (1.0 + 1e-9)).floor() as usize + 1;
    let s60: Vec<f64> = (0..n_win_out).map(|j| s60_all[kc - 1 + j * stride]).collect();
    let s180: Vec<f64> = (0..n_win_out).map(|j| s180_all[kc - 1 + j * stride]).collect();

    let r60_full = Pulse {
        t0: refp.t0,
        dt: refp.dt,
        accel: cfc_filter(&refp.accel, refp.dt, 60.0).map_err(|e| e.to_string())?,
    };
    let r180_full = Pulse {
        t0: refp.t0,
        dt: refp.dt,
        accel: cfc_filter(&refp.accel, refp.dt, 180.0).map_err(|e| e.to_string())?,
    };
    let r60 = resample_at(&r60_full, 0.0, h_out, n_win_out).map_err(|e| e.to_string())?;
    let r180 = resample_at(&r180_full, 0.0, h_out, n_win_out).map_err(|e| e.to_string())?;

    let cora = score_iso18571(&s60, &r60.accel, h_out, &CoraConfig::default())?;
    let (sim_peak, sim_peak_time_s) = peak(&s60, h_out).map_err(|e| e.to_string())?;
    let (ref_peak, ref_peak_time_s) = peak(&r60.accel, h_out).map_err(|e| e.to_string())?;

    Ok(ProtoEval {
        label: label.to_string(),
        total_mass_before_kg: mass_before,
        total_mass_after_kg: mass_after,
        contact_s: kc as f64 * h,
        ground_contacts_in_window,
        sim_dv: delta_v(&s180, h_out).map_err(|e| e.to_string())?,
        ref_dv: delta_v(&r180.accel, h_out).map_err(|e| e.to_string())?,
        sim_peak,
        ref_peak,
        sim_peak_time_s,
        ref_peak_time_s,
        sim_dur: duration(&s60, h_out, 20.0).map_err(|e| e.to_string())?.unwrap_or(0.0),
        ref_dur: duration(&r60.accel, h_out, 20.0).map_err(|e| e.to_string())?.unwrap_or(0.0),
        sim_olc: olc(&s180, h_out, v0).map_err(|e| e.to_string())?.unwrap_or(0.0),
        ref_olc: olc(&r180.accel, h_out, ref_v0).map_err(|e| e.to_string())?.unwrap_or(0.0),
        static_crush_m,
        ref_static_crush_m: meta.static_crush_m.unwrap_or(0.0),
        cora,
        initial_ke_j: ke_initial,
        initial_total_e_j: initial_total_e,
        final_total_e_j: sim.total_energy() + fw_e(&sim),
        yield_loss_j,
        unload_loss_j,
        beam_damp_loss_j,
        firewall_damp_loss_j,
        car_loss_j,
        aero_loss_j,
        collision_loss_j,
        max_abs_residual_j,
        max_rel_residual: max_abs_residual_j / ke_initial.max(1.0),
        max_firewall_contact_force_n: max_fw_force_n,
    })
}
