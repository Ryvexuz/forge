#![cfg(target_os = "linux")]

use std::sync::{OnceLock, mpsc};
use window_input::desktop::{DesktopPlacement, DesktopWindow, DesktopWindowOptions};
use window_input::events::{
    EventKind, InputEvent, WININPUT_HEADER, WindowId, decode_log, encode_log,
};
use window_input::host::{WindowError, WindowHost};
use window_input::latency::{Clock, LatencyRecorder};

type Job = Box<dyn FnOnce() + Send>;

static SDL_THREAD: OnceLock<mpsc::Sender<Job>> = OnceLock::new();

/// Runs all `WindowHost` integration tests sequentially on one dedicated SDL video owner thread,
/// matching SDL3's single-thread video ownership invariant under parallel `libtest`.
fn on_sdl_thread<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let tx = SDL_THREAD.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("linux-host-sdl-owner".to_string())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    job();
                }
            })
            .expect("failed to spawn linux-host SDL owner thread");
        tx
    });

    let (res_tx, res_rx) = mpsc::sync_channel::<std::thread::Result<R>>(1);
    let job: Job = Box::new(move || {
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = res_tx.send(out);
    });
    tx.send(job).expect("linux-host SDL owner thread exited");
    match res_rx
        .recv()
        .expect("linux-host SDL owner thread exited before replying")
    {
        Ok(val) => val,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

#[test]
fn two_windows_isolation_zero_cross_talk() {
    on_sdl_thread(|| {
        let mut host = WindowHost::new().expect("WindowHost::new failed");
        let wa = host.create_window("Host Window A", 320, 240).unwrap();
        let wb = host.create_window("Host Window B", 320, 240).unwrap();

        assert_ne!(wa, wb);
        let handle_a = host.native_handle(wa).unwrap();
        let handle_b = host.native_handle(wb).unwrap();
        assert_ne!(handle_a, 0);
        assert_ne!(handle_b, 0);
        assert_ne!(handle_a, handle_b);
        assert!(host.is_alive(wa).unwrap());
        assert!(host.is_alive(wb).unwrap());

        for i in 0..100 {
            host.post_key(wa, 65 + (i % 26) as u32, i % 2 == 0).unwrap();
            host.post_mouse_move(wa, i, i * 2).unwrap();

            host.post_key(wb, 97 + (i % 26) as u32, i % 2 == 1).unwrap();
            host.post_mouse_move(wb, i + 500, i * 3).unwrap();
        }
        host.pump_messages();

        let ev_a = host.take_events(wa).unwrap();
        let ev_b = host.take_events(wb).unwrap();
        assert_eq!(ev_a.len(), 200);
        assert_eq!(ev_b.len(), 200);
        assert!(ev_a.iter().all(|e| e.window == wa && e.t0_us <= e.t1_us));
        assert!(ev_b.iter().all(|e| e.window == wb && e.t0_us <= e.t1_us));

        for i in 0..100 {
            let key_a = &ev_a[i * 2];
            let move_a = &ev_a[i * 2 + 1];
            assert_eq!(
                key_a.kind,
                EventKind::Key {
                    code: 65 + (i % 26) as u32,
                    down: i % 2 == 0,
                }
            );
            assert_eq!(
                move_a.kind,
                EventKind::MouseMove {
                    x: i as i32,
                    y: (i * 2) as i32,
                }
            );

            let key_b = &ev_b[i * 2];
            let move_b = &ev_b[i * 2 + 1];
            assert_eq!(
                key_b.kind,
                EventKind::Key {
                    code: 97 + (i % 26) as u32,
                    down: i % 2 == 1,
                }
            );
            assert_eq!(
                move_b.kind,
                EventKind::MouseMove {
                    x: (i + 500) as i32,
                    y: (i * 3) as i32,
                }
            );
        }

        // Queues are drained after take_events and windows remain alive.
        assert!(host.take_events(wa).unwrap().is_empty());
        assert!(host.take_events(wb).unwrap().is_empty());
        assert!(host.is_alive(wa).unwrap());
        assert!(host.is_alive(wb).unwrap());
    });
}

#[test]
fn latency_probe_2000_monotonic_wininput1_within_budget() {
    on_sdl_thread(|| {
        const COUNT: usize = 2000;
        const P99_BUDGET_US: u64 = 5000;

        let mut host = WindowHost::new().expect("WindowHost::new failed");
        let win = host.create_window("Latency Host", 320, 240).unwrap();

        let mut rec = LatencyRecorder::new();
        let mut all_events: Vec<InputEvent> = Vec::with_capacity(COUNT);
        for i in 0..COUNT {
            let x = (i % 320) as i32 - 160;
            let y = (i % 240) as i32 - 120;
            let posted_t0 = host.post_latency_probe(win, x, y).unwrap();
            host.pump_messages();
            let drained = host.take_events(win).unwrap();
            assert_eq!(drained.len(), 1, "expected 1 probe event at iteration {i}");
            let ev = &drained[0];
            assert_eq!(ev.window, win);
            assert_eq!(ev.t0_us, posted_t0);
            assert!(
                ev.t0_us <= ev.t1_us,
                "probe {i}: t0_us={} > t1_us={}",
                ev.t0_us,
                ev.t1_us
            );
            assert_eq!(ev.kind, EventKind::MouseMove { x, y });
            rec.record(ev.t0_us, ev.t1_us);
            all_events.push(drained.into_iter().next().unwrap());
        }

        for pair in all_events.windows(2) {
            assert!(
                pair[0].t0_us <= pair[1].t0_us,
                "t0_us regressed: {} -> {}",
                pair[0].t0_us,
                pair[1].t0_us
            );
            assert!(
                pair[0].t1_us <= pair[1].t1_us,
                "t1_us regressed: {} -> {}",
                pair[0].t1_us,
                pair[1].t1_us
            );
        }

        let log_text = encode_log(&all_events);
        assert!(log_text.starts_with(WININPUT_HEADER));
        let log_rows = log_text.lines().filter(|l| l.starts_with("log,")).count();
        assert_eq!(log_rows, COUNT);

        let decoded = decode_log(&log_text).expect("wininput 1 decode_log failed");
        assert_eq!(decoded, all_events);

        let summary = rec.summary().expect("non-empty latency summary");
        assert_eq!(summary.count, COUNT);
        assert!(
            summary.p99_us <= P99_BUDGET_US,
            "p99_us {} exceeded budget {} (p50_us={}, max_us={})",
            summary.p99_us,
            P99_BUDGET_US,
            summary.p50_us,
            summary.max_us
        );
    });
}

#[test]
fn unknown_window_errors_and_invalid_dimensions() {
    on_sdl_thread(|| {
        let mut host = WindowHost::new().expect("WindowHost::new failed");
        let unknown = WindowId(9999);

        assert_eq!(
            host.native_handle(unknown),
            Err(WindowError::UnknownWindow(unknown))
        );
        assert_eq!(
            host.is_alive(unknown),
            Err(WindowError::UnknownWindow(unknown))
        );
        assert_eq!(
            host.post_key(unknown, 65, true),
            Err(WindowError::UnknownWindow(unknown))
        );
        assert_eq!(
            host.post_mouse_move(unknown, 10, 20),
            Err(WindowError::UnknownWindow(unknown))
        );
        assert_eq!(
            host.post_latency_probe(unknown, 10, 20),
            Err(WindowError::UnknownWindow(unknown))
        );
        assert_eq!(
            host.post_close(unknown),
            Err(WindowError::UnknownWindow(unknown))
        );
        assert_eq!(
            host.take_events(unknown),
            Err(WindowError::UnknownWindow(unknown))
        );

        assert!(matches!(
            host.create_window("Zero Width", 0, 240),
            Err(WindowError::OsError(_))
        ));
        assert!(matches!(
            host.create_window("Negative Height", 320, -1),
            Err(WindowError::OsError(_))
        ));
        assert!(matches!(
            host.create_window("Bad\0Title", 320, 240),
            Err(WindowError::OsError(_))
        ));
    });
}

#[test]
fn close_event_routing_and_is_alive() {
    on_sdl_thread(|| {
        let mut host = WindowHost::new().expect("WindowHost::new failed");
        let wa = host.create_window("Closable A", 320, 240).unwrap();
        let wb = host.create_window("Sibling B", 320, 240).unwrap();

        assert!(host.is_alive(wa).unwrap());
        assert!(host.is_alive(wb).unwrap());

        host.post_close(wa).unwrap();
        host.pump_messages();

        let ev_a = host.take_events(wa).unwrap();
        let ev_b = host.take_events(wb).unwrap();
        assert_eq!(ev_a.len(), 1);
        assert_eq!(ev_a[0].window, wa);
        assert_eq!(ev_a[0].kind, EventKind::Close);
        assert!(ev_a[0].t0_us <= ev_a[0].t1_us);
        assert!(ev_b.is_empty(), "close event leaked to sibling window");

        // Matching Win32 WM_CLOSE semantics, close request emits EventKind::Close without
        // automatically destroying the window until Drop.
        assert!(host.is_alive(wa).unwrap());
        assert!(host.is_alive(wb).unwrap());
    });
}

#[test]
fn clean_drop_win32_alias_and_desktop_window_coexistence() {
    on_sdl_thread(|| {
        {
            let mut host1 = WindowHost::new().expect("first WindowHost::new failed");
            let w1 = host1.create_window("Drop Window 1", 200, 150).unwrap();
            let w2 = host1.create_window("Drop Window 2", 200, 150).unwrap();
            host1.post_key(w1, 65, true).unwrap();
            host1.post_mouse_move(w2, 42, 24).unwrap();
            // Drop with pending queued events and 2 live SDL windows.
        }

        // Verify `window_input::win32::WindowHost` delegates to Linux `WindowHost` cleanly.
        let mut host2 =
            window_input::win32::WindowHost::new().expect("win32::WindowHost::new on Linux failed");
        let t_start = host2.clock().now_us();
        let w3 = host2.create_window("Fresh Window", 256, 192).unwrap();
        assert!(host2.is_alive(w3).unwrap());
        host2.pump_messages();
        assert!(
            host2.take_events(w3).unwrap().is_empty(),
            "stale events from dropped host must not leak into fresh host"
        );

        host2.post_mouse_move(w3, 12, 34).unwrap();
        host2.pump_messages();
        let ev = host2.take_events(w3).unwrap();
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].kind, EventKind::MouseMove { x: 12, y: 34 });
        assert!(host2.clock().now_us() >= t_start);

        // Coexist cleanly with DesktopWindow on the same SDL3 video runtime.
        let desktop = DesktopWindow::open(
            "Coexisting Desktop",
            128,
            96,
            DesktopPlacement::Minimised,
            DesktopWindowOptions::default(),
        )
        .expect("DesktopWindow::open must coexist with WindowHost");
        assert_eq!((desktop.width(), desktop.height()), (128, 96));
        assert!(host2.is_alive(w3).unwrap());
        drop(desktop);
        drop(host2);
    });
}
