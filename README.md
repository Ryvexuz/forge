# Forge

Forge is the Rust workspace for Broadsword Studio, the standalone players and the `forge-model` modeling tools. Start `broadsword-studio` to work in a window. For a first project, follow [the Linux or Windows launch instructions](host/desktop-studio/docs/first-project.md) to make an edit, save it and check that it reopens.

## Guides

| I want to… | Start here |
| --- | --- |
| Switch editors, try a background import and see the result | [Your first project](host/desktop-studio/docs/first-project.md) |
| Save, move, back up or recover work and locate a missing output | [Files and recovery](host/desktop-studio/docs/files-and-recovery.md) |
| Paint layers, inspect a model, record a take or export a cut from bound footage | [Art and media](host/desktop-studio/docs/art-and-media.md) |
| Edit a part, check a simulation, route a board, map terrain or play a level | [Engineering and play](host/desktop-studio/docs/engineering-and-play.md) |
| Run Studio scripts, use the command server or inspect a workflow | [Studio automation](host/desktop-studio/docs/automation.md) |
| Evaluate a `.fmodel` file, inspect geometry or serve the modeling tools | [Standalone modeling](host/agent-model/docs/automation.md) |

## Studio tabs and experimental features

The [nine Studio tabs](host/desktop-studio/src/studio_shell/studios.rs) share one project. The [script parser](host/desktop-studio/src/studio_shell/script.rs) accepts eleven mode names. For example, use `switch_mode engine` to reach the game view in Image. The four footer shortcuts **MODEL**, **PAINT**, **ENGINE** and **EDIT** lead to views in the same window.

| Tab | `switch_mode` names | What you can do | What to check |
| --- | --- | --- | --- |
| DCC | `model` | Open an OBJ or GLB and inspect the stage. | Imported geometry, the generated character and the stage have separate export paths. |
| IMAGE | `paint`, `engine` | Edit layers and material maps or paint the game runner. | Save the source layers as well as any flattened export. The runner is a preview. |
| CAD | `cad` | Work with a preset, an editable solid or a rail Study. | The quick exporters use the preset. Use the part command for its STEP file. Keep NC examples in simulation. |
| MEDIA | `media`, `edit` | Trim a cut, bind source files and deliver frames. | A viewport recording and a delivery from the cut use different sources. |
| AUDIO | `audio` | Edit a pattern or work with takes and a mix. | A pattern render omits recorded takes. Keep the take files and check the device. |
| SIM | `sim` | Compare a beam solve, inspect a mesh or run a notebook. | Read the units, load regions and refinement status. Stress and strength estimates need independent validation. |
| DEV | `dev` | Inspect a local workspace, edit files and run Cargo jobs. | Use a trusted checkout. Edits affect source files and jobs run project code. |
| EDA | `eda` | Route the header grid or author a board. | The grid and the board are separate documents. Footprints and thermal estimates are illustrative. |
| GEO | `geo` | Import elevation data, inspect its origin and edit terrain. | Save the level separately and keep the original raster and coordinate reference. |

The experimental [physics and crash demonstrations](host/desktop-studio/docs/engineering-and-play.md#read-the-physics-demonstrations) report results for specific scenarios. A matching replay verifies repeatability. Physical accuracy requires separate evidence. Check the recorded validation failures before interpreting a result.

## Launch a specific task

The commands below assume the required executables are on your search path. Examples use filenames from the linked guides. On Windows the binaries end in `.exe`. In PowerShell use `.\broadsword-studio.exe --help` from its directory. On Linux use `./broadsword-studio --help`. Keep sibling programs and runtime libraries together.

| Command | Result |
| --- | --- |
| `broadsword-studio --session desk.bssession` | Open a project. Keep companion files and any separately saved documents with it. |
| `broadsword-studio --glb scene.glb` | Inspect geometry. Use `--obj scene.obj` for OBJ. `--assets folder` selects a directory to watch. |
| `broadsword-studio --script edit.bs` | Run a trusted text script in a new process. Add `--session desk.bssession` to load a project first. A script can save changes. |
| `broadsword-studio --engineering rail.bs --headless` | Inspect a binary rail Study. A `.bseng` text profile is another supported input. |
| `broadsword-studio --notebook case.book` | Open a local Matrix Lang notebook in Sim. |
| `broadsword-studio --cut cut-folder` | Edit a Glass Orchard cut. See [the expected input files](host/desktop-studio/docs/art-and-media.md#bind-picture-and-sound-to-a-cut). |
| `broadsword-studio --mix tracks.daw` | Edit an insert-free four-strip recording offline. |
| `broadsword-studio --debug-rust program source.rs` | Inspect source in a read-only preview. **Break + Run** executes the chosen program through LLDB. Use a trusted executable. |
| `broadsword-studio --level crossing.bslevel --play` | Preview a level in Studio. Use `broadsword-game --level crossing.bslevel` for standalone controls and collisions. |
| `broadsword-studio --level crossing.bslevel --package-game crossing-game` | Write a folder with a finite automatic playtest. Read [what its launcher verifies](host/desktop-studio/docs/engineering-and-play.md#move-and-check-a-generic-package). |
| `broadsword-studio --trails trail-folder` | Open the Habit editor. Use [the separate Habit player](host/desktop-studio/docs/engineering-and-play.md#verify-the-standalone-player) to verify or play an exported trail. |
| `crash-race-cli` with [race arguments](host/desktop-studio/docs/engineering-and-play.md#compare-a-timed-drive-and-a-two-car-run) | Drive a scripted car or compare two local runners. The `--shell` menu is also available as `crash-shell --shell` with the same arguments. |
| `broadsword-studio --agent --mcp` | Serve Studio commands over standard input and output. See `broadsword-studio --agent --help` for grants and optional model tools. |
| `forge-model serve --mcp` | Serve the standalone modeling tools in their own session. For one-shot evaluation and export see `forge-model --help`. |

Both MCP servers default to read-only access. A server's grants, working state and output directory belong to that process. The command palette operates in the current Studio window. A separately launched script has its own project state.

## Inspect the twelve-file sample bundle

Run `broadsword-studio --export-deliverables samples` with a fresh destination. **Reusing the folder can replace files with matching names.** The default example uses demo paint. Add `--session desk.bssession` to supply saved settings and artwork. This command exercises seven editors. For a project backup, follow [the file checklist](host/desktop-studio/docs/files-and-recovery.md#back-up-and-resolve-a-conflict).

| Folder | Files | Source |
| --- | --- | --- |
| `4.3-dcc` | `hero_character.glb` | Generated character with the exported paint embedded |
| `4.4-image` | `hero_albedo.png` | Paint canvas with any active image layers composited |
| `4.5-cad` | `<part>.step`, `<part>.stl`, `<part>.nc` | CAD preset and its sample toolpath |
| `4.6-media` | `master.edl`, `reel_master.mp4` | Clip list for the EDL. The MP4 records 30 viewport frames at 15 fps with pattern audio. |
| `4.7-audio` | `track_01_master.wav` | Four-beat pattern |
| `4.10-eda` | `ctrl_board.gbr`, `ctrl_board.drl` | Grid board copper and drill data |
| `4.11-geo` | `<preset>_map.svg`, `geo_terrain.bslevel` | Geo preset contours and terrain |

The [bundle exporter](host/desktop-studio/src/app/exports/portfolio.rs) keeps imported meshes, recorded takes, authored PCB documents and the source raster separate. Use the corresponding editor for those exports. The MP4 needs the staged LGPL FFmpeg runtime and tools. If Studio stops during a replacement, keep any `.bridge.publish-*.tmp/backup` folder and check the files before retrying. See [how the exporter restores earlier files](host/desktop-studio/src/bridge_support.rs).

## Runtime files

Linux windowing uses SDL3. Its [Linux loader](platform/window-input/src/linux/sdl3/discovery.rs) accepts `FORGE_SDL3_DIR` as the absolute directory containing `libSDL3.so.0`. Recording and monitoring need working audio devices. Keep `broadsword-game` beside Studio for game launches and packages, and `habit-player` for trail export.

Native features depend on the installed SDKs. Editable CAD parts need Open CASCADE and its bridge. GeoTIFF import needs GDAL, PROJ and their data files. Rust debugging uses LLDB DAP. Media encoding and verification can need both FFmpeg libraries and the `ffmpeg` and `ffprobe` executables. The [native manifest](native/manifest.toml) and [SDK utility](scripts/native_deps.py) describe package contents and platform support. For an SDK tree outside Forge, set `FORGE_NATIVE_ROOT` to its root. The [Forge locator](core/foundation/src/native.rs) checks per-library overrides such as `FORGE_FFMPEG_DIR` first. Those values must be relative to the discovered root. See [forge.toml](forge.toml) for workspace defaults.

## Workspace and builds

[Cargo.toml](Cargo.toml) discovers **64 members**. Workspace packages declare Rust edition 2024 and `rust-version = "1.89"`. [rust-toolchain.toml](rust-toolchain.toml) pins Rust 1.100.0 with Clippy and rustfmt.

The four layers form an acyclic dependency graph. ADR 0005 is in the separate Broadsword repository at `docs/adr/0005-four-layer-dag-and-wrap-first.md`.

| Layer | Members | Local dependency scope |
| --- | ---: | --- |
| `core/*` | 11 | Core alone. `foundation` has no dependencies. |
| `platform/*` | 11 | Core and platform, including `timeline` |
| `domains/*/*` | 42 | Core, platform and crates in the same domain |
| `host/*` | 2 | All four layers |

- Core contains `foundation`, `numerics`, `reflect`, `asset-db`, `mesh-kernel`, `adaptive-geom`, `scene`, `live-link`, `agent-api`, `threads` and `profiler`.
- Platform contains `animation-core`, `audio-device`, `color`, `editor-shell`, `gpu`, `mediaio`, `nodegraph`, `text`, `timeline`, `vector2d` and `window-input`.
- The twelve domains are audio (2), CAD (5), dev (3), EDA (1), game (3), Geo (1), image (3), media (3), model (4), physics (7), render (4) and Sim (6). The package in `domains/model/sculpting` is `sculpt`. Physics owns `crash-sim`, `crash-sim-core` and `crash-sim-io`. Game owns `crash-race`.
- [agent-model](host/agent-model/Cargo.toml) builds `forge-model`. Its [five MCP tools](host/agent-model/src/mcp.rs) are `eval`, `inspect`, `tx`, `export` and `asset_gen`.
- [desktop-studio](host/desktop-studio/Cargo.toml) builds `broadsword-studio`, `crash-race-cli`, `sprint`, `pass`, `heat` and `derby`. It depends directly on all nine core crates, all eleven platform crates, 40 domain crates and `agent-model`. `brush-engine` comes through `raster`. No workspace crate depends on `domains/render/render`.

From this Forge root, `cargo check --locked -p desktop-studio --lib --bins` checks the Studio library and binaries. `cargo test --locked -p foundation` runs one core package's tests.

If you use Broadsword, run the launcher from the **Broadsword root** with Forge checked out at `projects/forge`. The launcher supplies a shared `build/` target and native root. Substitute `build` or `test` for `check` to run those jobs. These commands need an already installed launcher at `build/bin`. A Forge checkout does not provide one. The Cargo commands above do not use it.

| Shell | Check Forge | Run a scoped check |
| --- | --- | --- |
| Bash | `./build/bin/broadsword check forge` | `./build/bin/broadsword run forge -- cargo check --locked -p foundation` |
| PowerShell | `.\build\bin\broadsword.exe check forge` | `.\build\bin\broadsword.exe run forge -- cargo check --locked -p foundation` |

Broadsword also provides `python -I scripts/forge_merge.py check-deps` to inspect dependencies and `python -I scripts/forge_merge.py affected` to list affected packages. See `python -I scripts/forge_merge.py --help` for base selection, preflight, merge batches and scoped verification.

## Continuous integration

The workflow files specify the exact commands, test selection, skip lists and warning limits.

- [Push and pull request CI](.github/workflows/ci.yml) targets `main`. Windows builds all targets, runs the [native suite checker tests](scripts/test_check_native_suites.py), library tests and selected integration targets, and runs the Clippy check. Linux checks the workspace's other packages with all targets and checks the Studio library and binaries. It exercises SDL3 audio, library tests with the listed FFmpeg exclusions and the selected integration targets.
- [Full Windows suite](.github/workflows/nightly-full-suite.yml) runs on schedule and by manual dispatch. It runs workspace tests through [the native suite checker](scripts/check_native_suites.py), which checks the required native suites for skips.
