use foundation::log::{Level, Logger, MemorySink};
use foundation::trace;
use std::sync::Arc;

#[test]
fn trace_disabled_records_nothing_and_enabled_exports_chrome_json() {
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
