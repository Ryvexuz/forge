# vector2d (Node 1.3 — 2D Vector Renderer, CPU Reference)

Pure-std 2D vector graphics renderer and SVG subset conformance harness inside `projects/forge/groups/shell/vector2d`.

## Architecture

1. **Data (`geom`, `path`, `scene`, `image`)**: points, polylines, 3x2 affine matrices, path commands, `schema=1` display list format (`docs/FORMAT.md`), premultiplied RGBA8 images, and analytic coverage masks.
2. **Algorithms (`flatten`, `raster`, `stroke`, `paint`, `clip`, `render`)**: adaptive Bezier/arc flattening, exact signed-area scanline coverage rasterization (`nonzero` and `evenodd`), CCW outline stroking (`butt`/`square`/`round` caps, `miter`/`bevel`/`round` joins), SVG 1.1 linear/radial gradients, clip masking, and premultiplied source-over compositing.
3. **Surfaces (`ffi`, `svg`, `png`, `examples/svgcheck.rs`)**: C ABI `v2d_render` (`include/vector2d.h`), strict SVG 1.1 subset parser (`docs/SVG_SUBSET.md`), pure-std PNG decoder (`decode_png`), and 40-case conformance runner (`svgcheck`).

## Build & Test

- `cargo clippy --manifest-path projects/forge/Cargo.toml --offline --locked -p vector2d --all-targets -- -D warnings`
- `cargo test --manifest-path projects/forge/Cargo.toml --offline --locked -p vector2d`
- `.\build\bin\broadsword.exe test forge`
