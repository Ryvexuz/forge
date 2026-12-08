# Test Font Fixtures — Licensing & Provenance

All `.ttf` font files in `projects/forge/groups/shell/text/tests/fonts/` are project-authored, self-contained OpenType/TrueType test fixtures generated deterministically from `tests/common/sfnt_builder.rs`.

| File | Family | License | Provenance |
|---|---|---|---|
| `latin_regular.ttf` | ForgeLatin | CC0-1.0 / MIT / Apache-2.0 (Broadsword project-authored) | Generated deterministically by `tests/common/sfnt_builder.rs` |
| `latin_bold.ttf` | ForgeLatinBold | CC0-1.0 / MIT / Apache-2.0 (Broadsword project-authored) | Generated deterministically by `tests/common/sfnt_builder.rs` |
| `arabic.ttf` | ForgeArabic | CC0-1.0 / MIT / Apache-2.0 (Broadsword project-authored) | Generated deterministically by `tests/common/sfnt_builder.rs` |
| `hebrew.ttf` | ForgeHebrew | CC0-1.0 / MIT / Apache-2.0 (Broadsword project-authored) | Generated deterministically by `tests/common/sfnt_builder.rs` |
| `devanagari.ttf` | ForgeDevanagari | CC0-1.0 / MIT / Apache-2.0 (Broadsword project-authored) | Generated deterministically by `tests/common/sfnt_builder.rs` |

No proprietary or operating-system font files (such as `C:\Windows\Fonts\*`) are copied, referenced, or committed.
