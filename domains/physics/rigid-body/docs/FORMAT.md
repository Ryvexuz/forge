# Node 3.1 File & Binary Formats

## 1. Canonical Replay Stream Format (`R31T`, Version 1)

All multi-byte integers and IEEE-754 `f64` bit patterns are **little-endian**.
Every `f64` MUST be finite (`NaN` and `±Inf` are rejected with `NonFinite`), and `-0.0` is canonicalized to `+0.0` (`0x0000_0000_0000_0000`) via `canonical_f64_bits`.

### Stream Header (written once at start of stream)
| Offset | Field | Type | Description |
| --- | --- | --- | --- |
| 0 | `magic` | `[u8; 4]` | Exact ASCII `b"R31T"` |
| 4 | `version` | `u32` LE | `1` (any other version fails with `UnknownVersion`) |
| 8 | `body_meta_count` | `u32` LE | Number of static/dynamic body metadata records, sorted by `id_raw` |
| 12.. | `body_meta` | `body_meta_count * 41 B` | Per body: `id_raw: u64` (8B), `kind: u8` (`0 = Static, 1 = Dynamic`), `mass: f64` (8B), `inertia_local: [f64; 3]` (24B) |

### Per-Step Frame (`~242 KB/step` for `stack1000`, `~1.74 GB < 2 GiB` over 7,200 steps)
1. `step: u64` (8B LE)
2. `body_count: u32` (4B LE), followed by `body_count` records sorted ascending by `id_raw` (`113 B` each):
   - `id_raw: u64` (8B): packed `(generation << 32) | index`
   - `active: u8` (1B): `0` or `1`
   - `pos: [f64; 3]` (24B): world center position
   - `quat: [f64; 4]` (32B): normalized `(w, x, y, z)` orientation
   - `lin_vel: [f64; 3]` (24B): world linear velocity
   - `ang_vel: [f64; 3]` (24B): world angular velocity
3. `manifold_count: u32` (4B LE), followed by `manifold_count` warm-start manifold caches sorted ascending by `(body_a_raw, body_b_raw)` (`17 + point_count * 28 B` each):
   - `body_a_raw: u64` (8B)
   - `body_b_raw: u64` (8B)
   - `point_count: u8` (1B, `0..=4`)
   - `points`: `point_count` records (`28 B` each): `feature_id: u32` (4B), `lambda_n: f64` (8B), `lambda_t1: f64` (8B), `lambda_t2: f64` (8B)
4. `joint_count: u32` (4B LE), followed by `joint_count` joint records sorted ascending by `joint_id` (`49 B` each):
   - `joint_id: u64` (8B)
   - `kind: u8` (`0 = Distance`, `1 = Hinge`)
   - `warm_impulses: [f64; 5]` (40B): cached impulse rows (`[row0, 0, 0, 0, 0]` for distance; `[p0, p1, p2, a0, a1]` for hinge)

Stream readers enforce bounded counts (`<= max_bodies`, `<= max_pairs`, `<= max_joints`) before allocation and reject truncated records or trailing unread bytes (`MalformedSyntax` / `ReplayMismatch`).

## 2. Text Fixture Formats (`tests/fixtures/*`)

All fixture files use strict `\n` (LF) line endings, `#` comments, `schema = 1`, `declared_cases = <nonzero>`, `provenance_id = "<id>"`, `units = "<units>"`, and `[section:name]` blocks with unique `key = value` entries.

- **Normal Convention**: `expected_normal` is a unit vector pointing from body A toward body B (for separated/touching GJK: `(closest_b - closest_a).normalized()`; for overlapping EPA: MTV direction pushing B away from A).
- `stack1000.scene`: procedural vertical column parameters (box count, half extent, mass, material, gravity, static plane, lattice origin/step).
- `rest.trace`: analytic resting trace specification plus verified sample checkpoints over settle + observe steps.
- `driven.scene` / `driven.inputs`: multi-body scene with free body, distance joint, hinge joint, and tick-ordered impulses.
- `broadphase.cases`: named AABB scenarios (disjoint, touching, negative coords, dense cluster, removal/reinsertion, static-static skip).
- `convex.ref`: rational-derived GJK/EPA cases (separated, touching, overlapping, symmetric, coplanar, degenerate).
- `dynamics.ref`: analytic free-fall, zero-g momentum conservation, 1D restitution, Coulomb friction, and static/driven joints.
- `invalid.cases`: hostile inputs matrix for parser, constructor, path, and step boundary validation.
