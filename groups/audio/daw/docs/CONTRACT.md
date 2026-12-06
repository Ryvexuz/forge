# Node 3.18 — DAW Features Contract

1. Strict `std`-only crate under `projects/forge/groups/audio/daw` (ADR 0004 compliant).
2. Inventory parameters (`daw318_*`) validated strictly (`sample_rate`, `ticks_per_beat`, track/bus limits, `automation_tol`).
3. Multitrack recording arm & punch-in writes incoming audio strictly within `[punch_in, punch_out)` without modifying samples outside the punch window.
4. MIDI clip editing provides deterministic quantization and semitone transpose, rendering sample-exact polyphonic audio.
5. Sample-accurate automation lanes evaluate within `1e-6` of independent scalar reference.
6. Bus routing enforces DAG acyclicity fail-closed, supports pre/post-fader sends and mute/solo, limits peaks within `limiter_ceiling`, and round-trips through 16-bit PCM WAV encode/decode cleanly.
