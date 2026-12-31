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
- `denoise.rs` — Feature-guided Joint À-Trous + temporal variance denoiser (`JointATrousDenoiser`) and dynamic `OidnDenoiser` loader
- `clean_net.rs`, `clean_sums.rs` — our own net that cleans noise out of film pictures, with its weights in `clean_net.bin` (see `path-tracer/docs/CLEANING.md`)
- `upscale.rs` — Lanczos-3, Mitchell-Netravali, and structure-tensor Edge-Directed super-resolution
- `tiled.rs` — Out-of-core adaptive tiled streaming PNG & binary raw slab engine with feather-blended halos and checkpoint resume
- `enhance.rs` — Unified `EnhancementEngine` with `FidelityMode::FaithfulReconstruction` hallucination guard and `NeuralUpscalerBackend` trait
- `visual_eval.rs` — Full-reference `rmse`, `psnr_db`, `ssim`, `ms_ssim`, `gradient_similarity`, CIEDE2000, silhouette IoU/Dice, comparison sheet & 1:1 crop PNG generator

## Optional Dynamic Native Backends (Researched & Verified, Zero GPL)
- **Intel Open Image Denoise (`RenderKit/oidn` v2.5.1, Apache-2.0):**
  - Asset: `oidn-2.5.1.x64.windows.zip` (`56,619,412` B / `54.00 MB` compressed; `83,107,719` B / `79.26 MB` extracted, 34 files)
  - SHA-256: `F11F91BC072A5E3A564515724CB72AB8FCFBC445C84A84C197FF9B16CC01396F`
  - Weights: embedded in `OpenImageDenoise_core.dll` (`50.6 MB`); supports CPU (`OpenImageDenoise_device_cpu.dll` + `tbb12.dll`) and CUDA (`OpenImageDenoise_device_cuda.dll`)
  - Third-party notices: Apache-2.0, BSD-3-Clause, MIT, BSL-1.0 (zero GPL linking)
  - Dynamic resolution: `BROADSWORD_OIDN_DIR` or `native_oidn_dir` via `foundation::dynlib::DynLib`
- **ONNX Runtime + Real-ESRGAN (Generative Enhancement Design, Gated Behind `FidelityMode::GenerativeEnhancement`):**
  - Runtime: `microsoft/onnxruntime` `v1.32.0` (`MIT`), `onnxruntime-win-x64-1.32.0.zip` (`96,945,131` B / `92.45 MB`), C-ABI `OrtGetApiBase()` via `foundation::dynlib::DynLib`
  - Model: `RealESRGAN_x4plus.onnx` (`BSD-3-Clause`), NCHW `[1, 3, H, W]` FP32 tile inference with `16px` overlap halo

## External Video Codec Tooling (H.264 Exception)
- **Program:** `ffmpeg` (`version 9.1`, Gyan.dev full build with `libx264` and multi-threaded `h264` decoder)
- **Discovery:** Resolved dynamically via `BROADSWORD_FFMPEG`, `PATH`, or `%LOCALAPPDATA%\Microsoft\WinGet\Packages\Gyan.FFmpeg*\*\bin\ffmpeg.exe` on Windows (fails with named `H264Error` if missing, never skips).
