# timeline

A dependency-free timeline skeleton for the forge workspace. This brief provides
plain data and a driver interface, not evaluation or editing implementations.

## Three layers

1. **Timeline data and operations:** `time`, `track`, `curve`, `edit`, and `format`
   describe time, tracks, interpolation, editing, and persistence. Only the time
   and track data types exist in this skeleton.
2. **Evaluation and domain drivers:** `driver` defines the caller-buffer
   evaluation contract; `anim`, `audio`, and `video` reserve domain integrations.
   No driver implementation exists yet.
3. **Playback and presentation integration:** `clock`, `view`, and `capi`
   reserve playback scheduling, the timeline view, and the C interface.
   These modules are documented stubs.

Time is stored as signed integer ticks at `254_016_000_000` ticks per second.
Rates, track identifiers, clip sources, keyframe values, and optional pairs of
interpolation handles are plain data. Construction does not validate them.
Conversions, rate validation, interpolation, and playback belong to later briefs.

## Build and test

From the Broadsword root, with Forge checked out at `projects/forge` and the
launcher installed at `build/bin/broadsword`, use Bash:

```bash
./build/bin/broadsword run forge -- cargo build --locked -p timeline
./build/bin/broadsword run forge -- cargo check --locked -p timeline --all-targets
./build/bin/broadsword run forge -- cargo test --locked -p timeline
```

To use a Broadsword task worktree, add `--task` and your task's ID before `--`.

The `structure_no_dependencies_and_no_absolute_paths` integration test reads the
manifest and every Rust, Python, C header, and Markdown source in this crate.
Its manifest checker deliberately accepts only the skeleton's single-line
manifest layout, with empty dependency tables, and fails closed on other table
forms. The source check forbids drive-letter paths and the legacy cross-repo
reference; only the structure test's own source is exempt from that text check,
so it can contain negative fixtures. A symlink manifest or symbolic links
encountered during source enumeration cause the test to fail.
