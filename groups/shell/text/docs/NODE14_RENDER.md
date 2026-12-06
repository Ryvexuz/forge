# Node 1.4 (`text`) — Deterministic CPU Rasterization & Render Contract

## Rasterizer (`src/raster.rs`)
- Pure std-only deterministic integer/fixed-point (`256` subpixel units) analytic scanline non-zero winding coverage rasterizer.
- Zero dependency on `font.rs` or any external graphics crate; takes plain `RasterCmd` lists (`MoveTo`, `LineTo`, `QuadTo`, `CubicTo`, `Close`).
- Exact 0-tolerance reproducibility across runs (`--max-diff 0 --max-bad-frac 0`).

## `textcheck render` Output Contract
- Command:
  `textcheck render --case <ligature|mixed|rich> --golden <file> --max-diff <0-255> --max-bad-frac <fraction> --dump <folder> [--inject-fault <no-liga|no-bidi>]`
- Writes `ligature.ppm`, `mixed.ppm`, and `rich.ppm` (binary P6 PPM) into `<folder>` (anchored under Broadsword root `scratch/`).
- Output line:
  `render case=<case> w=<w> h=<h> bad_pixels=<n> max_diff=<d> result=<PASS|FAIL>`
