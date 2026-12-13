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

## Updating watched assets and derived data

`AssetWatcher::poll` reads changed files before publishing any database update.
If a read fails, retry the poll after fixing the source. A successful poll emits
one notification per affected asset per subscriber. A direct edit or deletion
takes precedence over a transitive invalidation in that batch. Earlier undrained
batches remain separate. Enable `verify_unchanged_mtime` for changes that may
preserve both file length and modification time.

Use `DerivedCache::get_or_compute` for work that can finish after another update.
The callback runs outside the cache lock. Multiple callbacks may compute the
same key. If another writer publishes that key first, its verified bytes win
and the late caller gets a hit. Call `invalidate_source` with the **old** digest
when retiring a source. It cancels outstanding misses even when it removes
zero entries. A cancelled computation with no replacement returns `InvalidKey`.
Explicit `put` and `put_streaming` remain unconditional writes.

Byte and streaming reads refresh under the cache lock. Metadata queries and
index exports describe the handle's last snapshot. An already returned stream
continues to refer to its verified blob. The cache index remains `bsdc-v1`.

Writers using this implementation hold a persistent `.lock.guard` file open
with an exclusive OS lock while they own the transient `.lock` marker. Leave
the guard file in place. Reserve empty `.pending.<source-sha256>.<pid>.<sequence>`
files for outstanding computations. Crashes can leave a ticket behind. New
work skips occupied names and invalidating that source retires its tickets.
