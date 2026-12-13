use live_link::{FemAnalysisPayload, LiveDocument, MaterialSpec};

fn main() {
    let mut doc = LiveDocument::new();
    let cad = doc
        .publish_cad_part("chassis_rib", [0.5, 0.25, 0.08], MaterialSpec::aluminum_6061(), 320, 612)
        .expect("cad");
    let _ = doc
        .attach_fem_result(
            "chassis_rib",
            FemAnalysisPayload {
                max_von_mises_pa: 55.2e6,
                safety_factor: Some(5.0),
                max_displacement_m: 8.5e-5,
                natural_freq_hz: Some(240.0),
            },
        )
        .expect("fem");
    let body = doc.spawn_game_body("chassis_rib").expect("game body");
    let mass_diff = (cad.phys.mass_kg - body.mass_kg).abs();
    println!(
        "live_link_check: ok mass_kg={:.4} sf={:.2} mass_diff={:.2e}",
        body.mass_kg,
        body.fem_safety_factor.unwrap_or(0.0),
        mass_diff
    );
}
