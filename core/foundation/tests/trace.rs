use foundation::log::{Level, Logger, MemorySink};
use foundation::trace;
use std::sync::{Arc, Mutex};

static TRACE_TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn trace_disabled_records_nothing_and_enabled_exports_chrome_json() {
    let _lock = TRACE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    trace::clear();
    trace::set_enabled(false);
    {
        let _g = trace::span("ignored_span");
    }
    assert!(trace::snapshot_events().is_empty());

    trace::set_enabled(true);
    {
        let _outer = trace::span("frame");
        let h = std::thread::spawn(|| {
            let _worker = trace::span("worker_job");
            std::thread::sleep(std::time::Duration::from_millis(2));
            trace::flush_thread();
        });
        h.join().unwrap();
    }
    trace::set_enabled(false);

    let mut buf = Vec::new();
    trace::write_chrome_json(&mut buf).unwrap();
    let json = String::from_utf8(buf).unwrap();
    assert!(json.starts_with("{\"traceEvents\":["));
    assert!(json.contains("\"name\":\"frame\""));
    assert!(json.contains("\"name\":\"worker_job\""));
    assert!(json.contains("\"ph\":\"X\""));
    trace::clear();
}

#[test]
fn structured_logger_filters_levels_and_keeps_fields() {
    let sink = Arc::new(MemorySink::new());
    let logger = Logger::new(Level::Info, sink.clone());

    logger.log(Level::Debug, "physics", "step detail", &[("step", "1")]);
    logger.log(Level::Info, "physics", "step ok", &[("dt", "0.01")]);
    logger.log(Level::Error, "io", "missing file", &[("path", "x.bsn")]);

    let recs = sink.records();
    assert_eq!(recs.len(), 2);
    assert_eq!(recs[0].level, Level::Info);
    assert_eq!(recs[0].fields, vec![("dt".to_string(), "0.01".to_string())]);
    assert_eq!(recs[1].level, Level::Error);
    assert_eq!(recs[1].target, "io");
}

#[test]
fn trace_scope_record_event_take_and_write_file() {
    let _lock = TRACE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    trace::clear();
    trace::set_enabled(false);
    trace::record_event("disabled_event", 1.0, 2.0);
    let out = trace::scope("disabled_scope", || 42);
    assert_eq!(out, 42);
    assert_eq!(trace::event_count(), 0);

    trace::set_enabled(true);
    trace::record_event("manual_ev", 10.0, 5.0);
    let res = trace::scope("scoped_ev", || 7);
    assert_eq!(res, 7);
    trace::set_enabled(false);

    assert_eq!(trace::event_count(), 2);

    let tmp_path = std::env::temp_dir().join(format!(
        "foundation_trace_test_{}.json",
        std::process::id()
    ));
    trace::write_chrome_json_to_file(&tmp_path).unwrap();
    let written = std::fs::read_to_string(&tmp_path).unwrap();
    let _ = std::fs::remove_file(&tmp_path);
    assert!(written.contains("\"name\":\"manual_ev\""));
    assert!(written.contains("\"name\":\"scoped_ev\""));

    let taken = trace::take_events();
    assert_eq!(taken.len(), 2);
    assert_eq!(trace::event_count(), 0);
}

#[test]
fn event_labels_round_trip_as_strict_json() {
    let _lock = TRACE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    trace::clear();
    trace::set_enabled(true);
    let name = "line\n\t\"quoted\" \\ \x08\x0c\r\0\u{1f} Δ";
    trace::record_event(name, 1.25, 0.);
    trace::set_enabled(false);
    let mut out = Vec::new();
    trace::write_chrome_json(&mut out).unwrap();
    let parsed = foundation::json::parse_json_with_options(
        std::str::from_utf8(&out).unwrap(),
        foundation::json::JsonOptions::strict(1024, 4),
    )
    .unwrap();
    let events = parsed.get("traceEvents").unwrap().as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].get("name").unwrap().as_str(), Some(name));
    assert_eq!(events[0].get("ts").unwrap().as_f64(), Some(1.25));
    assert_eq!(events[0].get("dur").unwrap().as_f64(), Some(0.));
    trace::clear();
}

#[test]
fn bad_manual_timing_cannot_replace_a_readable_trace() {
    let _lock = TRACE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let path = std::env::temp_dir().join(format!("prior-{}.trace", std::process::id()));
    std::fs::File::create_new(&path).unwrap();
    trace::clear();
    trace::set_enabled(true);
    trace::record_event("frame", 1., 5.);
    trace::set_enabled(false);
    trace::write_chrome_json_to_file(&path).unwrap();
    let saved = std::fs::read(&path).unwrap();
    for (ts, dur) in [
        (f64::NAN, 1.),
        (0., f64::INFINITY),
        (1., -0.5),
        (f64::MAX, f64::MAX),
    ] {
        trace::clear();
        trace::set_enabled(true);
        trace::record_event("valid prefix", 1., 1.);
        trace::record_event("fault", ts, dur);
        trace::set_enabled(false);
        let mut out = Vec::new();
        assert_eq!(
            trace::write_chrome_json(&mut out).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        assert!(out.is_empty());
        assert_eq!(
            trace::write_chrome_json_to_file(&path).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        assert_eq!(std::fs::read(&path).unwrap(), saved);
    }
    trace::clear();
    std::fs::remove_file(path).unwrap();
}
