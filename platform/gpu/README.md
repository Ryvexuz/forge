# gpu

Node `1.2` GPU abstraction (`groups/shell/gpu`, `wgpu`):
- Multi-backend adapter selection (`vulkan`, `dx12`, `gl`)
- Buffer upload/readback, compute shader dispatch (`prefix_sum.wgsl`, `matmul.wgsl`), and render pipeline (`triangles.wgsl`)
- Pure std CPU references (`reference`) and dual-backend parity harness (`examples/parity.rs`)

## Simpler versions of models

Every model gets up to nine simpler versions of itself while it loads, with
[meshoptimizer](https://github.com/zeux/meshoptimizer), and nobody has to ask for them or look after them.
Versions are further lists of triangles over the same vertices. Each says how far it strays from the model, and
a picture takes the simplest one that strays by less than `Quality::models` says: one pixel at `high`. The same
one is drawn for depth and shadows, so that a surface never shades itself.

- What bends keeps the rings it bends at. The way joints and morph targets move a vertex counts like a place it
  is at, so an elbow stays round although the arm was straight when it was made simpler.
- Pictures move no further on the surface than the surface itself, and light may fall a little differently only
  as far as the shape changes.
- Parts with different materials meet at vertices that stay, so no gaps open between them.
- A part that is smaller than what may stray goes away altogether.
- Models with fewer than 48 triangles have none, and neither has a version that would save less than 30 % over
  the one before. Plants have [their own](../../domains/game/game-runtime/docs/STREAMING.md#what-grows-on-the-ground).

`cargo run --release --example model_levels MODEL.glb` draws a model with and without them at the distances
where they take over, and says what they save and how much the pictures differ.

A field of 2,500 machines of the Foundry, 1920 × 1080, `high`, on a Radeon 740M (best of four rounds of 80
pictures, taken in turns while other programs were compiling):

| | With | Without |
|---|---|---|
| Triangles in the picture | 1.88 million | 10.66 million |
| Draws in all passes | 482 | 133 |
| Solid surfaces | 9.2 ms | 13.9 ms |
| Depth | 3.4 ms | 4.4 ms |
| Shadows of the sun, middle | 3.1 ms | 2.8 ms |
| Whole picture | 19.9 ms | 24.2 ms |

The card ran at a lower clock in the rounds with them: tone mapping, which is the same work in both, took
0.75 ms there and 0.59 ms without. The pictures differ by 0.35 of 255 on
average, and 1.5 % of their pixels by more than 8.

| Model | Triangles | 380 pixels high | 60 to 80 pixels high |
|---|---|---|---|
| Foundry's furnace | 19,608 | 6,549 | 1,747 |
| Foundry's breaker | 6,102 | | 1,988 |
| Foundry's colossus | 5,420 | | 1,955 |

It takes 20 to 650 ms for each model, on the thread that loads it.

| | Made | Chosen by | Joints and morph targets |
|---|---|---|---|
| Here | For every model as it loads | The error in pixels, 0.5 to 2.5 by quality | Count |
| [Godot](https://docs.godotengine.org/en/stable/tutorials/3d/mesh_lod.html) | When a scene is imported, with the same library | The error in pixels, 1 at first | Its manual warns of faults in skinned models |
| [Unity](https://docs.unity3d.com/6000.3/Documentation/Manual/lod/mesh-lod-introduction.html) | When a model is imported, if asked for | The size on the screen | Do not count, and the finest version is always the one that is bent |
| [Unreal](https://dev.epicgames.com/documentation/en-us/unreal-engine/static-mesh-automatic-lod-generation-in-unreal-engine) | For each model, by percentages or a group | The size on the screen, computed from the error | A tool of its own |

Unreal's Nanite goes further for things that are large and near: it chooses for every group of about a hundred
triangles by itself. Here a model is one piece, so one that somebody stands in has all its triangles.

## Decals and tracks

`gpu::scene::Decal` is a box that lays a picture onto the surfaces in it, and `Track` draws one out along a
line of points, such as the marks of a tyre. Both change colour, relief, roughness, metalness and glow of a
surface before light falls on it.

The view is divided into 32 × 18 × 16 cells and each has a list of the decals that reach it, as in the
Forward+ renderers of Godot and Unity. This renderer lights surfaces while it draws them, so the shader can
change the material right there, without the extra full-size buffers that Unreal's decals are drawn into and
that cost most on a graphics card without memory of its own.

What they do in special cases:

- Glass, blended and unlit surfaces, grass and particles take none.
- In the view without light (`Display::Flat`) they show their colour and glow. The view of edges
  (`Display::Wire`) leaves them out.
- `takes` of a thing and `on` of a decal say which goes with which, a bit for each of eight layers. Ground
  takes the first layer unless `Frame::ground_takes` says otherwise.
- With more than 2,048 decals in view, those that look smallest are left out. There can be 1,024 tracks with
  66,560 points between them. Only new points of a track go to the graphics card.

On a Radeon 740M with 1920 × 1080 pixels, in a room that takes 10.4 ms without them (`cargo run --release
--example scene_cost everything decal track`):

| In view | More time on the GPU |
|---|---|
| Nothing | 0 |
| One | 0.2 ms |
| 100 of 20 cm | 0.2 ms |
| 1,000 of 20 cm | 1.4 ms |
| The same, and 9,000 out of view | 1.5 ms, and 0.3 ms on the CPU |
| 4 that cover the whole floor | 1.9 ms |
| A track with 1,000 points | 2.3 ms |
| 1,000 of 1 m, about five on each other | 7.7 ms |

The other engines publish limits but no times that this could be compared with:

| | How | Limit |
|---|---|---|
| Here | Lists for each cell | 2,048 in view, any number in a level |
| [Godot](https://docs.godotengine.org/en/4.2/tutorials/3d/using_decals.html) | Lists for each cell | 512 in view, shared with lights and probes, can be raised. 8 for each mesh in the Mobile renderer |
| [Unity HDRP](https://docs.unity3d.com/Packages/com.unity.render-pipelines.high-definition@17.0/manual/HDRP-Asset.html) | Buffers, and lists for each cell for what is transparent | A setting of the project |
| [Unreal](https://dev.epicgames.com/documentation/en-us/unreal-engine/decal-actors-in-unreal-engine) | Buffers | None that its manual names. The cost grows with the size on the screen and with the material |
