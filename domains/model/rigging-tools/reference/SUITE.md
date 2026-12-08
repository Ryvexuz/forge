# Node 3.9 Test & Reference Suite

- `tests/project.rs`:
  - `rigging_inventory_and_rejections` (`rigging_inventory_and_rejections: PASS`)
  - `rigging_bones_and_weights` (`rigging_bones_and_weights: PASS`)
  - `rigging_constraints_and_controls` (`rigging_constraints_and_controls: PASS`)
  - `rigging_project_round_trip` (`rigging_project_round_trip: PASS`)
- `tests/walk.rs`:
  - `rigging_authored_walk_cycle` (`rigging_authored_walk_cycle: PASS`)
  - `rigging_acceptance_rejects_broken_walk` (`rigging_acceptance_rejects_broken_walk: PASS`)
- `examples/rig_biped.rs`: headless biped rig + walk verification (`--interactive` exits 1 fail-closed).
