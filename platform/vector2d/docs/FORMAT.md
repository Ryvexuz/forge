# Vector2D Display List Format (`schema=1`)

Versioned line-oriented text format used by `vector2d::scene` (`parse_scene`, `write_scene`) and `v2d_render`.

## Header & Records

1. First non-empty line must be `schema=1`. Any other schema version is rejected.
2. `canvas,<width>,<height>,<r>,<g>,<b>,<a>`
   - Background clear color in straight `[0.0, 1.0]` RGBA.
3. `grad,<id>,<kind>,<spread>,<x1>,<y1>,<x2>,<y2>,<r>,<fx>,<fy>,<m0>,<m1>,<m2>,<m3>,<m4>,<m5>,<stops>`
   - `<kind>`: `linear` or `radial`
   - `<spread>`: `pad`, `reflect`, or `repeat`
   - `<stops>`: `;`-separated `offset:r:g:b:a` tuples in non-decreasing `[0.0, 1.0]` order
4. `clip,<id>,<fill-rule>,<parent_clip>,<m0>,<m1>,<m2>,<m3>,<m4>,<m5>,<commands>`
   - `<fill-rule>`: `nonzero` or `evenodd`
   - `<parent_clip>`: `none` or a previously declared clip `<id>`
5. `fill,<id>,<paint>,<fill-rule>,<opacity>,<clip>,<m0>,<m1>,<m2>,<m3>,<m4>,<m5>,<commands>`
   - `<paint>`: `solid:r:g:b:a` or `grad:<id>`
6. `stroke,<id>,<paint>,<width>,<cap>,<join>,<miter>,<opacity>,<clip>,<m0>,<m1>,<m2>,<m3>,<m4>,<m5>,<commands>`
   - `<cap>`: `butt`, `square`, `round`
   - `<join>`: `miter`, `bevel`, `round`

## Validation Rules

- Numbers are formatted with fixed 4 decimal places (`-0.0000` normalized to `0.0000`).
- Rejects empty input, unknown schema versions, wrong field counts, `NaN`/`inf`, `\r` inside fields, and `\` in names.
