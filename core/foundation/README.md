# foundation

Forge's [foundation package](Cargo.toml) lives in `core/foundation`. It uses
the Rust standard library and has no Cargo dependencies. The numbers below
are historical roadmap identifiers for the original Tier 0 modules.

- `0.2` Math library: `vec`, `mat`, `quat`, `transform`, `aabb`, `intersect`, `rng`
- `0.3` Data structures & memory: `slotmap`, `arena`, `spatial_hash`, `octree`, `bvh`, `bench`
- `0.4` Job system: `jobs` (`ThreadPool`, `parallel_for`, `parallel_reduce`, `TaskGraph`)
- `0.5` Serialization & asset format: `serial` (`Value`, `bstext 1`, `BSBN` binary, schema `MigrationRegistry`)
- `0.6` Command & undo system: `undo` (`Command`, `History` with merge, groups, and cap)
- `0.7` Plugin/module system: `plugin` (versioned C ABI host and `HotPlugin` reload)
- `0.9` Tracing & structured logging: `trace` (Chrome Trace Event JSON) and `log`

## Run the foundation tests

The paths above are relative to Forge. Start these commands one level above
`projects`, in the Broadsword checkout that owns the launcher in `build/bin`.
Select the `forge` project and the `foundation` Cargo package. The archived
foundation repository has a separate history.

On Linux, with the Broadsword launcher built, run

```sh
./build/bin/broadsword run forge -- cargo test --locked -p foundation
```

In Windows PowerShell, run

```powershell
.\build\bin\broadsword.exe run forge -- cargo test --locked -p foundation
```

For a standalone Forge checkout, the same package selection works from the
directory containing the [workspace manifest](../../Cargo.toml) with
`cargo test --locked -p foundation`. The integration targets include
[jobs](tests/jobs.rs), [schema migration](tests/serial_migrate.rs),
[history](tests/undo.rs) and [trace output](tests/trace.rs).
