# Game runtime (Node 4.1)

The [game-runtime package](../Cargo.toml) lives in Forge's game domain at
`domains/game/game-runtime`. Its [broadsword-game binary](../src/bin/broadsword_game.rs)
runs independently of Desktop Studio. It uses Core's `adaptive-geom`,
`asset-db`, `foundation` and `live-link`, Platform's `mediaio` and
`window-input`, and Platform's `audio-device` on Linux.

## Runtime responsibilities

- Fixed-timestep simulation loop & physical body ingestion via `live-link`
- Live asset hot-reload subscriber updates from `asset-db`
- Grid/navmesh A* pathfinding and compact delta snapshot replication
- Self-contained, checksummed `BSWGAME1` bundle export and import through
  [GameRuntime](../src/lib.rs). The bundle stores a flat runtime snapshot
  including tick, gravity, navigation grid and entities.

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
