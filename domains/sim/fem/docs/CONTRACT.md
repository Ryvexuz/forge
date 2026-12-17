# Node 3.19 — FEM Solver Contract

1. Strict `std`-only crate under `projects/forge/groups/sim/fem` (ADR 0004 compliant).
2. Inventory parameters (`fem319_*`) strictly validated (`max_dofs`, positive finite tolerances).
3. Euler-Bernoulli beam & 3D linear tetrahedral meshes assemble global SPD systems cleanly in sparse CSR format.
4. Cantilever beam tip deflection matches analytical $\delta = PL^3/(3EI)$ within `< 1%`; 3D tet axial elongation matches $\Delta L = FL/(EA)$ within numerical tolerance.
5. Steady-state thermal conduction & consistent-mass inverse-power modal solver match analytical temperature and fundamental natural frequency references cleanly, failing closed on singular/unconstrained BCs or negative moduli.

## Unstructured tet meshes and 3D solid modal analysis (GAP2-08)

* `TetMesh::from_validated` builds a mesh from caller-supplied nodes and tets. It rejects empty meshes, nonfinite coordinates, out-of-range or repeated indices, degenerate or inverted tets (non-positive `tet_det6`), duplicate tets, unused nodes and non-manifold meshes: a face shared by more than two tets, an unbalanced boundary edge, or a node whose boundary faces form more than one fan. `structured_box` is unchanged.
* `msh_import` reads Gmsh ASCII 4.1 and 2.2 files in pure Rust; no external mesher is involved. Node tags map to 0-based indices in file order. 4-node tets are kept, while point, line and surface elements are skipped. Any other volume element type, binary files, unknown versions and malformed sections are rejected with line-numbered errors. Inverted tets are rejected by default. `MshImportOptions { reorient_inverted: true }` reorients them when the caller explicitly asks.
* `modal_3d_lowest_modes` upgrades the linear mesh to 10-node tets that share edge midpoints, which avoids linear-tet shear locking. It integrates stiffness and consistent mass exactly, removes the DOFs selected by the `fixed` predicate, and finds the lowest modes by subspace iteration on one faer sparse Cholesky factor of K. Unclamped models fail with an error.
* Evidence (`tests/unstructured.rs`): the L-bracket fixture (`tests/fixtures/l_bracket.msh`, generated deterministically and documented in `tests/fixtures/README.md`) imports with exact analytic volume. Inverted, degenerate and non-manifold inputs are rejected. With L/h = 10, the cantilever's fundamental bending frequency is within 5% of the Euler-Bernoulli value (measured 0.04%).
