# forge

The consolidated Broadsword workload workspace under ADR 0005 (`docs/adr/0005-four-layer-dag-and-wrap-first.md` in the Broadsword repo), organized as a strict 4-layer acyclic dependency DAG (`core/*` -> `platform/*` -> `domains/<domain>/*` -> `host/*`):

- `core/` (Layer 0, 9 crates): shared core bedrock and data models (`foundation` L0 std-only zero-dep bedrock, `numerics`, `reflect`, `asset-db`, `mesh-kernel`, `adaptive-geom`, `scene`, `live-link`, `agent-api`). May depend only on `core/*` (acyclic).
- `platform/` (Layer 1, 10 crates): shared engine & platform services (`audio-device`, `color`, `editor-shell`, `gpu`, `mediaio`, `nodegraph`, `text`, `timeline`, `vector2d`, `window-input`). May depend on `core/*` and `platform/*` (acyclic).
- `domains/<domain>/` (Layer 2, 40 crates across 12 domains: `audio`, `cad`, `dev`, `eda`, `game`, `geo`, `image`, `media`, `model`, `physics`, `render`, `sim`): domain solvers and studios, including consolidated `domains/render/render` and `domains/physics/crash-sim`. May depend on `core/*`, `platform/*`, and `domains/<same-domain>/*` (acyclic); cross-domain dependencies are forbidden.
- `host/` (Layer 3, 2 crates): top-level studio applications (`studio-shell`, `desktop-studio`). May depend on `core/*`, `platform/*`, `domains/*/*`, and `host/*` (acyclic).

`Cargo.toml` auto-discovers `core/*`, `platform/*`, `domains/*/*`, and `host/*` (`61` workspace members).

Merge and scoped verification helpers (from the Broadsword root):
- `python -I scripts/forge_merge.py check-deps`
- `python -I scripts/forge_merge.py affected [--base <ref>] [--run]`
- `python -I scripts/forge_merge.py preflight [--base main] <branch...>`
- `python -I scripts/forge_merge.py merge-batch [--base main] [--verify] <branch...>`

Build and test only through Broadsword: `build/bin/broadsword.exe build|test|check forge` (or `broadsword run forge -- cargo ...`).
