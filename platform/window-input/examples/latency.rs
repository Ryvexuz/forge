use std::process::ExitCode;
use window_input::events::{decode_log, encode_log};
use window_input::host::WindowHost;
use window_input::latency::LatencyRecorder;

fn parse_arg(args: &[String], flag: &str) -> Option<u64> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .and_then(|w| w[1].parse::<u64>().ok())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let events = parse_arg(&args, "--events").unwrap_or(2000) as usize;
    let p99_max_us = match parse_arg(&args, "--p99-max-us") {
        Some(v) => v,
        None => {
            eprintln!("usage: latency --events <n> --p99-max-us <us>");
            return ExitCode::from(2);
        }
    };

    let mut host = WindowHost::new().expect("WindowHost::new failed");
    let win = host
        .create_window("Latency Probe", 320, 240)
        .expect("create_window failed");

    let mut rec = LatencyRecorder::new();
    let mut all_events = Vec::with_capacity(events);
    for i in 0..events {
        let _ = host.post_latency_probe(win, (i % 320) as i32, (i % 240) as i32);
        host.pump_messages();
        let drained = host.take_events(win).expect("take_events failed");
        for ev in drained {
            rec.record(ev.t0_us, ev.t1_us);
            all_events.push(ev);
        }
    }

    let log_text = encode_log(&all_events);
    let log_rows = log_text.lines().filter(|l| l.starts_with("log,")).count();
    let received = all_events.len();

    if received != events {
        println!(
            "latency: FAIL lost events={events} received={received} p99_us=0 budget_us={p99_max_us}"
        );
        return ExitCode::from(1);
    }
    if log_rows != events {
        println!(
            "latency: FAIL rows events={events} received={received} p99_us=0 budget_us={p99_max_us}"
        );
        return ExitCode::from(1);
    }
    let decoded = match decode_log(&log_text) {
        Ok(rows) if rows.len() == events => rows,
        _ => {
            println!(
                "latency: FAIL rows events={events} received={received} p99_us=0 budget_us={p99_max_us}"
            );
            return ExitCode::from(1);
        }
    };
    let monotonic = decoded.windows(2).all(|w| {
        w[0].t0_us <= w[0].t1_us
            && w[1].t0_us <= w[1].t1_us
            && w[0].t0_us <= w[1].t0_us
            && w[0].t1_us <= w[1].t1_us
    });
    if !monotonic {
        println!(
            "latency: FAIL rows events={events} received={received} p99_us=0 budget_us={p99_max_us}"
        );
        return ExitCode::from(1);
    }
    let summary = rec.summary().expect("non-empty summary");
    if summary.p99_us > p99_max_us {
        println!(
            "latency: FAIL p99 events={events} received={received} p99_us={} budget_us={p99_max_us}",
            summary.p99_us
        );
        return ExitCode::from(1);
    }

    println!(
        "latency: ok events={events} received={received} p50_us={} p99_us={} max_us={}",
        summary.p50_us, summary.p99_us, summary.max_us
    );
    ExitCode::SUCCESS
}
