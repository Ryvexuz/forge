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

A model with 30,000 triangles or more is not one piece, see below.

## Large models in pieces

A model that somebody stands in front of is near on one side and far on the other. As one piece it would need
all of its triangles for the near side. So models with at least 30,000 triangles that neither joints nor morph
targets bend are cut into pieces of up to 128 while they load, and about 16 neighbours at a time are made
coarser together, again and again (`core/adaptive-geom/src/pieces.rs`). The edge around such a group stays as it
is, so fine and coarse pieces meet without gaps.

- A compute pass finds out for the picture, and for the near and middle shadows of the sun, which pieces are in
  sight and how coarse each may be by `Quality::models`, and writes one list of triangles for each part
  (`shaders/scene/pieces.wgsl`, `src/scene/pieces.rs`). Depth, surfaces, outlines and shadows are drawn from it.
- It is used where it saves something: the eye is within about one radius of the model, and more than 50,000
  triangles would be left. Elsewhere the simpler versions are drawn, which are made of the same pieces and can
  be drawn many at a time. Shadows of lamps and the far ones of the sun are always drawn from those.
- All lists have room for 4 million triangles together. When that is not enough, everything in them becomes
  coarser alike, up to eight times. Nothing is left out before that.
- The way light falls counts too: a normal that is off by a tenth counts like an edge length. Relief therefore
  stays until it is about as small as a pixel.

`cargo test --release -p gpu --test scene time_of_large -- --ignored --nocapture` measures it. 1920 × 1080, `high`,
Radeon 740M, a boulder of 1.96 million triangles, while other programs were compiling:

| | In pieces | Simpler versions of the whole model | All triangles |
|---|---|---|---|
| Between three cliffs of 2 million each | 0.18 million, 16.0 ms | 4.11 million, 26.8 ms | 5.88 million, 25.9 to 30.1 ms |
| It fills the picture | 0.12 million, 13.3 ms | 0.19 million, 15.2 ms | 1.96 million, 18.9 to 22.3 ms |
| Right before the eye | 0.07 million, 11.5 ms | 1.96 million, 18.5 ms | 1.96 million, 13.8 to 16.4 ms |

The triangles are those of the picture, without shadows. The first two columns are from two runs, and the
card's clock differed between them; the last has both. The same picture without the models takes 8 ms, and
choosing the pieces 0.9 to 1.5 ms. For 25 boulders side by side pieces save nothing over simpler versions
(25.0 and 23.4 ms, against 164 ms for all 47 million triangles), so they are not used there.

Cutting takes 0.6 s for each million triangles, on half of the threads there are, and the pieces take about as
much memory as the triangles again. There is nothing on the disk to spare that the next time.

| | Here | [Unreal's Nanite](https://dev.epicgames.com/documentation/en-us/unreal-engine/nanite-virtualized-geometry-in-unreal-engine) |
|---|---|---|
| Chosen for each | Piece of up to 128 triangles | Cluster of up to 128 triangles |
| Drawn by | The usual pipelines, from one list for each part | A visibility buffer, small triangles by a compute shader |
| What is hidden behind other things | Drawn | Left out, by the depth of the picture before |
| Loaded | As a whole | In pages, as they are needed |
| Models that bend | Whole versions | Pieces as well |

## Light that bounces

With `Environment::bounce` surfaces pass on the light that falls on them. Nothing is prepared: lamps, the sun,
doors and walls may all move, and the light follows.

Three grids of 16 × 8 × 16 probes go along with the eye, 1.25, 3.75 and 11.25 metres apart. In each frame some
of the probes send 64 rays through trees of the triangles in the scene. Where a ray ends, the sun, one lamp
chosen by how much light it gives there, the glow of the surface and what the probes already know light it, so
light goes on from wall to wall. A probe keeps what comes from every direction, and how far away things are in
it, so that it does not light what is behind a wall
([Majercik et al. 2019](https://jcgt.org/published/0008/02/01/)). It mixes in what it finds, first quickly and
then ever more slowly, and stops when nothing around it changes. The picture then asks the probes for one pixel
in four.

- A lamp that goes out leaves a quarter of its bounced light after 10 frames, and less than a hundredth after
  90. What a lamp or the sun gives directly changes at once.
- Walls should be thicker than a tenth of a metre. Next to things much smaller than 1.25 metres, such as the
  frame of a window, light is less exact.
- Characters and other things with joints get bounced light, and neither block it nor pass it on. Trees, bushes
  and stones do, unlike grass and flowers. The ground counts within its fine part, and not in the far distance.
- A smooth surface mirrors the sky as far as it is open. [Mirrors](#mirrors) add what stands around it.
- Something small that glows brightly gives less light than it should when hardly any ray meets it. Put a lamp
  there.
- `Quality::bounce` says how many probes have a turn in each frame: 96 at `medium`, 192 at `high`, 512 at
  `best`. At `low` there is no bounced light.

`tests/scene/bounce.rs` compares a room of ten metres by eight, with two windows and coloured walls, with a
path tracer that it brings along. On the whole a picture is 3.9 of 255 off, and 121 without bounced light.
In a closed room whose walls glow the light adds up to within 0.4 % of what it has to be.

What it costs at 1920 × 1080 on a Radeon 740M (best of rounds taken in turns):

| | Bounced light itself | Solid surfaces | Whole picture |
|---|---|---|---|
| A house with two rooms | 1.3 ms | 3.9 → 4.8 ms | 7.3 → 9.7 ms |
| The yard of the Foundry at night | 2.2 ms | 6.8 → 8.7 ms | 13.4 → 17.6 ms |
| A wood with grass | 3.7 ms | 13.2 → 16.4 ms | 31.5 → 38.0 ms |

The first column is with probes that are still learning. Once nothing changes any more they rest.

| | What it is | What it leaves out |
|---|---|---|
| Here | Probes that trace triangles | Things with joints, grass, traced reflections |
| [Godot's SDFGI](https://docs.godotengine.org/en/stable/tutorials/3d/global_illumination/using_sdfgi.html) | Probes that trace a field of distances | Things that move do not block light, and what glows must not change |
| [Unity's probe volumes](https://docs.unity3d.com/Manual/urp/probevolumes.html) | Probes that are baked in the editor | Whatever is not baked, except for the colour of the sky |
| [Unreal's Lumen](https://dev.epicgames.com/documentation/en-us/unreal-engine/lumen-technical-details-in-unreal-engine) | Rays from the picture and its surroundings, against fields of distances or triangles | Things with joints without ray tracing hardware |

Lumen is more exact where things are close to each other, as its rays start at the picture and not at probes,
and has traced reflections. It is made for 4 ms at 60 pictures a second in 1080p on a current console
([its guide](https://dev.epicgames.com/documentation/en-us/unreal-engine/lumen-performance-guide-for-unreal-engine)),
which has several times the speed of the graphics card above.

## Mirrors

With `Environment::mirrors` smooth surfaces show what stands around them: a wet yard the lamps and walls, and
polished metal and glass the room. Each pixel sends a ray along the depth of the picture. It crosses empty
parts in large steps and stops at the exact pixel where it meets something, as in
[AMD's FidelityFX SSSR](https://gpuopen.com/fidelityfx-sssr/), and takes the colour from the picture before
this one. The rougher the surface and the longer the way, the softer the part of the picture that it takes.

- What is outside of the picture, or hidden behind something in it, is not in the mirror. There the surface
  shows bounced light or the sky, as it does without mirrors, and towards the edges of the picture one blends
  into the other.
- Surfaces with a roughness above 0.4 have no mirrors, and from 0.28 on they fade. Edges of what a rougher
  surface mirrors are sharper than they should be, as one ray per pixel does not see what is next to them.
- Glass and blended things mirror what is around them, and are in the mirror themselves where the depth of what
  is behind them leads. Grass has no mirrors and is not found by the rays, only seen behind other things.
- The first picture, and the first after the eye has jumped, have none. Parallel views never do.
- `Quality::mirrors` says how many steps a ray takes at most: 64 at `high`, 128 at `best`. `low` and `medium`
  have no mirrors.

`tests/scene/mirrors.rs` puts things on a perfect mirror and compares the picture with one of the same things
and copies of them below the ground. 1.2 % of the picture is more than a tenth of the range off, along edges
and where something hides what it stands before. Without mirrors it is 16 %.

What it costs at 1920 × 1080 on a Radeon 740M in the yard of the Foundry at night (rounds taken in turns):

| | Without | With |
|---|---|---|
| As it is, mostly rough stone, brick and rust | 19.2 ms | 20.6 ms |
| With a wet floor over half of the picture (roughness 0.2) | 19.4 ms | 25.1 ms |

Of that, 0.2 ms is for how near everything is, 0.3 ms for the last picture at half size, and the rest for the
rays. Surfaces that are too rough send none.

[Unreal's screen space reflections](https://dev.epicgames.com/documentation/en-us/unreal-engine/screen-space-reflections-in-unreal-engine)
have the same limits, and smooth rough mirrors over several pictures. Its Lumen goes on with rays through the
world where the picture ends, which this renderer does not.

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

## Materials of nodes

What a thing wears in place of its own material comes from the crate
[`materials`](../materials/docs/MATERIALS.md), which turns nodes into a few functions. They go into the shaders of
models before any light falls on the surface, so nothing after that knows about them.

On a Radeon 740M at 1920 × 1080, one surface that fills the whole picture, against the same with a material of a
model (`cargo run --release --example graph_cost`). Lowest and highest of three runs, while other programs were
compiling:

| Material | More time on the GPU | Until it shows the first time |
|---|---|---|
| Only numbers | -0.6 to 0 ms | 0.3 to 0.5 s |
| `pulsing_lines` | -0.3 to 0.4 ms | 0.3 to 0.5 s |
| `water`, two noises that move | 1.4 to 1.6 ms | 0.4 to 0.6 s |
| `dissolve`, also while depth is drawn | 2.8 to 3.1 ms | 0.3 to 0.5 s |
| `snowed_on` | 2.9 to 3.9 ms | 0.4 to 0.6 s |
| `rusty_metal` | 4.7 to 5.4 ms | 0.3 to 0.6 s |
| `wet_stone`, cells and a noise in three layers | 5.2 to 6.0 ms | 0.4 to 0.6 s |
| `lava` | 4.7 to 5.9 ms | 0.4 to 0.7 s |

A difference of half a millisecond is the clock of the card, not the material. `hologram` is see-through and draws no
depth, so it cannot be compared. Noise is what costs, and a picture of it is cheaper where one will do. Turning the
nodes into text takes less than half a millisecond, and checking it 9 to 29 ms on another thread. The times until it
shows are for shaders that the driver has never seen (`MESA_SHADER_CACHE_DISABLE=true`).

A hundred balls. Those of one material in the last column are from a single run:

| | GPU, ms | Preparing on the CPU, ms | Draws | Until all shaders are there |
|---|---|---|---|---|
| With the material of the model | 7.6 to 9.1 | 0.7 to 1.1 | 4 | |
| In one material | 7.6 to 8.9 | 0.6 to 1.1 | 4 | 0.6 s |
| In one with other numbers on each | 7.7 to 9.4 | 0.9 to 1.4 | 103 | 0.7 s |
| In a hundred instances of one | 8.2 to 8.8 | 1.0 to 1.7 | 103 | 1.0 s |
| In a hundred different shaders | 9.5 to 9.9 | 1.6 to 2.1 | 139 | 18 to 19 s, and 1.5 s if the driver has seen them |

Pictures go on meanwhile, and each thing changes as soon as its own shaders are there. Things that wear the same with the
same numbers are drawn together, and others one by one.

## Compressed pictures

Graphics cards read pictures that are compressed in blocks of 4 × 4 pixels as fast as others, and they take a quarter of
the memory. `SceneRenderer::compress_pictures` gives the renderer a folder for them (`picture_blocks::Store`). Games and
Studio use `.broadsword/pictures` in the project, or the cache folder of the user where the project is read-only.

| Picture | Kept as |
|---|---|
| Colours, also with holes, and glow | BC7 |
| Roughness, metalness and others with several numbers | BC7 |
| Occlusion and others of which one channel counts | BC4, an eighth of the memory |
| Normal maps | BC5, and shaders work out the third number |
| Normal maps of ground, whose length counts too | BC7 |
| Skies | BC6H |

The first start shows every picture as it is. Once nobody has asked for one for two seconds, a single thread compresses
them with all their smaller sizes and writes them down under a sum of their contents. Models change to them while the
game runs, 2 MB in each frame. Ground, skies, particles and pictures of node materials have them from the next start on.
Decals share one texture and are 512 pixels wide, so they are compressed at once, in a quicker way.

These stay as they are: sides that are not multiples of 4, fewer than 64 × 64 pixels, pictures that are to be seen pixel
by pixel, the normals and roughness of decals, and everything on cards without BC. The folder holds up to 2 GB, and what
was not used for longest goes first. At most 256 MB wait in memory; what is beyond that has its turn at the next start.

The 55 pictures of the two example levels, measured with `cargo run --release -p picture-blocks --example blocks_cost`:

| | 2048 × 2048 with all sizes | Mean, worst |
|---|---|---|
| Colours | 0.29 s on one thread | 43.7 dB, 33.2 |
| Colours, the quick way of decals | 0.07 s on six threads | 42.0 dB, 32.0 |
| Roughness and metalness | 0.68 s | 39.0 dB, 31.4 |
| One channel | 0.19 s | 43.3 dB, 38.6 |
| Normal maps | 0.47 s | 36.4 dB, 30.5, or 1.6 degrees |

The levels on a Radeon 740M that shares its memory with the processor, while other programs were compiling. Memory is
what the renderer has given out. A start is the whole program with one picture, the median of eight runs, or of four for
the second start. Single runs were between 1.7 and 8.6 seconds in the Foundry and between 3.0 and 29 in the wood, with
and without compressed pictures, so these differences say little:

| | Foundry before | Foundry | Wood before | Wood |
|---|---|---|---|---|
| Memory after the first start | 303 MB | 217 MB, 5 s after the first image | 221 MB | 166 MB |
| Memory from the second start on | 303 MB | 209 MB | 221 MB | 161 MB |
| GPU at 1920 × 1080 | 14.0 to 15.5 ms | 13.6 to 14.7 ms | 31.5 to 32.4 ms | 30.5 to 30.7 ms |
| First start | 2.4 s | 2.5 s | 4.0 s | 4.7 s |
| Second start | | 2.8 s | | 4.6 s |

The images differ by 0.7 of 255 on average in the Foundry (44.7 dB) and by 0.5 in the wood (43.4 dB).

| | Colours | When | Large pictures |
|---|---|---|---|
| Here | BC7 | In the background while the picture shows | Whole |
| [Unreal](https://docs.unrealengine.com/4.27/RenderingAndGraphics/Textures/TextureCompressionSettings) | BC1 or BC3, BC7 if asked for | At import | [Only the sizes in view](https://dev.epicgames.com/documentation/en-us/unreal-engine/streaming-virtual-texturing-in-unreal-engine) |
| [Unity](https://docs.unity3d.com/2023.2/Documentation/Manual/texture-compression-formats.html) | BC1 or BC3, BC7 if asked for | At import | |
| [Godot](https://docs.godotengine.org/en/stable/tutorials/assets_pipeline/importing_images.html) | BC1 or BC3, BC7 if asked for | At import | |

BC1 takes half of the memory of BC7 and shows more steps in soft colours. What is missing here: loading only the sizes
that are in view, packages that bring their compressed pictures along, and skipping the reading of a PNG or JPEG whose
compressed picture is there.
