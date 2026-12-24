# Path tracer contract (Node 3.5)

## Placement

The [path-tracer package](../Cargo.toml) lives in Forge's render domain at
`domains/render/path-tracer`. Its Rust library is `path_tracer`. Direct
dependencies come from Core (`foundation`, `scene`) and Platform (`color`,
`gpu`, `mediaio`). The earlier ADR 0004 group paths and standalone
standard-library layout describe the project's history.

The [parity reader](../src/parity.rs) exchanges versioned material captures
with the real-time renderer (Node 2.5). It checks `capture_v1` metadata and
loads a `MaterialCapture` for comparison. The budgets below apply to that
numerical contract independently of where the launcher is installed.

## Shared Material & Colorimetry Semantics (Khronos glTF 2.0)
- Color space: linear scene-referred Rec.709 RGB for radiance transport; sRGB transfer (`srgb_encode_channel`) applied strictly on 8-bit PPM display export, never inside transport or linear RMSE comparison.
- Metallic-roughness PBR BRDF:
  - Diffuse base: Lambertian `(1 - metallic) * base_color * (1 - F0_weight_approx) / pi` with microfacet dielectric-conductor blend:
    - `f0 = mix(0.04, base_color, metallic)`
    - `diffuse_albedo = base_color * (1 - metallic)`
    - Diffuse lobe `(1 - F(NdotH)) * diffuse_albedo / pi` (or energy-conserving conductor zero diffuse when `metallic = 1`).
  - Specular lobe: Isotropic GGX NDF with `alpha = roughness^2` (`roughness` clamped to `[0.02, 1.0]` for delta-free MIS), height-correlated Smith G2 masking-shadowing, and Schlick Fresnel `F0 + (1 - F0) * (1 - cos_theta)^5`.
- Units: meters, linear unclipped RGB radiance (`W / sr / m^2`), right-handed Y-up coordinates, CCW triangle winding front-face normals.

## Numerical Acceptance Budgets (Draft Engineering Contract D1/P3)
- `cornell_max_rel_rmse = 0.05`: complete-image linear RGB relative RMSE at `128` spp vs independent high-sample reference ensemble (`ref_uncertainty_max_rel_rmse = 0.01`).
- `cornell_variance_reduction_max = 0.5`: aggregate ensemble MSE (`high_spp` vs `low_spp`) must drop by at least `50%`.
- `parity_max_rel_rmse = 0.05`, `parity_near_black_abs_rmse = 0.01` for near-black swatches (`ref_rms < 0.01`).
- `bvh_dist_atol = 1e-5`, `bvh_dist_rtol = 1e-5` within `coord_abs_max = 1e6`.
- `bsdf_quad_tol = 2e-3` against independent 2D spherical quadrature of cosine-weighted BRDF reflectance / PDF normalization.
