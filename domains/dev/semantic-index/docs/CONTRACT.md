# Node 3.26 — Semantic Code Index (`groups/dev/semantic-index`)

`std`-only multi-file Rust and LL semantic index supporting cross-file go-to-definition, reference search, atomic collision-checked rename refactoring, and reachability-based dead-code analysis.

## Workspace rename

`RustWorkspaceIndex::plan_rename` renames a free function, a struct or a method, resolved by rust-analyzer. It runs build scripts and proc macros disabled, offline, within 45 seconds, and only for trusted workspaces.

Every identifier spelled like the old name must be accounted for: it is either edited as a use of the renamed item, or shown to mean something else. Otherwise the whole rename is refused with a reason (`PlanError::Refused`). That covers, for example, any use of the name in code a `cfg` disables, in a `macro_rules!` body or in a file no target compiles, a struct field shorthand, and a destination name already used anywhere. A trait method renames with its declaration and every impl. Comments and string literals are never edited, so doc examples can need a manual update.

The check is for the default features and `cfg(test)` on the platform it runs on. Code for another feature or platform that never spells the name, such as a `cfg`-gated glob import that changes what a call refers to, is not seen. Build those configurations before trusting a rename across them.

If rust-analyzer is missing or fails, the result is `PlanError::Unverified`. There is no automatic fallback. `plan_rename_syntax_only` matches by name, can propose unrelated locals and methods, and its plan reports `RenameVerification::SyntaxOnly`. Review every edit of such a plan.

It needs rust-analyzer and the standard library sources for the toolchain in use: `rustup component add rust-analyzer rust-src`. Without the sources, uses inside standard macros such as `assert_eq!` cannot be resolved, so those renames are refused.

A large workspace costs memory: the syntax index and rust-analyzer together. Planning reads available memory and refuses to start rust-analyzer when less is free than it expects to need plus 1 GiB, and stops it, and any index load made with `load_observed`, when less than 1 GiB is left. Cancelling, failing and dropping all end the analyzer's process tree. `PlanObserver::available_memory` is where the reading comes from. The symbol and call tables of `semantic_index` are built on first use, so a rename does not pay for them.

What the analyzer settings cost: cache priming and check-on-save are off, which loses nothing. Build scripts are off, so a `cfg` they set counts as disabled and a use under it refuses the rename. Proc macros are off, so a use that only expansion could explain refuses it. A `serde` path written as a string refuses it; other strings that a macro reads as code are not seen, so build after a rename.

`workspace_dead_code` lists what the compiler reports as unused across the Cargo workspace. It builds the workspace, so build scripts and proc macros run.
