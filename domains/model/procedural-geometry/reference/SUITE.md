# Node 3.6 Reference Suite (`procedural-geometry`)

| Fixture | Purpose | Independent Oracle |
| --- | --- | --- |
| `tests/fixtures/building.json` | Canonical parameterized multi-floor stacked-box building definitions (`width`, `floors`, `floor_height`, `material_tag`) | Independent exact rational (`i64` numerator / denominator) box-stack vertex, face, watertight edge-pair, and face-attribute calculator |
| `tests/fixtures/invalid.json` | Hostile malformed corpus (cycles, duplicate keys, missing ports, bad schemas, NaN, overflow counts, forbidden script calls) | Strict fail-closed boundary validation |
