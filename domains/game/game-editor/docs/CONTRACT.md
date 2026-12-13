# Node 4.2 — Game Editor (`domains/game/game-editor`)

Editor APIs use `core/asset-db`, `core/live-link` and `domains/game/game-runtime`.
- Undo/redo scene hierarchy editor
- Isolated Play-In-Editor (PIE) simulation without mutating authored state
- Visual node script evaluator
- Prefab templates with persistent per-instance overrides
- Deterministic VFX particle emitter & spatial level-streaming zones

## Habit authoring and play

[The editor integration tests](../tests/habit.rs) build an original two-crystal trail from an empty `SceneEditor`. To make another level, use these steps.

1. Create one standalone spawn and at least one crystal with `create_node`. Use `set_instance_override` to set each node's `kind` to `spawn`, `crystal` or `prop`. Names do not determine roles. Coordinates are metres, with X and Z in ±46 and Y set to zero for terrain attachment. Only props have an authored yaw. Bind the spawn's `asset_id` to the live document's `textures://hero/painted_albedo.png` texture. The renderer expects tightly packed RGBA8 pixels with width, height and format metadata.
2. Choose a biome explicitly. Apply sculpt stamps on the flat 96 m field. The runtime builds the A* grid from terrain and placed obstacles. A blocked spawn or unreachable crystal prevents play. Blocked cells constrain player movement. No campaign, forest, drone or bonus pickup is inserted.
3. Create a `HabitProject` with `scene`, `name`, `sprint` and `output`. The sprint graph accepts numeric parameters `collected` and `total`. At a value of at least one the runner can use sprint input. For example, a single `Param("collected".into())` node at output zero unlocks sprint at the first pickup. Compilation evaluates every possible score, including zero, and checks disconnected operations. Cycles, out-of-range edges, invalid clamps, unknown parameters and nonfinite results are errors.
4. Use `save` and `load` for editable `.habit` snapshots. A temporary sibling file is synced before rename. The text format starts with `HABIT 1` and contains scene settings, placements, stamp records and ordered script operations. It preserves node IDs, mass and restitution metadata, brush settings and the hero reference. Gameplay uses the runner's built-in character physics. The snapshot excludes texture bytes and undo stacks. A loaded project starts a fresh undo history. Placement edits use `undo` and `redo`, and terrain uses `undo_sculpt` and `redo_sculpt`.
5. Call `start_pie(&mut document)`, pass controls to `step` at 60 Hz and use `render` for a BGRA8 frame. Inspect pickups through `game().score()`. Reset restores the authored layout. Restart the session to play new edits. The live texture remains bound while playing. A missing or malformed texture fails explicitly.

The authoring file supports at most 256 placements, 256 stamps, 1,024 operations and 1 MiB. Prefab links, hierarchy, other properties and arbitrary transforms are rejected. Standalone BSLEVEL export cannot preserve the script and texture binding. This workflow uses the editor API. Desktop controls and portable asset packaging are separate integration work.
