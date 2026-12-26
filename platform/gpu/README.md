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
- A smooth surface mirrors the sky as far as it is open, and never what stands around it.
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

## Smooth edges and pictures made larger

`Smoothing::Samples` takes four samples of the shape of things for each pixel, and every picture stands alone.
`Smoothing::Temporal` takes one, in another place for each picture, and pictures add up at the full size of the
target. All levels of quality start with samples, and a player can choose.

- Everything that moves says where it was: things, joints, morph targets, plants and grass in the wind, and the
  camera. Things need a `Placed::key` for that. Zero is for what never moves.
- What was hidden in the last picture starts afresh. What the samples around a pixel do not bear out is pulled to
  the nearest colour that they do, except where they have just missed a wire or another thin thing. Thin is what
  is nearer than both of its sides.
- Particles and glass have no depth, so the colour they add says where the last picture counts for little.
- A view that is only drawn when something changes, as in an editor, should call `set_stills(true)`. What has
  gone would stay in it, as no later picture comes to fade it.
- The first picture and one after `Frame::cut` stand alone, and so does one after the camera has jumped. When the
  scene gets more or fewer pixels to keep to its time, what has added up stays.
- The same sequence always gives the same pictures. A `SceneCapture` has four samples unless it is asked to
  go through a sequence.

The method is written for this renderer from what is published: how to add pictures up
([Karis 2014](https://advances.realtimerendering.com/s2014/)), how to tell what no longer holds
([Salvi 2016](https://developer.nvidia.com/gdc-2016)), and the
[documentation of FSR 2](https://github.com/GPUOpen-Effects/FidelityFX-FSR2). It has none of their code.

`cargo run --release --example smoothing` plays the same clips of a yard with trees, grass, wires, leaves and
rolling balls both ways and compares them with 16 samples at twice the size. This is how far they are off at
1280 × 720, of 255, and how much more they change between pictures than they should. On a Radeon 740M the
left one took 13.4 ms and the right one 12.7 ms:

| | Samples, 819 × 461 | | Temporal, 768 × 432 | |
|---|---|---|---|---|
| | Off by | Flicker | Off by | Flicker |
| Nothing moves but the wind | 10.9 | 2.9 | **8.5** | 2.9 |
| The camera moves slowly | 11.1 | 12.6 | **10.2** | **11.5** |
| It walks | 10.6 | 14.6 | 10.5 | 14.5 |
| Balls roll past fast | 10.9 | **3.4** | **9.1** | 4.2 |
| The camera goes sideways fast | **11.0** | **14.5** | 11.8 | 15.9 |

What it is not good at:

- With all pixels and a camera that moves, four samples are closer: 6.6 against 8.3 when it moves slowly, and
  6.6 against 9.1 when it moves fast.
- A wire a third of a pixel wide looks dotted in places while the camera moves.
- The edge of something fast shows small steps at 0.6 of the size, and a surface that moves fast a faint grid.
  Sparks are a little dimmer.

What it costs at 1920 × 1080 on a Radeon 740M, in milliseconds. Rounds were taken in turns while other programs
were compiling, which slows the card down by about half, so compare only within a line:

| | Samples | Temporal | Finding the way back | From samples to pixels |
|---|---|---|---|---|
| The yard, all pixels | 29.8 | 30.7 | 3.2 | 1.3 → 2.3 |
| 0.77 of its size | 24.4 | 24.9 | 2.2 | 1.0 → 2.4 |
| 0.6 of its size | 18.4 | 18.7 | 1.4 | 0.7 → 2.5 |
| The level "wood", all pixels | 23.6 | 20.1 | 0.9 | 0.7 → 1.6 |
| A wave of Foundry, all pixels | 18.4 | 18.0 | 1.4 | 1.4 → 1.8 |
| The same, 0.5 of its size | 7.5 | 9.0 | 0.4 | 0.4 → 1.5 |

Depth and solid surfaces get cheaper. A scene with little in it saves less than the new steps cost. In the two
games things that move by themselves were not followed yet, which costs a little more.

The two fragment passes of [Snapdragon GSR 2](https://github.com/SnapdragonStudios/snapdragon-gsr) (BSD-3-Clause)
were tried in place of these on the same clips, with colours compressed first because its limits are made for 0
to 1. They took about as long, and were further off in every clip at 960 × 540:

| 0.6 of the size, off by | Still | Slow | Walk | Fast balls | Sideways |
|---|---|---|---|---|---|
| Four samples | 12.5 | 12.6 | 12.0 | 12.5 | 12.6 |
| GSR 2 | 11.5 | 13.5 | 13.1 | 12.2 | 14.5 |
| Here | 9.0 | 10.9 | 11.1 | 9.7 | 12.4 |

| | Pictures add up at | Thin things | Particles and glass | Time its makers name |
|---|---|---|---|---|
| Here | The full size | Found by depth, for everything | Found by the colour they add | |
| [Unreal's TSR](https://dev.epicgames.com/documentation/en-us/unreal-engine/temporal-super-resolution-in-unreal-engine) | The full size, or twice that at its highest levels | [Found](https://dev.epicgames.com/documentation/en-us/unreal-engine/thin-geometry-detection-with-temporal-super-resolution), on by itself with Nanite foliage only | A layer of their own, or a node in the material | 1.5 ms in Fortnite on current consoles |
| [Unity's STP](https://docs.unity3d.com/Manual/urp/stp/stp-upscaler.html) | Its manual does not say | Its manual does not say | Its manual does not say | |
| [Godot](https://docs.godotengine.org/en/latest/tutorials/3d/resolution_scaling.html), with AMD's [FSR 2](https://github.com/GPUOpen-Effects/FidelityFX-FSR2) | The full size | Found by brightness | A mask that the game draws | 1.3 ms on an RX 590 for 1080p at 1.5 times |

These were not run side by side with this renderer, so nothing here says whose picture is better.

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
