# Node 3.20 CFD solver contract

The two-dimensional MAC solver lives in `domains/sim/cfd`. Its validation case uses `core/numerics` for Euclidean and infinity norms. The CFD package, the `cfd_check` example and the Simulation Studio CFD preset share the same reference case.

## Cavity qualification

* Start a unit square from rest. The top lid moves right at unit speed. All other walls are stationary. Every wall has zero normal flow. Reflected tangential ghost values enforce the wall speeds. Pressure uses zero normal derivative and a reference value of zero in the first cell.
* Reynolds number is 100, based on lid speed and cavity width. Kinematic viscosity is their product divided by Reynolds number. Velocities occupy cell faces. Pressure occupies cell centers. The explicit predictor uses a shared flux per face with 20% donor-cell dissipation.
* The release check runs 32 × 32, 40 × 40 and 48 × 48 cells at time step 0.005. `--coarse` adds a separate 16 × 16 diagnostic. `--bad-lid` sets the speed to 1.5 on a 32 × 32 grid and must fail against the unscaled unit-lid data.
* Reject malformed fields, nonfinite values, moving normal walls, zero pressure sweeps and relaxation outside the open interval (0, 2). The inventory sets the maximum grid dimension to 256, 80 initial pressure sweeps and relaxation to 1.75. The step requires the summed directional velocity CFL to be at most 0.8. Adding twice the sum of the two directional diffusion numbers must give at most 1. This is a screening rule. It does not establish stability at arbitrary Reynolds numbers.
* `MacCavity::step` performs the requested number of SOR sweeps and returns the maximum cell divergence. The benchmark retries from the same pre-step field with doubled sweep counts up to 16 times the initial count. Every accepted projection must have maximum absolute cell divergence at most 1e-5. A projection that exhausts the budget fails the case.
* Examine nonoverlapping windows of 50 accepted steps. The maximum absolute velocity change per unit time across every face and step in a window must be at most 1e-5 within 8,000 steps. The report gives the final window's worst rate and divergence, the peak divergence over all accepted steps and the largest accepted sweep count.
* Compare u along x = 0.5 and v along y = 0.5 by linear interpolation. Compute the unweighted RMS separately for both centerlines, including wall endpoints. Each must be below 0.03. Stricter inventory tolerances still apply.

## Evidence and limits

The sample set comes from the existing 13 u and 10 v points attributed to Ghia, Ghia and Shin (1982) in `tests/cfd.rs`, Forge revision `e3310db9624b66af8421f014f852469b580686b1`, Git blob `7199f108ab8266358f9927d5862df6049dd127be`. This is the repository subset. Permission for redistribution remains open. The full tables described below agree with this subset. The original 32 × 32 test retains its own arrays, fixed 2,500 steps and final-divergence check for historical comparison.

`cargo run --offline --locked --release -p cfd --example cfd_check` from Forge prints all predicted samples. Successful checks write `node320-cfd/cavity_report.txt` under the configured scratch directory. Use the current exit code and output to distinguish a successful run from a prior report on disk. Simulation Studio exercises the 32 × 32 case and its fault injection uses the wrong lid speed.

The channel test checks a parabolic reference at discrete nodes. The k-epsilon test checks positivity and the algebraic eddy-viscosity relation. These two tests do not qualify turbulent cavity flow.

## Full published tables

`cfd::ghia` holds all 17 rows of Table I (u on x = 0.5) at Reynolds numbers 100, 400 and 1000, and all 17 rows of Table II (v on y = 0.5) at 100 and 1000.

* The u columns were checked on 2026-12-24 against [a transcription of Table I](https://gist.github.com/ivan-pi/3e9326d18a366ffe6a8e5bfda6353219). Both quantities at 100 and 1000 were checked against Tables 1 to 4 of [a separate cavity study](https://www.k-dense.ai/examples/session_20260712_022750_60e19a117e08/writing_outputs/final/cavity_report.pdf) that reprints them. We have not read the paper itself. The Table II column at 400 is left out because we found no second copy to check it against.
* `compare_with_ghia` runs `TurbulentFlow` without a turbulence model from rest to a steady state, and fails if the flow never settles. `TurbulentFlow::with_upwind` sets the share of upwind dissipation. The comparison uses 0, which is second order. The default 0.2 adds viscosity of up to 0.1 |u| dx. At Reynolds number 1000 on 128 cells that can rival the fluid's own viscosity.
* `tests/ghia.rs` checks all 34 values at Reynolds number 100, convergence under refinement, the cost of the default dissipation at 400, and that another speed's column does not match. `cargo run --release -p cfd --example ghia_check` runs all three speeds on 128 cells and prints the errors.

Measured on 2026-12-24 with 128 x 128 cells and no added dissipation. The lid speed is 1.

| Reynolds number | u, largest error | u, RMS | v, largest error | v, RMS |
| --- | --- | --- | --- | --- |
| 100 | 0.0049 | 0.0023 | 0.0091 | 0.0046 |
| 400 | 0.0020 | 0.0010 | no checked column | |
| 1000 | 0.0030 | 0.0018 | 0.0124 | 0.0058 |

Errors at Reynolds number 100 stop shrinking below 32 cells. The study cited above finds the same gap on its own 128 grid (0.0043 in u, 0.0084 in v), so what remains there is probably the published table's own error. At Reynolds number 1000 on 64 cells the default dissipation raises the RMS error in u from 0.011 to 0.026.

## Coupled eddy-viscosity solver (GAP2-08)

`turbulent::TurbulentFlow` is a separate solver, and `MacCavity`, `solve_poiseuille_channel` and `KEpsilonState` are unchanged. It uses the same staggered layout and advection flux as `MacCavity`.

* Momentum uses the divergence of 2(ν + ν_t)S, so a spatially varying viscosity enters in conservative form. `TurbulenceModel::KEpsilon` transports k and ε with upwind advection, explicit diffusion (σ_k = 1.0, σ_ε = 1.3), production ν_t S² and implicit sinks. The defaults are C_mu = 0.09, C1 = 1.44 and C2 = 1.92. Near walls ε takes the equilibrium value C_mu^¾ k^1.5 / (κ y_p), with no log-law velocity wall function. `max_viscosity_ratio` (default 1e5) caps ν_t / ν. `TurbulenceModel::Laminar` gives ν_t = 0.
* Boundaries are a lid-driven cavity, a periodic channel with a body force, and inflow/outflow. A boolean cell mask defines obstacles: faces touching solid cells are held at zero velocity.
* The pressure Poisson equation is assembled over fluid cells as a symmetric `CsrMatrix` and factored once with `SparseCholeskyFactor`. Each connected fluid region gets one reference cell, or a zero-pressure outflow face. Projection therefore reaches round-off divergence.
* `step` enforces an advection CFL ≤ 0.8 and an advection-plus-diffusion number ≤ 1, using 4·ν_eff,max to cover the grad-div part of the stress term. A rejected step leaves the state unchanged.
* Evidence (`tests/turbulent.rs`): the laminar limit (ν_t → 0) reproduces the Poiseuille parabola within 1%. The laminar Re = 100 cavity matches `MacCavity` to 1e-8 and the Ghia samples within 0.03 RMS. With k-ε on, ν_t is positive and finite in every fluid cell. Obstacle flow keeps the maximum cell divergence below 1e-6 (measured about 2e-12). These are verification checks; they do not calibrate the model against turbulent experiments.

## Launder–Spalding wall function (GAP12-01)

`wall::WallTreatment::NoSlip` stays the default, so every existing case keeps the reflected-ghost no-slip behavior described above. `TurbulentFlow::with_wall_treatment(WallTreatment::LaunderSpalding(params))` opts in to a log-law velocity wall function.

* `WallFunctionParams` defaults to κ = 0.41, E = 9.793 and C_mu = 0.09. `validate` rejects non-finite or non-positive constants, and E ≤ e·κ, for which the sublayer line never crosses the log law. `y_plus_crit` solves y⁺ = ln(E y⁺)/κ by Newton iteration (≈ 11.5279 for the defaults), not the hardcoded 11.225, so the wall stress is C0-continuous at the switch.
* At each wall point u_τk = C_mu^¼ k^½ and y⁺ = u_τk y_p / ν. In the sublayer (y⁺ ≤ y⁺_crit) τ_w = ν u_rel / y_p. In the log layer u⁺ = ln(E y⁺)/κ and τ_w = u_τk u_rel / u⁺. τ_w has the sign of u_rel. u_rel = 0 gives zero stress, and k = 0 gives the sublayer.
* The momentum predictor replaces the reflected-ghost shear at every wall corner of an active tangential face, including the bottom wall, the moving top wall (relative to the lid speed), closed side walls and obstacle faces. It does not touch open inflow/outflow boundaries, even where `Grid::v_ghost` reflects the inflow ghost. The face k is the mean of the two adjacent fluid cells, and y_p is half a cell.
* The largest effective wall viscosity τ_w y_p / u_rel is included in the diffusion bound of `step` and `max_stable_dt`.
* With k-ε, a wall-adjacent cell uses the log-law equilibrium production P_k = |τ_w| u_τk / (κ y_p), taking the largest value over its wall faces, instead of ν_t S². This production is zero in the sublayer. When the velocity follows the log law it equals the wall ε that is already imposed.
* `TurbulentFlow::wall_diagnostics` reports every wall sample: position, inward normal, y_p, u_rel, k, the applied τ_w and ν_wall,eff, u_τ, y⁺_k, y⁺_τ and u⁺. It also gives sublayer and log-layer counts, the y⁺ range and mean, and the total wall force on the fluid. For `NoSlip` it reports the applied reflected-ghost stress and classifies y⁺ with the default constants for information only.
* Evidence (`tests/wall_function.rs`):
  * Root residual: 0.
  * Continuity across y⁺_crit: below 1e-10.
  * Sign antisymmetry and invalid-input rejection.
  * At log-law equilibrium, P_k = ε_wall to 1e-12.
  * The laminar Poiseuille result is identical to `NoSlip`, with max |Δu| = 0.
  * The open channel with a moving lid and an obstacle has no samples on the inflow/outflow faces. It has 5/5/3/3 samples on the obstacle sides and lid-relative top-wall velocities.
  * In the Re_τ = 500 periodic channel, every wall is in the log layer at y⁺ ≈ 31. The wall force balances the body force to 1e-6 (measured 7e-11).
  * When the wall viscosity dominates, `max_stable_dt` shrinks by 7×.
* These are consistency checks. They do not calibrate the model against measured turbulent flows.
