# Node 2.5 — Real-time renderer

**Status: in progress.**

This file is the record on the render crate (`render-master` and branches cut from it). The Broadsword monorepo table, on `main`, is a different history and is not updated by a pull request into `render-master`. Do not mark this node done from the checks below. The done-when line is still: Khronos glTF sample models match the reference renders. They do not.

## Verified here (Linux, CPU, Rust 1.83, `cargo test --offline`)

No GPU was used. No window was opened. The environment is still the procedural sky, not a captured HDR.

- `Renderer::render` is the Lambert path. Its 15 golden images are unchanged.
- `Renderer::render_pbr_hdr` is opt-in. It keeps linear radiance before exposure, including values above 1. `AntiAlias::Ssaa2` is refused on this path. With zero jitter and Khronos PBR Neutral, the 8-bit picture matches `render_pbr`.
- Tone maps, applied only when resolving that HDR buffer: Khronos PBR Neutral (the curve `render_pbr` already used), per-channel Reinhard, and the Narkowicz 2016 ACES fit. The ACES fit is not the Academy reference implementation.
- Bloom is opt-in on that HDR buffer: a Karis luminance threshold and a separable Gaussian, added back onto the radiance.
- TAA is opt-in: Halton sub-pixel jitter, camera reprojection, a 3×3 RGB clamp, and a history blend. There are no per-object motion vectors. An uncovered pixel is not filled from history.
- Two Khronos sample assets whose license allows redistribution (CC-BY-4.0; copyright, commit, URL and sha256 in `tests/fixtures/khronos/`):
  - **Box** (Cesium, 2017) is loaded, its factors checked, and rendered at 128×128. The test asserts that difference against the bundled sample-viewer screenshot is exactly mean 107.56060791015625, 99th percentile 170 and max 170 (8-bit steps), and that more than 200 pixels are redder than their other channels. Those three figures are this picture. A flat red frame and a 30×30 hole both fail them. It is not a match to the viewer.
  - **MetalRoughSpheres** (Analytical Graphics, 2017) is loaded. Its roughness runs left to right and its metalness runs bottom to top, and shading of those texels follows that. The mesh is 501,776 triangles. This CPU run does not draw all of them, and the sample-viewer screenshot was lit by a captured HDR this renderer does not have.

## Still open

- A match to Khronos sample-viewer reference renders, at the same camera and environment, within a measured tolerance. That is the done-when line. It is not met.
- A captured HDR environment. The sky is procedural.
- A GPU backend, and any check that needs one.
- The Win32 viewer was not run for these paths (this machine is Linux). Nothing here claims a window, a present, or a captured HDR framebuffer.
- Motion vectors, so a moving mesh ghosts until the clamp rejects the history.
- Normal maps, clearcoat, transmission, alpha blending, cascaded shadows.
- The crash-sim viewport still does not call this crate.
