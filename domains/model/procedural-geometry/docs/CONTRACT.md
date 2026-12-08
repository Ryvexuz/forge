# Node 3.6 Procedural Geometry Contract (`projects/forge/groups/model/procedural-geometry`)

## Placement (ADR 0004)
- Home: `projects/forge/groups/model/procedural-geometry` (strict Rust `std` only; empty `[dependencies]` and `[dev-dependencies]`).
- Interchanges geometry cleanly as indexed face/vertex/attribute records without importing `groups/shell/nodegraph` or `core/mesh-kernel` cross-group internals directly when not needed, obeying ADR 0004.

## Graph & Asset Contract
- Typed DAG ports (`Mesh`, `Scalar`, `Integer`, `Tag`, `Expr`) with cycle rejection and stable node IDs (`u64`).
- Dirty evaluation tracks exact evaluated node IDs: mutating an upstream parameter only re-evaluates downstream consumers, never unchanged sibling branches.
- Per-face attribute scripting (`attribute.rs`): deterministic pure arithmetic + comparison DSL bounded by `max_script_fuel`, zero I/O/process/network capabilities.
- Versioned reusable assets (`schema = "pg_asset_v1"`): declare parameter IDs, types (`Float`, `Int`, `Tag`), numeric bounds, and default values; fresh-process instantiation isolates mutable state completely.
- Validation happens once at common constructors & public automation commands (`api.rs`); failures leave prior graph/asset bytes intact.
