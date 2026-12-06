# Node 1.4 (`text`) — Wire Format (`bwtext 1`) & Opaque-Handle C ABI

## Versioned Text Wire Format (`bwtext 1`, `src/wire.rs`)
Grammar:
```text
bwtext 1
layout <width> <height> <line_count>
line <byte_start> <byte_end> <baseline_y> <height> <width> <run_count>
run <font_id> <font_size_px> <r> <g> <b> <a> <ltr|rtl> <script> <glyph_count>
g <glyph_id> <cluster> <x> <y> <advance_x>
```
Rejects unknown versions, truncated records, trailing data, and non-finite floats.

## Opaque-Handle C ABI (`src/ffi.rs`)
- Handle lifecycle: `text_ctx_create`, `text_ctx_destroy` (table-validated opaque `*mut TextContext`; null and double-free handles return `TEXT_ERR_INVALID_HANDLE = -2` without dereferencing freed memory or panicking across FFI).
- Input/setup: `text_ctx_load_font`, `text_ctx_set_text`, `text_ctx_clear_spans`, `text_ctx_add_span`.
- Layout & readback: `text_ctx_layout`, `text_ctx_run_count`, `text_ctx_run_info`, `text_ctx_run_glyphs`, `text_ctx_serialize_wire`, `text_wire_roundtrip`.

## `textcheck abi` Output Contract
- Output line:
  `abi version=1 glyph_runs=<r> glyphs=<g> serialized_bytes=<b> roundtrip=identical null_handle=rejected`
