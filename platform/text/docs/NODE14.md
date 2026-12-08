# Node 1.4 (`text`) — Overview, Dependencies, and Fixtures

## Dependencies & Licenses
All direct and transitive dependencies come strictly from crates.io (zero `groups/*` or `core/*` links, ADR 0004 compliant):
- `ttf-parser = "=0.25.1"` — `MIT OR Apache-2.0`
- `rustybuzz = "=0.20.1"` — `MIT` (transitive: `bitflags`, `bytemuck`, `core_maths`, `libm`, `log`, `smallvec`, `unicode-bidi-mirroring`, `unicode-ccc`, `unicode-properties`, `unicode-script` — all `MIT`/`Apache-2.0`/`Unicode-3.0`)
- `unicode-bidi = "=0.3.18"` — `MIT OR Apache-2.0`

## Font Fixtures (`tests/fonts/`)
Five self-contained, project-authored OpenType `.ttf` files generated deterministically by `tests/common/sfnt_builder.rs`:
- `latin_regular.ttf` (`ForgeLatin`, 99 glyphs, `GSUB` `liga` for `fi`, `ffi`, `fl`)
- `latin_bold.ttf` (`ForgeLatinBold`, 99 glyphs, weight 700, `GSUB` `liga`)
- `arabic.ttf` (`ForgeArabic`, 70 glyphs, `GSUB` `init`, `medi`, `fina`, `rlig` including Lam-Alef)
- `hebrew.ttf` (`ForgeHebrew`, 29 glyphs, `U+05D0..=U+05EA`)
- `devanagari.ttf` (`ForgeDevanagari`, 38 glyphs, `GSUB` `akhn`/`liga` for conjuncts `kssa`, `tra`, `sta`)

## Independent Verification
- `tests/font_load.rs` includes a standalone std-only SFNT binary parser (`head`, `maxp`, `name`, `cmap` format 4) verifying `ttf-parser` and `tests/fixtures/font_facts.txt` independently.
- `tests/fixtures/shape_cases.txt` derives all expected glyph IDs directly from `tests/common/sfnt_builder.rs` (`source=spec_sfnt_builder`).
- `tests/fixtures/bidi_subset.txt` contains 228 mixed Latin/Hebrew/Arabic/number conformance vectors derived from UAX #9 rules.
