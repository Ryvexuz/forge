# Node 3.13 2.5D CAM & G-Code Backplot Contract (`groups/cad/cam`)

## Placement (ADR 0004)
- Home: `groups/cad/cam` (strict Rust `std` only; `edition = "2024"`, empty `[dependencies]` and `[dev-dependencies]`).
- Obeys ADR 0004 boundaries with zero cross-group dependencies.

## Geometry & Toolpath Contract
- `Polygon2D` validates simple non-self-intersecting polygons with finite coordinates and normalizes winding to CCW (`signed_area > 0`).
- `Polygon2D::offset` handles convex and non-convex polygons via normal offsetting, miter bevel-clipping (`> 2.5 * |delta_mm|`), pairwise self-intersection splitting/trimming, and winding/area filtering.
- Fail-closed input validation rejects non-positive/oversized `stepover_mm`, non-positive `stepdown_mm`, unsafe `safe_z_mm <= stock.top_z`, invalid Z spans or flute-length violations (`CamError::InvalidInput`), and tool diameters exceeding inner contours or pocket/island channels (`CamError::ImpossibleToolGeometry`).
- Generates 2.5D `Contour2D` (`Outer` / `Inner`) and `Pocket2D` (`OffsetContour` / `ZigZag` with islands) toolpaths with stepdown passes, tangent arc lead-in/lead-out (`G02`/`G03`), and safe Z retracts (`G00`) whenever traversing across islands or non-cleared regions.

## RS-274 G-Code & Backplot Verification Contract
- `export_gcode_rs274` emits metric (`G21`), absolute (`G90`), XY-plane (`G17`) RS-274 G-code (`G00`, `G01`, `G02`, `G03`, `M03`, `M05`, `M30`).
- `parse_gcode_rs274` independently parses RS-274 text, enforcing `G21`/`G90`, active spindle & positive feed on cutting moves, arc radius consistency (`|r_start - r_end| <= 1e-3 mm`), and `M30`.
- `simulate_and_verify_gcode` evaluates the parsed program over a 2.5D stock Z-heightmap against per-operation keepout surfaces, permitting vertical upward `G00` retracts while failing closed on gouges (`CamError::GougeDetected`), lateral/descending rapid crashes (`CamError::RapidCrashDetected`), and machined-bounds mismatches (`CamError::VerificationFailed`).
