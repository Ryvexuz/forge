# Node 3.5 Path Tracer Contract (`projects/forge/groups/render/path-tracer`)

## Placement (ADR 0004)
- Home: `projects/forge/groups/render/path-tracer` (strict Rust `std` only; empty `[dependencies]` and `[dev-dependencies]`).
- Follows ADR 0004 boundary rules (`groups/* -> groups/*` forbidden). Interop with Node `2.5` real-time renderer uses explicit versioned file/capture manifests (`MaterialCaptureManifest`, `capture_v1`).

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
