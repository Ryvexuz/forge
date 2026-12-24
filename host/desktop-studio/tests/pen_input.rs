use desktop_studio::studio_shell::StudioId;
use desktop_studio::win32_host::HostEvent;
use desktop_studio::{DesktopStudioApp, LatencyCsvLogger};

fn studio() -> DesktopStudioApp {
    let mut app = DesktopStudioApp::new();
    app.select_studio(StudioId::ImageTexture);
    app.workspace.interactive.paint.brush_radius = 0.5;
    app
}

fn down(x: i32, y: i32) -> HostEvent {
    HostEvent::ViewportPointerDown {
        x,
        y,
        right_button: false,
        shift: false,
    }
}

fn drag(x: i32, y: i32) -> HostEvent {
    HostEvent::ViewportPointerDrag {
        x,
        y,
        dx: 4,
        dy: 4,
        right_button: false,
        shift: false,
    }
}

#[test]
fn mouse_hits_the_displayed_texel() {
    let mut app = studio();
    let original = app.workspace.interactive.paint.pixels.clone();
    // The second subpixel in the top-left displayed 2x2 square still belongs to texel (0,0).
    app.handle_event(down(33, 145)).unwrap();
    let paint = &app.workspace.interactive.paint;
    assert_eq!(paint.pixels[0], paint.brush_color);
    assert_eq!(&paint.pixels[1..], &original[1..]);
}

#[test]
fn orphan_and_released_mouse_drags_cannot_paint() {
    let mut app = studio();
    let original = app.workspace.interactive.paint.pixels.clone();
    app.handle_event(drag(32, 144)).unwrap();
    assert_eq!(
        app.workspace
            .interactive
            .paint
            .pixels
            .iter()
            .zip(&original)
            .filter(|(a, b)| a != b)
            .count(),
        0
    );
    app.handle_event(down(32, 144)).unwrap();
    app.handle_event(drag(36, 148)).unwrap();
    app.handle_event(HostEvent::ViewportPointerUp).unwrap();
    app.handle_event(drag(40, 152)).unwrap();
    let paint = &mut app.workspace.interactive.paint;
    assert_eq!(paint.pixels[2 * 64 + 2], paint.brush_color);
    assert_eq!(paint.pixels[4 * 64 + 4], original[4 * 64 + 4]);
    assert_eq!(paint.stroke_count, 1);
    assert!(paint.undo());
    assert_eq!(paint.pixels, original);
}

#[test]
fn invalid_timing_cannot_become_a_zero_latency_row() {
    let path = desktop_studio::modes_ui::resolve_scratch_file("p01-invalid-latency.csv");
    let mut log = LatencyCsvLogger::create(&path).unwrap();
    assert!(log.log_sample(1, f32::NAN, 0.3, true).is_err());
    assert!(log.log_sample(2, 1.0, -0.1, true).is_err());
    assert_eq!(std::fs::read_to_string(path).unwrap().lines().count(), 1);
}

use desktop_studio::session::{analyze_latency_csv_text, decode_paint_row};
use window_input::latency::FakeClock;
use window_input::pen::{PenPhase, PenSample, PenTimeSource};

fn sample(phase: PenPhase, x: i32, y: i32) -> PenSample {
    PenSample {
        id: 7,
        phase,
        x,
        y,
        pressure: 0.5,
        tilt_x: -30,
        tilt_y: 46,
        rotation: 0,
        t0_us: 100,
        source: PenTimeSource::Synthetic,
    }
}

#[test]
fn same_frame_contacts_keep_their_pressure_tilt_timing_pixels_and_undo() {
    let mut app = studio();
    eprintln!("ADAPTER={}", app.gpu_adapter_name());
    let original = app.workspace.interactive.paint.pixels.clone();
    let first = sample(PenPhase::Down, 33, 145);
    let last = PenSample {
        pressure: 1.0,
        t0_us: 240,
        tilt_x: 90,
        tilt_y: -90,
        ..sample(PenPhase::Move, 159, 271)
    };
    let next = PenSample {
        id: 8,
        t0_us: 290,
        ..sample(PenPhase::Down, 96, 208)
    };
    let clock = FakeClock::new(200);
    let mut dabs = Vec::new();
    for event in [
        first,
        last,
        PenSample {
            phase: PenPhase::Up,
            ..last
        },
        next,
        PenSample {
            phase: PenPhase::Up,
            ..next
        },
    ] {
        let (_, dab) = app
            .handle_timed_event(HostEvent::Pen(event), &clock)
            .unwrap();
        if let Some(dab) = dab {
            dabs.push(dab);
        }
        clock.advance(100);
    }
    assert!(!app.pen_active);
    assert_eq!(app.pen_pressure, 1.0);
    assert_eq!(dabs.len(), 3);
    let paint = &app.workspace.interactive.paint;
    let final_pixels = paint.pixels.clone();
    assert_eq!(paint.stroke_count, 2);
    // Half pressure maps to .625 alpha. Checker [44,50,62] blended with [235,140,52].
    assert_eq!(final_pixels[0], [163, 106, 56, 255]);
    assert_eq!(final_pixels[4095], paint.brush_color);
    assert_eq!(final_pixels[32 * 64 + 32], [163, 106, 56, 255]);
    assert_eq!(
        final_pixels
            .iter()
            .zip(&original)
            .filter(|(a, b)| a != b)
            .count(),
        3
    );

    let path = desktop_studio::modes_ui::resolve_scratch_file("p01-synthetic.csv");
    let mut log = LatencyCsvLogger::create_trace(&path).unwrap();
    assert!(log.log_painted(1, dabs[0], 199).is_err());
    for (i, dab) in dabs.iter().enumerate() {
        log.log_painted(i as u64 + 1, *dab, 1100).unwrap();
    }
    drop(log);
    let csv = std::fs::read_to_string(&path).unwrap();
    println!("{csv}");
    let report = analyze_latency_csv_text(&csv).unwrap();
    assert_eq!(report.sources, ["synthetic"]);
    assert_eq!((report.sample_count, report.pen_active_count), (3, 3));
    assert_eq!((report.p50_ms, report.p99_ms), (0.86, 1.0));
    let restored: Vec<_> = csv
        .lines()
        .skip(1)
        .filter_map(|row| decode_paint_row(row).unwrap())
        .collect();
    assert_eq!(restored.len(), 3);
    for ((r, present), (expected, at)) in
        restored
            .iter()
            .zip([(first, 200), (last, 300), (next, 500)])
    {
        assert_eq!(r.sample, expected);
        assert_eq!((r.painted_us, *present), (at, 1100));
    }
    assert!(analyze_latency_csv_text(&csv.replace(",1100", ",1101")).is_err());
    assert!(analyze_latency_csv_text(&csv.replace(",synthetic,", ",unknown,")).is_err());

    let paint = &mut app.workspace.interactive.paint;
    assert!(paint.undo() && paint.undo());
    assert_eq!(paint.pixels, original);
    assert!(
        app.replay_paint_trace(&csv.replacen(",down,", ",move,", 1))
            .is_err()
    );
    assert_eq!(app.workspace.interactive.paint.pixels, original);
    assert_eq!(app.replay_paint_trace(&csv).unwrap(), 3);
    assert!(!app.pen_active);
    let paint = &mut app.workspace.interactive.paint;
    assert_eq!(paint.pixels, final_pixels);
    assert!(paint.undo());
    assert_eq!(paint.pixels[0], final_pixels[0]);
    assert_eq!(paint.pixels[32 * 64 + 32], original[32 * 64 + 32]);
    assert!(paint.undo());
    assert_eq!(paint.pixels, original);
}

#[test]
fn cancel_focus_and_view_changes_end_a_stroke_before_stale_motion() {
    let mut app = studio();
    let down_pen = sample(PenPhase::Down, 32, 144);
    let motion = sample(PenPhase::Move, 40, 152);
    let before = app.workspace.interactive.paint.pixels.clone();
    app.handle_event(HostEvent::Pen(motion)).unwrap();
    assert_eq!(app.workspace.interactive.paint.pixels, before);
    for boundary in [
        HostEvent::Pen(PenSample {
            phase: PenPhase::Cancel,
            ..down_pen
        }),
        HostEvent::PointerCancel,
        HostEvent::FunctionKey(1),
    ] {
        app.handle_event(HostEvent::Pen(down_pen)).unwrap();
        let strokes = app.workspace.interactive.paint.stroke_count;
        // Foreign lift, repeated down, and promoted mouse cannot steal this contact.
        app.handle_event(HostEvent::Pen(PenSample {
            id: 9,
            phase: PenPhase::Up,
            ..down_pen
        }))
        .unwrap();
        app.handle_event(HostEvent::Pen(down_pen)).unwrap();
        app.handle_event(down(40, 152)).unwrap();
        assert!(app.pen_active);
        assert_eq!(app.workspace.interactive.paint.stroke_count, strokes);
        app.handle_event(boundary).unwrap();
        assert!(!app.pen_active);
        assert_eq!(app.pen_pressure, 1.0);
        app.handle_event(HostEvent::FunctionKey(2)).unwrap();
        app.handle_event(HostEvent::Pen(motion)).unwrap();
        app.handle_event(drag(40, 152)).unwrap();
        assert_eq!(app.workspace.interactive.paint.pixels[260], before[260]);
    }
    app.handle_event(down(40, 152)).unwrap();
    let paint = &app.workspace.interactive.paint;
    assert_eq!(paint.pixels[260], paint.brush_color);
    app.handle_event(HostEvent::PointerCancel).unwrap();
    app.handle_event(drag(42, 154)).unwrap();
    assert_eq!(app.workspace.interactive.paint.pixels[325], before[325]);
}

#[test]
fn controls_do_not_grant_a_drag_into_the_canvas() {
    let mut app = studio();
    let previous = app.workspace.interactive.paint.brush_color;
    app.handle_event(HostEvent::Pen(sample(PenPhase::Down, 210, 150)))
        .unwrap();
    assert_ne!(app.workspace.interactive.paint.brush_color, previous);
    app.handle_event(HostEvent::Pen(sample(PenPhase::Move, 32, 144)))
        .unwrap();
    assert_eq!(app.workspace.interactive.paint.stroke_count, 0);
    assert!(
        app.handle_event(HostEvent::Pen(PenSample {
            tilt_x: 91,
            ..sample(PenPhase::Move, 36, 148)
        }))
        .is_err()
    );
    assert!(!app.pen_active);
    assert_eq!(app.workspace.interactive.paint.stroke_count, 0);
}

#[cfg(windows)]
#[test]
fn win32_focus_and_capture_loss_release_mouse_and_pen() {
    use desktop_studio::win32_host::{Placement, Win32Window};
    #[link(name = "user32")]
    unsafe extern "system" {
        fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    }
    let mut window = Win32Window::open("Offscreen pointer probe", 1280, 720, Placement::OffScreen)
        .expect("non-activating test window");
    let mut app = studio();
    let _ = window.pump();
    for msg in [0x0008, 0x0215, 0x001f] {
        // WM_KILLFOCUS, WM_CAPTURECHANGED, WM_CANCELMODE
        let hwnd = window.hwnd();
        // SAFETY: synchronous value-only messages to our own non-activating test window.
        unsafe {
            SendMessageW(hwnd, 0x0201, 1, (144 << 16) | 32);
            SendMessageW(hwnd, msg, 0, 0);
            SendMessageW(hwnd, 0x0200, 1, (152 << 16) | 40);
        }
        let events = window.pump();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, HostEvent::ViewportPointerDown { .. }))
        );
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, HostEvent::ViewportPointerDrag { .. }))
        );
        app.handle_event(HostEvent::Pen(sample(PenPhase::Down, 32, 144)))
            .unwrap();
        assert!(app.pen_active);
        assert!(events.contains(&HostEvent::PointerCancel));
        for ev in events {
            app.handle_event(ev).unwrap();
        }
        assert!(!app.pen_active);
        assert_eq!(app.pen_pressure, 1.0);
    }
}

#[test]
fn dismissing_a_path_prompt_retires_its_pen_contact_before_the_next_stroke() {
    let mut app = DesktopStudioApp::new_cpu_preview();
    app.select_studio(StudioId::ImageTexture);
    let tip = sample(PenPhase::Down, 33, 145);
    let clock = FakeClock::new(200);
    for direct in [true, false] {
        app.handle_event(HostEvent::SaveProjectAs).unwrap();
        assert!(app.path_requests.is_active());
        assert!(
            app.handle_timed_event(HostEvent::Pen(tip), &clock)
                .unwrap()
                .1
                .is_none()
        );
        if direct {
            assert!(app.cancel_path_request());
        } else {
            app.handle_event(HostEvent::TextEscape).unwrap();
        }
        assert!(!app.pen_active);
        let before = app.workspace.interactive.paint.stroke_count;
        let stale = sample(PenPhase::Move, 45, 147);
        assert!(
            app.handle_timed_event(HostEvent::Pen(stale), &clock)
                .unwrap()
                .1
                .is_none()
        );
        assert_eq!(app.workspace.interactive.paint.stroke_count, before);
        let dab = app
            .handle_timed_event(HostEvent::Pen(tip), &clock)
            .unwrap()
            .1;
        assert_eq!(dab.unwrap().sample, tip);
        app.handle_event(HostEvent::PointerCancel).unwrap();
        assert!(!app.pen_active);
        assert_eq!(app.workspace.interactive.paint.stroke_count, before + 1);
    }
}
