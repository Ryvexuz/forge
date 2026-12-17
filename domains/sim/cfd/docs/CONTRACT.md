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

The sample set comes from the existing 13 u and 10 v points attributed to Ghia, Ghia and Shin (1982) in `tests/cfd.rs`, Forge revision `e3310db9624b66af8421f014f852469b580686b1`, Git blob `7199f108ab8266358f9927d5862df6049dd127be`. This is the repository subset. No new paper data were imported. Independent verification against the paper and permission for redistribution remain open. The original 32 × 32 test retains its own arrays, fixed 2,500 steps and final-divergence check for historical comparison.

`cargo run --offline --locked --release -p cfd --example cfd_check` from Forge prints all predicted samples. Successful checks write `node320-cfd/cavity_report.txt` under the configured scratch directory. Use the current exit code and output to distinguish a successful run from a prior report on disk. Simulation Studio exercises the 32 × 32 case and its fault injection uses the wrong lid speed.

The channel test checks a parabolic reference at discrete nodes. The k-epsilon test checks positivity and the algebraic eddy-viscosity relation. These two tests do not qualify turbulent cavity flow.

## Coupled eddy-viscosity solver (GAP2-08)

`turbulent::TurbulentFlow` is a separate solver, and `MacCavity`, `solve_poiseuille_channel` and `KEpsilonState` are unchanged. It uses the same staggered layout and advection flux as `MacCavity`.

* Momentum uses the divergence of 2(ν + ν_t)S, so a spatially varying viscosity enters in conservative form. `TurbulenceModel::KEpsilon` transports k and ε with upwind advection, explicit diffusion (σ_k = 1.0, σ_ε = 1.3), production ν_t S² and implicit sinks. The defaults are C_mu = 0.09, C1 = 1.44 and C2 = 1.92. Near walls ε takes the equilibrium value C_mu^¾ k^1.5 / (κ y_p), with no log-law velocity wall function. `max_viscosity_ratio` (default 1e5) caps ν_t / ν. `TurbulenceModel::Laminar` gives ν_t = 0.
* Boundaries are a lid-driven cavity, a periodic channel with a body force, and inflow/outflow. A boolean cell mask defines obstacles: faces touching solid cells are held at zero velocity.
* The pressure Poisson equation is assembled over fluid cells as a symmetric `CsrMatrix` and factored once with `SparseCholeskyFactor`. Each connected fluid region gets one reference cell, or a zero-pressure outflow face. Projection therefore reaches round-off divergence.
* `step` enforces an advection CFL ≤ 0.8 and an advection-plus-diffusion number ≤ 1, using 4·ν_eff,max to cover the grad-div part of the stress term. A rejected step leaves the state unchanged.
* Evidence (`tests/turbulent.rs`): the laminar limit (ν_t → 0) reproduces the Poiseuille parabola within 1%. The laminar Re = 100 cavity matches `MacCavity` to 1e-8 and the Ghia samples within 0.03 RMS. With k-ε on, ν_t is positive and finite in every fluid cell. Obstacle flow keeps the maximum cell divergence below 1e-6 (measured about 2e-12). These are verification checks; they do not calibrate the model against turbulent experiments.
