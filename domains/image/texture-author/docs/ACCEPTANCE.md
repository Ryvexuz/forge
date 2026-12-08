# Node 3.8 Acceptance Criteria

- `acceptance_inventory_and_rejections`: valid config loads; missing/oversized/corrupt config keys and invalid stroke/bake dimensions fail closed without mutating existing state.
- `mesh_stroke_projection_and_undo`: 3D mesh brush projection paints UV island texels deterministically across seams, rejects invalid radii/opacity cleanly, and supports exact lossless undo/redo.
- `layered_pbr_and_wear_reference`: linear multi-layer blend stack (`Normal`, `Multiply`, `Add`, `Overlay`) + procedural wear mask match independent scalar reference within `1e-6` and round-trip deterministically.
- `high_low_normal_reference_and_seams`: high-to-low tangent-space normal bake preserves analytic normal direction within `<= 2.0 deg` across both interior and seam-paired UV texels with zero island bleed across `bake_padding_px`.
- `auxiliary_bakers_reference`: planar curvature = `0`, sphere mean curvature = `1/R`, closed slab thickness = `d`, flat/corner AO match cosine-weighted analytic expectation, and material IDs have zero boundary filter bleed.
- `examples/export_wear.rs`: bakes high-to-low wear pass, exports PNG + manifest under `scratch/node38-wear/`, independently re-decodes every exported file, and prints `export_wear: ok`.
