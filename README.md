# forge

The workload workspace from Broadsword's ADR 0004 (roadmap repo map), accepted 2026-11-22.

- `core/` : the shared core crates (math, data structures, job system, serialization, command/undo, plugin API, reflection, scene and data model, mesh kernel, numerics).
- `groups/<mode>/` : one folder of crates per mode (model, render, engine/physics, cad, ...). A group depends on core and never on another group.

`Cargo.toml` auto-discovers `core/*` and `groups/*/*` so adding a crate creates zero workspace-manifest merge conflicts. Shared interfaces land in `core/*` first.

Merge and scoped verification helpers (from the Broadsword root):
- `python -I scripts/forge_merge.py check-deps`
- `python -I scripts/forge_merge.py affected [--base <ref>] [--run]`
- `python -I scripts/forge_merge.py preflight [--base main] <branch...>`
- `python -I scripts/forge_merge.py merge-batch [--base main] [--verify] <branch...>`

crash-sim and render move in later (ADR 0004 F6), with their history kept. Until then no brief adds a path dependency between repos.
Build and test only through Broadsword: `broadsword build|test|check forge`.
