use super::*;
use crate::desktop::{DesktopEvent, DesktopPlacement, DesktopWindow, DesktopWindowOptions};
use crate::events::{decode_log, encode_log};
use crate::linux::sdl3::{
    SDL_KMOD_LCTRL, SDL_KMOD_LSHIFT, SDL_MOUSEWHEEL_FLIPPED, SdlCommonEvent, SdlKeyboardEvent,
    SdlMouseButtonEvent, SdlMouseMotionEvent, SdlMouseWheelEvent, SdlPenAxisEvent,
    SdlPenMotionEvent, SdlPenTouchEvent, SdlTextInputEvent, SdlWindowEvent,
    test_support::on_dummy_sdl_thread,
};

fn open(runtime: &'static SdlVideoRuntime) -> UiWindow {
    let mut window = UiWindow::open_with_runtime(
        runtime,
        "Interface",
        UiWindowOptions {
            size: (640, 400),
            ..Default::default()
        },
    )
    .unwrap();
    window.pump();
    window
}

/// Any of SDL's event structs, which all start with a type.
fn push<T: Copy>(window: &UiWindow, value: T) {
    let mut event = SdlEvent::zeroed();
    const { assert!(size_of::<T>() <= size_of::<SdlEvent>()) };
    // SAFETY: the event is large and aligned enough, and `T` is an SDL event.
    unsafe {
        (&raw mut event).cast::<T>().write(value);
        assert!((window.api.push_event)(&mut event));
    }
}

fn kinds(window: &mut UiWindow) -> Vec<EventKind> {
    let events = window.pump();
    // Whatever arrives can be saved and read back.
    assert_eq!(decode_log(&encode_log(&events)).unwrap(), events);
    assert!(events.iter().all(|event| event.window == window.id()));
    events.into_iter().map(|event| event.kind).collect()
}

fn key(window: &UiWindow, scancode: u32, key: u32, r#mod: u16, down: bool) {
    push(
        window,
        SdlKeyboardEvent {
            r#type: if down {
                SDL_EVENT_KEY_DOWN
            } else {
                SDL_EVENT_KEY_UP
            },
            reserved: 0,
            timestamp: 0,
            window_id: window.id,
            which: 1,
            scancode,
            key,
            r#mod,
            raw: 0,
            down,
            repeat: false,
        },
    );
}

fn window_event(window: &UiWindow, r#type: u32) {
    push(
        window,
        SdlWindowEvent {
            r#type,
            reserved: 0,
            timestamp: 0,
            window_id: window.id,
            data1: 0,
            data2: 0,
        },
    );
}

#[test]
fn keys_follow_the_layout_and_modifiers_come_first() {
    on_dummy_sdl_thread(|rt| {
        let mut window = open(rt);
        window.set_text_area(Some(CaretArea {
            x: 1,
            y: 2,
            width: 1,
            height: 16,
        }));
        window.pump();
        let ctrl = KeyModifiers {
            ctrl: true,
            ..Default::default()
        };
        // The key right of T is Z on a German keyboard and Y on a US one.
        key(&window, 28, u32::from('z'), SDL_KMOD_LCTRL, true);
        key(&window, 28, u32::from('z'), SDL_KMOD_LCTRL, false);
        key(&window, 224, 0x4000_00E0, 0, false);
        assert_eq!(
            kinds(&mut window),
            [
                EventKind::Modifiers(ctrl),
                EventKind::Key {
                    code: 0x5A,
                    down: true
                },
                EventKind::Key {
                    code: 0x5A,
                    down: false
                },
                EventKind::Modifiers(KeyModifiers::default()),
                EventKind::Key {
                    code: 0x11,
                    down: false
                },
            ]
        );
        // Insert, a number pad arrow, F13 and the slash key.
        for (scancode, keycode, code) in [
            (73, 0x4000_0049, 0x2D),
            (92, 0x4000_0050, 0x25),
            (104, 0x4000_0068, 0x7C),
            (56, u32::from('/'), 0xBF),
        ] {
            key(&window, scancode, keycode, 0, true);
            assert_eq!(
                kinds(&mut window),
                [EventKind::Key { code, down: true }],
                "scancode {scancode}"
            );
        }
    });
}

#[test]
fn a_letter_is_text_without_an_input_method_and_only_once_with_one() {
    on_dummy_sdl_thread(|rt| {
        let mut window = open(rt);
        let texts = |window: &mut UiWindow| -> Vec<String> {
            kinds(window)
                .into_iter()
                .filter_map(|kind| match kind {
                    EventKind::Text(text) => Some(text),
                    _ => None,
                })
                .collect()
        };
        key(&window, 4, u32::from('a'), 0, true);
        key(&window, 4, u32::from('a'), SDL_KMOD_LSHIFT, true);
        key(&window, 4, u32::from('a'), SDL_KMOD_LCTRL, true);
        key(&window, 40, 13, 0, true);
        assert_eq!(texts(&mut window), ["a", "A"]);
        // With a text field, SDL sends the text itself.
        window.set_text_area(Some(CaretArea {
            x: 0,
            y: 0,
            width: 1,
            height: 16,
        }));
        key(&window, 4, u32::from('a'), 0, true);
        assert!(texts(&mut window).is_empty());
    });
}

#[test]
fn composition_and_text_of_every_script_arrive_whole() {
    on_dummy_sdl_thread(|rt| {
        let mut window = open(rt);
        for (text, start, length) in [("にほん", 1, 2), ("", -1, -1)] {
            let text = CString::new(text).unwrap();
            push(
                &window,
                SdlTextEditingEvent {
                    r#type: SDL_EVENT_TEXT_EDITING,
                    reserved: 0,
                    timestamp: 0,
                    window_id: window.id,
                    text: text.as_ptr(),
                    start,
                    length,
                },
            );
            // The pointer is only valid until the next poll, so read it now.
            let got = kinds(&mut window);
            let selection = (start >= 0).then_some((1, 2));
            assert_eq!(
                got,
                [EventKind::Composition {
                    text: text.into_string().unwrap(),
                    selection
                }]
            );
        }
        let text = CString::new("日本, \\n é🚀").unwrap();
        push(
            &window,
            SdlTextInputEvent {
                r#type: SDL_EVENT_TEXT_INPUT,
                reserved: 0,
                timestamp: 0,
                window_id: window.id,
                text: text.as_ptr(),
            },
        );
        assert_eq!(
            kinds(&mut window),
            [EventKind::Text("日本, \\n é🚀".to_string())]
        );
    });
}

#[test]
fn mouse_wheel_pinch_and_leaving() {
    on_dummy_sdl_thread(|rt| {
        let mut window = open(rt);
        push(
            &window,
            SdlMouseMotionEvent {
                r#type: SDL_EVENT_MOUSE_MOTION,
                reserved: 0,
                timestamp: 0,
                window_id: window.id,
                which: 1,
                state: 0,
                x: 10.6,
                y: 20.2,
                xrel: 0.,
                yrel: 0.,
            },
        );
        for (button, down) in [(SDL_BUTTON_RIGHT, true), (4, true), (4, false)] {
            push(
                &window,
                SdlMouseButtonEvent {
                    r#type: if down {
                        SDL_EVENT_MOUSE_BUTTON_DOWN
                    } else {
                        SDL_EVENT_MOUSE_BUTTON_UP
                    },
                    reserved: 0,
                    timestamp: 0,
                    window_id: window.id,
                    which: 1,
                    button,
                    down,
                    clicks: 1,
                    padding: 0,
                    x: 11.,
                    y: 20.,
                },
            );
        }
        push(
            &window,
            SdlMouseWheelEvent {
                r#type: SDL_EVENT_MOUSE_WHEEL,
                reserved: 0,
                timestamp: 0,
                window_id: window.id,
                which: 1,
                x: 0.25,
                y: -1.5,
                direction: SDL_MOUSEWHEEL_FLIPPED,
                mouse_x: 0.,
                mouse_y: 0.,
                integer_x: 0,
                integer_y: -1,
            },
        );
        for (r#type, scale) in [
            (SDL_EVENT_PINCH_BEGIN, 0.0),
            (SDL_EVENT_PINCH_UPDATE, 1.25),
            (SDL_EVENT_PINCH_END, 0.0),
        ] {
            push(
                &window,
                SdlPinchEvent {
                    r#type,
                    reserved: 0,
                    timestamp: 0,
                    scale,
                    window_id: window.id,
                },
            );
        }
        window_event(&window, SDL_EVENT_WINDOW_MOUSE_LEAVE);
        assert_eq!(
            kinds(&mut window),
            [
                EventKind::MouseMove { x: 11, y: 20 },
                EventKind::MouseButton {
                    button: MouseButton::Right,
                    down: true,
                    x: 11,
                    y: 20
                },
                EventKind::ExtraButton {
                    button: 4,
                    down: true,
                    x: 11,
                    y: 20
                },
                EventKind::ExtraButton {
                    button: 4,
                    down: false,
                    x: 11,
                    y: 20
                },
                // The person chose this direction, so it is passed on as it is.
                EventKind::Wheel { x: 0.25, y: -1.5 },
                EventKind::Pinch { scale: 1.25 },
                EventKind::PointerLeft,
            ]
        );
    });
}

#[test]
fn dropped_files_have_a_place_and_a_full_path() {
    on_dummy_sdl_thread(|rt| {
        let mut window = open(rt);
        let path = CString::new("/tmp/a, b/ü.exr").unwrap();
        for (r#type, data) in [
            (SDL_EVENT_DROP_BEGIN, null()),
            (SDL_EVENT_DROP_POSITION, null()),
            (SDL_EVENT_DROP_FILE, path.as_ptr()),
            (SDL_EVENT_DROP_COMPLETE, null()),
        ] {
            push(
                &window,
                SdlDropEvent {
                    r#type,
                    reserved: 0,
                    timestamp: 0,
                    window_id: window.id,
                    x: 30.,
                    y: 40.,
                    source: null(),
                    data,
                },
            );
        }
        let hover = EventKind::FileHover { x: 30, y: 40 };
        assert_eq!(
            kinds(&mut window),
            [
                hover.clone(),
                hover,
                EventKind::FileDrop {
                    path: "/tmp/a, b/ü.exr".to_string(),
                    x: 30,
                    y: 40
                },
                EventKind::FileLeave,
            ]
        );
    });
}

#[test]
fn a_pen_stroke_keeps_its_pressure_and_ends_at_zero() {
    on_dummy_sdl_thread(|rt| {
        let mut window = open(rt);
        let axis = |window: &UiWindow, axis, value, pen_state| {
            push(
                window,
                SdlPenAxisEvent {
                    r#type: SDL_EVENT_PEN_AXIS,
                    reserved: 0,
                    timestamp: 0,
                    window_id: window.id,
                    which: 7,
                    pen_state,
                    x: 5.,
                    y: 6.,
                    axis,
                    value,
                    device_type: 0,
                },
            );
        };
        let touch = |window: &UiWindow, down| {
            push(
                window,
                SdlPenTouchEvent {
                    r#type: if down {
                        SDL_EVENT_PEN_DOWN
                    } else {
                        SDL_EVENT_PEN_UP
                    },
                    reserved: 0,
                    timestamp: 0,
                    window_id: window.id,
                    which: 7,
                    pen_state: u32::from(down),
                    x: 5.,
                    y: 6.,
                    eraser: false,
                    down,
                    device_type: 0,
                },
            );
        };
        axis(&window, SDL_PEN_AXIS_PRESSURE, 0.25, 0);
        axis(&window, SDL_PEN_AXIS_XTILT, -30.0, 0);
        touch(&window, true);
        axis(&window, SDL_PEN_AXIS_PRESSURE, 0.75, SDL_PEN_INPUT_DOWN);
        push(
            &window,
            SdlPenMotionEvent {
                r#type: SDL_EVENT_PEN_MOTION,
                reserved: 0,
                timestamp: 0,
                window_id: window.id,
                which: 7,
                pen_state: SDL_PEN_INPUT_DOWN,
                x: 9.,
                y: 6.,
                device_type: 0,
            },
        );
        touch(&window, false);
        let got: Vec<_> = kinds(&mut window)
            .into_iter()
            .map(|kind| match kind {
                EventKind::Pen {
                    x,
                    pressure,
                    tilt_x,
                    ..
                } => (x, pressure, tilt_x),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            got,
            [
                (5, 0.25, -30),
                (5, 0.75, -30),
                (9, 0.75, -30),
                (5, 0.0, -30)
            ]
        );
    });
}

#[test]
fn a_window_that_holds_the_mouse_tells_how_far_it_went() {
    on_dummy_sdl_thread(|rt| {
        let (mut window, mut other) = (open(rt), open(rt));
        window.pump();
        other.pump();
        let motion = |window: &UiWindow| SdlMouseMotionEvent {
            r#type: SDL_EVENT_MOUSE_MOTION,
            reserved: 0,
            timestamp: 0,
            window_id: window.id,
            which: 1,
            state: 0,
            x: 10.0,
            y: 20.0,
            xrel: -7.5,
            yrel: 1.0,
        };
        window.hold_mouse(true);
        for window in [&window, &other] {
            push(window, motion(window));
        }
        let way = EventKind::MouseMotion { dx: -7.5, dy: 1.0 };
        let place = EventKind::MouseMove { x: 10, y: 20 };
        assert_eq!(kinds(&mut window), [way]);
        assert_eq!(kinds(&mut other), std::slice::from_ref(&place));
        window.hold_mouse(false);
        push(&window, motion(&window));
        assert_eq!(kinds(&mut window), [place]);
    });
}

#[test]
fn both_kinds_of_window_share_the_queue_without_losing_events() {
    on_dummy_sdl_thread(|rt| {
        let mut first = open(rt);
        let mut second = open(rt);
        let mut game = DesktopWindow::open(
            "Game",
            64,
            48,
            DesktopPlacement::Minimised,
            DesktopWindowOptions::default(),
        )
        .unwrap();
        game.pump_events();
        first.pump();
        second.pump();
        window_event(&first, SDL_EVENT_WINDOW_MOUSE_LEAVE);
        window_event(&second, SDL_EVENT_WINDOW_CLOSE_REQUESTED);
        // The game window polls, and must keep the other windows' events.
        assert!(game.pump_events().is_empty());
        assert_eq!(kinds(&mut second), [EventKind::Close]);
        assert_eq!(kinds(&mut first), [EventKind::PointerLeft]);

        push(
            &first,
            SdlCommonEvent {
                r#type: SDL_EVENT_QUIT,
                reserved: 0,
                timestamp: 0,
            },
        );
        assert_eq!(kinds(&mut first), [EventKind::Close]);
        assert_eq!(kinds(&mut second), [EventKind::Close]);
        assert_eq!(game.pump_events(), [DesktopEvent::Close]);
    });
}

#[test]
fn clipboard_text_and_pictures_come_back_as_they_went_in() {
    on_dummy_sdl_thread(|rt| {
        let window = open(rt);
        window.set_clipboard_text("größe\n長さ").unwrap();
        assert_eq!(window.clipboard_text().as_deref(), Some("größe\n長さ"));
        let png = b"\x89PNG\r\n\x1a\nnot a whole file".to_vec();
        window
            .set_clipboard_image(png.clone(), 1, 1, &[0; 4])
            .unwrap();
        assert_eq!(window.clipboard_image(), Some(ClipboardImage::Png(png)));
        // New text replaces the picture and frees it.
        window.set_clipboard_text("text").unwrap();
        assert_eq!(window.clipboard_image(), None);
        assert_eq!(window.clipboard_text().as_deref(), Some("text"));
    });
}

#[test]
fn resizing_reports_scale_then_size() {
    on_dummy_sdl_thread(|rt| {
        let mut window = open(rt);
        assert_eq!(window.size(), (640, 400));
        assert_eq!(window.scale(), 1.0);
        window.set_size((800, 500));
        let got = kinds(&mut window);
        let resize = EventKind::Resize {
            width: 800,
            height: 500,
        };
        let at = got
            .iter()
            .position(|kind| *kind == resize)
            .unwrap_or_else(|| panic!("no resize in {got:?}"));
        assert_eq!(got[at - 1], EventKind::Scale { factor: 1.0 });
        assert_eq!(window.size(), (800, 500));
        window.present_bgra(&[0; 800 * 500 * 4], 800, 500).unwrap();
        assert!(window.present_bgra(&[0; 4], 800, 500).is_err());
    });
}

#[test]
fn another_thread_can_end_the_wait() {
    on_dummy_sdl_thread(|rt| {
        let mut window = open(rt);
        let waker = window.waker();
        let start = std::time::Instant::now();
        let thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            waker.wake();
        });
        window.wait(Duration::from_secs(20));
        thread.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(10));
        assert!(window.pump().is_empty());
        // Events that already arrived do not wait at all.
        window_event(&window, SDL_EVENT_WINDOW_MOUSE_LEAVE);
        window.wait(Duration::from_secs(20));
        assert_eq!(kinds(&mut window), [EventKind::PointerLeft]);
    });
}

#[test]
fn every_cursor_exists() {
    on_dummy_sdl_thread(|rt| {
        let mut window = open(rt);
        for cursor in [
            Cursor::Text,
            Cursor::Hidden,
            Cursor::Hand,
            Cursor::ResizeHorizontal,
            Cursor::Arrow,
        ] {
            window.set_cursor(cursor);
            CURSORS.with_borrow(|cursors| assert_eq!(cursors.shown, Some(cursor)));
        }
    });
}

#[test]
fn a_window_opens_where_it_was_and_within_reach() {
    on_dummy_sdl_thread(|rt| {
        let window = open(rt);
        window.set_position(120, 90);
        assert_eq!(window.position(), Some((120, 90)));
        // A screen that is gone.
        window.set_position(9000, -400);
        let (x, y) = window.position().unwrap();
        assert!((0..4000).contains(&x) && y >= 0, "{x} {y}");
    });
}

#[test]
fn a_window_covers_the_screen_and_comes_back() {
    on_dummy_sdl_thread(|rt| {
        let mut window = open(rt);
        window.show();
        window.pump();
        let before = window.size();
        assert!(!window.is_full_screen());
        window.set_full_screen(true);
        window.pump();
        assert!(window.is_full_screen());
        assert!(window.size().0 > before.0, "{:?}", window.size());
        window.set_full_screen(false);
        window.pump();
        assert!(!window.is_full_screen());
        assert_eq!(window.size(), before);
        // SDL's display without a screen has no windows above others, and the
        // window says so instead of pretending.
        window.set_always_on_top(true).unwrap_err();
        assert!(!window.is_always_on_top());
        window.set_always_on_top(false).unwrap();
    });
}

#[test]
fn selected_text_is_not_the_clipboard() {
    on_dummy_sdl_thread(|rt| {
        let window = open(rt);
        window.set_clipboard_text("copied").unwrap();
        window.set_selected_text("selected ÄÖ");
        assert_eq!(window.selected_text().as_deref(), Some("selected ÄÖ"));
        assert_eq!(window.clipboard_text().as_deref(), Some("copied"));
        window.set_selected_text("");
        assert_eq!(window.selected_text(), None);
    });
}

#[test]
fn a_window_can_belong_to_another() {
    on_dummy_sdl_thread(|rt| {
        let main = open(rt);
        let mut tool = open(rt);
        tool.set_owner(&main);
        tool.show();
        assert!(tool.pump().iter().all(|event| event.window == tool.id()));
        drop(tool);
        assert_eq!(main.size(), (640, 400));
    });
}
