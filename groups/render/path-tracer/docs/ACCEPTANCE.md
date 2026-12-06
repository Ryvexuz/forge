# Node 3.5 Acceptance Protocol (`path-tracer`)

## Automated Checks (`cargo test --offline -p path-tracer`)
1. `acceptance_inventory_and_rejections`: validates `broadsword.toml`, `reference/SUITE.md`, `reference/fixtures.txt`, and rejects malformed/duplicate/overflow/traversal inputs before allocation.
2. `bvh_matches_bruteforce`: verifies BVH traversal (`intersect_bvh`) matches an independent linear primitive scan (`intersect_bruteforce`) on randomized, grazing, parallel, inside-box, negative-scale, and coincident-tie triangles, plus behavioural mutation check.
3. `bsdf_and_sampling_reference`: verifies Helmholtz reciprocity, energy conservation, PDF normalization, Lambertian analytic integrals, and GGX BRDF integrals against independent 2D spherical quadrature, plus biased-PDF negative control.
4. `cornell_raw_convergence`: compares raw NEE+MIS BVH Cornell renders (`cornell-diffuse`, `cornell-glossy`) at `low_spp` and `high_spp` against an independent brute-force reference ensemble (`ref_uncertainty_max_rel_rmse <= 0.01`), verifying final `rel_rmse <= 0.05` and ensemble MSE reduction `<= 0.5x`, plus indirect-lighting ablation negative control.
5. `denoiser_preserves_signal`: verifies joint edge-aware à-trous denoising preserves constant fields (`<= 1e-5`), preserves sharp albedo/normal step edges (`<= 0.06` RMSE), and strictly lowers MSE on noisy renders vs raw, identity, and naive box blur.
6. `realtime_material_parity`: verifies Khronos metallic-roughness swatch parity (`rel_rmse <= 0.05` / `abs_rmse <= 0.01` near black) and fails closed on missing captures, stale provenance, or swapped roughness.

## Interactive Acceptance (`examples/acceptance.rs`)
- Writes raw and denoised Cornell PPMs (`cornell_raw.ppm`, `cornell_denoised.ppm`), paired swatch captures (`swatch_pt.ppm`, `swatch_rt.ppm`), and `manifest.txt` into `scratch/node35-acceptance/`.
- `--require-25-captures` fails closed unless genuine Node `2.5` linear HDR captures are staged.
- Human review checklist: confirm identical sRGB display transform, metallic/roughness specular highlight response, and indirect color bleed before marking Node `3.5` `done`.
