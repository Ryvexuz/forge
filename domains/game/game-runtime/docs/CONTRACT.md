# Node 4.1 — Game Runtime (`groups/game/game-runtime`)

Stand-alone playable runtime built on `core/asset-db` and `core/live-link`:
- Fixed-timestep simulation loop & physical body ingestion via `live-link`
- Live asset hot-reload subscriber updates from `asset-db`
- Grid/navmesh A* pathfinding and compact delta snapshot replication
- Self-contained checksummed binary bundle export/import runnable cleanly on an isolated PC
