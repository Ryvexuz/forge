# Node 3.8 — Texture Painting & Material Authoring Contract

1. Strict `std`-only crate under `projects/forge/groups/image/texture-author` (zero external crates.io dependencies; workspace `core/*` `std`-only crates such as `scene` are permitted; ADR 0004 compliant).
2. `broadsword.toml` inventory parameters validated strictly (`max_config_bytes`, positive bounded dimensions, non-negative finite tolerances).
3. Fail-closed errors on corrupt config, out-of-range dimensions, missing UV meshes, degenerate tangent frames, invalid stroke inputs, or unclosed thickness targets without mutating document or undo history.
4. Tangent-space normal bake across interior and seam-paired texels stays within `<= 2.0 deg` of analytical high-poly normals, with Voronoi-bounded UV island dilation (zero cross-island bleed).
5. Auxiliary bakers (mean curvature, cosine-weighted AO, opposite-normal thickness, discrete unblurred ID) match independent analytic references within configured budgets.
6. Smart-material wear export produces verified RGBA8 PNG textures + linear PBR manifest and passes independent byte/pixel decode verification.
