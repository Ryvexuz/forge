# Node 3.3 Binary Frame & Artifact Formats

Versioned binary contracts for cross-tool exchange without cross-repo Rust dependencies.
All multi-byte integers and IEEE-754 `f64` values are **little-endian**.
All floating-point values MUST be finite; `-0.0` is canonicalized to `+0.0` (`0x0000_0000_0000_0000`) on serialization.

## 1. Scalar Grid Frame (`F33G`, Version 1)

### Header (40 bytes)

| Offset | Size | Type | Field | Constraints |
| --- | --- | --- | --- | --- |
| 0 | 4 | `[u8; 4]` | `magic` | Exact bytes `b"F33G"` |
| 4 | 4 | `u32` | `version` | Exact value `1` |
| 8 | 4 | `u32` | `nx` | `> 0` |
| 12 | 4 | `u32` | `ny` | `> 0` |
| 16 | 4 | `u32` | `nz` | `> 0`; `nx * ny * nz <= max_cells` |
| 20 | 8 | `f64` | `spacing` | Finite, non-subnormal, `[spacing_min, spacing_max]` (meters) |
| 28 | 8 | `f64` | `time` | Finite, `>= 0.0`, non-subnormal if `> 0.0` (seconds) |
| 36 | 4 | `u32` | `channel` | `0=Density`, `1=Temperature`, `2=Fuel`, `3=Pressure`, `4=Divergence` |

### Payload (`8 * nx * ny * nz` bytes)

- Linear index: `idx = x + nx * (y + ny * z)` (`x` fastest, `z` slowest), cell center `( (x + 0.5)*spacing, (y + 0.5)*spacing, (z + 0.5)*spacing )`.
- Total frame size `40 + 8 * nx * ny * nz` MUST NOT exceed `max_frame_bytes`.
- Readers MUST reject truncated frames (`len < expected`) AND trailing unread bytes (`len > expected`).

## 2. Particle Frame (`F33P`, Version 1)

### Header (24 bytes)

| Offset | Size | Type | Field | Constraints |
| --- | --- | --- | --- | --- |
| 0 | 4 | `[u8; 4]` | `magic` | Exact bytes `b"F33P"` |
| 4 | 4 | `u32` | `version` | Exact value `1` |
| 8 | 4 | `u32` | `count` | `<= max_particles` |
| 12 | 4 | `u32` | `flags` | Must be `0` in version 1 |
| 16 | 8 | `f64` | `time` | Finite, `>= 0.0`, non-subnormal if `> 0.0` (seconds) |

### Payload (`64 * count` bytes)

Each particle record is 64 bytes (8 canonical LE `f64` values):

| Field Offset | Type | Field | Units / Constraints |
| --- | --- | --- | --- |
| 0 | `f64` | `x` | Position X (m), finite |
| 8 | `f64` | `y` | Position Y (m), finite |
| 16 | `f64` | `z` | Position Z (m), finite |
| 24 | `f64` | `vx` | Velocity X (m/s), finite |
| 32 | `f64` | `vy` | Velocity Y (m/s), finite |
| 40 | `f64` | `vz` | Velocity Z (m/s), finite |
| 48 | `f64` | `density` | Local fluid density (kg/m^3), finite `> 0.0` |
| 56 | `f64` | `mass` | Particle mass (kg), finite `> 0.0` |

Total frame size `24 + 64 * count` MUST NOT exceed `max_frame_bytes`.
Readers MUST reject truncated frames (`len < expected`) AND trailing unread bytes (`len > expected`).

## 3. Rendered Image Format (`PPM P6`)

- Binary Portable Pixmap (`P6\n<width> <height>\n255\n` followed by `3 * width * height` RGB bytes).
- Empty volume or missed rays emit the exact configured background RGB triplet `(bg_r, bg_g, bg_b)`.
- Frame size MUST NOT exceed `max_frame_bytes`; cumulative run output MUST NOT exceed `max_output_bytes`.
