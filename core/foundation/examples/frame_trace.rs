use std::fs::{self, File};
use std::hint::black_box;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use foundation::log::{Level, Logger, MemorySink};
use foundation::trace;

fn find_broadsword_root() -> Option<PathBuf> {
    let mut seeds = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        seeds.push(cwd);
    }
    if let Some(manifest) = option_env!("CARGO_MANIFEST_DIR") {
        seeds.push(PathBuf::from(manifest));
    }
    for seed in seeds {
        let mut cur: &Path = &seed;
        loop {
            if cur.join("forge.toml").is_file() || (cur.join("Cargo.toml").is_file() && cur.join("core").is_dir()) {
                return Some(cur.to_path_buf());
            }
            match cur.parent() {
                Some(parent) => cur = parent,
                None => break,
            }
        }
    }
    None
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let sink = Arc::new(MemorySink::new());
    let logger = Logger::new(Level::Info, Arc::clone(&sink) as Arc<dyn foundation::log::LogSink>);

    trace::clear();
    trace::set_enabled(true);

    {
        let _frame = trace::span("frame");
        {
            let _input = trace::span("input");
            black_box(42_u64.wrapping_mul(7));
        }
        {
            let _physics = trace::span("physics_broadphase");
            std::thread::scope(|scope| {
                for worker in 0..4_u64 {
                    scope.spawn(move || {
                        for idx in 4 * worker..4 * worker + 4 {
                            let _worker = trace::span("physics_chunk");
                            let mut acc = idx;
                            for k in 0..25_000 {
                                acc = acc.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(k);
                            }
                            black_box(acc);
                        }
                        trace::flush_thread();
                    });
                }
            });
        }
        {
            let _cull = trace::span("cull");
            black_box((0_u64..10_000).sum::<u64>());
        }
        {
            let _render = trace::span("render");
            black_box((0_u64..20_000).fold(0_u64, u64::wrapping_add));
        }
        {
            let _present = trace::span("present");
            black_box(1_u64);
        }
    }
    trace::set_enabled(false);

    let out_path = find_broadsword_root()
        .map(|r| r.join("scratch").join("traces").join("frame_0001.json"))
        .unwrap_or_else(|| PathBuf::from("scratch").join("traces").join("frame_0001.json"));
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let events = trace::snapshot_events();
    let event_count = events.len();
    {
        let file = File::create(&out_path)?;
        let mut writer = BufWriter::new(file);
        trace::write_chrome_json(&mut writer)?;
    }

    logger.log(
        Level::Info,
        "frame_trace",
        "wrote Chrome Trace Event frame capture",
        &[("events", &event_count.to_string())],
    );
    assert_eq!(sink.records().len(), 1);

    println!(
        "frame_trace: ok events={} path=scratch/traces/frame_0001.json",
        event_count
    );
    Ok(())
}
