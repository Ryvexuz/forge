use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use window_input::events::{decode_log, encode_log, EventKind, EventLogError, InputEvent, MouseButton, WindowId};
use window_input::latency::{Clock, FakeClock, LatencyRecorder, QpcClock};
use window_input::pen::{decode_pen_pressure, decode_pen_rotation, decode_pen_tilt, PenError};
#[cfg(not(windows))]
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
            kind: EventKind::Key { code: 65, down: true },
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
            kind: EventKind::Resize { width: 1280, height: 720 },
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
    assert_eq!(decode_pen_pressure(-1), Err(PenError::PressureOutOfRange(-1)));
    assert_eq!(decode_pen_pressure(1025), Err(PenError::PressureOutOfRange(1025)));
    assert_eq!(decode_pen_tilt(-91), Err(PenError::TiltOutOfRange(-91)));
    assert_eq!(decode_pen_tilt(91), Err(PenError::TiltOutOfRange(91)));
    assert_eq!(decode_pen_rotation(-1), Err(PenError::RotationOutOfRange(-1)));
    assert_eq!(decode_pen_rotation(360), Err(PenError::RotationOutOfRange(360)));
}

#[cfg(windows)]
#[test]
fn two_windows_run_at_once() {
    let mut host = WindowHost::new().unwrap();
    let wa = host.create_window("Broadsword A", 320, 240).unwrap();
    let wb = host.create_window("Broadsword B", 320, 240).unwrap();

    assert_ne!(wa, wb);
    assert_ne!(host.native_handle(wa).unwrap(), host.native_handle(wb).unwrap());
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

#[cfg(not(windows))]
#[test]
fn window_host_reports_unsupported_on_non_windows() {
    assert!(matches!(WindowHost::new(), Err(WindowError::Unsupported)));
}
