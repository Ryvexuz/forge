# foundation

Tier 0 std-only core library for Broadsword (nodes `0.2`–`0.7` and `0.9`):

- `0.2` Math library: `vec`, `mat`, `quat`, `transform`, `aabb`, `intersect`, `rng`
- `0.3` Data structures & memory: `slotmap`, `arena`, `spatial_hash`, `octree`, `bvh`, `bench`
- `0.4` Job system: `jobs` (`ThreadPool`, `parallel_for`, `parallel_reduce`, `TaskGraph`)
- `0.5` Serialization & asset format: `serial` (`Value`, `bstext 1`, `BSBN` binary, schema `MigrationRegistry`)
- `0.6` Command & undo system: `undo` (`Command`, `History` with merge, groups, and cap)
- `0.7` Plugin/module system: `plugin` (versioned C ABI host and `HotPlugin` reload)
- `0.9` Tracing & structured logging: `trace` (Chrome Trace Event JSON) and `log`

Build and test through Broadsword from the repo root:

```powershell
.\build\bin\broadsword.exe test foundation
```
