# Node 5.1 — Unified Asset Database (`core/asset-db`)

`std`-only Tier 0/Core unified asset store shared across studios:
- Content-addressed versioned records (`AssetId`, `version`, 64-bit FNV-1a + SHA-256 digests, zero-copy `Arc<Vec<u8>>` payload sharing)
- Persistent on-disk content-addressed blob storage (`save_to_dir` / `load_from_dir`) with deterministic manifest, hex-named blob files, atomic write-temp+rename, and fail-closed FNV/SHA-256 verification on load
- Live pub/sub invalidation queues notifying subscribers (Game Engine, DCC, etc.) on texture/asset edits
- Cycle-checked asset dependency graph and transitive invalidation queries across `Texture`, `Mesh`, `Material`, `BrepPart`, and `Scene`
- Canonical text `v1` -> `v2` schema migration

## Saving a pinned source

Use `db.save_revision(dir, id)` to commit the entire store and capture an
`AssetRevision`. Keep the store reference and pin together in the owning
document. The pin binds the manifest body SHA-256 to the asset ID, URI, version,
kind, metadata and payload SHA-256. `format()` returns only the declared encoding.
The caller validates application-specific requirements such as dimensions and
color space. Identical copies of the same snapshot are interchangeable.

Each unique blob is verified or staged by digest before the temporary manifest
is synced and renamed. The rename publishes the revision. A failure before that
point can leave unreferenced blobs or temporary files, which readers ignore.
There is no fallback to partial files or a new database. A successful save
replaces the previous manifest in that directory. To retain old sessions, save
to a new directory and publish the session reference after all its files succeed.

`AssetDb::load_revision(dir, &pin)` returns a separate candidate after validating
the store and matching the complete binding. Only install it after validating
the rest of the session. An edit anywhere in the store invalidates the old pin.
Existing valid `bsdb-v1` stores still open through `load_from_dir`. Capture a pin
on their next explicit save. Unsupported schemas and zero IDs remain errors.
