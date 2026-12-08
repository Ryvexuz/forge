# Audio DSP Session Text Format (`format=1`)

## Overview

`audio-dsp` persists offline sessions in a plain-text, line-oriented format using UTF-8 encoding and LF (`\n`) line endings. Carriage returns (`\r`) are rejected on parse, and serialization always emits LF (`\n`) endings so round-trips are byte-identical.

## Header

Line 1 MUST be the format version header:

```text
format=1
```

- Missing or malformed headers return `DspError::FormatError`.
- Any integer version other than `1` (for example `format=2`) returns `DspError::UnsupportedFormatVersion(version)`.

## Records

Fields are separated by a single ASCII space (`' '`). Floating-point numbers are serialized with six fractional digits (`{:.6}`). Names and parameter identifiers must be non-empty and must not contain spaces, tabs, `\r`, or `\n`.

1. **Track**
   ```text
   track <id> <name> gain=<f> pan=<f>
   ```
   - `id`: `u32`
   - `name`: non-empty identifier without whitespace
   - `gain`: finite `f32`
   - `pan`: finite `f32` in `[-1.0, 1.0]`

2. **Bus**
   ```text
   bus <id> <name>
   ```
   - `id`: `u32`
   - `name`: non-empty identifier without whitespace

3. **Effect**
   ```text
   effect <track> <kind> <params...>
   ```
   Supported kinds:
   - `effect <track> gain gain=<f>`
   - `effect <track> delay samples=<usize>`
   - `effect <track> biquad cutoff=<f> q=<f>` (`cutoff > 0.0`, `q > 0.0`)

4. **Automation Point**
   ```text
   auto <track> <param> <sample> <value>
   ```
   - `track`: `u32`
   - `param`: non-empty identifier (e.g., `gain`)
   - `sample`: `u64` sample index
   - `value`: finite `f32`

5. **MIDI Note**
   ```text
   note <track> <tick> <length> <key> <velocity>
   ```
   - `track`: `u32`
   - `tick`: `u64`
   - `length`: `u64`
   - `key`: `u8` (`0..=127`)
   - `velocity`: `u8` (`0..=127`)

## Canonical Ordering

`Session::serialize` writes:
1. `format=1`
2. All `track` records in order
3. All `bus` records in order
4. All `effect` records in order
5. All `auto` records in order
6. All `note` records in order

Each line is terminated by `\n`.
