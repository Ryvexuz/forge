# Automate a part with forge-model

Use `forge-model` to build a model from text, inspect its geometry and export
parts. For a Studio project, scene edits or a cross-studio workflow, start
with [Studio automation](../../desktop-studio/docs/automation.md).

## Build and measure a plate

Run in a writable directory with `forge-model` on your path. Windows installs
use `forge-model.exe`. Save this UTF-8 file as `plate.fmodel`.

```text
units mm
plate = box(24,15,4)
```

Create an empty output directory, then evaluate, measure and export. Each
command reads the source into a fresh model. The explicit faceted backend
makes the example usable without OCCT.

```sh
mkdir "plate output"
forge-model eval --brep-backend faceted plate.fmodel
forge-model inspect --brep-backend faceted --what part --part plate plate.fmodel
forge-model export --brep-backend faceted --format stl --part plate --out "plate output" plate.fmodel
```

Check the bounds `[[0,0,0],[24,15,4]]`, volume `1440` mm³, area `1032` mm²
and 12 triangles. Match `plate output/plate.stl` to the byte count and SHA-256
in the export result. For a binary STL with 12 triangles the size is 684 bytes.
The one-shot exporter expects an existing output folder. A later call can
replace an earlier file of the same name. Use a separate folder or a different
stem to keep both.

### Express changes

- A line or a `;` separates statements. A `#` starts a comment outside
  strings. Bind a value or part with `=`. A pipe passes the preceding result
  as the first argument, as in `raised = plate | move(0,0,8)`.
- Choose `mm`, `cm`, `m` or `in` for lengths. Inspect the reported millimetres
  after a units change. Use `--full` for more detail and
  `--check-interference` to request contact checks during evaluation.
- Strict evaluation is the default. If a statement fails, check the reported
  line, column, hint and `rolled_back`. With `--no-strict` a successful prefix
  can commit. Inspect the revision and history before resubmitting the suffix.
- Use `inspect --what kernel` to check the active B-rep engine and OCCT
  availability. With `--brep-backend auto` an absent SDK can select
  `faceted`. Request `occt` explicitly for work that requires OCCT. If its
  bridge is missing the operation can fail with `kernel_error`. Check the
  actual part's `backend` as well as `kernel`. A `brep` part can be faceted.

For selection and troubleshooting, `inspect --what topics` lists help topics.
Use `--what select --selector` with a selector, `--what features` or
`--what history` for the construction record, and `--what contacts`,
`--what lint`, `--what uv` or `--what print` for focused checks. Supply the
model file as the final argument. A single `-` reads the source from stdin.

## Keep a session for edits and undo

Run `forge-model serve --mcp --brep-backend faceted --grant scene_mutate --out "plate output"`.
Use a fresh output folder if you want to keep the first STL. A client writes
one JSON-RPC object per UTF-8 line to stdin, reads replies on stdout and
matches IDs. Wait for the initialize reply before sending the notification.
Notifications have no reply. Closing stdin ends the session.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"eval","arguments":{"code":"units mm\nplate=box(24,15,4)","expected_rev":0}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"inspect","arguments":{"what":"part","part":"plate"}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"tx","arguments":{"op":"undo","expected_rev":1}}}
{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"tx","arguments":{"op":"redo","expected_rev":2}}}
{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"export","arguments":{"part":"plate","format":"stl","name":"plate"}}}
```

The edit moves to revision 1. Undo removes `plate` at revision 2 and redo
restores it at revision 3. Supply `expected_rev` for edits and transaction
operations. If a response says `stale`, inspect the latest state first.
Use `tx` with `op` set to `status` to see the stacks and checkpoints.
Use `checkpoint` with a `name`, then `rollback` with that name to restore it.
`reset` starts over. The default session retains 64 undo states, 16 named
checkpoints and a log of up to 256 submitted entries. Keep source files to
recreate work after exit. Undo does not remove exported files.

### Grants and limits

`serve --mcp` alone starts read-only. `inspect` and `tx status` are read
operations. `eval`, changing history and exporting need `scene_mutate`.
An output root is also needed for files. Repeat `--deny TOOL` to disable
individual tools. A client cannot enlarge the startup grant. Query
`inspect` with `{"topic":"dsl"}` or `{"topic":"selectors"}` for syntax.

| Boundary | Limit |
| --- | --- |
| JSON-RPC line | 1 MiB |
| Model source | 256 KiB, 1,024 statements, parser depth 128 |
| Combined `eval` exports in `out` | 16 targets |
| Export `name` | 1–64 ASCII letters, digits, underscores or hyphens |

The DSL also limits values, profiles, holes and expansion. See the
[parser](../src/dsl/parser.rs), [evaluator](../src/eval.rs) and
[transaction implementation](../src/tx.rs) for the exact checks.

### Resolve a failed export

Choose `step`, `stl`, `dxf`, `png`, `3mf`, `obj`, `usda` or `usdz`.
For one assembly in 3MF, OBJ or USD, pass the literal `*` as the part
name. Quote it in a shell. STEP supports `ap203`, `ap214` and `ap242`.
Use `--views front,top,right,iso` for drawing views, and `--seam-angle`
and `--margin` for UV options. `eval --out` uses each part's default
format. `--render` adds `preview.png`.

Check both the JSON-RPC `error` and the tool result's `isError`. For example,
in one `eval` call, two identical `out` entries
`{"part":"plate","name":"plate","format":"stl"}` resolve to the same
filename. The call returns `path_rejected` before committing the model.
Give each destination a distinct name, including the reserved preview
destination when requesting a preview. If a write fails **after** the model
commits, the result can contain `ok: true` and an export error. Keep the
successful outputs, inspect the revision and retry just the failed export.
The [collision and late-failure cases](../tests/export_collisions.rs)
illustrate both outcomes.

## Choose asset providers explicitly

The fifth advertised tool, `asset_gen`, dispatches provider operations.
With no configuration the registry starts offline. Check the active
provider and fallback policy before submitting any prompt or source.
`--asset-gen-config PATH` takes precedence over `FORGE_ASSET_GEN_CONFIG`.
`FORGE_ASSET_GEN_PROVIDER` can override the selected provider. Treat config
files, endpoints, subprocesses and SDK paths as trusted local inputs.
Keep credentials out of configuration files, requests and saved transcripts.

`health` and `job_status` use the read scope. They can still invoke a
configured provider. Generating, editing, removing backgrounds, converting to
3D and cancelling jobs require `scene_mutate`. The direct `asset_*` aliases
and their matching operations are listed in the [tool definitions](../src/asset_gen_tools.rs).
Check provider identity on returned work. The [configuration reader](../src/asset_gen_config_cli.rs)
distinguishes strict operation, offline fallback and first-healthy fallback.
An offline or mock result cannot verify a configured external service.
