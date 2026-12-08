# Node 3.1 Acceptance Criteria & Verification

This document records the Node 3.1 (`rigid-body`) acceptance checks (`r1`–`r12`) from `docs/nodes/3.1.md` and Lazlo decision D1.

## Stability & Determinism Definition (D1)
- **Column Geometry**: 1,000 unit-edge (`half_extent = 0.5`), unit-mass (`1.0 kg`) dynamic boxes stacked in one vertical column `(0, 0.5 + i, 0)` on static plane `y = 0`, under `gravity = (0, -9.81, 0)`, `restitution = 0.0`, `friction = 0.5`. No welds, fake constraints, kinematic boxes, or forced sleeping.
- **Simulation Window**: `dt = 1/120 s` (`"0.008333333333333333"`), `2400` settle steps + `4800` observe steps = `7200` total steps.
- **Observation Bounds** (checked on every observation step using independent OBB-plane and OBB-OBB SAT geometry):
  - Max penetration: `<= 0.01` edges
  - Max centre drift from intended lattice centre: `<= 0.05` edges
  - Max linear speed: `<= 0.01` edges/s
  - Max angular speed: `<= 0.01` rad/s
- **Numeric Comparison**: `|actual - reference| <= atol + rtol * |reference|` with `atol = 1e-12`, `rtol = 1e-10`.
- **Replay Scope**: Exact canonical `R31T` byte equality across fresh child `replay_probe` processes on the same executable, CPU target, compiler/FP settings, single-threaded schedule, and initial state.

## Required Checks (`r1`–`r12`)
1. `stack_1000_stays_stable` (`r1`): full 7,200-step 1,000-box stack simulation verified across all 4,800 observation steps.
2. `replay_same_inputs_identical` (`r2`): concurrent lockstep `replay_probe` child comparison for `stack1000.scene` and `driven.scene`+`driven.inputs`, plus pipe-retaining grandchild timeout recovery and mid-stream truncation detection.
3. `stability_judge_rejects_corruption` (`r3`): accepts analytic `rest.trace` and rejects injected collapse, excess penetration, excess speed, NaN, missing body, empty/truncated trace, and missing observation step.
4. `replay_changed_input_is_detected` (`r4`): detects tick-stamped impulse mutation at the affected tick, plus single-byte corruption and missing final step.
5. `broadphase_matches_bruteforce` (`r5`): `broadphase.cases` + seeded cases against independent `O(N^2)` AABB scan.
6. `gjk_matches_reference` (`r6`): `convex.ref` separated, touching band, overlapping, and iteration-exhaustion errors.
7. `epa_matches_reference` (`r7`): `convex.ref` unique/symmetric MTV and depth, plus named degeneracy errors.
8. `contacts_and_step_match_reference` (`r8`): `dynamics.ref` free fall, zero-g momentum conservation, 1D restitution, non-attractive normal impulse, and Coulomb friction.
9. `joints_match_reference` (`r9`): `dynamics.ref` static distance/hinge equilibria, hinge axis alignment, and nonzero driven rotation.
10. `invalid_inputs_leave_state_unchanged` (`r10`): hostile inputs across constructors, parsers, `World::step`, and `World::apply_impulse` preserve byte-identical canonical state on failure.
11. `acceptance_inventory_is_complete` (`r11`): verifies all 8 fixtures, nonzero case counts, schema versions, SHA-256 provenance, and all 41 `rigid31_*` settings.
12. `acceptance_manifest_complete` (`r12`): runs fixture verification directly (independent of test order), writes unique report + `manifest.toml` under `<root>/<scratch_dir>/node31-acceptance/...`, verifies revision/provenance, and records that human approval (Lazlo D1/r12) remains separately judged.
