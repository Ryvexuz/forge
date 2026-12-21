# Node 2.5 — Real-time renderer

**Status: in progress.**

This crate now lives in the consolidated Forge workspace at `domains/render/render` (package `render`, Rust edition `2024`, workspace `rust-version = "1.89"`, toolchain pinned to `1.100.0` in `rust-toolchain.toml`). Do not mark this node done from the checks below. The done-when line is still: Khronos glTF sample models match the reference renders. They do not.

## Related rendering crates in `domains/render/`

`domains/render/render` currently has **no dependents in the workspace**. `host/desktop-studio` instead depends on the other three crates in `domains/render/`:

- `domains/render/path-tracer` (`path_tracer`): physically based BVH + NEE + MIS path tracer, joint edge-aware à-trous denoiser, and Khronos metallic-roughness parity judge.
- `domains/render/studio-render` (`studio-render`): memory-bounded tiled 32K turnaround studio renderer built on `path-tracer` and `scene::character::CharacterBundle`.
- `domains/render/adaptive-render` (`adaptive-render`): `wgpu` compute visibility-buffer renderer for `adaptive-geom` (`ClusterDag` cuts and `VoxelGiGrid`).

## Implemented in this crate

- **Software Lambert path (`Renderer::render`):** 15 golden `.ppm` images in `tests/golden/`.
- **Software PBR & HDR (`Renderer::render_pbr`, `Renderer::render_pbr_hdr`):** `render_pbr_hdr` is opt-in and keeps linear radiance before exposure (including values above 1). `AntiAlias::Ssaa2` is refused on the HDR path. With zero jitter and Khronos PBR Neutral, the 8-bit output matches `render_pbr`.
- **Tone mapping (`src/color.rs`):** Khronos PBR Neutral (the curve `render_pbr` uses), per-channel Reinhard, and the Narkowicz 2016 ACES fit (not the Academy reference implementation), applied when resolving the HDR buffer.
- **Bloom (`src/post.rs`):** opt-in on the HDR buffer — Karis luminance threshold and separable Gaussian, added back onto radiance.
- **TAA (`src/taa.rs`):** opt-in Halton sub-pixel jitter, camera reprojection, 3×3 RGB clamp, and history blend. There are no per-object motion vectors, and uncovered pixels are not filled from history.
- **Hardware-accelerated `wgpu` PBR (`src/gpu_pbr.rs`, `shaders/pbr.wgsl`):** `GpuPbrRenderer` runs metallic-roughness PBR via `platform/gpu`'s `GpuContext`, with integration tests in `tests/gpu_pbr.rs`.
- **True PBR alpha blending (`Coverage::Blend`):** implemented on the CPU renderer (`render_pbr`, `render_pbr_hdr`), the `wgpu` renderer (`GpuPbrRenderer` using `Rgba16Float` blend targets), and glTF loading via opt-in `load_gltf_with_blending` (`load_gltf` keeps mapping glTF `BLEND` to `Coverage::BlendAsOpaque`). Tested in `tests/blend.rs`.
- **Cross-platform viewer window (`src/window.rs`):** gated on `#[cfg(any(windows, target_os = "linux"))]`, backed by `window_input::desktop::DesktopWindow` (Win32 on Windows; SDL3 on Linux with `Placement::Minimised` hidden windows, while `Placement::OffScreen` is Windows-only).
- **Geometry & sampling helpers:** `src/frustum.rs` (Gribb-Hartmann frustum extraction and culling), `src/morton_tile.rs` (2D/3D Morton Z-order codes and deterministic screen tile binner), `src/halton_sequence.rs` (Van der Corput / Halton sequences and TAA jitter), and `src/ray_aabb.rs` (closed-box ray/segment vs. AABB slab intersection).
- **Two Khronos CC-BY-4.0 fixtures** (copyright, commit, URL, and sha256 in `tests/fixtures/khronos/*/SOURCE.md`):
  - **Box** (Cesium, 2017): loaded, factors checked, and rendered at 128×128 (`tests/khronos.rs`). Historical Linux CPU check recorded diff vs. the bundled sample-viewer screenshot as exact mean `107.56060791015625`, p99 `170`, max `170` (8-bit steps), with more than 200 red-dominant pixels. It is not a match to the viewer.
  - **MetalRoughSpheres** (Analytical Graphics, 2017): loaded (5 primitives, 501,776 triangles); roughness runs left to right and metalness runs bottom to top. The test verifies texture layout and shading response at sampled UVs rather than rasterizing all 501,776 triangles, and the sample-viewer screenshot uses a captured HDR environment this renderer does not have.

*Historical note:* the original CPU-only verification recorded on the standalone `render-master` branch used Linux, CPU, Rust 1.83, and `cargo test --offline` with no GPU and no window opened. The sky/environment in `src/ibl.rs` remains procedural rather than a captured HDR.

## Still open

- A match to Khronos sample-viewer reference renders, at the same camera and environment, within a measured tolerance. That is the done-when line. It is not met.
- A captured HDR environment. The sky is procedural.
- Hardware GPU parity/validation across real adapters (the `wgpu` backend exists in `src/gpu_pbr.rs`, but runs may fall back to software adapters depending on the host environment).
- Motion vectors, so a moving mesh ghosts until the clamp rejects the history.
- Normal maps, clearcoat, transmission, cascaded shadows.
- Wiring this crate into a host consumer (`domains/render/render` currently has no workspace dependents; under ADR 0005, cross-domain calls from `domains/physics/crash-sim` are forbidden, so only `host/*` can connect them).
