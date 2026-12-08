# Node 3.16 — Nonlinear Video Editing Contract

1. Strict `std`-only crate under `projects/forge/groups/media/nle` (ADR 0004 compliant).
2. Inventory parameters (`nle316_*`) strictly validated (`ticks_per_sec` divisible by `fps`, positive bounds).
3. Exact integer-tick (`60000 Hz`) multitrack timeline rejects overlapping/zero-length clips fail-closed without mutating timeline or undo history.
4. Supports transactional `ripple_trim`, `roll_edit`, and `razor_split` with exact lossless `undo`/`redo`.
5. `Proxy720p` and `Full4K` playback/preview resolve identical exact source ticks and source frame indices for any timeline tick.
6. Deterministic 10-minute (`600s` @ `30fps` = `18,000` frames) 4K render queue guarantees `0` dropped frames within budget and fails closed when tight frame-budget overruns drop frames.
