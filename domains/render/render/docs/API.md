# Renderer API for a later crash-sim viewport

The crash-sim viewport does not call this crate. It writes a CSV of node positions and `replay::draw_frame` draws those nodes as lines. This note is the call a viewport would make when it wants a shaded picture instead.

Build and test only through Broadsword: `broadsword test render`. The Lambert path does not use any crate. The PBR path and the glTF loader use `gltf` 1.4.1 (MIT OR Apache-2.0), pinned in `Cargo.lock`.

## Two entry points

`Renderer::render` is the stage 4 v1 picture: Lambert, one hard shadow map, 8-bit channels multiplied with no gamma. Its bytes are what `tests/golden/` locks. Do not change a caller that needs those bytes.

`Renderer::render_pbr` is graphics v2. It clears the same `Framebuffer` (`0x00RRGGBB`, top row first) and returns the same `FrameStats`. Shading is linear. The stored pixels are Khronos PBR Neutral tone mapping followed by the IEC sRGB transfer.

```rust
use render::{
    AntiAlias, Camera, Framebuffer, ImageLight, Mat4, PbrLight, PbrMaterial, PbrObject, PbrScene,
    Renderer, ShadowSettings, Vec3,
};

let mesh = /* a Mesh: positions, optional normals, optional uvs, triangles */;
let material = PbrMaterial::metal([0xB0, 0x20, 0x20], 0.35);
let objects = [PbrObject {
    mesh: &mesh,
    model: Mat4::IDENTITY,
    material,
    casts_shadow: true,
}];
let scene = PbrScene {
    objects: &objects,
    light: PbrLight { to_light: Vec3::new(-0.4, 1.0, 0.3), color: [5.0, 4.8, 4.4] },
    shadow: Some(ShadowSettings::new(256, Vec3::new(0.0, 0.5, 0.0), 4.0)),
    pcf_radius: 2,                         // 0 = hard, 1 = 3×3, 2 = 5×5; above 4 is an error
    image: ImageLight::procedural(),       // or ImageLight::constant([r, g, b])
    background_srgb: 0x0020_2430,
    exposure: 1.0,
    aa: AntiAlias::Ssaa2,                  // or AntiAlias::None
};
let mut fb = Framebuffer::new(640, 360)?;
let mut renderer = Renderer::new();
renderer.render_pbr(&mut fb, &camera, &scene)?;
let ppm = fb.to_ppm();
```

`PbrLight::color` is linear radiance. A white sun is a few units, not 1, because the diffuse BRDF divides by π. `ImageLight::intensity` scales the sky. `ImageLight::procedural` is a latitude-longitude sky (no sun disc) plus a hemisphere whose colors are the cosine-weighted average of that image. `ImageLight::constant` is a furnace: every direction, and both hemispheres, return the same radiance.

`PbrMaterial::dielectric` and `PbrMaterial::metal` take an sRGB byte color and a roughness in 0..=1. The glTF loader stores factors as the file specifies them (linear multipliers). A base-color texture is sRGB; a metallic-roughness texture is linear, green = roughness, blue = metalness, multiplied by the factors.

`Coverage::Mask { cutoff }` discards pixels below the cutoff. `Coverage::BlendAsOpaque` is drawn solid.

`Coverage::Blend` is real alpha blending, on both `Renderer` and `GpuPbrRenderer`. Opaque and mask surfaces are drawn first. Then the blended triangles are drawn from back to front by the view-space depth of their centroids, and composited in linear radiance as `out = src * alpha + dst * (1 - alpha)`. Blended surfaces are depth-tested against the opaque ones but write no depth and cast no shadow. Where only blended surfaces land, `render_pbr` mixes the tone-mapped color with `background_srgb` by the accumulated alpha. `render_pbr_hdr` marks those pixels covered with infinite depth, and their radiance is premultiplied over black. On the GPU, a blended scene renders to half-float linear targets and is resolved on the CPU by the same rule. `render::load_gltf_with_blending` maps glTF `BLEND` materials to `Coverage::Blend`. `load_gltf` still maps them to `BlendAsOpaque`.

Normals may be empty: the triangle's geometric normal is used. UVs may be empty: textures then sample (0, 0). `model` may rotate, translate and scale uniformly. A non-uniform scale skews normals, same as the Lambert path.

## glTF

```rust
let bytes = std::fs::read("car.gltf")?;
let prims = render::load_gltf(&bytes)?;
for prim in &prims {
    // prim.mesh is in the node's local space. prim.model is the world matrix.
    // prim.material is metallic-roughness, including textures when the file has them.
}
```

`load_gltf` accepts a `.gltf` JSON slice or a GLB slice. A bad file returns `GltfError` (`Parse`, `Unsupported` or `BadData`) and does not panic. Triangle primitives only. The default scene is walked, including parent transforms (matrix or translation/rotation/scale). Skins, animations, morph targets and punctual lights are ignored. A primitive whose mode is not `TRIANGLES` is `Unsupported`.

## Directory player

crash-sim `gltf` writes a directory, not one animation. `manifest.txt` is five lines:

```
gltf-replay 1
dt <seconds>
frames <n>
nodes <n>
structure <skin|cube|beams|mesh>
```

`frame_000000.gltf` through `frame_{n-1}` are static files, one output step each, with the buffer embedded. A shorter export does not delete a higher `frame_NNNNNN.gltf` left by a longer run. `play_gltf_directory` opens only the `frames` count in the manifest.

```rust
let played = render::play_gltf_directory(dir, &render::GltfPlay {
    camera: &camera,
    width: 320,
    height: 180,
    light: PbrLight { to_light: Vec3::new(-0.4, 1.0, 0.3), color: [5.0, 4.8, 4.4] },
    image: ImageLight::procedural(),
    shadow: None,
    pcf_radius: 0,
    background_srgb: 0x0020_2430,
    exposure: 1.0,
    aa: AntiAlias::None,
})?;
// played.frames[i] is frame i. played.manifest.nodes is the manifest's count.
```

`nodes` is stored and not checked against the mesh: a skin drops interior lattice vertices, so the vertex count and the node count differ. A bad manifest, a missing listed frame, or a frame `load_gltf` refuses is a `DirPlayError` and no pictures. The caps match the exporter: at most 2000 frames and 100 000 nodes. One file over 32 MiB, or a picture count over 120 000 000 pixels, is refused before the pixels are allocated.

`examples/play_dir.rs` writes those pictures as PPM. It does not replace the CSV line viewport.

## HDR, bloom and TAA (opt-in)

`Renderer::render_pbr_hdr` writes linear radiance before exposure. A covered pixel can be brighter than 1. Uncovered pixels are not covered, their radiance is 0 and their depth is `+∞`. `jitter_px` shifts the projected vertices by a fraction of a pixel; `(0, 0)` is the picture `render_pbr` shades. `AntiAlias::Ssaa2` is refused here. Supersampling stays on `render_pbr`.

`resolve_display` multiplies exposure, applies a tone map and writes 8-bit sRGB. Uncovered pixels are the background byte, not a tone-mapped black. `ToneMap::KhronosNeutral` is the curve `encode_srgb` already uses, so this resolve matches `render_pbr` for `AntiAlias::None` and zero jitter. `ToneMap::Reinhard` is per-channel `c / (1 + c)`, not the luminance photographic operator. `ToneMap::AcesFitted` is the Narkowicz 2016 polynomial, not the Academy reference implementation.

`bloom` extracts highlights with the Karis knee (Rec.709 luminance) and adds a separable Gaussian back onto the radiance. Intensity 0 copies the buffer, including non-finite values. A positive intensity treats non-finite radiance as 0.

`TaaResolver` blends HDR frames. `jitter_halton` is the sub-pixel shift to pass as `jitter_px`. Reprojection uses the camera only: there are no motion vectors, so a moving mesh ghosts until the 3×3 RGB clamp rejects the history. An uncovered pixel stays uncovered. The first frame is copied, not blended with black.

None of this opens a window, talks to a GPU, or reads a captured HDR.

## What this does not do

- A GPU, or a window. `AntiAlias::Ssaa2` still averages four samples on `render_pbr`. A fully covered pixel is averaged in linear light and then tone-mapped. A partly covered pixel blends the tone-mapped samples with the stored `background_srgb` byte, so the edge meets the same background the empty pixels show. The HDR path does not supersample.
- A captured HDR environment. The image is a procedural sky, prefiltered with the split-sum approximation. Rough metals are darker than a multi-scatter model; the BRDF is single-scatter. The HDR buffer is the rasterizer's radiance, not an environment map.
- Motion vectors. TAA is camera-only.
- Normal maps, clearcoat, transmission, anisotropy, or alpha blending.
- A match to the Khronos sample viewer. `tests/khronos.rs` loads two CC-BY-4.0 samples and shows that Box does not match the shipped screenshot. Node 2.5 stays in progress. See `ROADMAP.md`.
- Wiring the crash-sim viewport. The CSV line replay is still what that viewport draws. The directory player reads the glTF files; it does not call into crash-sim, and crash-sim does not call into this crate.

`shade` in `pbr` is the per-point function the rasterizer calls, so a test can evaluate one normal without drawing a picture. `brdf::eval` is the BRDF alone (multiply by `N·L` and the light radiance).
