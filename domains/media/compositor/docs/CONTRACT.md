# Node 3.15 — Compositor and color grading

The media compositor operates on linear-light straight RGBA floats. A caller supplying display-encoded footage must decode its transfer function first. `to_rgba8` quantizes linear values directly and performs no display transform. PNG I/O uses `platform/mediaio`.

## Graph evaluation

`CompGraph` supports `Source`, `ChromaKey`, `ColorGrade` and `TransformOver`. The last operation also provides source-over without a shift when both offsets are zero. Invalid numeric settings and malformed image buffers are rejected before replacing a graph operation. Missing references and cycles produce errors at graph traversal. Editing an operation invalidates dependent cached results.

- Alpha is finite linear coverage in [0, 1]. Bilinear sampling interpolates **premultiplied** color and coverage, then returns straight color. The outer half-pixel clamps to the nearest sample, beyond it the foreground is transparent.
- For foreground alpha a and background alpha b, output coverage is a + b(1 − a). The premultiplied result is a times the foreground color plus b(1 − a) times the background color. The output straight color divides this result by output coverage, using zero RGB when coverage is zero. Cached and fused evaluators use the same arithmetic. Earlier versions interpolated keyed-out RGB and omitted background coverage from color.
- Chroma key produces a soft matte and suppresses green spill. Lift, gamma, gain, saturation and exposure operate in linear space. The bundled configuration sets grade tolerance to 1e-5 and matte tolerance to 0.02.

## Tracking

`track_patch_ncc` estimates translation, with no rotation, scale or perspective correction. A region must be in bounds and at least 3 × 3. The nonnegative search radius is at most 128 pixels and the search budget is 64 million region pixels across the full search grid. A textureless template or search with no valid correlation returns `None`. An integer match is retained when the parabolic refinement does not improve its actual normalized correlation. The returned score describes the reported position. A caller should still check confidence. The bundled translated reference uses 0.25 px tolerance.
