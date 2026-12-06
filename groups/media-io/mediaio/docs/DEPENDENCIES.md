# Dependencies for `mediaio` (Node 1.9)

All Rust dependencies are pinned to exact versions in `Cargo.toml` and resolved offline via `projects/forge/Cargo.lock`:

| Dependency | Version | License | Purpose |
| --- | --- | --- | --- |
| `png` | `=0.17.16` | `MIT OR Apache-2.0` | Lossless PNG encode/decode (grey, grey-alpha, RGB, RGBA, palette 1/2/4/8-bit, tRNS) |
| `zune-jpeg` | `=0.4.21` | `MIT OR Apache-2.0 OR Zlib` | JPEG baseline/progressive decode (greyscale, 4:4:4, 4:2:0) |
| `jpeg-encoder` | `=0.6.1` | `(MIT OR Apache-2.0) AND IJG` | JPEG encode with selectable quality and 4:4:4 / 4:2:0 chroma sampling |
| `exr` | `=1.74.3` | `BSD-3-Clause` | Pure-Rust OpenEXR scanline/tiled encode & decode (`f16`, `f32`, `u32`, lossless compressions, named layers, data/display windows) |

## Standard-Library Only Modules
- `wav.rs` — RIFF/WAVE PCM (`U8`, `I16`, `I24`, `I32`, `F32`)
- `yuv.rs` — Limited-range BT.709 YUV420p -> RGBA8 conversion
- `play.rs` — Real-time playback pacing & nearest-rank percentile budget evaluator
- `capi.rs` — `extern "C"` panic-caught ABI boundary

## External Video Codec Tooling (H.264 Exception)
- **Program:** `ffmpeg` (`version 9.1`, Gyan.dev full build with `libx264` and multi-threaded `h264` decoder)
- **Discovery:** Resolved dynamically via `BROADSWORD_FFMPEG`, `PATH`, or `%LOCALAPPDATA%\Microsoft\WinGet\Packages\Gyan.FFmpeg*\*\bin\ffmpeg.exe` on Windows (fails with named `H264Error` if missing, never skips).
