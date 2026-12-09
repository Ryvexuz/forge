//! Upgraded physical diagnostic comparison (`baseline` vs `engine lump + firewall contact +
//! calibrated unloading + gravity=9.81`) across Test A (Accent) and held-out Test B (Rio).

use crash_sim::diagnostic::{run_diagnostic, ProtoEval, ProtoParams};
use std::path::PathBuf;

fn repo_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

fn print_eval(e: &ProtoEval) {
    println!("=== {} ===", e.label);
    println!(
        "  mass={:.2}->{:.2}kg contact={:.4}s ground_hits={} max_fw_force={:.0}N",
        e.total_mass_before_kg,
        e.total_mass_after_kg,
        e.contact_s,
        e.ground_contacts_in_window,
        e.max_firewall_contact_force_n,
    );
    println!("  CORA/ISO18571: {}", e.cora);
    println!(
        "  Metrics (sim/ref): dv={:.2}/{:.2} peak={:.1}/{:.1} t_peak={:.4}/{:.4} dur={:.4}/{:.4} olc={:.1}/{:.1} crush={:.4}/{:.4}",
        e.sim_dv,
        e.ref_dv,
        e.sim_peak,
        e.ref_peak,
        e.sim_peak_time_s,
        e.ref_peak_time_s,
        e.sim_dur,
        e.ref_dur,
        e.sim_olc,
        e.ref_olc,
        e.static_crush_m,
        e.ref_static_crush_m,
    );
    println!(
        "  Energy (J): KE0={:.1} E0={:.1} E_end={:.1} | yield={:.1} unload={:.1} beam_damp={:.1} fw_damp={:.1} car={:.1} aero={:.1} col={:.1} | max_res={:.1} ({:.3}%)",
        e.initial_ke_j,
        e.initial_total_e_j,
        e.final_total_e_j,
        e.yield_loss_j,
        e.unload_loss_j,
        e.beam_damp_loss_j,
        e.firewall_damp_loss_j,
        e.car_loss_j,
        e.aero_loss_j,
        e.collision_loss_j,
        e.max_abs_residual_j,
        e.max_rel_residual * 100.0,
    );
}

fn main() {
    let params = ProtoParams::default();
    let cases = [
        (
            "Test A Baseline (Accent)",
            "scenarios/validation_wall.bsn",
            "validation/test-a.pulse.csv",
            "validation/test-a.meta",
            None,
        ),
        (
            "Test A Upgraded (Accent - engine/firewall/unload/gravity)",
            "scenarios/validation_wall.bsn",
            "validation/test-a.pulse.csv",
            "validation/test-a.meta",
            Some(&params),
        ),
        (
            "Test B Baseline (Rio)",
            "scenarios/validation_wall_b.bsn",
            "validation/test-b.pulse.csv",
            "validation/test-b.meta",
            None,
        ),
        (
            "Test B Upgraded (Rio - held-out blind evaluation)",
            "scenarios/validation_wall_b.bsn",
            "validation/test-b.pulse.csv",
            "validation/test-b.meta",
            Some(&params),
        ),
    ];

    for (label, bsn, pulse, meta, p) in cases {
        let ev = run_diagnostic(
            label,
            &repo_path(bsn),
            &repo_path(pulse),
            &repo_path(meta),
            p,
        )
        .expect(label);
        print_eval(&ev);
    }
}
