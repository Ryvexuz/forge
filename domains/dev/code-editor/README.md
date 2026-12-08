# `code-editor` (Node 2.10)

Pure-Rust, `std`-only code editor core implementing:

- **B-tree Rope Text Buffer (`buffer`)**: O(log N) indexing over UTF-8 bytes, Unicode scalar values, lines, and UTF-16 code units; O(N) bulk build with ASCII fast path; lossless BOM and LF/CRLF preservation; atomic temp-file + rename saves.
- **Multi-Cursor Atomic Transactions & Undo (`edit`)**: Deterministic selection normalization/merging, pre-validated non-overlapping `EditOp` application, single-gesture undo/redo, and monotonic document revisions.
- **Incremental Chunked Rust Highlighter (`highlight`)**: Token-safe ~4 KB chunks storing only `(byte_len, entry_state, exit_state)` boundary metadata and lazily lexing visible ranges so 100 MB files open fast with minimal memory.
- **Strict JSON & LSP Wire/Session Client (`json`, `lsp`, `session`)**: Depth/size/duplicate-key bounded JSON, incremental `Content-Length` framing, UTF-8/UTF-16 coordinate mapping, request correlation, cancellation, and stale-version rejection.
- **OS Process-Tree Supervisor (`supervisor`)**: Win32 Job Object containment (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) with bounded stdout/stderr readers and deterministic teardown before thread joins.
- **Measurement Judge & Host Contract (`measurement`, `view`)**: Nearest-rank p99 + max-stall + peak-memory budget verification and versioned data-only host protocol (`docs/HOST_PROTOCOL.md`).

## Verification

```powershell
$env:CARGO_TARGET_DIR = "c:\Users\setup\Desktop\Broadsword\build"
cargo clippy --offline -p code-editor --all-targets -- -D warnings
cargo test --offline -p code-editor
cargo run --offline --release -p code-editor --example editorcheck -- --case large
```
