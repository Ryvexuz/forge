# Node 5.2 — Live Link and Round-Trip (`core/live-link`)

`std`-only cross-mode `LiveDocument` bridge built directly on `core/asset-db`:
- Transfers parametric CAD parts through FEM structural/modal validation into Game Engine rigid bodies without losing mass, inertia tensor, material limits, or asset references
- Provides transactional snapshot/commit/rollback semantics for atomic cross-studio edits
