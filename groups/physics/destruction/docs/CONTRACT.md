# Node 3.4 Destruction Contract (`projects/forge/groups/physics/destruction`)

## Scope & Architecture (ADR 0004)
- Home: `projects/forge/groups/physics/destruction` (`std`-only; `[dependencies]` and `[dev-dependencies]` empty).
- Exchanges rigid debris chunk meshes, mass/inertia properties, and weld/bolt joint graphs via explicit versioned records without cross-group crate imports.

## Numerical & Safety Invariants (`docs/nodes/3.4.md`)
- **3D Voronoi Partitioning (`voronoi.rs`):** Clips arbitrary convex polyhedra (boxes, translated walls) against half-space bisector planes of 3D Voronoi seed pairs (never an axis-aligned special case). Computes exact polyhedral volume, centroid, and diagonal + off-diagonal inertia tensor via signed tetrahedron integration around vertex 0 (verified `<= 1e-9` rel error against independent rational cell bounds).
- **Transactional Handoff (`handoff.rs`):** Replaces a fractured parent body with per-chunk rigid bodies atomically; any invalid chunk leaves the entire prior simulation state byte-identical. Preserves total linear and angular momentum within `destruct34_momentum_error = 1e-9`.
- **Weld/Bolt Joint Components (`joints.rs`):** Breaks any joint whose applied force `>= force_threshold` OR torque `>= torque_threshold`, retains unbroken joints inside connected components, and transfers component mass/inertia/momentum identically.
- **Deterministic Settling (`settle.rs`):** Fixed step `0.008333333333333333 s`, gravity `-9.81 m/s^2`, zero forced sleeping or body deletion; verifies speed `<= 0.01 m/s`, angular speed `<= 0.01 rad/s`, penetration `<= 0.001 m`, and drift `<= 0.001 m` across `240` consecutive observation steps, plus byte-identical canonical replay.
