//! Co-rotational 4-node Belytschko-Tsay thin-shell finite element crash solver.
//!
//! Features:
//! - Co-rotational 4-node Belytschko-Tsay (BT) Mindlin-Reissner shell elements (1-pt quadrature)
//!   with 6 DOFs per node `(x, y, z, rx, ry, rz)` and exact nodal moment equilibrium.
//! - Flanagan-Belytschko orthogonal stiffness + viscous hourglass control with explicit
//!   hourglass-to-internal energy ratio tracking (`< 5%`).
//! - Through-thickness Gauss-Lobatto integration (3, 5, or 7 points; membrane + bending coupling).
//! - Plane-stress radial-return J2 von Mises elastic-plasticity with tabular stress-strain
//!   hardening (`*DEFINE_CURVE` / `MAT_024`) and Cowper-Symonds strain-rate sensitivity.
//! - Ductile plastic-strain element erosion, spot-weld failure, rigid barrier contact, and
//!   spatial-hash shell self-contact.
//! - Velocity-Verlet (central-difference) explicit time integration with full energy accounting.

use crate::ls_deck::{LsMaterial, NormalizedVehicleDeck};
use crate::Vec3;
use foundation::mat::DMat3;
use foundation::quat::DQuat;
use std::collections::{HashMap, HashSet};

/// Thin-shell constitutive material specification (isotropic J2 plasticity + rate sensitivity).
#[derive(Debug, Clone, PartialEq)]
pub struct ShellMaterial {
    pub name: String,
    pub youngs_modulus_pa: f64,
    pub poissons_ratio: f64,
    pub density_kg_m3: f64,
    pub yield_stress_pa: f64,
    pub hardening_modulus_pa: f64,
    /// Optional tabular `(effective_plastic_strain, flow_stress_pa)` hardening curve.
    pub hardening_curve: Vec<[f64; 2]>,
    /// Cowper-Symonds `D` (s^-1). Set `<= 0` or very large to disable rate effect.
    pub cowper_symonds_d: f64,
    /// Cowper-Symonds `p`.
    pub cowper_symonds_p: f64,
    /// Effective plastic strain threshold for ductile erosion.
    pub failure_plastic_strain: f64,
}

impl ShellMaterial {
    /// Dual-Phase DP590 automotive structural steel (`365 MPa` yield, `620 MPa` UTS).
    pub fn dp590() -> Self {
        Self {
            name: "DP590".to_string(),
            youngs_modulus_pa: 210.0e9,
            poissons_ratio: 0.30,
            density_kg_m3: 7850.0,
            yield_stress_pa: 365.0e6,
            hardening_modulus_pa: 1.5e9,
            hardening_curve: vec![
                [0.0, 365.0e6],
                [0.02, 445.0e6],
                [0.06, 535.0e6],
                [0.12, 600.0e6],
                [0.20, 620.0e6],
                [1.00, 650.0e6],
            ],
            cowper_symonds_d: 6844.0,
            cowper_symonds_p: 3.91,
            failure_plastic_strain: 0.60,
        }
    }

    /// HSLA 340 automotive frame / crash-box steel (`340 MPa` yield, `440 MPa` UTS).
    pub fn hsla340() -> Self {
        Self {
            name: "HSLA340".to_string(),
            youngs_modulus_pa: 210.0e9,
            poissons_ratio: 0.30,
            density_kg_m3: 7850.0,
            yield_stress_pa: 340.0e6,
            hardening_modulus_pa: 1.0e9,
            hardening_curve: vec![
                [0.0, 340.0e6],
                [0.03, 390.0e6],
                [0.10, 435.0e6],
                [0.25, 455.0e6],
                [1.00, 470.0e6],
            ],
            cowper_symonds_d: 6844.0,
            cowper_symonds_p: 3.91,
            failure_plastic_strain: 0.65,
        }
    }

    /// Mild stamped body-in-white / firewall steel (`250 MPa` yield, `390 MPa` UTS).
    pub fn mild_steel() -> Self {
        Self {
            name: "MildSteel".to_string(),
            youngs_modulus_pa: 210.0e9,
            poissons_ratio: 0.30,
            density_kg_m3: 7850.0,
            yield_stress_pa: 250.0e6,
            hardening_modulus_pa: 0.9e9,
            hardening_curve: vec![
                [0.0, 250.0e6],
                [0.04, 315.0e6],
                [0.12, 375.0e6],
                [0.30, 395.0e6],
                [1.00, 415.0e6],
            ],
            cowper_symonds_d: 40.4,
            cowper_symonds_p: 5.0,
            failure_plastic_strain: 0.70,
        }
    }

    /// Evaluates quasi-static flow stress `sigma_y(eps_p)` and tangent slope `H = d sigma_y / d eps_p`.
    #[inline]
    pub fn flow_stress_and_tangent(&self, eps_p: f64) -> (f64, f64) {
        if self.hardening_curve.is_empty() {
            return (
                self.yield_stress_pa + self.hardening_modulus_pa * eps_p.max(0.0),
                self.hardening_modulus_pa,
            );
        }
        let curve = &self.hardening_curve;
        if eps_p <= curve[0][0] {
            let slope = if curve.len() >= 2 {
                let de = (curve[1][0] - curve[0][0]).max(1.0e-12);
                ((curve[1][1] - curve[0][1]) / de).max(0.0)
            } else {
                self.hardening_modulus_pa
            };
            return (curve[0][1], slope);
        }
        for w in curve.windows(2) {
            let [e0, s0] = w[0];
            let [e1, s1] = w[1];
            if eps_p <= e1 {
                let de = (e1 - e0).max(1.0e-12);
                let slope = ((s1 - s0) / de).max(0.0);
                let sig = s0 + slope * (eps_p - e0);
                return (sig, slope);
            }
        }
        let last = curve[curve.len() - 1];
        let tail_h = (self.hardening_modulus_pa * 0.1).max(1.0e6);
        (last[1] + tail_h * (eps_p - last[0]), tail_h)
    }

    /// Evaluates quasi-static flow stress `sigma_y(eps_p)` without computing the tangent slope.
    #[inline]
    pub fn flow_stress(&self, eps_p: f64) -> f64 {
        if self.hardening_curve.is_empty() {
            return self.yield_stress_pa + self.hardening_modulus_pa * eps_p.max(0.0);
        }
        let curve = &self.hardening_curve;
        if eps_p <= curve[0][0] {
            return curve[0][1];
        }
        for w in curve.windows(2) {
            let [e0, s0] = w[0];
            let [e1, s1] = w[1];
            if eps_p <= e1 {
                let de = (e1 - e0).max(1.0e-12);
                let slope = ((s1 - s0) / de).max(0.0);
                return s0 + slope * (eps_p - e0);
            }
        }
        let last = curve[curve.len() - 1];
        let tail_h = (self.hardening_modulus_pa * 0.1).max(1.0e6);
        last[1] + tail_h * (eps_p - last[0])
    }
}

/// 6-DOF shell finite element node.
#[derive(Debug, Clone)]
pub struct ShellNode {
    pub pos: Vec3,
    pub vel: Vec3,
    pub rot: DQuat,
    pub omega: Vec3,
    pub mass: f64,
    pub inertia: f64,
    pub fixed_trans: [bool; 3],
    pub fixed_rot: [bool; 3],
    pub wall_contactable: bool,
    pub part_id: u32,
}

impl ShellNode {
    pub fn new(pos: Vec3, vel: Vec3, mass: f64, inertia: f64, part_id: u32) -> Self {
        Self {
            pos,
            vel,
            rot: DQuat::IDENTITY,
            omega: Vec3::ZERO,
            mass,
            inertia,
            fixed_trans: [false; 3],
            fixed_rot: [false; 3],
            wall_contactable: true,
            part_id,
        }
    }
}

/// Through-thickness Gauss-Lobatto integration point state (plane stress).
#[derive(Debug, Clone, Copy, Default)]
pub struct GaussLobattoState {
    pub sigma_xx: f64,
    pub sigma_yy: f64,
    pub sigma_xy: f64,
    pub eps_p: f64,
}

/// 4-node co-rotational Belytschko-Tsay thin-shell element (also supports 3-node tri with `nodes[3] == nodes[2]`).
#[derive(Debug, Clone)]
pub struct ShellElement {
    pub nodes: [usize; 4],
    pub is_tri: bool,
    pub part_id: u32,
    pub thickness: f64,
    pub mat: ShellMaterial,
    pub ip: Vec<GaussLobattoState>,
    pub q_xz: f64,
    pub q_yz: f64,
    // Integrated Flanagan-Belytschko hourglass generalized coordinates
    pub hg_qx: f64,
    pub hg_qy: f64,
    pub hg_qw: f64,
    pub hg_qtx: f64,
    pub hg_qty: f64,
    pub eroded: bool,
    pub last_internal_energy: f64,
    pub last_hg_energy: f64,
    pub last_area: f64,
    pub last_max_eps_p: f64,
}

impl ShellElement {
    pub fn new_quad(
        nodes: [usize; 4],
        part_id: u32,
        thickness: f64,
        nip: usize,
        mat: ShellMaterial,
    ) -> Self {
        let nip_valid = match nip {
            0..=3 => 3,
            4..=5 => 5,
            _ => 7,
        };
        let is_tri = nodes[2] == nodes[3];
        Self {
            nodes,
            is_tri,
            part_id,
            thickness,
            mat,
            ip: vec![GaussLobattoState::default(); nip_valid],
            q_xz: 0.0,
            q_yz: 0.0,
            hg_qx: 0.0,
            hg_qy: 0.0,
            hg_qw: 0.0,
            hg_qtx: 0.0,
            hg_qty: 0.0,
            eroded: false,
            last_internal_energy: 0.0,
            last_hg_energy: 0.0,
            last_area: 0.0,
            last_max_eps_p: 0.0,
        }
    }
}

/// Spot-weld constraint connecting two shell nodes with normal/shear failure envelope.
#[derive(Debug, Clone)]
pub struct SpotWeld {
    pub node_a: usize,
    pub node_b: usize,
    pub rest_len: f64,
    pub k_n: f64,
    pub k_s: f64,
    pub c_damp: f64,
    pub sn_n: f64,
    pub ss_n: f64,
    pub n_exp: f64,
    pub m_exp: f64,
    pub failed: bool,
    pub last_energy: f64,
}

/// Configuration for the thin-shell FEA solver.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShellSolverConfig {
    pub dt_s: f64,
    pub plasticity_enabled: bool,
    pub rate_sensitivity_enabled: bool,
    pub erosion_enabled: bool,
    pub spotweld_failure_enabled: bool,
    pub self_contact_enabled: bool,
    pub damping_ratio: f64,
    pub hg_stiffness_coeff: f64,
    pub hg_viscous_coeff: f64,
    pub drilling_coeff: f64,
    pub wall_stiffness_n_m: f64,
    pub wall_damping_ratio: f64,
    pub self_contact_stiffness_n_m: f64,
    pub self_contact_thickness_m: f64,
    pub gravity: f64,
}

impl Default for ShellSolverConfig {
    fn default() -> Self {
        Self {
            dt_s: 1.0e-6,
            plasticity_enabled: true,
            rate_sensitivity_enabled: true,
            erosion_enabled: true,
            spotweld_failure_enabled: true,
            self_contact_enabled: true,
            damping_ratio: 0.004,
            hg_stiffness_coeff: 0.0,
            hg_viscous_coeff: 0.025,
            drilling_coeff: 0.02,
            wall_stiffness_n_m: 4.0e7,
            wall_damping_ratio: 0.0,
            self_contact_stiffness_n_m: 2.5e6,
            self_contact_thickness_m: 0.003,
            gravity: 9.81,
        }
    }
}

/// Pre-built mesh container for importing LS-DYNA decks into `ThinShellSim`.
#[derive(Debug, Clone)]
pub struct ThinShellMeshInput {
    pub nodes: Vec<ShellNode>,
    pub elements: Vec<ShellElement>,
    pub spotwelds: Vec<SpotWeld>,
}

/// Gauss-Lobatto quadrature nodes and weights on `[-1, 1]` (weights sum to `2.0`).
fn gauss_lobatto_rule(nip: usize) -> (&'static [f64], &'static [f64]) {
    match nip {
        3 => (&[-1.0, 0.0, 1.0], &[1.0 / 3.0, 4.0 / 3.0, 1.0 / 3.0]),
        5 => (
            &[-1.0, -0.6546536707079771, 0.0, 0.6546536707079771, 1.0],
            &[
                0.1,
                0.5444444444444444,
                0.7111111111111111,
                0.5444444444444444,
                0.1,
            ],
        ),
        _ => (
            &[
                -1.0,
                -0.830223896278567,
                -0.4688487934707142,
                0.0,
                0.4688487934707142,
                0.830223896278567,
                1.0,
            ],
            &[
                0.047619047619047616,
                0.2768260473615659,
                0.4317453812098626,
                0.4876190476190476,
                0.4317453812098626,
                0.2768260473615659,
                0.047619047619047616,
            ],
        ),
    }
}

/// Complete explicit thin-shell FEA simulation state.
#[derive(Debug, Clone)]
pub struct ThinShellSim {
    pub cfg: ShellSolverConfig,
    pub nodes: Vec<ShellNode>,
    pub elements: Vec<ShellElement>,
    pub spotwelds: Vec<SpotWeld>,
    pub wall_x: Option<f64>,
    pub time_s: f64,
    // External point loads `(node_idx, force_vec3)` for component benchmarks
    pub external_loads: Vec<(usize, Vec3)>,
    // Energy ledger
    pub initial_total_e_j: f64,
    pub initial_ke_j: f64,
    pub plastic_loss_j: f64,
    pub damping_loss_j: f64,
    pub hg_viscous_loss_j: f64,
    pub eroded_energy_j: f64,
    pub max_abs_energy_residual_j: f64,
    pub total_internal_energy_j: f64,
    pub total_hg_energy_j: f64,
    pub last_wall_force_n: f64,
    // Self-contact exclusion pairs (topological 1-ring neighbors)
    excluded_pairs: HashSet<u64>,
    // Scratch buffers
    forces: Vec<Vec3>,
    torques: Vec<Vec3>,
    vel_half: Vec<Vec3>,
    omega_half: Vec<Vec3>,
    roll_pos: Vec<Vec3>,
    roll_vel: Vec<Vec3>,
    roll_rot: Vec<DQuat>,
    roll_omega: Vec<Vec3>,
    sc_cells: Vec<(u64, usize)>,
    sc_table: Vec<(u64, u32, u32)>,
    sc_mask: usize,
    last_self_contact_pe_j: f64,
    sc_step_counter: usize,
}

const SC_EMPTY: u64 = u64::MAX;

#[inline(always)]
fn sc_slot(key: u64, mask: usize) -> usize {
    (key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32) as usize & mask
}

#[inline]
fn dquat_finite(q: DQuat) -> bool {
    q.w.is_finite() && q.x.is_finite() && q.y.is_finite() && q.z.is_finite()
}

#[inline]
fn hash_cell(gx: i32, gy: i32, gz: i32) -> u64 {
    // Pack 21-bit signed offsets (biased by 2^20) losslessly into 63 bits
    let x = ((gx as i64) + (1 << 20)).clamp(0, (1 << 21) - 1) as u64;
    let y = ((gy as i64) + (1 << 20)).clamp(0, (1 << 21) - 1) as u64;
    let z = ((gz as i64) + (1 << 20)).clamp(0, (1 << 21) - 1) as u64;
    (x << 42) | (y << 21) | z
}

#[inline]
fn hash_cell_opt(pos: Vec3, inv_r: f64) -> Option<(i32, i32, i32)> {
    if !pos.is_finite() || pos.length_sq() > 1.0e10 {
        return None;
    }
    let gx = (pos.x * inv_r).floor().clamp(-1.0e7, 1.0e7) as i32;
    let gy = (pos.y * inv_r).floor().clamp(-1.0e7, 1.0e7) as i32;
    let gz = (pos.z * inv_r).floor().clamp(-1.0e7, 1.0e7) as i32;
    Some((gx, gy, gz))
}

#[inline]
fn pair_key(a: usize, b: usize) -> u64 {
    let (lo, hi) = if a < b { (a as u64, b as u64) } else { (b as u64, a as u64) };
    (lo << 32) | hi
}

impl ThinShellSim {
    pub fn new(
        nodes: Vec<ShellNode>,
        elements: Vec<ShellElement>,
        spotwelds: Vec<SpotWeld>,
        wall_x: Option<f64>,
        cfg: ShellSolverConfig,
    ) -> Self {
        let n = nodes.len();
        // Build 1-ring topological neighbor exclusion so adjacent mesh nodes do not self-collide
        let mut excluded_pairs = HashSet::with_capacity(elements.len() * 6 + spotwelds.len());
        for el in &elements {
            let cnt = if el.is_tri { 3 } else { 4 };
            for i in 0..cnt {
                for j in (i + 1)..cnt {
                    excluded_pairs.insert(pair_key(el.nodes[i], el.nodes[j]));
                }
            }
        }
        for sw in &spotwelds {
            excluded_pairs.insert(pair_key(sw.node_a, sw.node_b));
        }

        let mut sim = Self {
            cfg,
            nodes,
            elements,
            spotwelds,
            wall_x,
            time_s: 0.0,
            external_loads: Vec::new(),
            initial_total_e_j: 0.0,
            initial_ke_j: 0.0,
            plastic_loss_j: 0.0,
            damping_loss_j: 0.0,
            hg_viscous_loss_j: 0.0,
            eroded_energy_j: 0.0,
            max_abs_energy_residual_j: 0.0,
            total_internal_energy_j: 0.0,
            total_hg_energy_j: 0.0,
            last_wall_force_n: 0.0,
            excluded_pairs,
            forces: vec![Vec3::ZERO; n],
            torques: vec![Vec3::ZERO; n],
            vel_half: vec![Vec3::ZERO; n],
            omega_half: vec![Vec3::ZERO; n],
            roll_pos: vec![Vec3::ZERO; n],
            roll_vel: vec![Vec3::ZERO; n],
            roll_rot: vec![DQuat::IDENTITY; n],
            roll_omega: vec![Vec3::ZERO; n],
            sc_cells: Vec::with_capacity(n),
            sc_table: Vec::new(),
            sc_mask: 0,
            last_self_contact_pe_j: 0.0,
            sc_step_counter: 0,
        };
        sim.initialize_nodal_masses_if_zero();
        sim.record_initial_energy();
        sim
    }

    /// Distributes shell element mass & rotary inertia onto nodes whose mass was initialized to `0.0`.
    fn initialize_nodal_masses_if_zero(&mut self) {
        let zero_mass: Vec<bool> = self.nodes.iter().map(|n| n.mass == 0.0).collect();
        if !zero_mass.iter().any(|&z| z) {
            return;
        }
        let mut add_m = vec![0.0_f64; self.nodes.len()];
        let mut add_i = vec![0.0_f64; self.nodes.len()];
        for el in &self.elements {
            let area = element_area_3d(
                self.nodes[el.nodes[0]].pos,
                self.nodes[el.nodes[1]].pos,
                self.nodes[el.nodes[2]].pos,
                self.nodes[el.nodes[3]].pos,
                el.is_tri,
            );
            let m_el = area * el.thickness * el.mat.density_kg_m3;
            let cnt = if el.is_tri { 3 } else { 4 };
            let m_node = m_el / (cnt as f64);
            // Belytschko-Lin-Tsay rotational inertia scaling: keeps rotational Courant limit >= translational CFL
            let i_node = m_node * ((el.thickness * el.thickness) / 12.0).max(area * 0.5);
            for &nid in &el.nodes[..cnt] {
                add_m[nid] += m_node;
                add_i[nid] += i_node;
            }
        }
        for (i, n) in self.nodes.iter_mut().enumerate() {
            if zero_mass[i] && add_m[i].is_finite() && add_m[i] > 0.0 {
                n.mass = add_m[i];
                n.inertia = add_i[i].max(1.0e-7);
            }
        }
    }

    pub fn record_initial_energy(&mut self) {
        self.compute_forces(false);
        self.initial_ke_j = self.kinetic_energy_j();
        self.initial_total_e_j =
            self.initial_ke_j + self.potential_energy_with_sc(self.last_self_contact_pe_j);
    }

    pub fn kinetic_energy_j(&self) -> f64 {
        self.nodes
            .iter()
            .map(|n| {
                let mut ke = 0.0;
                let v2 = (if n.fixed_trans[0] { 0.0 } else { n.vel.x * n.vel.x })
                    + (if n.fixed_trans[1] { 0.0 } else { n.vel.y * n.vel.y })
                    + (if n.fixed_trans[2] { 0.0 } else { n.vel.z * n.vel.z });
                let w2 = (if n.fixed_rot[0] { 0.0 } else { n.omega.x * n.omega.x })
                    + (if n.fixed_rot[1] { 0.0 } else { n.omega.y * n.omega.y })
                    + (if n.fixed_rot[2] { 0.0 } else { n.omega.z * n.omega.z });
                ke += 0.5 * n.mass * v2 + 0.5 * n.inertia * w2;
                ke
            })
            .sum()
    }

    pub fn potential_energy_j(&self) -> f64 {
        let sc_pe = if self.cfg.self_contact_enabled {
            self.self_contact_potential_j()
        } else {
            0.0
        };
        self.potential_energy_with_sc(sc_pe)
    }

    fn potential_energy_with_sc(&self, self_contact_pe: f64) -> f64 {
        let mut pe = 0.0_f64;
        for n in &self.nodes {
            if !n.fixed_trans[1] {
                pe += n.mass * self.cfg.gravity * n.pos.y;
            }
        }
        for el in &self.elements {
            if !el.eroded {
                pe += el.last_internal_energy + el.last_hg_energy;
            }
        }
        for sw in &self.spotwelds {
            if !sw.failed {
                pe += sw.last_energy;
            }
        }
        if let Some(wx) = self.wall_x {
            let k_w = self.cfg.wall_stiffness_n_m;
            for n in &self.nodes {
                if n.wall_contactable {
                    let pen = n.pos.x - wx;
                    if pen > 0.0 {
                        pe += 0.5 * k_w * pen * pen;
                    }
                }
            }
        }
        if self.cfg.self_contact_enabled {
            pe += self_contact_pe;
        }
        pe
    }

    /// Hourglass-to-internal energy ratio `(E_hg_elastic + W_hg_viscous) / (E_int + W_plastic)`.
    pub fn hourglass_energy_ratio(&self) -> f64 {
        let denom = self.total_internal_energy_j + self.plastic_loss_j;
        if denom > 1.0e-12 {
            (self.total_hg_energy_j + self.hg_viscous_loss_j) / denom
        } else {
            0.0
        }
    }

    pub fn eroded_count(&self) -> usize {
        self.elements.iter().filter(|e| e.eroded).count()
    }

    pub fn failed_spotweld_count(&self) -> usize {
        self.spotwelds.iter().filter(|w| w.failed).count()
    }

    #[inline]
    pub fn forces_slice(&self) -> &[Vec3] {
        &self.forces
    }

    #[inline]
    pub fn torques_slice(&self) -> &[Vec3] {
        &self.torques
    }

    #[inline(always)]
    fn lookup_sc_cell(&self, key: u64) -> &[(u64, usize)] {
        if self.sc_table.is_empty() {
            return &[];
        }
        let mask = self.sc_mask;
        let mut idx = sc_slot(key, mask);
        loop {
            let (k, start, end) = self.sc_table[idx];
            if k == key {
                return &self.sc_cells[start as usize..end as usize];
            }
            if k == SC_EMPTY {
                return &[];
            }
            idx = (idx + 1) & mask;
        }
    }

    fn self_contact_potential_j(&self) -> f64 {
        let r = self.cfg.self_contact_thickness_m;
        if r <= 0.0 || self.nodes.len() < 4 || self.sc_cells.is_empty() {
            return 0.0;
        }
        let inv_r = 1.0 / r.max(1.0e-4);
        let r2 = r * r;
        let k_sc = self.cfg.self_contact_stiffness_n_m;
        let mut pe = 0.0_f64;
        for (i, nd) in self.nodes.iter().enumerate() {
            let pi = nd.pos;
            let Some((gx, gy, gz)) = hash_cell_opt(pi, inv_r) else {
                continue;
            };
            for dx in -1..=1 {
                for dy in -1..=1 {
                    for dz in -1..=1 {
                        let key = hash_cell(gx + dx, gy + dy, gz + dz);
                        for &(_, j) in self.lookup_sc_cell(key) {
                            if j <= i {
                                continue;
                            }
                            let d = self.nodes[j].pos - pi;
                            let d2 = d.length_sq();
                            if d2 < r2 && d2 > 1.0e-18 {
                                if self.excluded_pairs.contains(&pair_key(i, j)) {
                                    continue;
                                }
                                let pen = r - d2.sqrt();
                                pe += 0.5 * k_sc * pen * pen;
                            }
                        }
                    }
                }
            }
        }
        pe
    }

    fn rebuild_self_contact_grid(&mut self) {
        self.sc_cells.clear();
        let r = self.cfg.self_contact_thickness_m.max(1.0e-4);
        let inv_r = 1.0 / r;
        for (i, n) in self.nodes.iter().enumerate() {
            if let Some((gx, gy, gz)) = hash_cell_opt(n.pos, inv_r) {
                self.sc_cells.push((hash_cell(gx, gy, gz), i));
            }
        }
        self.sc_cells.sort_unstable_by_key(|&(k, _)| k);
        let n = self.sc_cells.len();
        if n == 0 {
            self.sc_table.clear();
            self.sc_mask = 0;
            return;
        }
        let cap = (n * 4).next_power_of_two().max(64);
        self.sc_table.clear();
        self.sc_table.resize(cap, (SC_EMPTY, 0, 0));
        let mask = cap - 1;
        self.sc_mask = mask;
        let mut start = 0usize;
        while start < n {
            let key = self.sc_cells[start].0;
            let mut end = start + 1;
            while end < n && self.sc_cells[end].0 == key {
                end += 1;
            }
            let mut slot = sc_slot(key, mask);
            while self.sc_table[slot].0 != SC_EMPTY {
                slot = (slot + 1) & mask;
            }
            self.sc_table[slot] = (key, start as u32, end as u32);
            start = end;
        }
    }

    /// Evaluates internal BT shell forces, hourglass control, spot-welds, barrier, and self-contact.
    pub fn compute_forces(&mut self, advance_state: bool) {
        self.forces.fill(Vec3::ZERO);
        self.torques.fill(Vec3::ZERO);
        let h = self.cfg.dt_s;

        // Gravity & external point loads
        for (i, n) in self.nodes.iter().enumerate() {
            self.forces[i].y -= n.mass * self.cfg.gravity;
        }
        for &(nid, f) in &self.external_loads {
            self.forces[nid] += f;
        }

        // Rigid barrier contact (x = wall_x, normal -X) with optional inelastic hysteretic damping
        let mut wall_f_sum = 0.0_f64;
        if let Some(wx) = self.wall_x {
            let k_w = self.cfg.wall_stiffness_n_m;
            let z_wall = self.cfg.wall_damping_ratio;
            for (i, n) in self.nodes.iter().enumerate() {
                if n.wall_contactable {
                    let pen = n.pos.x - wx;
                    if pen > 0.0 {
                        let f_el = k_w * pen;
                        let mut f_tot = f_el;
                        if z_wall > 0.0 {
                            let zeta = if n.vel.x < 0.0 { z_wall * 2.0 } else { z_wall };
                            let c_w = 2.0 * zeta * (k_w * n.mass).sqrt();
                            let f_damp = (c_w * n.vel.x).max(-0.9 * f_el);
                            if advance_state && f_damp * n.vel.x > 0.0 {
                                self.damping_loss_j += f_damp * n.vel.x * h;
                            }
                            f_tot = (f_el + f_damp).max(0.0);
                        }
                        self.forces[i].x -= f_tot;
                        wall_f_sum += f_tot;
                    }
                }
            }
        }
        self.last_wall_force_n = wall_f_sum;

        // Self-contact via sorted spatial hash (rebuild sorted buckets every ~10 us physical interval)
        let mut sc_pe = 0.0_f64;
        if self.cfg.self_contact_enabled && self.cfg.self_contact_thickness_m > 0.0 {
            let sc_stride = (1.0e-5 / h.max(1.0e-9)).round().clamp(1.0, 16.0) as usize;
            if !advance_state || self.sc_step_counter.is_multiple_of(sc_stride) || self.sc_cells.is_empty() {
                self.rebuild_self_contact_grid();
            }
            if advance_state {
                self.sc_step_counter += 1;
            }
            let r = self.cfg.self_contact_thickness_m;
            let inv_r = 1.0 / r.max(1.0e-4);
            let r2 = r * r;
            let k_sc = self.cfg.self_contact_stiffness_n_m;
            let track_sc_pe = self.nodes.len() >= 4 && !self.sc_cells.is_empty();
            let sc_table = &self.sc_table;
            let sc_mask = self.sc_mask;
            let sc_cells = &self.sc_cells;
            if !sc_table.is_empty() {
                for i in 0..self.nodes.len() {
                    let pi = self.nodes[i].pos;
                    let Some((gx, gy, gz)) = hash_cell_opt(pi, inv_r) else {
                        continue;
                    };
                    for dx in -1..=1 {
                        for dy in -1..=1 {
                            for dz in -1..=1 {
                                let key = hash_cell(gx + dx, gy + dy, gz + dz);
                                let mut slot = sc_slot(key, sc_mask);
                                let slice = loop {
                                    let (k, start, end) = sc_table[slot];
                                    if k == key {
                                        break &sc_cells[start as usize..end as usize];
                                    }
                                    if k == SC_EMPTY {
                                        break &[][..];
                                    }
                                    slot = (slot + 1) & sc_mask;
                                };
                                for &(_, j) in slice {
                                    if j <= i {
                                        continue;
                                    }
                                    let d = self.nodes[j].pos - pi;
                                    let d2 = d.length_sq();
                                    if d2 < r2 && d2 > 1.0e-18 {
                                        if self.excluded_pairs.contains(&pair_key(i, j)) {
                                            continue;
                                        }
                                        let dist = d2.sqrt();
                                        let pen = r - dist;
                                        if track_sc_pe {
                                            sc_pe += 0.5 * k_sc * pen * pen;
                                        }
                                        let dir = d * (1.0 / dist);
                                        let f = dir * (k_sc * pen);
                                        self.forces[i] -= f;
                                        self.forces[j] += f;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        self.last_self_contact_pe_j = sc_pe;

        // Spot-weld constraints
        let sw_fail_on = self.cfg.spotweld_failure_enabled;
        for sw in &mut self.spotwelds {
            if sw.failed {
                sw.last_energy = 0.0;
                continue;
            }
            let d = self.nodes[sw.node_b].pos - self.nodes[sw.node_a].pos;
            let dv = self.nodes[sw.node_b].vel - self.nodes[sw.node_a].vel;
            let (disp, d_vel) = if sw.rest_len <= 1.0e-6 {
                (d, dv)
            } else {
                let len = d.length().max(1.0e-12);
                let dir = d * (1.0 / len);
                (dir * (len - sw.rest_len), dir * dv.dot(dir))
            };
            let f_el = disp * sw.k_s;
            let f_damp = d_vel * sw.c_damp;
            sw.last_energy = 0.5 * sw.k_s * disp.length_sq();

            if advance_state && sw.c_damp > 0.0 {
                self.damping_loss_j += sw.c_damp * d_vel.length_sq() * h;
            }
            if sw_fail_on && advance_state {
                // Normal/shear combined failure criterion: (f_n / S_n)^n + (f_s / S_s)^m >= 1
                let f_mag = f_el.length();
                let ratio =
                    libm::pow(f_mag / sw.ss_n.min(sw.sn_n).max(1.0), sw.m_exp.min(sw.n_exp));
                if !ratio.is_finite() || ratio >= 1.0 {
                    sw.failed = true;
                    sw.last_energy = 0.0;
                    continue;
                }
            }
            let f_tot = f_el + f_damp;
            self.forces[sw.node_a] += f_tot;
            self.forces[sw.node_b] -= f_tot;
        }

        // Co-rotational Belytschko-Tsay 4-node thin-shell elements
        let plasticity_on = self.cfg.plasticity_enabled;
        let rate_on = self.cfg.rate_sensitivity_enabled;
        let erosion_on = self.cfg.erosion_enabled;
        let hg_k_alpha = self.cfg.hg_stiffness_coeff;
        let hg_v_alpha = self.cfg.hg_viscous_coeff;
        let drill_alpha = self.cfg.drilling_coeff;
        let damp_ratio = self.cfg.damping_ratio;

        let mut sum_int_e = 0.0_f64;
        let mut sum_hg_e = 0.0_f64;

        for el in &mut self.elements {
            if el.eroded {
                el.last_internal_energy = 0.0;
                el.last_hg_energy = 0.0;
                continue;
            }

            let [n0, n1, n2, n3] = el.nodes;
            let x = [
                self.nodes[n0].pos,
                self.nodes[n1].pos,
                self.nodes[n2].pos,
                self.nodes[n3].pos,
            ];
            let v = [
                self.nodes[n0].vel,
                self.nodes[n1].vel,
                self.nodes[n2].vel,
                self.nodes[n3].vel,
            ];
            let w = [
                self.nodes[n0].omega,
                self.nodes[n1].omega,
                self.nodes[n2].omega,
                self.nodes[n3].omega,
            ];

            // Build co-rotational local frame (e1, e2, e3)
            let r31 = x[2] - x[0];
            let r42 = if el.is_tri { x[1] - x[0] } else { x[3] - x[1] };
            let n_raw = r31.cross(r42);
            let n_len = n_raw.length();
            if !n_len.is_finite() || n_len <= 1.0e-16 {
                if advance_state && erosion_on {
                    el.eroded = true;
                    self.eroded_energy_j += el.last_internal_energy + el.last_hg_energy;
                    el.last_internal_energy = 0.0;
                    el.last_hg_energy = 0.0;
                }
                continue;
            }
            let e3 = n_raw * (1.0 / n_len);
            let s_axis = if el.is_tri {
                x[1] - x[0]
            } else {
                (x[1] - x[0]) + (x[2] - x[3])
            };
            let s_proj = s_axis - e3 * s_axis.dot(e3);
            let e1 = match s_proj.try_normalize(1.0e-14) {
                Some(u) => u,
                None => {
                    if advance_state && erosion_on {
                        el.eroded = true;
                        self.eroded_energy_j += el.last_internal_energy + el.last_hg_energy;
                        el.last_internal_energy = 0.0;
                        el.last_hg_energy = 0.0;
                    }
                    continue;
                }
            };
            let e2 = e3.cross(e1).normalize();
            let r_mat = DMat3::from_cols(e1, e2, e3);
            let rt_mat = r_mat.transpose();

            let x_c = if el.is_tri {
                (x[0] + x[1] + x[2]) * (1.0 / 3.0)
            } else {
                (x[0] + x[1] + x[2] + x[3]) * 0.25
            };
            let mut lx = [0.0_f64; 4];
            let mut ly = [0.0_f64; 4];
            let mut lvx = [0.0_f64; 4];
            let mut lvy = [0.0_f64; 4];
            let mut lvz = [0.0_f64; 4];
            let mut lwx = [0.0_f64; 4];
            let mut lwy = [0.0_f64; 4];
            let mut lwz = [0.0_f64; 4];

            for i in 0..4 {
                let lp = rt_mat * (x[i] - x_c);
                lx[i] = lp.x;
                ly[i] = lp.y;
                let lv = rt_mat * v[i];
                lvx[i] = lv.x;
                lvy[i] = lv.y;
                lvz[i] = lv.z;
                let lw = rt_mat * w[i];
                lwx[i] = lw.x;
                lwy[i] = lw.y;
                lwz[i] = lw.z;
            }

            // Shape function derivatives at centroid
            let (area, b, c) = if el.is_tri {
                let two_a = (lx[1] - lx[0]) * (ly[2] - ly[0]) - (lx[2] - lx[0]) * (ly[1] - ly[0]);
                if !two_a.is_finite() || two_a <= 1.0e-16 {
                    if advance_state && erosion_on {
                        el.eroded = true;
                        self.eroded_energy_j += el.last_internal_energy + el.last_hg_energy;
                        el.last_internal_energy = 0.0;
                        el.last_hg_energy = 0.0;
                    }
                    continue;
                }
                let inv_2a = 1.0 / two_a;
                let b0 = (ly[1] - ly[2]) * inv_2a;
                let b1 = (ly[2] - ly[0]) * inv_2a;
                let b2 = (ly[0] - ly[1]) * inv_2a;
                let c0 = (lx[2] - lx[1]) * inv_2a;
                let c1 = (lx[0] - lx[2]) * inv_2a;
                let c2 = (lx[1] - lx[0]) * inv_2a;
                (0.5 * two_a, [b0, b1, b2, 0.0], [c0, c1, c2, 0.0])
            } else {
                let two_a =
                    (lx[2] - lx[0]) * (ly[3] - ly[1]) - (lx[3] - lx[1]) * (ly[2] - ly[0]);
                if !two_a.is_finite() || two_a <= 1.0e-16 {
                    if advance_state && erosion_on {
                        el.eroded = true;
                        self.eroded_energy_j += el.last_internal_energy + el.last_hg_energy;
                        el.last_internal_energy = 0.0;
                        el.last_hg_energy = 0.0;
                    }
                    continue;
                }
                let inv_2a = 1.0 / two_a;
                let b0 = (ly[1] - ly[3]) * inv_2a;
                let b1 = (ly[2] - ly[0]) * inv_2a;
                let c0 = (lx[3] - lx[1]) * inv_2a;
                let c1 = (lx[0] - lx[2]) * inv_2a;
                (0.5 * two_a, [b0, b1, -b0, -b1], [c0, c1, -c0, -c1])
            };
            el.last_area = area;

            // Strain rates in co-rotational frame
            let mut eps_dot_xx_m = 0.0;
            let mut eps_dot_yy_m = 0.0;
            let mut gam_dot_xy_m = 0.0;
            let mut kap_dot_xx = 0.0;
            let mut kap_dot_yy = 0.0;
            let mut kap_dot_xy = 0.0;
            let mut wz_sum = 0.0;
            let mut spin_z = 0.0;
            let mut wx_avg = 0.0;
            let mut wy_avg = 0.0;
            let mut wz_dx = 0.0;
            let mut wz_dy = 0.0;

            let cnt_f = if el.is_tri { 3.0 } else { 4.0 };
            for i in 0..4 {
                eps_dot_xx_m += b[i] * lvx[i];
                eps_dot_yy_m += c[i] * lvy[i];
                gam_dot_xy_m += c[i] * lvx[i] + b[i] * lvy[i];
                kap_dot_xx += b[i] * lwy[i];
                kap_dot_yy -= c[i] * lwx[i];
                kap_dot_xy += c[i] * lwy[i] - b[i] * lwx[i];
                wz_dx += b[i] * lvz[i];
                wz_dy += c[i] * lvz[i];
                wx_avg += lwx[i];
                wy_avg += lwy[i];
                wz_sum += lwz[i];
                spin_z += 0.5 * (b[i] * lvy[i] - c[i] * lvx[i]);
            }
            wx_avg /= cnt_f;
            wy_avg /= cnt_f;
            let wz_avg = wz_sum / cnt_f;
            let gam_dot_xz = wz_dx + wy_avg;
            let gam_dot_yz = wz_dy - wx_avg;

            // Constitutive integration across Gauss-Lobatto thickness layers
            let young = el.mat.youngs_modulus_pa;
            let nu = el.mat.poissons_ratio;
            let g_mod = young / (2.0 * (1.0 + nu));
            let c_plane = young / (1.0 - nu * nu);
            let half_over_young = 0.5 / young;
            let two_nu = 2.0 * nu;
            let two_one_plus_nu = 2.0 * (1.0 + nu);
            let k_shear = 5.0 / 6.0;
            let thick = el.thickness;
            let half_thick = 0.5 * thick;
            let nip = el.ip.len();
            let (zetas, weights) = gauss_lobatto_rule(nip);
            let mem_rate2 = eps_dot_xx_m * eps_dot_xx_m
                + eps_dot_yy_m * eps_dot_yy_m
                + 0.5 * gam_dot_xy_m * gam_dot_xy_m;

            let mut n_xx = 0.0;
            let mut n_yy = 0.0;
            let mut n_xy = 0.0;
            let mut m_xx = 0.0;
            let mut m_yy = 0.0;
            let mut m_xy = 0.0;
            let mut int_e_el = 0.0;
            let mut max_ep = 0.0_f64;

            for k in 0..nip {
                let zk = half_thick * zetas[k];
                let dzk = half_thick * weights[k];
                let deps_xx = (eps_dot_xx_m + zk * kap_dot_xx) * h;
                let deps_yy = (eps_dot_yy_m + zk * kap_dot_yy) * h;
                let dgam_xy = (gam_dot_xy_m + zk * kap_dot_xy) * h;

                let st_prev = el.ip[k];
                let d_sxx = c_plane * (deps_xx + nu * deps_yy);
                let d_syy = c_plane * (deps_yy + nu * deps_xx);
                let d_sxy = g_mod * dgam_xy;

                let s_tr_xx = st_prev.sigma_xx + d_sxx;
                let s_tr_yy = st_prev.sigma_yy + d_syy;
                let s_tr_xy = st_prev.sigma_xy + d_sxy;

                let mut s_xx = s_tr_xx;
                let mut s_yy = s_tr_yy;
                let mut s_xy = s_tr_xy;
                let mut ep_new = st_prev.eps_p;
                let mut d_wp = 0.0;

                if advance_state && plasticity_on {
                    let vm_tr2 = (s_tr_xx * s_tr_xx - s_tr_xx * s_tr_yy + s_tr_yy * s_tr_yy
                        + 3.0 * s_tr_xy * s_tr_xy)
                        .max(0.0);
                    let sig_stat0 = el.mat.flow_stress(st_prev.eps_p);
                    // Cowper-Symonds rate_mult >= 1.0 always, so elastic layers strictly
                    // below static yield cannot yield; skip sqrt, eff_rate, and libm::pow.
                    let needs_check = sig_stat0 <= 0.0
                        || vm_tr2 >= sig_stat0 * sig_stat0 * (1.0 - 1.0e-12);
                    if needs_check {
                        let vm_tr = vm_tr2.sqrt();
                        if vm_tr > sig_stat0 || sig_stat0 < 0.0 {
                            let eff_rate = (mem_rate2
                                + (zk * kap_dot_xx).powi(2)
                                + (zk * kap_dot_yy).powi(2))
                            .sqrt();
                            let rate_mult = if rate_on && el.mat.cowper_symonds_d > 0.0 && eff_rate > 0.0 {
                                1.0 + libm::pow(
                                    eff_rate / el.mat.cowper_symonds_d,
                                    1.0 / el.mat.cowper_symonds_p.max(0.5),
                                )
                            } else {
                                1.0
                            };
                            if vm_tr > sig_stat0 * rate_mult {
                                // Simo-Taylor plane-stress J2 radial return in (p1, p2, p3) coordinates
                                let p1_tr = s_tr_xx + s_tr_yy;
                                let p2_tr = s_tr_xx - s_tr_yy;
                                let p3_tr = s_tr_xy;
                                let k1 = young / (3.0 * (1.0 - nu));
                                let k2 = 2.0 * g_mod;

                                let mut dgam = 0.0_f64;
                                for _iter in 0..8 {
                                    let d1 = 1.0 + k1 * dgam;
                                    let d2 = 1.0 + k2 * dgam;
                                    let p1 = p1_tr / d1;
                                    let p2 = p2_tr / d2;
                                    let p3 = p3_tr / d2;
                                    let vm2 = (0.25 * p1 * p1 + 0.75 * p2 * p2 + 3.0 * p3 * p3).max(0.0);
                                    let vm = vm2.sqrt();
                                    let dep = (2.0 / 3.0) * dgam * vm;
                                    let (sig_stat, h_mod) = el.mat.flow_stress_and_tangent(st_prev.eps_p + dep);
                                    let sig_y = sig_stat * rate_mult;
                                    let res = vm - sig_y;
                                    if res.abs() <= 1.0e-5 * sig_y.max(1.0) {
                                        break;
                                    }
                                    let d_vm2_dg = -0.5 * p1 * p1 * k1 / d1
                                        - (1.5 * p2 * p2 + 6.0 * p3 * p3) * k2 / d2;
                                    let d_vm_dg = if vm > 1.0e-12 {
                                        0.5 * d_vm2_dg / vm
                                    } else {
                                        -k2
                                    };
                                    let d_sig_dg = (2.0 / 3.0) * h_mod * rate_mult * (vm + dgam * d_vm_dg);
                                    let df = d_vm_dg - d_sig_dg;
                                    if df.abs() > 1.0e-12 {
                                        dgam = (dgam - res / df).max(0.0);
                                    } else {
                                        break;
                                    }
                                }

                                let d1 = 1.0 + k1 * dgam;
                                let d2 = 1.0 + k2 * dgam;
                                let p1 = p1_tr / d1;
                                let p2 = p2_tr / d2;
                                let p3 = p3_tr / d2;
                                s_xx = 0.5 * (p1 + p2);
                                s_yy = 0.5 * (p1 - p2);
                                s_xy = p3;
                                let vm = (s_xx * s_xx - s_xx * s_yy + s_yy * s_yy + 3.0 * s_xy * s_xy)
                                    .max(0.0)
                                    .sqrt();
                                let dep = (2.0 / 3.0) * dgam * vm;
                                ep_new = st_prev.eps_p + dep;
                                d_wp = vm * dep;
                            }
                        }
                    }
                }

                // Store updated stress only on advance_state; on initial probe keep zero
                let s_eval_xx = if advance_state { s_xx } else { st_prev.sigma_xx };
                let s_eval_yy = if advance_state { s_yy } else { st_prev.sigma_yy };
                let s_eval_xy = if advance_state { s_xy } else { st_prev.sigma_xy };

                if advance_state {
                    el.ip[k].sigma_xx = s_xx;
                    el.ip[k].sigma_yy = s_yy;
                    el.ip[k].sigma_xy = s_xy;
                    el.ip[k].eps_p = ep_new;
                    self.plastic_loss_j += area * dzk * d_wp;
                }
                max_ep = max_ep.max(ep_new);

                n_xx += dzk * s_eval_xx;
                n_yy += dzk * s_eval_yy;
                n_xy += dzk * s_eval_xy;
                m_xx += dzk * zk * s_eval_xx;
                m_yy += dzk * zk * s_eval_yy;
                m_xy += dzk * zk * s_eval_xy;

                // Elastic strain energy density: 0.5/E * (sxx^2 - 2 nu sxx syy + syy^2 + 2(1+nu) sxy^2)
                let w_el = half_over_young
                    * (s_eval_xx * s_eval_xx - two_nu * s_eval_xx * s_eval_yy
                        + s_eval_yy * s_eval_yy
                        + two_one_plus_nu * s_eval_xy * s_eval_xy);
                int_e_el += area * dzk * w_el;
            }
            el.last_max_eps_p = max_ep;

            // Check ductile plastic-strain erosion
            if advance_state && erosion_on && max_ep >= el.mat.failure_plastic_strain {
                el.eroded = true;
                self.eroded_energy_j += int_e_el + el.last_hg_energy;
                el.last_internal_energy = 0.0;
                el.last_hg_energy = 0.0;
                continue;
            }

            // Transverse shear resultants
            let qx_new = el.q_xz + k_shear * g_mod * thick * gam_dot_xz * h;
            let qy_new = el.q_yz + k_shear * g_mod * thick * gam_dot_yz * h;
            let qx_eval = if advance_state { qx_new } else { el.q_xz };
            let qy_eval = if advance_state { qy_new } else { el.q_yz };
            if advance_state {
                el.q_xz = qx_new;
                el.q_yz = qy_new;
            }
            let shear_e = 0.5 * area / (k_shear * g_mod * thick).max(1.0)
                * (qx_eval * qx_eval + qy_eval * qy_eval);
            el.last_internal_energy = int_e_el + shear_e;
            sum_int_e += el.last_internal_energy;

            // Flanagan-Belytschko orthogonal hourglass control (for 4-node quads)
            let mut lfx = [0.0_f64; 4];
            let mut lfy = [0.0_f64; 4];
            let mut lfz = [0.0_f64; 4];
            let mut ltx = [0.0_f64; 4];
            let mut lty = [0.0_f64; 4];
            let ltz = [0.0_f64; 4];

            let area_sqrt = area.sqrt();
            if !el.is_tri {
                let h_vec = [1.0, -1.0, 1.0, -1.0];
                let hx: f64 = h_vec.iter().zip(&lx).map(|(a, b)| a * b).sum();
                let hy: f64 = h_vec.iter().zip(&ly).map(|(a, b)| a * b).sum();
                let mut gamma = [0.0_f64; 4];
                for i in 0..4 {
                    gamma[i] = h_vec[i] - hx * b[i] - hy * c[i];
                }
                let bb_cc: f64 = b.iter().zip(&c).map(|(bi, ci)| bi * bi + ci * ci).sum();

                let qdot_x: f64 = gamma.iter().zip(&lvx).map(|(g, v)| g * v).sum();
                let qdot_y: f64 = gamma.iter().zip(&lvy).map(|(g, v)| g * v).sum();
                let qdot_w: f64 = gamma.iter().zip(&lvz).map(|(g, v)| g * v).sum();
                let qdot_tx: f64 = gamma.iter().zip(&lwx).map(|(g, w)| g * w).sum();
                let qdot_ty: f64 = gamma.iter().zip(&lwy).map(|(g, w)| g * w).sum();

                let gamma_sq: f64 = gamma.iter().map(|g| g * g).sum::<f64>().max(1.0);
                let km_hg = 0.5 * hg_k_alpha * young * thick * bb_cc * area / gamma_sq;
                let d_bend = young * thick * thick * thick / 12.0;
                let kb_hg = 0.5 * hg_k_alpha * d_bend * bb_cc * area / gamma_sq;
                let kw_hg = 0.5 * hg_k_alpha * d_bend * bb_cc * bb_cc * area / gamma_sq;

                let qx_hg = if advance_state { el.hg_qx + qdot_x * h } else { el.hg_qx };
                let qy_hg = if advance_state { el.hg_qy + qdot_y * h } else { el.hg_qy };
                let qw_hg = if advance_state { el.hg_qw + qdot_w * h } else { el.hg_qw };
                let qtx_hg = if advance_state { el.hg_qtx + qdot_tx * h } else { el.hg_qtx };
                let qty_hg = if advance_state { el.hg_qty + qdot_ty * h } else { el.hg_qty };

                if advance_state {
                    el.hg_qx = qx_hg;
                    el.hg_qy = qy_hg;
                    el.hg_qw = qw_hg;
                    el.hg_qtx = qtx_hg;
                    el.hg_qty = qty_hg;
                }

                // Viscous hourglass component
                let c_wave = (c_plane / el.mat.density_kg_m3).sqrt();
                let cm_visc = hg_v_alpha
                    * el.mat.density_kg_m3
                    * c_wave
                    * thick
                    * (bb_cc * area).sqrt()
                    * area_sqrt
                    / gamma_sq;
                let cb_visc = hg_v_alpha
                    * el.mat.density_kg_m3
                    * c_wave
                    * (thick * thick * thick / 12.0)
                    * area_sqrt
                    / gamma_sq;

                let fx_hg = km_hg * qx_hg + cm_visc * qdot_x;
                let fy_hg = km_hg * qy_hg + cm_visc * qdot_y;
                let fw_hg = kw_hg * qw_hg + cm_visc * 0.25 * qdot_w;
                let mtx_hg = kb_hg * qtx_hg + cb_visc * qdot_tx;
                let mty_hg = kb_hg * qty_hg + cb_visc * qdot_ty;

                if advance_state {
                    let visc_p = cm_visc * (qdot_x * qdot_x + qdot_y * qdot_y + 0.25 * qdot_w * qdot_w)
                        + cb_visc * (qdot_tx * qdot_tx + qdot_ty * qdot_ty);
                    self.hg_viscous_loss_j += visc_p * h;
                }

                el.last_hg_energy = 0.5 * km_hg * (qx_hg * qx_hg + qy_hg * qy_hg)
                    + 0.5 * kw_hg * qw_hg * qw_hg
                    + 0.5 * kb_hg * (qtx_hg * qtx_hg + qty_hg * qty_hg);
                sum_hg_e += el.last_hg_energy;

                for i in 0..4 {
                    lfx[i] += gamma[i] * fx_hg;
                    lfy[i] += gamma[i] * fy_hg;
                    lfz[i] += gamma[i] * fw_hg;
                    ltx[i] += gamma[i] * mtx_hg;
                    lty[i] += gamma[i] * mty_hg;
                }
            }

            // Rayleigh-like membrane/shear viscous damping (0 when damping_ratio == 0)
            let c_damp_m = if damp_ratio > 0.0 {
                let k_eq = young * thick * area_sqrt;
                let m_el = area * thick * el.mat.density_kg_m3;
                2.0 * damp_ratio * (k_eq * m_el).sqrt()
            } else {
                0.0
            };
            let damp_nxx = c_damp_m * eps_dot_xx_m;
            let damp_nyy = c_damp_m * eps_dot_yy_m;
            let damp_nxy = 0.5 * c_damp_m * gam_dot_xy_m;
            if advance_state && c_damp_m > 0.0 {
                let p_d = area
                    * (damp_nxx * eps_dot_xx_m
                        + damp_nyy * eps_dot_yy_m
                        + damp_nxy * gam_dot_xy_m);
                self.damping_loss_j += p_d * h;
            }

            // Drilling viscous stabilization bounded unconditionally below explicit stability limit
            let m_el = area * thick * el.mat.density_kg_m3;
            let i_node_el = (m_el / cnt_f) * ((thick * thick) / 12.0).max(area * 0.5);
            let c_drill = if damp_ratio > 0.0 && drill_alpha > 0.0 {
                (drill_alpha * i_node_el / h.max(1.0e-9)).min(0.15 * i_node_el / h.max(1.0e-9))
            } else {
                0.0
            };
            let cnt = if el.is_tri { 3 } else { 4 };
            let inv_cnt = 1.0 / (cnt as f64);

            for i in 0..cnt {
                let fx_int = area * (b[i] * (n_xx + damp_nxx) + c[i] * (n_xy + damp_nxy)) + lfx[i];
                let fy_int = area * (c[i] * (n_yy + damp_nyy) + b[i] * (n_xy + damp_nxy)) + lfy[i];
                let fz_int = area * (b[i] * qx_eval + c[i] * qy_eval) + lfz[i];

                let tx_int = area * (-c[i] * m_yy - b[i] * m_xy - inv_cnt * qy_eval) + ltx[i];
                let ty_int = area * (b[i] * m_xx + c[i] * m_xy + inv_cnt * qx_eval) + lty[i];
                let tz_int = c_drill * (lwz[i] - wz_avg) + ltz[i];
                if advance_state && c_drill > 0.0 {
                    let dw = lwz[i] - wz_avg;
                    self.damping_loss_j += c_drill * dw * dw * h;
                }
                let _ = spin_z;

                let f_glob = r_mat * Vec3::new(-fx_int, -fy_int, -fz_int);
                let t_glob = r_mat * Vec3::new(-tx_int, -ty_int, -tz_int);
                let nid = el.nodes[i];
                self.forces[nid] += f_glob;
                self.torques[nid] += t_glob;
            }
        }
        self.total_internal_energy_j = sum_int_e;
        self.total_hg_energy_j = sum_hg_e;
    }

    /// Advances the simulation by one explicit velocity-Verlet timestep `self.cfg.dt_s`.
    pub fn step(&mut self) -> Result<(), String> {
        let h = self.cfg.dt_s;
        if !h.is_finite() || h <= 0.0 {
            return Err(format!("invalid shell step dt_s = {h}"));
        }
        let n = self.nodes.len();
        if self.roll_pos.len() != n {
            self.roll_pos.resize(n, Vec3::ZERO);
            self.roll_vel.resize(n, Vec3::ZERO);
            self.roll_rot.resize(n, DQuat::IDENTITY);
            self.roll_omega.resize(n, Vec3::ZERO);
        }
        for i in 0..n {
            let nd = &self.nodes[i];
            if !nd.mass.is_finite() || nd.mass <= 0.0 || !nd.inertia.is_finite() || nd.inertia <= 0.0
            {
                return Err(format!(
                    "non-finite or non-positive shell mass/inertia at node {i} at t={:.6} s",
                    self.time_s
                ));
            }
            if !nd.pos.is_finite()
                || !nd.vel.is_finite()
                || !nd.omega.is_finite()
                || !dquat_finite(nd.rot)
                || !self.forces[i].is_finite()
                || !self.torques[i].is_finite()
            {
                return Err(format!(
                    "non-finite shell input state at node {i} at t={:.6} s",
                    self.time_s
                ));
            }
            self.roll_pos[i] = nd.pos;
            self.roll_vel[i] = nd.vel;
            self.roll_rot[i] = nd.rot;
            self.roll_omega[i] = nd.omega;
        }
        let prev_plastic = self.plastic_loss_j;
        let prev_damping = self.damping_loss_j;
        let prev_hg = self.hg_viscous_loss_j;
        let prev_eroded = self.eroded_energy_j;

        let half_h = 0.5 * h;

        for i in 0..n {
            let nd = &mut self.nodes[i];
            let inv_m = 1.0 / nd.mass;
            let inv_i = 1.0 / nd.inertia;
            let mut vh = nd.vel + self.forces[i] * (half_h * inv_m);
            let mut wh = nd.omega + self.torques[i] * (half_h * inv_i);
            if nd.fixed_trans[0] { vh.x = 0.0; }
            if nd.fixed_trans[1] { vh.y = 0.0; }
            if nd.fixed_trans[2] { vh.z = 0.0; }
            if nd.fixed_rot[0] { wh.x = 0.0; }
            if nd.fixed_rot[1] { wh.y = 0.0; }
            if nd.fixed_rot[2] { wh.z = 0.0; }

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

        self.compute_forces(true);

        for i in 0..n {
            let (v_new, w_new, bad) = {
                let nd = &self.nodes[i];
                let inv_m = 1.0 / nd.mass;
                let inv_i = 1.0 / nd.inertia;
                let mut v_new = self.vel_half[i] + self.forces[i] * (half_h * inv_m);
                let mut w_new = self.omega_half[i] + self.torques[i] * (half_h * inv_i);
                if nd.fixed_trans[0] { v_new.x = 0.0; }
                if nd.fixed_trans[1] { v_new.y = 0.0; }
                if nd.fixed_trans[2] { v_new.z = 0.0; }
                if nd.fixed_rot[0] { w_new.x = 0.0; }
                if nd.fixed_rot[1] { w_new.y = 0.0; }
                if nd.fixed_rot[2] { w_new.z = 0.0; }
                let bad = !v_new.is_finite()
                    || !w_new.is_finite()
                    || !nd.pos.is_finite()
                    || !dquat_finite(nd.rot)
                    || nd.pos.length_sq() > 1.0e8;
                (v_new, w_new, bad)
            };
            if bad {
                for j in 0..n {
                    let nd = &mut self.nodes[j];
                    nd.pos = self.roll_pos[j];
                    nd.vel = self.roll_vel[j];
                    nd.rot = self.roll_rot[j];
                    nd.omega = self.roll_omega[j];
                }
                self.plastic_loss_j = prev_plastic;
                self.damping_loss_j = prev_damping;
                self.hg_viscous_loss_j = prev_hg;
                self.eroded_energy_j = prev_eroded;
                self.compute_forces(false);
                return Err(format!("non-finite shell state at node {i} at t={:.6} s", self.time_s));
            }
            let nd = &mut self.nodes[i];
            nd.vel = v_new;
            nd.omega = w_new;
        }

        self.time_s += h;
        let e_now =
            self.kinetic_energy_j() + self.potential_energy_with_sc(self.last_self_contact_pe_j);
        let accounted = e_now
            + self.plastic_loss_j
            + self.damping_loss_j
            + self.hg_viscous_loss_j
            + self.eroded_energy_j;
        let res = (accounted - self.initial_total_e_j).abs();
        if res > self.max_abs_energy_residual_j {
            self.max_abs_energy_residual_j = res;
        }
        Ok(())
    }
}

fn element_area_3d(p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3, is_tri: bool) -> f64 {
    if is_tri {
        0.5 * (p1 - p0).cross(p2 - p0).length()
    } else {
        0.5 * (p2 - p0).cross(p3 - p1).length()
    }
}

/// Converts a normalized SI LS-DYNA deck into a `ThinShellMeshInput` ready for `ThinShellSim`.
pub fn mesh_from_lsdyna(deck: &NormalizedVehicleDeck) -> Result<ThinShellMeshInput, String> {
    let mut nid_to_idx: HashMap<i64, usize> = HashMap::with_capacity(deck.nodes.len());
    let init_v = deck
        .initial_velocities
        .first()
        .map(|iv| Vec3::new(iv.v[0], iv.v[1], iv.v[2]))
        .unwrap_or(Vec3::ZERO);

    let mut nodes: Vec<ShellNode> = Vec::with_capacity(deck.nodes.len());
    for (i, n) in deck.nodes.iter().enumerate() {
        nid_to_idx.insert(n.nid, i);
        let mut sn = ShellNode::new(
            Vec3::new(n.pos[0], n.pos[1], n.pos[2]),
            init_v,
            0.0,
            0.0,
            0,
        );
        sn.fixed_trans = [(n.tc & 1) != 0, (n.tc & 2) != 0, (n.tc & 4) != 0];
        sn.fixed_rot = [(n.rc & 1) != 0, (n.rc & 2) != 0, (n.rc & 4) != 0];
        nodes.push(sn);
    }

    let part_map: HashMap<i64, _> = deck.part_properties.iter().map(|p| (p.pid, p)).collect();
    let mut elements = Vec::with_capacity(deck.shells.len());
    for sh in &deck.shells {
        let p = part_map
            .get(&sh.pid)
            .ok_or_else(|| format!("missing part properties for pid={}", sh.pid))?;
        let n0 = nid_to_idx[&sh.nodes[0]];
        let n1 = nid_to_idx[&sh.nodes[1]];
        let n2 = nid_to_idx[&sh.nodes[2]];
        let n3 = nid_to_idx[&sh.nodes[3]];
        for &idx in &[n0, n1, n2, n3] {
            nodes[idx].part_id = sh.pid as u32;
        }
        let raw_mat = deck
            .materials
            .iter()
            .find(|m| m.mid() == p.mid)
            .ok_or_else(|| format!("missing material mid={}", p.mid))?;
        let mat = match raw_mat {
            LsMaterial::Elastic { ro, e, pr, .. } => ShellMaterial {
                name: format!("Elastic_{}", p.mid),
                youngs_modulus_pa: *e,
                poissons_ratio: *pr,
                density_kg_m3: *ro,
                yield_stress_pa: f64::INFINITY,
                hardening_modulus_pa: 0.0,
                hardening_curve: Vec::new(),
                cowper_symonds_d: 0.0,
                cowper_symonds_p: 1.0,
                failure_plastic_strain: f64::INFINITY,
            },
            LsMaterial::PiecewiseLinearPlasticity {
                ro,
                e,
                pr,
                sigy,
                etan,
                fail,
                c,
                p: cs_p,
                ..
            } => ShellMaterial {
                name: format!("MAT024_{}", p.mid),
                youngs_modulus_pa: *e,
                poissons_ratio: *pr,
                density_kg_m3: *ro,
                yield_stress_pa: *sigy,
                hardening_modulus_pa: *etan,
                hardening_curve: p.hardening_curve_pa.clone(),
                cowper_symonds_d: *c,
                cowper_symonds_p: *cs_p,
                failure_plastic_strain: *fail,
            },
        };
        elements.push(ShellElement::new_quad(
            [n0, n1, n2, n3],
            sh.pid as u32,
            p.thickness_m,
            p.nip,
            mat,
        ));
    }

    // Add lumped masses to nodes before element mass distribution
    for me in &deck.mass_elements {
        if let Some(&idx) = nid_to_idx.get(&me.nid) {
            nodes[idx].mass += me.mass;
            nodes[idx].inertia += me.mass * 0.01;
        }
    }

    let spotwelds = deck
        .weld_connections
        .iter()
        .map(|w| {
            let n1 = nid_to_idx[&w.n1];
            let n2 = nid_to_idx[&w.n2];
            SpotWeld {
                node_a: n1,
                node_b: n2,
                rest_len: (nodes[n2].pos - nodes[n1].pos).length(),
                k_n: 5.0e7,
                k_s: 5.0e7,
                c_damp: 50.0,
                sn_n: w.sn_n,
                ss_n: w.ss_n,
                n_exp: w.n_exp,
                m_exp: w.m_exp,
                failed: false,
                last_energy: 0.0,
            }
        })
        .collect();

    Ok(ThinShellMeshInput {
        nodes,
        elements,
        spotwelds,
    })
}

/// Builds a meshed rectangular cantilever plate along `+X` `[0, length_m]` x `[-width_m/2, width_m/2]`
/// in the `XY` plane (`Z = 0` normal), clamped at `x = 0`.
#[allow(clippy::too_many_arguments)]
pub fn build_cantilever_plate(
    length_m: f64,
    width_m: f64,
    thickness_m: f64,
    nx: usize,
    ny: usize,
    mat: ShellMaterial,
    tip_load_z_n: f64,
    cfg: ShellSolverConfig,
) -> ThinShellSim {
    let mut nodes = Vec::with_capacity((nx + 1) * (ny + 1));
    let dx = length_m / (nx as f64);
    let dy = width_m / (ny as f64);
    for ix in 0..=nx {
        for iy in 0..=ny {
            let x = (ix as f64) * dx;
            let y = -0.5 * width_m + (iy as f64) * dy;
            let mut nd = ShellNode::new(Vec3::new(x, y, 0.0), Vec3::ZERO, 0.0, 0.0, 1);
            nd.wall_contactable = false;
            if ix == 0 {
                nd.fixed_trans = [true, true, true];
                nd.fixed_rot = [true, true, true];
            }
            nodes.push(nd);
        }
    }
    let idx = |ix: usize, iy: usize| ix * (ny + 1) + iy;
    let mut elements = Vec::with_capacity(nx * ny);
    for ix in 0..nx {
        for iy in 0..ny {
            let n0 = idx(ix, iy);
            let n1 = idx(ix + 1, iy);
            let n2 = idx(ix + 1, iy + 1);
            let n3 = idx(ix, iy + 1);
            elements.push(ShellElement::new_quad([n0, n1, n2, n3], 1, thickness_m, 5, mat.clone()));
        }
    }
    let mut sim = ThinShellSim::new(nodes, elements, Vec::new(), None, cfg);
    // Distribute tip load across tip nodes (trapezoidal weights 0.5 on corners, 1.0 interior)
    let mut w_sum = 0.0;
    for iy in 0..=ny {
        w_sum += if iy == 0 || iy == ny { 0.5 } else { 1.0 };
    }
    for iy in 0..=ny {
        let wt = if iy == 0 || iy == ny { 0.5 } else { 1.0 } / w_sum;
        sim.external_loads
            .push((idx(nx, iy), Vec3::new(0.0, 0.0, tip_load_z_n * wt)));
    }
    sim.record_initial_energy();
    sim
}

/// Builds a 3D thin-walled rectangular box column (`width_m x height_m x thickness_m`)
/// along `+X` `[0, length_m]`, impacting a rigid wall at `x = length_m + gap_m`,
/// with a rigid backing plate mass at `x = 0`.
#[allow(clippy::too_many_arguments)]
pub fn build_box_column(
    width_m: f64,
    height_m: f64,
    thickness_m: f64,
    length_m: f64,
    nx: usize,
    n_side_w: usize,
    n_side_h: usize,
    backing_mass_kg: f64,
    speed_mps: f64,
    mat: ShellMaterial,
    imperfection_m: f64,
    cfg: ShellSolverConfig,
) -> ThinShellSim {
    // Perimeter ring nodes around the rectangle [-w/2..w/2] x [-h/2..h/2]
    let hw = 0.5 * width_m;
    let hh = 0.5 * height_m;
    let mut ring_yz: Vec<(f64, f64)> = Vec::new();
    // Bottom edge (-hw -> +hw at y=-hh)
    for i in 0..n_side_w {
        let f = (i as f64) / (n_side_w as f64);
        ring_yz.push((-hh, -hw + f * width_m));
    }
    // Right edge (-hh -> +hh at z=+hw)
    for i in 0..n_side_h {
        let f = (i as f64) / (n_side_h as f64);
        ring_yz.push((-hh + f * height_m, hw));
    }
    // Top edge (+hw -> -hw at y=+hh)
    for i in 0..n_side_w {
        let f = (i as f64) / (n_side_w as f64);
        ring_yz.push((hh, hw - f * width_m));
    }
    // Left edge (+hh -> -hh at z=-hw)
    for i in 0..n_side_h {
        let f = (i as f64) / (n_side_h as f64);
        ring_yz.push((hh - f * height_m, -hw));
    }

    let n_ring = ring_yz.len();
    let dx = length_m / (nx as f64);
    // Abramowicz-Jones half-fold wavelength H = 0.99 * C^(2/3) * t^(1/3)
    let c_mean = 0.5 * (width_m + height_m);
    let h_fold = 0.99 * libm::pow(c_mean, 2.0 / 3.0) * libm::pow(thickness_m, 1.0 / 3.0);

    let mut nodes = Vec::with_capacity((nx + 1) * n_ring);
    let back_node_mass = backing_mass_kg / (n_ring as f64);

    for ix in 0..=nx {
        let x = (ix as f64) * dx;
        // Symmetric-mode trigger imperfection near the impact end (first 2 folds)
        let dist_from_tip = length_m - x;
        let envelope = libm::exp(-dist_from_tip / (3.0 * h_fold));
        let sin_axial = libm::sin(std::f64::consts::PI * dist_from_tip / h_fold);
        for (ir, &(y0, z0)) in ring_yz.iter().enumerate() {
            // Symmetric buckling: opposite walls move in opposite normal directions
            let is_horiz_wall = (y0.abs() - hh).abs() < 1.0e-6 && (z0.abs() - hw).abs() > 1.0e-6;
            let is_vert_wall = (z0.abs() - hw).abs() < 1.0e-6 && (y0.abs() - hh).abs() > 1.0e-6;
            let (dy, dz) = if is_horiz_wall {
                (y0.signum() * imperfection_m * envelope * sin_axial, 0.0)
            } else if is_vert_wall {
                (0.0, -z0.signum() * imperfection_m * envelope * sin_axial)
            } else {
                (0.0, 0.0)
            };
            let _ = ir;
            let mut nd = ShellNode::new(
                Vec3::new(x, 0.5 + y0 + dy, z0 + dz),
                Vec3::new(speed_mps, 0.0, 0.0),
                0.0,
                0.0,
                1,
            );
            nd.wall_contactable = true;
            if ix == 0 {
                // Backing platen: moves as a rigid plug along X (clamps YZ + rotations at base)
                nd.fixed_trans = [false, true, true];
                nd.fixed_rot = [true, true, true];
            }
            nodes.push(nd);
        }
    }

    let mut elements = Vec::with_capacity(nx * n_ring);
    for ix in 0..nx {
        for ir in 0..n_ring {
            let ir_next = (ir + 1) % n_ring;
            let n0 = ix * n_ring + ir;
            let n1 = (ix + 1) * n_ring + ir;
            let n2 = (ix + 1) * n_ring + ir_next;
            let n3 = ix * n_ring + ir_next;
            elements.push(ShellElement::new_quad([n0, n1, n2, n3], 1, thickness_m, 5, mat.clone()));
        }
    }

    let mut sim = ThinShellSim::new(nodes, elements, Vec::new(), Some(length_m + 0.002), cfg);
    // Add backing mass on top of element tributary mass at ix == 0
    for node in &mut sim.nodes[..n_ring] {
        node.mass += back_node_mass;
        node.inertia += back_node_mass * 0.01;
    }
    sim.record_initial_energy();
    sim
}
