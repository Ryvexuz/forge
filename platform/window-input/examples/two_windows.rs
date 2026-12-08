use std::process::ExitCode;
use window_input::win32::WindowHost;

fn main() -> ExitCode {
    let mut host = WindowHost::new().expect("WindowHost::new failed");
    let wa = host.create_window("Window A", 320, 240).expect("create A");
    let wb = host.create_window("Window B", 320, 240).expect("create B");

    for i in 0..100 {
        let _ = host.post_key(wa, 65 + (i % 26) as u32, i % 2 == 0);
        let _ = host.post_mouse_move(wa, i, i);
        let _ = host.post_key(wb, 97 + (i % 26) as u32, i % 2 == 1);
        let _ = host.post_mouse_move(wb, i + 500, i);
    }
    host.pump_messages();
    let ev_a = host.take_events(wa).unwrap();
    let ev_b = host.take_events(wb).unwrap();

    if ev_a.len() != 200
        || ev_b.len() != 200
        || !ev_a.iter().all(|e| e.window == wa)
        || !ev_b.iter().all(|e| e.window == wb)
        || !host.is_alive(wa).unwrap()
        || !host.is_alive(wb).unwrap()
    {
        println!(
            "two_windows: FAIL windows=2 events_a={} events_b={}",
            ev_a.len(),
            ev_b.len()
        );
        return ExitCode::from(1);
    }

    println!(
        "two_windows: ok windows=2 events_a={} events_b={}",
        ev_a.len(),
        ev_b.len()
    );
    ExitCode::SUCCESS
}
