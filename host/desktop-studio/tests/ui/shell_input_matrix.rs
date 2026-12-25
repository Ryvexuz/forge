//! UI dispatch at Studio's native virtual-key and committed-character boundary.
//! This suite does not simulate OS text composition, accessibility devices or
//! tablet drivers. The pen samples are identified as synthetic throughout.
use crate::scratch;
use desktop_studio::{
    DesktopStudioApp as App,
    modes_ui::{
        PALETTE_ROWS, UiRect, hit_test_palette_row, palette_row_rect, render_command_palette,
    },
    shell_appearance::ActiveTheme,
    shell_context::{view_at, view_hitboxes},
    studio_shell::{StudioId, StudioMode, StudioTheme},
    ui_compositor::StudioTextEngine,
    viewport::{STUDIO_ORDER, StudioFramebuffer, hit_test_tab, rgb, studio_short_label, tab_rect},
    win32_host::{HostEvent as E, HostKey, translate_key_down},
};
use std::{fs, path::PathBuf};
use window_input::pen::{PenPhase, PenSample, PenTimeSource};

struct WorkDir(PathBuf);

impl WorkDir {
    fn new() -> Self {
        Self(scratch::create_dir(
            env!("CARGO_TARGET_TMPDIR"),
            "shell-input",
        ))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn app(theme: StudioTheme) -> App {
    let mut app = App::new_cpu_preview();
    app.paused = true;
    app.set_theme(theme);
    app
}

fn dispatch(a: &mut App, event: E) {
    assert!(
        a.handle_event(event).unwrap(),
        "premature close on {event:?}"
    );
}

fn committed(a: &mut App, text: &str) {
    for ch in text.chars() {
        dispatch(a, E::TextChar(ch));
    }
}

fn pen(phase: PenPhase, x: i32, y: i32) -> E {
    E::Pen(PenSample {
        id: 17,
        phase,
        x,
        y,
        pressure: 0.5,
        tilt_x: -30,
        tilt_y: 46,
        rotation: 0,
        t0_us: 100,
        source: PenTimeSource::Synthetic,
    })
}

const ESC: usize = 0x1b;
const ENTER: usize = 0x0d;
const UP: usize = 0x26;
const DOWN: usize = 0x28;
const F4: usize = 0x73;
const F9: usize = 0x78;

// Route through Studio's native virtual-key translator at the current focus.
// These cases use the shell, overlays and typed prompts, never an OS text editor.
fn press(a: &mut App, vk: usize, ctrl: bool, shift: bool) {
    let captured =
        a.project_prompt().is_some() || a.command_palette.is_open() || a.jobs_panel.is_open();
    let ev = translate_key_down(HostKey {
        vk,
        ctrl,
        shift,
        captured,
        ..Default::default()
    })
    .unwrap();
    dispatch(a, ev);
}

fn key(a: &mut App, vk: usize) {
    press(a, vk, false, false)
}
fn ctrl(a: &mut App, letter: char) {
    press(a, letter as usize, true, false)
}
fn palette(a: &mut App) {
    press(a, 'P' as usize, true, true)
}

#[test]
fn keyboard_file_prompts_keep_unicode_and_route_shortcuts_to_the_top_modal_only() {
    let dir = WorkDir::new();
    let path = dir.0.join("café-שלום-नमस्ते.bssession");
    let mut a = app(StudioTheme::DarkForge);
    a.select_studio(StudioId::Dcc);
    ctrl(&mut a, 'S');
    assert_eq!(a.project_prompt(), Some(("Save project as", "", None)));
    committed(&mut a, path.to_str().unwrap());
    committed(&mut a, "語");
    key(&mut a, 0x08);
    ctrl(&mut a, 'O');
    key(&mut a, F4);
    key(&mut a, F9);
    palette(&mut a);
    assert_eq!(a.active_studio, StudioId::Dcc);
    assert!(!a.jobs_panel.is_open() && !a.command_palette.is_open());
    assert_eq!(
        a.project_prompt(),
        Some(("Save project as", path.to_str().unwrap(), None))
    );
    key(&mut a, ENTER);
    assert_eq!(a.project_path().as_deref(), Some(path.as_path()));
    assert!(a.project_prompt().is_none());
    let saved = fs::read(&path).unwrap();

    press(&mut a, 'S' as usize, true, true);
    key(&mut a, ENTER);
    assert_eq!(a.project_prompt().unwrap().0, "Confirm overwrite");
    assert_eq!(
        translate_key_down(HostKey {
            vk: ENTER,
            captured: true,
            repeat: true,
            ..Default::default()
        }),
        None
    );
    key(&mut a, ESC);
    assert!(a.project_prompt().is_none());
    assert_eq!(fs::read(&path).unwrap(), saved);

    ctrl(&mut a, 'O');
    let folder = a.project_prompt().unwrap().1.to_owned();
    key(&mut a, DOWN);
    assert_eq!(a.file_browser().unwrap().folder(), Some(dir.0.as_path()));
    committed(&mut a, "café");
    ctrl(&mut a, 'S');
    ctrl(&mut a, 'O');
    assert_eq!(a.file_browser().unwrap().filter(), "café");
    key(&mut a, ESC);
    assert!(a.file_browser().is_none());
    assert_eq!(a.project_prompt(), Some(("Open project", &*folder, None)));
    key(&mut a, DOWN);
    key(&mut a, 0x24); // Home
    key(&mut a, DOWN);
    assert_eq!(a.file_browser().unwrap().selected(), 1);
    key(&mut a, UP);
    assert_eq!(a.file_browser().unwrap().selected(), 0);
    let index = a
        .file_browser()
        .unwrap()
        .rows()
        .iter()
        .position(|row| row.path == path)
        .unwrap();
    for _ in 0..index {
        key(&mut a, DOWN);
    }
    assert_eq!(a.file_browser().unwrap().selected_row().unwrap().path, path);
    key(&mut a, ENTER);
    assert!(a.file_browser().is_none());
    assert_eq!(a.project_prompt().unwrap().1, path.to_str().unwrap());
    key(&mut a, ENTER);
    assert!(a.project_prompt().is_none());
    assert_eq!(a.project_path().as_deref(), Some(path.as_path()));
    assert!(
        a.mode_status.contains("café-שלום-नमस्ते.bssession"),
        "{}",
        a.mode_status
    );
    assert_eq!(fs::read(&path).unwrap(), saved);
}

#[test]
fn conflicting_rebind_preserves_key_ownership_through_jobs_palette_and_arguments() {
    let mut a = app(StudioTheme::DarkForge);
    key(&mut a, 0x70); // Model
    assert!(a.rebind_shortcut("switch_edit", "F1").is_err());
    assert_eq!(
        a.resolve_shortcut("F4").unwrap().as_deref(),
        Some("switch_edit")
    );
    key(&mut a, F9);
    assert!(a.jobs_panel.is_open());
    ctrl(&mut a, 'O');
    ctrl(&mut a, 'S');
    key(&mut a, F4);
    assert!(a.project_prompt().is_none());
    assert_eq!(a.workspace.active_mode, StudioMode::Model);
    palette(&mut a);
    assert!(!a.jobs_panel.is_open() && a.command_palette.is_open());
    committed(&mut a, "set theme");
    assert_eq!(a.command_palette.results()[0].name, "set_theme");
    key(&mut a, ENTER);
    committed(&mut a, "dark");
    ctrl(&mut a, 'S');
    ctrl(&mut a, 'O');
    key(&mut a, F4);
    assert!(a.project_prompt().is_none());
    assert_eq!(a.workspace.active_mode, StudioMode::Model);
    assert_eq!(
        a.command_palette.argument_entry(),
        Some(("set_theme", "dark"))
    );
    key(&mut a, ESC);
    assert!(a.command_palette.is_open());
    assert_eq!(a.command_palette.argument_entry(), None);
    assert_eq!(a.command_palette.query(), "set theme");
    key(&mut a, ENTER);
    committed(&mut a, "high_contrast");
    key(&mut a, ENTER);
    assert!(!a.command_palette.is_open());
    a.step_and_render().unwrap();
    assert_eq!(
        a.active_theme(),
        &ActiveTheme::Preset(StudioTheme::HighContrast)
    );
    key(&mut a, F4);
    assert_eq!(a.workspace.active_mode, StudioMode::Edit);
    key(&mut a, 0x70);
    assert_eq!(a.workspace.active_mode, StudioMode::Model);
    key(&mut a, F9);
    key(&mut a, ESC);
    assert!(!a.jobs_panel.is_open());
    assert_eq!(
        translate_key_down(HostKey {
            vk: ESC,
            ..Default::default()
        }),
        Some(E::Close)
    );
}

#[test]
fn pen_stroke_ends_when_palette_takes_focus_and_stale_motion_cannot_resume_it() {
    let mut a = app(StudioTheme::HighContrast);
    a.select_studio(StudioId::ImageTexture);
    a.workspace.interactive.paint.brush_radius = 0.5;
    let before = a.workspace.interactive.paint.pixels.clone();
    let clock = window_input::latency::FakeClock::new(1000);
    let (running, dab) = a.handle_window_event(pen(PenPhase::Down, 33, 145), &clock);
    assert!(running && dab.is_some() && a.pen_active);
    palette(&mut a);
    assert!(!a.pen_active && a.command_palette.is_open());
    let painted = a.workspace.interactive.paint.pixels.clone();
    assert_ne!(painted[0], before[0]);
    assert_eq!(&painted[1..], &before[1..]);
    ctrl(&mut a, 'Z');
    key(&mut a, ESC);
    assert!(!a.command_palette.is_open());
    let (running, dab) = a.handle_window_event(pen(PenPhase::Move, 240, 352), &clock);
    assert!(running && dab.is_none());
    dispatch(&mut a, pen(PenPhase::Up, 240, 352));
    assert_eq!(a.workspace.interactive.paint.pixels, painted);
    ctrl(&mut a, 'Z');
    assert_eq!(a.workspace.interactive.paint.pixels, before);
    ctrl(&mut a, 'Y');
    assert_eq!(a.workspace.interactive.paint.pixels, painted);
}

// Compare a drawn control with the complete label rasterized in isolation.
// Use the interior so borders and the active tab's underline remain independent.
fn label_ink(
    fb: &StudioFramebuffer,
    rect: UiRect,
    origin: (i32, i32),
    label: &str,
    scale: i32,
    colors: (u32, u32),
) -> u32 {
    let (bg, fg) = colors;
    let UiRect { x, y, w, h } = rect;
    assert!(x >= 0 && y >= 0 && (x + w) as usize <= fb.width() && (y + h) as usize <= fb.height());
    let mut control = StudioTextEngine::new();
    let advance = control.measure_width(label, scale);
    assert!(
        advance > 0 && origin.0 >= 4 && origin.0 + advance <= w - 4,
        "{label} {rect:?}"
    );
    let mut pixels = vec![bg; (w * h) as usize];
    control.draw_text(
        &mut pixels,
        w as usize,
        h as usize,
        origin.0,
        origin.1,
        scale,
        label,
        fg,
        [0, 0, w, h],
    );
    let mut contrast = 0_u32;
    for (row, expected) in pixels.chunks_exact(w as usize).enumerate() {
        let start = (y as usize + row) * fb.width() + x as usize;
        for (col, &color) in expected.iter().enumerate() {
            let inside = (4..w - 4).contains(&(col as i32)) && (4..h - 4).contains(&(row as i32));
            if color != bg {
                assert!(inside, "{label} clipped at {col},{row}");
                let intensity = |p: u32| ((p >> 16) & 255) + ((p >> 8) & 255) + (p & 255);
                contrast = contrast.max(intensity(color).abs_diff(intensity(bg)));
            }
            if inside {
                assert_eq!(fb.pixels()[start + col], color, "{label} {col},{row}");
            }
        }
    }
    assert!(contrast > 0, "invisible label {label}");
    contrast
}

fn check_button(fb: &StudioFramebuffer, rect: UiRect, label: &str, active: bool) {
    let bg = if active {
        rgb(42, 52, 72)
    } else {
        rgb(32, 39, 54)
    };
    let width = StudioTextEngine::new().measure_width(label, 1);
    label_ink(
        fb,
        rect,
        ((rect.w - width) / 2, (rect.h - 7) / 2),
        label,
        1,
        (bg, rgb(240, 245, 255)),
    );
}

#[test]
fn all_nine_tabs_and_footer_labels_match_their_visible_click_targets_in_both_themes() {
    let mut ordinary = [0; 9];
    let mut a = app(StudioTheme::DarkForge);
    for theme in [StudioTheme::DarkForge, StudioTheme::HighContrast] {
        a.set_theme(theme);
        a.step_and_render().unwrap();
        let fb = a.framebuffer();
        assert_eq!((fb.width(), fb.height()), (1280, 720));
        let p = fb.palette();
        for (i, studio) in STUDIO_ORDER.into_iter().enumerate() {
            let (x, y, w, h) = tab_rect(i);
            assert_eq!(hit_test_tab(x, y), Some(studio));
            assert_eq!(hit_test_tab(x + w - 1, y + h - 1), Some(studio));
            assert_eq!(hit_test_tab(x + w, y), None);
            assert_eq!(hit_test_tab(x, y + h), None);
            let colors = if studio == a.active_studio {
                (p.tab_active_bg, p.tab_active_text)
            } else {
                (p.tab_inactive_bg, p.tab_inactive_text)
            };
            let label = format!("{}:{}", i + 1, studio_short_label(studio));
            let delta = label_ink(fb, UiRect::new(x, y, w, h), (12, 11), &label, 2, colors);
            if theme == StudioTheme::DarkForge {
                ordinary[i] = delta;
            } else {
                assert!(delta > ordinary[i], "{label}");
            }
        }
        for (mode, label, _, rect) in view_hitboxes(fb.layout()) {
            check_button(fb, rect, label, mode == a.workspace.active_mode);
        }
    }
    for (i, studio) in STUDIO_ORDER.into_iter().enumerate() {
        let (x, y, w, h) = tab_rect(i);
        dispatch(
            &mut a,
            E::Click {
                x: x + w / 2,
                y: y + h / 2,
            },
        );
        assert_eq!(a.active_studio, studio);
    }
}

#[test]
fn scrolled_palette_rows_and_view_shortcuts_stay_reachable_at_supported_dock_sizes() {
    let mut a = app(StudioTheme::DarkForge);
    palette(&mut a);
    for _ in 0..=PALETTE_ROWS {
        key(&mut a, DOWN);
    }
    key(&mut a, UP);
    assert_eq!(a.command_palette.selected(), PALETTE_ROWS);
    let results = a.command_palette.results();
    let middle = PALETTE_ROWS / 2;
    for (w, h) in [(1024, 640), (1280, 720), (1920, 1080)] {
        let mut fb = StudioFramebuffer::new(w, h);
        for (mode, label, _, r) in view_hitboxes(fb.layout()) {
            assert!(r.x >= 0 && r.y >= 0 && (r.x + r.w) as usize <= w && (r.y + r.h) as usize <= h);
            assert_eq!(view_at(fb.layout(), r.x, r.y), Some(mode));
            assert_eq!(
                view_at(fb.layout(), r.x + r.w - 1, r.y + r.h - 1),
                Some(mode)
            );
            assert_eq!(view_at(fb.layout(), r.x + r.w, r.y), None);
            assert_eq!(view_at(fb.layout(), r.x, r.y + r.h), None);
            assert!(fb.measure_text_w(label, 1) <= r.w - 8);
        }
        for theme in [StudioTheme::DarkForge, StudioTheme::HighContrast] {
            fb.set_studio_theme(theme);
            render_command_palette(&mut fb, &a.command_palette, "");
            for row in 0..PALETTE_ROWS {
                let r = palette_row_rect(row);
                assert!(
                    r.x >= 0 && r.y >= 0 && (r.x + r.w) as usize <= w && (r.y + r.h) as usize <= h
                );
                let hit = |x, y| hit_test_palette_row(&a.command_palette, x, y);
                let index = PALETTE_ROWS - middle + row;
                assert_eq!(hit(r.x, r.y), Some(index));
                assert_eq!(hit(r.x + r.w - 1, r.y + r.h - 1), Some(index));
                assert_eq!(hit(r.x + r.w, r.y), None);
                assert_eq!(hit(r.x, r.y + r.h), None);
                if row == middle {
                    let name = results[index].name;
                    let name_area = UiRect::new(r.x, r.y, 224, r.h);
                    label_ink(
                        &fb,
                        name_area,
                        (10, 7),
                        name,
                        1,
                        (rgb(42, 58, 84), rgb(255, 188, 63)),
                    );
                }
            }
        }
    }
    key(&mut a, ESC);
}

// Exercise both status lines and compare against complete, independently
// positioned strings, including a control character at the wrap boundary.
#[test]
fn failed_and_successful_status_keep_the_second_line_visible_in_the_palette() {
    let mut a = app(StudioTheme::DarkForge);
    palette(&mut a);
    for theme in [StudioTheme::DarkForge, StudioTheme::HighContrast] {
        a.set_theme(theme);
        for (prefix, fg) in [
            ("Save failed: ", rgb(255, 135, 114)),
            ("Saved ", rgb(142, 222, 168)),
        ] {
            let first = format!("{}{}", prefix, "W".repeat(87 - prefix.len()));
            let last = "project.bssession (folder 3)";
            a.mode_status = format!("{first}\n{last}");
            a.step_and_render().unwrap();
            let bg = rgb(25, 34, 49);
            let rect = UiRect::new(312, 578, 652, 36);
            let mut expected = vec![bg; 652 * 36];
            let mut control = StudioTextEngine::new();
            control.draw_text(
                &mut expected,
                652,
                36,
                12,
                6,
                1,
                &first,
                fg,
                [0, 0, 652, 36],
            );
            control.draw_text(&mut expected, 652, 36, 12, 20, 1, last, fg, [0, 0, 652, 36]);
            for (j, row) in expected.as_chunks::<652>().0.iter().enumerate() {
                let start = (rect.y as usize + j) * a.framebuffer().width() + rect.x as usize;
                assert_eq!(
                    &a.framebuffer().pixels()[start..start + row.len()],
                    row,
                    "{theme:?} {prefix} row {j}"
                );
            }
            for half in expected.as_chunks::<{ 652 * 18 }>().0 {
                assert!(half.iter().any(|&p| p != bg));
            }
        }
    }
}

// A left press is two host events. Only the pointer down should submit a prompt.
fn click(a: &mut App, x: i32, y: i32) {
    dispatch(a, E::Click { x, y });
    dispatch(
        a,
        E::ViewportPointerDown {
            x,
            y,
            right_button: false,
            shift: false,
        },
    );
    dispatch(a, E::ViewportPointerUp);
}

#[test]
fn prompt_cancel_with_pen_releases_the_contact_before_returning_to_paint() {
    let mut a = app(StudioTheme::HighContrast);
    dispatch(&mut a, E::SelectStudio(StudioId::ImageTexture));
    let before = a.workspace.interactive.paint.pixels.clone();
    dispatch(&mut a, E::SaveProjectAs);
    a.step_and_render().unwrap();
    check_button(
        a.framebuffer(),
        UiRect::new(610, 400, 200, 40),
        "CANCEL  [ESC]",
        false,
    );
    dispatch(&mut a, pen(PenPhase::Down, 710, 420));
    assert!(a.project_prompt().is_none());
    assert!(!a.pen_active);
    dispatch(&mut a, pen(PenPhase::Move, 32, 144));
    dispatch(&mut a, pen(PenPhase::Up, 32, 144));
    assert_eq!(a.workspace.interactive.paint.pixels, before);
}

#[test]
fn prompt_confirm_respects_its_edges_and_keeps_validation_errors_editable() {
    let mut a = app(StudioTheme::DarkForge);
    dispatch(&mut a, E::SaveProjectAs);
    a.step_and_render().unwrap();
    check_button(
        a.framebuffer(),
        UiRect::new(330, 400, 260, 40),
        "CONFIRM  [ENTER]",
        true,
    );
    for (x, y) in [
        (329, 420),
        (590, 420),
        (450, 399),
        (450, 440),
        (609, 420),
        (810, 420),
    ] {
        click(&mut a, x, y);
        assert_eq!(a.project_prompt().unwrap().2, None);
    }
    dispatch(
        &mut a,
        E::ViewportPointerDown {
            x: 450,
            y: 420,
            right_button: true,
            shift: false,
        },
    );
    dispatch(&mut a, E::ViewportPointerUp);
    assert_eq!(a.project_prompt().unwrap().2, None);
    click(&mut a, 330, 400);
    let (_, text, error) = a.project_prompt().unwrap();
    assert!(text.is_empty());
    assert_eq!(error, Some("Type a project path"));
    assert_eq!(error, Some(a.mode_status.as_str()));
    committed(&mut a, "x");
    assert_eq!(a.project_prompt(), Some(("Save project as", "x", None)));
    click(&mut a, 809, 439);
    assert!(a.project_prompt().is_none());
    assert!(a.project_path().is_none());
}

#[test]
fn prompt_new_project_cancel_keeps_changes_and_confirm_resets() {
    let mut a = app(StudioTheme::HighContrast);
    a.place_entity_at_norm(0.5, 0.5, live_link::level::LevelEntityKind::Crystal)
        .unwrap();
    assert!(a.project_is_dirty());
    dispatch(&mut a, E::NewProject);
    assert_eq!(a.project_prompt().unwrap().0, "Discard unsaved changes");
    a.step_and_render().unwrap();
    check_button(
        a.framebuffer(),
        UiRect::new(330, 400, 260, 40),
        "CONFIRM  [ENTER]",
        true,
    );
    check_button(
        a.framebuffer(),
        UiRect::new(610, 400, 200, 40),
        "CANCEL  [ESC]",
        false,
    );
    click(&mut a, 610, 400);
    assert!(a.project_prompt().is_none());
    assert!(a.project_is_dirty());
    dispatch(&mut a, E::NewProject);
    dispatch(&mut a, pen(PenPhase::Down, 450, 420));
    dispatch(&mut a, pen(PenPhase::Up, 450, 420));
    assert!(a.project_prompt().is_none());
    assert!(!a.project_is_dirty());
    assert!(a.project_path().is_none());
}

#[test]
fn prompt_double_click_cannot_overwrite_and_browser_consumes_pointer_input_first() {
    let dir = WorkDir::new();
    let path = dir.0.join("existing.bssession");
    fs::write(&path, b"existing").unwrap();
    let mut a = app(StudioTheme::DarkForge);
    dispatch(&mut a, E::SaveProjectAs);
    committed(&mut a, path.to_str().unwrap());
    click(&mut a, 890, 420);
    assert!(a.file_browser().is_some());
    click(&mut a, 710, 420);
    assert!(a.file_browser().is_some());
    dispatch(&mut a, E::TextEscape);
    assert!(a.file_browser().is_none());
    assert_eq!(a.project_prompt().unwrap().1, path.to_str().unwrap());
    click(&mut a, 450, 420);
    assert_eq!(a.project_prompt().unwrap().0, "Confirm overwrite");
    click(&mut a, 450, 420);
    assert_eq!(a.project_prompt().unwrap().0, "Confirm overwrite");
    assert_eq!(fs::read(&path).unwrap(), b"existing");
    assert!(a.project_path().is_none());
    a.step_and_render().unwrap();
    check_button(
        a.framebuffer(),
        UiRect::new(330, 450, 260, 40),
        "OVERWRITE  [ENTER]",
        true,
    );
    click(&mut a, 450, 470);
    assert!(a.project_prompt().is_none());
    assert_eq!(a.project_path().as_deref(), Some(path.as_path()));
    let mut check = app(StudioTheme::DarkForge);
    check.open_project(&path).unwrap();
}

#[test]
fn prompt_open_requires_a_separate_discard_and_keeps_the_old_project_on_cancel() {
    let dir = WorkDir::new();
    let path = dir.0.join("other.bssession");
    app(StudioTheme::DarkForge).save_project_as(&path).unwrap();
    let mut a = app(StudioTheme::HighContrast);
    a.place_entity_at_norm(0.5, 0.5, live_link::level::LevelEntityKind::Crystal)
        .unwrap();
    let dirty = a.unsaved_documents();
    assert!(dirty.contains(&"Terrain level"));

    ctrl(&mut a, 'O');
    committed(&mut a, path.to_str().unwrap());
    click(&mut a, 589, 439);
    click(&mut a, 589, 439);
    assert_eq!(a.project_prompt().unwrap().0, "Discard unsaved changes");
    assert_eq!(a.unsaved_documents(), dirty);
    a.step_and_render().unwrap();
    check_button(
        a.framebuffer(),
        UiRect::new(330, 450, 260, 40),
        "CONFIRM  [ENTER]",
        true,
    );
    check_button(
        a.framebuffer(),
        UiRect::new(610, 450, 200, 40),
        "CANCEL  [ESC]",
        false,
    );
    dispatch(&mut a, pen(PenPhase::Down, 720, 470));
    dispatch(&mut a, pen(PenPhase::Up, 720, 470));
    assert!(a.project_prompt().is_none());
    assert!(a.project_path().is_none());
    assert_eq!(a.unsaved_documents(), dirty);
    ctrl(&mut a, 'O');
    committed(&mut a, path.to_str().unwrap());
    key(&mut a, ENTER);
    assert_eq!(a.project_prompt().unwrap().0, "Discard unsaved changes");
    dispatch(&mut a, pen(PenPhase::Down, 450, 470));
    dispatch(&mut a, pen(PenPhase::Up, 450, 470));
    assert!(a.project_prompt().is_none());
    assert_eq!(a.project_path().as_deref(), Some(path.as_path()));
    assert!(!a.project_is_dirty());
}
