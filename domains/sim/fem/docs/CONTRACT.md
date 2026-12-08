# Node 3.19 — FEM Solver Contract

1. Strict `std`-only crate under `projects/forge/groups/sim/fem` (ADR 0004 compliant).
2. Inventory parameters (`fem319_*`) strictly validated (`max_dofs`, positive finite tolerances).
3. Euler-Bernoulli beam & 3D linear tetrahedral meshes assemble global SPD systems cleanly in sparse CSR format.
4. Cantilever beam tip deflection matches analytical $\delta = PL^3/(3EI)$ within `< 1%`; 3D tet axial elongation matches $\Delta L = FL/(EA)$ within numerical tolerance.
5. Steady-state thermal conduction & consistent-mass inverse-power modal solver match analytical temperature and fundamental natural frequency references cleanly, failing closed on singular/unconstrained BCs or negative moduli.
