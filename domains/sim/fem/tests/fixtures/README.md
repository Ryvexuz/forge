# fem test fixtures

## `l_bracket.msh`

Gmsh ASCII 4.1 tetrahedral mesh of an L-bracket: the L cross-section
`[0, 0.10] x [0, 0.02]` union `[0, 0.02] x [0, 0.08]` (metres), extruded over
`z in [0, 0.04]`. Analytic volume `0.04 * (0.10 * 0.02 + 0.02 * 0.06) = 1.28e-4 m^3`.

It was not produced by Gmsh. `generate_l_bracket_msh()` in `../unstructured.rs`
generates it deterministically:

- a non-uniform grid (`XS`, `YS`, `ZS` in the test) restricted to the L, each hex
  split into six tets along its min-to-max diagonal (a conforming Kuhn split);
- interior nodes jittered by up to 15% of the neighbouring spacing with a fixed-seed
  LCG, boundary nodes left on their planes so the volume stays exact;
- shuffled, sparse node tags (`101 + 3k`), shuffled tet order, plus one point element
  and the triangles of the `x = 0` face, which the importer must skip.

The test `l_bracket_fixture_matches_its_deterministic_generator` fails if the file and
the generator diverge. To regenerate after changing the generator:

```sh
FEM_REGENERATE_FIXTURES=1 bs-cargo test -p fem --offline --test unstructured -- l_bracket_fixture
```
