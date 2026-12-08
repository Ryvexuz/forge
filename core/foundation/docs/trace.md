# Tracing & Structured Logging

- `foundation::trace`: scoped `SpanGuard` (`trace::span(name)`) with a single relaxed atomic load when disabled, per-thread span buffers (auto-flushing on thread exit), and `write_chrome_json` producing Chrome Trace Event JSON (`"ph":"X"`).
- `foundation::log`: structured `Logger` with `Level`, `LogRecord` key-value fields, and thread-safe `LogSink` (`MemorySink`).

Disabled-span release overhead (`examples/trace_overhead.rs`, 10,000,000 iterations):
- `empty=3.99ms`, `disabled_span=9.08ms`, `ratio=2.27x`

Tests: `tests/trace.rs`.
