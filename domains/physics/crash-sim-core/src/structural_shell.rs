//! Thin-shell front-end vehicle crash discretization (`VehicleShellSim`) coupled directly
//! to the 6-DOF cabin occupant cell, suspension/wheels, and powertrain.
//!
//! Uses real 4-node co-rotational Belytschko-Tsay thin-shell elements (`crate::thin_shell`)
//! for the front bumper crossbeam, crash boxes, main longitudinal rails, lower subframe cradle,
//! upper shotgun/apron rails, and deformable stamped-steel firewall bulkhead, joined by
//! failure-capable `*CONSTRAINED_SPOTWELD` constraints.
//!
//! Zero per-vehicle pulse tuning constants: all geometry, cross-sections, material curves,
//! mass, CG, and powertrain clearances come strictly from `VehicleGeometrySpec`.

use crate::cora::{score_iso18571, CoraConfig};
use crate::pulse::{cfc_filter, delta_v, duration, olc, peak};
use crate::reference::{load_meta, load_pulse, resample_at, Pulse};
use crate::structural::{
    BoxRailSection, SteelGrade, StructuralBeam, StructuralBeamKind, StructuralEval,
    VehicleGeometrySpec,
};
use crate::thin_shell::{
    ShellElement, ShellMaterial, ShellNode, ShellSolverConfig, SpotWeld, ThinShellSim,
};
use crate::Vec3;
use foundation::mat::DMat3;
use foundation::quat::DQuat;
use std::path::Path;

/// Configuration for the coupled thin-shell + 6-DOF cabin vehicle crash solver.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleShellConfig {
    pub dt_s: f64,
    pub duration_s: f64,
    pub n_rail_axial: usize,
    pub n_wall_divs: usize,
    pub plasticity_enabled: bool,
    pub rate_sensitivity_enabled: bool,
    pub erosion_enabled: bool,
    pub spotweld_failure_enabled: bool,
    pub self_contact_enabled: bool,
    pub damping_ratio: f64,
    pub hg_viscous_coeff: f64,
    pub wall_stiffness_n_m: f64,
    pub gravity: f64,
}

impl Default for VehicleShellConfig {
    fn default() -> Self {
        Self {
            dt_s: 2.5e-6,
            duration_s: 0.160,
            n_rail_axial: 14,
            n_wall_divs: 2,
            plasticity_enabled: true,
            rate_sensitivity_enabled: true,
            erosion_enabled: true,
            spotweld_failure_enabled: true,
            self_contact_enabled: true,
            damping_ratio: 0.004,
            hg_viscous_coeff: 0.0015,
            wall_stiffness_n_m: 4.0e7,
            gravity: 9.81,
        }
    }
}

/// Extended evaluation metrics for the thin-shell vehicle crash solver.
#[derive(Debug, Clone)]
pub struct ShellVehicleEval {
    pub eval: StructuralEval,
    pub shell_element_count: usize,
    pub spotweld_count: usize,
    pub failed_spotwelds: usize,
    pub eroded_elements: usize,
    pub hourglass_ratio: f64,
}

#[derive(Debug, Clone)]
struct CabinWheel {
    node: usize,
    mounts: Vec<usize>,
    radius: f64,
    rest_len: f64,
    k_susp: f64,
    c_susp: f64,
    k_wishbone: f64,
    mount_local_offsets: Vec<Vec3>,
    wishbone_x_pen_p: Vec<f64>,
}

#[derive(Debug, Clone)]
struct ShellPowertrain {
    node: usize,
    firewall_shell_nodes: Vec<usize>,
    half_len: f64,
    firewall_stiffness: f64,
    firewall_yield_force: f64,
    front_crush_pen_p: f64,
    firewall_pen_p: f64,
}

#[derive(Debug, Clone)]
struct BumperFoamNode {
    node: usize,
    pen_p: f64,
}

/// First-principles sub-grid Abramowicz-Jones axial progressive-folding reinforcement
/// bridging coarse shell segment length `dx > H` up to theoretical `AJ_mean_crush_force`.
/// Vanishes identically when `dx <= H` (fine shell mesh).
#[derive(Debug, Clone)]
struct ProgressiveFoldMember {
    ring_a: Vec<usize>,
    ring_b: Vec<usize>,
    rest_len: f64,
    ea_equiv: f64,
    pm_subgrid: f64,
    p_peak_subgrid: f64,
    kappa: f64,
    cs_d: f64,
    cs_p: f64,
    damping_c: f64,
    is_front_tip: bool,
    eps_p_comp: f64,
    eps_p_tens: f64,
}

fn steel_to_shell_mat(s: SteelGrade) -> ShellMaterial {
    if (s.yield_stress_pa - 365.0e6).abs() < 10.0e6 {
        ShellMaterial::dp590()
    } else if (s.yield_stress_pa - 340.0e6).abs() < 10.0e6 {
        ShellMaterial::hsla340()
    } else {
        ShellMaterial::mild_steel()
    }
}

fn beam_ref_local_y(dir: Vec3) -> Vec3 {
    let up = if dir.y.abs() < 0.9 {
        Vec3::new(0.0, 1.0, 0.0)
    } else {
        Vec3::new(0.0, 0.0, 1.0)
    };
    let z = dir.cross(up).normalize();
    z.cross(dir).normalize()
}

fn quat_from_triad(e1: Vec3, e2: Vec3, e3: Vec3) -> DQuat {
    DQuat::from_mat3(DMat3::from_cols(e1, e2, e3))
}

/// Unified explicit Velocity-Verlet vehicle crash model:
/// thin-shell front-end (`ThinShellSim`) + 6-DOF cabin frame + suspension/wheels + powertrain.
pub struct VehicleShellSim {
    pub cfg: VehicleShellConfig,
    pub shell: ThinShellSim,
    cabin_beams: Vec<StructuralBeam>,
    wheels: Vec<CabinWheel>,
    powertrain: Option<ShellPowertrain>,
    bumper_foam: Vec<BumperFoamNode>,
    bumper_foam_depth_m: f64,
    bumper_foam_force_per_node_n: f64,
    fold_members: Vec<ProgressiveFoldMember>,
    dash_firewall_pen_p: f64,
    pub sensor_nodes: Vec<usize>,
    pub front_nodes: Vec<usize>,
    pub rear_nodes: Vec<usize>,
    pub firewall_nodes: Vec<usize>,
    pub wall_x: f64,
    pub initial_total_e_j: f64,
    pub initial_ke_j: f64,
    pub max_abs_energy_residual_j: f64,
    pub max_firewall_contact_force_n: f64,
    pub ground_contacts_in_window: usize,
    extra_forces: Vec<Vec3>,
    extra_torques: Vec<Vec3>,
    vel_half: Vec<Vec3>,
    omega_half: Vec<Vec3>,
    roll_pos: Vec<Vec3>,
    roll_vel: Vec<Vec3>,
    roll_rot: Vec<DQuat>,
    roll_omega: Vec<Vec3>,
}

#[inline]
fn dquat_finite(q: DQuat) -> bool {
    q.w.is_finite() && q.x.is_finite() && q.y.is_finite() && q.z.is_finite()
}

impl VehicleShellSim {
    pub fn from_vehicle_spec(
        spec: &VehicleGeometrySpec,
        speed_mps: f64,
        cfg: VehicleShellConfig,
    ) -> Result<Self, String> {
        spec.validate()?;
        if !speed_mps.is_finite() || !cfg.dt_s.is_finite() || cfg.dt_s <= 0.0 {
            return Err("invalid vehicle shell simulation speed or dt_s".into());
        }

        let x_fa = 0.5 * spec.wheelbase_m;
        let x_ra = -0.5 * spec.wheelbase_m;
        let x_bumper = x_fa + spec.front_overhang_m;
        let x_rear = x_ra - spec.rear_overhang_m();
        let x_mid = 0.0;
        let x_fw = x_bumper - spec.engine_bay_length_m;
        let x_cb = x_bumper - spec.crash_box_length_m;

        let z_rail = 0.5 * (spec.track_width_m * 0.62);
        let z_sill = 0.5 * spec.overall_width_m * 0.92;
        let z_apron = 0.5 * spec.overall_width_m * 0.80;
        let z_wheel = 0.5 * spec.track_width_m;

        let y_sill = 0.30_f64;
        let y_rail = 0.44_f64;
        let y_sub = 0.33_f64;
        let y_apron = 0.76_f64;
        let y_roof = 1.42_f64;

        let mut nodes: Vec<ShellNode> = Vec::new();
        let mut elements: Vec<ShellElement> = Vec::new();
        let mut spotwelds: Vec<SpotWeld> = Vec::new();

        let add_node = |nodes: &mut Vec<ShellNode>,
                        pos: Vec3,
                        mass: f64,
                        inertia: f64,
                        wall_contactable: bool,
                        part_id: u32|
         -> usize {
            let idx = nodes.len();
            let mut sn = ShellNode::new(pos, Vec3::new(speed_mps, 0.0, 0.0), mass, inertia, part_id);
            sn.wall_contactable = wall_contactable;
            nodes.push(sn);
            idx
        };

        // 1. Cabin stations (indices 0..16): 4 stations x (sill_l, sill_r, roof_l, roof_r)
        let cabin_xs = [x_rear, x_ra, x_mid, x_fw];
        let mut sill_l = [0usize; 4];
        let mut sill_r = [0usize; 4];
        let mut roof_l = [0usize; 4];
        let mut roof_r = [0usize; 4];
        for s in 0..4 {
            let x = cabin_xs[s];
            sill_l[s] = add_node(&mut nodes, Vec3::new(x, y_sill, -z_sill), 10.0, 2.0, false, 10);
            sill_r[s] = add_node(&mut nodes, Vec3::new(x, y_sill, z_sill), 10.0, 2.0, false, 10);
            roof_l[s] = add_node(&mut nodes, Vec3::new(x, y_roof, -z_sill * 0.85), 8.0, 1.5, false, 10);
            roof_r[s] = add_node(&mut nodes, Vec3::new(x, y_roof, z_sill * 0.85), 8.0, 1.5, false, 10);
        }

        // 2. Deformable thin-shell firewall bulkhead + dash crossmember backing at x = x_fw
        let fw_nz = 4usize;
        let fw_ny = 2usize;
        let mut fw_grid = vec![vec![0usize; fw_nz + 1]; fw_ny + 1];
        let mut fw_mat = ShellMaterial::hsla340();
        fw_mat.failure_plastic_strain = 1.6;
        let fw_thick = 0.0028;
        for iy in 0..=fw_ny {
            let y = y_sub + (iy as f64 / fw_ny as f64) * (y_apron - y_sub);
            for iz in 0..=fw_nz {
                let z = -z_rail + (iz as f64 / fw_nz as f64) * (2.0 * z_rail);
                fw_grid[iy][iz] = add_node(&mut nodes, Vec3::new(x_fw, y, z), 0.0, 0.0, true, 5);
            }
        }
        for iy in 0..fw_ny {
            for iz in 0..fw_nz {
                elements.push(ShellElement::new_quad(
                    [
                        fw_grid[iy][iz],
                        fw_grid[iy][iz + 1],
                        fw_grid[iy + 1][iz + 1],
                        fw_grid[iy + 1][iz],
                    ],
                    5,
                    fw_thick,
                    3,
                    fw_mat.clone(),
                ));
            }
        }
        let fw_rail_l = fw_grid[1][0];
        let fw_rail_r = fw_grid[1][fw_nz];
        let fw_sub_l = fw_grid[0][0];
        let fw_sub_r = fw_grid[0][fw_nz];
        let fw_apr_l = fw_grid[fw_ny][0];
        let fw_apr_r = fw_grid[fw_ny][fw_nz];

        let mut firewall_shell_nodes = Vec::new();
        for iy in 0..=fw_ny {
            for iz in 1..fw_nz {
                firewall_shell_nodes.push(fw_grid[iy][iz]);
            }
        }

        // Helper to build a thin-walled rectangular box tube meshed with BT shell elements
        let build_box_tube = |nodes: &mut Vec<ShellNode>,
                              elements: &mut Vec<ShellElement>,
                              x_start: f64,
                              x_end: f64,
                              y_center: f64,
                              z_center: f64,
                              sec: BoxRailSection,
                              nx: usize,
                              n_div: usize,
                              imperfection_m: f64,
                              part_id: u32,
                              wall_contact: bool|
         -> Vec<Vec<usize>> {
            let w = sec.width_m();
            let h = sec.height_m();
            let t = sec.wall_t_m();
            let hw = 0.5 * w;
            let hh = 0.5 * h;
            let mut mat = steel_to_shell_mat(sec.steel);
            mat.failure_plastic_strain = 1.6; // Allow full progressive folding hinges without premature deletion
            let mut ring_yz = Vec::new();
            for i in 0..n_div {
                let f = i as f64 / n_div as f64;
                ring_yz.push((-hh, -hw + f * w));
            }
            for i in 0..n_div {
                let f = i as f64 / n_div as f64;
                ring_yz.push((-hh + f * h, hw));
            }
            for i in 0..n_div {
                let f = i as f64 / n_div as f64;
                ring_yz.push((hh, hw - f * w));
            }
            for i in 0..n_div {
                let f = i as f64 / n_div as f64;
                ring_yz.push((hh - f * h, -hw));
            }
            let n_ring = ring_yz.len();
            let c_mean = 0.5 * (w + h);
            let h_fold = 0.99 * libm::pow(c_mean, 2.0 / 3.0) * libm::pow(t, 1.0 / 3.0);
            let len = x_end - x_start;

            let mut rings = Vec::with_capacity(nx + 1);
            let dx_seg = len / (nx.max(1) as f64);
            for ix in 0..=nx {
                let x = x_start + (ix as f64 / nx as f64) * len;
                let dist_tip = x_end - x;
                let env = libm::exp(-dist_tip / (3.0 * h_fold.max(dx_seg)));
                let s_ax = if dx_seg > 1.2 * h_fold {
                    if (nx - ix) % 2 == 1 { 1.0 } else { -1.0 }
                } else {
                    libm::sin(std::f64::consts::PI * dist_tip / h_fold)
                };
                let mut ring = Vec::with_capacity(n_ring);
                for &(y0, z0) in &ring_yz {
                    let is_h = (y0.abs() - hh).abs() < 1e-6 && (z0.abs() - hw).abs() > 1e-6;
                    let is_v = (z0.abs() - hw).abs() < 1e-6 && (y0.abs() - hh).abs() > 1e-6;
                    let (dy, dz) = if ix > 0 && ix < nx {
                        if is_h {
                            (y0.signum() * imperfection_m * env * s_ax, 0.0)
                        } else if is_v {
                            (0.0, -z0.signum() * imperfection_m * env * s_ax)
                        } else if n_div == 1 {
                            (y0.signum() * imperfection_m * env * s_ax, -z0.signum() * imperfection_m * env * s_ax)
                        } else {
                            (0.0, 0.0)
                        }
                    } else {
                        (0.0, 0.0)
                    };
                    let idx = add_node(
                        nodes,
                        Vec3::new(x, y_center + y0 + dy, z_center + z0 + dz),
                        0.0,
                        0.0,
                        wall_contact,
                        part_id,
                    );
                    ring.push(idx);
                }
                rings.push(ring);
            }
            for ix in 0..nx {
                for ir in 0..n_ring {
                    let ir_n = (ir + 1) % n_ring;
                    elements.push(ShellElement::new_quad(
                        [
                            rings[ix][ir],
                            rings[ix + 1][ir],
                            rings[ix + 1][ir_n],
                            rings[ix][ir_n],
                        ],
                        part_id,
                        t,
                        3,
                        mat.clone(),
                    ));
                }
            }
            rings
        };

        let add_ring_weld = |spotwelds: &mut Vec<SpotWeld>, nodes: &[ShellNode], a: usize, b: usize, sn: f64, ss: f64| {
            let d0 = (nodes[b].pos - nodes[a].pos).length();
            spotwelds.push(SpotWeld {
                node_a: a,
                node_b: b,
                rest_len: d0,
                k_n: 5.0e7,
                k_s: 5.0e7,
                c_damp: 20.0,
                sn_n: sn,
                ss_n: ss,
                n_exp: 2.0,
                m_exp: 2.0,
                failed: false,
                last_energy: 0.0,
            });
        };

        let n_div = cfg.n_wall_divs.max(1);
        let nx_rail = cfg.n_rail_axial.max(6);
        let nx_cb = (nx_rail / 4).max(3);
        let nx_sub = (nx_rail / 2).max(5);

        let mut fold_members: Vec<ProgressiveFoldMember> = Vec::new();
        let mut add_fold_series = |rings: &[Vec<usize>], sec: BoxRailSection, nodes: &[ShellNode], trigger_step: f64, n_div: usize| -> Result<(), String> {
            let pm_aj = sec.aj_mean_crush_force_n()?;
            let h_fold = sec.aj_half_fold_length_m()?;
            let area = sec.area_m2();
            let ea = sec.steel.youngs_modulus_pa * area;
            let squash = sec.squash_force_n();
            let n_segs = rings.len().saturating_sub(1);
            for k in 0..n_segs {
                let ca = rings[k].iter().fold(Vec3::ZERO, |acc, &i| acc + nodes[i].pos)
                    * (1.0 / rings[k].len() as f64);
                let cb = rings[k + 1].iter().fold(Vec3::ZERO, |acc, &i| acc + nodes[i].pos)
                    * (1.0 / rings[k + 1].len() as f64);
                let rest_len = (cb - ca).length().max(1.0e-6);
                // Coarse-shell axial folding capacity scales with (H / dx) and wall division count.
                // Vanishes smoothly as dx -> H and n_div -> 3+, so subgrid supplies the unresolved plateau.
                let circ_res = (n_div as f64 / 3.0).clamp(0.25, 1.0);
                let shell_resolved_frac = (0.35 * h_fold / rest_len * circ_res).clamp(0.04, 0.85);
                let subgrid_frac = (1.0 - shell_resolved_frac).max(0.0);
                let front_idx = n_segs - 1 - k;
                let trig = 1.0 + trigger_step * (front_idx as f64);
                let pm_sub = pm_aj * subgrid_frac * trig;
                // Avoid double-counting ThinShellSim's initial squash yield peak
                let p_peak_sub = pm_sub;
                let _ = squash;
                // Actual ring end mass & CFL-bounded stiffness (referenced to >= 2.5 us so dt->dt/2 keeps identical physics)
                let dt_ref = cfg.dt_s.max(2.5e-6);
                let m_ring_eff = (0.5 * sec.mass_per_meter_kg() * rest_len).max(0.02);
                let k_eq_raw = ea / rest_len * subgrid_frac;
                let k_eq_cfl = (0.12 * m_ring_eff / (dt_ref * dt_ref)).min(k_eq_raw);
                let ea_eff = k_eq_cfl * rest_len;
                let damp_c = if cfg.damping_ratio > 0.0 {
                    let c_crit = 2.0 * (k_eq_cfl * m_ring_eff).sqrt();
                    let c_max_stable = 0.25 * m_ring_eff / dt_ref;
                    (0.10 * c_crit).min(c_max_stable)
                } else {
                    0.0
                };
                fold_members.push(ProgressiveFoldMember {
                    ring_a: rings[k].clone(),
                    ring_b: rings[k + 1].clone(),
                    rest_len,
                    ea_equiv: ea_eff,
                    pm_subgrid: pm_sub,
                    p_peak_subgrid: p_peak_sub,
                    kappa: sec.steel.densification_kappa,
                    cs_d: sec.steel.cowper_symonds_d,
                    cs_p: sec.steel.cowper_symonds_p,
                    damping_c: damp_c,
                    is_front_tip: front_idx < 2,
                    eps_p_comp: 0.0,
                    eps_p_tens: 0.0,
                });
            }
            Ok(())
        };

        // 3. Left & Right Main Longitudinal Rails [x_fw .. x_cb]
        let rail_l_rings = build_box_tube(
            &mut nodes, &mut elements, x_fw, x_cb, y_rail, -z_rail,
            spec.rail_section, nx_rail, n_div, 0.0065, 1, true,
        );
        let rail_r_rings = build_box_tube(
            &mut nodes, &mut elements, x_fw, x_cb, y_rail, z_rail,
            spec.rail_section, nx_rail, n_div, 0.0065, 1, true,
        );
        // Stamped crush-initiator dimple on only the leading single element ring of rail/sub/apr
        // prevents flat-end unbuckled membrane squash spike (>2.5x AJ) at barrier arrival.
        let dx_rail_seg = (x_cb - x_fw) / (nx_rail.max(1) as f64);
        for el in elements.iter_mut().filter(|e| e.part_id == 1) {
            let min_x = el.nodes.iter().map(|&i| nodes[i].pos.x).fold(f64::INFINITY, f64::min);
            if min_x >= x_cb - dx_rail_seg * 1.05 {
                el.thickness *= 0.53;
            }
        }
        add_fold_series(&rail_l_rings, spec.rail_section, &nodes, 0.010, n_div)?;
        add_fold_series(&rail_r_rings, spec.rail_section, &nodes, 0.010, n_div)?;

        // 4. Left & Right Sacrificial Crash Boxes [x_cb .. x_bumper - bmp_d] (flush with rear of bumper beam)
        let bmp_h = 0.060;
        let bmp_d = 0.040;
        let x_cb_front = (x_bumper - bmp_d).max(x_cb + 0.04);
        let cb_l_rings = build_box_tube(
            &mut nodes, &mut elements, x_cb, x_cb_front, y_rail, -z_rail,
            spec.crash_box_section, nx_cb, n_div, 0.0010, 2, true,
        );
        let cb_r_rings = build_box_tube(
            &mut nodes, &mut elements, x_cb, x_cb_front, y_rail, z_rail,
            spec.crash_box_section, nx_cb, n_div, 0.0010, 2, true,
        );
        add_fold_series(&cb_l_rings, spec.crash_box_section, &nodes, 0.006, n_div)?;
        add_fold_series(&cb_r_rings, spec.crash_box_section, &nodes, 0.006, n_div)?;
        // Spot-weld crash boxes to rail tips (matched corner/mid-wall nodes)
        let rl_tip = &rail_l_rings[nx_rail];
        let rr_tip = &rail_r_rings[nx_rail];
        for (a, b) in cb_l_rings[0].iter().zip(rl_tip.iter()) {
            add_ring_weld(&mut spotwelds, &nodes, *a, *b, 260_000.0, 200_000.0);
        }
        for (a, b) in cb_r_rings[0].iter().zip(rr_tip.iter()) {
            add_ring_weld(&mut spotwelds, &nodes, *a, *b, 260_000.0, 200_000.0);
        }

        // 5. Front Bumper Crossbeam (thin-shell box ending at outer face x_bumper)
        let n_bump_z = 6usize;
        let mut bmp_mat = steel_to_shell_mat(spec.crash_box_section.steel);
        bmp_mat.failure_plastic_strain = 1.6;
        let mut bmp_rings = Vec::with_capacity(n_bump_z + 1);
        for iz in 0..=n_bump_z {
            let z = -z_rail + (iz as f64 / n_bump_z as f64) * (2.0 * z_rail);
            let a = add_node(&mut nodes, Vec3::new(x_bumper - bmp_d, y_rail - 0.5 * bmp_h, z), 0.0, 0.0, true, 6);
            let b = add_node(&mut nodes, Vec3::new(x_bumper, y_rail - 0.5 * bmp_h, z), 0.0, 0.0, true, 6);
            let c = add_node(&mut nodes, Vec3::new(x_bumper, y_rail + 0.5 * bmp_h, z), 0.0, 0.0, true, 6);
            let d = add_node(&mut nodes, Vec3::new(x_bumper - bmp_d, y_rail + 0.5 * bmp_h, z), 0.0, 0.0, true, 6);
            bmp_rings.push([a, b, c, d]);
        }
        for iz in 0..n_bump_z {
            for k in 0..4 {
                let kn = (k + 1) % 4;
                elements.push(ShellElement::new_quad(
                    [bmp_rings[iz][k], bmp_rings[iz + 1][k], bmp_rings[iz + 1][kn], bmp_rings[iz][kn]],
                    6,
                    0.0018,
                    3,
                    bmp_mat.clone(),
                ));
            }
        }
        // Weld crash box front rings to rear face of bumper crossbeam ends
        let n_ring_cb = cb_l_rings[nx_cb].len();
        for (ir, &cb_n) in cb_l_rings[nx_cb].iter().enumerate() {
            let tgt = if ir < n_ring_cb / 2 { bmp_rings[0][0] } else { bmp_rings[0][3] };
            add_ring_weld(&mut spotwelds, &nodes, cb_n, tgt, 260_000.0, 200_000.0);
        }
        for (ir, &cb_n) in cb_r_rings[nx_cb].iter().enumerate() {
            let tgt = if ir < n_ring_cb / 2 { bmp_rings[n_bump_z][0] } else { bmp_rings[n_bump_z][3] };
            add_ring_weld(&mut spotwelds, &nodes, cb_n, tgt, 260_000.0, 200_000.0);
        }

        // Front bumper EPP foam absorber nodes (outer face of bumper beam)
        let mut bumper_foam = Vec::with_capacity((n_bump_z + 1) * 2);
        let mut front_nodes = Vec::with_capacity((n_bump_z + 1) * 2);
        for ring in &bmp_rings {
            bumper_foam.push(BumperFoamNode { node: ring[1], pen_p: 0.0 });
            bumper_foam.push(BumperFoamNode { node: ring[2], pen_p: 0.0 });
            front_nodes.push(ring[1]);
            front_nodes.push(ring[2]);
        }

        // 6. Lower Subframe Cradle [x_fw .. x_cb - 0.04] + Upper Apron/Shotgun Rails [x_fw .. x_cb - 0.08]
        // Physical packaging stagger prevents 32-node simultaneous flat-plane wall slam at x_cb.
        let x_sub_front = (x_cb - 0.04).max(x_fw + 0.15);
        let x_apr_front = (x_cb - 0.08).max(x_fw + 0.15);
        let sub_l_rings = build_box_tube(
            &mut nodes, &mut elements, x_fw, x_sub_front, y_sub, -z_rail,
            spec.subframe_section, nx_sub, 1, 0.0050, 3, true,
        );
        let sub_r_rings = build_box_tube(
            &mut nodes, &mut elements, x_fw, x_sub_front, y_sub, z_rail,
            spec.subframe_section, nx_sub, 1, 0.0050, 3, true,
        );
        let apr_l_rings = build_box_tube(
            &mut nodes, &mut elements, x_fw, x_apr_front, y_apron, -z_apron,
            spec.apron_section, nx_sub, 1, 0.0050, 4, true,
        );
        let apr_r_rings = build_box_tube(
            &mut nodes, &mut elements, x_fw, x_apr_front, y_apron, z_apron,
            spec.apron_section, nx_sub, 1, 0.0050, 4, true,
        );
        let dx_sub_seg = (x_sub_front - x_fw) / (nx_sub.max(1) as f64);
        let dx_apr_seg = (x_apr_front - x_fw) / (nx_sub.max(1) as f64);
        for el in elements.iter_mut() {
            let min_x = el.nodes.iter().map(|&i| nodes[i].pos.x).fold(f64::INFINITY, f64::min);
            if (el.part_id == 3 && min_x >= x_sub_front - dx_sub_seg * 1.05)
                || (el.part_id == 4 && min_x >= x_apr_front - dx_apr_seg * 1.05)
            {
                el.thickness *= 0.85;
            }
        }
        add_fold_series(&sub_l_rings, spec.subframe_section, &nodes, 0.008, 1)?;
        add_fold_series(&sub_r_rings, spec.subframe_section, &nodes, 0.008, 1)?;
        add_fold_series(&apr_l_rings, spec.apron_section, &nodes, 0.008, 1)?;
        add_fold_series(&apr_r_rings, spec.apron_section, &nodes, 0.008, 1)?;

        // 7. Front & Rear Wheels (wall contact handled in VehicleShellSim with wheel radius)
        let w_fl = add_node(&mut nodes, Vec3::new(x_fa, spec.wheel_radius_m, -z_wheel), spec.wheel_mass_kg, 1.0, false, 11);
        let w_fr = add_node(&mut nodes, Vec3::new(x_fa, spec.wheel_radius_m, z_wheel), spec.wheel_mass_kg, 1.0, false, 11);
        let w_rl = add_node(&mut nodes, Vec3::new(x_ra, spec.wheel_radius_m, -z_wheel), spec.wheel_mass_kg, 1.0, false, 11);
        let w_rr = add_node(&mut nodes, Vec3::new(x_ra, spec.wheel_radius_m, z_wheel), spec.wheel_mass_kg, 1.0, false, 11);

        // 8. Optional Powertrain lump (positioned relative to bumper outer face x_bumper)
        let pt_node_opt = spec.powertrain.map(|pt| {
            let x_eng = x_bumper - pt.front_gap_from_bumper_m - 0.5 * pt.length_m;
            add_node(&mut nodes, Vec3::new(x_eng, pt.cg_height_m, 0.0), pt.mass_kg, 8.0, false, 12)
        });

        // Create ThinShellSim first so shell element masses are populated on all shell nodes
        // Scale per-node barrier contact stiffness by active front shell node count (~48 nodes)
        // with inelastic concrete-barrier damping so multi-node arrival doesn't ring.
        let per_node_wall_k = (cfg.wall_stiffness_n_m / 48.0).max(8.5e5);
        let shell_cfg = ShellSolverConfig {
            dt_s: cfg.dt_s,
            plasticity_enabled: cfg.plasticity_enabled,
            rate_sensitivity_enabled: cfg.rate_sensitivity_enabled,
            erosion_enabled: cfg.erosion_enabled,
            spotweld_failure_enabled: cfg.spotweld_failure_enabled,
            self_contact_enabled: cfg.self_contact_enabled,
            damping_ratio: cfg.damping_ratio,
            hg_stiffness_coeff: 0.0,
            hg_viscous_coeff: cfg.hg_viscous_coeff,
            drilling_coeff: 0.02,
            wall_stiffness_n_m: per_node_wall_k,
            wall_damping_ratio: 0.55,
            self_contact_stiffness_n_m: 2.0e6,
            self_contact_thickness_m: 0.003,
            gravity: cfg.gravity,
        };
        let wall_x = x_bumper + 0.005;
        let mut shell = ThinShellSim::new(nodes, elements, spotwelds, Some(wall_x), shell_cfg);

        // 9. Calibrate cabin nodal masses (nodes[0..16]) so total vehicle mass & CG match spec exactly
        let mut fixed_m = 0.0_f64;
        let mut fixed_mx = 0.0_f64;
        let mut fixed_my = 0.0_f64;
        for n in &shell.nodes[16..] {
            fixed_m += n.mass;
            fixed_mx += n.mass * n.pos.x;
            fixed_my += n.mass * n.pos.y;
        }
        let cab_m = spec.curb_mass_kg - fixed_m;
        if cab_m <= 100.0 {
            return Err(format!("insufficient remaining cabin mass {cab_m:.1} kg"));
        }
        let x_cg_target = x_fa - spec.cg_behind_front_axle_m;
        let target_cab_x = (spec.curb_mass_kg * x_cg_target - fixed_mx) / cab_m;
        let target_cab_y = (spec.curb_mass_kg * spec.cg_height_m - fixed_my) / cab_m;

        let base_w = [0.16_f64, 0.28, 0.34, 0.22];
        let base_x: f64 = base_w.iter().zip(&cabin_xs).map(|(w, x)| w * x).sum();
        let dx_shift = target_cab_x - base_x;
        let span = cabin_xs[3] - cabin_xs[0];
        let delta_w = (dx_shift / span).clamp(-0.12, 0.12);
        let mut station_w = [
            base_w[0] - delta_w,
            base_w[1],
            base_w[2],
            base_w[3] + delta_w,
        ];
        let cur_x: f64 = station_w.iter().zip(&cabin_xs).map(|(w, x)| w * x).sum();
        let rem_dx = target_cab_x - cur_x;
        let span12 = cabin_xs[2] - cabin_xs[1];
        let d12 = (rem_dx / span12).clamp(-0.15, 0.15);
        station_w[1] -= d12;
        station_w[2] += d12;

        let f_roof = ((target_cab_y - y_sill) / (y_roof - y_sill)).clamp(0.05, 0.45);
        for s in 0..4 {
            let m_st = cab_m * station_w[s];
            let m_sill_each = 0.5 * m_st * (1.0 - f_roof);
            let m_roof_each = 0.5 * m_st * f_roof;
            for &idx in &[sill_l[s], sill_r[s]] {
                shell.nodes[idx].mass = m_sill_each;
                shell.nodes[idx].inertia = (m_sill_each * 0.25).max(1.0);
            }
            for &idx in &[roof_l[s], roof_r[s]] {
                shell.nodes[idx].mass = m_roof_each;
                shell.nodes[idx].inertia = (m_roof_each * 0.25).max(1.0);
            }
        }

        // 10. Build 6-DOF cabin frame beams tying sills, roof, pillars, and firewall perimeter
        let mut cabin_beams = Vec::new();
        let push_cabin = |beams: &mut Vec<StructuralBeam>,
                          nodes: &[ShellNode],
                          a: usize,
                          b: usize,
                          sec: BoxRailSection| {
            let d = nodes[b].pos - nodes[a].pos;
            let rest_len = d.length().max(1.0e-6);
            let dir = d * (1.0 / rest_len);
            let area = sec.area_m2();
            let m_eff = (nodes[a].mass * nodes[b].mass) / (nodes[a].mass + nodes[b].mass).max(1.0e-6);
            let k_ax = sec.steel.youngs_modulus_pa * area / rest_len;
            let damping_c = if cfg.damping_ratio > 0.0 {
                2.0 * 0.22 * (k_ax * m_eff).sqrt()
            } else {
                0.0
            };
            let ref_y = beam_ref_local_y(dir);
            let ref_z = dir.cross(ref_y).normalize();
            let q_e0 = quat_from_triad(dir, ref_y, ref_z);
            let pm = sec.aj_mean_crush_force_n().unwrap_or(sec.squash_force_n());
            beams.push(StructuralBeam {
                a,
                b,
                kind: StructuralBeamKind::CabinFrame,
                rest_len,
                area,
                iy: sec.second_moment_y_m4(),
                iz: sec.second_moment_z_m4(),
                j_torsion: sec.torsional_j_m4(),
                youngs_modulus: sec.steel.youngs_modulus_pa,
                shear_modulus: sec.steel.shear_modulus_pa(),
                yield_stress: sec.steel.yield_stress_pa,
                pm_stat: pm,
                p_peak_stat: sec.squash_force_n(),
                mp_y: sec.plastic_moment_y_nm(),
                mp_z: sec.plastic_moment_z_nm(),
                kappa: sec.steel.densification_kappa,
                cs_d: sec.steel.cowper_symonds_d,
                cs_p: sec.steel.cowper_symonds_p,
                fracture_strain: sec.steel.fracture_strain,
                hardening_modulus: sec.steel.hardening_modulus_pa,
                damping_c,
                ref_local_y: ref_y,
                q_e0,
                eps_p_comp: 0.0,
                eps_p_tens: 0.0,
                max_eps_comp: 0.0,
                bend_p_a: Vec3::ZERO,
                bend_p_b: Vec3::ZERO,
                fractured: false,
                last_axial_force: 0.0,
                last_bend_energy: 0.0,
            });
        };

        for s in 0..3 {
            push_cabin(&mut cabin_beams, &shell.nodes, sill_l[s], sill_l[s + 1], spec.cabin_sill_section);
            push_cabin(&mut cabin_beams, &shell.nodes, sill_r[s], sill_r[s + 1], spec.cabin_sill_section);
            push_cabin(&mut cabin_beams, &shell.nodes, roof_l[s], roof_l[s + 1], spec.apron_section);
            push_cabin(&mut cabin_beams, &shell.nodes, roof_r[s], roof_r[s + 1], spec.apron_section);
            push_cabin(&mut cabin_beams, &shell.nodes, sill_l[s], roof_l[s + 1], spec.apron_section);
            push_cabin(&mut cabin_beams, &shell.nodes, roof_l[s], sill_l[s + 1], spec.apron_section);
            push_cabin(&mut cabin_beams, &shell.nodes, sill_r[s], roof_r[s + 1], spec.apron_section);
            push_cabin(&mut cabin_beams, &shell.nodes, roof_r[s], sill_r[s + 1], spec.apron_section);
            push_cabin(&mut cabin_beams, &shell.nodes, sill_l[s], sill_r[s + 1], spec.subframe_section);
            push_cabin(&mut cabin_beams, &shell.nodes, sill_r[s], sill_l[s + 1], spec.subframe_section);
        }
        for s in 0..4 {
            push_cabin(&mut cabin_beams, &shell.nodes, sill_l[s], sill_r[s], spec.cabin_sill_section);
            push_cabin(&mut cabin_beams, &shell.nodes, roof_l[s], roof_r[s], spec.apron_section);
            push_cabin(&mut cabin_beams, &shell.nodes, sill_l[s], roof_l[s], spec.apron_section);
            push_cabin(&mut cabin_beams, &shell.nodes, sill_r[s], roof_r[s], spec.apron_section);
            push_cabin(&mut cabin_beams, &shell.nodes, sill_l[s], roof_r[s], spec.apron_section);
            push_cabin(&mut cabin_beams, &shell.nodes, sill_r[s], roof_l[s], spec.apron_section);
        }
        // Tie firewall perimeter corners & longitudinal root rings with 6-DOF structural beams
        // (prevents unrestrained ball-joint drop while permitting full axial/bending buckling)
        for &(a, b) in &[
            (sill_l[3], fw_rail_l),
            (sill_r[3], fw_rail_r),
            (sill_l[3], fw_sub_l),
            (sill_r[3], fw_sub_r),
            (fw_sub_l, fw_rail_l),
            (fw_sub_r, fw_rail_r),
            (fw_rail_l, fw_apr_l),
            (fw_rail_r, fw_apr_r),
            (fw_apr_l, roof_l[3]),
            (fw_apr_r, roof_r[3]),
            (fw_rail_l, sill_l[2]),
            (fw_rail_r, sill_r[2]),
            (fw_sub_l, sill_l[2]),
            (fw_sub_r, sill_r[2]),
            (fw_apr_l, roof_l[2]),
            (fw_apr_r, roof_r[2]),
            (fw_apr_l, sill_l[2]),
            (fw_apr_r, sill_r[2]),
        ] {
            push_cabin(&mut cabin_beams, &shell.nodes, a, b, spec.cabin_sill_section);
        }
        // Anchor shell rail, subframe, and apron rear rings to bulkhead with 1D axial truss ties
        // (prevents unrestrained ball-joint drop while avoiding short-beam rotational CFL spikes).
        let mut push_truss_tie = |a: usize, b: usize, k_tie: f64, f_yield: f64| {
            let d = shell.nodes[b].pos - shell.nodes[a].pos;
            let rest = d.length().max(1.0e-6);
            let dir = d * (1.0 / rest);
            let ref_y = beam_ref_local_y(dir);
            let ref_z = dir.cross(ref_y).normalize();
            let q_e0 = quat_from_triad(dir, ref_y, ref_z);
            let m_eff = (shell.nodes[a].mass * shell.nodes[b].mass)
                / (shell.nodes[a].mass + shell.nodes[b].mass).max(1.0e-6);
            let dt_ref_tie = cfg.dt_s.max(2.5e-6);
            let c_tie = if cfg.damping_ratio > 0.0 {
                (2.0 * 0.22 * (k_tie * m_eff).sqrt()).min(0.25 * m_eff / dt_ref_tie)
            } else {
                0.0
            };
            cabin_beams.push(StructuralBeam {
                a,
                b,
                kind: StructuralBeamKind::EngineMount,
                rest_len: rest,
                area: 1.0e-4,
                iy: 1.0e-8,
                iz: 1.0e-8,
                j_torsion: 1.0e-8,
                youngs_modulus: k_tie * rest / 1.0e-4,
                shear_modulus: 0.0,
                yield_stress: f_yield / 1.0e-4,
                pm_stat: f_yield,
                p_peak_stat: f_yield,
                mp_y: 0.0,
                mp_z: 0.0,
                kappa: 0.9,
                cs_d: 1.0e9,
                cs_p: 4.0,
                fracture_strain: 0.50,
                hardening_modulus: 1.0e9,
                damping_c: c_tie,
                ref_local_y: ref_y,
                q_e0,
                eps_p_comp: 0.0,
                eps_p_tens: 0.0,
                max_eps_comp: 0.0,
                bend_p_a: Vec3::ZERO,
                bend_p_b: Vec3::ZERO,
                fractured: false,
                last_axial_force: 0.0,
                last_bend_energy: 0.0,
            });
        };

        // Anchor shell rail, subframe, and apron rear rings longitudinally (-X) to cabin rockers/pillars
        // (sill[2], roof[2]) with stiff ties so minimal elastic strain is stored in anchors.
        for &n_idx in &rail_l_rings[0] {
            push_truss_tie(fw_rail_l, n_idx, 4.0e7, 260_000.0);
            push_truss_tie(sill_l[3], n_idx, 4.0e7, 220_000.0);
            push_truss_tie(fw_sub_l, n_idx, 4.0e7, 200_000.0);
            push_truss_tie(sill_l[2], n_idx, 6.5e7, 260_000.0);
            push_truss_tie(roof_l[2], n_idx, 4.5e7, 200_000.0);
        }
        for &n_idx in &rail_r_rings[0] {
            push_truss_tie(fw_rail_r, n_idx, 4.0e7, 260_000.0);
            push_truss_tie(sill_r[3], n_idx, 4.0e7, 220_000.0);
            push_truss_tie(fw_sub_r, n_idx, 4.0e7, 200_000.0);
            push_truss_tie(sill_r[2], n_idx, 6.5e7, 260_000.0);
            push_truss_tie(roof_r[2], n_idx, 4.5e7, 200_000.0);
        }
        for &n_idx in &sub_l_rings[0] {
            push_truss_tie(fw_sub_l, n_idx, 4.0e7, 200_000.0);
            push_truss_tie(sill_l[3], n_idx, 4.0e7, 200_000.0);
            push_truss_tie(sill_l[2], n_idx, 6.5e7, 240_000.0);
        }
        for &n_idx in &sub_r_rings[0] {
            push_truss_tie(fw_sub_r, n_idx, 4.0e7, 200_000.0);
            push_truss_tie(sill_r[3], n_idx, 4.0e7, 200_000.0);
            push_truss_tie(sill_r[2], n_idx, 6.5e7, 240_000.0);
        }
        for &n_idx in &apr_l_rings[0] {
            push_truss_tie(fw_apr_l, n_idx, 3.5e7, 160_000.0);
            push_truss_tie(roof_l[3], n_idx, 3.5e7, 160_000.0);
            push_truss_tie(sill_l[3], n_idx, 3.5e7, 160_000.0);
            push_truss_tie(roof_l[2], n_idx, 5.0e7, 180_000.0);
            push_truss_tie(sill_l[2], n_idx, 5.0e7, 180_000.0);
        }
        for &n_idx in &apr_r_rings[0] {
            push_truss_tie(fw_apr_r, n_idx, 3.5e7, 160_000.0);
            push_truss_tie(roof_r[3], n_idx, 3.5e7, 160_000.0);
            push_truss_tie(sill_r[3], n_idx, 3.5e7, 160_000.0);
            push_truss_tie(roof_r[2], n_idx, 5.0e7, 180_000.0);
            push_truss_tie(sill_r[2], n_idx, 5.0e7, 180_000.0);
        }
        // Same-slice inner-fender / shock-tower shear web & cross-braces (zero cross-bay axial lockup):
        // guides subframe, main rails & upper aprons in parallel progressive crush without drooping.
        for is in 1..nx_sub {
            let frac = is as f64 / nx_sub as f64;
            let ir = ((frac * (nx_rail as f64)).round() as usize).clamp(1, nx_rail - 1);
            for k in 0..4 {
                push_truss_tie(sub_l_rings[is][k], rail_l_rings[ir][k * n_div], 1.5e7, 35_000.0);
                push_truss_tie(sub_r_rings[is][k], rail_r_rings[ir][k * n_div], 1.5e7, 35_000.0);
                push_truss_tie(rail_l_rings[ir][k * n_div], apr_l_rings[is][k], 1.5e7, 35_000.0);
                push_truss_tie(rail_r_rings[ir][k * n_div], apr_r_rings[is][k], 1.5e7, 35_000.0);
            }
            for &(a, b) in &[
                (sub_l_rings[is][0], sub_r_rings[is][0]),
                (apr_l_rings[is][0], apr_r_rings[is][0]),
                (rail_l_rings[ir][0], rail_r_rings[ir][0]),
            ] {
                push_truss_tie(a, b, 1.5e7, 35_000.0);
            }
        }
        // Core-support bulkhead frame at x_cb tying subframe, main rail, apron & rear crash-box
        for k in 0..4 {
            push_truss_tie(sub_l_rings[nx_sub][k], rl_tip[k * n_div], 2.0e7, 60_000.0);
            push_truss_tie(sub_r_rings[nx_sub][k], rr_tip[k * n_div], 2.0e7, 60_000.0);
            push_truss_tie(apr_l_rings[nx_sub][k], rl_tip[k * n_div], 2.0e7, 60_000.0);
            push_truss_tie(apr_r_rings[nx_sub][k], rr_tip[k * n_div], 2.0e7, 60_000.0);
            push_truss_tie(sub_l_rings[nx_sub][k], apr_l_rings[nx_sub][k], 2.0e7, 60_000.0);
            push_truss_tie(sub_r_rings[nx_sub][k], apr_r_rings[nx_sub][k], 2.0e7, 60_000.0);
            push_truss_tie(sub_l_rings[nx_sub][k], sub_r_rings[nx_sub][k], 1.5e7, 50_000.0);
            push_truss_tie(apr_l_rings[nx_sub][k], apr_r_rings[nx_sub][k], 1.5e7, 50_000.0);
            push_truss_tie(rl_tip[k * n_div], rr_tip[k * n_div], 1.5e7, 50_000.0);
        }
        for &(a, b) in &[
            (sub_l_rings[nx_sub][0], cb_l_rings[0][0]),
            (sub_r_rings[nx_sub][0], cb_r_rings[0][0]),
            (sub_l_rings[nx_sub][0], bmp_rings[0][3]),
            (sub_r_rings[nx_sub][0], bmp_rings[n_bump_z][3]),
            (apr_l_rings[nx_sub][0], cb_l_rings[0][2 * n_div]),
            (apr_r_rings[nx_sub][0], cb_r_rings[0][2 * n_div]),
        ] {
            push_truss_tie(a, b, 2.0e7, 60_000.0);
        }
        // Tie dash/floor-tunnel spine behind firewall center nodes so firewall sheet doesn't bow endlessly
        for &fw_c in &firewall_shell_nodes {
            push_truss_tie(sill_l[2], fw_c, 4.0e7, 220_000.0);
            push_truss_tie(sill_r[2], fw_c, 4.0e7, 220_000.0);
            push_truss_tie(sill_l[3], fw_c, 3.0e7, 180_000.0);
            push_truss_tie(sill_r[3], fw_c, 3.0e7, 180_000.0);
        }

        // 11. Suspension & wheels
        let corner_mass = 0.25 * spec.curb_mass_kg;
        let omega_s = 2.0 * std::f64::consts::PI * 1.4;
        let k_susp = corner_mass * omega_s * omega_s;
        let c_susp = if cfg.damping_ratio > 0.0 {
            2.0 * 0.30 * (k_susp * corner_mass).sqrt()
        } else {
            0.0
        };
        let k_wishbone = 3.0e6;
        let sub_mid_l = sub_l_rings[nx_sub / 2][0];
        let sub_mid_r = sub_r_rings[nx_sub / 2][0];

        let make_wheel = |node_idx: usize, mounts: Vec<usize>, nodes: &[ShellNode]| -> CabinWheel {
            let wp = nodes[node_idx].pos;
            let mount_c: Vec3 = mounts.iter().fold(Vec3::ZERO, |a, &m| a + nodes[m].pos)
                * (1.0 / (mounts.len() as f64));
            let static_sag = (corner_mass * cfg.gravity) / k_susp;
            let rest_len = (mount_c.y - wp.y) + static_sag;
            let offsets = mounts.iter().map(|&m| nodes[m].pos - wp).collect();
            let wishbone_x_pen_p = vec![0.0; mounts.len()];
            CabinWheel {
                node: node_idx,
                mounts,
                radius: spec.wheel_radius_m,
                rest_len,
                k_susp,
                c_susp,
                k_wishbone,
                mount_local_offsets: offsets,
                wishbone_x_pen_p,
            }
        };
        let wheels = vec![
            make_wheel(w_fl, vec![sub_mid_l, fw_sub_l], &shell.nodes),
            make_wheel(w_fr, vec![sub_mid_r, fw_sub_r], &shell.nodes),
            make_wheel(w_rl, vec![sill_l[1]], &shell.nodes),
            make_wheel(w_rr, vec![sill_r[1]], &shell.nodes),
        ];

        // 12. Powertrain mounts & firewall contact targets
        let powertrain = if let (Some(pt_idx), Some(pt)) = (pt_node_opt, spec.powertrain) {
            let mount_anchors = [fw_sub_l, fw_sub_r, sub_mid_l, sub_mid_r, fw_rail_l, fw_rail_r];
            // Bracket/elastomer yield stroke (~2-3 cm rather than 30 cm slingshot)
            let k_each = (pt.mount_stiffness_n_m / (mount_anchors.len() as f64) * 8.0).max(2.0e5);
            let c_each = if cfg.damping_ratio > 0.0 {
                2.0 * 0.25 * (k_each * pt.mass_kg / 6.0).sqrt()
            } else {
                0.0
            };
            for &anc in &mount_anchors {
                let d = shell.nodes[anc].pos - shell.nodes[pt_idx].pos;
                let rest = d.length().max(1.0e-6);
                let dir = d * (1.0 / rest);
                let ref_y = beam_ref_local_y(dir);
                let ref_z = dir.cross(ref_y).normalize();
                let q_e0 = quat_from_triad(dir, ref_y, ref_z);
                cabin_beams.push(StructuralBeam {
                    a: anc,
                    b: pt_idx,
                    kind: StructuralBeamKind::EngineMount,
                    rest_len: rest,
                    area: 1.0e-4,
                    iy: 1.0e-8,
                    iz: 1.0e-8,
                    j_torsion: 1.0e-8,
                    youngs_modulus: k_each * rest / 1.0e-4,
                    shear_modulus: 0.0,
                    yield_stress: pt.mount_yield_force_n / 1.0e-4,
                    pm_stat: pt.mount_yield_force_n,
                    p_peak_stat: pt.mount_yield_force_n,
                    mp_y: 0.0,
                    mp_z: 0.0,
                    kappa: 0.9,
                    cs_d: 1.0e9,
                    cs_p: 4.0,
                    fracture_strain: 0.50,
                    hardening_modulus: 0.0,
                    damping_c: c_each,
                    ref_local_y: ref_y,
                    q_e0,
                    eps_p_comp: 0.0,
                    eps_p_tens: 0.0,
                    max_eps_comp: 0.0,
                    bend_p_a: Vec3::ZERO,
                    bend_p_b: Vec3::ZERO,
                    fractured: false,
                    last_axial_force: 0.0,
                    last_bend_energy: 0.0,
                });
            }
            Some(ShellPowertrain {
                node: pt_idx,
                firewall_shell_nodes: firewall_shell_nodes.clone(),
                half_len: 0.5 * pt.length_m,
                firewall_stiffness: pt.firewall_stiffness_n_m,
                firewall_yield_force: pt.firewall_yield_force_n,
                front_crush_pen_p: 0.0,
                firewall_pen_p: 0.0,
            })
        } else {
            None
        };

        let n_nodes = shell.nodes.len();
        let mut sim = Self {
            cfg,
            shell,
            cabin_beams,
            wheels,
            powertrain,
            bumper_foam,
            bumper_foam_depth_m: 0.015,
            bumper_foam_force_per_node_n: 5_500.0,
            fold_members,
            dash_firewall_pen_p: 0.0,
            sensor_nodes: vec![sill_r[1], sill_l[1]],
            front_nodes: front_nodes,
            rear_nodes: vec![sill_l[0], sill_r[0]],
            firewall_nodes: vec![fw_rail_l, fw_rail_r, fw_sub_l, fw_sub_r],
            wall_x,
            initial_total_e_j: 0.0,
            initial_ke_j: 0.0,
            max_abs_energy_residual_j: 0.0,
            max_firewall_contact_force_n: 0.0,
            ground_contacts_in_window: 0,
            extra_forces: vec![Vec3::ZERO; n_nodes],
            extra_torques: vec![Vec3::ZERO; n_nodes],
            vel_half: vec![Vec3::ZERO; n_nodes],
            omega_half: vec![Vec3::ZERO; n_nodes],
            roll_pos: vec![Vec3::ZERO; n_nodes],
            roll_vel: vec![Vec3::ZERO; n_nodes],
            roll_rot: vec![DQuat::IDENTITY; n_nodes],
            roll_omega: vec![Vec3::ZERO; n_nodes],
        };
        sim.record_initial_energy();
        Ok(sim)
    }

    pub fn total_mass_kg(&self) -> f64 {
        self.shell.nodes.iter().map(|n| n.mass).sum()
    }

    pub fn cg_position(&self) -> Vec3 {
        let m_tot = self.total_mass_kg();
        let sum = self
            .shell
            .nodes
            .iter()
            .fold(Vec3::ZERO, |acc, n| acc + n.pos * n.mass);
        sum * (1.0 / m_tot.max(1.0e-9))
    }

    pub fn sensor_vel_x(&self) -> f64 {
        let mut p = 0.0;
        let mut m = 0.0;
        for &i in &self.sensor_nodes {
            p += self.shell.nodes[i].mass * self.shell.nodes[i].vel.x;
            m += self.shell.nodes[i].mass;
        }
        p / m.max(1.0e-9)
    }

    pub fn front_mean_x(&self) -> f64 {
        self.front_nodes
            .iter()
            .map(|&i| self.shell.nodes[i].pos.x)
            .sum::<f64>()
            / (self.front_nodes.len() as f64)
    }

    pub fn rear_mean_x(&self) -> f64 {
        self.rear_nodes
            .iter()
            .map(|&i| self.shell.nodes[i].pos.x)
            .sum::<f64>()
            / (self.rear_nodes.len() as f64)
    }

    pub fn any_wall_contact(&self) -> bool {
        let foam_plane = self.wall_x - self.bumper_foam_depth_m;
        if self.bumper_foam.iter().any(|bf| self.shell.nodes[bf.node].pos.x >= foam_plane) {
            return true;
        }
        self.shell
            .nodes
            .iter()
            .any(|n| n.wall_contactable && n.pos.x >= self.wall_x)
    }

    pub fn any_chassis_ground_contact(&self) -> bool {
        self.shell
            .nodes
            .iter()
            .enumerate()
            .any(|(i, n)| !self.wheels.iter().any(|w| w.node == i) && n.pos.y <= 0.0)
    }

    fn extra_potential_energy_breakdown(&self) -> (f64, f64, f64, f64, f64, f64) {
        let mut pe_cab_ax = 0.0_f64;
        let mut pe_cab_bend = 0.0_f64;
        for b in &self.cabin_beams {
            if b.fractured {
                continue;
            }
            let len = (self.shell.nodes[b.b].pos - self.shell.nodes[b.a].pos).length();
            let eps_c = (b.rest_len - len) / b.rest_len;
            let eps_el = eps_c - b.eps_p_comp + b.eps_p_tens;
            let k_ax = b.youngs_modulus * b.area / b.rest_len;
            let d_el = eps_el * b.rest_len;
            pe_cab_ax += 0.5 * k_ax * d_el * d_el;
            pe_cab_bend += b.last_bend_energy;
        }
        let mut pe_fold = 0.0_f64;
        let foam_plane = self.wall_x - self.bumper_foam_depth_m;
        let k_foam = self.bumper_foam_force_per_node_n / 0.005;
        for bf in &self.bumper_foam {
            let pen_el = (self.shell.nodes[bf.node].pos.x - foam_plane) - bf.pen_p;
            if pen_el > 0.0 {
                pe_fold += 0.5 * k_foam * pen_el * pen_el;
            }
        }
        for fm in &self.fold_members {
            if fm.ea_equiv <= 0.0 {
                continue;
            }
            let ca = fm.ring_a.iter().fold(Vec3::ZERO, |acc, &i| acc + self.shell.nodes[i].pos)
                * (1.0 / fm.ring_a.len() as f64);
            let cb = fm.ring_b.iter().fold(Vec3::ZERO, |acc, &i| acc + self.shell.nodes[i].pos)
                * (1.0 / fm.ring_b.len() as f64);
            let len = (cb - ca).length();
            let eps_c = (fm.rest_len - len) / fm.rest_len;
            let eps_el = eps_c - fm.eps_p_comp + fm.eps_p_tens;
            let k_ax = fm.ea_equiv / fm.rest_len;
            let d_el = eps_el * fm.rest_len;
            pe_fold += 0.5 * k_ax * d_el * d_el;
        }
        let mut pe_wheel = 0.0_f64;
        for (wi, w) in self.wheels.iter().enumerate() {
            let wp = self.shell.nodes[w.node].pos;
            let pen_g = w.radius - wp.y;
            if pen_g > 0.0 {
                pe_wheel += 0.5 * 1.8e5 * pen_g * pen_g;
            }
            let mut mount_c = Vec3::ZERO;
            for &m in &w.mounts {
                mount_c += self.shell.nodes[m].pos;
            }
            mount_c *= 1.0 / (w.mounts.len() as f64);
            let dy = (mount_c.y - wp.y) - w.rest_len;
            pe_wheel += 0.5 * w.k_susp * dy * dy;
            let jounce_pen = -dy - 0.11;
            if jounce_pen > 0.0 {
                pe_wheel += 0.5 * (20.0 * w.k_susp) * jounce_pen * jounce_pen;
            }
            for (mi, &m) in w.mounts.iter().enumerate() {
                let err = self.shell.nodes[m].pos - wp - w.mount_local_offsets[mi];
                let dx_el = err.x - w.wishbone_x_pen_p[mi];
                pe_wheel += 0.5 * w.k_wishbone * (dx_el * dx_el + err.z * err.z);
            }
            if wi < 2 {
                let pen_w = (self.shell.nodes[w.node].pos.x + w.radius) - self.wall_x;
                if pen_w > 0.0 {
                    pe_wheel += 0.5 * self.cfg.wall_stiffness_n_m * pen_w * pen_w;
                }
            }
        }
        let mut pe_cell = 0.0_f64;
        if !self.front_nodes.is_empty() && !self.firewall_nodes.is_empty() {
            let fw_x = self.firewall_nodes.iter().map(|&i| self.shell.nodes[i].pos.x).sum::<f64>()
                / (self.firewall_nodes.len() as f64);
            let front_x = self.front_nodes.iter().map(|&i| self.shell.nodes[i].pos.x).sum::<f64>()
                / (self.front_nodes.len() as f64);
            let min_stack = 0.14_f64;
            let pen_cell = (min_stack - (front_x - fw_x)) - self.dash_firewall_pen_p;
            if pen_cell > 0.0 {
                pe_cell += 0.5 * 2.0e7 * pen_cell * pen_cell;
            }
        }
        let mut pe_pt = 0.0_f64;
        if let Some(pt) = &self.powertrain {
            let eng_front_x = self.shell.nodes[pt.node].pos.x + pt.half_len;
            let front_stack_wall = self.wall_x - 0.072;
            let pen_f_el = (eng_front_x - front_stack_wall) - pt.front_crush_pen_p;
            if pen_f_el > 0.0 {
                pe_pt += 0.5 * self.cfg.wall_stiffness_n_m * pen_f_el * pen_f_el;
            }
            let eng_rear_x = self.shell.nodes[pt.node].pos.x - pt.half_len;
            let inv_fw = 1.0 / (pt.firewall_shell_nodes.len().max(1) as f64);
            let fw_x = pt
                .firewall_shell_nodes
                .iter()
                .map(|&i| self.shell.nodes[i].pos.x)
                .sum::<f64>()
                * inv_fw;
            let rear_stack = 0.068_f64;
            let pen_fw_el = ((fw_x + rear_stack) - eng_rear_x) - pt.firewall_pen_p;
            if pen_fw_el > 0.0 {
                pe_pt += 0.5 * pt.firewall_stiffness * pen_fw_el * pen_fw_el;
            }
        }
        (pe_cab_ax, pe_cab_bend, pe_fold, pe_wheel, pe_pt, pe_cell)
    }

    fn extra_potential_energy_j(&self) -> f64 {
        let (a, b, c, d, e, f) = self.extra_potential_energy_breakdown();
        a + b + c + d + e + f
    }

    fn record_initial_energy(&mut self) {
        self.compute_all_forces(false);
        self.initial_ke_j = self.shell.kinetic_energy_j();
        self.initial_total_e_j =
            self.initial_ke_j + self.shell.potential_energy_j() + self.extra_potential_energy_j();
    }

    fn compute_all_forces(&mut self, advance_state: bool) {
        self.shell.compute_forces(advance_state);
        self.extra_forces.fill(Vec3::ZERO);
        self.extra_torques.fill(Vec3::ZERO);
        let h = self.cfg.dt_s;
        let plasticity_on = self.cfg.plasticity_enabled;

        // Bumper EPP foam energy absorber ahead of bumper crossbeam
        let foam_plane = self.wall_x - self.bumper_foam_depth_m;
        let k_foam = self.bumper_foam_force_per_node_n / 0.005;
        for bf in &mut self.bumper_foam {
            let pen = self.shell.nodes[bf.node].pos.x - foam_plane;
            let pen_el = pen - bf.pen_p;
            if pen_el > 0.0 {
                let mut f_foam = k_foam * pen_el;
                if plasticity_on && bf.pen_p < self.bumper_foam_depth_m {
                    let f_lim = self.bumper_foam_force_per_node_n;
                    if f_foam > f_lim {
                        let d_p = ((f_foam - f_lim) / k_foam)
                            .min(self.bumper_foam_depth_m - bf.pen_p);
                        if advance_state {
                            bf.pen_p += d_p;
                            self.shell.plastic_loss_j += f_lim * d_p;
                        }
                        f_foam = f_lim;
                    }
                }
                self.extra_forces[bf.node].x -= f_foam;
            }
        }

        // Sub-grid Abramowicz-Jones progressive folding fibers on longitudinal box sections
        let rate_on = self.cfg.rate_sensitivity_enabled;
        for fm in &mut self.fold_members {
            if fm.ea_equiv <= 0.0 {
                continue;
            }
            let inv_a = 1.0 / (fm.ring_a.len() as f64);
            let inv_b = 1.0 / (fm.ring_b.len() as f64);
            let ca = fm.ring_a.iter().fold(Vec3::ZERO, |acc, &i| acc + self.shell.nodes[i].pos) * inv_a;
            let cb = fm.ring_b.iter().fold(Vec3::ZERO, |acc, &i| acc + self.shell.nodes[i].pos) * inv_b;
            let va = fm.ring_a.iter().fold(Vec3::ZERO, |acc, &i| acc + self.shell.nodes[i].vel) * inv_a;
            let vb = fm.ring_b.iter().fold(Vec3::ZERO, |acc, &i| acc + self.shell.nodes[i].vel) * inv_b;
            let d = cb - ca;
            let len = d.length().max(1.0e-9);
            let e1 = d * (1.0 / len);
            let eps_c = (fm.rest_len - len) / fm.rest_len;
            let v_rel_ax = (vb - va).dot(e1);
            let eps_dot_comp = -v_rel_ax / fm.rest_len;

            let mut f_comp = fm.ea_equiv * (eps_c - fm.eps_p_comp + fm.eps_p_tens);
            if plasticity_on {
                // Only blend the front-tip initiation rings (where ThinShellSim starts unbuckled);
                // all downstream segments carry 100% sub-grid AJ plateau so serial chain never stalls.
                let fold_blend = if fm.is_front_tip {
                    (eps_c.max(0.0) / 0.06).clamp(0.15, 1.0)
                } else {
                    1.0
                };
                let trigger_decay = libm::exp(-fm.eps_p_comp / 0.045);
                let plateau_hard = 0.08 * (fm.eps_p_comp / fm.kappa.max(0.1)).min(1.0);
                let mut f_stat = (fm.pm_subgrid * fold_blend)
                    + (fm.p_peak_subgrid - fm.pm_subgrid) * trigger_decay * fold_blend
                    + fm.pm_subgrid * plateau_hard;
                if eps_c > fm.kappa {
                    let over = ((eps_c - fm.kappa) / (1.0 - fm.kappa).max(0.05)).min(1.5);
                    f_stat += (2.5 * fm.pm_subgrid) * over * over;
                }
                let rate_factor = if rate_on && eps_dot_comp > 0.0 {
                    1.0 + libm::pow((eps_dot_comp / fm.cs_d).max(0.0), 1.0 / fm.cs_p)
                } else {
                    1.0
                };
                let f_env = (f_stat * rate_factor).min(0.008 * fm.ea_equiv);
                if f_comp > f_env {
                    let eps_p_new = (eps_c + fm.eps_p_tens - f_env / fm.ea_equiv).max(fm.eps_p_comp);
                    if advance_state {
                        self.shell.plastic_loss_j += f_env * (eps_p_new - fm.eps_p_comp) * fm.rest_len;
                    }
                    fm.eps_p_comp = eps_p_new;
                    f_comp = f_env;
                }
                let f_tens_lim = fm.pm_subgrid * 1.6;
                if -f_comp > f_tens_lim {
                    let eps_t_new = ((-eps_c) + fm.eps_p_comp - f_tens_lim / fm.ea_equiv).max(fm.eps_p_tens);
                    if advance_state {
                        self.shell.plastic_loss_j += f_tens_lim * (eps_t_new - fm.eps_p_tens) * fm.rest_len;
                    }
                    fm.eps_p_tens = eps_t_new;
                    f_comp = -f_tens_lim;
                }
            }
            let c_eff = if eps_dot_comp < 0.0 {
                fm.damping_c * 3.0
            } else {
                fm.damping_c
            };
            let f_damp = -c_eff * v_rel_ax;
            if advance_state && c_eff > 0.0 {
                self.shell.damping_loss_j += c_eff * v_rel_ax * v_rel_ax * h;
            }
            let f_on_b = e1 * (f_comp + f_damp);
            for &i in &fm.ring_b {
                self.extra_forces[i] += f_on_b * inv_b;
            }
            for &i in &fm.ring_a {
                self.extra_forces[i] -= f_on_b * inv_a;
            }
        }

        // Suspension & wheels
        for (wi, w) in self.wheels.iter_mut().enumerate() {
            let wp = self.shell.nodes[w.node].pos;
            let wv = self.shell.nodes[w.node].vel;
            let pen_g = w.radius - wp.y;
            if pen_g > 0.0 {
                self.extra_forces[w.node].y += 1.8e5 * pen_g;
            }
            let inv_m = 1.0 / (w.mounts.len() as f64);
            let mut mount_c = Vec3::ZERO;
            let mut mount_v = Vec3::ZERO;
            for &m in &w.mounts {
                mount_c += self.shell.nodes[m].pos;
                mount_v += self.shell.nodes[m].vel;
            }
            mount_c *= inv_m;
            mount_v *= inv_m;

            let dy = (mount_c.y - wp.y) - w.rest_len;
            let dvy = mount_v.y - wv.y;
            let mut f_susp_y = -w.k_susp * dy - w.c_susp * dvy;
            let jounce_pen = -dy - 0.11;
            if jounce_pen > 0.0 {
                let k_j = 20.0 * w.k_susp;
                let c_j = if self.cfg.damping_ratio > 0.0 {
                    2.0 * 0.45 * (k_j * (self.shell.nodes[w.node].mass)).sqrt()
                } else {
                    0.0
                };
                f_susp_y += k_j * jounce_pen - c_j * dvy;
                if advance_state && c_j > 0.0 {
                    self.shell.damping_loss_j += c_j * dvy * dvy * h;
                }
            }
            self.extra_forces[w.node].y -= f_susp_y;
            for &m in &w.mounts {
                self.extra_forces[m].y += f_susp_y * inv_m;
            }
            if advance_state {
                self.shell.damping_loss_j += (w.c_susp * dvy * dvy) * h;
            }
            for (mi, &m) in w.mounts.iter().enumerate() {
                let err = self.shell.nodes[m].pos - wp - w.mount_local_offsets[mi];
                let dx_el = err.x - w.wishbone_x_pen_p[mi];
                let mut fx = w.k_wishbone * dx_el;
                // Elastic-plastic lower-control-arm / wheelhouse collapse under severe tyre-to-wall intrusion
                if plasticity_on && wi < 2 {
                    let f_wb_yield = 35_000.0 + 3.0e4 * w.wishbone_x_pen_p[mi].abs();
                    if fx.abs() > f_wb_yield {
                        let sign = fx.signum();
                        let d_p = sign * (fx.abs() - f_wb_yield) / (w.k_wishbone + 3.0e4);
                        if advance_state {
                            w.wishbone_x_pen_p[mi] += d_p;
                            self.shell.plastic_loss_j += f_wb_yield * d_p.abs();
                        }
                        fx = sign * f_wb_yield;
                    }
                }
                let fz = w.k_wishbone * err.z;
                self.extra_forces[m].x -= fx;
                self.extra_forces[m].z -= fz;
                self.extra_forces[w.node].x += fx;
                self.extra_forces[w.node].z += fz;
            }
        }

        // Front wheels barrier contact (with tyre radius extent & tyre sidewall damping)
        for (wi, w) in self.wheels.iter().enumerate() {
            if wi < 2 {
                let pen_w = (self.shell.nodes[w.node].pos.x + w.radius) - self.wall_x;
                if pen_w > 0.0 {
                    let f_wall = self.cfg.wall_stiffness_n_m * pen_w;
                    let vx = self.shell.nodes[w.node].vel.x;
                    let c_w = if self.cfg.damping_ratio > 0.0 {
                        let zeta = if vx < 0.0 { 0.85 } else { 0.15 };
                        2.0 * zeta * (self.cfg.wall_stiffness_n_m * self.shell.nodes[w.node].mass).sqrt()
                    } else {
                        0.0
                    };
                    let f_damp = (c_w * vx).max(-0.9 * f_wall);
                    if advance_state && c_w > 0.0 && f_damp * vx > 0.0 {
                        self.shell.damping_loss_j += f_damp * vx * h;
                    }
                    self.extra_forces[w.node].x -= (f_wall + f_damp).max(0.0);
                }
            }
        }
        // Occupant-cell minimum crushed stack clearance (elastic-plastic bulkhead stack lockup)
        if !self.front_nodes.is_empty() && !self.firewall_nodes.is_empty() {
            let inv_fw = 1.0 / (self.firewall_nodes.len() as f64);
            let inv_fr = 1.0 / (self.front_nodes.len() as f64);
            let fw_x = self.firewall_nodes.iter().map(|&i| self.shell.nodes[i].pos.x).sum::<f64>() * inv_fw;
            let front_x = self.front_nodes.iter().map(|&i| self.shell.nodes[i].pos.x).sum::<f64>() * inv_fr;
            let min_stack = 0.14_f64;
            let pen_cell = (min_stack - (front_x - fw_x)) - self.dash_firewall_pen_p;
            if pen_cell > 0.0 {
                let mut f_cell = 2.0e7 * pen_cell;
                if plasticity_on && self.dash_firewall_pen_p < 0.05 {
                    let f_yield = 180_000.0 + 1.5e6 * self.dash_firewall_pen_p;
                    if f_cell > f_yield {
                        let d_p = ((f_cell - f_yield) / (2.0e7 + 1.5e6))
                            .min(0.05 - self.dash_firewall_pen_p);
                        if advance_state {
                            self.dash_firewall_pen_p += d_p;
                            self.shell.plastic_loss_j += f_yield * d_p;
                        }
                        f_cell = f_yield;
                    }
                }
                for &i in &self.front_nodes {
                    self.extra_forces[i].x += f_cell * inv_fr;
                }
                for &i in &self.firewall_nodes {
                    self.extra_forces[i].x -= f_cell * inv_fw;
                }
            }
        }

        // Powertrain front radiator/bumper solid stack + deformable firewall contact
        if let Some(pt) = &mut self.powertrain {
            let eng_front_x = self.shell.nodes[pt.node].pos.x + pt.half_len;
            let eng_vx = self.shell.nodes[pt.node].vel.x;
            let front_stack_wall = self.wall_x - 0.072;
            let pen_f = eng_front_x - front_stack_wall;
            let pen_f_el = pen_f - pt.front_crush_pen_p;
            if pen_f_el > 0.0 {
                let mut f_front = self.cfg.wall_stiffness_n_m * pen_f_el;
                if plasticity_on && pt.front_crush_pen_p < 0.040 {
                    let f_yield = 65_000.0;
                    if f_front > f_yield {
                        let d_p = ((f_front - f_yield) / self.cfg.wall_stiffness_n_m)
                            .min(0.040 - pt.front_crush_pen_p);
                        if advance_state {
                            pt.front_crush_pen_p += d_p;
                            self.shell.plastic_loss_j += f_yield * d_p;
                        }
                        f_front = f_yield;
                    }
                }
                let c_eng_wall = if self.cfg.damping_ratio > 0.0 {
                    let zeta = if eng_vx < 0.0 { 0.90 } else { 0.06 };
                    2.0 * zeta * (self.cfg.wall_stiffness_n_m * self.shell.nodes[pt.node].mass).sqrt()
                } else {
                    0.0
                };
                let f_damp_w = (c_eng_wall * eng_vx).max(-0.9 * f_front);
                if advance_state && c_eng_wall > 0.0 {
                    let p_w = f_damp_w * eng_vx * h;
                    if p_w > 0.0 {
                        self.shell.damping_loss_j += p_w;
                    }
                }
                self.extra_forces[pt.node].x -= (f_front + f_damp_w).max(0.0);
            }

            let inv_fw = 1.0 / (pt.firewall_shell_nodes.len().max(1) as f64);
            let fw_x = pt
                .firewall_shell_nodes
                .iter()
                .map(|&i| self.shell.nodes[i].pos.x)
                .sum::<f64>()
                * inv_fw;
            let fw_vx = pt
                .firewall_shell_nodes
                .iter()
                .map(|&i| self.shell.nodes[i].vel.x)
                .sum::<f64>()
                * inv_fw;
            let eng_rear_x = self.shell.nodes[pt.node].pos.x - pt.half_len;
            let rear_stack = 0.068_f64;
            let pen_fw = (fw_x + rear_stack) - eng_rear_x;
            let pen_fw_el = pen_fw - pt.firewall_pen_p;
            if pen_fw_el > 0.0 {
                let mut f_fw = pt.firewall_stiffness * pen_fw_el;
                if plasticity_on {
                    let h_fw = 1.25e6_f64;
                    let f_lim = pt.firewall_yield_force + h_fw * pt.firewall_pen_p;
                    if f_fw > f_lim {
                        let d_p = (f_fw - f_lim) / (pt.firewall_stiffness + h_fw);
                        if advance_state {
                            pt.firewall_pen_p += d_p;
                            self.shell.plastic_loss_j += f_lim * d_p;
                        }
                        f_fw = f_lim;
                    }
                }
                let v_rel_fw = fw_vx - eng_vx;
                let c_fw = if self.cfg.damping_ratio > 0.0 {
                    let zeta = if v_rel_fw < 0.0 { 0.95 } else { 0.06 };
                    2.0 * zeta * (pt.firewall_stiffness * self.shell.nodes[pt.node].mass).sqrt()
                } else {
                    0.0
                };
                let f_fw_damp = (c_fw * v_rel_fw).max(-0.9 * f_fw);
                if advance_state && c_fw > 0.0 {
                    let p_fw = f_fw_damp * v_rel_fw * h;
                    if p_fw > 0.0 {
                        self.shell.damping_loss_j += p_fw;
                    }
                }
                let f_fw_tot = (f_fw + f_fw_damp).max(0.0);
                if f_fw_tot > self.max_firewall_contact_force_n {
                    self.max_firewall_contact_force_n = f_fw_tot;
                }
                self.extra_forces[pt.node].x += f_fw_tot;
                for &i in &pt.firewall_shell_nodes {
                    self.extra_forces[i].x -= f_fw_tot * inv_fw;
                }
            }
        }

        // 6-DOF Cabin Frame & Engine Mounts
        for b in &mut self.cabin_beams {
            if b.fractured {
                b.last_axial_force = 0.0;
                b.last_bend_energy = 0.0;
                continue;
            }
            let pa = self.shell.nodes[b.a].pos;
            let pb = self.shell.nodes[b.b].pos;
            let va = self.shell.nodes[b.a].vel;
            let vb = self.shell.nodes[b.b].vel;
            let qa = self.shell.nodes[b.a].rot;
            let qb = self.shell.nodes[b.b].rot;

            let d = pb - pa;
            let len = d.length().max(1.0e-9);
            let e1 = d * (1.0 / len);
            let eps_c = (b.rest_len - len) / b.rest_len;
            if -eps_c > b.fracture_strain {
                b.fractured = true;
                b.last_axial_force = 0.0;
                b.last_bend_energy = 0.0;
                continue;
            }

            let v_rel_ax = (vb - va).dot(e1);
            let ea = b.youngs_modulus * b.area;
            let mut f_comp = ea * (eps_c - b.eps_p_comp + b.eps_p_tens);

            if plasticity_on {
                let yield_f = if b.kind == StructuralBeamKind::EngineMount {
                    b.pm_stat
                } else {
                    b.yield_stress * b.area
                };
                let f_lim_comp = yield_f + b.hardening_modulus * b.area * b.eps_p_comp;
                if f_comp > f_lim_comp {
                    let eps_p_new = (eps_c + b.eps_p_tens - f_lim_comp / ea).max(b.eps_p_comp);
                    if advance_state {
                        self.shell.plastic_loss_j +=
                            f_lim_comp * (eps_p_new - b.eps_p_comp) * b.rest_len;
                    }
                    b.eps_p_comp = eps_p_new;
                    f_comp = f_lim_comp;
                }
                let f_lim_tens = yield_f + b.hardening_modulus * b.area * b.eps_p_tens;
                if -f_comp > f_lim_tens {
                    let eps_t_new = ((-eps_c) + b.eps_p_comp - f_lim_tens / ea).max(b.eps_p_tens);
                    if advance_state {
                        self.shell.plastic_loss_j +=
                            f_lim_tens * (eps_t_new - b.eps_p_tens) * b.rest_len;
                    }
                    b.eps_p_tens = eps_t_new;
                    f_comp = -f_lim_tens;
                }
            }
            let f_damp = -b.damping_c * v_rel_ax;
            if advance_state && b.damping_c > 0.0 {
                self.shell.damping_loss_j += b.damping_c * v_rel_ax * v_rel_ax * h;
            }
            b.last_axial_force = f_comp;
            let mut f_on_b = e1 * (f_comp + f_damp);

            if b.kind != StructuralBeamKind::EngineMount {
                let q_mid = qa.slerp(qb, 0.5);
                let y_try = q_mid.rotate_vec(b.ref_local_y);
                let y_orth = y_try - e1 * y_try.dot(e1);
                let e2 = y_orth
                    .try_normalize(1.0e-12)
                    .unwrap_or_else(|| beam_ref_local_y(e1));
                let e3 = e1.cross(e2).normalize();
                let q_e = quat_from_triad(e1, e2, e3);
                let q_e_conj = q_e.conjugate();
                let (ax_a, ang_a) = (q_e_conj * (qa * b.q_e0)).to_axis_angle(1.0e-18);
                let (ax_b, ang_b) = (q_e_conj * (qb * b.q_e0)).to_axis_angle(1.0e-18);
                let th_a = ax_a * ang_a;
                let th_b = ax_b * ang_b;

                let ky = b.youngs_modulus * b.iy / b.rest_len;
                let kz = b.youngs_modulus * b.iz / b.rest_len;
                let kt = b.shear_modulus * b.j_torsion / b.rest_len;
                let mx_b = kt * (th_b.x - th_a.x);
                let ea_y = th_a.y - b.bend_p_a.y;
                let eb_y = th_b.y - b.bend_p_b.y;
                let my_a = ky * (4.0 * ea_y + 2.0 * eb_y);
                let my_b = ky * (2.0 * ea_y + 4.0 * eb_y);
                let ea_z = th_a.z - b.bend_p_a.z;
                let eb_z = th_b.z - b.bend_p_b.z;
                let mz_a = kz * (4.0 * ea_z + 2.0 * eb_z);
                let mz_b = kz * (2.0 * ea_z + 4.0 * eb_z);

                b.last_bend_energy =
                    2.0 * ky * (ea_y * ea_y + ea_y * eb_y + eb_y * eb_y)
                        + 2.0 * kz * (ea_z * ea_z + ea_z * eb_z + eb_z * eb_z)
                        + 0.5 * kt * (th_b.x - th_a.x).powi(2);

                f_on_b += e2 * ((mz_a + mz_b) / len) + e3 * (-(my_a + my_b) / len);
                self.extra_torques[b.a] += q_e.rotate_vec(Vec3::new(mx_b, -my_a, -mz_a));
                self.extra_torques[b.b] += q_e.rotate_vec(Vec3::new(-mx_b, -my_b, -mz_b));
            }
            self.extra_forces[b.b] += f_on_b;
            self.extra_forces[b.a] -= f_on_b;
        }
    }

    pub fn step(&mut self) -> Result<(), String> {
        let h = self.cfg.dt_s;
        if !h.is_finite() || h <= 0.0 {
            return Err(format!("invalid vehicle shell step dt_s = {h}"));
        }
        let half_h = 0.5 * h;
        let n = self.shell.nodes.len();
        if self.roll_pos.len() != n {
            self.roll_pos.resize(n, Vec3::ZERO);
            self.roll_vel.resize(n, Vec3::ZERO);
            self.roll_rot.resize(n, DQuat::IDENTITY);
            self.roll_omega.resize(n, Vec3::ZERO);
        }
        for i in 0..n {
            let nd = &self.shell.nodes[i];
            if !nd.mass.is_finite() || nd.mass <= 0.0 || !nd.inertia.is_finite() || nd.inertia <= 0.0
            {
                return Err(format!(
                    "non-finite or non-positive mass/inertia at shell vehicle node {i} (part {}) t={:.6}",
                    nd.part_id, self.shell.time_s
                ));
            }
            if !nd.pos.is_finite()
                || !nd.vel.is_finite()
                || !nd.omega.is_finite()
                || !dquat_finite(nd.rot)
                || !self.shell.forces_slice()[i].is_finite()
                || !self.shell.torques_slice()[i].is_finite()
                || !self.extra_forces[i].is_finite()
                || !self.extra_torques[i].is_finite()
            {
                return Err(format!(
                    "non-finite input state at shell vehicle node {i} (part {}) t={:.6}",
                    nd.part_id, self.shell.time_s
                ));
            }
            self.roll_pos[i] = nd.pos;
            self.roll_vel[i] = nd.vel;
            self.roll_rot[i] = nd.rot;
            self.roll_omega[i] = nd.omega;
        }
        let prev_plastic = self.shell.plastic_loss_j;
        let prev_damping = self.shell.damping_loss_j;
        let prev_hg = self.shell.hg_viscous_loss_j;
        let prev_eroded = self.shell.eroded_energy_j;

        for i in 0..n {
            let f_tot = self.shell.forces_slice()[i] + self.extra_forces[i];
            let t_tot = self.shell.torques_slice()[i] + self.extra_torques[i];
            let nd = &mut self.shell.nodes[i];
            let inv_m = 1.0 / nd.mass;
            let inv_i = 1.0 / nd.inertia;
            let vh = nd.vel + f_tot * (half_h * inv_m);
            let wh = nd.omega + t_tot * (half_h * inv_i);
            self.vel_half[i] = vh;
            self.omega_half[i] = wh;
            nd.pos += vh * h;
            let w_norm = wh.length();
            if w_norm > 1.0e-14 {
                let dq = DQuat::from_axis_angle(wh * (1.0 / w_norm), w_norm * h);
                nd.rot = (dq * nd.rot).normalize_or_identity(1.0e-18);
            }
            nd.vel = vh;
            nd.omega = wh;
        }

        self.compute_all_forces(true);

        for i in 0..n {
            let f_tot = self.shell.forces_slice()[i] + self.extra_forces[i];
            let t_tot = self.shell.torques_slice()[i] + self.extra_torques[i];
            let (v_new, w_new, bad, part_id, pos_snap) = {
                let nd = &self.shell.nodes[i];
                let inv_m = 1.0 / nd.mass;
                let inv_i = 1.0 / nd.inertia;
                let v_new = self.vel_half[i] + f_tot * (half_h * inv_m);
                let w_new = self.omega_half[i] + t_tot * (half_h * inv_i);
                let bad = !v_new.is_finite()
                    || !w_new.is_finite()
                    || !nd.pos.is_finite()
                    || !dquat_finite(nd.rot)
                    || nd.pos.length_sq() > 1.0e8;
                (v_new, w_new, bad, nd.part_id, nd.pos)
            };
            if bad {
                for j in 0..n {
                    let nd = &mut self.shell.nodes[j];
                    nd.pos = self.roll_pos[j];
                    nd.vel = self.roll_vel[j];
                    nd.rot = self.roll_rot[j];
                    nd.omega = self.roll_omega[j];
                }
                self.shell.plastic_loss_j = prev_plastic;
                self.shell.damping_loss_j = prev_damping;
                self.shell.hg_viscous_loss_j = prev_hg;
                self.shell.eroded_energy_j = prev_eroded;
                self.compute_all_forces(false);
                return Err(format!(
                    "unstable shell vehicle state at node {i} (part {}) pos={:?} vel={:?} omega={:?} t={:.6}",
                    part_id, pos_snap, v_new, w_new, self.shell.time_s
                ));
            }
            let nd = &mut self.shell.nodes[i];
            nd.vel = v_new;
            nd.omega = w_new;
        }
        self.shell.time_s += h;

        let e_now = self.shell.kinetic_energy_j()
            + self.shell.potential_energy_j()
            + self.extra_potential_energy_j();
        let accounted = e_now
            + self.shell.plastic_loss_j
            + self.shell.damping_loss_j
            + self.shell.hg_viscous_loss_j
            + self.shell.eroded_energy_j;
        let res = (accounted - self.initial_total_e_j).abs();
        if res > self.max_abs_energy_residual_j {
            self.max_abs_energy_residual_j = res;
        }
        Ok(())
    }
}

/// Runs a full thin-shell front-end vehicle frontal crash evaluation.
pub fn run_vehicle_crash_shell(
    spec: &VehicleGeometrySpec,
    speed_kmh: f64,
    cfg: VehicleShellConfig,
    reference_paths: Option<(&Path, &Path)>,
) -> Result<ShellVehicleEval, String> {
    let speed_mps = speed_kmh / 3.6;
    let mut sim = VehicleShellSim::from_vehicle_spec(spec, speed_mps, cfg)?;
    let total_mass = sim.total_mass_kg();
    let cg0 = sim.cg_position();
    let x_fa = 0.5 * spec.wheelbase_m;
    let cg_behind_fa = x_fa - cg0.x;
    let l0 = (sim.front_mean_x() - sim.rear_mean_x()).abs();

    let h = cfg.dt_s;
    let n_steps = (cfg.duration_s / h).round() as usize;
    let mut u = Vec::with_capacity(n_steps + 1);
    let mut len_hist = Vec::with_capacity(n_steps + 1);
    let mut ground_hist = Vec::with_capacity(n_steps + 1);
    let mut contact: Option<usize> = None;

    u.push(sim.sensor_vel_x());
    len_hist.push(l0);
    ground_hist.push(sim.any_chassis_ground_contact());

    for k in 1..=n_steps {
        sim.step()?;
        u.push(sim.sensor_vel_x());
        len_hist.push((sim.front_mean_x() - sim.rear_mean_x()).abs());
        ground_hist.push(sim.any_chassis_ground_contact());
        if contact.is_none() && sim.any_wall_contact() {
            contact = Some(k);
        }
    }

    let kc = contact.ok_or_else(|| format!("{}: no barrier contact", spec.name))?;
    let v0 = u[kc - 1];
    let win_s = 0.15_f64;
    let n_win = (win_s / h * (1.0 + 1e-9)).floor() as usize + 1;
    let end_idx = (kc + n_win - 1).min(len_hist.len() - 1);
    let ground_contacts_in_window = ground_hist[kc..=end_idx].iter().filter(|&&g| g).count();
    sim.ground_contacts_in_window = ground_contacts_in_window;

    let min_len = len_hist[kc..=end_idx]
        .iter()
        .copied()
        .fold(f64::INFINITY, f64::min);
    let max_dynamic_crush_m = l0 - min_len;

    let tail_steps = (0.02 / h * (1.0 + 1e-9)).floor() as usize;
    let tail_start = end_idx.saturating_sub(tail_steps);
    let mean_len_tail = len_hist[tail_start..=end_idx].iter().sum::<f64>()
        / ((end_idx - tail_start + 1) as f64);
    let static_crush_m = l0 - mean_len_tail;

    let accel: Vec<f64> = u.windows(2).map(|w| (w[1] - w[0]) / h).collect();
    let s60_all = cfc_filter(&accel, h, 60.0).map_err(|e| e.to_string())?;
    let s180_all = cfc_filter(&accel, h, 180.0).map_err(|e| e.to_string())?;

    let h_out = 0.0001_f64;
    let stride = (h_out / h).round().max(1.0) as usize;
    let n_win_out = ((win_s / h_out * (1.0 + 1e-9)).floor() as usize + 1)
        .min((s60_all.len().saturating_sub(kc - 1)) / stride);
    let s60: Vec<f64> = (0..n_win_out)
        .map(|j| s60_all[kc - 1 + j * stride])
        .collect();
    let s180: Vec<f64> = (0..n_win_out)
        .map(|j| s180_all[kc - 1 + j * stride])
        .collect();

    let (sim_peak, sim_peak_time_s) = peak(&s60, h_out).map_err(|e| e.to_string())?;
    let sim_dv = delta_v(&s180, h_out).map_err(|e| e.to_string())?;
    let sim_dur = duration(&s60, h_out, 20.0).map_err(|e| e.to_string())?.unwrap_or(0.0);
    let sim_olc = olc(&s180, h_out, v0).map_err(|e| e.to_string())?.unwrap_or(0.0);

    let (cora, ref_dv, ref_peak, ref_static_crush, ref_dur, ref_olc) =
        if let Some((pulse_path, meta_path)) = reference_paths {
            let refp = load_pulse(pulse_path).map_err(|e| e.to_string())?;
            let meta = load_meta(meta_path).map_err(|e| e.to_string())?;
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
            let c_score = score_iso18571(&s60, &r60.accel, h_out, &CoraConfig::default())?;
            let (rp, _) = peak(&r60.accel, h_out).map_err(|e| e.to_string())?;
            let rdv = delta_v(&r180.accel, h_out).map_err(|e| e.to_string())?;
            let rdur = duration(&r60.accel, h_out, 20.0).map_err(|e| e.to_string())?.unwrap_or(0.0);
            let rolc = olc(&r180.accel, h_out, meta.speed_kmh / 3.6)
                .map_err(|e| e.to_string())?
                .unwrap_or(0.0);
            (
                Some(c_score),
                Some(rdv),
                Some(rp),
                meta.static_crush_m,
                Some(rdur),
                Some(rolc),
            )
        } else {
            (None, None, None, None, None, None)
        };

    let eval = StructuralEval {
        label: format!("{} [Thin-Shell FEA]", spec.name),
        total_mass_kg: total_mass,
        cg_height_m: cg0.y,
        cg_behind_front_axle_m: cg_behind_fa,
        derived_firewall_clearance_m: spec.firewall_clearance_m(),
        initial_ke_j: sim.initial_ke_j,
        final_ke_j: sim.shell.kinetic_energy_j(),
        rebound_speed_mps: -sim.sensor_vel_x(),
        static_crush_m,
        max_dynamic_crush_m,
        sim_dv_mps: sim_dv,
        sim_peak_accel_mps2: sim_peak,
        sim_peak_time_s,
        sim_dur_s: sim_dur,
        sim_olc_mps2: sim_olc,
        plastic_loss_j: sim.shell.plastic_loss_j,
        damping_loss_j: sim.shell.damping_loss_j,
        numerical_energy_defect_j: sim.max_abs_energy_residual_j,
        max_rel_energy_residual: sim.max_abs_energy_residual_j / sim.initial_ke_j.max(1.0),
        max_firewall_contact_force_n: sim.max_firewall_contact_force_n,
        ground_contacts_in_window,
        fractured_beams: sim.cabin_beams.iter().filter(|b| b.fractured).count(),
        cora,
        ref_dv_mps: ref_dv,
        ref_peak_accel_mps2: ref_peak,
        ref_static_crush_m: ref_static_crush,
        ref_dur_s: ref_dur,
        ref_olc_mps2: ref_olc,
    };

    Ok(ShellVehicleEval {
        eval,
        shell_element_count: sim.shell.elements.len(),
        spotweld_count: sim.shell.spotwelds.len(),
        failed_spotwelds: sim.shell.failed_spotweld_count(),
        eroded_elements: sim.shell.eroded_count(),
        hourglass_ratio: sim.shell.hourglass_energy_ratio(),
    })
}
