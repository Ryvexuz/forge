# Game runtime (Node 4.1)

The [game-runtime package](../Cargo.toml) lives in Forge's game domain at
`domains/game/game-runtime`. Its [broadsword-game binary](../src/bin/broadsword_game.rs)
runs independently of Desktop Studio. It uses Core's `adaptive-geom`,
`asset-db`, `foundation`, `live-link`, `reflect` and `scene`, Platform's
`animation-core`, `game-audio`, `game-physics`, `game-script`, `gpu`, `mediaio`,
`text` and `window-input`, and Platform's `audio-device` on Linux.

Version 2 levels with their own scripts, models and sounds are played by
[world](../src/world/mod.rs), which [WORLD.md](WORLD.md) describes. The rest of this
page is about the campaign and older levels.

## Runtime responsibilities

- Fixed-timestep simulation loop & physical body ingestion via `live-link`
- Live asset hot-reload subscriber updates from `asset-db`
- Grid/navmesh A* pathfinding and compact delta snapshot replication
- Self-contained, checksummed `BSWGAME1` bundle export and import through
  [GameRuntime](../src/lib.rs). The bundle stores a flat runtime snapshot
  including tick, gravity, navigation grid and entities.

## Renderers

Play in a window is drawn by the general renderer in
[gpu::scene](../../../../platform/gpu/src/scene/mod.rs).
[play::gpu](../src/play/gpu/mod.rs) only describes the level and the moving
things to it, so campaigns, `.bslevel` files, hot reload and exports need nothing
extra. The CPU renderer in [play.rs](../src/play.rs) draws the smoke and manifest
checks, the Studio preview, and play on machines without a usable GPU.

`--renderer auto|gpu|cpu` picks one. `auto` is the default and falls back to the CPU
with one message on standard error. `gpu` exits with an error instead.

[gpu_campaign_frames](../examples/gpu_campaign_frames.rs) writes the same stills as
[campaign_frames](../examples/campaign_frames.rs) through the GPU and prints what
they cost.

## Portable package verification

The [manifest loader](../src/manifest.rs) handles a separate Studio export.
From a directory with the game executable and the exported files, run
`./broadsword-game --manifest export_manifest.json --smoke-frames 60`
on Linux or
`.\broadsword-game.exe --manifest export_manifest.json --smoke-frames 60`
in PowerShell. Keep the referenced level, GLB, PNG and WAV together with
the manifest and the platform's runtime dependencies. This checks the
package and exercises a bounded simulation. Replace `--smoke-frames 60` with
`--play` to check the files and open the packaged level in a window. Test
interactive play and
installation on an isolated computer separately.
