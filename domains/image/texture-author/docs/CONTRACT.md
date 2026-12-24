# Node 3.8 — Texture Painting & Material Authoring Contract

1. The [texture-author package](../Cargo.toml) belongs to Forge's image domain at `domains/image/texture-author`. It depends directly on Core's `foundation` and `scene` and Platform's `mediaio`. All three are workspace packages. The former ADR 0004 group layout predates this split.
2. The [configuration reader](../src/config.rs) validates the crate's own [broadsword.toml](../broadsword.toml) inventory parameters strictly (`max_config_bytes`, positive bounded dimensions, non-negative finite tolerances).
3. Fail-closed errors on corrupt config, out-of-range dimensions, missing UV meshes, degenerate tangent frames, invalid stroke inputs, or unclosed thickness targets without mutating document or undo history.
4. Tangent-space normal bake across interior and seam-paired texels stays within `<= 2.0 deg` of analytical high-poly normals, with Voronoi-bounded UV island dilation (zero cross-island bleed).
5. Auxiliary bakers (mean curvature, cosine-weighted AO, opposite-normal thickness, discrete unblurred ID) match independent analytic references within configured budgets.
6. Smart-material wear export produces verified RGBA8 PNG textures + linear PBR manifest and passes independent byte/pixel decode verification.
