# Evidence & Measurement Schema (`audio_device_record v1`)

Every run record serialized by `audio-device` uses strict line-oriented key-value format:

- Header line: `audio_device_record v1`
- Required scalar fields: `run_id`, `profile_id`, `source_revision`, `dirty`, `backend`, `driver`, `device`, `sample_rate`, `channels`, `buffer_frames`, `round_trip_limit_ns`, `required_soak_seconds`, `allowed_dropouts`
- Required measurement & coverage fields: `calibrated`, `telemetry_complete`, `quiet_board`, `measured_duration_ns`, `expected_frames`, `observed_frames`, `probe_count`, `min_delay_ns`, `median_delay_ns`, `max_delay_ns`, `max_uncertainty_ns`, `max_upper_bound_ns`, `xruns`, `ring_underflows`, `ring_overflows`, `probe_faults`, `timestamp_gaps`, `device_resets`, `affected_events`
- Footer line: `END audio_device_record v1`

Duplicate keys, missing fields, quoted lookalike markers, truncated footers, uncalibrated flags, incomplete telemetry, or non-finite values fail schema validation before any verdict is computed.

## Linux playback diagnostics

Select `Request::Playback` via `Playback::open` for ordinary output on the
default device. The profile supplies interleaved f32 format, rate, channels
and ring sizing. SDL negotiates the hardware format independently. Game audio
uses the PCM16 adapter. Playback opens no input and makes no use of the
profile's measurement endpoints. `Request::Configured` still requires a
qualified loopback route, including for the latency and soak commands.

Set `FORGE_SDL3_DIR` to the absolute directory containing the SDK's
`libSDL3.so.0`. Leave `SDL3_DYNAMIC_API` and `SDL_DYNAMIC_API` unset.
`cargo test -p audio-device` uses SDL's disk and dummy drivers on Linux.
To play a quiet half-second tone explicitly, run
`SDL_AUDIO_DRIVER=pipewire cargo run -p audio-device --example playback -- --play`.

`PlaybackEvidence` counts frames copied to SDL and measures callback times
from the resume call. Transport continuity covers the application ring and
frame counts. Device buffer duration is calculated from SDL's reported frame
count and rate. Neither this estimate nor the callback times measure acoustic
latency. Playback produces no `audio_device_record v1` or soak verdict.
