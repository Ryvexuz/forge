# Node 2.10 Test Fixtures

Original, self-contained fixtures for `code-editor` verification (MIT OR Apache-2.0, project-authored).

- `rust_spans.txt`: Independently reviewed Rust source snippet and exact UTF-8 byte-range capture spans (`start..end CaptureKind`), used by `tests/highlight.rs` (`highlights_match_reviewed_spans_after_edits`).
- Large 100,000,000-byte fixtures (`ordinary-lines` and `single-long-line`) are generated deterministically into per-run scratch directories by `examples/editorcheck/fixtures.rs` using `EditorConfig::seed` (`0x9E3779B97F4A7C15`), verified by SHA-256 digest, and cleaned up after each run.
