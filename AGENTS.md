# Broadsword and Forge

## Working rules

- Fix the root cause. Never fake a test, stub behavior, weaken an assertion or skip it to get a pass.
- Keep needed source code, Git history and real assets. If you're unsure about deleting something, list it for Lazlo.
- Clean up stale builds, scratch and temp files, unused Windows executables, PowerShell scripts, paths and DLL copies, dead docs and duplicates. List removals in the commit message.
- Propose new rules, limits, gates or process files to Lazlo before adding them.
- Keep secrets out of Git, including `.env`, keys and credentials.
- Never link GPL code. Use LGPL libraries only unmodified and dynamically linked. Leave the outbound license choice to Lazlo.
- Keep LL, TEMPER, LARE, LGRM, WARTHOG and LAZARUS read-only. Their Linux location is to be confirmed.
- Push to the GitHub remotes as part of normal work. CI runs in the background. Don't wait for it.

## Project map

Broadsword's `crates/broadsword` runs builds and tests, manages worktrees, provides MCP tools and monitors disk space. Builds share `build/` with a 20 GB disk floor. Forge lives in the separate `projects/forge` repository. The old foundation, render and crash-sim repositories are archives.

Forge's local dependencies stay in the workspace and form an acyclic graph.

- **Core** (`core/*`) uses core. The foundation crate has no dependencies.
- **Platform** (`platform/*`) uses core and platform, including timeline.
- **Domains** (`domains/<domain>/*`) use core, platform and their own domain. Render, physics and game share interfaces through the lower layers.
- **Host** (`host/*`) can use all four layers. Desktop Studio brings the domains together.
