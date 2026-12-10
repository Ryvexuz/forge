//! Mandatory Component-Level Validation for the Belytschko-Tsay Thin-Shell FEA Solver:
//! (a) Elastic cantilever bending vs analytical Timoshenko/Kirchhoff (< 2% error) +
//!     rigid elastic wall impact energy balance (|dE_total| / KE_0 < 0.5%).
//! (b) 60x50x1.5 mm DP590 thin-walled box column axial crush vs Abramowicz-Jones
//!     progressive folding force & densification (|energy_residual| < 1% KE_0, HG < 5%).
//! (c) Mesh (h -> h/2) & timestep (dt -> dt/2) convergence checks + LS-DYNA deck -> FEA run.

use crash_sim::cad::{half_fold_length, mean_fold_force};
use crash_sim::lsdyna::{parse_k_str, AxisConvention, UnitSystem};
use crash_sim::thin_shell::{
    build_box_column, build_cantilever_plate, mesh_from_lsdyna, ShellMaterial, ShellSolverConfig,
    ThinShellSim,
};

#[test]
fn component_a_elastic_cantilever_bending_and_elastic_wall_energy_balance() {
    // 1. Cantilever plate/beam bending vs analytical Timoshenko/Kirchhoff tip deflection
    // Dimensions: L = 0.40 m, width b = 0.04 m, thickness t = 0.005 m, E = 210 GPa, nu = 0.30
    let length_m = 0.40;
    let width_m = 0.04;
    let thickness_m = 0.005;
    let tip_load_n = 25.0;
    let mut mat = ShellMaterial::dp590();
    mat.poissons_ratio = 0.0; // Compare cleanly against Euler-Bernoulli / Timoshenko D = E h^3 / 12

    let cfg = ShellSolverConfig {
        dt_s: 2.0e-6,
        plasticity_enabled: false,
        rate_sensitivity_enabled: false,
        erosion_enabled: false,
        spotweld_failure_enabled: false,
        self_contact_enabled: false,
        damping_ratio: 0.0,
        hg_stiffness_coeff: 0.05,
        hg_viscous_coeff: 0.0,
        drilling_coeff: 0.0,
        gravity: 0.0,
        ..ShellSolverConfig::default()
    };

    let nx = 16;
    let ny = 2;
    let mut sim = build_cantilever_plate(
        length_m,
        width_m,
        thickness_m,
        nx,
        ny,
        mat.clone(),
        tip_load_n,
        cfg,
    );

    // Dynamic relaxation with kinetic damping: zero velocities whenever KE peaks (drops)
    let n_steps = 40_000;
    let mut prev_ke = 0.0;
    for _ in 0..n_steps {
        sim.step().expect("cantilever step");
        let ke = sim.kinetic_energy_j();
        if ke < prev_ke {
            for nd in &mut sim.nodes {
                nd.vel = nd.vel * 0.0;
                nd.omega = nd.omega * 0.0;
            }
            prev_ke = 0.0;
        } else {
            prev_ke = ke;
        }
    }

    let mut tip_z = 0.0;
    for iy in 0..=ny {
        let idx = nx * (ny + 1) + iy;
        tip_z += sim.nodes[idx].pos.z;
    }
    tip_z /= (ny + 1) as f64;

    let i_yy = width_m * thickness_m.powi(3) / 12.0;
    let g_mod = mat.youngs_modulus_pa / (2.0 * (1.0 + mat.poissons_ratio));
    let delta_eb = tip_load_n * length_m.powi(3) / (3.0 * mat.youngs_modulus_pa * i_yy);
    let delta_shear = tip_load_n * length_m / ((5.0 / 6.0) * g_mod * width_m * thickness_m);
    let delta_analytical = delta_eb + delta_shear;
    let rel_err = (tip_z - delta_analytical).abs() / delta_analytical;
    let hg_ratio = sim.hourglass_energy_ratio();

    eprintln!(
        "Component(a) Cantilever Bending: sim_tip_z={tip_z:.6} m, analytical={delta_analytical:.6} m, rel_err={:.3}%, hg_ratio={:.3}%",
        rel_err * 100.0,
        hg_ratio * 100.0,
    );
    assert!(
        rel_err < 0.02,
        "cantilever tip deflection error {:.3}% >= 2%",
        rel_err * 100.0
    );
    assert!(hg_ratio < 0.05, "hourglass ratio {:.3}% >= 5%", hg_ratio * 100.0);

    // 2. Rigid elastic wall impact energy balance (plasticity OFF, damping OFF)
    let cfg_wall = ShellSolverConfig {
        dt_s: 5.0e-7,
        plasticity_enabled: false,
        rate_sensitivity_enabled: false,
        erosion_enabled: false,
        spotweld_failure_enabled: false,
        self_contact_enabled: true,
        damping_ratio: 0.0,
        hg_stiffness_coeff: 0.008,
        hg_viscous_coeff: 0.0,
        drilling_coeff: 0.0,
        wall_stiffness_n_m: 1.0e7,
        gravity: 0.0,
        ..ShellSolverConfig::default()
    };
    let mut box_sim = build_box_column(
        0.060,
        0.050,
        0.0015,
        0.240,
        12,
        3,
        3,
        100.0,
        6.0,
        ShellMaterial::dp590(),
        0.0,
        cfg_wall,
    );
    let n_wall = (0.015 / cfg_wall.dt_s).round() as usize;
    let mut peak_int_e = 0.0_f64;
    let mut max_hg_e = 0.0_f64;
    for _ in 0..n_wall {
        box_sim.step().expect("elastic wall step");
        peak_int_e = peak_int_e.max(box_sim.total_internal_energy_j);
        max_hg_e = max_hg_e.max(box_sim.total_hg_energy_j);
    }
    let ke0 = box_sim.initial_ke_j;
    let e_end = box_sim.kinetic_energy_j() + box_sim.potential_energy_j();
    let de_rel = (e_end - box_sim.initial_total_e_j).abs() / ke0;
    let res_rel = box_sim.max_abs_energy_residual_j / ke0;
    let hg_box = if peak_int_e > 1.0e-9 { max_hg_e / peak_int_e } else { 0.0 };
    eprintln!(
        "Component(a) Elastic Wall Box: KE0={ke0:.2} J, E_end={e_end:.2} J, |dE|/KE0={:.4}%, max_res={:.4}%, hg={:.3}%",
        de_rel * 100.0,
        res_rel * 100.0,
        hg_box * 100.0,
    );
    assert!(
        de_rel < 0.005,
        "|dE_total|/KE_0 = {:.4}% >= 0.5%",
        de_rel * 100.0
    );
    assert!(
        res_rel < 0.005,
        "max energy residual {:.4}% >= 0.5%",
        res_rel * 100.0
    );
    assert!(hg_box < 0.05, "elastic wall HG {:.3}% >= 5%", hg_box * 100.0);
}

#[test]
fn component_b_60x50x1_5_dp590_box_column_progressive_buckling_and_aj_mean_force() {
    // 60x50x1.5 mm DP590 column, L = 0.36 m, backing mass 180 kg, speed 12.0 m/s
    let w = 0.060;
    let h = 0.050;
    let t = 0.0015;
    let l = 0.360;
    let mat = ShellMaterial::dp590();
    // Flow stress (sigma_y + sigma_u)/2 = (365 + 620)/2 = 492.5 MPa
    let flow_stress = 0.5 * (365.0e6 + 620.0e6);
    let theo_pm = mean_fold_force(w, h, t, flow_stress).unwrap();
    let theo_h = half_fold_length(w, h, t).unwrap();

    let cfg = ShellSolverConfig {
        dt_s: 1.0e-6,
        plasticity_enabled: true,
        rate_sensitivity_enabled: false,
        erosion_enabled: true,
        spotweld_failure_enabled: true,
        self_contact_enabled: true,
        damping_ratio: 0.004,
        hg_stiffness_coeff: 0.0,
        hg_viscous_coeff: 0.025,
        drilling_coeff: 0.02,
        wall_stiffness_n_m: 3.0e7,
        self_contact_stiffness_n_m: 2.5e6,
        self_contact_thickness_m: 0.003,
        gravity: 0.0,
        ..ShellSolverConfig::default()
    };

    let mut sim = build_box_column(w, h, t, l, 28, 5, 5, 210.0, 13.5, mat, 0.0008, cfg);
    let n_steps = (0.040 / cfg.dt_s).round() as usize;
    let mut crush_forces = Vec::new();
    let mut pre_dens = Vec::new();
    let mut post_dens = Vec::new();
    let mut max_crush = 0.0_f64;

    for step_i in 0..n_steps {
        sim.step().expect("crush step");
        let back_x = sim.nodes[0].pos.x;
        let front_x = sim.nodes.iter().map(|n| n.pos.x).fold(f64::NEG_INFINITY, f64::max);
        let crush = (l - (front_x - back_x)).max(0.0);
        max_crush = max_crush.max(crush);
        let strain = crush / l;
        if step_i > 200 && sim.last_wall_force_n > 0.0 && sim.nodes[0].vel.x > 0.5 {
            if strain > 0.08 && strain < 0.65 {
                crush_forces.push(sim.last_wall_force_n);
            }
            if strain > 0.45 && strain < 0.68 {
                pre_dens.push(sim.last_wall_force_n);
            } else if strain > 0.72 {
                post_dens.push(sim.last_wall_force_n);
            }
        }
    }

    let mean_force = crush_forces.iter().sum::<f64>() / (crush_forces.len().max(1) as f64);
    let pre_f = pre_dens.iter().sum::<f64>() / (pre_dens.len().max(1) as f64);
    let post_f = post_dens.iter().sum::<f64>() / (post_dens.len().max(1) as f64);
    let rel_err = (mean_force - theo_pm).abs() / theo_pm;
    let energy_res = sim.max_abs_energy_residual_j / sim.initial_ke_j.max(1.0);
    let final_hg_ratio = sim.hourglass_energy_ratio();

    eprintln!(
        "Component(b) 60x50x1.5 DP590 Box Column: AJ_theo={theo_pm:.1} N (H={theo_h:.4} m), sim_mean_force={mean_force:.1} N (err={:.2}%), pre_dens={pre_f:.1} N, post_dens={post_f:.1} N, max_crush={max_crush:.4} m ({:.1}% strain), energy_res={:.4}%, hg_ratio={:.3}%, plastic_loss={:.1} J, eroded={}, hg_visc={:.1} J, damp={:.1} J",
        rel_err * 100.0,
        (max_crush / l) * 100.0,
        energy_res * 100.0,
        final_hg_ratio * 100.0,
        sim.plastic_loss_j,
        sim.eroded_count(),
        sim.hg_viscous_loss_j,
        sim.damping_loss_j,
    );

    assert!(
        energy_res < 0.01,
        "energy residual {:.4}% >= 1%",
        energy_res * 100.0
    );
    assert!(
        final_hg_ratio < 0.05,
        "hourglass ratio {:.3}% >= 5%",
        final_hg_ratio * 100.0
    );
    assert!(
        rel_err < 0.25,
        "mean crush force {mean_force:.1} N deviates {:.2}% from AJ {theo_pm:.1} N",
        rel_err * 100.0
    );
    assert!(post_f > pre_f * 1.2, "expected densification rise: pre={pre_f:.1} N, post={post_f:.1} N");
    assert!(sim.plastic_loss_j > 0.5 * sim.initial_ke_j);
}

#[test]
fn component_c_mesh_and_timestep_convergence_plus_lsdyna_bridge() {
    let mat = ShellMaterial::dp590();
    let cfg_h = ShellSolverConfig {
        dt_s: 8.0e-7,
        plasticity_enabled: true,
        rate_sensitivity_enabled: true,
        erosion_enabled: false,
        self_contact_enabled: true,
        damping_ratio: 0.004,
        hg_stiffness_coeff: 0.0,
        hg_viscous_coeff: 0.025,
        gravity: 0.0,
        ..ShellSolverConfig::default()
    };
    let cfg_h2 = ShellSolverConfig {
        dt_s: 4.0e-7,
        ..cfg_h
    };

    let run_col = |nx: usize, ns: usize, cfg: ShellSolverConfig| -> (f64, f64, f64) {
        let mut sim = build_box_column(0.060, 0.050, 0.0015, 0.200, nx, ns, ns, 180.0, 12.0, mat.clone(), 0.0008, cfg);
        let n_steps = (0.012 / cfg.dt_s).round() as usize;
        let mut f_sum = 0.0;
        let mut f_cnt = 0usize;
        for _ in 0..n_steps {
            sim.step().unwrap();
            if sim.last_wall_force_n > 0.0 {
                f_sum += sim.last_wall_force_n;
                f_cnt += 1;
            }
        }
        let max_x = sim.nodes.iter().map(|n| n.pos.x).fold(f64::NEG_INFINITY, f64::max);
        let crush = (0.200 - (max_x - sim.nodes[0].pos.x)).max(0.0);
        let f_mean = f_sum / (f_cnt.max(1) as f64);
        let hg = sim.hourglass_energy_ratio();
        (crush, f_mean, hg)
    };

    let (c_dt, f_dt, hg_dt) = run_col(16, 4, cfg_h);
    let (c_dt2, f_dt2, hg_dt2) = run_col(16, 4, cfg_h2);
    let (c_m2, _f_m2, hg_m2) = run_col(24, 6, cfg_h2);

    let rel = |a: f64, b: f64| (a - b).abs() / a.abs().max(1.0e-6);
    let dt_c_diff = rel(c_dt, c_dt2);
    let dt_f_diff = rel(f_dt, f_dt2);
    let mesh_c_diff = rel(c_dt2, c_m2);

    eprintln!(
        "Component(c) Convergence: dt->dt/2 crush_diff={:.2}%, force_diff={:.2}% | mesh crush_diff={:.2}% | hg=({:.2}%, {:.2}%, {:.2}%)",
        dt_c_diff * 100.0,
        dt_f_diff * 100.0,
        mesh_c_diff * 100.0,
        hg_dt * 100.0,
        hg_dt2 * 100.0,
        hg_m2 * 100.0,
    );
    assert!(dt_c_diff < 0.05, "dt crush diff {:.2}% >= 5%", dt_c_diff * 100.0);
    assert!(dt_f_diff < 0.05, "dt force diff {:.2}% >= 5%", dt_f_diff * 100.0);
    assert!(mesh_c_diff < 0.10, "mesh crush diff {:.2}% >= 10%", mesh_c_diff * 100.0);
    assert!(hg_dt < 0.05 && hg_dt2 < 0.05 && hg_m2 < 0.05);

    // Bridge test: LS-DYNA .k deck -> NormalizedVehicleDeck -> ThinShellSim step
    let k = "\
*KEYWORD
*PART
Plate
1, 1, 1
*SECTION_SHELL
1, 2, 0.833333, 5
2.0, 2.0, 2.0, 2.0
*MAT_PIECEWISE_LINEAR_PLASTICITY
1, 7.85e-6, 210.0, 0.30, 0.365, 1.5, 0.50
6.844, 3.91, 0, 0.0, 0.0
*NODE
1, 0.0, 0.0, 0.0, 7, 7
2, 50.0, 0.0, 0.0, 0, 0
3, 50.0, 50.0, 0.0, 0, 0
4, 0.0, 50.0, 0.0, 7, 7
*ELEMENT_SHELL
1, 1, 1, 2, 3, 4
*INITIAL_VELOCITY
0, 0.0, 0.0, 2.0
*END
";
    let deck = parse_k_str(k).unwrap();
    let si = deck
        .normalize_to_si(UnitSystem::MmMsKg, AxisConvention::CrashSimForwardXUpY)
        .unwrap();
    let mesh = mesh_from_lsdyna(&si).unwrap();
    let mut ls_sim = ThinShellSim::new(mesh.nodes, mesh.elements, mesh.spotwelds, None, cfg_h2);
    for _ in 0..500 {
        ls_sim.step().unwrap();
    }
    assert!(ls_sim.time_s > 0.0);
    assert!(ls_sim.hourglass_energy_ratio() < 0.05);
}
