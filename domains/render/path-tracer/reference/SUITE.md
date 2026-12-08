# Node 3.5 Reference Suite & Provenance

All reference inputs and expectations are self-contained and verified offline without network access.

| Case ID | Type | Independent Oracle / Reference Derivation | Source / Licence |
| --- | --- | --- | --- |
| `cornell-diffuse` | Scene radiance | Independent naive brute-force recursive path integrator with fixed quadrature/MIS ensemble (`256` spp x 4 seeds; measured ensemble uncertainty <= 0.01 rel RMSE) | Locally authored Cornell box geometry (CC0 / MIT-or-Apache-2.0) |
| `cornell-glossy` | Scene radiance | Independent naive brute-force recursive path integrator (`256` spp x 4 seeds) on metallic/rough spheres inside Cornell enclosure | Locally authored (MIT-or-Apache-2.0) |
| `furnace-white` | Analytic energy | Exact closed-form uniform white sky + unit diffuse sphere = `1.0` everywhere on hemisphere | Analytic conservation law |
| `brdf-quadrature` | BRDF & PDF | Independent Gauss/midpoint 2D `(theta, phi)` hemispherical integration of `f_r * cos(theta_i)` and sampling PDF | Khronos glTF 2.0 BRDF equations |
| `bvh-adversarial` | Ray-triangle | Independent linear scan over every primitive (grazing, parallel, inside-box, negative-scale, ties) | Locally authored geometry |
| `denoise-edge` | Image denoise | Analytic step-edge + constant field with controlled zero-mean perturbations | Locally authored signal |
| `swatch-parity` | Material capture | Versioned linear HDR capture manifest (`capture_v1`) from Node `2.5` (or self-test fixture / fail-closed live gate) | Khronos glTF 2.0 metallic-roughness semantics |
