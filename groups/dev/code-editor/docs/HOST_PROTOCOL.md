# Host Protocol Specification (`HOST_PROTOCOL_VERSION = 1`)

This document defines the data-only host contract between `code-editor` and an external presentation/windowing host (Nodes 1.4/1.5). No cross-crate or in-process UI dependency is assumed.

## Versioning

- `HOST_PROTOCOL_VERSION: u32 = 1`
- Every message carries `protocol_version: u32`. Hosts or editors encountering an unknown version must reject the message with `EditorError::ProtocolError` rather than silently coercing fields.
- Maximum serialized frame size is bounded by `EditorConfig::host_frame_bytes` (default `4_194_304` bytes).

## Coordinate & Encoding Rules

- All text exchanged over the host protocol is valid UTF-8.
- Document edits use UTF-8 byte offsets relative to the `document_revision` specified in the event.
- Viewport snapshots deliver pre-sliced line slices (`max_bytes_per_line`) so a 100 MB single-line file never crosses the host boundary in one frame.

## Message Types

1. **`ViewportRequest`**:
   - `protocol_version: u32`
   - `document_revision: u64`
   - `start_line: usize`
   - `line_count: usize`
   - `max_bytes_per_line: usize`
   - `include_highlights: bool`

2. **`ViewportLine`**:
   - `line_index: usize`
   - `byte_offset: usize`
   - `text: String`
   - `truncated: bool`

3. **`ViewportSnapshot`**:
   - `protocol_version: u32`
   - `document_revision: u64`
   - `total_lines: usize`
   - `lines: Vec<ViewportLine>`
   - `spans: Vec<HighlightSpan>` (relative to buffer byte offsets intersecting the returned lines)

4. **`HostEditEvent`**:
   - `protocol_version: u32`
   - `seq_id: u64`
   - `expected_revision: u64`
   - `submitted_at_us: u64`
   - `ops: Vec<EditOp>` (UTF-8 byte ranges in pre-edit document)

5. **`FrameAck`**:
   - `protocol_version: u32`
   - `seq_id: u64`
   - `document_revision: u64`
   - `presented_at_us: u64`

## Validation Invariants

- A `HostEditEvent` whose `expected_revision` differs from the current `Document::revision` is rejected as stale.
- A `FrameAck` with `presented_at_us < submitted_at_us` or mismatched `seq_id` is rejected as invalid telemetry.
- Frame serialization and parsing must reject oversized frames (`> host_frame_bytes`) and invalid UTF-8.
