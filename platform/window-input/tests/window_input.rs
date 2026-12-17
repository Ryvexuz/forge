use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use window_input::events::{
    EventKind, EventLogError, GamepadAxis, GamepadButton, InputEvent, MouseButton, WindowId,
    decode_log, encode_log, normalize_gamepad_axis, normalize_gamepad_stick,
    normalize_gamepad_trigger,
};
use window_input::latency::{Clock, FakeClock, LatencyRecorder, QpcClock};
use window_input::pen::{
    PenError, PenPhase, PenSample, PenTimeSource, decode_pen_pressure, decode_pen_rotation,
    decode_pen_tilt, normalize_pen_rotation_degrees,
};
#[cfg(not(any(windows, target_os = "linux")))]
use window_input::win32::WindowError;
use window_input::win32::WindowHost;

#[test]
fn promoted_pen_is_distinct_from_mouse_and_touch() {
    use window_input::pen::is_promoted_pen;
    assert!(is_promoted_pen(0xff51_5700));
    assert!(is_promoted_pen(0xff51_577f));
    assert!(!is_promoted_pen(0xff51_5781));
    assert!(!is_promoted_pen(0));
    assert!(!is_promoted_pen(0xff51_5601));
}

#[test]
fn latency_log_round_trip() {
    let events = vec![
        InputEvent {
            window: WindowId(1),
            t0_us: 100,
            t1_us: 125,
            kind: EventKind::Key {
                code: 65,
                down: true,
            },
        },
        InputEvent {
            window: WindowId(1),
            t0_us: 200,
            t1_us: 240,
            kind: EventKind::MouseMove { x: -12, y: 480 },
        },
        InputEvent {
            window: WindowId(2),
            t0_us: 300,
            t1_us: 350,
            kind: EventKind::MouseButton {
                button: MouseButton::Right,
                down: false,
                x: 10,
                y: 20,
            },
        },
        InputEvent {
            window: WindowId(2),
            t0_us: 400,
            t1_us: 460,
            kind: EventKind::Pen {
                x: 50,
                y: 60,
                pressure: 0.5,
                tilt_x: -45,
                tilt_y: 30,
                rotation: 180,
            },
        },
        InputEvent {
            window: WindowId(1),
            t0_us: 500,
            t1_us: 510,
            kind: EventKind::Resize {
                width: 1280,
                height: 720,
            },
        },
        InputEvent {
            window: WindowId(1),
            t0_us: 600,
            t1_us: 605,
            kind: EventKind::Close,
        },
    ];
    let text = encode_log(&events);
    let parsed = decode_log(&text).unwrap();
    assert_eq!(parsed, events);
    assert_eq!(encode_log(&parsed), text);

    assert_eq!(decode_log("bad\n"), Err(EventLogError::InvalidHeader));
    assert!(matches!(
        decode_log("wininput 1\nlog,1,200,100,close\n"),
        Err(EventLogError::MalformedLine { line: 2, .. })
    ));
}

#[test]
fn latency_detects_known_delay() {
    let fake = FakeClock::new(1000);
    let mut rec = LatencyRecorder::new();
    let t0 = fake.now_us();
    fake.advance(5000);
    let t1 = fake.now_us();
    rec.record(t0, t1);
    assert_eq!(rec.summary().unwrap().p50_us, 5000);

    let real = QpcClock::new();
    let start = real.now_us();
    let gate = (Mutex::new(false), Condvar::new());
    let (lock, cvar) = &gate;
    let deadline = Instant::now() + Duration::from_secs(2);
    // Bounded wait using Condvar timeout rather than an unbounded busy-spin loop.
    std::thread::sleep(Duration::from_millis(6));
    let mut guard = lock.lock().unwrap();
    while real.now_us().saturating_sub(start) < 5000 {
        let now = Instant::now();
        assert!(
            now < deadline,
            "QpcClock did not advance by 5000us within bounded 2s deadline"
        );
        let step = Duration::from_millis(1).min(deadline.saturating_duration_since(now));
        let (g, _) = cvar.wait_timeout(guard, step).unwrap();
        guard = g;
        if *guard {
            break;
        }
    }
    let end = real.now_us();
    let mut real_rec = LatencyRecorder::new();
    real_rec.record(start, end);
    assert!(real_rec.summary().unwrap().max_us >= 5000);
}

#[test]
fn decode_pen_pressure_all_1025_values() {
    let mut prev = -1.0_f32;
    for raw in 0..=1024 {
        let val = decode_pen_pressure(raw).unwrap();
        assert_eq!(val, (raw as f32) / 1024.0);
        assert!(val > prev);
        prev = val;
    }
    assert_eq!(decode_pen_pressure(0).unwrap(), 0.0);
    assert_eq!(decode_pen_pressure(512).unwrap(), 0.5);
    assert_eq!(decode_pen_pressure(1024).unwrap(), 1.0);
}

#[test]
fn decode_pen_tilt_and_rotation_full_range() {
    for tilt in -90..=90 {
        assert_eq!(decode_pen_tilt(tilt).unwrap(), tilt as i16);
    }
    for rot in 0..=359 {
        assert_eq!(decode_pen_rotation(rot).unwrap(), rot as u16);
    }
}

#[test]
fn decode_pen_rejects_out_of_range() {
    assert_eq!(
        decode_pen_pressure(-1),
        Err(PenError::PressureOutOfRange(-1))
    );
    assert_eq!(
        decode_pen_pressure(1025),
        Err(PenError::PressureOutOfRange(1025))
    );
    assert_eq!(decode_pen_tilt(-91), Err(PenError::TiltOutOfRange(-91)));
    assert_eq!(decode_pen_tilt(91), Err(PenError::TiltOutOfRange(91)));
    assert_eq!(
        decode_pen_rotation(-1),
        Err(PenError::RotationOutOfRange(-1))
    );
    assert_eq!(
        decode_pen_rotation(360),
        Err(PenError::RotationOutOfRange(360))
    );
}

#[cfg(target_os = "linux")]
fn ensure_linux_headless_video_driver() -> Option<foundation::dynlib::DynLib> {
    let has_env = |name: &str| std::env::var_os(name).is_some_and(|v| !v.is_empty());
    if has_env("DISPLAY")
        || has_env("WAYLAND_DISPLAY")
        || has_env("SDL_VIDEO_DRIVER")
        || has_env("SDL_VIDEODRIVER")
    {
        return None;
    }

    // Keep the loaded SDL3 handle alive across `WindowHost::new()` so the hint persists
    // without mutating process environment variables from a multi-threaded test runner.
    let _guard = window_input::SDL_INIT_LOCK.lock().unwrap();
    let lib = window_input::load_sdl3().ok()?;
    // SAFETY: `SDL_SetHint` matches SDL3's stable C ABI, is safe to call before `SDL_Init`,
    // and receives static NUL-terminated C strings.
    unsafe {
        if let Ok(set_hint) = lib.symbol::<unsafe extern "C" fn(
            *const core::ffi::c_char,
            *const core::ffi::c_char,
        ) -> bool>(c"SDL_SetHint")
        {
            let _ = set_hint(c"SDL_VIDEO_DRIVER".as_ptr(), c"dummy".as_ptr());
        }
    }
    Some(lib)
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn two_windows_run_at_once() {
    #[cfg(target_os = "linux")]
    let _headless_sdl = ensure_linux_headless_video_driver();
    let mut host = WindowHost::new().unwrap();
    let wa = host.create_window("Broadsword A", 320, 240).unwrap();
    let wb = host.create_window("Broadsword B", 320, 240).unwrap();

    assert_ne!(wa, wb);
    assert_ne!(
        host.native_handle(wa).unwrap(),
        host.native_handle(wb).unwrap()
    );
    assert!(host.is_alive(wa).unwrap());
    assert!(host.is_alive(wb).unwrap());

    for i in 0..100 {
        host.post_key(wa, 65 + (i % 26) as u32, i % 2 == 0).unwrap();
        host.post_mouse_move(wa, i, i * 2).unwrap();

        host.post_key(wb, 97 + (i % 26) as u32, i % 2 == 1).unwrap();
        host.post_mouse_move(wb, i + 1000, i * 3).unwrap();
    }
    host.pump_messages();

    let ev_a = host.take_events(wa).unwrap();
    let ev_b = host.take_events(wb).unwrap();
    assert_eq!(ev_a.len(), 200);
    assert_eq!(ev_b.len(), 200);
    assert!(ev_a.iter().all(|e| e.window == wa));
    assert!(ev_b.iter().all(|e| e.window == wb));
    assert!(host.is_alive(wa).unwrap());
    assert!(host.is_alive(wb).unwrap());
}

#[test]
fn normalize_pen_rotation_degrees_wraps_and_rejects_non_finite() {
    assert_eq!(normalize_pen_rotation_degrees(0.0), Some(0));
    assert_eq!(normalize_pen_rotation_degrees(-0.0), Some(0));
    assert_eq!(normalize_pen_rotation_degrees(90.0), Some(90));
    assert_eq!(normalize_pen_rotation_degrees(179.9), Some(180));
    assert_eq!(normalize_pen_rotation_degrees(-180.0), Some(180));
    assert_eq!(normalize_pen_rotation_degrees(-90.0), Some(270));
    assert_eq!(normalize_pen_rotation_degrees(-1.0), Some(359));
    assert_eq!(normalize_pen_rotation_degrees(-0.1), Some(0));
    assert_eq!(normalize_pen_rotation_degrees(359.6), Some(0));
    assert_eq!(normalize_pen_rotation_degrees(360.0), Some(0));
    assert_eq!(normalize_pen_rotation_degrees(725.0), Some(5));
    assert_eq!(normalize_pen_rotation_degrees(-365.0), Some(355));
    assert_eq!(normalize_pen_rotation_degrees(f32::NAN), None);
    assert_eq!(normalize_pen_rotation_degrees(f32::INFINITY), None);
    assert_eq!(normalize_pen_rotation_degrees(f32::NEG_INFINITY), None);

    let valid = PenSample {
        id: 1,
        phase: PenPhase::Down,
        x: 10,
        y: 20,
        pressure: 0.5,
        tilt_x: 0,
        tilt_y: 0,
        rotation: 359,
        t0_us: 100,
        source: PenTimeSource::LinuxMonotonic,
    };
    assert!(valid.valid());
    assert!(
        !PenSample {
            rotation: 360,
            ..valid
        }
        .valid()
    );
}

#[test]
fn gamepad_axis_normalization_handles_full_i16_range_and_triggers() {
    assert_eq!(normalize_gamepad_stick(i16::MIN), -1.0);
    assert_eq!(normalize_gamepad_stick(-16384), -0.5);
    assert_eq!(normalize_gamepad_stick(0), 0.0);
    assert_eq!(normalize_gamepad_stick(i16::MAX), 1.0);

    let mut prev = f32::NEG_INFINITY;
    for raw in i16::MIN..=i16::MAX {
        let v = normalize_gamepad_stick(raw);
        assert!(v.is_finite() && (-1.0..=1.0).contains(&v));
        assert!(
            v >= prev,
            "stick normalization regressed at {raw}: {v} < {prev}"
        );
        prev = v;
    }

    assert_eq!(normalize_gamepad_trigger(i16::MIN), 0.0);
    assert_eq!(normalize_gamepad_trigger(-1), 0.0);
    assert_eq!(normalize_gamepad_trigger(0), 0.0);
    assert_eq!(normalize_gamepad_trigger(i16::MAX), 1.0);

    let mut prev_t = -1.0_f32;
    for raw in 0..=i16::MAX {
        let v = normalize_gamepad_trigger(raw);
        assert!(v.is_finite() && (0.0..=1.0).contains(&v));
        assert!(
            v >= prev_t,
            "trigger normalization regressed at {raw}: {v} < {prev_t}"
        );
        prev_t = v;
    }

    assert!(!GamepadAxis::LeftX.is_trigger());
    assert!(!GamepadAxis::RightY.is_trigger());
    assert!(GamepadAxis::LeftTrigger.is_trigger());
    assert!(GamepadAxis::RightTrigger.is_trigger());
    assert_eq!(normalize_gamepad_axis(GamepadAxis::LeftX, i16::MIN), -1.0);
    assert_eq!(GamepadAxis::LeftTrigger.normalize(-500), 0.0);
    assert_eq!(GamepadAxis::RightTrigger.normalize(i16::MAX), 1.0);
}

#[test]
fn gamepad_events_round_trip_and_reject_malformed_rows() {
    let mut events = Vec::new();
    for (idx, (axis, value)) in [
        (GamepadAxis::LeftX, i16::MIN),
        (GamepadAxis::LeftY, -12345),
        (GamepadAxis::RightX, 0),
        (GamepadAxis::RightY, i16::MAX),
        (GamepadAxis::LeftTrigger, 0),
        (GamepadAxis::RightTrigger, 20000),
    ]
    .into_iter()
    .enumerate()
    {
        let t0 = 1000 + idx as u64 * 10;
        events.push(InputEvent {
            window: WindowId(3),
            t0_us: t0,
            t1_us: t0 + 5,
            kind: EventKind::GamepadAxis {
                gamepad: 7,
                axis,
                value,
            },
        });
    }
    for (idx, button) in [
        GamepadButton::South,
        GamepadButton::East,
        GamepadButton::West,
        GamepadButton::North,
        GamepadButton::Back,
        GamepadButton::Guide,
        GamepadButton::Start,
        GamepadButton::LeftStick,
        GamepadButton::RightStick,
        GamepadButton::LeftShoulder,
        GamepadButton::RightShoulder,
        GamepadButton::DPadUp,
        GamepadButton::DPadDown,
        GamepadButton::DPadLeft,
        GamepadButton::DPadRight,
    ]
    .into_iter()
    .enumerate()
    {
        let t0 = 2000 + idx as u64 * 10;
        events.push(InputEvent {
            window: WindowId(3),
            t0_us: t0,
            t1_us: t0 + 4,
            kind: EventKind::GamepadButton {
                gamepad: 7,
                button,
                down: idx % 2 == 0,
            },
        });
    }

    let text = encode_log(&events);
    let decoded = decode_log(&text).unwrap();
    assert_eq!(decoded, events);
    assert_eq!(encode_log(&decoded), text);

    for bad_row in [
        "wininput 1\nlog,1,10,20,gaxis,7,bogus,100\n",
        "wininput 1\nlog,1,10,20,gaxis,7,lx,40000\n",
        "wininput 1\nlog,1,10,20,gaxis,7,lx\n",
        "wininput 1\nlog,1,10,20,gbtn,7,bogus,1\n",
        "wininput 1\nlog,1,10,20,gbtn,7,south,2\n",
        "wininput 1\nlog,1,10,20,gbtn,7,south\n",
    ] {
        assert!(
            matches!(
                decode_log(bad_row),
                Err(EventLogError::MalformedLine { line: 2, .. })
            ),
            "expected malformed line error for: {bad_row:?}"
        );
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
#[test]
fn window_host_reports_unsupported_on_non_windows() {
    assert!(matches!(WindowHost::new(), Err(WindowError::Unsupported)));
}
