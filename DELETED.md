# Deleted code

Record of removed code blocks and their replacements.

## GAP10-02 (GAP3-09): FNV-1a and JSON escape duplicates moved to `core/foundation`

Approved by Lazlo 2026-12-17.

New `core/foundation` helpers:

- `foundation::hash::{FNV1A64_OFFSET, FNV1A64_PRIME}` constants.
- `foundation::hash::fnv1a64_update(state, bytes) -> u64` continues a hash from a saved state. `fnv1a64` now calls it.
- `foundation::hash::Fnv1a64Hasher` is a streaming hasher with `new`, `Default`, `update` and `finish`.
- `foundation::json::escape_json_string(&str) -> String` returns escaped JSON string contents without quotes.
- `foundation::json::write_escaped_str_contents(&str, &mut String)` is the shared escape loop. `write_escaped_str` now wraps it in quotes.

Every public function and constant listed below keeps its signature and now delegates to foundation.

| File | Symbol / block | Lines removed (approx.) | Replacement in `core/foundation` | Approval |
| --- | --- | --- | --- | --- |
| `core/asset-db/src/lib.rs` | `pub fn fnv1a_64` body (inline FNV-1a loop) | 6 | `hash::fnv1a64` (thin delegator kept) | Approved by Lazlo 2026-12-17 |
| `core/scene/examples/instances_bench.rs` | `fn checksum` inline FNV-1a offset and byte loop | 4 | `hash::Fnv1a64Hasher` | Approved by Lazlo 2026-12-17 |
| `domains/cad/brep-kernel/src/fixtures.rs` | `pub fn fnv1a_64` body; `FNV1A_64_OFFSET` / `FNV1A_64_PRIME` literals | 6 | `hash::fnv1a64`, `hash::FNV1A64_OFFSET`, `hash::FNV1A64_PRIME` (public fn and consts kept as delegator and aliases) | Approved by Lazlo 2026-12-17 |
| `domains/dev/debugger-profiler/src/dap.rs` | `pub fn escape_json` body (escape match loop) | 15 | `json::escape_json_string` (thin delegator kept) | Approved by Lazlo 2026-12-17 |
| `domains/physics/crash-sim-core/src/statehash.rs` | private `OFFSET` / `PRIME` consts; `Hasher::write_bytes` FNV-1a loop; `u64` state | 7 | `hash::Fnv1a64Hasher` (public `Hasher` API unchanged) | Approved by Lazlo 2026-12-17 |
| `domains/physics/crash-sim/tests/breaking.rs` | `fn fnv` (fold-based FNV-1a) | 5 | `hash::fnv1a64` (imported as `fnv`) | Approved by Lazlo 2026-12-17 |
| `domains/physics/soft-body/src/solver.rs` | `fn fnv1a_u64` and the inline offset basis in `compute_settled_hash` | 9 | `hash::Fnv1a64Hasher` (`fnv1a_f32`/`fnv1a_f64` signed-zero folding kept) | Approved by Lazlo 2026-12-17 |
| `domains/physics/soft-body/src/config.rs` | `fn json_escape` (quoted escape) | 19 | `json::escape_json_string` | Approved by Lazlo 2026-12-17 |
| `domains/render/path-tracer/src/usd_rt.rs` | `fn json_escape` | 13 | `json::escape_json_string` (imported as `json_escape`) | Approved by Lazlo 2026-12-17 |
| `domains/render/path-tracer/src/usd_rt.rs` | inline FNV-1a loop in `infer_material_from_prim_path` | 5 | `hash::fnv1a64` | Approved by Lazlo 2026-12-17 |
| `platform/nodegraph/examples/nodegraph_r10_bench.rs` | inline FNV-1a loops in `fnv1a_f64_slice` and the `hash_values` `mix` closure | 12 | `hash::Fnv1a64Hasher` | Approved by Lazlo 2026-12-17 |
| `platform/timeline/examples/scrub_bench.rs` | `FNV_OFFSET` / `FNV_PRIME` consts; `hash_word` byte loop; test fold reference | 9 | `hash::FNV1A64_OFFSET`, `hash::fnv1a64_update`, `hash::fnv1a64` | Approved by Lazlo 2026-12-17 |

### Output changes

All FNV-1a outputs are unchanged. Before the refactor, golden tests in each touched crate were run against the old code to pin its values. The same tests pass after the refactor.

The JSON escapes now emit the same decoded string for every input that produced valid JSON before. The bytes differ in two places:

- `soft-body` `PhysicsReport::to_json`: U+0008 and U+000C are now written as `\b` and `\f`. Before, they were written as `\u0008` and `\u000c`. Both forms decode to the same characters.
- `path-tracer` `RtJobOutput::to_json_report`: control characters below U+0020, other than `\n`, `\r` and `\t`, are now escaped. Before, they were written raw, which is invalid JSON.

`dap::escape_json` output is byte-identical.

### Not consolidated (kept on purpose)

These two blocks use the FNV-1a constants, but they hash whole `u64` words rather than bytes. They are not FNV-1a duplicates. Routing them through the byte hash would change their values.

- `domains/physics/crash-sim-core/src/solver.rs`: the topology key in `prepare_accel`.
- `domains/render/path-tracer/src/usd_rt.rs`: `mesh_geom_fingerprint`.

## Wave 13: duplicated bridge helpers moved to `host/desktop-studio/src/bridge_support.rs`

Approved by Lazlo 2026-12-22.

No whole files were deleted and the public API is unchanged. Public helpers that now delegate keep their signatures and error text. All paths below are under `host/desktop-studio/src/`.

| File | Symbol / block | Lines removed (approx.) | Replacement in `bridge_support` | Approval |
| --- | --- | --- | --- | --- |
| `eda_cad_thermal_bridge.rs` | private `fn json_str` | 19 | `json_quoted` | Approved by Lazlo 2026-12-22 |
| `audio_spectral_bridge.rs` | private `fn json_escape` | 17 | `escape_json_str` | Approved by Lazlo 2026-12-22 |
| `audio_spectral_bridge.rs` | private `fn set_px` and `fn draw_line`; inline RGBA buffer fill and PNG export in `render_spectrogram_png` | 36 | `PlotCanvas` (`new`, `set_pixel`, `draw_line`, `to_png_bytes`) | Approved by Lazlo 2026-12-22 |
| `crash_telemetry_bridge.rs` | private `fn is_windows_reserved_name` (`pub fn validate_name` now calls the shared one) | 15 | `is_windows_reserved_name` | Approved by Lazlo 2026-12-22 |
| `crash_telemetry_bridge.rs` | private `fn json_str` | 19 | `json_quoted` | Approved by Lazlo 2026-12-22 |
| `crash_race_bridge.rs` | private `fn is_windows_reserved_name` (`pub fn validate_name` now calls the shared one) | 15 | `is_windows_reserved_name` | Approved by Lazlo 2026-12-22 |
| `crash_race_bridge.rs` | private `fn json_str` | 19 | `json_quoted` | Approved by Lazlo 2026-12-22 |
| `gis_cam_bridge.rs` | private `fn json_str` | 19 | `json_quoted` | Approved by Lazlo 2026-12-22 |
| `daw_mixdown_bridge.rs` | private `fn json_str` | 19 | `json_quoted` | Approved by Lazlo 2026-12-22 |
| `media_mograph_bridge.rs` | private `fn json_escape` | 17 | `escape_json_str` | Approved by Lazlo 2026-12-22 |
| `sim_matrix_sweep_bridge.rs` | private `fn json_escape` | 17 | `escape_json_str` | Approved by Lazlo 2026-12-22 |
| `control_sim_bridge.rs` | `Canvas` buffer fields and the bodies of `new`, `set_pixel`, `fill_rect`, `draw_line`; direct PNG export in `render_summary_png` | 60 | `PlotCanvas` (`Canvas` now wraps it; thin methods kept) | Approved by Lazlo 2026-12-22 |

### Output changes

The shared JSON escapes write U+0008 and U+000C as `\b` and `\f`, where the removed copies wrote `\u0008` and `\u000c`. The removed copies in `media_mograph_bridge.rs` and `sim_matrix_sweep_bridge.rs` also escaped DEL and U+0080 to U+009F, which the shared escape writes unescaped. The track reviews found that the strings passed at these call sites are validated or generated and cannot contain these characters.

### Not consolidated (kept on purpose)

These look like duplicates but differ from the shared helper in behavior, accepted inputs, return values or error text.

- `eda_cad_thermal_bridge.rs`: `validate_bridge_name`, `jnum`, `normalize_path`, `lstat`, `require_real_dir`, `create_real_dir_all`, `create_staging_dir`, `write_new_file`, `write_artifacts_atomically`, `stage_and_commit`, `render_heatmap`.
- `audio_spectral_bridge.rs`: `WINDOWS_RESERVED`, `validate_path_name`, `jnum`, `validate_and_normalize_out_dir` (the shared `validate_output_dir` rejects different control characters and reports different errors), `check_dir_not_symlink`, `check_file_not_symlink`, `ensure_dirs_tracked`, `atomic_write_verified`.
- `crash_telemetry_bridge.rs`: `jnum`, `validate_out_dir`, `lstat`, `require_real_dir`, `require_real_ancestors`, `create_real_dir_all`, `create_staging_dir`, `write_new_file`, `write_artifacts_atomically`, `stage_and_commit`, `draw_line`, `render_pulse_plot`.
- `crash_race_bridge.rs`: `fx`, `validate_out_dir`, `lstat`, `require_real_dir`, `require_real_ancestors`, `create_real_dir_all`, `create_staging_dir`, `write_new_file`, `write_artifacts_atomically`, `stage_and_commit`, `Canvas`.
- `gis_cam_bridge.rs`: `WINDOWS_RESERVED`, `validate_name`, `validate_out_dir`, `fixed`, `normalize_path`, `lstat`, `require_real_dir`, `create_real_dir_all`, `create_staging_dir`, `write_new_file`, `write_artifacts_atomically`, `stage_and_commit`.
- `daw_mixdown_bridge.rs`: `WINDOWS_RESERVED`, `validate_safe_name`, `validate_out_dir`, `fixed`, `normalize_path`, `lstat`, `require_real_dir`, `create_real_dir_all`, `create_staging_dir`, `write_new_file`, `write_artifacts_atomically`, `stage_and_commit`.
- `nle_delivery_bridge.rs` (unchanged): `json_str` (track names are not validated, so the shared escape could change manifest bytes), `WINDOWS_RESERVED`, `validate_delivery_name`, `validate_ident`, `validate_out_dir`, `fixed`, `normalize_path`, `lstat`, `require_real_dir`, `create_real_dir_all`, `create_staging_dir`, `write_new_file`, `write_artifacts_atomically`, `stage_and_commit`.
- `media_mograph_bridge.rs`: the inline name and text checks in the spec validation.
- `sim_matrix_sweep_bridge.rs`: `validate_study_name`, `validate_identifier`, `validate_out_dir`, `safe_artifact_path`, `fmt_json_f64`, `fmt_json_opt_f64`, `WriteRollbackGuard`, `write_artifacts_atomic`.
- `control_sim_bridge.rs`: `validate_study_name`, `validate_out_dir`, `safe_artifact_path`, `fmt_json_f64`, `json_escape`, `write_files_with_rollback`, and the drawing helpers `stroke_rect`, `draw_hline_dashed`, `draw_polyline`, `fill_circle`, `draw_text`, `glyph_5x7`.
- `destruction_fracture_bridge.rs` (unchanged): `validate_name`, `validate_out_dir`, `fixed`, `sci`, `json_str`, `normalize_path`, `lstat`, `require_real_dir`, `create_real_dir_all`, `create_staging_dir`, `write_new_file`, `write_artifacts_atomically`, `stage_and_commit`, `Canvas`.
- `dev_diagnostics_bridge.rs` (unchanged): `validate_project_name`, `validate_safe_rel_path`, `validate_out_dir_path`, `ensure_safe_out_dir`, `ensure_target_not_symlink_or_dir`, `commit_files_atomic`, `json_escape`.
