# Automate a Studio project

For a script that edits a project or repeats a known sequence of commands, use
`broadsword-studio --script`. Use `--agent` when a client needs to discover
tools, choose grants, inspect replies and keep a session open. To model and
export parts outside Studio, follow the [forge-model
guide](../../agent-model/docs/automation.md). Windows executables use the
`.exe` suffix.

## Save, close and verify a project

Start in an empty writable folder. Put `broadsword-studio` on your path and
save the following three lines as `level.bs` in UTF-8.

```text
set_biome volcanic
save_session "my level.bssession"
query biome
```

Run `broadsword-studio --script level.bs`. Expect `script_ok` and
`biome=volcanic`. Check that `my level.bssession` exists. To check the saved
copy in a new process, save these lines as `verify.bs` and run
`broadsword-studio --script verify.bs`.

```text
load_session "my level.bssession"
query biome
```

Look for `biome=volcanic` again. Keep the original and its assets together
before editing a valued project. See [files and recovery](files-and-recovery.md)
for what a session can restore. A script stops on error. Earlier writes can
remain. The agent's output root and grants apply to the agent session.
A local script runs with the file access of the account launching it.

### Quote paths at the right layer

- In a script, start a quoted token with a single or double quote. Leave
  whitespace after the closing quote. A `#` at the start of a token begins a
  comment. Inside a quoted token or a URI such as `asset://a#b` it is data.
- Single quotes preserve backslashes. In double quotes, a backslash normally
  survives. Just before a double quote, each pair becomes one backslash and
  one leftover backslash makes the quote literal. Write `'C:\my work\'`
  or `"C:\my work\\"` for a Windows directory with a trailing separator.
- Free text at the end of `create_asset`, `build_level`, `media_mograph` and
  `asset_gen_generate` keeps literal quotes and `#`. Avoid trailing comments
  on these lines. Some Study, board and model commands also take the rest
  of a line as their path.
- In a tool call, send each argument as one JSON string. Escape quotes and
  backslashes according to JSON. Do not add script quotes around the contents
  of a string. Workflow manifests have tighter argument rules.

## Talk to the Studio process

Create an empty subdirectory called `owned root`. From its parent start
`broadsword-studio --agent --mcp --grant scene_mutate --out "owned root" --max-commands 6`.
The process reads one JSON-RPC 2.0 message per UTF-8 line on stdin. Keep
each line within 1 MiB. Read replies from stdout and match by ID. It opens
no listening socket.

Send the first request, wait for its reply and then send the notification.
There is no reply to the notification. The example asks for the tool list,
edits the scene, saves beneath the granted directory and reopens the result.

```jsonl
{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"level-check","version":"1"}}}
{"jsonrpc":"2.0","method":"notifications/initialized"}
{"jsonrpc":"2.0","id":2,"method":"tools/list"}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"studio.run_verb","arguments":{"verb":"set_biome","args":["volcanic"]}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"studio.run_verb","arguments":{"verb":"query","args":["biome"]}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"studio.save_project","arguments":{"path":"little project.bssession"}}}
{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"studio.open_project","arguments":{"path":"little project.bssession"}}}
{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"studio.run_verb","arguments":{"verb":"query","args":["biome"]}}}
```

Expect `volcanic` in the replies for 4 and 7. Check the returned project
path and `unsaved` flag as well as the file in `owned root`. Close stdin
to end the session. Without `--mcp`, the tool name itself is the JSON-RPC
method and the tool arguments are its `params`.

### Choose access before starting

Start with `broadsword-studio --agent --help`. A session begins with
`read_only`. Repeat `--grant` or use a comma-separated list to add scopes.
A client cannot grant itself more access. Use a dedicated folder you control
and put project inputs and their referenced files inside it.

| Operation | What the client needs |
| --- | --- |
| Inspect and discover | `studio.capabilities` reports grants and budgets. Ask `studio.run_verb` for `help` or `query`. Tool discovery alone does not authorize an edit. |
| Open, edit or save | Grant `scene_mutate` and set `--out`. A view change can count as an edit. Give project tools a relative path within the folder. Save before requesting work that writes beside the project. |
| Build or replay a Habit level | `habit.build_level` takes `brief` and a fresh `name`, checks the route and saves `level.bslevel` and `level.habit` below that name. `habit.playtest_level` checks and replays an existing level by name with read access. |
| Invoke a capability | Ask `studio.capabilities` for its declared scope, which can include `compute`. Send `capability_id`, `action` and any `backend_id`, `params` or `dry_run` through `capability.invoke`. A dry run still needs the scope and a successful invocation costs one command. |
| Reach external effects | Some verbs that use a device, plugin or network require `destructive`. Check the specific verb and any provider configuration first. An output folder cannot isolate an external process or service. |
| Model a part in memory | `--model-tools` adds `model.eval`, `model.inspect`, `model.tx` and `model.export`. Model operations have a separate in-memory history. A modeled part does not automatically become the Studio scene. Look under `agent-model` in the output root for exported files. |

With only `--out "owned root"` and no mutation grant, `query biome` still
works. `help set_biome` reports an unavailable verb, and `set_biome` itself
is denied. Use repeated `--deny` options for a tool, capability or registered
verb. Denying `fluid_sim_bridge` also blocks its alias `sim_fluid`.
With model tools enabled, `--deny model.export` also blocks a
`model.eval` call that would write a preview or export. A deny takes
precedence over a grant.

The initial limits are 128 commands and 64 entities. Set `--max-commands`
and `--max-entities` at launch. Regular read-only Studio verbs cost no
commands. A mutating verb can cost a command even if it later fails. A
Habit build uses its plan's command count. Read the tool reply and check
the remaining budget before retrying.

### Recover from a failed request

Check both a JSON-RPC `error` and an MCP tool result with `isError: true`.
For a malformed line (`-32700`), correct the JSON and send a fresh line.
For `-32003`, finish initialization first. For `-32001`, check the scope,
deny list, destination and source references. For `-32002`, check remaining
credits and the requested work. Restarting discards in-memory changes.
Inspect files and the active project before resending anything that writes.

## Run a workflow and check what actually changed

A `forge.workflow.v1` manifest lists up to 64 steps in at most 256 KiB.
Each step names a studio, a registered verb and its argument list.
Use `depends_on` for prerequisite step IDs and `produces` for expected
database URIs. Keep individual arguments free of whitespace. For a path with
spaces use a direct tool call where supported. Do not nest workflows.

Save the following as `run.json` inside a new `owned root`. This example
deliberately asks for an output before the project has a destination.

```json
{
  "schema": "forge.workflow.v1",
  "name": "edits",
  "steps": [
    {"id": "edit", "studio": "dcc", "verb": "set_biome", "args": ["volcanic"], "depends_on": [], "produces": []},
    {"id": "simulate", "studio": "dcc", "verb": "sim_fluid", "args": ["case"], "depends_on": ["edit"], "produces": []}
  ]
}
```

Start a **fresh, unsaved** agent with the same mutation grant and folder
used above. Send the initialization, notification and list messages again,
then these two requests.

```jsonl
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"studio.run_workflow","arguments":{"manifest":"run.json"}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"studio.run_verb","arguments":{"verb":"query","args":["biome"]}}}
```

The first step edits the scene. The fluid command needs a saved project
and fails during preparation. Expect `attempted=2 ran=1 charged=1` and
`volcanic`. Save with `studio.save_project` before trying the simulation
again. Review the effects already present before replaying any earlier
steps.

For the permission check, close that process and start a fresh one with
`--deny fluid_sim_bridge` added. Repeat the same messages. Authorization
checks every step before the first edit, including aliases. Expect
`-32001` and the starting biome, `alpine`.

A successful verb can still be followed by a missing declared output.
Check the workflow status and the observations for new, changed, unchanged,
removed or missing records. An existing record can satisfy an output
declaration. Compare the file bytes and dependency versions separately.
The [failure tests](../tests/agent/agent_workflow_effects.rs) also cover a failed
retry with previously created records.

### Inspect a built-in example from a script

In another empty working folder save this as `catalog.bs`. Run
`broadsword-studio --script catalog.bs`.

```text
project_save_as bench.bssession
workflow_catalog pack cad_to_fem_and_bom
workflow_inspect bench_artifacts/catalog/pack.workflow.json
```

Open `pack.catalog.json`, `pack.validation.json` and `pack.workflow.json`
in `bench_artifacts/catalog`. Expect four recipes and four steps in the
selected manifest. Inspect the literal arguments, order and declared URIs
before executing it. Choose a fresh stem for another recipe.

Use `workflow_run <manifest.json>` for a local run.
`workflow_run_cached <manifest.json> <journal.json>` can skip steps with
matching successful journal entries, including after a partially successful
run. A cache hit does not recreate deleted files or restore an empty
database. Verify those prerequisites or run without the old journal.
`workflow_schedule <schedule.json>` expects a schedule file. Cached runs and schedules are local script operations. For the
agent use `studio.run_workflow`.

### What the four recipes share

The catalog compiler carries step arguments, dependency order and output
declarations into the manifest. Editing a catalog input description can
change the catalog hash without rewriting those arguments. Treat each
recipe as an ordered example. To check whether an edit reaches a later
operation, change one physical input and compare the downstream records.

| Recipe | Ordered operations | Observations from the single-input checks |
| --- | --- | --- |
| `cad_to_fem_and_bom` | Plate and machining, assembly and bill of materials, structural study, matrix sweep | Increasing plate width from 120 to 160 changed STEP and G-code. Changing the load from 250 to 400 changed the structural report. The width change did not update that report. |
| `pcb_thermal_verification` | Enclosure plate, assembly, board thermal run, field study | Widening the enclosure from 100 to 120 changed its STEP record. Changing board power from 3.5 to 4.0 changed the thermal manifest. The downstream field study showed no matching change. |
| `terrain_to_delivery` | Terrain, levels of detail, material, turntable, color sheet, graphics, audio cues, master and delivery | Reducing terrain resolution from 64 to 48 changed the terrain OBJ. A separate elevation change left the declared records unchanged. Neither check established that the delivery consumed the changed terrain. |
| `game_asset_lineage` | Character, levels of detail, material, game and lineage report | Changing character height changed the lineage evidence. The game payload stayed the same. Inspect the actual report and the database independently. |

These comparisons are specific to the tested inputs. See the
[recipe comparisons](../tests/agent/recipe_dataflow.rs) and
[binding tests](../../agent-model/tests/workflow_bindings.rs) for the
measurements and controls.
