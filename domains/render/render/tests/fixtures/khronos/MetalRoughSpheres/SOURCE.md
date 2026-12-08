# Metal-Rough Spheres

Redistributed from the Khronos glTF Sample Assets under Creative Commons Attribution 4.0 International (SPDX `CC-BY-4.0`).

- Copyright 2017, Analytical Graphics, Inc. The upstream README credits Ed Mackey.
- Upstream license file: Creative Commons Attribution 4.0 International for the model files and the metadata.
- Legal line: <https://creativecommons.org/licenses/by/4.0/legalcode>
- Repository: <https://github.com/KhronosGroup/glTF-Sample-Assets>
- Commit: `e124e8d8d7330a5372bc2b4d00d39a4a9d7997ea` (2026-11-20)
- `MetalRoughSpheres.glb` from `Models/MetalRoughSpheres/glTF-Binary/MetalRoughSpheres.glb`
  - URL: <https://github.com/KhronosGroup/glTF-Sample-Assets/blob/e124e8d8d7330a5372bc2b4d00d39a4a9d7997ea/Models/MetalRoughSpheres/glTF-Binary/MetalRoughSpheres.glb>
  - sha256: `450c05557b0823a10835e32c05caf77a7b175eba94516555c1c9bb084f563f01`
- `screenshot.png` is the sample-viewer capture shipped with the model. It was lit by a captured HDR environment this renderer does not have. It is not a render from this crate, and it is not used as a passing reference.
  - sha256: `365b62345ecf8253e9e25acf605e424b42b4f4805ff3171096888bf7eefd2272`

The test loads this file, checks the metal/roughness texture against the axes the sample is built to show (smooth on the left, rough on the right, metal at the top, dielectric at the bottom), and shades those texels. It does not rasterize all 501,776 triangles and it does not claim a match to the screenshot.
