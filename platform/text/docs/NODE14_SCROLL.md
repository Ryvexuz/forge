# Node 1.4 (`text`) — 1M-Line Document Index & Virtualized Scroll Contract

## Document & Viewport (`src/doc.rs`, `src/viewport.rs`)
- `Document` stores contiguous UTF-8 bytes and flat `line_starts`/`line_ends` offset vectors built in one linear pass (~68 MB total for 1,000,000 ~60-byte lines).
- `Viewport` shapes and rasterizes ONLY the visible window (`window_lines`), backed by a bounded FIFO/LRU line layout cache (`cache_capacity = max(window_lines * 2, 128)`) and bounded `GlyphCache` (`2048` entries).

## `textcheck scroll` Output Contract & Thresholds
- Command:
  `textcheck scroll --lines <n> --frames <n> --window <n> --seed <n> --max-p99-ms <x> --max-frame-ms <x> --max-heap-mb <n> [--inject-fault <skip-line>]`
- Default acceptance thresholds: `max_p99_ms = 16.7` (60 fps frame budget), `max_frame_ms = 33.4` (2-frame ceiling), `max_heap_mb = 1024`, `shaped_max <= window + 60`, `verify_mismatches = 0`.
- Output line:
  `scroll lines=<n> frames=<n> window=<n> open_ms=<a> p50_ms=<b> p99_ms=<c> max_ms=<d> peak_heap_mb=<e> shaped_max=<f> verify_mismatches=<v> result=<PASS|FAIL>`
