# Node 3.18 — DAW Features Contract

1. The crate in `domains/audio/daw` uses the shared timeline, media and reflection libraries and the sibling audio DSP host.
2. Inventory parameters (`daw318_*`) validated strictly (`sample_rate`, `ticks_per_beat`, track/bus limits, `automation_tol`).
3. Multitrack recording arm & punch-in writes incoming audio strictly within `[punch_in, punch_out)` without modifying samples outside the punch window.
4. MIDI clip editing provides deterministic quantization and semitone transpose, rendering sample-exact polyphonic audio.
5. Sample-accurate automation lanes evaluate within `1e-6` of independent scalar reference.
6. Bus routing enforces DAG acyclicity fail-closed, supports pre/post-fader sends and mute/solo, limits peaks within `limiter_ceiling`, and round-trips through 16-bit PCM WAV encode/decode cleanly.

## Embedded multitrack projects

`project::Project` stores one full stereo take per track. Supply a duration using `timeline::time::Time`, then `record` paired signed 16-bit frames from the caller or `import` a stereo PCM16 WAV. The project rate is 48 kHz. All times must be whole samples on the shared clock. Capture uses an armed `DawSession` track. Device selection and live recording belong to the calling application.

`place` changes the timeline start, source offset and visible length without discarding either handle. `punch` replaces only a visible interval at the given timeline position. Invalid edits leave the project unchanged. Limits are 16 tracks and 30 seconds with a maximum of eight million stereo frames each for combined sources and duration times track count.

Use `set_strip` to set pan, mute, a dry fader and a pre-fader delay send. Both lanes use global ticks, linear interpolation and held endpoints. The defaults are unity dry gain and no send. The send samples its level at the original playhead before the delay. It returns after the requested number of samples and repeats with feedback up to 0.85. Muting silences the dry and return paths. The bus pan law gives unity at the center. Gains and sends are linear values from zero through four.

One track can use a stateful stereo CLAP insert before its fader and send. `attach` takes an explicitly supplied trusted instance and snapshots its state. Supply events ordered by global tick and parameter ID inside the visible clip. Up to 256 automation points per lane and 256 CLAP events are accepted. The insert processes 256-frame blocks and the exact final partial block. Events apply at their sample offsets. No plugin tail beyond the visible take is generated. A fresh matching plugin is required for each bounce. Invalid state, missing or incompatible plugins, bad parameters and processing failures return errors.

`save` returns the versioned BSDAW1LE document with reflection metadata, at most 64 KiB of opaque insert state, embedded stereo frames and a SHA-256 corruption check. `load` reads bytes only. It never opens a native binary or follows a saved path. Checksum verification cannot establish trust in an unknown plugin or its opaque data. The caller must approve both before rendering.

`bounce` returns equal-duration WAV stems in insertion order after strip processing and before master gain, mute and limiting. A stem above full scale fails the bounce. The master sums the unquantized stems, applies the master settings, and uses the DAW limiter with a ceiling of 0.98. Project PCM conversion divides by 32768 on input and rounds to the nearest signed code on output, with saturation at +32767. This preserves the negative endpoint. The existing standalone `encode_pcm16_wav` helper keeps its older 32767 scale.

## Example

The example uses a local stereo bass WAV of up to 141,600 frames, generates a keyboard take, trims it, punches in a higher note, automates the faders and delay send, and restores the state of the in-tree C gain fixture from `audio-dsp/tests/plugin.rs`. Compile `C_GAIN_SOURCE` against the staged CLAP SDK with one port, two channels and two parameters. Pass this trusted fixture explicitly. Run from the Forge workspace with fresh output directories.

```text
cargo run --offline --locked -j1 -p daw --example multitrack -- bass.wav gain.clap original
cargo run --offline --locked -j1 -p daw --example multitrack -- original/edit.daw gain.clap reopened
```

Each run writes `edit.daw`, `stem-0.wav`, `stem-1.wav` and `master.wav`. The second run needs no source WAV.
