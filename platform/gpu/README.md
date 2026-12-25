# gpu

Node `1.2` GPU abstraction (`groups/shell/gpu`, `wgpu`):
- Multi-backend adapter selection (`vulkan`, `dx12`, `gl`)
- Buffer upload/readback, compute shader dispatch (`prefix_sum.wgsl`, `matmul.wgsl`), and render pipeline (`triangles.wgsl`)
- Pure std CPU references (`reference`) and dual-backend parity harness (`examples/parity.rs`)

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
