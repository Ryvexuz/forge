use desktop_studio::DesktopStudioApp;
use desktop_studio::project_docs::sim_analysis::{
    DOC_KEY, FORMAT_TAG, MAX_PAYLOAD_BYTES, capture, dirty_digest, install, prepare, reset,
};
use desktop_studio::studio_shell::SimStudioState;

fn sample_valid_payload() -> String {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.workspace.interactive.sim.cycle_preset();
    app.workspace.interactive.sim.supported_strip = true;
    app.workspace.interactive.sim.adjust_load(12.0);
    app.workspace.interactive.sim.adjust_stiffness(50.0);
    app.workspace.interactive.sim.length_m = 3.25;
    app.workspace.interactive.sim.solve_fem();
    capture(&app)
        .expect("capture valid app")
        .expect("mutated app must produce payload")
}

#[test]
fn doc_key_is_canonical_and_default_app_captures_none() {
    assert_eq!(DOC_KEY, "sim_analysis");

    let app = DesktopStudioApp::new_cpu_preview();
    assert_eq!(capture(&app).expect("capture default"), None);
    assert_eq!(dirty_digest(&app).expect("digest default"), None);
}

#[test]
fn roundtrip_preserves_authored_fields_and_recomputes_derived_metrics() {
    let mut src = DesktopStudioApp::new_cpu_preview();
    src.workspace.interactive.sim.cycle_preset(); // SimplySupported (1)
    src.workspace.interactive.sim.supported_strip = true;
    src.workspace.interactive.sim.adjust_load(12.0); // 24.0 kN
    src.workspace.interactive.sim.adjust_stiffness(50.0); // 250.0 GPa
    src.workspace.interactive.sim.length_m = 3.5;
    src.workspace.interactive.sim.solve_fem();

    let orig = src.workspace.interactive.sim.clone();
    assert_eq!(orig.preset_idx, 1);
    assert!(orig.supported_strip);
    assert_eq!(orig.load_kn, 24.0);
    assert_eq!(orig.stiffness_gpa, 250.0);
    assert_eq!(orig.length_m, 3.5);

    let payload = capture(&src)
        .expect("capture mutated")
        .expect("mutated sim must capture Some");
    let src_digest = dirty_digest(&src)
        .expect("digest mutated")
        .expect("mutated sim must produce digest");

    let prepared = prepare(&payload).expect("prepare captured payload");
    assert_eq!(prepared.preset_idx(), orig.preset_idx);
    assert_eq!(prepared.supported_strip(), orig.supported_strip);
    assert_eq!(prepared.load_kn().to_bits(), orig.load_kn.to_bits());
    assert_eq!(
        prepared.stiffness_gpa().to_bits(),
        orig.stiffness_gpa.to_bits()
    );
    assert_eq!(prepared.length_m().to_bits(), orig.length_m.to_bits());

    let mut dst = DesktopStudioApp::new_cpu_preview();
    // Seed stale transient fields to confirm install overwrites cleanly.
    dst.workspace.interactive.sim.relative_stress = Some([0.5; 16]);
    dst.workspace.interactive.sim.solver_label = "STALE SOLVER".to_owned();
    install(&mut dst, prepared);

    let got = &dst.workspace.interactive.sim;
    assert_eq!(got.preset_idx, orig.preset_idx);
    assert_eq!(got.supported_strip, orig.supported_strip);
    assert_eq!(got.load_kn.to_bits(), orig.load_kn.to_bits());
    assert_eq!(got.stiffness_gpa.to_bits(), orig.stiffness_gpa.to_bits());
    assert_eq!(got.length_m.to_bits(), orig.length_m.to_bits());

    // Derived outputs are deterministically recomputed and self-consistent.
    assert!(got.surface.is_none());
    assert!(got.relative_stress.is_none());
    assert_eq!(got.solver_label, "1D BEAM ANALYTIC");
    assert_eq!(got.solve_count, 1);
    assert_eq!(
        got.max_deflection_mm.to_bits(),
        orig.max_deflection_mm.to_bits()
    );
    assert_eq!(got.max_stress_mpa.to_bits(), orig.max_stress_mpa.to_bits());
    assert_eq!(got.safety_factor, orig.safety_factor);
    assert_eq!(got.natural_freq_hz, orig.natural_freq_hz);
    for (a, b) in got.profile_y.iter().zip(orig.profile_y.iter()) {
        assert_eq!(a.to_bits(), b.to_bits());
    }

    // Re-capture and digest are stable.
    assert_eq!(
        capture(&dst).expect("re-capture").as_deref(),
        Some(payload.as_str())
    );
    assert_eq!(dirty_digest(&dst).expect("re-digest"), Some(src_digest));
}

#[test]
fn roundtrip_preserves_combined_cantilever_and_non_unit_floats() {
    let mut src = DesktopStudioApp::new_cpu_preview();
    src.workspace.interactive.sim.preset_idx = 2; // CombinedCantilever
    src.workspace.interactive.sim.supported_strip = true; // remains persisted even on preset 2
    src.workspace.interactive.sim.load_kn = 17.375;
    src.workspace.interactive.sim.stiffness_gpa = 73.125;
    src.workspace.interactive.sim.length_m = 1.625;
    src.workspace.interactive.sim.solve_fem();

    let payload = capture(&src).expect("capture").expect("some payload");
    let prepared = prepare(&payload).expect("prepare");
    let mut dst = DesktopStudioApp::new_cpu_preview();
    install(&mut dst, prepared);

    let got = &dst.workspace.interactive.sim;
    assert_eq!(got.preset_idx, 2);
    assert!(got.supported_strip);
    assert_eq!(got.load_kn.to_bits(), 17.375_f32.to_bits());
    assert_eq!(got.stiffness_gpa.to_bits(), 73.125_f32.to_bits());
    assert_eq!(got.length_m.to_bits(), 1.625_f32.to_bits());
    assert_eq!(got.natural_freq_hz, None);
    assert_eq!(
        got.max_deflection_mm.to_bits(),
        src.workspace.interactive.sim.max_deflection_mm.to_bits()
    );
    assert_eq!(
        capture(&dst).expect("re-capture").as_deref(),
        Some(payload.as_str())
    );
}

#[test]
fn reset_restores_clean_default_state() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.workspace.interactive.sim.cycle_preset();
    app.workspace.interactive.sim.supported_strip = true;
    app.workspace.interactive.sim.adjust_load(25.0);
    app.workspace.interactive.sim.adjust_stiffness(-80.0);
    app.workspace.interactive.sim.length_m = 4.5;
    app.workspace.interactive.sim.relative_stress = Some([0.25; 16]);
    app.workspace.interactive.sim.solver_label = "CUSTOM".to_owned();
    app.workspace.interactive.sim.solve_count = 42;

    reset(&mut app);

    let def = SimStudioState::default();
    let got = &app.workspace.interactive.sim;
    assert_eq!(got.preset_idx, def.preset_idx);
    assert_eq!(got.supported_strip, def.supported_strip);
    assert_eq!(got.load_kn.to_bits(), def.load_kn.to_bits());
    assert_eq!(got.stiffness_gpa.to_bits(), def.stiffness_gpa.to_bits());
    assert_eq!(got.length_m.to_bits(), def.length_m.to_bits());
    assert_eq!(got.max_deflection_mm.to_bits(), def.max_deflection_mm.to_bits());
    assert_eq!(got.max_stress_mpa.to_bits(), def.max_stress_mpa.to_bits());
    assert_eq!(got.safety_factor, def.safety_factor);
    assert_eq!(got.natural_freq_hz, def.natural_freq_hz);
    assert_eq!(got.solver_label, def.solver_label);
    assert!(got.surface.is_none());
    assert!(got.relative_stress.is_none());
    assert_eq!(capture(&app).expect("capture after reset"), None);
    assert_eq!(dirty_digest(&app).expect("digest after reset"), None);
}

#[test]
fn prepare_fails_closed_without_mutating_app() {
    let valid = sample_valid_payload();
    assert!(prepare(&valid).is_ok());

    let mut sentinel = DesktopStudioApp::new_cpu_preview();
    sentinel.workspace.interactive.sim.preset_idx = 2;
    sentinel.workspace.interactive.sim.load_kn = 33.0;
    sentinel.workspace.interactive.sim.stiffness_gpa = 180.0;
    sentinel.workspace.interactive.sim.length_m = 2.75;
    sentinel.workspace.interactive.sim.solve_fem();
    let before_digest = dirty_digest(&sentinel).expect("sentinel digest").expect("some");
    let before_load = sentinel.workspace.interactive.sim.load_kn;

    // Empty, garbage, non-object, trailing data.
    for bad in [
        "",
        "   \n\t ",
        "not json",
        "[]",
        "null",
        "42",
        "\"sim_analysis\"",
        &format!("{valid} trailing"),
        &format!("{valid}{valid}"),
    ] {
        assert!(prepare(bad).is_err(), "expected rejection for {bad:?}");
    }

    // Truncated prefixes.
    for cut in [1, 8, valid.len() / 3, valid.len() / 2, valid.len() - 1] {
        assert!(
            prepare(&valid[..cut]).is_err(),
            "expected truncated payload (len={cut}) to be rejected"
        );
    }

    // Oversized payload.
    let oversized = " ".repeat(MAX_PAYLOAD_BYTES + 1);
    let err = prepare(&oversized).expect_err("oversized payload must fail");
    assert!(err.contains("exceeds limit"), "unexpected error: {err}");

    let must_reject = |label: &str, mutated: String| {
        assert_ne!(mutated, valid, "mutation `{label}` must change payload");
        assert!(
            prepare(&mutated).is_err(),
            "expected case `{label}` to fail closed: {mutated}"
        );
    };

    // Format / version / duplicate / unknown / missing fields.
    must_reject(
        "bad_format",
        valid.replace(FORMAT_TAG, "broadsword.other"),
    );
    must_reject("version_0", valid.replace("\"version\":1", "\"version\":0"));
    must_reject("version_2", valid.replace("\"version\":1", "\"version\":2"));
    must_reject(
        "version_float",
        valid.replace("\"version\":1", "\"version\":1.0"),
    );
    must_reject(
        "version_str",
        valid.replace("\"version\":1", "\"version\":\"1\""),
    );
    must_reject(
        "duplicate_key",
        valid.replace("\"version\":1", "\"version\":1,\"version\":1"),
    );
    must_reject(
        "unknown_field",
        valid.replace("\"version\":1", "\"version\":1,\"extra\":true"),
    );
    must_reject(
        "missing_length_m",
        valid.replace("\"length_m\":3.25,", ""),
    );
    must_reject(
        "missing_supported_strip",
        valid.replace(",\"supported_strip\":true", ""),
    );

    // Preset bounds and types.
    must_reject(
        "preset_oob",
        valid.replace("\"preset_idx\":1", "\"preset_idx\":3"),
    );
    must_reject(
        "preset_neg",
        valid.replace("\"preset_idx\":1", "\"preset_idx\":-1"),
    );
    must_reject(
        "preset_float",
        valid.replace("\"preset_idx\":1", "\"preset_idx\":1.0"),
    );
    must_reject(
        "supported_strip_int",
        valid.replace("\"supported_strip\":true", "\"supported_strip\":1"),
    );

    // Non-finite, negative, zero, and OOB floats.
    must_reject("load_nan", valid.replace("\"load_kn\":24.0", "\"load_kn\":NaN"));
    must_reject(
        "load_inf",
        valid.replace("\"load_kn\":24.0", "\"load_kn\":Infinity"),
    );
    must_reject(
        "load_neg_inf",
        valid.replace("\"load_kn\":24.0", "\"load_kn\":-Infinity"),
    );
    must_reject(
        "load_zero",
        valid.replace("\"load_kn\":24.0", "\"load_kn\":0.0"),
    );
    must_reject(
        "load_neg",
        valid.replace("\"load_kn\":24.0", "\"load_kn\":-5.0"),
    );
    must_reject(
        "load_too_small",
        valid.replace("\"load_kn\":24.0", "\"load_kn\":0.05"),
    );
    must_reject(
        "load_too_large",
        valid.replace("\"load_kn\":24.0", "\"load_kn\":500.5"),
    );
    must_reject(
        "stiffness_nan",
        valid.replace("\"stiffness_gpa\":250.0", "\"stiffness_gpa\":NaN"),
    );
    must_reject(
        "stiffness_inf",
        valid.replace("\"stiffness_gpa\":250.0", "\"stiffness_gpa\":Infinity"),
    );
    must_reject(
        "stiffness_zero",
        valid.replace("\"stiffness_gpa\":250.0", "\"stiffness_gpa\":0.0"),
    );
    must_reject(
        "stiffness_oob",
        valid.replace("\"stiffness_gpa\":250.0", "\"stiffness_gpa\":1001.0"),
    );
    must_reject(
        "length_zero",
        valid.replace("\"length_m\":3.25", "\"length_m\":0.0"),
    );
    must_reject(
        "length_neg",
        valid.replace("\"length_m\":3.25", "\"length_m\":-2.0"),
    );
    must_reject(
        "length_too_small",
        valid.replace("\"length_m\":3.25", "\"length_m\":0.01"),
    );
    must_reject(
        "length_too_large",
        valid.replace("\"length_m\":3.25", "\"length_m\":25.0"),
    );
    must_reject(
        "length_inf",
        valid.replace("\"length_m\":3.25", "\"length_m\":1e309"),
    );

    // Ensure sentinel app was never touched.
    assert_eq!(
        dirty_digest(&sentinel).expect("sentinel digest after"),
        Some(before_digest)
    );
    assert_eq!(sentinel.workspace.interactive.sim.load_kn, before_load);
}

#[test]
fn capture_and_digest_fail_closed_on_invalid_in_memory_state() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.workspace.interactive.sim.load_kn = f32::NAN;
    assert!(capture(&app).is_err());
    assert!(dirty_digest(&app).is_err());

    app.workspace.interactive.sim = SimStudioState::default();
    app.workspace.interactive.sim.stiffness_gpa = f32::INFINITY;
    assert!(capture(&app).is_err());
    assert!(dirty_digest(&app).is_err());

    app.workspace.interactive.sim = SimStudioState::default();
    app.workspace.interactive.sim.length_m = -1.0;
    assert!(capture(&app).is_err());
    assert!(dirty_digest(&app).is_err());

    app.workspace.interactive.sim = SimStudioState::default();
    app.workspace.interactive.sim.preset_idx = 5;
    assert!(capture(&app).is_err());
    assert!(dirty_digest(&app).is_err());
}

#[test]
fn dirty_digest_tracks_every_authored_field_and_ignores_transient_fields() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    assert_eq!(dirty_digest(&app).expect("default digest"), None);

    app.workspace.interactive.sim.load_kn = 20.0;
    let d1 = dirty_digest(&app).expect("d1").expect("some");

    // Transient / derived fields must not change the digest.
    app.workspace.interactive.sim.solve_count = 99;
    app.workspace.interactive.sim.solver_label = "FEM 3D TET10".to_owned();
    app.workspace.interactive.sim.relative_stress = Some([1.0; 16]);
    app.workspace.interactive.sim.max_deflection_mm = 123.4;
    assert_eq!(dirty_digest(&app).expect("d1 unchanged"), Some(d1));

    // Each authored field changes the digest.
    app.workspace.interactive.sim.preset_idx = 1;
    let d2 = dirty_digest(&app).expect("d2").expect("some");
    assert_ne!(d1, d2);

    app.workspace.interactive.sim.supported_strip = true;
    let d3 = dirty_digest(&app).expect("d3").expect("some");
    assert_ne!(d2, d3);

    app.workspace.interactive.sim.stiffness_gpa = 220.0;
    let d4 = dirty_digest(&app).expect("d4").expect("some");
    assert_ne!(d3, d4);

    app.workspace.interactive.sim.length_m = 2.5;
    let d5 = dirty_digest(&app).expect("d5").expect("some");
    assert_ne!(d4, d5);
}
