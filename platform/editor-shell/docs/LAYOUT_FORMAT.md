# Broadsword Shell Layout Format v1

## Overview

A layout file persists the active mode and every mode's dock tree perspective using LF-only UTF-8 text (`\n`, never `\r\n`).

## Grammar

```text
schema=1
active=<mode_id>
perspective <mode_id>
  <node>
```

Each `<node>` is indented by `2 * depth` spaces (`depth >= 1` inside a `perspective` block, up to `MAX_DEPTH = 32`):

- `split <h|v> <r0> <r1> [... <rn>]`
  - `h` = horizontal split (left-to-right), `v` = vertical split (top-to-bottom).
  - Requires at least 2 ratios and matching child nodes at `depth + 1`.
  - Every ratio is an integer in `1..=65535` representing `ratio / 65536` of the parent extent.
  - All ratios in a split must sum to exactly `65536`.
  - Remainder pixels (`extent - sum(floor(extent * r_i / 65536))`) are assigned to the last child.
- `tabs <active_index>`
  - Contains `>= 1` `panel` child lines at `depth + 1`.
  - `active_index` is a valid zero-based index into those tabs.
- `panel <id> <kind> <state_hex>`
  - `<id>`: positive `u64` integer unique within that perspective's dock tree.
  - `<kind>`: non-empty ASCII/UTF-8 panel kind identifier (e.g. `model.viewport`).
  - `<state_hex>`: either `-` (empty state) or an even-length lowercase hex string encoding opaque panel state bytes.

## Limits & Validation Errors

- Maximum file size: `4 MiB` (`4194304` bytes).
- Maximum tree nesting depth: `32`.
- Rejects:
  - `EmptyInput`: empty or whitespace-only file.
  - `InvalidCarriageReturn`: any `\r` byte anywhere in the file.
  - `UnsupportedSchema`: missing or non-`1` `schema=` header.
  - `InvalidRatio` / `InvalidRatioSum`: non-integer, `<= 0`, `>= 65536`, or sum != `65536`.
  - `InvalidSplitChildren`: split with `< 2` children.
  - `DuplicatePanelId`: duplicate `PanelId` in a perspective.
  - `InvalidHex`: odd-length or non-hex state blob.
  - `UnsafeIdentifier`: any field containing `\`, `:`, or `..`.
  - `MaxDepthExceeded`: nesting depth `> 32`.
  - Failed loads return `Err(LayoutError)` and never modify the caller's existing layout.
