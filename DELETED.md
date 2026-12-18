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
