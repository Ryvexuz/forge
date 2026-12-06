# Node 5.1 — Unified Asset Database (`core/asset-db`)

`std`-only Tier 0/Core unified asset store shared across studios:
- Content-addressed versioned records (`AssetId`, `version`, 64-bit FNV-1a hash, zero-copy `Arc<Vec<u8>>` payload sharing)
- Live pub/sub invalidation queues notifying subscribers (Game Engine, DCC, etc.) on texture/asset edits
- Cycle-checked asset dependency graph and transitive invalidation queries
- Canonical text `v1` -> `v2` schema migration
