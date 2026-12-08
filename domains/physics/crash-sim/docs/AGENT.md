# Agent interface

`crash-sim agent` lets an agent describe a scenario, run it headless, read the CSV evidence, and compare a run with reference data. One JSON-RPC 2.0 object per line on stdin, one object per line on stdout. Diagnostics and `--help` go to stderr. A closed stdout is an error (exit 1), not a panic.

```text
crash-sim agent            JSON-RPC methods
crash-sim agent --mcp      the same operations as MCP tools
```

Exit 0 when stdin closes. Exit 2 on a bad flag. A refused scenario or a failed comparison is a JSON-RPC error or a result verdict, and the process keeps reading.

## Methods

Every method takes a JSON object. Unknown keys are refused. Paths are relative to the process working directory, use `/`, and must not contain `..`, a drive prefix, or a secret file name (`.env`, `.env.*`, `.envrc`).

| Method | What it does |
| --- | --- |
| `scenario_describe` | Parse a scenario and return counts and a sha256. Does not step the solver. |
| `sim_run` | Run it with the symplectic Euler solver. |
| `results_read` | Summarise a result CSV the solver already wrote. |
| `compare_reference` | Compare an acceleration pulse with a `*.pulse.csv` reference. |
| `compare_runs` | Compare two result CSVs. |

`scenario_describe` and `sim_run` take exactly one of:

- `builtin`: `"cube"` (the default 8-node cube)
- `bsn`: the file text
- `path`: a relative `*.bsn` path
- `spec`: a node-beam body (materials, nodes, beams, groups, velocities, planes). Cars, welds, cuts and tets are not in the spec; pass a `.bsn` file for those.

`sim_run` also takes `duration`, `dt`, `substeps` and `gravity` (each defaults to `Config::default`). `drop_height` and `no_tilt` apply only to the builtin cube. `include_csv` and `include_events` default to false. A run of more than 20000 output steps is refused. The cube CSV keeps the four-column header `t,min_y,center_y,max_beam_strain`. A body CSV adds `broken_beams`. A body with wheels is refused, because `Sim::from_body` does not simulate wheels; the existing car commands still do.

A finished run has `ok: true`, `solver: "symplectic-euler"`, `csv_sha256` of the CSV bytes, and `first_contact_s` (`null` if nothing touched a plane). CSV text longer than 64 KiB is omitted (`csv_omitted: true`); the sha256 is still returned. `results_read` hashes the exact text it was given and sets `first_contact_known: false`, because a CSV does not record contact.

## Comparison

`compare_reference` reads `reference` (`*.pulse.csv`) and the sibling `.meta` when that file exists. `sim` is either `{"path": "...pulse.csv"}` or `{"dt", "t0", "accel"}` with `t0` defaulting to 0. The pulses must already share a time base, or the caller passes `resample_dt` and both are resampled onto the overlap with the existing `reference::resample_at`. Metrics are `pulse::delta_v`, `pulse::peak`, and, when requested, `pulse::duration` (`duration_threshold`) and `pulse::olc` (`v0_mps`, or `speed_kmh / 3.6` from the meta file). Peak time is `t0 + index * dt`. A missing sim duration or OLC counts as 0.

`filter` is always `"none"`. This path does not run the SAE J211 CFC filter, the crush profile, or the setup-mass check. Those stay on `crash-sim --pulse-report`. Static crush from the meta file is reported and `static_crush_scored` is false.

`margins` is optional. Keys are `dv`, `peak`, `peak_time_s`, `duration` and `olc`, each finite and `> 0`. Peak time is an absolute error in seconds. The others are relative: `(sim - reference) / reference`. `norm` is `|error| / margin`. A gated metric passes when the sim value is finite and `norm <= 1`. That is the pulse report's pass rule. The margin values are the caller's. This program does not store the Stage 6 margins and does not change them. With no margins, `verdict` is `unjudged` and `margin_source` is `none`.

`compare_runs` takes `left` and `right`, each `{csv}` or `{path}`. With no `tolerances`, the texts must be identical. With tolerances (`min_y`, `center_y`, `max_beam_strain`, each `>= 0`), those columns must lie within the absolute error. Sample times and `broken_beams` must match either way.

## MCP

`crash-sim agent --mcp` accepts protocol versions `2024-11-05`, `2025-03-26`, `2025-06-18` and `2025-11-25`. `initialize` is first. `tools/list` names the five methods. `tools/call` takes `name` and `arguments`. From `2025-06-18` a successful call also sets `structuredContent` to the same JSON object as the text. A tool failure is `isError: true`.

The Rust MCP SDK `rmcp` 3.12 is Apache-2.0 (some earlier files in that repository remain MIT; its documentation is CC-BY-4.0). It is not linked. It needs Rust 1.88 and tokio. This server is the stdio JSON-RPC shape on `serde_json` and `sha2` (both MIT OR Apache-2.0), which `cargo test --locked` already builds. No GPL or LGPL crate is added for this interface.

## Limits

| Limit | Value |
| --- | --- |
| Request line | 4 MiB |
| `.bsn` text | 2 MiB |
| Other files | 8 MiB |
| Output steps | 20000 |
| Spec nodes / beams | 512 / 2048 |
| Pulse samples | 50000 |
| Inlined CSV or canonical body | 64 KiB |

A line that is too long is discarded up to its newline, one error is written, and the next line is read.
