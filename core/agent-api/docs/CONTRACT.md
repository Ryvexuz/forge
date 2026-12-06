# Node 5.3 — AI Agent Layer (`core/agent-api`)

`std`-only sandboxed public automation API sitting on `core/asset-db` and `core/live-link`:
- Policy-gated command dispatcher with per-session command/entity budgets and deterministic undo/replay logs
- Text-brief level builder translating natural-language briefs strictly through public API commands into verified playable levels
