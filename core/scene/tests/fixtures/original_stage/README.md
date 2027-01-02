# Forge Atelier — Original OpenUSD Test Fixture

Original Broadsword work authored independently from scratch as a clean-room
replacement for third-party USD test scenes (REPLACEMENT-PLAN.md row N07).

## Scene Overview

**Forge Atelier** is a procedural industrial workshop hall composed from 12 original
USD asset files placed across architectural and furnishing sublayers:

- `atelier_stage.usda`: Uninstanced root stage composing 4 sublayers
  (`layers/overrides.usda`, `layers/furnishings.usda`, `layers/architecture.usda`,
  `layers/materials.usda`).
- `atelier_stage_instanced.usda`: Native-instanced root stage (`instanceable = true`
  on all 308 asset placement roots) that composes to the exact same prims, meshes,
  geometry, material bindings, and world transforms when traversing instance proxies,
  and stops at instance roots when `traverse_instance_proxies = false`.
- `atelier_stage_missing_ref.usda`: Sublayers `atelier_stage.usda` and adds
  `/Atelier/MissingReferenceProbe` referencing a deliberately missing asset
  (`@./assets/deliberately_missing_asset.usda@</MissingAsset>`) to verify non-fatal
  composition error reporting.
- `assets/*.usda`: 12 procedurally generated workshop assets (`floor_tile`,
  `wall_module`, `roof_truss`, `workbench`, `drafting_table`, `storage_rack`,
  `workshop_stool`, `tool_cabinet`, `pendant_lamp`, `anvil_block`, `parts_tray`,
  `display_plinth`).

## USD Features Covered

- **Sublayers**: 4-layer stack (`overrides` > `furnishings` > `architecture` > `materials`),
  plus a 5th root layer in `atelier_stage_missing_ref.usda`.
- **References & Native Instances**: 308 asset references, with full native instancing
  variant (`atelier_stage_instanced.usda`).
- **Transforms**: Nested `Xform` hierarchies, `xformOp:translate`, `xformOp:rotateXYZ`,
  `xformOp:scale`, `xformOp:transform` (`matrix4d`), and cross-layer transform overrides.
- **VariantSets**: 5 `variantSet`s (`tileFinish`, `wallStyle`, `benchTier`, `rackLoad`,
  `trayContents`) modifying both mesh topology/counts and material bindings, including
  cross-layer variant selection overrides in `layers/overrides.usda`.
- **Geometry & Triangulation**: Triangles (geodesic polyhedra), quads (subdivided boxes
  and tori), and n-gons (5-, 6-, 8-, 10-, 12-, and 16-sided extruded profiles/caps),
  with vertex normals and `primvars:st` UVs.
- **Materials (`UsdShade`)**: 8 `UsdPreviewSurface` materials under `/Atelier/Materials`,
  direct mesh bindings, variant-overridden bindings, and inherited bindings overridden
  at the instance root.
- **Composition Error Reporting**: Deliberate missing reference in
  `atelier_stage_missing_ref.usda`.

## Exact Deterministic Counts

| Metric | Value |
| --- | ---: |
| Prims (`atelier_stage.usda` & `atelier_stage_instanced.usda`) | 5,372 |
| Meshes (all visible) | 2,188 |
| Vertices | 102,154 |
| Faces | 46,402 |
| Triangles | 98,124 |
| Materials (`UsdPreviewSurface`, stage + asset `Looks`) | 1,248 (8 shared definitions) |
| Instance roots (`instanceable = true`) | 308 |
| Prims with `traverse_instance_proxies = false` (instanced) | 348 (0 meshes) |
| Prims in `atelier_stage_missing_ref.usda` | 5,373 (2,188 meshes, non-empty `composition_errors`) |

## Regeneration & Verification

All `.usda` files are generated deterministically with standard-library Python 3:

```bash
python3 core/scene/tests/fixtures/original_stage/generate_original_stage.py --check
```

To regenerate after editing `generate_original_stage.py`:

```bash
python3 core/scene/tests/fixtures/original_stage/generate_original_stage.py
```
