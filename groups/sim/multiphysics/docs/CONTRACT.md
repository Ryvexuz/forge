# Node 3.21 — Multiphysics Contract

1. Strict `std`-only crate under `projects/forge/groups/sim/multiphysics` (ADR 0004 compliant).
2. Inventory parameters (`mphys321_*`) validated strictly (`max_elems`, positive finite tolerances).
3. General Gauss-quadrature weak-form PDE solver assembles diffusion-reaction systems with Dirichlet/Neumann BCs and fails closed on singular constraints.
4. Coupled thermal-to-structural field solver reproduces exact free expansion ($\alpha L \Delta T$), constrained thermal stress ($-E\alpha\Delta T$), and Timoshenko bimetallic strip bending deflection within `< 1%`.
