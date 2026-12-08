# Evidence & Measurement Schema (`audio_device_record v1`)

Every run record serialized by `audio-device` uses strict line-oriented key-value format:

- Header line: `audio_device_record v1`
- Required scalar fields: `run_id`, `profile_id`, `source_revision`, `dirty`, `backend`, `driver`, `device`, `sample_rate`, `channels`, `buffer_frames`, `round_trip_limit_ns`, `required_soak_seconds`, `allowed_dropouts`
- Required measurement & coverage fields: `calibrated`, `telemetry_complete`, `quiet_board`, `measured_duration_ns`, `expected_frames`, `observed_frames`, `probe_count`, `min_delay_ns`, `median_delay_ns`, `max_delay_ns`, `max_uncertainty_ns`, `max_upper_bound_ns`, `xruns`, `ring_underflows`, `ring_overflows`, `probe_faults`, `timestamp_gaps`, `device_resets`, `affected_events`
- Footer line: `END audio_device_record v1`

Duplicate keys, missing fields, quoted lookalike markers, truncated footers, uncalibrated flags, incomplete telemetry, or non-finite values fail schema validation before any verdict is computed.
