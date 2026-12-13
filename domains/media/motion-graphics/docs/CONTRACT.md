# Node 3.17 — Motion Graphics Contract

1. The crate under `domains/media/motion-graphics` uses the shared core and platform libraries. Its movie example also uses the sibling NLE crate.
2. Inventory parameters (`mograph317_*`) strictly validated.
3. Cubic Bezier easing curves (`x1, y1, x2, y2`) solve parameter `u` cleanly within `curve_tol` (`1e-6`) and reject out-of-range control `x` (`< 0` or `> 1`).
4. Bounded expression parser & evaluator enforces `max_expr_ops`, rejects unknown symbols/syntax/division by zero/non-finite outputs fail-closed, and matches analytical reference within `1e-9`.
5. Hierarchical 2D layer transforms detect cycles cleanly; shape `trim_path` and per-glyph range-selector text animators render deterministically.

## Editable lower third

`title::Title` is a separate, editable card. The original box-glyph animator remains available. The card shapes a heading and caption with the caller's font using `text`, draws their outlines, a moving sun, waves and a progress line with `vector2d`, and evaluates keyed opacity and lift with `timeline`. It renders on the CPU.

- Pass supported printable ASCII with a nonblank heading (up to 32 bytes) and caption (up to 48 bytes). The font is limited to 4 MiB. Its SHA-256 travels with the saved document. Supply the same font on load.
- Enter two to 32 strictly increasing keys in relative timeline ticks, beginning at zero. Each amount is in [0, 1]. The interval starts at `start_tick` and ends just before the last key. The entire title must fit in the first ten minutes. Flat Hermite tangents give a smooth rise and fall. `retime` preserves the relative timing of every key and refuses a result requiring fractional ticks.
- `save` and `load` use the versioned reflection text format. `script` applies up to 64 lines against a candidate. Errors preserve the previous state. The orbit uses elapsed seconds `t` and total seconds `duration`, with a 96-byte expression and 48-operation budget. Its result must lie in [-1, 1] at the keys and on each rendered frame. An invalid intermediate value fails that render.

```text
set title.caption "FIELD NOTES   01"
set title.orbit "cos(2*pi*t/duration)"
get title.heading
```

`frame` returns straight sRGB8 RGBA over transparent black on even canvases from 160×90 through 3840×2160. The card is at most 1024×256. `paint` is a callback for `nle::MovieQueue::render`. It expects limited-range BT.709 4:2:0 with sRGB transfer, composites in linear light and averages chroma across each 2×2 cell. It leaves pixels outside the card untouched. The surrounding movie encoder can still change pixels through lossy compression.

From the Forge workspace with the staged FFmpeg environment, run

```text
cargo run --offline --locked -j1 -p motion-graphics --example title_edit -- FONT.ttf SOURCE.mp4 NEW_DIRECTORY
```

Provide an 84-frame, 640×360, 24 fps H.264 MP4 in the format above. The example edits two shots with a four-frame dissolve, generates stereo audio, saves and reloads two versions of the title, and exports two three-second movies. The first title lasts 40 frames starting at frame 20. The retimed version lasts 60 frames starting at frame 6.
