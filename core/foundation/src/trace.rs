//! Scoped span tracing with Chrome Trace Event JSON export.

use std::cell::RefCell;
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static ENABLED: AtomicBool = AtomicBool::new(false);
static NEXT_TID: AtomicU64 = AtomicU64::new(1);

fn origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

fn global_events() -> &'static Mutex<Vec<TraceEvent>> {
    static EVENTS: OnceLock<Mutex<Vec<TraceEvent>>> = OnceLock::new();
    EVENTS.get_or_init(|| Mutex::new(Vec::new()))
}

#[derive(Debug, Clone)]
pub struct TraceEvent {
    pub name: &'static str,
    pub tid: u64,
    pub start_us: f64,
    pub dur_us: f64,
}

struct ThreadBuf(Vec<TraceEvent>);

impl Drop for ThreadBuf {
    fn drop(&mut self) {
        if !self.0.is_empty() {
            let mut g = global_events().lock().expect("trace mutex poisoned");
            g.append(&mut self.0);
        }
    }
}

thread_local! {
    static THREAD_ID: u64 = NEXT_TID.fetch_add(1, Ordering::Relaxed);
    static THREAD_BUF: RefCell<ThreadBuf> = const { RefCell::new(ThreadBuf(Vec::new())) };
}

#[inline]
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub fn set_enabled(enabled: bool) {
    if enabled {
        let _ = origin();
    }
    ENABLED.store(enabled, Ordering::Relaxed);
}

pub struct SpanGuard {
    name: &'static str,
    start: Option<Instant>,
}

#[inline]
pub fn span(name: &'static str) -> SpanGuard {
    if !ENABLED.load(Ordering::Relaxed) {
        return SpanGuard { name, start: None };
    }
    SpanGuard {
        name,
        start: Some(Instant::now()),
    }
}

/// Execute `f` inside a scoped trace span.
#[inline]
pub fn scope<R>(name: &'static str, f: impl FnOnce() -> R) -> R {
    let _guard = span(name);
    f()
}

/// Record a pre-measured trace event (no-op when tracing is disabled).
#[inline]
pub fn record_event(name: &'static str, start_us: f64, dur_us: f64) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let tid = THREAD_ID.with(|id| *id);
    THREAD_BUF.with(|buf| {
        buf.borrow_mut().0.push(TraceEvent {
            name,
            tid,
            start_us,
            dur_us,
        });
    });
}

impl Drop for SpanGuard {
    #[inline]
    fn drop(&mut self) {
        let Some(start) = self.start else {
            return;
        };
        let end = Instant::now();
        let origin_t = origin();
        let start_us = start.duration_since(origin_t).as_secs_f64() * 1e6;
        let dur_us = end.duration_since(start).as_secs_f64() * 1e6;
        let tid = THREAD_ID.with(|id| *id);
        THREAD_BUF.with(|buf| {
            buf.borrow_mut().0.push(TraceEvent {
                name: self.name,
                tid,
                start_us,
                dur_us,
            });
        });
    }
}

pub fn flush_thread() {
    THREAD_BUF.with(|buf| {
        let mut local = buf.borrow_mut();
        if !local.0.is_empty() {
            let mut g = global_events().lock().expect("trace mutex poisoned");
            g.append(&mut local.0);
        }
    });
}

pub fn clear() {
    THREAD_BUF.with(|buf| buf.borrow_mut().0.clear());
    global_events().lock().expect("trace mutex poisoned").clear();
}

pub fn snapshot_events() -> Vec<TraceEvent> {
    flush_thread();
    global_events().lock().expect("trace mutex poisoned").clone()
}

/// Flush the current thread and drain all recorded events.
pub fn take_events() -> Vec<TraceEvent> {
    flush_thread();
    let mut g = global_events().lock().expect("trace mutex poisoned");
    std::mem::take(&mut *g)
}

/// Return the number of recorded events (after flushing the current thread).
pub fn event_count() -> usize {
    flush_thread();
    global_events().lock().expect("trace mutex poisoned").len()
}

// Validate the complete snapshot before opening a file or writing any prefix.
// A manually reported event need not have come from an Instant.
fn export_events() -> io::Result<Vec<TraceEvent>> {
    let events = snapshot_events();
    if events
        .iter()
        .any(|ev| ev.dur_us < 0. || !(ev.start_us + ev.dur_us).is_finite())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "trace event needs finite timestamps and a nonnegative duration",
        ));
    }
    Ok(events)
}

pub fn write_chrome_json(writer: &mut dyn Write) -> io::Result<()> {
    write_events(writer, &export_events()?)
}

fn write_events(writer: &mut dyn Write, events: &[TraceEvent]) -> io::Result<()> {
    writeln!(writer, "{{\"traceEvents\":[")?;
    let mut name = String::new();
    for (idx, ev) in events.iter().enumerate() {
        let comma = if idx + 1 < events.len() { "," } else { "" };
        name.clear();
        crate::json::write_escaped_str(ev.name, &mut name);
        writeln!(
            writer,
            "  {{\"name\":{name},\"cat\":\"foundation\",\"ph\":\"X\",\"pid\":1,\"tid\":{},\"ts\":{:.3},\"dur\":{:.3}}}{}",
            ev.tid, ev.start_us, ev.dur_us, comma
        )?;
    }
    writeln!(writer, "]}}")
}

/// Write recorded trace events as Chrome Trace Event JSON to `path`.
pub fn write_chrome_json_to_file(path: &Path) -> io::Result<()> {
    let events = export_events()?;
    let file = File::create(path)?;
    let mut writer = BufWriter::new(file);
    write_events(&mut writer, &events)?;
    writer.flush()
}
