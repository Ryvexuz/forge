# Node 3.4 Destruction Reference Suite (`destruction`)

| Fixture / Case | Reference Derivation |
| --- | --- |
| Axis-aligned 2-seed & symmetric 4-seed wall boxes | Exact rational half-space sums match parent `dx * dy * dz`, COM `sum(m_i x_i) / M`, parallel-axis `I_parent` within `1e-9` |
| Asymmetric oblique 3D 6-seed & translated wall | Sum of cell volumes matches box volume, all interior faces shared in opposite winding pairs, outward face normals, no overlaps |
| Weld/bolt assembly (below / equal / above threshold) | Equality counts broken (`>=`); connected components match BFS over surviving bonds; linear & angular momentum conserved `<= 1e-9` |
| Fracture + settle wall run | Nonzero initial separating velocities, nonempty floor contacts, 100% chunk retention, `240` observation steps within velocity/penetration/drift budgets |
