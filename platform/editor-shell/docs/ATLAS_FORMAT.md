# Broadsword Box Glyph Atlas Format v1

## Overview

Monospace 8-bit grayscale PGM (`P5`) glyph atlas used by the software painter (`src/atlas.rs`, `src/paint.rs`).

## Header

```text
P5
# atlas v1 cell=8x16 first=32 count=95
128 96
255
<12288 raw grayscale bytes>
```

## Layout

- Magic: `P5` (binary grayscale PGM).
- Required comment line: `# atlas v1 cell=<W>x<H> first=<FIRST> count=<COUNT>`.
- Grid dimensions: `16` columns by `ceil(count / 16)` rows (`16 * 8 = 128` width, `6 * 16 = 96` height for 95 ASCII glyphs `32..=126`).
- Maxval: `255`.
- Pixel `0` is transparent; non-zero values modulate glyph foreground alpha.
