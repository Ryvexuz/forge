# Node 5.1 — Unified Asset Database (`core/asset-db`)

`std`-only Tier 0/Core unified asset store shared across studios:
- Content-addressed versioned records (`AssetId`, `version`, 64-bit FNV-1a + SHA-256 digests, zero-copy `Arc<Vec<u8>>` payload sharing)
- Persistent on-disk content-addressed blob storage (`save_to_dir` / `load_from_dir`) with deterministic manifest, hex-named blob files, atomic write-temp+rename, and fail-closed FNV/SHA-256 verification on load
- Live pub/sub invalidation queues notifying subscribers (Game Engine, DCC, etc.) on texture/asset edits
- Cycle-checked asset dependency graph and transitive invalidation queries across `Texture`, `Mesh`, `Material`, `BrepPart`, and `Scene`
- Canonical text `v1` -> `v2` schema migration
