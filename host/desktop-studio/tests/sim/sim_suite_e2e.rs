//! Real E2E verification for Simulation & Analysis Studio (Node 4.8 / GAP-12).
//!
//! Exercises headless `DesktopStudioApp` `RUN SUITE` across all five simulation
//! benchmarks (`fem`, `cfd`, `multiphysics`, `block-sim`, `matrix-lang`),
//! verifies real non-blank offscreen RGBA frames for `CfdField` and
//! `MultiphysicsThermal` views, verifies `AssetDb` record publishing and PNG
//! round-trip decoding, and proves fault injection fails closed for every solver.

use std::collections::HashSet;

use asset_db::AssetKind;
use desktop_studio::{
    DesktopStudioApp,
    modes_ui::{ModeUiAction, UiRect},
    sim_suite_panel::{
        BACK_FEM_BTN, CFD_VIEW_BTN, CHANNEL_BTN, CfdChannel, OffscreenFieldFrame, RUN_SUITE_BTN,
        SIM_CFD_FRAME_URI, SIM_SUITE_JSON_URI, SIM_SUITE_REPORT_URI, SIM_THERMAL_FRAME_URI,
        SimSuiteAction, SimSuiteView, THERMAL_VIEW_BTN, TOGGLE_BTN, ThermalChannel,
    },
    studio_shell::{
        StudioAction, StudioId, StudioWorkspace, apply_studio_action, execute_studio_preset,
    },
    viewport::StudioFramebuffer,
};
use mediaio::{
    limits::DecodeLimits,
    png::{PngColorType, decode_png_raw},
};
use sim_studio::FaultTarget;

fn click_rect(app: &mut DesktopStudioApp, rect: UiRect) {
    let cx = rect.x + rect.w / 2;
    let cy = rect.y + rect.h / 2;
    assert!(
        app.click_mode_ui(cx, cy).expect("click_mode_ui failed"),
        "expected clickable control at ({cx}, {cy})"
    );
}

fn region_pixels(fb: &StudioFramebuffer, x0: usize, y0: usize, w: usize, h: usize) -> Vec<u32> {
    let stride = fb.width();
    let px = fb.pixels();
    let mut out = Vec::with_capacity(w * h);
    for y in y0..(y0 + h) {
        let row = y * stride;
        out.extend_from_slice(&px[row + x0..row + x0 + w]);
    }
    out
}

fn distinct_rgb_count(pixels: &[u32]) -> usize {
    let mut seen = HashSet::new();
    for &p in pixels {
        seen.insert(p & 0x00FF_FFFF);
    }
    seen.len()
}

fn mean_luma(pixels: &[u32]) -> f64 {
    let sum: f64 = pixels
        .iter()
        .map(|&p| {
            let r = ((p >> 16) & 0xFF) as f64;
            let g = ((p >> 8) & 0xFF) as f64;
            let b = (p & 0xFF) as f64;
            0.299 * r + 0.587 * g + 0.114 * b
        })
        .sum();
    sum / pixels.len().max(1) as f64
}

#[test]
fn headless_desktop_studio_run_suite_executes_all_five_benchmarks_and_publishes_assetdb_and_frames()
{
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);
    assert!(!app.showing_sim_suite());

    // Open the Simulation Suite overlay from the SimAnalysis panel.
    click_rect(&mut app, TOGGLE_BTN);
    assert!(app.showing_sim_suite());
    assert_eq!(
        app.workspace.interactive.sim_suite.view(),
        SimSuiteView::Overview
    );

    // Invoke RUN SUITE via the UI button to run all 5 real sim benchmarks.
    click_rect(&mut app, RUN_SUITE_BTN);
    assert_eq!(app.workspace.interactive.sim_suite.run_count(), 1);
    assert!(app.workspace.interactive.sim_suite.last_error().is_none());

    let output = app
        .workspace
        .interactive
        .sim_suite
        .last_output()
        .expect("suite output must be recorded after RUN SUITE");
    assert!(output.report.all_passed());
    assert_eq!(output.report.passed_count(), 5);
    let targets: Vec<FaultTarget> = output.report.benchmarks.iter().map(|b| b.target).collect();
    assert_eq!(targets, FaultTarget::ALL);
    for b in &output.report.benchmarks {
        assert!(b.passed, "benchmark {} must pass", b.target);
        assert!(b.duration_ms.is_finite() && b.duration_ms >= 0.0);
        assert!(!b.summary.is_empty(), "empty summary for {}", b.target);
    }

    // Verify AssetDb contains structured suite report + JSON + both PNG field frames.
    let db = &app.workspace.context.doc.db;
    let report_rec = db
        .get_by_uri(SIM_SUITE_REPORT_URI)
        .expect("suite_report record must be published to AssetDb");
    assert_eq!(report_rec.kind, AssetKind::Generic);
    let report_txt = String::from_utf8_lossy(&report_rec.payload);
    assert!(
        report_txt.contains("suite=all_5_passed"),
        "unexpected report: {report_txt}"
    );
    assert!(report_txt.contains("fem=ok;cfd=ok;multiphysics=ok;block_sim=ok;matrix_lang=ok"));
    assert!(
        !report_txt.contains("not_run"),
        "RUN SUITE report must replace not_run markers: {report_txt}"
    );
    assert_eq!(
        report_rec.metadata.get("passed").map(String::as_str),
        Some("5")
    );
    assert_eq!(
        report_rec.metadata.get("cfd").map(String::as_str),
        Some("ok")
    );
    assert_eq!(
        report_rec.metadata.get("multiphysics").map(String::as_str),
        Some("ok")
    );

    let json_rec = db
        .get_by_uri(SIM_SUITE_JSON_URI)
        .expect("suite_report.json must be published to AssetDb");
    let json_txt = String::from_utf8_lossy(&json_rec.payload);
    assert!(json_txt.contains("\"all_passed\": true"));
    assert!(json_txt.contains("\"cfd_field\""));
    assert!(json_txt.contains("\"multiphysics_thermal\""));
    for target in FaultTarget::ALL {
        assert!(
            json_txt.contains(&format!("\"target\": \"{}\"", target.as_str())),
            "JSON missing benchmark target {target}"
        );
    }

    let cfd_rec = db
        .get_by_uri(SIM_CFD_FRAME_URI)
        .expect("CFD field PNG must be published to AssetDb");
    assert_eq!(cfd_rec.kind, AssetKind::Texture);
    let decoded_cfd = decode_png_raw(&cfd_rec.payload, &DecodeLimits::standard_4k())
        .expect("CFD AssetDb payload must be a valid PNG");
    assert_eq!((decoded_cfd.width, decoded_cfd.height), (320, 320));
    assert_eq!(decoded_cfd.color_type, PngColorType::Rgba);
    let cfd_offscreen = OffscreenFieldFrame {
        width: decoded_cfd.width,
        height: decoded_cfd.height,
        rgba: decoded_cfd.data,
    };
    assert!(cfd_offscreen.is_non_blank());
    assert_eq!(
        Some(&cfd_offscreen),
        app.workspace.interactive.sim_suite.cfd_frame()
    );

    let thermal_rec = db
        .get_by_uri(SIM_THERMAL_FRAME_URI)
        .expect("Multiphysics thermal PNG must be published to AssetDb");
    assert_eq!(thermal_rec.kind, AssetKind::Texture);
    let decoded_thermal = decode_png_raw(&thermal_rec.payload, &DecodeLimits::standard_4k())
        .expect("Multiphysics AssetDb payload must be a valid PNG");
    assert_eq!((decoded_thermal.width, decoded_thermal.height), (320, 192));
    assert_eq!(decoded_thermal.color_type, PngColorType::Rgba);
    let thermal_offscreen = OffscreenFieldFrame {
        width: decoded_thermal.width,
        height: decoded_thermal.height,
        rgba: decoded_thermal.data,
    };
    assert!(thermal_offscreen.is_non_blank());
    assert_eq!(
        Some(&thermal_offscreen),
        app.workspace.interactive.sim_suite.thermal_frame()
    );

    // Render Overview offscreen framebuffer and verify both live preview tiles are non-blank.
    app.step_and_render().expect("render Overview frame");
    let overview_cfd = region_pixels(app.framebuffer(), 428, 168, 384, 384);
    let overview_thermal = region_pixels(app.framebuffer(), 840, 210, 384, 230);
    assert!(
        distinct_rgb_count(&overview_cfd) >= 32,
        "Overview CFD tile appears blank/flat"
    );
    assert!(
        distinct_rgb_count(&overview_thermal) >= 32,
        "Overview Multiphysics thermal tile appears blank/flat"
    );

    // Switch to full CfdField view, render Speed, then toggle to Pressure and verify delta.
    click_rect(&mut app, CFD_VIEW_BTN);
    assert_eq!(
        app.workspace.interactive.sim_suite.view(),
        SimSuiteView::CfdField
    );
    assert_eq!(
        app.workspace.interactive.sim_suite.cfd_channel(),
        CfdChannel::Speed
    );
    app.step_and_render().expect("render CFD Speed frame");
    let cfd_speed_px = region_pixels(app.framebuffer(), 428, 172, 460, 460);
    assert!(
        distinct_rgb_count(&cfd_speed_px) >= 32,
        "CFD Speed viewport rendered blank/flat"
    );

    click_rect(&mut app, CHANNEL_BTN);
    assert_eq!(
        app.workspace.interactive.sim_suite.cfd_channel(),
        CfdChannel::Pressure
    );
    app.step_and_render().expect("render CFD Pressure frame");
    let cfd_pressure_px = region_pixels(app.framebuffer(), 428, 172, 460, 460);
    assert!(
        distinct_rgb_count(&cfd_pressure_px) >= 32,
        "CFD Pressure viewport rendered blank/flat"
    );
    assert_ne!(
        cfd_speed_px, cfd_pressure_px,
        "switching CFD Speed -> Pressure must update rendered field pixels"
    );

    // Switch to full MultiphysicsThermal view, verify hot right end > cold left end, then cycle to Von Mises.
    click_rect(&mut app, THERMAL_VIEW_BTN);
    assert_eq!(
        app.workspace.interactive.sim_suite.view(),
        SimSuiteView::MultiphysicsThermal
    );
    assert_eq!(
        app.workspace.interactive.sim_suite.thermal_channel(),
        ThermalChannel::TemperatureK
    );
    app.step_and_render()
        .expect("render Multiphysics Temperature frame");
    let thermal_temp_px = region_pixels(app.framebuffer(), 428, 176, 620, 372);
    assert!(
        distinct_rgb_count(&thermal_temp_px) >= 32,
        "Multiphysics thermal viewport rendered blank/flat"
    );
    // Cold end x=0 (300 K) is on the left, hot end x=L (420 K) is on the right.
    let left_strip = region_pixels(app.framebuffer(), 440, 200, 60, 320);
    let right_strip = region_pixels(app.framebuffer(), 976, 200, 60, 320);
    assert!(
        mean_luma(&right_strip) > mean_luma(&left_strip) + 40.0,
        "hot right end (420 K) must render brighter than cold left end (300 K): left={:.1}, right={:.1}",
        mean_luma(&left_strip),
        mean_luma(&right_strip)
    );

    click_rect(&mut app, CHANNEL_BTN);
    assert_eq!(
        app.workspace.interactive.sim_suite.thermal_channel(),
        ThermalChannel::VonMisesPa
    );
    app.step_and_render()
        .expect("render Multiphysics Von Mises frame");
    let thermal_vm_px = region_pixels(app.framebuffer(), 428, 176, 620, 372);
    assert!(
        distinct_rgb_count(&thermal_vm_px) >= 16,
        "Multiphysics Von Mises viewport rendered blank/flat"
    );
    assert_ne!(
        thermal_temp_px, thermal_vm_px,
        "switching Temperature -> Von Mises must update rendered field pixels"
    );

    // Return cleanly to FEM view.
    click_rect(&mut app, BACK_FEM_BTN);
    assert!(!app.showing_sim_suite());
}

#[test]
fn studio_action_run_suite_replaces_cfd_not_run_preserving_fresh_preset_compatibility() {
    let mut ws = StudioWorkspace::default();

    // Fresh preset preserves existing 1D analytic preview behavior.
    let fresh = execute_studio_preset(&mut ws, StudioId::SimAnalysis)
        .expect("fresh SimAnalysis preset must remain additive/compatible");
    let fresh_version = {
        let fresh_rec = ws
            .context
            .doc
            .db
            .get_by_uri(&fresh.artifact_uri)
            .expect("fresh suite_report record");
        let fresh_txt = String::from_utf8_lossy(&fresh_rec.payload);
        assert!(fresh_txt.contains("cfd=not_run"));
        fresh_rec.version
    };

    // Invoking StudioAction::SimRunSuite executes all 5 benchmarks and replaces cfd=not_run.
    let uri = apply_studio_action(&mut ws, StudioAction::SimRunSuite)
        .expect("StudioAction::SimRunSuite must execute all 5 benchmarks");
    assert_eq!(uri, SIM_SUITE_REPORT_URI);

    let updated_rec = ws
        .context
        .doc
        .db
        .get_by_uri(SIM_SUITE_REPORT_URI)
        .expect("updated suite_report record");
    assert!(updated_rec.version > fresh_version);
    let updated_txt = String::from_utf8_lossy(&updated_rec.payload);
    assert!(updated_txt.contains("suite=all_5_passed"));
    assert!(updated_txt.contains("cfd=ok"));
    assert!(updated_txt.contains("multiphysics=ok"));
    assert!(!updated_txt.contains("cfd=not_run"));
    assert!(ws.context.doc.db.get_by_uri(SIM_CFD_FRAME_URI).is_some());
    assert!(
        ws.context
            .doc
            .db
            .get_by_uri(SIM_THERMAL_FRAME_URI)
            .is_some()
    );
}

#[test]
fn headless_desktop_studio_sim_suite_fault_injection_fails_closed_for_all_five_solvers() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::SimAnalysis);

    for target in FaultTarget::ALL {
        let err = app
            .execute_mode_ui_action(ModeUiAction::SimSuite(SimSuiteAction::InjectFault(target)))
            .expect_err("injected fault must fail closed");
        assert!(
            err.contains(target.as_str()),
            "fault error for {target} must identify target, got: {err}"
        );
        assert!(
            app.workspace.interactive.sim_suite.last_output().is_none(),
            "failed run for {target} must not record passing output"
        );
        assert_eq!(app.workspace.interactive.sim_suite.run_count(), 0);
        assert!(
            app.workspace.interactive.sim_suite.last_error().is_some(),
            "failed run for {target} must record last_error"
        );
        assert!(
            app.workspace
                .context
                .doc
                .db
                .get_by_uri(SIM_SUITE_REPORT_URI)
                .is_none(),
            "failed run for {target} must not publish suite_report to AssetDb"
        );
        assert!(
            app.workspace
                .context
                .doc
                .db
                .get_by_uri(SIM_CFD_FRAME_URI)
                .is_none(),
            "failed run for {target} must not publish CFD frame to AssetDb"
        );
    }

    // Verify a subsequent good run succeeds, and a later faulted run cannot corrupt
    // or overwrite the previously published good AssetDb record.
    let mut ws = StudioWorkspace::default();
    apply_studio_action(&mut ws, StudioAction::SimRunSuite).expect("good suite run must pass");
    let good_rec = ws
        .context
        .doc
        .db
        .get_by_uri(SIM_SUITE_REPORT_URI)
        .expect("good suite_report record")
        .clone();

    for target in FaultTarget::ALL {
        let err = apply_studio_action(&mut ws, StudioAction::SimRunSuiteFault(target))
            .expect_err("StudioAction::SimRunSuiteFault must fail closed");
        assert!(
            err.contains(target.as_str()),
            "fault error for {target} must identify target, got: {err}"
        );
        let after = ws
            .context
            .doc
            .db
            .get_by_uri(SIM_SUITE_REPORT_URI)
            .expect("previously published good report must remain intact");
        assert_eq!(after.version, good_rec.version);
        assert_eq!(after.payload, good_rec.payload);
    }
}

#[test]
fn sim_panel_preserves_44_char_status_line_and_non_overlapping_run_suite_button() {
    use desktop_studio::modes_ui::MODE_PANEL_RECT;

    // TOGGLE_BTN must sit on its free row below the FEM preview card (y = 426..631)
    // and well outside MODE_PANEL_RECT (y = 136..344) and above the inspector bottom (y = 666).
    const {
        assert!(TOGGLE_BTN.y >= 632);
        assert!(TOGGLE_BTN.y + TOGGLE_BTN.h <= 665);
        assert!(TOGGLE_BTN.y >= MODE_PANEL_RECT.y + MODE_PANEL_RECT.h);
    }

    let mut app_short = DesktopStudioApp::new_cpu_preview();
    app_short.select_studio(StudioId::SimAnalysis);
    app_short.mode_status = "0123456789012345678901234567".to_string(); // 28 chars

    let mut app_full = DesktopStudioApp::new_cpu_preview();
    app_full.select_studio(StudioId::SimAnalysis);
    app_full.mode_status = "01234567890123456789012345678901234567890123".to_string(); // 44 chars

    app_short
        .step_and_render()
        .expect("render short SimAnalysis frame");
    app_full
        .step_and_render()
        .expect("render full SimAnalysis frame");

    // The status row at y = 326 must render characters 29..44 (not truncated at 28 or covered).
    let row_short = region_pixels(app_short.framebuffer(), 180, 322, 130, 18);
    let row_full = region_pixels(app_full.framebuffer(), 180, 322, 130, 18);
    let changed = row_short
        .iter()
        .zip(row_full.iter())
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        changed > 20,
        "SimAnalysis status line must render full 44 chars without truncation/overlap (changed={changed} px)"
    );
}
