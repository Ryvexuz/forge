# Node 3.12 Assemblies & Drawings Contract (`groups/cad/assemblies-drawings`)

## Placement (ADR 0004)
- Home: `groups/cad/assemblies-drawings` (strict Rust `std` only; `edition = "2024"`, `publish = false`, empty `[dependencies]` and `[dev-dependencies]`).
- Follows ADR 0004 boundary rules (`groups/* -> groups/*` forbidden, `core/* -> groups/*` forbidden).

## Rigid Assembly Kinematics & Solver Contract
- Units: millimeters (`mm`) for translations/distances/dimensions, radians (`rad`) for mate angles, degrees (`deg`) for DXF `ARC` angles.
- Rigid poses live in `SE(3)` with `SO(3)` rotation matrices (`||R^T R - I||_inf < 1e-12`, `det(R) ≈ 1.0`).
- Supported mate types: `Coincident` (`Aligned` / `Opposed`), `Concentric`, `Distance` (`PointToPoint` with `distance_mm > 0` / `PlaneOffset`), `Revolute` (free or angle-locked via Rodrigues target projection), and `Slider` (free or offset-locked).
- Anti-180° flip enforcement: rotational mates require alignment dot products `> 0.99` at convergence, with deterministic `90°` orthogonal escape kicks when alignment drops `< 0.0`.
- Fail-closed negative controls:
  - Self-mates, unknown `PartId`, duplicate `MateId`, `PointToPoint` with `distance_mm <= 0.0`, angle-locked `Revolute` missing `ref_dir`, and non-finite inputs are rejected in `add_mate` / `add_part`.
  - Connected components without at least one grounded part fail with `AsmError::UnderConstrainedComponent`.
  - Over-constrained equation counts (`m > 6 * n_moving`) or rank-deficient converged Jacobians (`row_rank < m`) fail with `AsmError::OverConstrained`.
  - Conflicting/unsolvable constraints failing to meet `residual_tol <= 1e-6` fail with `AsmError::Unsolvable`.

## 2D Orthographic Drawing & DXF R12 Round-Trip Contract
- Orthographic projections (`Front`, `Top`, `Right`, `Iso`) classify edge and circle segments into `Visible` and `Hidden` via ray-against-solid occlusion tests and arrange views in non-overlapping layout (`gap = 25 mm`) with `Linear` and `Diameter` dimensions.
- ASCII DXF R12 (`AC1009`) uses `\n` line endings, `HEADER`/`TABLES`/`ENTITIES`/`EOF`, 1:1 `DrawingSheet -> DxfEntity` mapping, and standard R12 `DIMENSION` group codes (`10`/`20`/`30`, `11`/`21`/`31`, `70`, `1`, `13`/`23`/`33`, `14`/`24`/`34`, `42`).
- Independent `parse_dxf_r12` and `verify_dxf_round_trip` reconstruct and verify entity counts, layers, coordinates, radii, angles, measurements, and extents within `length_tol_mm = 1e-5`.
