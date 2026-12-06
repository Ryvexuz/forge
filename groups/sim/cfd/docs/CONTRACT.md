# Node 3.20 — CFD Solver Contract

1. Strict `std`-only crate under `projects/forge/groups/sim/cfd` (ADR 0004 compliant).
2. Inventory parameters (`cfd320_*`) strictly validated (`max_grid`, `sor_omega in (0, 2)`, positive tolerances).
3. Staggered 2D MAC grid Navier-Stokes projection enforces mass conservation `max(|div u|) <= div_tol` (`1e-5`).
4. Lid-driven cavity at `Re = 100` matches published Ghia, Ghia & Shin (1982) centerline velocity profile within `ghia_rms_tol` (`< 0.03`).
5. Channel Poiseuille flow reproduces exact parabolic velocity profile; `k-epsilon` turbulence enforces positivity of `k > 0`, `eps > 0`, and `nu_t = C_mu * k^2 / eps`.
6. Invalid Reynolds number, negative viscosity, oversized grid, or excessive CFL number fails closed before stepping.
