# Broadsword Panel Protocol v1

Language-neutral byte encoding for communication between the editor shell, built-in panels, and out-of-process C ABI plugins.

## Framing

Every encoded message has a 6-byte header followed by its payload:

| Offset | Size | Field | Description |
|---|---|---|---|
| 0 | 1 | `version` | Protocol version byte (`1`) |
| 1 | 1 | `tag` | Top-level message kind tag |
| 2 | 4 | `payload_len` | `u32` little-endian payload byte count |
| 6 | `payload_len` | `payload` | Message body |

All multi-byte integers are little-endian (`LE`). Strings are `u32 LE` byte length followed by valid UTF-8 bytes. Byte blobs are `u32 LE` length followed by raw bytes.

## Safety Limits

- `PROTOCOL_VERSION = 1`
- `MAX_MESSAGE_BYTES = 1_048_576` (1 MiB)
- `MAX_STRING_BYTES = 65_536` (64 KiB)
- `MAX_DRAW_CMDS = 65_536`
- `MAX_CLIP_DEPTH = 64`
- `MAX_CORE_EDITS = 4_096`

## Top-Level Tags

- `1`: `Input(PanelInputMsg)`
  - `1`: `MouseMove { x: i32, y: i32 }`
  - `2`: `MouseButton { button: u8, down: u8, x: i32, y: i32 }`
  - `3`: `Wheel { delta_x: i32, delta_y: i32, x: i32, y: i32 }`
  - `4`: `Key { code: u32, down: u8, modifiers: u8 }`
  - `5`: `Focus { focused: u8 }`
  - `6`: `Resize { w: i32, h: i32 }`
  - `7`: `RestoreState { bytes }`
- `2`: `Output(PanelOutputMsg)`
  - `1`: `Draw(DrawList)` — `u32` count followed by `DrawCmd` items:
    - `1`: `Rect { x: i32, y: i32, w: i32, h: i32, rgba: u32 }`
    - `2`: `Line { x0: i32, y0: i32, x1: i32, y1: i32, rgba: u32 }`
    - `3`: `Glyphs { x: i32, y: i32, rgba: u32, cells: Vec<u8> }`
    - `4`: `Image { x: i32, y: i32, w: u32, h: u32, rgba_bytes: Vec<u8> }` (`rgba_bytes.len() == w * h * 4`)
    - `5`: `ClipPush { x: i32, y: i32, w: i32, h: i32 }`
    - `6`: `ClipPop`
  - `2`: `State(Vec<u8>)`
  - `3`: `FocusPanel(u64)`
  - `4`: `SelectCoreId(u64)`
  - `5`: `ApplyEdits(Vec<CoreEdit>)` — `u32` count of edits:
    - `1`: `SetProperty { object_id: u64, key: String, value: CoreValue }`
      - `CoreValue` tags: `1=Bool(u8)`, `2=Int(i64)`, `3=Float(f64)`, `4=Text(String)`, `5=Id(u64)`
    - `2`: `SelectObject { object_id: u64 }`
  - `6`: `Error(String)`
- `3`: `Register(Registration)`
  - `mode_id: String`, `mode_name: String`, `group: String`, `panel_kinds: Vec<String>`, `tool_ids: Vec<String>`
- `4`: `HostCall { kind: u8, panel_id: u64, x: i32, y: i32, w: i32, h: i32, payload: Vec<u8> }`
  - `kind`: `1=Describe`, `2=Activate`, `3=Draw`, `4=Input`, `5=SaveState`, `6=RestoreState`

## Named Decode Errors

- `Truncated`: input ended before declared length or header.
- `UnsupportedVersion(u8)`: version byte != `1`.
- `UnknownTag(u8)`: unrecognized message or variant tag.
- `LengthExceedsLimit`: message, string, command count, or image exceeds limit.
- `InvalidUtf8`: string payload is not valid UTF-8.
- `TrailingBytes`: unconsumed bytes remain after decoding.
- `ClipDepthExceeded`: clip push nesting exceeds `64` or pop underflows.
- `InvalidBoolean(u8)`: boolean byte not `0` or `1`.
- `ImageSizeMismatch`: image byte count != `w * h * 4`.
