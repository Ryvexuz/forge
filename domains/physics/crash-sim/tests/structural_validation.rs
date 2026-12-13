//! Negative controls and multi-vehicle validation for the geometry-driven
//! 6-DOF structural crash solver (`crash_sim::structural`).

use crash_sim::structural::{
    run_single_rail_validation, run_vehicle_crash, run_vehicle_crash_shell, BoxRailSection,
    ShellVehicleEval, StructuralEval, StructuralSim, StructuralSolverConfig, VehicleGeometrySpec,
    VehicleShellConfig,
};
use std::path::PathBuf;

fn repo_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn print_eval(ev: &StructuralEval) {
    eprintln!(
        "=== {} ===\n  mass={:.1} kg, CG_y={:.3} m, CG_behind_fa={:.3} m, derived_fw_clr={:?} m\n  \
         KE0={:.1} J, KE_end={:.1} J, rebound={:.2} m/s\n  \
         crush_static={:.4} m (ref={:?}), crush_dyn_max={:.4} m\n  \
         dv={:.2} m/s (ref={:?}), peak={:.1} m/s2 @ {:.4} s (ref={:?}), dur20mps2={:.4} s (ref={:?}), olc={:.1} (ref={:?})\n  \
         plastic_loss={:.1} J, damp_loss={:.1} J, num_defect={:.3} J ({:.4}% KE0), fw_force_max={:.1} N, ground_hits={}, fractured={}\n  \
         cora={:?}",
        ev.label,
        ev.total_mass_kg,
        ev.cg_height_m,
        ev.cg_behind_front_axle_m,
        ev.derived_firewall_clearance_m,
        ev.initial_ke_j,
        ev.final_ke_j,
        ev.rebound_speed_mps,
        ev.static_crush_m,
        ev.ref_static_crush_m,
        ev.max_dynamic_crush_m,
        ev.sim_dv_mps,
        ev.ref_dv_mps,
        ev.sim_peak_accel_mps2,
        ev.sim_peak_time_s,
        ev.ref_peak_accel_mps2,
        ev.sim_dur_s,
        ev.ref_dur_s,
        ev.sim_olc_mps2,
        ev.ref_olc_mps2,
        ev.plastic_loss_j,
        ev.damping_loss_j,
        ev.numerical_energy_defect_j,
        ev.max_rel_energy_residual * 100.0,
        ev.max_firewall_contact_force_n,
        ev.ground_contacts_in_window,
        ev.fractured_beams,
        ev.cora.map(|c| format!("{c}")),
    );
}

#[test]
fn neg_control_a_zero_plasticity_elastic_wall_impact() {
    // 1. Single elastic box rail rebounding from rigid wall: zero plasticity, zero damping.
    let section = BoxRailSection::reference_60x50x1_5_dp590();
    let cfg_rail = StructuralSolverConfig {
        dt_s: 5.0e-6,
        duration_s: 0.06,
        n_rail_segs: 4,
        plasticity_enabled: false,
        rate_sensitivity_enabled: false,
        fracture_enabled: false,
        damping_ratio: 0.0,
        gravity: 0.0,
        wall_stiffness_n_m: 1.0e7,
    };
    let mut rail_sim = StructuralSim::single_rail(section, 0.45, 4, 220.0, 10.0, cfg_rail)
        .expect("elastic rail");
    let n_rail = (cfg_rail.duration_s / cfg_rail.dt_s).round() as usize;
    for _ in 0..n_rail {
        rail_sim.step().expect("elastic rail step");
    }
    let rail_ke0 = rail_sim.initial_ke_j;
    let rail_ke_end = rail_sim.kinetic_energy_j();
    let rail_ke_diff = (rail_ke_end - rail_ke0).abs() / rail_ke0;
    let rail_defect = rail_sim.max_abs_energy_residual_j / rail_ke0;
    eprintln!(
        "NegControl(a) Elastic Rail: KE0={rail_ke0:.2} J, KE_end={rail_ke_end:.2} J, |dKE|/KE0={:.4}%, num_defect={:.6}%",
        rail_ke_diff * 100.0,
        rail_defect * 100.0,
    );
    assert_eq!(rail_sim.plastic_loss_j, 0.0);
    assert_eq!(rail_sim.damping_loss_j, 0.0);
    assert!(rail_defect < 1.0e-4, "rail num_defect={:.6}%", rail_defect * 100.0);
    assert!(
        rail_ke_diff < 0.005,
        "rail |KE_end - KE_0| / KE_0 = {:.4}% >= 0.5%",
        rail_ke_diff * 100.0
    );

    // 2. Full Accent 6-DOF vehicle structure with plasticity=false, damping=0, gravity=0.
    //    Verifies exact symplectic total-energy conservation across full 3D mesh + contacts.
    let spec = VehicleGeometrySpec::hyundai_accent_2012();
    let cfg = StructuralSolverConfig {
        dt_s: 5.0e-6,
        duration_s: 0.08,
        n_rail_segs: 4,
        plasticity_enabled: false,
        rate_sensitivity_enabled: false,
        fracture_enabled: false,
        damping_ratio: 0.0,
        gravity: 0.0,
        wall_stiffness_n_m: 1.0e7,
    };
    let mut sim = StructuralSim::from_vehicle_spec(&spec, 5.0, cfg).expect("from_vehicle_spec");
    let n_steps = (cfg.duration_s / cfg.dt_s).round() as usize;
    for _ in 0..n_steps {
        sim.step().expect("elastic step");
    }
    let ke0 = sim.initial_ke_j;
    let total_e_defect_rel = sim.max_abs_energy_residual_j / ke0;
    let total_e_end = sim.kinetic_energy_j() + sim.potential_energy_j();
    let total_e_rel_diff = (total_e_end - sim.initial_total_e_j).abs() / ke0;
    eprintln!(
        "NegControl(a) Elastic Full Vehicle: E0={:.2} J, E_end={total_e_end:.2} J, |dE_total|/KE0={:.6}%, max_num_defect={:.6}%",
        sim.initial_total_e_j,
        total_e_rel_diff * 100.0,
        total_e_defect_rel * 100.0,
    );
    assert_eq!(sim.plastic_loss_j, 0.0);
    assert_eq!(sim.damping_loss_j, 0.0);
    assert!(
        total_e_defect_rel < 1.0e-4,
        "symplectic numerical integration defect too large: {:.6}%",
        total_e_defect_rel * 100.0
    );
}

#[test]
fn neg_control_b_single_box_rail_abramowicz_jones_and_densification() {
    let section = BoxRailSection::reference_60x50x1_5_dp590();
    // Quasi-static / low-rate verification against static Abramowicz-Jones theoretical Pm
    let cfg_stat = StructuralSolverConfig {
        dt_s: 5.0e-6,
        duration_s: 0.08,
        n_rail_segs: 4,
        plasticity_enabled: true,
        rate_sensitivity_enabled: false,
        fracture_enabled: true,
        damping_ratio: 0.002,
        gravity: 0.0,
        wall_stiffness_n_m: 4.0e7,
    };
    let ev_stat = run_single_rail_validation(section, 0.45, 4, 220.0, 15.6, cfg_stat)
        .expect("single rail static");
    eprintln!(
        "NegControl(b) Single Rail (stat rate=off): {} | AJ_theo={:.1} N, sim_plateau={:.1} N (err={:.2}%), pre_dens={:.1} N, post_dens={:.1} N (ratio={:.2}x), max_strain={:.3}, res={:.4}%",
        ev_stat.section_desc,
        ev_stat.theoretical_aj_mean_force_n,
        ev_stat.simulated_plateau_mean_force_n,
        ev_stat.plateau_rel_err * 100.0,
        ev_stat.pre_densification_force_n,
        ev_stat.post_densification_force_n,
        ev_stat.densification_rise_ratio,
        ev_stat.max_crush_strain,
        ev_stat.max_rel_energy_residual * 100.0,
    );
    assert!(
        ev_stat.plateau_rel_err < 0.15,
        "plateau error {:.2}% >= 15%",
        ev_stat.plateau_rel_err * 100.0
    );
    assert!(
        ev_stat.max_crush_strain > 0.73,
        "rail did not reach kappa=0.73 densification: {:.3}",
        ev_stat.max_crush_strain
    );
    assert!(
        ev_stat.densification_rise_ratio > 1.30,
        "expected densification force rise > 1.30x, got {:.2}x",
        ev_stat.densification_rise_ratio
    );
    assert!(ev_stat.max_rel_energy_residual < 0.02);

    // Dynamic Cowper-Symonds check: rate sensitivity raises dynamic crush force above static
    let cfg_dyn = StructuralSolverConfig {
        rate_sensitivity_enabled: true,
        ..cfg_stat
    };
    let ev_dyn =
        run_single_rail_validation(section, 0.45, 4, 220.0, 15.6, cfg_dyn).expect("single rail dyn");
    eprintln!(
        "NegControl(b) Single Rail (CS rate=on): sim_plateau={:.1} N vs stat {:.1} N",
        ev_dyn.simulated_plateau_mean_force_n, ev_stat.simulated_plateau_mean_force_n
    );
    assert!(
        ev_dyn.simulated_plateau_mean_force_n > ev_stat.simulated_plateau_mean_force_n * 1.05,
        "Cowper-Symonds rate law did not elevate dynamic crush force"
    );
}

#[test]
fn neg_control_c_timestep_refinement_convergence() {
    let spec = VehicleGeometrySpec::hyundai_accent_2012();
    let cfg_h = StructuralSolverConfig {
        dt_s: 1.0e-5,
        duration_s: 0.18,
        n_rail_segs: 4,
        ..StructuralSolverConfig::default()
    };
    let cfg_h2 = StructuralSolverConfig {
        dt_s: 5.0e-6,
        duration_s: 0.18,
        n_rail_segs: 4,
        ..StructuralSolverConfig::default()
    };
    let ev_h = run_vehicle_crash(&spec, 56.2, cfg_h, None).expect("h");
    let ev_h2 = run_vehicle_crash(&spec, 56.2, cfg_h2, None).expect("h/2");

    let rel = |a: f64, b: f64| (a - b).abs() / a.abs().max(1.0e-6);
    let dv_diff = rel(ev_h.sim_dv_mps, ev_h2.sim_dv_mps);
    let crush_diff = rel(ev_h.static_crush_m, ev_h2.static_crush_m);
    let peak_diff = rel(ev_h.sim_peak_accel_mps2, ev_h2.sim_peak_accel_mps2);
    eprintln!(
        "NegControl(c) h->h/2: dv_diff={:.3}%, crush_diff={:.3}%, peak_diff={:.3}%",
        dv_diff * 100.0,
        crush_diff * 100.0,
        peak_diff * 100.0
    );
    assert!(dv_diff < 0.02, "dv changed {:.3}% >= 2%", dv_diff * 100.0);
    assert!(crush_diff < 0.02, "crush changed {:.3}% >= 2%", crush_diff * 100.0);
    assert!(peak_diff < 0.02, "peak changed {:.3}% >= 2%", peak_diff * 100.0);

    // Also verify spatial mesh refinement (n_rail_segs: 4 -> 8)
    let cfg_m2 = StructuralSolverConfig {
        dt_s: 5.0e-6,
        duration_s: 0.18,
        n_rail_segs: 8,
        ..StructuralSolverConfig::default()
    };
    let ev_m2 = run_vehicle_crash(&spec, 56.2, cfg_m2, None).expect("2x mesh");
    let dv_m_diff = rel(ev_h2.sim_dv_mps, ev_m2.sim_dv_mps);
    let crush_m_diff = rel(ev_h2.static_crush_m, ev_m2.static_crush_m);
    let peak_m_diff = rel(ev_h2.sim_peak_accel_mps2, ev_m2.sim_peak_accel_mps2);
    eprintln!(
        "NegControl(c) mesh 4->8 segs: dv_diff={:.3}%, crush_diff={:.3}%, peak_diff={:.3}%",
        dv_m_diff * 100.0,
        crush_m_diff * 100.0,
        peak_m_diff * 100.0
    );
    assert!(dv_m_diff < 0.05, "mesh dv changed {:.3}% >= 5%", dv_m_diff * 100.0);
    assert!(crush_m_diff < 0.05, "mesh crush changed {:.3}% >= 5%", crush_m_diff * 100.0);
}

#[test]
fn neg_control_d_multi_vehicle_validation_and_blind_controls() {
    let cfg = StructuralSolverConfig::default();

    // 1. Test A: 2012 Hyundai Accent GLS (56.2 km/h)
    let accent = VehicleGeometrySpec::hyundai_accent_2012();
    let ev_a = run_vehicle_crash(
        &accent,
        56.2,
        cfg,
        Some((
            &repo_path("validation/test-a.pulse.csv"),
            &repo_path("validation/test-a.meta"),
        )),
    )
    .expect("Test A");
    print_eval(&ev_a);

    // 2. Held-out Test B: 2012 Kia Rio LX (56.1 km/h, using Rio's own bay/clearance/mass spec)
    let rio = VehicleGeometrySpec::kia_rio_2012();
    assert_ne!(
        accent.firewall_clearance_m(),
        rio.firewall_clearance_m(),
        "Rio must derive its own clearance from Rio's bay geometry, not Accent's"
    );
    let ev_b = run_vehicle_crash(
        &rio,
        56.1,
        cfg,
        Some((
            &repo_path("validation/test-b.pulse.csv"),
            &repo_path("validation/test-b.meta"),
        )),
    )
    .expect("Test B");
    print_eval(&ev_b);

    // 3. Blind EV Sedan (no front powertrain)
    let ev_spec = VehicleGeometrySpec::blind_ev_sedan();
    let ev_blind = run_vehicle_crash(&ev_spec, 56.2, cfg, None).expect("Blind EV");
    print_eval(&ev_blind);

    // 4. Speed-scaling sanity check: Accent at 40.0 km/h vs 56.2 km/h
    let ev_40 = run_vehicle_crash(&accent, 40.0, cfg, None).expect("Accent 40 km/h");
    print_eval(&ev_40);

    for ev in [&ev_a, &ev_b, &ev_blind, &ev_40] {
        assert!(ev.cg_height_m <= 0.60, "{}: CG height {:.3} > 0.60 m", ev.label, ev.cg_height_m);
        assert_eq!(ev.ground_contacts_in_window, 0, "{}: chassis hit ground", ev.label);
        assert!(
            ev.max_rel_energy_residual <= 0.02,
            "{}: energy residual {:.3}% > 2%",
            ev.label,
            ev.max_rel_energy_residual * 100.0
        );
    }

    assert!(ev_a.max_firewall_contact_force_n > 10_000.0);
    assert!(ev_b.max_firewall_contact_force_n > 10_000.0);
    assert_eq!(ev_blind.max_firewall_contact_force_n, 0.0);
    assert!(ev_blind.derived_firewall_clearance_m.is_none());

    // Speed-scaling physical monotonicity
    assert!(
        ev_40.static_crush_m < ev_a.static_crush_m,
        "40 km/h crush {:.4} should be < 56.2 km/h crush {:.4}",
        ev_40.static_crush_m,
        ev_a.static_crush_m
    );
    assert!(
        ev_40.sim_dv_mps.abs() < ev_a.sim_dv_mps.abs(),
        "40 km/h |dv| {:.2} should be < 56.2 km/h |dv| {:.2}",
        ev_40.sim_dv_mps.abs(),
        ev_a.sim_dv_mps.abs()
    );
}

fn print_shell_eval(sev: &ShellVehicleEval) {
    print_eval(&sev.eval);
    eprintln!(
        "  [Shell FEA] elems={}, spotwelds={}, failed_welds={}, eroded={}, hg_ratio={:.3}%",
        sev.shell_element_count,
        sev.spotweld_count,
        sev.failed_spotwelds,
        sev.eroded_elements,
        sev.hourglass_ratio * 100.0,
    );
}

#[test]
fn shell_multi_vehicle_validation_and_blind_controls() {
    let cfg = VehicleShellConfig::default();

    let accent = VehicleGeometrySpec::hyundai_accent_2012();
    let sev_a = run_vehicle_crash_shell(
        &accent,
        56.2,
        cfg,
        Some((
            &repo_path("validation/test-a.pulse.csv"),
            &repo_path("validation/test-a.meta"),
        )),
    )
    .expect("Shell Test A");
    print_shell_eval(&sev_a);

    let rio = VehicleGeometrySpec::kia_rio_2012();
    let sev_b = run_vehicle_crash_shell(
        &rio,
        56.1,
        cfg,
        Some((
            &repo_path("validation/test-b.pulse.csv"),
            &repo_path("validation/test-b.meta"),
        )),
    )
    .expect("Shell Test B");
    print_shell_eval(&sev_b);

    let ev_spec = VehicleGeometrySpec::blind_ev_sedan();
    let sev_blind = run_vehicle_crash_shell(&ev_spec, 56.2, cfg, None).expect("Shell Blind EV");
    print_shell_eval(&sev_blind);

    let sev_40 = run_vehicle_crash_shell(&accent, 40.0, cfg, None).expect("Shell Accent 40 km/h");
    print_shell_eval(&sev_40);

    for sev in [&sev_a, &sev_b, &sev_blind, &sev_40] {
        let ev = &sev.eval;
        assert!(ev.cg_height_m <= 0.60, "{}: CG height {:.3} > 0.60 m", ev.label, ev.cg_height_m);
        assert_eq!(ev.ground_contacts_in_window, 0, "{}: chassis hit ground", ev.label);
        assert!(
            ev.max_rel_energy_residual <= 0.02,
            "{}: energy residual {:.3}% > 2%",
            ev.label,
            ev.max_rel_energy_residual * 100.0
        );
        assert!(
            sev.hourglass_ratio < 0.05,
            "{}: hourglass ratio {:.3}% >= 5%",
            ev.label,
            sev.hourglass_ratio * 100.0
        );
    }

    assert!(sev_a.eval.max_firewall_contact_force_n > 10_000.0);
    assert!(sev_b.eval.max_firewall_contact_force_n > 10_000.0);
    assert_eq!(sev_blind.eval.max_firewall_contact_force_n, 0.0);
    assert!(sev_blind.eval.derived_firewall_clearance_m.is_none());

    let iso_a = sev_a.eval.cora.expect("Test A CORA").iso18571;
    let iso_b = sev_b.eval.cora.expect("Test B CORA").iso18571;
    assert!(
        iso_a >= 0.75,
        "Test A ISO 18571 {:.4} must reach >= 0.75",
        iso_a
    );
    assert!(
        iso_b >= 0.75,
        "Test B ISO 18571 {:.4} must reach >= 0.75",
        iso_b
    );

    assert!(
        sev_40.eval.static_crush_m < sev_a.eval.static_crush_m,
        "40 km/h crush {:.4} should be < 56.2 km/h crush {:.4}",
        sev_40.eval.static_crush_m,
        sev_a.eval.static_crush_m
    );
    assert!(
        sev_40.eval.sim_dv_mps.abs() < sev_a.eval.sim_dv_mps.abs(),
        "40 km/h |dv| {:.2} should be < 56.2 km/h |dv| {:.2}",
        sev_40.eval.sim_dv_mps.abs(),
        sev_a.eval.sim_dv_mps.abs()
    );
}

#[test]
fn shell_timestep_convergence() {
    let accent = VehicleGeometrySpec::hyundai_accent_2012();
    let cfg_dt = VehicleShellConfig {
        duration_s: 0.090,
        ..VehicleShellConfig::default()
    };
    let cfg_half = VehicleShellConfig {
        dt_s: 0.5 * cfg_dt.dt_s,
        ..cfg_dt
    };
    let sev_dt = run_vehicle_crash_shell(&accent, 56.2, cfg_dt, None).expect("dt baseline");
    let sev_half = run_vehicle_crash_shell(&accent, 56.2, cfg_half, None).expect("dt/2");

    let crush_diff = (sev_dt.eval.max_dynamic_crush_m - sev_half.eval.max_dynamic_crush_m).abs()
        / sev_half.eval.max_dynamic_crush_m.max(1e-6);
    let dv_diff = (sev_dt.eval.sim_dv_mps - sev_half.eval.sim_dv_mps).abs()
        / sev_half.eval.sim_dv_mps.abs().max(1e-6);
    eprintln!(
        "SHELL DT CONVERGENCE: dyn_crush(dt={:.4} m, dt/2={:.4} m, diff={:.2}%) dv(dt={:.2}, dt/2={:.2}, diff={:.2}%) hg={:.3}%/{:.3}%",
        sev_dt.eval.max_dynamic_crush_m,
        sev_half.eval.max_dynamic_crush_m,
        crush_diff * 100.0,
        sev_dt.eval.sim_dv_mps,
        sev_half.eval.sim_dv_mps,
        dv_diff * 100.0,
        sev_dt.hourglass_ratio * 100.0,
        sev_half.hourglass_ratio * 100.0,
    );
    assert!(crush_diff < 0.05, "shell timestep crush convergence diff {:.3}% >= 5%", crush_diff * 100.0);
    assert!(dv_diff < 0.02, "shell timestep dv convergence diff {:.3}% >= 2%", dv_diff * 100.0);
    assert!(sev_half.hourglass_ratio < 0.05);
}
