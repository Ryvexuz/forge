# audio-dsp

Headless audio DSP engine and Windows CLAP-ABI plugin host (Node 2.7).

## Scope

- **Data & Processing**: Interleaved `Block` (`f32` samples), `XorShift64` deterministic test signal generator, `Track` & `TrackMixer`, sample-accurate `AutomationCurve` & `GainAutomation`, `GainEffect`, `DelayEffect`, RBJ `BiquadEffect`, cycle-rejecting `MixerGraph` & zero-allocation `GraphRunner`, exact `u128` MIDI tick-to-sample scheduling, text `Session` format (`format=1`), `NullSink`, and (Linux) the live `DeviceSink` on the default output through `audio-device`'s SDL3 `Playback`.
- **CLAP Host (`#[cfg(windows)]`)**: Hand-declared `#[repr(C)]` CLAP ABI bindings using `LoadLibraryW` / `GetProcAddress` / `FreeLibrary` in `src/plugin.rs` with thread-safe per-module refcounting.
- **Examples**:
  - `test_gain`: `cdylib` CLAP gain plugin (`0.5` gain, `audio-dsp-test-gain`).
  - `tracks64`: 64-track / 192-effect offline render benchmark.
  - `load_plugin`: CLAP plugin host runner and verification tool.

## Offline verification

From the Broadsword root with staged native dependencies and a quiet CPU, run these commands.

```powershell
$env:CARGO_TARGET_DIR = (Resolve-Path build).Path
$env:FORGE_NATIVE_ROOT = (Resolve-Path shared/native).Path
$common = @('--manifest-path', 'projects/forge/Cargo.toml', '--offline', '--locked', '--release', '-p', 'audio-dsp')
cargo test @common
cargo run @common --example tracks64 -- --tracks 64 --seconds 60 --budget-ratio 0.5
cargo run @common --example load_plugin -- --plugin-name test_gain
```

`tracks64` repeats a seeded stereo block per track. Each 512-frame callback at 48 kHz includes input copies, filtering, delay, gain automation, routing and a null sink. Success requires the p99 duration ratio within budget, no missed block deadlines and zero Rust allocation requests during rendering. The counts exclude setup and optional capture I/O. A partial final block is processed in full. Append `--capture scratch/mix.f32le` to write only the requested frames as raw interleaved stereo little-endian floats. The file must be new.

The graph benchmark excludes CLAP. The CLAP host uses separate buffers and may allocate per block. On invalid block dimensions, invalid input event timing, process error, unexpected status or non-finite main output, the caller retains its original audio. Native plugin state may have changed.

## External CLAP check (X03)

Only after approval of the specific plugin and its license, run `cargo run @common --example load_plugin -- --plugin $approvedAbsolutePath` with a trusted Windows stereo effect. Run it as a separate process with a timeout. It invokes native code in-process and provides no sandbox. Record the plugin identity, exact file hash and version, exit status, output ratio and nonzero sample count. This one-block check requires a non-silent output. A plugin with latency or a gated input may need a separate test. Live devices and the one-hour soak remain separate checks.

## Live device sink (Linux)

`DeviceSink` copies each finished block into the `audio-device` SPSC ring and waits, sleeping, while the ring is full, so rendering runs at device pace. The first half of the ring is queued before the stream starts. Neither `write_block` nor the SDL callback allocates. `xruns()` counts device callbacks that found the ring short. `finish` plays out the queue and returns the `PlaybackEvidence`.

```text
cargo run --offline --locked -p audio-dsp --example tracks64 -- --tracks 64 --seconds 5 --budget-ratio 0.5 --device default
```

In device mode the timed region is the render only. Allocations are counted across the render, the hand-off to the sink and the device callback. The run passes only with the render budget met, zero allocations, zero device underflows and every submitted frame written. `SDL_AUDIO_DRIVER=dummy` or `disk` runs it without a sound card; the tests use those drivers and never play through real speakers. Only `default` is accepted as a device name. Other platforms keep `tracks64: FAIL no device sink`.
