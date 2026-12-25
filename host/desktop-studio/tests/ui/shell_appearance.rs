//! Integration tests for W11-E: working themes and conflict-checked shortcut rebinding.

use desktop_studio::DesktopStudioApp;
use desktop_studio::shell_appearance::{
    ActiveTheme, ChromePalette, KeymapError, ShellAppearanceState, editor_theme_for_studio_theme,
};
use desktop_studio::studio_shell::{StudioId, StudioMode, StudioTheme};
use desktop_studio::viewport::{StudioFramebuffer, rgb};
use desktop_studio::win32_host::HostEvent;
use live_link::level::LevelEntityKind;

fn new_paused_app() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.paused = true;
    app
}

fn render_at_frame_one(app: &mut DesktopStudioApp) -> u64 {
    app.frame_index = 0;
    app.step_and_render().expect("render studio frame")
}

fn pixel_at(fb: &StudioFramebuffer, x: usize, y: usize) -> u32 {
    fb.pixels()[y * fb.width() + x]
}

fn mean_luma_in_rect(fb: &StudioFramebuffer, x: i32, y: i32, w: i32, h: i32) -> f64 {
    let x0 = x.max(0) as usize;
    let y0 = y.max(0) as usize;
    let x1 = (x + w).min(fb.width() as i32) as usize;
    let y1 = (y + h).min(fb.height() as i32) as usize;
    let mut sum = 0u64;
    let mut count = 0u64;
    for py in y0..y1 {
        for px in x0..x1 {
            let c = pixel_at(fb, px, py);
            let r = (c >> 16) & 0xFF;
            let g = (c >> 8) & 0xFF;
            let b = c & 0xFF;
            sum += (r + g + b) as u64;
            count += 3;
        }
    }
    if count == 0 {
        0.0
    } else {
        sum as f64 / count as f64
    }
}

fn count_diff_pixels_in_rect(
    a: &[u32],
    b: &[u32],
    width: usize,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> usize {
    let x0 = x.max(0) as usize;
    let y0 = y.max(0) as usize;
    let x1 = (x + w).max(0) as usize;
    let y1 = (y + h).max(0) as usize;
    let mut diff = 0;
    for py in y0..y1 {
        let row = py * width;
        for px in x0..x1 {
            if a[row + px] != b[row + px] {
                diff += 1;
            }
        }
    }
    diff
}

#[test]
fn shell_appearance_state_implements_debug_default_and_clone() {
    let state = ShellAppearanceState::default();
    let cloned = state.clone();
    assert!(!format!("{state:?}").is_empty());
    assert!(state.is_default_theme());
    assert_eq!(state.active_theme(), cloned.active_theme());
    assert_eq!(state.bindings(), cloned.bindings());
    assert_eq!(
        state.editor_theme(),
        editor_theme_for_studio_theme(StudioTheme::DarkForge)
    );
    assert_eq!(state.chrome_palette(), ChromePalette::dark_forge());

    // Mutating a clone must not affect the original.
    let mut mutated = state.clone();
    mutated.set_theme(StudioTheme::DaylightCad);
    mutated.rebind_action("switch_edit", "F6").unwrap();
    assert!(state.is_default_theme());
    assert_eq!(state.resolve_shortcut("F4").unwrap(), Some("switch_edit"));
    assert_eq!(mutated.resolve_shortcut("F6").unwrap(), Some("switch_edit"));
}

#[test]
fn default_theme_is_pixel_identical_and_roundtrips_cleanly() {
    let mut baseline = new_paused_app();
    let baseline_hash = render_at_frame_one(&mut baseline);
    let baseline_pixels = baseline.framebuffer().pixels().to_vec();

    // Default dark chrome pixels match historical hardcoded values exactly.
    assert_eq!(
        baseline.active_theme(),
        &ActiveTheme::Preset(StudioTheme::DarkForge)
    );
    assert_eq!(
        baseline.framebuffer().palette(),
        ChromePalette::dark_forge()
    );
    assert_eq!(pixel_at(baseline.framebuffer(), 4, 60), rgb(15, 18, 24));
    assert_eq!(pixel_at(baseline.framebuffer(), 168, 20), rgb(22, 26, 36));
    assert_eq!(pixel_at(baseline.framebuffer(), 18, 120), rgb(22, 27, 37));

    // Switch through non-default themes and back to default: pixels & hash must match identically.
    let mut app = new_paused_app();
    app.set_theme(StudioTheme::DaylightCad);
    let daylight_hash = render_at_frame_one(&mut app);
    assert_ne!(daylight_hash, baseline_hash);

    app.set_theme(StudioTheme::HighContrast);
    let hc_hash = render_at_frame_one(&mut app);
    assert_ne!(hc_hash, baseline_hash);
    assert_ne!(hc_hash, daylight_hash);

    app.reset_theme();
    let restored_hash = render_at_frame_one(&mut app);
    assert_eq!(restored_hash, baseline_hash);
    assert_eq!(app.framebuffer().pixels(), baseline_pixels.as_slice());

    // Round-tripping the default theme through editor_shell::theme::save/load stays pixel-identical.
    let saved_dark = app.save_theme_text();
    app.set_theme(StudioTheme::DaylightCad);
    app.load_theme_text(&saved_dark)
        .expect("reload saved dark theme");
    assert!(app.shell_appearance.is_default_theme());
    let roundtrip_hash = render_at_frame_one(&mut app);
    assert_eq!(roundtrip_hash, baseline_hash);
    assert_eq!(app.framebuffer().pixels(), baseline_pixels.as_slice());
}

#[test]
fn switching_themes_visibly_changes_rendered_pixels_across_shell_and_viewport() {
    let mut app = new_paused_app();
    // Use software 3D scene so the viewport background + floor grid are directly rasterized.
    app.adaptive_enabled = false;

    let dark_hash = render_at_frame_one(&mut app);
    let dark_pixels = app.framebuffer().pixels().to_vec();
    let layout = app.framebuffer().layout().clone();
    let width = app.framebuffer().width();
    let dark_top_luma = mean_luma_in_rect(
        app.framebuffer(),
        layout.top_bar.x,
        layout.top_bar.y,
        layout.top_bar.w,
        layout.top_bar.h,
    );
    let dark_insp_luma = mean_luma_in_rect(
        app.framebuffer(),
        layout.inspector.x,
        layout.inspector.y,
        layout.inspector.w,
        layout.inspector.h,
    );

    // Switch to DaylightCad via script verb to verify end-to-end workspace -> framebuffer sync.
    app.run_script_text("set_theme daylight").unwrap();
    let daylight_hash = render_at_frame_one(&mut app);
    let daylight_pixels = app.framebuffer().pixels().to_vec();
    let daylight_top_luma = mean_luma_in_rect(
        app.framebuffer(),
        layout.top_bar.x,
        layout.top_bar.y,
        layout.top_bar.w,
        layout.top_bar.h,
    );
    let daylight_insp_luma = mean_luma_in_rect(
        app.framebuffer(),
        layout.inspector.x,
        layout.inspector.y,
        layout.inspector.w,
        layout.inspector.h,
    );

    assert_ne!(daylight_hash, dark_hash);
    assert!(
        daylight_top_luma > dark_top_luma + 120.0,
        "DaylightCad top bar should be dramatically brighter: dark={dark_top_luma:.1}, daylight={daylight_top_luma:.1}"
    );
    assert!(
        daylight_insp_luma > dark_insp_luma + 120.0,
        "DaylightCad inspector should be dramatically brighter: dark={dark_insp_luma:.1}, daylight={daylight_insp_luma:.1}"
    );

    // Every major UI region must visibly differ between DarkForge and DaylightCad.
    for (name, rect) in [
        ("top_bar", layout.top_bar),
        ("inspector", layout.inspector),
        ("viewport", layout.viewport),
        ("bottom_legend", layout.bottom_legend),
    ] {
        let changed = count_diff_pixels_in_rect(
            &dark_pixels,
            &daylight_pixels,
            width,
            rect.x,
            rect.y,
            rect.w,
            rect.h,
        );
        assert!(
            changed > 1000,
            "expected >1000 changed pixels in {name} when switching to DaylightCad, got {changed}"
        );
    }

    // Script `set_theme daylight` must match direct `app.set_theme(StudioTheme::DaylightCad)`.
    let mut direct_daylight = new_paused_app();
    direct_daylight.adaptive_enabled = false;
    direct_daylight.set_theme(StudioTheme::DaylightCad);
    assert_eq!(render_at_frame_one(&mut direct_daylight), daylight_hash);

    // Switch to HighContrast: canvas background is pure black and distinct from both dark and light.
    app.set_theme(StudioTheme::HighContrast);
    let hc_hash = render_at_frame_one(&mut app);
    let hc_pixels = app.framebuffer().pixels().to_vec();
    assert_ne!(hc_hash, dark_hash);
    assert_ne!(hc_hash, daylight_hash);
    assert_eq!(pixel_at(app.framebuffer(), 4, 60), rgb(0, 0, 0));
    assert!(
        count_diff_pixels_in_rect(
            &dark_pixels,
            &hc_pixels,
            width,
            layout.inspector.x,
            layout.inspector.y,
            layout.inspector.w,
            layout.inspector.h,
        ) > 1000
    );

    // Custom editor_shell::theme::Theme document visibly changes rendered colors too.
    let custom_text = "\
schema=1
name=solar_amber
bg=#2a1a10ff
panel_bg=#3c2516ff
header_bg=#4a2e1bff
header_active_bg=#613c24ff
border=#d99b52ff
text=#fff4e0ff
text_muted=#d8bca0ff
accent=#ff9d2eff
error_bg=#7a1c1cff
dormant_bg=#332013ff
header_height=22
border_width=1
tab_padding=6
font_cell_w=8
font_cell_h=16
";
    app.load_theme_text(custom_text).unwrap();
    let custom_hash = render_at_frame_one(&mut app);
    assert_ne!(custom_hash, dark_hash);
    assert_ne!(custom_hash, daylight_hash);
    assert_ne!(custom_hash, hc_hash);
    assert_eq!(pixel_at(app.framebuffer(), 4, 60), rgb(0x2a, 0x1a, 0x10));
    assert_eq!(app.framebuffer().theme().name, "solar_amber");

    // Malformed theme text is refused without changing the active custom theme.
    let err = app.load_theme_text("schema=99\nname=bad\n").unwrap_err();
    assert!(err.to_string().contains("99"));
    assert_eq!(app.framebuffer().theme().name, "solar_amber");
    assert_eq!(render_at_frame_one(&mut app), custom_hash);
}

#[test]
fn shortcut_rebinding_updates_real_dispatch_and_function_keys() {
    let mut app = new_paused_app();
    assert_eq!(app.workspace.active_mode, StudioMode::Model);

    // Default F4 switches to Edit (Media studio).
    app.handle_event(HostEvent::FunctionKey(4)).unwrap();
    assert_eq!(app.workspace.active_mode, StudioMode::Edit);
    assert_eq!(app.active_studio, StudioId::Media);

    // Return to Model and rebind `switch_edit` from F4 to F6.
    app.handle_event(HostEvent::FunctionKey(1)).unwrap();
    assert_eq!(app.workspace.active_mode, StudioMode::Model);

    let canonical = app.rebind_shortcut("switch_edit", "f6").unwrap();
    assert_eq!(canonical, "F6");
    assert_eq!(app.resolve_shortcut("F4").unwrap(), None);
    assert_eq!(
        app.resolve_shortcut("F6").unwrap().as_deref(),
        Some("switch_edit")
    );

    // Old F4 no longer switches to Edit.
    app.handle_event(HostEvent::FunctionKey(4)).unwrap();
    assert_eq!(app.workspace.active_mode, StudioMode::Model);
    assert_eq!(app.active_studio, StudioId::Dcc);

    // New F6 actually dispatches `switch_edit`.
    app.handle_event(HostEvent::FunctionKey(6)).unwrap();
    assert_eq!(app.workspace.active_mode, StudioMode::Edit);
    assert_eq!(app.active_studio, StudioId::Media);

    // Rebind `undo` from Ctrl+Z to Ctrl+U and verify real undo dispatch follows the rebind.
    app.handle_event(HostEvent::FunctionKey(1)).unwrap();
    let entity_id = app
        .place_entity_at_norm(0.5, 0.5, LevelEntityKind::Crystal)
        .expect("place crystal on terrain");
    assert_eq!(app.placed_entities.len(), 1);
    assert_eq!(app.placed_entities[0].id, entity_id);

    assert_eq!(app.rebind_shortcut("undo", "control+u").unwrap(), "Ctrl+U");
    // Old Ctrl+Z no longer dispatches undo.
    assert!(!app.dispatch_shortcut("Ctrl+Z").unwrap());
    assert_eq!(app.placed_entities.len(), 1);

    // New Ctrl+U (even via lowercase alias) dispatches real undo.
    assert!(app.dispatch_shortcut("ctrl+u").unwrap());
    assert!(app.placed_entities.is_empty());

    // Bind a non-view action (`toggle_pause`) to F7 and verify HostEvent::FunctionKey(7) executes it.
    app.bind_shortcut("F7", "toggle_pause").unwrap();
    assert!(app.paused);
    app.handle_event(HostEvent::FunctionKey(7)).unwrap();
    assert!(!app.paused);
    app.handle_event(HostEvent::FunctionKey(7)).unwrap();
    assert!(app.paused);

    // Bind a theme shortcut (`theme_daylight`) and verify shortcut dispatch updates rendered pixels.
    let dark_hash = render_at_frame_one(&mut app);
    app.bind_shortcut("shift+alt+d", "theme_daylight").unwrap();
    assert!(app.dispatch_shortcut("Alt+Shift+D").unwrap());
    assert_eq!(
        app.active_theme(),
        &ActiveTheme::Preset(StudioTheme::DaylightCad)
    );
    assert_ne!(render_at_frame_one(&mut app), dark_hash);

    // Direct rebind on `app.shell_appearance` also drives real HostEvent::FunctionKey dispatch.
    app.shell_appearance
        .rebind_action("switch_paint", "F8")
        .unwrap();
    app.handle_event(HostEvent::FunctionKey(8)).unwrap();
    assert_eq!(app.workspace.active_mode, StudioMode::Paint);
    assert_eq!(app.active_studio, StudioId::ImageTexture);

    // Moving an action by old chord -> new chord frees the old chord.
    app.rebind_shortcut_key("F1", "F9").unwrap();
    assert_eq!(app.resolve_shortcut("F1").unwrap(), None);
    app.handle_event(HostEvent::FunctionKey(9)).unwrap();
    assert_eq!(app.workspace.active_mode, StudioMode::Model);

    // Reset restores default bindings.
    app.reset_shortcuts();
    assert_eq!(
        app.resolve_shortcut("F1").unwrap().as_deref(),
        Some("switch_model")
    );
    assert_eq!(
        app.resolve_shortcut("F4").unwrap().as_deref(),
        Some("switch_edit")
    );
    assert_eq!(
        app.resolve_shortcut("Ctrl+Z").unwrap().as_deref(),
        Some("undo")
    );
    assert_eq!(app.resolve_shortcut("F6").unwrap(), None);
}

#[test]
fn conflicting_and_invalid_bindings_are_refused_without_side_effects() {
    let mut app = new_paused_app();
    let initial_ws = app.workspace.keymap.bindings.clone();
    let initial_appearance = app.shell_appearance.bindings().clone();
    let initial_editor = app.shell_appearance.editor_keymap().clone();

    let assert_unchanged = |app: &DesktopStudioApp| {
        assert_eq!(app.workspace.keymap.bindings, initial_ws);
        assert_eq!(app.shell_appearance.bindings(), &initial_appearance);
        assert_eq!(app.shell_appearance.editor_keymap(), &initial_editor);
    };

    // 1. Direct conflict on bind_shortcut.
    let err = app.bind_shortcut("F1", "toggle_pause").unwrap_err();
    assert_eq!(
        err,
        KeymapError::Conflict {
            chord: "F1".to_string(),
            existing_action: "switch_model".to_string(),
            requested_action: "toggle_pause".to_string(),
        }
    );
    let msg = err.to_string();
    assert!(msg.contains("F1") && msg.contains("switch_model") && msg.contains("toggle_pause"));
    assert_eq!(app.shell_appearance.last_error(), Some(msg.as_str()));
    assert_unchanged(&app);

    // 2. Case-insensitive and modifier-alias / modifier-order conflict refusal.
    let err = app.bind_shortcut("control+z", "switch_cad").unwrap_err();
    assert_eq!(
        err,
        KeymapError::Conflict {
            chord: "Ctrl+Z".to_string(),
            existing_action: "undo".to_string(),
            requested_action: "switch_cad".to_string(),
        }
    );
    assert_unchanged(&app);

    let err = app.bind_shortcut("Shift + Ctrl + s", "redo").unwrap_err();
    assert_eq!(
        err,
        KeymapError::Conflict {
            chord: "Ctrl+Shift+S".to_string(),
            existing_action: "project_save_as".to_string(),
            requested_action: "redo".to_string(),
        }
    );
    assert_unchanged(&app);

    // 3. Action rebind conflict must NOT unbind the action's existing chord (F4 stays switch_edit).
    let err = app.rebind_shortcut("switch_edit", "f1").unwrap_err();
    assert_eq!(
        err,
        KeymapError::Conflict {
            chord: "F1".to_string(),
            existing_action: "switch_model".to_string(),
            requested_action: "switch_edit".to_string(),
        }
    );
    assert_unchanged(&app);

    // 4. Key-to-key rebind conflict must leave both old and target bindings intact.
    let err = app.rebind_shortcut_key("F4", "F2").unwrap_err();
    assert_eq!(
        err,
        KeymapError::Conflict {
            chord: "F2".to_string(),
            existing_action: "switch_paint".to_string(),
            requested_action: "switch_edit".to_string(),
        }
    );
    assert_unchanged(&app);

    // 5. Invalid chords and invalid action names are cleanly refused without side effects.
    assert!(matches!(
        app.bind_shortcut("", "toggle_pause"),
        Err(KeymapError::InvalidChord { .. })
    ));
    assert!(matches!(
        app.bind_shortcut("Ctrl+", "toggle_pause"),
        Err(KeymapError::InvalidChord { .. })
    ));
    assert!(matches!(
        app.bind_shortcut("Hyper+K", "toggle_pause"),
        Err(KeymapError::InvalidChord { .. })
    ));
    assert!(matches!(
        app.bind_shortcut("F10", "   "),
        Err(KeymapError::InvalidAction { .. })
    ));
    assert!(matches!(
        app.rebind_shortcut_key("F12", "F11"),
        Err(KeymapError::NotBound { .. })
    ));
    assert_unchanged(&app);

    // 6. Real dispatch still executes the original unmutated F4 (`switch_edit`) and F1 (`switch_model`).
    app.handle_event(HostEvent::FunctionKey(4)).unwrap();
    assert_eq!(app.workspace.active_mode, StudioMode::Edit);
    app.handle_event(HostEvent::FunctionKey(1)).unwrap();
    assert_eq!(app.workspace.active_mode, StudioMode::Model);

    // 7. Once F1 is explicitly freed (moved to F5), binding `switch_edit` to F1 succeeds and clears last_error.
    assert_eq!(app.rebind_shortcut("switch_model", "F5").unwrap(), "F5");
    assert!(app.shell_appearance.last_error().is_none());
    assert_eq!(app.rebind_shortcut("switch_edit", "F1").unwrap(), "F1");
    app.handle_event(HostEvent::FunctionKey(1)).unwrap();
    assert_eq!(app.workspace.active_mode, StudioMode::Edit);
    app.handle_event(HostEvent::FunctionKey(5)).unwrap();
    assert_eq!(app.workspace.active_mode, StudioMode::Model);
}

fn sample_custom_theme() -> editor_shell::theme::Theme {
    let mut theme = editor_theme_for_studio_theme(StudioTheme::DarkForge);
    theme.name = "ember_custom".to_string();
    theme.bg = 0x2a1a10ff;
    theme.panel_bg = 0x3c2516ff;
    theme.header_bg = 0x4a2e1bff;
    theme.header_active_bg = 0x613c24ff;
    theme.border = 0xd99b52ff;
    theme.text = 0xfff4e0ff;
    theme.accent = 0xff9d2eff;
    theme
}

#[test]
fn script_set_theme_overrides_custom_theme_even_for_same_preset() {
    let mut app = new_paused_app();
    let dark_hash = render_at_frame_one(&mut app);
    let dark_pixels = app.framebuffer().pixels().to_vec();

    // Workspace preset starts as DarkForge; load a custom theme on top of it.
    app.set_custom_theme(sample_custom_theme());
    assert!(matches!(app.active_theme(), ActiveTheme::Custom(_)));
    let custom_hash = render_at_frame_one(&mut app);
    assert_ne!(custom_hash, dark_hash);
    assert_eq!(pixel_at(app.framebuffer(), 4, 60), rgb(0x2a, 0x1a, 0x10));

    // Unrelated script commands must preserve the active custom theme.
    app.run_script_text("query mode").unwrap();
    assert!(matches!(app.active_theme(), ActiveTheme::Custom(_)));
    assert_eq!(render_at_frame_one(&mut app), custom_hash);

    // Script `set_theme dark` (same preset that was active before the custom theme) must
    // clear the custom theme and restore pixel-identical DarkForge rendering.
    app.run_script_text("set_theme dark").unwrap();
    assert_eq!(
        app.active_theme(),
        &ActiveTheme::Preset(StudioTheme::DarkForge)
    );
    assert_eq!(render_at_frame_one(&mut app), dark_hash);
    assert_eq!(app.framebuffer().pixels(), dark_pixels.as_slice());

    // Repeat with DaylightCad as the pre-existing workspace preset.
    app.set_theme(StudioTheme::DaylightCad);
    let daylight_hash = render_at_frame_one(&mut app);
    assert_ne!(daylight_hash, dark_hash);

    app.set_custom_theme(sample_custom_theme());
    assert_eq!(render_at_frame_one(&mut app), custom_hash);

    // Mode-switching scripts must not clobber the active custom theme either.
    app.run_script_text("switch_mode paint\nswitch_mode model")
        .unwrap();
    assert!(matches!(app.active_theme(), ActiveTheme::Custom(_)));
    let _ = render_at_frame_one(&mut app);
    assert_eq!(pixel_at(app.framebuffer(), 4, 60), rgb(0x2a, 0x1a, 0x10));
    assert_eq!(app.framebuffer().theme().name, "ember_custom");

    app.run_script_text("set_theme daylight").unwrap();
    assert_eq!(
        app.active_theme(),
        &ActiveTheme::Preset(StudioTheme::DaylightCad)
    );
    let _ = render_at_frame_one(&mut app);
    assert_eq!(app.framebuffer().palette(), ChromePalette::daylight_cad());
    assert_eq!(app.framebuffer().theme().name, "daylight_cad");
    assert_eq!(
        pixel_at(app.framebuffer(), 4, 60),
        ChromePalette::daylight_cad().canvas_bg
    );
}

#[test]
fn workspace_rebind_key_canonicalizes_and_rejects_unparsable_chords() {
    let mut app = new_paused_app();

    // A script rebind of a bound chord is refused under any spelling, without storing a
    // duplicate `ctrl+z` entry beside `Ctrl+Z`.
    let defaults = app.workspace.keymap.bindings.clone();
    assert!(
        app.run_script_text("rebind_key ctrl+z toggle_pause")
            .is_err()
    );
    assert_eq!(app.workspace.keymap.bindings, defaults);

    // A free chord is stored canonically and drives the shortcut dispatcher.
    app.run_script_text("rebind_key ctrl+p toggle_pause")
        .unwrap();
    assert!(!app.workspace.keymap.bindings.contains_key("ctrl+p"));
    assert_eq!(
        app.workspace
            .keymap
            .bindings
            .get("Ctrl+P")
            .map(String::as_str),
        Some("toggle_pause")
    );
    assert!(app.workspace.keymap.to_editor_keymap().is_ok());
    assert!(app.shell_appearance.keymap().to_editor_keymap().is_ok());
    assert_eq!(
        app.resolve_shortcut("Ctrl+P").unwrap().as_deref(),
        Some("toggle_pause")
    );
    assert_eq!(
        app.resolve_shortcut("ctrl+p").unwrap().as_deref(),
        Some("toggle_pause")
    );
    assert!(app.paused);
    assert!(app.dispatch_shortcut("ctrl+p").unwrap());
    assert!(!app.paused);

    // Modifier-order and case aliases are stored under their canonical entry.
    app.run_script_text("rebind_key shift+control+e custom_save\nrebind_key f8 switch_edit")
        .unwrap();
    assert!(
        !app.workspace
            .keymap
            .bindings
            .contains_key("shift+control+e")
    );
    assert!(!app.workspace.keymap.bindings.contains_key("f8"));
    assert_eq!(
        app.workspace
            .keymap
            .bindings
            .get("Ctrl+Shift+E")
            .map(String::as_str),
        Some("custom_save")
    );
    assert_eq!(
        app.workspace.keymap.bindings.get("F8").map(String::as_str),
        Some("switch_edit")
    );
    assert!(app.workspace.keymap.to_editor_keymap().is_ok());

    // Subsequent strict bindings must still succeed (keymap was not poisoned).
    assert_eq!(app.bind_shortcut("F6", "redo").unwrap(), "F6");

    // Unparsable chords and blank actions must be rejected cleanly without poisoning later binds.
    let before = app.workspace.keymap.bindings.clone();
    for (chord, action) in [
        ("Hyper+K", "foo"),
        ("Ctrl+", "foo"),
        ("", "foo"),
        ("A+B", "foo"),
        ("F7", "   "),
    ] {
        assert!(
            app.workspace.rebind_key(chord, action).is_some(),
            "{chord:?} {action:?}"
        );
    }
    assert!(app.run_script_text("rebind_key Hyper+K foo").is_err());
    assert_eq!(app.workspace.keymap.bindings, before);
    assert!(app.workspace.keymap.to_editor_keymap().is_ok());
    assert_eq!(app.bind_shortcut("F7", "toggle_sculpt").unwrap(), "F7");

    // Named key `"Space"` preserves title-case lookup compatibility while still preventing duplicates.
    assert_eq!(app.workspace.rebind_key("Space", "play_in_editor"), None);
    assert_eq!(
        app.workspace
            .keymap
            .bindings
            .get("Space")
            .map(String::as_str),
        Some("play_in_editor")
    );
    assert!(app.workspace.keymap.to_editor_keymap().is_ok());
    assert!(app.workspace.rebind_key("space", "toggle_pause").is_some());
    assert_eq!(app.workspace.keymap.bindings["Space"], "play_in_editor");
    assert_eq!(app.workspace.rebind_key("space", "play_in_editor"), None);
    assert!(!app.workspace.keymap.bindings.contains_key("Space"));
    assert_eq!(
        app.workspace
            .keymap
            .bindings
            .get("SPACE")
            .map(String::as_str),
        Some("play_in_editor")
    );
    assert!(app.workspace.keymap.to_editor_keymap().is_ok());
}

#[test]
fn direct_shell_appearance_set_theme_renders_without_separate_sync() {
    let mut baseline = new_paused_app();
    let baseline_hash = render_at_frame_one(&mut baseline);
    let baseline_pixels = baseline.framebuffer().pixels().to_vec();

    let mut ref_daylight = new_paused_app();
    ref_daylight.set_theme(StudioTheme::DaylightCad);
    let expected_daylight_hash = render_at_frame_one(&mut ref_daylight);
    assert_ne!(expected_daylight_hash, baseline_hash);

    // Two apps alive on the same thread must keep independent appearance links.
    let mut app = new_paused_app();
    let mut untouched = new_paused_app();

    // Direct mutation on `app.shell_appearance` must render immediately without a sync call.
    app.shell_appearance.set_theme(StudioTheme::DaylightCad);
    let direct_daylight_hash = render_at_frame_one(&mut app);
    assert_eq!(direct_daylight_hash, expected_daylight_hash);
    assert_eq!(app.framebuffer().palette(), ChromePalette::daylight_cad());
    assert_eq!(app.framebuffer().theme().name, "daylight_cad");

    // The sibling app must remain pixel-identical to the default DarkForge baseline.
    assert_eq!(render_at_frame_one(&mut untouched), baseline_hash);
    assert_eq!(untouched.framebuffer().pixels(), baseline_pixels.as_slice());

    // Direct custom theme mutation on `app.shell_appearance` also renders immediately.
    app.shell_appearance.set_custom_theme(sample_custom_theme());
    let custom_hash = render_at_frame_one(&mut app);
    assert_ne!(custom_hash, baseline_hash);
    assert_ne!(custom_hash, expected_daylight_hash);
    assert_eq!(pixel_at(app.framebuffer(), 4, 60), rgb(0x2a, 0x1a, 0x10));

    // Direct reset returns to pixel-identical default DarkForge rendering.
    app.shell_appearance.reset_theme();
    assert_eq!(render_at_frame_one(&mut app), baseline_hash);
    assert_eq!(app.framebuffer().pixels(), baseline_pixels.as_slice());

    // Mutating a cloned `ShellAppearanceState` must not leak into `app`'s rendered pixels.
    let mut cloned = app.shell_appearance.clone();
    cloned.set_theme(StudioTheme::HighContrast);
    assert_eq!(render_at_frame_one(&mut app), baseline_hash);
    assert_eq!(app.framebuffer().pixels(), baseline_pixels.as_slice());
}
