# Node 3.7 Sculpting Contract & Suite (`sculpt`)

## Scope (ADR 0004)
- Home: `groups/model/sculpting` (`package = "sculpt"`, strict Rust `std`-only; empty `[dependencies]` and `[dev-dependencies]`).
- Consumes `dab_stream_v1` exported brush dabs (`x, y, z, radius, strength, pressure, spacing, stabilizer, timestamp_us`) and versioned `mesh_snap_v1` snapshots.

## Acceptance Cases & Budgets (`docs/nodes/3.7.md`)
| Check | Scope | Expected Budget |
| --- | --- | --- |
| `fixture_inventory_and_settings` | Required settings, `dab_stream_v1` schema, `mesh_snap_v1` schema | Exact key/inventory presence |
| `invalid_edit_preserves_state` | NaN coords, zero radius, bad triangle indices, cap overflow, bad brush stream | Prior state byte-identical on failure |
| `brush_replay_matches_contract` | Replay `dab_stream_v1` over planar grid; verify pressure, spacing, stabilizer, timestamps, falloff `s*(1 - d^2/r^2)^2` | Analytic displacement `<= 1e-6` |
| `topology_and_multires_reference` | Dyntopo edge split & collapse manifold/attribute/boundary preservation + 2-level multires subdivide/detail/coarsen + exact undo/redo | Closed manifold invariant + exact detail recovery `<= 1e-6` |
