# Offline Qualification Fixtures for `audio-device`

- `tests/fixtures/probe_v1.csv` — Deterministic integer MLS/pulse probe sequence at 48,000 Hz (`slot,tx_sample,rx_sample,amplitude_q15`).
- `tests/fixtures/latency_reference_v1.csv` — Independent rational-time latency cases (`case,sample_rate,delay_samples,align_unc_samples,clock_unc_ns,limit_ns,expected_pass`). At `48000 Hz`, `480` samples = exactly `10,000,000 ns` (`== limit`, must fail strict `<`); `479` samples with `0` uncertainty = `9,979,166 ns` (passes); `479` samples straddling with uncertainty `25,000 ns` -> upper bound `10,004,166 ns` (must fail).
- `tests/fixtures/continuity_v1.csv` — Reference frame stream and fault vectors (`case,frame_idx,expected_frames,driver_xruns,ring_underflows,ring_overflows,tx_ns,rx_ns,expected_fault`).
