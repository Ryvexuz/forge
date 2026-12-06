# audio-dsp

Headless, `std`-only audio DSP engine and Windows CLAP-ABI plugin host (Node 2.7).

## Scope

- **Data & Processing**: Interleaved `Block` (`f32` samples), `XorShift64` deterministic test signal generator, `Track` & `TrackMixer`, sample-accurate `AutomationCurve` & `GainAutomation`, `GainEffect`, `DelayEffect`, RBJ `BiquadEffect`, cycle-rejecting `MixerGraph` & zero-allocation `GraphRunner`, exact `u128` MIDI tick-to-sample scheduling, text `Session` format (`format=1`), and `NullSink`.
- **CLAP Host (`#[cfg(windows)]`)**: Hand-declared `#[repr(C)]` CLAP ABI bindings using `LoadLibraryW` / `GetProcAddress` / `FreeLibrary` in `src/plugin.rs` with thread-safe per-module refcounting.
- **Examples**:
  - `test_gain`: `cdylib` CLAP gain plugin (`0.5` gain, `audio-dsp-test-gain`).
  - `tracks64`: 64-track / 192-effect real-time offline render benchmark.
  - `load_plugin`: CLAP plugin host runner and verification tool.

## Verification

```powershell
$env:CARGO_TARGET_DIR = "c:\Users\setup\Desktop\Broadsword\build"
cargo clippy --offline -p audio-dsp --all-targets -- -D warnings
cargo test --offline -p audio-dsp
cargo run --offline --release -p audio-dsp --example tracks64 -- --tracks 64 --seconds 60 --budget-ratio 0.5
cargo run --offline --release -p audio-dsp --example load_plugin -- --plugin-name test_gain
```
