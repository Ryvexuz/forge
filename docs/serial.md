# Serialization & Asset Format

`foundation::serial` provides:
- `Value` (`Null`, `Bool`, `Int(i64)`, `Float(f64)`, `Str`, `Bytes`, `List`, `Map<String, Value>`)
- Canonical text format (`bstext 1`): `encode_text` / `decode_text`
- Canonical binary format (`BSBN`, version 1, little-endian): `encode_binary` / `decode_binary`
- Depth limit (`MAX_DEPTH = 64`) enforced on both encoding and decoding, plus strict rejections for non-finite floats, `-0.0`, trailing bytes, non-canonical map keys, and invalid UTF-8
- Schema `{ schema, data }` `Envelope` and `MigrationRegistry` (`v_n -> v_{n+1}`) refusing future schemas, migration gaps, and failing migration steps

Tests: `tests/serial_text.rs`, `tests/serial_binary.rs`, `tests/serial_migrate.rs`.
