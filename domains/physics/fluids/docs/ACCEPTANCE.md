# Node 3.3 Acceptance Criteria & Review Checklist

This document defines the automated checks (`f1`–`f9`) and human visual/engineering review (`f10`) for `groups/physics/fluids`.

## 1. Automated Verification Gates

Run from the workspace root with `$env:CARGO_TARGET_DIR = "C:\Users\setup\Desktop\Broadsword\build"` and `--offline`:

1. **f1 (`fixture_inventory_and_provenance`)**: Verifies `reference/SUITE.md` and all 6 fixtures (`ritter.csv`, `tank.case`, `advection.csv`, `plume.case`, `slab.csv`, `fire.case`) have `schema=1`, nonempty cases, provenance/licences, and independent expected values; corrupting/removing an in-memory row fails with the named case.
2. **f2 (`invalid_inputs_fail_before_state_change`)**: Verifies strict LF-only bounded TOML parsing, path/symlink/root containment security, `F33G`/`F33P` bounds and trailing-byte rejection, deterministic worker bounds, publication gates, and atomic state preservation on error.
3. **f3 (`projection_matches_manufactured_field`)**: Verifies sparse SPD MAC pressure projection on closed-wall (gauge-fixed), open-top, zero-RHS, and manufactured fields (`dt * rms(div u) <= 1e-5`, relative residual `<= 1e-6`), iteration-limit failure, and unprojected divergence negative control.
4. **f4 (`sph_dam_break_and_mass_budget`)**: Verifies SPH Ritter dam-break at `coarse_resolution` and `fine_resolution` (`front_rel_tol <= 0.10`, `height_l1_tol <= 0.10`), enclosed `tank.case` mass conservation (`<= 1e-6`), wall containment, and pressure-disabled negative control.
5. **f5 (`flip_dam_break_and_volume_budget`)**: Verifies FLIP Ritter dam-break at both resolutions (`<= 0.10`), analytic constant/linear P2G/G2P velocity transfer, enclosed `tank.case` grid-reconstructed occupied-volume drift (`<= 1e-6`), and transfer-disabled negative control.
6. **f6 (`smoke_transport_projection_and_buoyancy`)**: Verifies manufactured scalar advection vs `advection.csv` (`<= 0.02`), buoyant `plume.case` upward centroid rise, open-top outflow, step-wise divergence `<= 1e-5`, and buoyancy-off negative control.
7. **f7 (`volume_render_matches_analytic_integral`)**: Verifies CPU Beer-Lambert ray-marcher against `slab.csv` (`<= 0.02`), exact empty-volume background RGB, density sensitivity, translated density shift, and valid decoded PPM dimensions.
8. **f8 (`fire_source_and_transport_budget`)**: Verifies closed-form single-cell reaction balance vs `fire.case`, finite positive heat release, nonincreasing fuel without injection, transported hot smoke, zero-fuel negative control (`dT_react == 0`), and reaction-disabled negative control.
9. **f9 (`examples/acceptance.rs`)**: Runs SPH, FLIP, smoke, and fire end-to-end using `broadsword.toml`, writes CSV diagnostics, `F33G`/`F33P` frames, CPU-rendered `P6` PPM sequences, verifies every scheduled artifact and budget, writes `manifest.toml` last, and prints `node33 acceptance artifacts complete`.

## 2. Human Acceptance Checklist (`f10`)

Automated tests and the sentinel string do NOT grant human approval. Lazlo inspects the generated run directory under `<scratch_dir>/node33-acceptance/<run_id>/`:

- [ ] **Manifest & Provenance**: Confirm `manifest.toml` exists, lists source revision, config parameters, all check metrics, and every generated artifact path without missing or truncated frames.
- [ ] **SPH & FLIP Dam Break**: Inspect rendered/diagnostic sequences for smooth reservoir collapse, pre-reflection front propagation matching Ritter shallow-water behaviour, and clean wall containment without particle explosion or static freeze.
- [ ] **Enclosed Tank Conservation**: Confirm SPH mass drift and FLIP grid-reconstructed volume drift stay `<= 1e-6` with calm surface behaviour.
- [ ] **Smoke Plume**: Inspect PPM sequence for rising plume from the bottom source, buoyant vortex/roll-up, and open-top outflow (not a static or blank frame).
- [ ] **Fire Combustion**: Inspect PPM sequence and diagnostics for active fuel consumption, visible heat/soot rise, and realistic coupling to smoke transport.
- [ ] **Approval Record**: Record Lazlo's explicit written verdict and inspected `run_id` / manifest path in the node-close evidence record.
