# Node 3.3 Reference Suite, Derivations, Budgets, and Provenance

All reference data in `tests/fixtures/` is original, offline, deterministically derived from closed-form mathematical equations, and licensed under the workspace's own licence without copied external tables, images, or solver-generated goldens.

## 1. Fixture Inventory & Provenance

| Fixture | Case Name | Schema | Units | Boundaries | Provenance & Licence |
| --- | --- | --- | --- | --- | --- |
| `ritter.csv` | `ritter_dam_break` | `1` | `t` [s], `x,h` [m], `g` [m/s^2] | Free-slip bottom/side walls (`[0, 0.94] x [0, 0.05]`), dry bed ahead of gate `x0=0.27` | Original mathematical derivation of Ritter (1892) 1D dry-bed shallow-water rarefaction; equations are mathematical facts, independently evaluated in `f64` |
| `tank.case` | `closed_tank_equilibrium` | `1` | `L` [m], `dt` [s], `rho` [kg/m^3], `V` [m^2] | Closed impermeable walls on all sides (`[0, 0.40] x [0, 0.40]`) | Original hydrostatic / slosh conservation fixture |
| `advection.csv` | `rotational_gaussian_advection` | `1` | `t` [s], `x,y` [m], `omega` [rad/s], `phi` [1] | Domain `[0, 1]^2` with solid-body divergence-free rotation (`u = -omega(y-0.5)`, `v = omega(x-0.5)`) | Original manufactured analytical Gaussian transport solution |
| `plume.case` | `buoyant_smoke_plume` | `1` | `spacing` [m], `dt` [s], `T` [K], `rho` [kg/m^3] | Closed bottom and 4 side walls; open-top Dirichlet `p = 0` outflow at `y = ny - 1` | Original 3D buoyant plume specification with bottom thermal/density source |
| `slab.csv` | `beer_lambert_slab` | `1` | `L` [m], `rho` [kg/m^3], `sigma` [m^2/kg] | Axis-aligned slab `[0,1]^3` / translated slab in vacuum background | Original analytical evaluation of Beer-Lambert transmittance `T = exp(-sigma*rho*L)` and single-scatter integral `1 - T` |
| `fire.case` | `toy_combustion_fire` | `1` | `dt` [s], `T` [K], `fuel` [kg/m^3] | Single-cell closed-form source + 3D open-top (`p = 0`) coupled transport domain | Original closed-form toy visual combustion balance (explicitly NOT predictive chemical kinetics) |

### Background Citations (Not Copied Into Fixtures)

- Ritter dry-bed shallow-water equations (mathematical fact; overview at <https://en.wikipedia.org/wiki/Dam_break>, text not copied).
- Bridson, *Fluid Simulation for Computer Graphics* / UBC notes (background for staggered MAC projection and FLIP/PIC boundary concepts; no code or figures vendored).
- Zhu & Bridson (2005), *Animating Sand as a Fluid* (FLIP/PIC transfer background; no copied code/data).
- Muller et al. (2003), *Particle-Based Fluid Simulation for Interactive Applications* (SPH formulation background; no copied code/data).
- Stam (1999), *Stable Fluids* (semi-Lagrangian smoke advection/projection background; no copied code/data).
- Martin & Moyce (1952) experimental dam-break tables remain excluded because publisher redistribution permission is not granted offline.

## 2. Mathematical Derivations & Error Norms

### 2.1 Thin-Layer Pre-Reflection Ritter Dam-Break (`ritter.csv`)

- **Geometry**: Initial water column occupies `0 <= x <= x0` with `x0 = 0.27 m`, thin-layer depth `h0 = 0.02 m`, inside channel `Lx = 0.94 m`, `Ly = 0.05 m`, gravity `g = 9.81 m/s^2`.
- **Wave celerity**: `c0 = sqrt(g * h0) = sqrt(0.1962) = 0.442944691807002 m/s`.
- **Dimensionless time**: `tau = t * sqrt(g / h0) = 22.1472345903501 * t`. Scheduled times `t in {0.48, 0.51, 0.54, 0.57}` correspond to `tau in [10.631, 12.624]`, well past the 2D vertical-collapse startup phase so 2D Euler/SPH/FLIP enter the shallow-water Ritter regime within the `0.10` gate-displacement budget.
- **Pre-reflection validity**:
  - Rarefaction tail: `x_tail(t) = x0 - c0 * t`. At `t = 0.57 s`, `x_tail(0.57) = 0.017522 m > 0` (no left-wall reflection).
  - Dry-bed wetting front: `x_front(t) = x0 + 2 * c0 * t`. At `t = 0.57 s`, `x_front(0.57) = 0.774957 m < 0.94 m` (`0.165 m` clearance before the right wall).
- **Piecewise height profile (`t > 0`)**:
  - `h(x, t) = h0` for `x <= x_tail(t)`
  - `h(x, t) = (2 * c0 - (x - x0) / t)^2 / (9 * g)` for `x_tail(t) < x < x_front(t)`
  - `h(x, t) = 0` for `x >= x_front(t)`
- **Resolution mapping**: `coarse_resolution = 20` (`dx = h0 / 20 = 0.00100 m`, `940 x 50 = 47000` cells, `5400` SPH particles) and `fine_resolution = 22` (`dx = h0 / 22 = 0.00090909 m`, `1034 x 55 = 56870` cells, `6534` SPH particles). Both fit cleanly within `max_cells = 262144` and `max_particles = 65536`.
- **Norms & nonzero denominators**:
  - **Relative front displacement error**: `E_front(t) = |x_front_sim(t) - x_front_ref(t)| / (x_front_ref(t) - x0)`. Denominator `2 * c0 * t >= 0.42523 m > 0` across all scheduled times `t in {0.48, 0.51, 0.54, 0.57}` (strict un-diluted gate-displacement norm).
  - **Normalized height L1 error**: `E_h(t) = (sum_i |h_sim(x_i, t) - h_ref(x_i, t)|) / (sum_i h_ref(x_i, t))` over scheduled `x_i in {0.05, 0.10, ..., 0.90}`. Denominator `sum_i h_ref(x_i, t) > 0` identically.

### 2.2 Closed-Wall Liquid Tank (`tank.case`)

- Closed domain `[0, 0.40] x [0, 0.40]` m, initial liquid block `[0, 0.40] x [0, 0.25]` m, `rho0 = 1000.0 kg/m^3`.
- **SPH mass drift**: `|M(t) - M(0)| / M(0) <= mass_rel_tol` (`1e-6`), with `M(0) = 100.0 kg` (per unit depth).
- **FLIP occupied-volume drift**: `|V_grid(t) - V_grid(0)| / V_grid(0) <= mass_rel_tol` (`1e-6`), where `V_grid(t) = sum_c phi_c(t) * cell_vol` is reconstructed on the Eulerian grid via boundary-conserving P2G weights `w_c(x_p)` (`sum_c w_c(x_p) == 1`).

### 2.3 MAC Pressure Projection

- **Dimensionless divergence norm**: `dt * rms(div u) = dt * sqrt((1 / N_fluid) * sum_{c in fluid} (div u)_c^2) <= divergence_tol` (`1e-5`). Nonzero denominator `N_fluid >= 1`.
- **Linear solver relative residual**: `||r||_2 / ||b||_2 <= residual_tol` (`1e-6`) for `||b||_2 > 0`. When `||b||_2 == 0` (zero RHS), solver returns `iterations = 0`, `p = 0`, and absolute residual `0.0` without dividing by zero.

### 2.4 Manufactured Scalar Advection (`advection.csv`)

- Solid-body rotation around `(0.5, 0.5)` with `omega = 2.0 rad/s`: `u(x,y) = -2(y - 0.5)`, `v(x,y) = 2(x - 0.5)` (`div u = 0`).
- Initial field: `phi(x, y, 0) = exp(-((x - 0.30)^2 + (y - 0.50)^2) / (2 * 0.10^2))`.
- Exact solution: Gaussian rotated by `theta = omega * t` around `(0.5, 0.5)`.
- **Normalized L2 error**: `E_adv(t) = sqrt(sum_i (phi_sim(x_i, y_i, t) - phi_ref(x_i, y_i, t))^2) / sqrt(sum_i phi_ref(x_i, y_i, t)^2) <= advection_tol` (`0.02`), evaluated over the `5 x 5` interior grid `{0.20, 0.35, 0.50, 0.65, 0.80}^2` (`||phi_ref||_2 > 0`).

### 2.5 Beer-Lambert Slab Integral (`slab.csv`)

- Uniform medium with density `rho`, extinction `sigma`, ray path length `L`:
  `T = exp(-sigma * rho * L)`, `A = 1 - T`.
- **Normalized image error**: `max_channel |I_sim - I_ref| / max(1.0, I_ref) <= image_tol` (`0.02`) across non-empty slab cases; empty-miss and zero-density rays must equal background RGB `(bg_r, bg_g, bg_b)` identically (`0` error).

### 2.6 Toy Fire Reaction Balance (`fire.case`)

-Explicitly a **toy visual combustion model**, not predictive chemical kinetics:
  - Where `fuel > 0` and `temperature >= ignition_temp`: `d_fuel = min(burn_rate * fuel * dt, fuel)`.
  - `fuel_next = fuel - d_fuel`, `temp_next = temperature + heat_release * d_fuel`, `soot_next = density + soot_yield * d_fuel`.
  - Out-of-band `temp_next > temperature_max` or `soot_next > density_max` fails closed (`OutOfBand`) before committing state rather than silently clamping.
- Single-cell reference (`fuel0 = 1.0`, `temp0 = 600.0`, `dt = 0.05`, `burn_rate = 2.0`, `heat_release = 800.0`, `soot_yield = 0.5`): `d_fuel = 0.10`, `fuel1 = 0.90`, `temp1 = 680.0`, `soot1 = 0.05`.

## 3. Acceptance Budgets & Physical Bands Rationale

| Setting | Value | Rationale |
| --- | --- | --- |
| `front_rel_tol` | `0.10` | First-solver coarse engineering budget absorbing 2D particle/FLIP discretization and shallow-water hydrostatic discrepancy vs Ritter |
| `height_l1_tol` | `0.10` | Coarse L1 height budget matching `front_rel_tol` across both `coarse_resolution=20` and `fine_resolution=22` |
| `mass_rel_tol` | `1e-6` | Tight conservation budget permitting only `f64` summation/reconstruction rounding in closed tanks |
| `divergence_tol` | `1e-5` | Dimensionless `dt * rms(div u)` solver quality budget |
| `residual_tol` | `1e-6` | Relative PCG residual budget ensuring converged SPD pressure solve |
| `advection_tol` | `0.02` | Smooth rotational Gaussian L2 budget for second-order MacCormack/clamped advection |
| `image_tol` | `0.02` | Ray-marching discretization and 8-bit PPM quantization budget (`1/255 ~ 0.004`) |
| Subnormal rejection | `0 < |v| < f64::MIN_POSITIVE` | Rejects denormalized `f64` inputs (`~2.225e-308`) in configs, frames, and physical parameters to prevent precision collapse and division underflow; exact `0.0` is permitted where physically valid (e.g. `t = 0`, zero density/fuel) |
