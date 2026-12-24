# nodegraph

Start with [GraphDocument](src/document.rs) to edit a graph, reload its named
assets and evaluate an output. The document keeps the editing and evaluation
state together. [Document tests](tests/document.rs) exercise the public API.

## Workspace placement

The [nodegraph package](Cargo.toml) lives at `platform/nodegraph` in Forge.
It inherits Rust edition 2024 from the [workspace](../../Cargo.toml).
Its dependencies are Core's `foundation` and the `wasmi` interpreter.
Tests use `wasm-encoder` to build WebAssembly inputs.

- [value](src/value.rs) defines shared values and tags.
  [kind](src/kind.rs) describes ports, parameters, evaluation errors and
  registration. The [math and image implementations](src/kinds) implement
  `NodeKind`. [wasm_sandbox](src/wasm_sandbox.rs) handles WebAssembly nodes.
- [graph](src/graph.rs), [eval](src/eval.rs) and [format](src/format.rs)
  handle structure, evaluation and persistence. [subgraph](src/subgraph.rs)
  composes graphs. [linked](src/linked.rs) tracks nested asset revisions and
  reloads from the leaves up.
- [editor](src/editor.rs) applies commands and maintains undo and redo
  through [history](src/history.rs). [autolayout](src/autolayout.rs)
  arranges nodes. [view](src/view.rs) produces a draw list. The editor,
  history and view operate independently of concrete built-in kinds.

## Shared interfaces

`ValueType` has built-in tags and an open `Named(String)` tag for descriptions.
`Value` contains the built-in payloads. An `ImageBuf` carries data without
validating its dimensions, pixel layout or sample values. Ordinary
`PartialEq` uses Rust floating-point equality, so a NaN compares unequal to
itself. Cache comparisons have their own implementation in `value.rs`.

`NodeKind` supplies ordered port and parameter descriptions and evaluates
positional parameter and input slices. Concrete kinds check arguments and
report `NodeError::Evaluation` on failure. `KindRegistry` owns boxed
implementations, rejects duplicates while keeping the first registration
and reports unknown names explicitly.

## Build and test

With the launcher built, run these commands from the **Broadsword root**.
The launcher selects the `projects/forge` checkout. Cargo selects `nodegraph`
inside that workspace. To use a managed worktree, add `--task` and its
actual task ID between `forge` and `--`.

On Linux, run

```sh
./build/bin/broadsword run forge -- cargo build --locked -p nodegraph
./build/bin/broadsword run forge -- cargo check --locked -p nodegraph --all-targets
./build/bin/broadsword run forge -- cargo test --locked -p nodegraph
```

In Windows PowerShell, run

```powershell
.\build\bin\broadsword.exe run forge -- cargo build --locked -p nodegraph
.\build\bin\broadsword.exe run forge -- cargo check --locked -p nodegraph --all-targets
.\build\bin\broadsword.exe run forge -- cargo test --locked -p nodegraph
```

In a standalone **Forge checkout**, run the Cargo portion after `--` from
the directory containing the workspace manifest.

[Structure tests](tests/structure.rs) check the specific dependency
declarations allowed in this manifest, panic settings, and independence
from kind names in editor, history and view. The historical test name
`cargo_toml_has_no_dependencies` predates the entries above. The test's
narrow manifest reader rejects unsupported syntax. Its mutation cases
exercise extra dependencies and panic settings in memory.

## C ABI

The [header](include/nodegraph.h) and [Rust exports](src/capi.rs) define an
in-process version-1 C interface. Handles are generation-checked indices
into a process-wide table. Keep them on the thread that created them.
Built-in registries and last errors are per-thread. Zero indicates success
and negative `NG_ERR_*` values identify failures. Supply text as UTF-8 with
a byte length. Buffer size queries report the length without partially
copying the result.

The exports catch Rust panics when Rust uses unwinding. A build with
`panic=abort` cannot catch them. Foreign unwinds into Rust are outside the
interface contract. Supply valid, aligned allocations of the declared lengths
and non-overlapping output storage. [ABI tests](tests/capi.rs) exercise
the exports in process. They require neither a separately installed shared
library nor a C compiler.
