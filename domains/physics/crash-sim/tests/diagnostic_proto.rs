//! Integration tests for the upgraded physical diagnostic prototype (Test A & held-out Test B)
//! and extended energy conservation ledger including unloading, gravity, and firewall contact.

use crash_sim::diagnostic::{run_diagnostic, ProtoParams};
use std::path::PathBuf;

fn repo_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)
}

#[test]
fn upgraded_diagnostic_prototype_conserves_energy_with_unloading_and_gravity() {
    let params = ProtoParams::default();

    let a_base = run_diagnostic(
        "Test A Baseline",
        &repo_path("scenarios/validation_wall.bsn"),
        &repo_path("validation/test-a.pulse.csv"),
        &repo_path("validation/test-a.meta"),
        None,
    )
    .expect("Test A baseline");
    let a_up = run_diagnostic(
        "Test A Upgraded",
        &repo_path("scenarios/validation_wall.bsn"),
        &repo_path("validation/test-a.pulse.csv"),
        &repo_path("validation/test-a.meta"),
        Some(&params),
    )
    .expect("Test A upgraded");
    let b_base = run_diagnostic(
        "Test B Baseline",
        &repo_path("scenarios/validation_wall_b.bsn"),
        &repo_path("validation/test-b.pulse.csv"),
        &repo_path("validation/test-b.meta"),
        None,
    )
    .expect("Test B baseline");
    let b_up = run_diagnostic(
        "Test B Upgraded (held-out)",
        &repo_path("scenarios/validation_wall_b.bsn"),
        &repo_path("validation/test-b.pulse.csv"),
        &repo_path("validation/test-b.meta"),
        Some(&params),
    )
    .expect("Test B upgraded");

    for ev in [&a_base, &a_up, &b_base, &b_up] {
        // Total vehicle mass preserved identically (1330.0 kg A / 1377.0 kg B).
        assert!(
            (ev.total_mass_before_kg - ev.total_mass_after_kg).abs() < 1e-9,
            "{}: mass changed {} -> {}",
            ev.label,
            ev.total_mass_before_kg,
            ev.total_mass_after_kg
        );
        // Energy conservation budget < 2% of initial kinetic energy without faking residuals.
        assert!(
            ev.max_rel_residual < 0.02,
            "{}: energy residual {:.3}% >= 2.0%",
            ev.label,
            ev.max_rel_residual * 100.0
        );
    }

    for ev in [&a_up, &b_up] {
        assert_eq!(
            ev.ground_contacts_in_window, 0,
            "{}: chassis bottomed out on ground under gravity",
            ev.label
        );
        assert!(
            ev.unload_loss_j > 100.0,
            "{}: expected substantial unloading hysteresis dissipation, got {:.1} J",
            ev.label,
            ev.unload_loss_j
        );
        assert!(
            ev.max_firewall_contact_force_n > 10_000.0,
            "{}: expected engine-to-firewall bulkhead contact engagement, got {:.1} N",
            ev.label,
            ev.max_firewall_contact_force_n
        );
        // Elastic rebound magnitude should be tamed relative to zero-unloading baseline.
        assert!(
            ev.sim_dv.abs() < 17.0,
            "{}: expected unloading to curb rebound |dv|, got {:.2}",
            ev.label,
            ev.sim_dv
        );
    }
}
