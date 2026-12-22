# forge

The consolidated Broadsword workload workspace under ADR 0005 (`docs/adr/0005-four-layer-dag-and-wrap-first.md` in the Broadsword repo), organized as a strict 4-layer acyclic dependency DAG (`core/*` -> `platform/*` -> `domains/<domain>/*` -> `host/*`):

- `core/` (Layer 0, 9 crates): shared core bedrock and data models (`foundation` L0 std-only zero-dep bedrock, `numerics`, `reflect`, `asset-db`, `mesh-kernel`, `adaptive-geom`, `scene`, `live-link`, `agent-api`). May depend only on `core/*` (acyclic).
- `platform/` (Layer 1, 10 crates): shared engine & platform services (`audio-device`, `color`, `editor-shell`, `gpu`, `mediaio`, `nodegraph`, `text`, `timeline`, `vector2d`, `window-input`). May depend on `core/*` and `platform/*` (acyclic).
- `domains/<domain>/` (Layer 2, 43 crates across 12 domains: `audio` 2, `cad` 5, `dev` 3, `eda` 1, `game` 3, `geo` 1, `image` 3, `media` 3, `model` 5, `physics` 7, `render` 4, `sim` 6): domain solvers and studios, including `domains/render/{adaptive-render,path-tracer,render,studio-render}` and modular `domains/physics/{crash-sim,crash-sim-core,crash-sim-io}` + `domains/game/crash-race` (note: `domains/model/sculpting` has package name `sculpt`). `host/desktop-studio` directly depends on 41 of the 43 domain crates; `domains/image/brush-engine` arrives transitively via `domains/image/raster`, and `domains/render/render` currently has no dependents in the workspace. May depend on `core/*`, `platform/*`, and `domains/<same-domain>/*` (acyclic); cross-domain dependencies are forbidden.
- `host/` (Layer 3, 2 crates):
  - `agent-model` (`agent_model`, bin `forge-model`): declarative `.fmodel` DSL, dual brep/mesh kernels, transactional rollback, compact spatial diffs, and five-tool MCP server (`eval`, `inspect`, `tx`, `export`, `asset_gen`).
  - `desktop-studio` (hosting `studio_shell`, bins `broadsword-studio`, `derby`, `heat`, `pass`, `sprint`, `crash-race-cli`): unified desktop studio application. Depends directly on all 9 `core/*`, all 10 `platform/*`, 41 `domains/*/*`, and `host/agent-model`.
  - May depend on `core/*`, `platform/*`, `domains/*/*`, and `host/*` (acyclic).

`Cargo.toml` auto-discovers `core/*`, `platform/*`, `domains/*/*`, and `host/*` (`64` workspace members). The workspace targets Rust `edition = "2024"` with `rust-version = "1.89"`, and `rust-toolchain.toml` pins Rust `1.100.0` with `rustfmt` and `clippy`.

Merge and scoped verification helpers (from the Broadsword root):
- `python -I scripts/forge_merge.py check-deps`
- `python -I scripts/forge_merge.py affected [--base <ref>] [--run]`
- `python -I scripts/forge_merge.py preflight [--base main] <branch...>`
- `python -I scripts/forge_merge.py merge-batch [--base main] [--verify] <branch...>`

## Build and test

Native SDK paths are configured in `forge.toml` (override with `FORGE_NATIVE_ROOT` or `FORGE_<LIB>_DIR`) and managed by `scripts/native_deps.py`.

Through Broadsword (from the Broadsword root; injects `FORGE_NATIVE_ROOT` and the shared `build/` target dir):
- Linux: `build/bin/broadsword build|test|check forge` (or `build/bin/broadsword run forge -- cargo ...`)
- Windows: `build\bin\broadsword.exe build|test|check forge` (or `build\bin\broadsword.exe run forge -- cargo ...`)

Workspace commands matching `.github/workflows/ci.yml`:
- Windows (`build-test`):
  - `cargo build --locked --workspace --all-targets`
  - `python -I -B scripts/test_check_native_suites.py -v`
  - `cargo test --locked --workspace --lib`
- Windows (`clippy-ratchet`):
  - `cargo clippy --locked --workspace --all-targets --message-format=json`
- Linux (`check-linux`):
  - `cargo check --locked --workspace --exclude desktop-studio --all-targets`
  - `cargo check --locked -p desktop-studio --lib --bins`
  - `FORGE_SDL3_DIR=<sdl-sdk-lib> cargo test --locked -p audio-device -j 4`

The full Windows build, workspace tests, and native integration suites run in `.github/workflows/nightly-full-suite.yml`.

For scoped local work, run `cargo check --locked -p <crate>` or `cargo test --locked -p <crate>` from the workspace root.
