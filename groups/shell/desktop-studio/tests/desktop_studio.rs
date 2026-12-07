use desktop_studio::viewport::{STUDIO_ORDER, tab_rect};
use desktop_studio::{DesktopStudioApp, run_smoke_session};
use studio_shell::{StudioMode, all_studio_presets};

#[test]
fn smoke_session_covers_all_9_studios_zero_copy_win32() {
    let report = run_smoke_session(18, false).expect("offscreen Win32 smoke session succeeds");
    assert_eq!(report.frames, 18);
    assert_eq!(report.studios_visited, 9);
    assert!(
        report.distinct_hashes >= 9,
        "expected distinct frame hashes per studio, got {}",
        report.distinct_hashes
    );
    assert_eq!(report.core_copies, 0);
    assert!(!report.last_uri.is_empty());
}

#[test]
fn top_tab_bar_hit_testing_selects_all_9_studios() {
    let mut app = DesktopStudioApp::new();
    let presets = all_studio_presets();

    assert_eq!(app.handle_click(500, 300), None);
    assert_eq!(app.handle_click(20, 20), None);

    for (idx, &expected_studio) in STUDIO_ORDER.iter().enumerate() {
        let (x, y, w, h) = tab_rect(idx);
        let cx = x + w / 2;
        let cy = y + h / 2;
        let selected = app.handle_click(cx, cy);
        assert_eq!(
            selected,
            Some(expected_studio),
            "tab {idx} at ({cx}, {cy}) should select {expected_studio:?}"
        );
        assert_eq!(app.active_studio, expected_studio);

        let preset = presets
            .iter()
            .find(|p| p.id == expected_studio)
            .expect("preset exists");
        assert_eq!(app.workspace.active_mode, preset.default_mode);
        assert_eq!(app.workspace.context.core_copies, 0);

        let hash = app.step_and_render().expect("render succeeds");
        assert_ne!(hash, 0);
    }
    assert_eq!(app.workspace.mounted_modes().len(), 1);
}

#[test]
fn adr_0004_manifest_has_no_cross_group_or_external_deps() {
    let manifest = include_str!("../Cargo.toml");
    let mut in_deps = false;
    let mut dep_count = 0usize;

    for raw_line in manifest.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            in_deps = line == "[dependencies]";
            continue;
        }
        if !in_deps {
            continue;
        }
        dep_count += 1;
        assert!(
            line.contains("path ="),
            "external registry dependency forbidden in desktop-studio: {line}"
        );
        let path_start = line.find("path =").expect("path attr") + "path =".len();
        let rest = line[path_start..].trim();
        let quoted = rest
            .split('"')
            .nth(1)
            .expect("quoted dependency path");
        let is_same_group = quoted.starts_with("../") && !quoted.starts_with("../../");
        let is_core = quoted.starts_with("../../../core/");
        assert!(
            is_same_group || is_core,
            "ADR 0004 violation: desktop-studio dependency path '{quoted}' is neither core/* nor sibling groups/shell/*"
        );
    }

    assert!(dep_count >= 3, "expected workspace dependencies in Cargo.toml");
}

#[test]
fn corrupt_studio_negative_control_fails_invariant() {
    let err = run_smoke_session(9, true).expect_err("corrupt mode must fail zero-copy invariant");
    assert!(
        err.contains("core_copies"),
        "expected core_copies invariant message, got: {err}"
    );

    let mut app = DesktopStudioApp::new();
    app.workspace.switch_mode(StudioMode::Geo);
    let mode_err = app
        .verify_invariants()
        .expect_err("mode mismatch must fail invariant check");
    assert!(mode_err.contains("studio mode mismatch"));
}
