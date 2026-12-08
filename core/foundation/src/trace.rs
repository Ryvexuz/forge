//! Scoped span tracing with Chrome Trace Event JSON export.

use std::cell::RefCell;
use std::io::{self, Write};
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

pub fn write_chrome_json(writer: &mut dyn Write) -> io::Result<()> {
    let events = snapshot_events();
    writeln!(writer, "{{\"traceEvents\":[")?;
    for (idx, ev) in events.iter().enumerate() {
        let comma = if idx + 1 < events.len() { "," } else { "" };
        write!(writer, "  {{\"name\":\"")?;
        for ch in ev.name.chars() {
            match ch {
                '"' => writer.write_all(b"\\\"")?,
                '\\' => writer.write_all(b"\\\\")?,
                _ => write!(writer, "{ch}")?,
            }
        }
        writeln!(
            writer,
            "\",\"cat\":\"foundation\",\"ph\":\"X\",\"pid\":1,\"tid\":{},\"ts\":{:.3},\"dur\":{:.3}}}{}",
            ev.tid, ev.start_us, ev.dur_us, comma
        )?;
    }
    writeln!(writer, "]}}")
}
