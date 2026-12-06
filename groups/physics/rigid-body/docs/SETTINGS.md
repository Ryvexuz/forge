# Node 3.1 Rigid-Body Settings (`broadsword.toml`)

All operational limits, tolerances, bands, and relative paths live in `groups/physics/rigid-body/broadsword.toml` as flat `rigid31_*` keys with **no code defaults**.

## Parsing & Security Rules
- Crate-local `broadsword.toml` is parsed by `parse_strict_toml`:
  - Byte cap: `65536` bytes (`INITIAL_SETTINGS_MAX_BYTES`).
  - Line breaks: strict `\n` (LF) only. `\r`, `\r\n`, `\x0b`, `\x0c`, `\u{0085}`, `\u{2028}`, `\u{2029}` are rejected.
  - Keys: all 41 `rigid31_*` keys are required; missing, unknown, or duplicate keys fail closed.
  - Float settings are quoted decimal strings parsed by `parse_strict_f64`, rejecting `NaN`, `Inf`, invalid signs (`++`, `--`, `+-`, `-+`), and subnormals (`0 < |v| < f64::MIN_POSITIVE`).
- Orchestration root discovery (`discover_broadsword_root`) walks `0..=rigid31_max_root_search_levels` ancestors and uses `parse_orchestration_root_toml` (permitting CRLF and unrelated orchestration keys) on the nearest ancestor `broadsword.toml` containing `root`, `scratch_dir`, `projects_dir`, and `worktrees_dir`, verifying crate containment under `<root>/<projects_dir>` or `<root>/<worktrees_dir>` without symlinks.
- Relative paths (`rigid31_fixture_dir`, `rigid31_artifact_subdir`) forbid leading `/`, all `\` (including UNC `\\`), drive letters, `.`/`..` segments, and symlinks/reparse points.

## Required Keys & Band Rationale

| Key | Value | Unit | Band / Overflow Justification |
| --- | --- | --- | --- |
| `rigid31_box_count` | `1000` | bodies | Exact roadmap vertical column count (`<= rigid31_max_bodies`). |
| `rigid31_step_seconds` | `"0.008333333333333333"` | s | Fixed `1/120 s` step inside `[dt_min, dt_max]`. |
| `rigid31_settle_steps` | `2400` | steps | 20 s settling window (`settle + observe <= max_steps`). |
| `rigid31_observe_steps` | `4800` | steps | 40 s sustained observation window. |
| `rigid31_max_penetration_edges` | `"0.01"` | edges | D1 maximum allowed OBB-plane / OBB-OBB overlap. |
| `rigid31_max_centre_drift_edges` | `"0.05"` | edges | D1 maximum Euclidean drift from intended lattice centre. |
| `rigid31_max_linear_speed` | `"0.01"` | edges/s | D1 maximum linear speed during observation. |
| `rigid31_max_angular_speed` | `"0.01"` | rad/s | D1 maximum angular speed during observation. |
| `rigid31_numeric_relative_tolerance` | `"1e-10"` | dimensionless | Small-case `rtol` in `|err| <= atol + rtol * |ref|`. |
| `rigid31_numeric_absolute_tolerance` | `"1e-12"` | edges | Small-case `atol` and GJK touching band. |
| `rigid31_fixture_dir` | `"tests/fixtures"` | rel path | Relative path to acceptance fixtures. |
| `rigid31_artifact_subdir` | `"node31-acceptance"` | rel path | Report/manifest directory under orchestration `scratch_dir`. |
| `rigid31_max_root_search_levels` | `12` | levels | Bound on ancestor traversal for root discovery. |
| `rigid31_max_bodies` | `4096` | bodies | Pre-allocation body slot cap. |
| `rigid31_max_pairs` | `65536` | pairs | Broadphase output pair cap. |
| `rigid31_max_joints` | `2048` | joints | Joint slot cap. |
| `rigid31_max_steps` | `20000` | steps | Single-run step cap. |
| `rigid31_max_input_bytes` | `4194304` | bytes | 4 MiB cap on scene/input files before buffering. |
| `rigid31_max_output_bytes` | `2147483648` | bytes | 2 GiB cap on streamed binary replay trace output. |
| `rigid31_max_gjk_iterations` | `64` | iters | GJK iteration cap before `GjkNonConvergence`. |
| `rigid31_max_epa_iterations` | `64` | iters | EPA polytope expansion iteration cap. |
| `rigid31_max_epa_faces` | `512` | faces | Fixed EPA polytope face capacity (`>= 4`). |
| `rigid31_solver_velocity_iterations` | `24` | iters | Velocity sequential-impulse iterations per step. |
| `rigid31_solver_position_iterations` | `8` | iters | Split-impulse position stabilization iterations per step. |
| `rigid31_probe_timeout_seconds` | `60` | s | Process-tree deadline for `replay_probe` child runs. |
| `rigid31_mass_min` | `"1e-6"` | kg | Prevents `1/m` overflow and huge effective-mass ratios. |
| `rigid31_mass_max` | `"1e9"` | kg | Upper dynamic mass cap. |
| `rigid31_inertia_min` | `"1e-15"` | kg*m^2 | Prevents `1/I` overflow and subnormal products. |
| `rigid31_inertia_max` | `"1e18"` | kg*m^2 | Upper principal inertia cap. |
| `rigid31_extent_min` | `"1e-4"` | m | Prevents box inertia `(m/3)*(b^2+c^2)` underflow below `inertia_min`. |
| `rigid31_extent_max` | `"1e4"` | m | Upper convex half-extent cap. |
| `rigid31_coord_abs_max` | `"1e6"` | m | Bounds coordinate magnitudes to preserve >= 30 bits of fractional `f64` precision. |
| `rigid31_vel_abs_max` | `"1e4"` | m/s | Prevents extreme per-step tunneling and impulse blowup. |
| `rigid31_ang_vel_abs_max` | `"1e4"` | rad/s | Prevents quaternion integration aliasing. |
| `rigid31_dt_min` | `"1e-6"` | s | Lower timestep bound. |
| `rigid31_dt_max` | `"0.1"` | s | Upper timestep bound. |
| `rigid31_gravity_abs_max` | `"1e3"` | m/s^2 | Bounds external acceleration per step. |
| `rigid31_restitution_min` | `"0.0"` | dimensionless | Non-negative bounce lower bound. |
| `rigid31_restitution_max` | `"1.0"` | dimensionless | Energy-conserving bounce upper bound. |
| `rigid31_friction_min` | `"0.0"` | dimensionless | Non-negative Coulomb friction coefficient. |
| `rigid31_friction_max` | `"10.0"` | dimensionless | Bounded Coulomb friction coefficient. |
