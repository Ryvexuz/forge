# gpu

Node `1.2` GPU abstraction (`groups/shell/gpu`, `wgpu`):
- Multi-backend adapter selection (`vulkan`, `dx12`, `gl`)
- Buffer upload/readback, compute shader dispatch (`prefix_sum.wgsl`, `matmul.wgsl`), and render pipeline (`triangles.wgsl`)
- Pure std CPU references (`reference`) and dual-backend parity harness (`examples/parity.rs`)

## Starting quickly

Drivers compile the shaders of a scene when its pipelines are made: about 90 for the first picture of an example,
up to two seconds each on an NVIDIA card. Three things keep that short:

- What the driver compiled stays on the disk. Drivers keep it as well, but in one folder of limited size for all
  programs, and once that is full every start compiles everything again. `keep_pipelines_in(folder)` gives a program a
  file of its own for each card, 1 to 6 MB. It is named after the sum of all shaders, checked before use and
  started over when damaged. Games and the Studio have theirs below the cache folder of the user, tests below the
  folder that Cargo builds in.
- `Pipelines` and the shaders of materials are compiled side by side on the threads of `core/threads`.
- A pipeline for something that no picture has shown yet, such as glass or lines instead of surfaces, is made for the
  first picture that needs it (`Rare`).

So pipelines are made with `gpu::render_pipeline` and `gpu::compute_pipeline`, which count them (`pipelines_made`),
and not with the functions of the device.

From the start of `broadsword-game` to its first finished picture, 1920 × 1080, `high`, with the driver's own cache
off, by the clock while other programs were compiling:

| | Before | First start | Later starts |
|---|---|---|---|
| Foundry, RTX 4050 | 36 to 50 s | 7.2 s | 1.5 s |
| Night Watch, RTX 4050 | 84 s | 7.1 s | 1.5 s |
| Wood, RTX 4050 | | 6.9 s | 1.8 s |
| Foundry, Radeon 740M | | 4.3 s | 1.9 s |
| Night Watch, Radeon 740M | | 4.0 s | 1.4 s |
| Wood, Radeon 740M | | 3.6 s | 1.9 s |

## Simpler versions of models

Every model gets up to nine simpler versions of itself while it loads, and nobody has to ask for them or look after
them. They are made by our own simplifier (`core/adaptive-geom`), which follows
[meshoptimizer](https://github.com/zeux/meshoptimizer) (MIT) in places and replaced it here.
Versions are further lists of triangles. What bends uses the vertices of the model, everything else gets new ones where
those fit better. Models with 30,000 triangles or more are cut into pieces that come in several sizes instead, so that
their near side can be fine while the rest is coarse. Each says how far it strays from the model, and
a picture takes the simplest one that strays by less than `Quality::models` says: one pixel at `high`. The same
one is drawn for depth and shadows, so that a surface never shades itself.

- What bends keeps the rings it bends at. The way joints and morph targets move a vertex counts like a place it
  is at, so an elbow stays round although the arm was straight when it was made simpler.
- Pictures move no further on the surface than the surface itself, and light may fall a little differently only
  as far as the shape changes. A flat face next to a round one stays flat: how much a direction turns is weighed by
  the area that turns, so a large face that tips a little counts as much as a small one that tips far.
- What strays by a good part of the whole model counts for more than its pixels, because it shows all over it. So a model
  jumps less from one shape to the next while somebody comes closer.
- Parts with different materials meet at vertices that stay, so no gaps open between them.
- A part that is smaller than what may stray goes away altogether.
- Each leaf or needle of a tree may be smaller than a pixel, but the tree would be bare without all of them. So they go
  one by one, and those that are left grow for those that are gone. What bends keeps its vertices, so there leaves cannot
  grow: no version of a larger part of it has less than 70 % of its surface.
- Models with fewer than 48 triangles have none, and neither has a version that would save less than 30 % over
  the one before.
- Copies of plants and stones (`Stand`) take them too, each by its own distance and size. Plants also have [versions with
  fewer leaves](../../domains/game/game-runtime/docs/STREAMING.md#what-grows-on-it) (`Model::lighter`): needles and leaves
  are small pieces beside each other, which cannot be joined into larger ones without changing the plant. Whoever made
  the plant can do better than leave some out, so `Model::simpler_from_document` reads the versions that a file has
  (`MSFT_lod`), and those are taken first.
- What leaves cost is the pixels their cards cover, painted or not. Below the firs of `examples/wood` the depth of
  all takes 17 ms at 1920 × 1080 on a Radeon 740M: 3.5 for the vertices, 13 for pixels of which the pines leave 72 %
  empty. A simpler shader saves one, and sorting the cards of a tree nothing.

Making them takes long, so they are kept on the disk with the compressed pictures (`compress_pictures`), under a
name that is worked out from the model, and exported games bring theirs. The street of the Bistro, 144 models with
2.8 million triangles, needs 9.1 s of processor time for them the first time: its first picture is there after
8 s, and on later starts after 2.5 s. Who changes how they are made has to raise `VERSION` in `cuts.rs`.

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
coarser together, again and again (`core/adaptive-geom/src/tree.rs`). The edge around such a group stays as it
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
much memory as the triangles again.

| | Here | [Unreal's Nanite](https://dev.epicgames.com/documentation/en-us/unreal-engine/nanite-virtualized-geometry-in-unreal-engine) |
|---|---|---|
| Chosen for each | Piece of up to 128 triangles | Cluster of up to 128 triangles |
| Drawn by | The usual pipelines, from one list for each part | A visibility buffer, small triangles by a compute shader |
| What is hidden behind other things | Left out, by the depth of the picture before | The same |
| Loaded | As a whole | In pages, as they are needed |
| Models that bend | Whole versions | Pieces as well |

## What stands behind other things

With `Quality::hiding` models that stand wholly behind something are not drawn, and neither are such pieces of
large ones (`src/scene/hiding.rs`, `shaders/scene/behind.wgsl`). The card does it in two steps, after
[Haar and Aaltonen 2015](https://advances.realtimerendering.com/s2015/aaltonenhaar_siggraph2015_combined_final_footer_220dpi.pdf):

1. It keeps how far away the furthest thing is in each square of the last picture, for squares of 4 by 4 pixels
   and for ever larger ones. What is nearer than that somewhere goes to the pass for depth.
2. The squares are made anew from the depth that gives. What was left out is held against them once more, and
   added where it was wrong. So nothing is missing when the eye turns or a door opens.

- It counts for models and pieces, not yet for plants, ground, grass, `World`s and shadows.
- Only one pixel of four is looked at, and its neighbours always count as well. Something that shows through gaps
  that are all narrower than two pixels may be left out.
- It takes about 0.7 ms on a Radeon 740M in 1920 × 1080, as much as 100,000 triangles. So it only runs where the
  picture has 200,000 or more, and rests for two seconds when it found less than half of that to leave out.
- `SceneStats::triangles` are those that were drawn, as far as the card has told.

`cargo test -p gpu --test scene hiding::time -- --ignored --nocapture` measures it: in a street with walls on both
sides and 40 boulders of 28,000 triangles behind them, 0.17 of 1.15 million triangles are left, and the picture takes
20.6 instead of 23.8 ms. Pictures with and without it are the same to the last bit
(`pictures_are_the_same_without_what_is_hidden`). Scenes in which pixels cost more than triangles gain nothing.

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

Most turns go to probes that have much to learn. Those that have had 18 rounds share a quarter of them, and those
next to things that keep moving three eighths. A lamp that changes makes the probes it reaches start again when
what changes there is more than a fifth of the light of all lamps. So a flame may flicker and sparks may fly, and
one that dies down is noticed all the same. Rays find the 64 lamps that give the most near the eye, and lamps
beyond those do not wake probes. Nor does a lamp that flashes: next to one that keeps changing they go on slowly.

Rays walk two trees, one of things and one of the triangles in each, in a single loop. A node holds four boxes
of 48 bytes in all, and the nearest is next (`src/scene/bounce/tree.rs`). Things that are long or large, such as a
street that is one model, are in the upper tree with several of their branches, so that rays do not enter all of it.

Where the graphics card has units for rays (`VK_KHR_ray_query`) it builds both trees itself, and those units walk them
(`src/scene/bounce/units.rs`, `units.wgsl`). They find the same. `Quality::ray_units` turns them off. By day in the
Bistro, 1920 × 1080 on a Radeon 740M:

| | Bounced light | What smooth surfaces mirror |
|---|---|---|
| Shaders, as they were | 6.5 ms | 5.8 ms |
| Shaders that keep little for each ray, and trust their own loops to end | 4.2 ms | 3.8 ms |
| Units of the card | 2.7 ms | 2.3 ms |

wgpu calls this part of it experimental, so nothing depends on it.

- A lamp that goes out leaves a quarter of its bounced light after 10 frames, and less than a hundredth after
  90. What a lamp or the sun gives directly changes at once.
- When the sky changes at once, as from day to night, all that probes know is first made as much darker as the sky has
  become, and then they learn it anew. A room is right within a frame or two, and within 3 of 255 after a third of
  a second where a lamp stays on. A sky that jumps again within a second, as with lightning, fades instead.
- Walls should be thicker than a tenth of a metre. Next to things much smaller than 1.25 metres, such as the
  frame of a window, light is less exact.
- Leaves with a diffuse transmission pass on what falls on their other side, in its own colour. Rays see a crown of
  256 triangles or more as only as many whole leaves as its alpha says are there on average, and plants less than two
  metres wide only within 12 metres. Probes that the eye sees something around have four times as many turns.
- What bends on its joints, such as a character, gets bounced light and does not pass it on. What it keeps from
  its surroundings comes from [rods](#figures). A part that hangs on one joint, such as a door or a lantern in the wind, does both where it is now, and so does the rest
  of its model. Trees, bushes and stones do, unlike grass and flowers.
- A level may be one large model. For rays it comes apart into pieces of up to 40,000 triangles that are close
  together, and those that are nearest have room first. `SceneStats::left_out` says how many have none; games
  and Studio tell the user. The ground counts within its fine part, and not in the far distance.
- Metal and other smooth surfaces show the room around them, also what is not in the picture. Probes keep the
  colour of what they see in 14 × 14 directions, from the same rays, and how far away it is, so that it stands
  in the right place. That is as soft as a surface of roughness 0.25. Rougher ones mix it with the even light
  around them, and from 0.65 on they take only that. [Mirrors](#mirrors) and [outlooks](#outlooks) add what is
  sharp.
- What the sky gives without anything in front of it is known exactly, and 64 rays are a poor measure of it. So rays
  say which part of it is open, and that part is taken of the exact light. Probes keep for each direction how much of
  the light is that of the open sky. On surfaces where it is nearly all, how it changes with the direction and what is
  mirrored come from the sky itself.
- What is small and bright in a photographed sky, as the lamps of a studio, a ray seldom meets by chance. Up to half of
  the rays look for it, the more the more of the light comes from there, and all count less the more likely they were to
  go where they did (Veach and Guibas 1995). A room with one such lamp outside its windows is 7.7 of 255 off paths of
  light, and 11.3 without that.
  The pass for one pixel in four finds that out, as it knows how the triangle faces. Doing it in the scene pass costs
  1 ms more in the Foundry (740M, 1080p), as so large a shader then runs for a fifth fewer pixels at once.
- A probe keeps its light for 36 directions, and blending four of them levels what is brightest and darkest. So they
  only hold how much each differs from an even slope, which is put back after blending.
- Corners and gaps in bright things are less dark than in dark ones, as light goes on from side to side there
  (Jimenez et al. 2016, "Practical Realtime Strategies for Accurate Indirect Occlusion").
  At the foot of a step it is within 0.04 of the sum for dark and for bright material.
- Small things that glow light what is around them as [lamps](#things-that-glow) do.
- `Quality::bounce` says how many probes have a turn in each frame: 96 at `medium`, 192 at `high`, 512 at
  `best`. At `low` there is no bounced light.
- With a budget (`SceneRenderer::set_budget`) the rays, those for outlooks too, take a quarter of it at most.
  They may take more while a picture of full size leaves the time for that. So in a street full of models fewer
  probes have a turn, down to an eighth, and the picture ends up the same but later. A smaller picture does
  not make rays faster, and the budget counts on that when it chooses a size.

`tests/scene/bounce.rs` compares a room of ten metres by eight, with two windows and coloured walls, with a
path tracer that it brings along. On the whole a picture is 3.9 of 255 off, and 121 without bounced light.
In a closed room whose walls glow the light adds up to within 0.4 % of what it has to be.
A floor of metal between walls of different colours, none of them in the picture, is 25 % off what the sum over
all directions says at a roughness of 0.25, 23 % at 0.4 and 16 % at 0.6, mostly as it is too even. Without
what the probes see it was 100 %, 85 % and 44 %.

What it costs at 1920 × 1080 on a Radeon 740M (best of rounds taken in turns):

| | Bounced light itself | Solid surfaces | Whole picture |
|---|---|---|---|
| A house with two rooms | 1.3 ms | 3.9 → 4.8 ms | 7.3 → 9.7 ms |
| The yard of the Foundry at night | 2.2 ms | 6.8 → 8.7 ms | 13.4 → 17.6 ms |
| A wood with grass | 3.7 ms | 13.2 → 16.4 ms | 31.5 → 38.0 ms |

The first column is with probes that are still learning. Once nothing changes any more they rest. These numbers are
from before rays walked both trees in one loop with four boxes at a time. That took the light itself in a street of
2.8 million triangles, which never rests while the eye moves, from 12.4 to 6.5 ms, at 960 × 540 in the yard of the
Foundry from 3.2 to 2.5 and in a wood from 3.3 to 2.2.

| | What it is | What it leaves out |
|---|---|---|
| Here | Probes that trace triangles, and [a ray for each pixel in four of what is smooth](#rays-for-what-is-smooth) | Things with joints, grass |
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
target. `high` and `best` start with temporal, `low` and `medium` with samples, and a player can choose.

- Everything that moves says where it was: things, joints, morph targets, plants and grass in the wind, and the
  camera. Things need a `Placed::key` for that. Zero is for what never moves.
- What was hidden in the last picture starts afresh. What the samples around a pixel do not bear out is pulled to
  the nearest colour that they do, except where they have just missed a wire or another thin thing. Thin is what
  is nearer than both of its sides.
- Particles and glass have no depth, so the colour they add says where the last picture counts for little.
- A view that is only drawn when something changes, as in an editor, should call `set_stills(true)`. What has
  gone would stay in it, as no later picture comes to fade it.
- The first picture and one after `Frame::cut` stand alone, and so does one after the camera has jumped. A cut also ends
  what mirrors, light in the air and exposure know of the last picture. When the
  scene gets more or fewer pixels to keep to its time, what has added up stays.
- Surfaces take their pictures one size finer than one sample for each pixel asks for, as several of them meet in a
  pixel. What has added up is sharpened a little on its way to the screen, never in what adds up.
- Which part of a pixel far leaves cover is chance, and each picture takes the next number along the golden section.
  Few in a row are then far apart, and no dots stay in front of the sky.
- The same sequence always gives the same pictures. A `SceneCapture` has four samples unless it is asked to
  go through a sequence.

The method is written for this renderer from what is published: how to add pictures up
([Karis 2014](https://advances.realtimerendering.com/s2014/)), how to tell what no longer holds
([Salvi 2016](https://developer.nvidia.com/gdc-2016)), and the
[documentation of FSR 2](https://github.com/GPUOpen-Effects/FidelityFX-FSR2). It has none of their code.

`cargo run --release --example smoothing -- domains/game/game-runtime/examples/wood/models` plays the same clips of a
yard with trees, grass, wires, leaves and rolling balls both ways and compares them with 16 samples at twice the size.
This is how far they are off at 1280 × 720, of 255, and how much more they change between pictures than they should.
At less than full size temporal gets fewer pixels, as its last steps take longer:

| Off by / flicker | Samples, all pixels | Temporal, all pixels | Samples, 819 × 461 | Temporal, 768 × 432 |
|---|---|---|---|---|
| Nothing moves but the wind | 15.4 / 4.5 | **13.4** / **3.9** | 18.5 / 4.2 | **16.8** / 4.2 |
| The camera moves slowly | 15.4 / 16.0 | **14.8** / **15.4** | 18.7 / 17.4 | **18.5** / **17.2** |
| It walks | 15.6 / 21.7 | **15.3** / **21.3** | **19.2** / **26.7** | 19.6 / 27.2 |
| Balls roll past fast | 15.3 / 4.9 | **13.6** / **4.7** | 18.5 / **4.8** | **17.1** / 5.3 |
| The camera goes sideways fast | 15.4 / **20.6** | 15.4 / 21.2 | **18.6** / **25.0** | 18.8 / 25.5 |

In whole levels with all their pixels at 1920 × 1080, against 32 pictures of the same moment averaged. Off by how
much, of 255, over 25 pictures of each clip. Thin things are pixels lighter or darker than what is two pixels away on
both sides:

| | Samples | Temporal | Samples, thin things | Temporal, thin things |
|---|---|---|---|---|
| A clearing in the wood, standing | 7.3 | **4.9** | 13.3 | **9.3** |
| A clearing in the wood, walking | 7.3 | **6.7** | 12.3 | **11.5** |
| A clearing in the wood, turning | 7.1 | **6.4** | 11.8 | **10.8** |
| Firs close by, standing | 11.8 | **8.4** | 17.5 | **11.7** |
| Firs close by, walking | 11.2 | **9.7** | 17.4 | **15.4** |
| Trees in a meadow, standing | 8.7 | **6.4** | 12.5 | **9.6** |
| Trees in a meadow, walking | 8.8 | **8.4** | **12.5** | 12.6 |
| Firs on far hills, standing | 7.9 | **4.2** | 11.2 | **6.4** |
| Firs on far hills, walking | 8.1 | **6.2** | 11.4 | **9.2** |
| A street of the Bistro, standing | 6.4 | **5.1** | 9.2 | **6.5** |
| A street of the Bistro, walking | 6.4 | **6.1** | 9.5 | **9.1** |
| A street of the Bistro, turning | 6.6 | **6.4** | 11.2 | **11.1** |
| A yard at night, standing | 1.8 | **1.4** | 4.7 | **4.2** |
| A yard at night, walking | 2.2 | 2.2 | 5.2 | **5.1** |
| A yard at night, running | 4.4 | 4.5 | 5.9 | **5.2** |
| A yard at night, turning | 2.9 | **2.5** | 5.7 | **4.7** |
| A gate of Foundry, standing | 3.1 | **2.2** | 7.9 | **6.5** |
| A gate of Foundry, walking | 3.5 | 3.5 | **8.7** | 9.0 |

Light dots in the firs on the far ridge, which are pixels lighter than all around them by 20 or more: 518 with samples,
36 with temporal and 74 in the average of 32. While one walks they are 492, 41 and 88.

What it is not good at:

- A wire a third of a pixel wide looks dotted in places while the camera moves, and what moves is softer than with
  samples: it keeps about 90 % of the finest contrast, and samples 105 %, as they add steps of their own.
- A balcony or a roof line that is seen sharply with samples is a little further off while one walks past it.
- After a cut the first picture has a single sample. It is as close as four samples from the second picture on.
- Light in the air that follows a torch comes a little late both ways.
- The edge of something fast shows small steps at 0.6 of the size, and a surface that moves fast a faint grid.
  Sparks are a little dimmer.

What it costs at 1920 × 1080 on a Radeon 740M at quality `high` with all pixels, in milliseconds. Three rounds of
both in turns, 40 pictures of the same moment each:

| | The level "wood" | | The yard of "night_watch" | | A street of the Bistro | |
|---|---|---|---|---|---|---|
| | Samples | Temporal | Samples | Temporal | Samples | Temporal |
| Depth | 6.9 | 3.0 | 0.9 | 0.3 | 5.5 | 2.5 |
| Solid surfaces | 18.2 | 10.1 | 12.5 | 11.5 | 14.8 | 11.5 |
| Less light in corners and gaps | 2.0 | 1.6 | 2.1 | 1.7 | 2.5 | 2.0 |
| Finding the way back | – | 0.9 | – | 0.9 | – | 1.3 |
| From samples to pixels | 0.8 | 1.9 | 0.8 | 2.1 | 1.0 | 2.3 |
| Bloom, tone and what lies on top | 1.8 | 2.5 | 1.8 | 2.4 | 2.0 | 2.7 |
| **All of it** | **41.9** | **31.8** | **23.5** | **24.6** | **37.1** | **33.8** |

With four samples a pixel at an edge is shaded once for each surface in it, and leaves are all edges. A scene with few
of them saves less than the new steps cost. Temporal takes 7 to 15 MB more on the card.

Half of the size is as small as pictures get. A limit of 8 ms leads there in both games and is not kept in either.
There temporal costs more than samples, as its last steps work on all pixels of the screen.

The two fragment passes of [Snapdragon GSR 2](https://github.com/SnapdragonStudios/snapdragon-gsr) (BSD-3-Clause)
were tried in place of these on those clips, with the plants and the filter of that time, and with colours compressed
first because its limits are made for 0 to 1. They took about as long, and were further off in every clip at
960 × 540:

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

### Where one pixel of four ends and the next begins

Light nearby and occlusion are known for one pixel of four, so at an edge a pixel has to choose. It blends the two
next to each other of the four around it that are closest to the plane of its own surface, which it knows from how
fast the distance changes there. To compare distances alone is not enough: a window bar ten centimetres in front of
a wall counted as the wall, and both had steps of two pixels where they meet. Something thinner than two pixels may
have none of the four, and then gets the light of what is behind it.

In Bistro at night 70,000 of 2 million pixels were more than 60 of 255 away from a picture with four times as many
pixels, and 29,000 are now. With the light known for every pixel it would be 23,000. (The first of two
places. In the second it is 48,000, 20,000 and 17,000.)

The four samples of a pixel are weighed by how bright the picture shows them, exposure included. Otherwise an edge
that is dim as light and bright on the screen, as at night, takes the bright side and has steps.

## Things that glow

Probes are too far from each other for the light of a lit window, a hot bar or a screen: few of their rays meet
it, and a bar on the ground lights them from below, which the ground gets nothing of. So where light bounces,
small things that glow become lamps by themselves. When a model is loaded its glowing triangles are put together
to flat rectangles, by the way they face and where they are, at most twelve in each place of 2.5 metres, each with the light that its picture
has there; what glows on all sides and is smaller than a head becomes a ball. A rectangle lights as a panel lamp
does, exactly for its shape. From a range of three metres on both cast shadows, and what is inside of a ball or
touches it, such as the bulb of a lantern, does not stand in its light. The light of most of them is worked out
together with the bounced light, for one pixel in four, and so is where it comes from and how wide it is. From
that rough surfaces get a highlight. On smooth ones [mirrors](#mirrors) show the thing itself.

Bars and frames are often thinner than two pixels, and face another way than what is next to them. So the
strongest balls light each pixel for itself. Only their shadows still come from the pass for one pixel in four,
in a picture with four channels. Lamps next to each other have different ones, and at each place the lamp that
gives the most there leads its channel. So every place has its own four, however many there are in the picture.
What the others give, and that of a lamp that is about to be overtaken, comes the other way.

In motion the pass for one pixel in four finds the light of every second one, like the fields of a chessboard, and
the rest takes what the last frame found there, moved to where it is now. That goes for what is still in view, at
the same distance and out of the reach of figures, which move; all else is found at once. A lamp that suddenly gives more
or less than a twentieth of the brightest one starts everything anew, as do a cut and a change of quality. What is kept
came from the pass itself and never from what was kept before, so nothing trails or fades in. A moving picture is on
average 0.1 of 255 off one that finds all of it, and stills find all of it (`light_that_is_kept_for_a_frame…` in
`tests/scene/glows.rs`).
In Bistro at night that saves 1.4 of 6.9 ms (740M, 1920 × 1080). Where nothing glows all of it is found, as looking up
what was found takes longer than that saves.

- A bar 1.2 metres long on a floor lights it within 10 % of what adding up its surface gives. Before, the floor
  stayed dark. Its highlight on a half rough floor is within 7 % of that of a placed panel lamp, and 17 % right
  beside it.
- What is larger than 2.5 metres both ways, and solid things thicker than 0.9 metres that glow as a whole, stay
  with the probes.
- What is small and gives less than a hundredth of a lamp of strength one lights nothing, though it glows in the
  picture. Left to the probes, a blue bulb of a string of lights once made a whole front blue when a ray met it.
- Where there is a lamp right next to it, that is there for the same light, and the thing gets none of its own.
- `Quality::glows` says how many there are in a picture: 12 at `medium`, 32 at `high`, 96 at `best`, and
  `Quality::sharp_glows` how many of them may light each pixel for itself: 8, 16 and 48. Before one goes it fades.
- What gives less than a fiftieth of the light that a place has already is left out there, for its shadow would
  cost as much as that of the strongest. Up to three times that it fades.
- Rays of the probes do not look whether something is in the way of a ball. In a street with 35 lanterns that
  takes 4 ms more.
- What bends on its joints does not light anything yet. A part that hangs on one joint does.

The yard of the Foundry at night has more than a hundred of them. The 32 that matter most cost 1.1 ms at
1920 × 1080 on a Radeon 740M, and 0.7 ms more for their shadow maps. As ordinary lamps in the scene pass they took
11 ms.

Half of the pixels keep that light for a picture. Those that find nothing to keep go into a list and are found side by
side afterwards, as a few of them among the others would hold those up. In the Bistro at night all light on what is
seen takes 7.5 ms that way, and took 9.5.

## What a surface costs

All lighting of a surface happens in one pixel shader, in `model.wgsl` for models and in `shaded.wgsl` for ground
and simple shapes. It is long, and what decides its speed on a Radeon 740M is less the work in a pixel than how
many registers the busiest place of the shader needs, as that says how many pixels can be on their way at once:
96 or fewer let 10 groups run, more than that only 8. Rare paths count as much as others.

- What needs the most, looking into the picture and the probes for smooth surfaces, comes before all that only
  the end needs. New work belongs where little else is held.
- What is known of a surface and is needed after that is held as half floats, and directions as two numbers of 16 bits
  (`held.wgsl`). That takes 16 registers instead of 40, and no pixel of Bistro at night gets more than 21 of 255 apart
  by it, 65 of 2 million more than 4.
- A function in a loop has a single way out. With several, compilers hold all that it returns from one round to the
  next. For a lamp that was eight registers.
- Compilers put the same steps together wherever they are, and hold what they find in between. `once_more` keeps them
  from that where three registers cost more than three steps.
- What a picture does without, such as lamps, shadow maps for them, decals or mirrors, is not in the pipelines that
  draw it (`without` in `light.wgsl`). They are made in the background, and general ones draw the same until then.
- Pixels that find no light of their own in the pass for light nearby ask the probes once, for all directions.
- Maps that a material does not have, such as those of roughness or light of its own, are not read. That is about
  0.3 ms of 14 in a street where most have none.

`RADV_DEBUG=shaderstats` with `MESA_SHADER_CACHE_DISABLE=true` prints the registers of each shader ("Pre-Sched
VGPRs"). With `ps,ir,shaderstats,nocache` and `ACO_DEBUG=liveinfo` it prints how many are held at each instruction. Solid surfaces before and after this, in milliseconds at 1920 × 1080, two rounds of both in turns while
other programs were compiling:

| | Samples, all pixels | Temporal, all pixels | Samples, half | Temporal, half |
|---|---|---|---|---|
| The level "wood" | 16.0 → 12.9 | 10.6 → 7.7 | 4.6 → 3.7 | 3.3 → 2.6 |
| Foundry, first view | 17.6 → 15.0 | 15.8 → 13.4 | 4.0 → 3.5 | 4.2 → 3.8 |
| Foundry, second view | 12.8 → 10.9 | 11.7 → 9.8 | 6.2 → 5.3 | 6.1 → 5.2 |

A lit plane that fills the picture takes 5 to 6 ms with four samples:
0.8 to be drawn at all, 1.4 for the sky's light and reflection, 1.2 to 1.6 for the sun with soft shadows, 1.1 for
bounced light, and 0.3 to 0.5 each for clouds, clear air and what corners shut out. Ground with four painted layers
mixed everywhere takes 13 ms, which grows with the number of pictures it reads. In the wood that is 1.2 ms of a
picture.

## Against published pictures

Khronos publishes [44 scenes](https://github.com/KhronosGroup/glTF-Render-Fidelity) with pictures from path tracers and
from the renderers that people use in browsers. `cargo run --release --example khronos_fidelity SET OUT` draws them as
those do. Measured is the mean difference in colour (CIE76) from Blender Cycles, and compared with the median of
Filament, three.js, Babylon.js, model-viewer and the Khronos sample viewer.

| | As close to Cycles as that median, or closer |
|---|---|
| Light of the surroundings goes through everything, as in those five | 34 of 44 |
| With light that bounces and is blocked, as in games (`--bounced`) | 35 of 44 |

- The hall of Sponza is where it matters most: 2.1 off with bounced light, and 50 without, as in the other five.
  A black picture would be 3.8 off there, so that number says little about the rest: the walls inside get about
  half of the light that they should. That studio has small lamps low at the sides, which shine on the upper walls. A
  probe knows what of them reaches it, but where a ray ends, their light comes from probes that stand metres apart. The
  sun and the lamps of a level are found exactly there: a court of about the same size is 4 of 255 off paths of light
  when a sun lights it, and 13 when the picture of the sky does. So the sun of a photographed sky should also be the
  sun of the level. Shading of corners takes about a tenth, on top of what probes know of them.
- A probe keeps the light of 36 directions, and between them it blends. Under a studio with small lamps that is up to
  a tenth off, and other for each way that a face looks, so smooth things of few triangles showed their edges. As the
  light of the whole sky is known, so is how far that is off, and `mended` takes it back as far as a place has light of
  the open sky: a ball with nothing around it is 0.1 of 255 off the exact light of a studio where it was 2.6 (`bounce::a_ball_with_nothing_around_it_is_as_the_sky_lights_it`),
  and six more of these scenes are as close as the median.
- Relief in a normal map stands on a surface. What it turns to the side has part of that before it, so it gets some of
  its light from there (`beside`), and where it mirrors something from below that surface, it shows the surface with
  the surroundings in it once more (`over`). Buttons and joints get dark edges by it, as in Cycles. Of nine scenes with
  relief seven get closer, one of them by a tenth; boards of balls that are only painted as normals get up to 0.4
  further away, as Cycles bends those reflections up to the horizon and leaves it at that.
- What the pictures brought to light were mistakes for every game: flat faces that tipped when a model got simpler, a
  highlight that ended in a hard line, and shaded sides that were 15 % too bright.

With `FORGE_SHADERS=platform/gpu/shaders/scene` every program that draws takes the shaders from that folder when it
starts, and not those that it was built with, so a change to them shows without a build.

## What `high` costs, part by part

A whole picture of 1920 × 1080 on a Radeon 740M, in milliseconds. Aiming at 8 ms, `high` and `medium` are drawn at the
smallest allowed size, 960 × 540. From two rounds while other programs were compiling, so the same settings differ by
up to 3 ms between runs.

| | Wood, samples | Wood, temporal | Foundry, samples | Foundry, temporal |
|---|---|---|---|---|
| `high` | 13.3 to 16.0 | 14.0 to 15.9 | 12.7 to 15.7 | 14.9 to 16.2 |
| `medium` | 12.0 to 12.1 | 12.3 to 13.4 | 10.3 to 10.4 | 11.5 to 12.1 |
| `low` | 6.3 to 6.6 | 7.4 | 6.0 to 7.4 | 6.9 to 7.6 |

What `high` saves without one part, against `high` right before and after. Bounced light came last, as probes learn
again when it returns, and is only compared with the run before it. Where the two rounds disagree by as much as they
show, or have different signs, it is within the noise.

| Without | Wood, samples | Wood, temporal | Foundry, samples | Foundry, temporal |
|---|---|---|---|---|
| Bounced light | 1.8, 1.9 | 2.0, 2.2 | 5.6, 6.5 | 4.5, 4.2 |
| Mist | −0.1, 1.5 | 0.8, 0.0 | 0.9, 2.6 | 1.7, 1.5 |
| Bloom | 0.6, 1.3 | 1.1, 1.5 | −0.2, 0.7 | 0.4, 0.2 |
| Occlusion | 1.1, 0.9 | 0.5, 0.8 | −0.4, 0.0 | 0.5, 0.6 |
| Lamp shadows | 1.2, 0.3 | −0.5, 1.3 | 0.0, 1.2 | 0.7, 0.6 |
| Soft shadows | 0.1, −0.7 | 0.6, 0.6 | 0.4, 0.3 | 0.2, 0.1 |
| Mirrors | 0.6, −0.3 | −0.5, −0.3 | −0.4, 0.0 | 0.5, 0.5 |

## Light in the air

With `Environment::mist` the air scatters some of the light in it to the eye: beams under spots and through
windows, with the shadows that things cast in them, a glow around lamps, and a room that gets paler with
distance. The view is cut into 128 × 72 columns and 64 slices, thin near the eye and thick at 128 metres. A
compute pass finds for each cell what it scatters, of the sun, of all lamps and what glows, and of the light
around that probes know. A second one adds that up along the view, and everything that is drawn looks up
one place in the result (Wronski 2014, "Volumetric fog and lighting"). Half of the cells get a look in each frame, at
another place within them each time, and go on with what the frames before have found. One with a look and its neighbour
without are done one after the other, so that no cell waits for others.

- Even light, a lamp and the sun are within 1.5 % of adding the light up along the ray.
- What an eye that walks by at 1.8 m/s sees is within 4 % of what it sees when it stands.
- Cells behind walls are left out.
- On a Radeon 740M eight lamps with shadows that all reach the whole view take 1.8 ms at `high`, 1.2 ms at
  `medium` and 0.6 ms at `low`, whatever the size of the picture.
- In Foundry, with 47 lights near, it takes about 1.7 ms at `high`: 0.9 for lamps, of which 0.33 are looks into their
  shadow maps, 0.4 for depths and adding up, 0.2 for cells that only go on, and 0.15 for light from around.
- Light is scattered once. Mist does not take light from what lamps shine on, only from what the eye sees, and
  probes do not know about it.
- Shadows of things thinner than a cell, about a hundredth of the picture, are soft.

## Shadows of the sun that stay

Three maps of 2,048 texels hold the shadows of the sun: up to a tenth, a third and all of
`Sun::shadow_distance`. What stands still does not have to be drawn into them again and again
(`src/scene/keep.rs`), as in the cached shadow maps of Unreal and of Unity's HDRP. The world, ground, plants and
models with `Placed::still` count as still.

- The middle map without what moves is kept in a texture of its own, as is the nearest. Each frame puts it together again only
  where something moved in this frame or the last one, and draws what moves on top.
- When the eye moves on, what a map holds moves along by whole texels, and only the strips that come in are
  drawn. When something comes, goes or moves that stood still, only the places around it are.
- Plants sway, so an eighth of the middle map is drawn again in each frame. At its distance the wind moves them
  by less than a texel in eight frames. The far map shows them at rest.
- The nearest map is kept in the same way where still models of 50,000 triangles or more are in it. With fewer it
  takes less time to draw all of it. Plants near the eye are drawn in each frame, as one sees them sway. Still
  models are drawn with more detail from close by, so while the eye moves on, a sixteenth of the map is drawn again
  in each frame.
- While the sun moves the maps follow it in turns, at 60 pictures a second one at a time if a day takes a quarter of an
  hour or more. They are behind by a 64th of its width, which is how soft edges are, and by no more than a 16th if it is
  fast. Once it rests all of them are exactly where it is. In the ferry level, whose evening takes two minutes, that is
  3.3 instead of 8.6 ms of 58 in the median.
- Without light of the sun, as when it is off or below the horizon, there are no maps at all. Those that are kept
  stay for when it comes back. In [Bistro](https://developer.nvidia.com/orca/amazon-lumberyard-bistro) at night they
  took 5.1 of 39.2 ms.
- A shadow that is kept has the level of detail that its model had when it was drawn. It can be a pixel off at
  its edge when somebody comes nearer.

On a Radeon 740M with 1920 × 1080 pixels, `high`, walking, the median of 120 pictures, two rounds each that
differed by up to 7 %:

| Middle map | Drawn anew | Kept |
|---|---|---|
| Foundry at night | 0.95 to 1.0 ms | 0.17 ms |
| Wood | 1.8 to 1.9 ms | 0.29 ms |

| Nearest map | Drawn anew | Kept |
|---|---|---|
| Bistro by day, standing | 4.1 ms | below 0.05 ms |
| Bistro by day, walking and looking around | 2.8 ms | 0.5 ms |
| Foundry by day, standing | 1.1 ms | 0.7 ms |

`tests/scene/kept.rs` walks through a yard where models come, go and move, and compares pictures with those of a
renderer that has just started: at most 0.05 % of their pixels may differ.

The maps of lamps stay as well, and one is drawn again when something in it has changed. Then only the texels
around where that was and where it is now are, with all that throws a shadow there, and the map is the same as a
new one. In Foundry, where workers walk under 26 of those maps, their shadows took 1.2 to 1.7 ms before at
1920 × 1080 and 0.5 to 0.7 ms since then, and at half of the size 1.2 to 1.6 and 0.7 to 1.0.

To keep a surface from shading itself, its place is usually moved off it along the normal before the map is read.
Under a low sun that moves the edge of a shadow by five times as much, 25 centimetres on the ground of a square, and what
stands on the ground has a gap in front of its shadow. So the edge of a soft shadow is looked for from the place
itself, and what is too close to it along the light to be told from the surface is left out there. That can be a metre
under a low sun, or a real pillar. It is looked for once more from the moved place, where its shadow has had no room to
move, and the darker of the two counts.

## Corners, and small things in the sun

Where things stand close to each other less light gets in from the surroundings. With `Post::occlusion`
each pixel in four looks in two directions how high things rise to both sides of it, up to 1.5 metres away, and
works out how much of its surroundings is left (Jimenez et al. 2016, "Practical realtime strategies for accurate indirect occlusion", as in
[XeGTAO](https://github.com/GameTechDev/XeGTAO)).
On the ground in front of a step this is 0.03 off from what geometry says at most, with 1 for an open place. The
method before it was up to 0.18 off, always too bright.

The picture shows the front of things only. Each counts as 0.25 metres thick and 0.6 for each metre that it is away, and
light comes in behind it (Therrien et al. 2023, "Screen Space Indirect Lighting with Visibility Bitmask").

Probes of bounced light stand next to walls and below tables too, so their light is darker there already. Each knows
which share of what lies in a direction is within those 1.5 metres, and corners take only what is left beyond that.
Against paths of light under an even sky, for six small scenes, places are 3.2 of 255 levels off on average. Without
any corners it is 4.2, and it was 4.0 before both of this, with 7.3 of 255 too dark on average around a table before a
wall. Below that table it is still 4.3 too dark, because probes 1.25 metres apart know too little of the light there.

The same pass follows a short way towards the sun, 0.25 metres and more with the distance. It finds what shadow
maps are too coarse for: feet on the ground, and the shadow of a slab five centimetres high.

It also follows the way to the lamp that is brightest at that place, 0.6 metres and more, among those that have no
shadow maps. So feet stand on the ground in the light of a hundred lamps as well. If another one is as bright, half of
the shadow is left. Unreal has this for each lamp that asks for it
([Contact Shadows](https://dev.epicgames.com/documentation/en-us/unreal-engine/contact-shadows-in-unreal-engine)), and
Unity for up to 24 lights that do
([Contact Shadows](https://docs.unity3d.com/Packages/com.unity.render-pipelines.high-definition@17.0/manual/Override-Contact-Shadows.html)).

- Only what is in the picture counts, and things are taken to be about as thick as they look.
- Lamps with shadow maps have no such short shadows, and of the others only the brightest at each place.

On a Radeon 740M at 1920 × 1080 it takes 3.7 ms in the Foundry and 2.7 ms in the yard, 0.5 to 0.7 ms of it for how
thick things are, and the bounced light on what is seen takes another 0.1 ms to know what probes know.
That includes 1.0 ms for the distances that bounced light needs as well. Following
the light of lamps takes another 0.8 ms in the Foundry, which has dozens of them, and 0.2 ms in the wood, which has none.

## Figures

The light around and that of lamps without shadow maps pass a figure as if it were a handful of rods with round ends.
They come from the skin of the model: for each joint the area that hangs on it says where a rod lies and how thick it
is, small ones such as fingers join what is next to them, and in each picture the joints move them. Nobody has to draw
them. The nearest 32 figures count, up to 40 metres away.

- Light from around: each rod takes the light that would come from behind it, more of it on the side that light comes
  from (`past_figures`). Under an even sky, 0.4 to 2 metres next to a post, it takes 0.71 to 0.77 of what geometry says;
  15 of 100 are left out on purpose, as figures send back light themselves. For this the trunk and the limbs are enough.
- Lamps without shadow maps: up to 16 rods throw soft shadows, for every lamp that gives more than a little at a place
  (`lamp_past_figures`). Half in the shadow of a post 0.46 of the light is left, and 0.52 with a shadow map.
- Coats, hair and what a figure carries are only as thick as the skin of the joint that they hang on.

On a Radeon 740M at 1920 × 1080 and `high`, with a figure close to the camera in the yard of the Foundry, the light
around takes 0.6 ms longer and that of its many lamps 0.5 ms.

Unreal has this as
[Capsule Shadows](https://dev.epicgames.com/documentation/en-us/unreal-engine/capsule-shadows-in-unreal-engine),
with capsules from the physics asset of a figure.

## Mirrors

With `Environment::mirrors` smooth surfaces show what stands around them: a wet yard the lamps and walls, and
polished metal and glass the room. Each pixel sends a ray along the depth of the picture. It crosses empty
parts in large steps and stops at the exact pixel where it meets something, as in
[AMD's FidelityFX SSSR](https://gpuopen.com/fidelityfx-sssr/), and takes the colour from the picture before
this one. The rougher the surface and the longer the way, the softer the part of the picture that it takes.

- What is outside of the picture, or hidden behind something in it, comes from [rays](#rays-for-what-is-smooth) or
  [outlooks](#outlooks) where light bounces. Without them the surface shows what [probes](#light-that-bounces) see from there, softly, or the sky.
  Towards the edges of the picture one blends into the other.
- Surfaces with a roughness above 0.4 have no mirrors, and from 0.28 on they fade. Edges of what a rougher
  surface mirrors are sharper than they should be, as one ray per pixel does not see what is next to them.
- Glass and blended things mirror what is around them, and are in the mirror themselves where the depth of what
  is behind them leads. Grass has no mirrors and is not found by the rays, only seen behind other things.
- The picture shows only the fronts of things. Where a ray passes behind one it may meet it or not, the less
  surely the further behind. What is more than 4 times as bright as what is around it counts for less
  there, so that lamps have no streaks.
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
world where the picture ends. Here the soft view of the probes takes over.

### Outlooks

A shop window seen from the front mirrors the street behind the camera, which is nowhere in the picture. For that
there are up to 64 places around the eye from which rays have looked at everything, as cubes of 96 texels a side
(`src/scene/bounce/outlook.rs`). They stand on two grids, 4 and 14 metres apart, wherever the eye has a free line to:
one in the next room is of no use. The rays are those of the [bounced light](#light-that-bounces), so what they see is
lit by the sun, the lamps and all that light sends back, and small things that glow are there as well.

A smooth surface follows its ray through the distances in the two cubes that suit it best, until the ray is where
those say that something is. So the picture in it moves as it should when the eye does. Rougher surfaces take a softer
level, and from a roughness of 0.5 on they do without.

- The nearest come first, those of the wide grid before those of the fine one, and each starts with a quick look, a
  ray for four texels. So a second after the start there is something to see everywhere. Then each looks around twelve
  times, which takes the noise out, and then rests until something changes near it. Until its turn comes it is as much
  darker or brighter as the probes say that the place has become, so a lamp that goes out is gone from windows as soon
  as from walls.
- Rays end after 400 metres. What is further away than 180 metres counts if it is at least a tenth as large as its
  distance, such as hills.
- Each triangle has one colour there, as for all rays, so a mirrored wall has no bricks. Figures with joints and grass
  are missing, and a texel is a degree wide: right for windows, paint and wet stone, and too little for a large clean
  mirror, which wants a picture of its own.
- `Quality::outlooks` says how many times 64 rays they get in each frame at least: 48 at `high`, 128 at `best`. They
  also take what probes leave.

`tests/scene/outlooks.rs` has a room with bright boards on its walls, none of them in the picture. What a floor of
polished metal shows is 9 % off, and 49 % with probes alone. A black polished floor is 14 % off. Light from the next
room is less than a hundredth of what the same lamp gives here.

In a street of 2.8 million triangles at 1920 × 1080 on a Radeon 740M they take 0.8 to 1.6 ms while there is something
to look for, and 44 MB. What surfaces take longer is too little to measure. Unreal has traced reflections in Lumen,
which start at each pixel, so they are sharper; Unity and Godot have reflection probes, which somebody has to place, and
which do not follow a lamp unless they are drawn again.

### Rays for what is smooth

An outlook has one colour for each triangle, and a window shows more than that. So models with a roughness below 0.3
get rays of their own, for one pixel in four (`src/scene/bounce/glance.rs`):

1. A pass draws how those surfaces lie, with their relief.
2. Each of its pixels follows the depth of the picture. Where that finds nothing, it goes into a list.
3. The pixels in the list send a ray through the triangles of the [bounced light](#light-that-bounces). These have
   what they look like from near as well: pictures of 128 texels a side, smooth edges, and holes where the picture has
   some. If the last picture shows the place, its light comes from there. Otherwise the sun, all lamps and the probes
   light it, with shadows of the sun and the two lamps that give the most. Those of the sun come from its two finer
   shadow maps, and take a second ray only where these do not reach.
4. The scene pass takes what the four nearest pixels have found that lie as it does.

`tests/scene/glances.rs` has a polished pane with a painted wall and a ball behind the eye. What it shows is 7 % off
from a picture of the same things on the other side of the pane, and 31 % with outlooks alone. It also draws that with
[units for rays](#light-that-bounces) and with shaders, which differ by less than 0.1 %.

By day in the Bistro 2.5 % of the picture gets such rays, windows for the most part, which takes 1.8 ms on a Radeon 740M
at 1920 × 1080.

- Edges of what a surface with a roughness of 0.1 to 0.3 mirrors are sharper than they should be, as there is one ray.
- Figures with joints and grass are missing where the picture does not show them. The ground, meshes of the world and
  materials of nodes still show outlooks.
- `Quality::glances` turns it off. `high` and `best` have it.

## Computed sky

With `Sky::air` nobody has to choose the colours of the sky. They follow from where the sun stands and what the
air is made of, as in [Hillaire 2020](https://sebh.github.io/publications/egsr2020.pdf): blue by day, yellow and
red around a low sun, and blue again for a while after it has set. `Sun::color` is then what the sun sends to
the top of the air, and what gets through to the ground is worked out.

- Everything takes part: the light on the ground, shade, what smooth things mirror, clouds, mist and probes.
- Each metre of air between the eye and a thing takes a little of its light, blue before red, and adds some of
  the light at the horizon, so hills far away turn blue. `Fog` comes on top.
- `Air::dust` makes it hazy, with a white glow around the sun. `Air::land` is the colour of the land around, which
  lights what faces down.
- With `Sky::moon` there is a moon as well. The sun lights its face, so where the two stand says which part of it shines
  and how much light it gives, a half one about a tenth of a full one as the real one does. The sky, the clouds and what
  is lit by them get light from both. Direct light and shadows are those of the sun until all of it has set, and those of
  the moon come while it goes another degree and a half down, when the sky is far brighter than either. By day it is a pale disc about as
  bright as a cloud, and in the dark it shines ten times as bright as that. Its face is the real one, from a map of
  NASA's.
- `Air::stars` is how bright the stars are, about 9,000 by chance and not those of the real sky,
  as many of each magnitude as there. The
  brighter the sky is the fewer of them show, down to those of magnitude 1 with the sun six degrees below the horizon.
  Clouds are before them, and in a larger picture each stays as bright.
- The eye stays near the ground. From an aeroplane the sky would have to be darker than it gets here.

Light has more than three colours. The three numbers for air and ozone that Hillaire publishes are those of single
wavelengths. The red one is where ozone takes hardly anything, though it takes most of the orange next to it, and so the
sky after sunset was up to twice as red as it should be: purple, with blood-red clouds. The numbers here are fitted to 48
wavelengths, and a small mix at the end turns them into the red, green and blue of a screen. For light that is scattered
once, over nine heights of the sun from 60 degrees above the horizon to 6 below, that is 0.9 % off on average and 5 % at
most, where the published numbers are 28 % off. With twice the air or ozone, or five times the dust, it is at most 2 %.
It costs nothing.

`tests/scene/sky.rs` sends paths of light of 24 wavelengths through the same air for each of sixteen directions, with the
sun 50, 10 and 2 degrees high and 2 below the horizon. The picture is within 12 %, and 21 % in the last degrees above
the horizon at sunset, where light that was scattered more than once counts as coming from everywhere alike. That is part
of the method, and more steps do not change it. What the sun and the sky together give to the ground is within 2 % at
noon, 10 % with the sun 2 degrees high, and up to 17 % too bright when it is 3 below the horizon.

With the sun three degrees below the horizon the ground has about a five hundredth of the light of noon. `Post::adapt`
finds what is as dark as that, but goes no further than its `stops`: ten or so show an evening until the blue is gone.
Light is stored finely enough for that: with 13 stops less of it and as much more exposure a picture is within a third of
a level of 255, and with 17, which is a full moon, 3 % too dark (`eyes::what_is_dim_shows_as_what_is_bright`).

The tables are 192 × 160 (two with a moon), 256 × 64 and 32 × 32 texels, and are only made again when the sun or the air changes.
On an integrated Radeon 740M the wood took about 1 ms of 46 longer with it at 1920 × 1080, measured on a busy
computer where the same picture varied by 2 ms.

| | What it is | What it leaves out |
|---|---|---|
| Here | Tables for the eye near the ground | The view from high up |
| [Unreal's sky atmosphere](https://dev.epicgames.com/documentation/en-us/unreal-engine/sky-atmosphere-component-in-unreal-engine) | The same tables, and more for distance | Clouds are separate; it can be seen from space |
| [Unity's physically based sky](https://docs.unity3d.com/Packages/com.unity.render-pipelines.high-definition@17.0/manual/create-a-physically-based-sky.html) | Tables, in its high definition renderer | Clouds are separate; it can be seen from space |
| [Godot's physical sky](https://docs.godotengine.org/en/stable/classes/class_physicalskymaterial.html) | Preetham's formula | More than one sun, the view from high up |

## Clouds

With `Clouds::layer`, under a [computed sky](#computed-sky), clouds are a layer of noise in space as in
[Schneider 2015](https://advances.realtimerendering.com/s2015/), and what is seen of them is the light of the sun,
the sky and the land that gets through them to the eye.

- What the eye sees of them has a picture of its own with half as many texels each way as the one on the screen. In
  each frame one texel in sixteen has a new ray, where the sky is open, and the rest is where the last picture had
  it, moved by as much as the clouds and the eye have since. A picture that stands alone has four rays for each.
- Another picture holds the whole sky, 1024 texels a side at `best` and 512 at `high` and `medium`. Each frame works
  out a 128th part of the next one, and what lies between the last two is for mirrors, for the light of the sky and
  for places that have just come into view, until they have rays of their own a quarter of a second later. When the
  eye or the time jumps, one frame makes all of it.
- Heads swell out of each other above, and below there are wisps. Rays towards the sun go through the fine parts too,
  which gives the undersides their folds.
- They shade what is below them: land, plants, puffs, the light in the air and what bounces. That comes from a
  second picture, 12 km wide with 31 metres a texel, made in the same way. Mirrors and the light of the sky have
  them too, as they were when the light last changed.
- `Clouds::cover` is the share of the land that has no sun when it stands high. 0 is clear and 1 is overcast.
- `CloudLayer::ice` adds thin clouds of ice, 6.5 km above the others: single threads at 0.2, a veil over all of the sky
  at 1. They have no depth and shade nothing.
- They pass over with `CloudLayer::drift`, and do not change their form on the way.
- At `low`, and without a computed sky, they are painted on the sky and shade nothing.
- The eye is below them. One that is among them sees them as if from right below, and there are none to look down
  on. There is one kind besides those of ice, no rain and no map of where they are.

`tests/scene/clouds.rs` checks that a cloud hides the sun from where the land is in the shade, that the shaded share
is the one that was asked for within 3 % from clear to overcast, that a sky made in parts is the same as one made
at once within 0.4 of 255 steps while they pass over, that they stay sharp while the view turns, and that an overcast noon is 13 % as bright as a clear one, in the range of what theory gives for layers that
thick.

On an integrated Radeon 740M at 1920 × 1080 they take 0.8 ms of each frame in the Foundry in the evening, 1.0 ms
there at night and 0.6 to 0.8 ms in the wood at noon. A frame that makes the whole sky at once,
after a sudden change, does the work of 128.

| | What it is | What it leaves out |
|---|---|---|
| Here | Rays for each view at half its size, a sixteenth in each frame, and one picture of the whole sky for all else | Being in or above them, other kinds, painted maps of them |
| [Unreal's volumetric clouds](https://dev.epicgames.com/documentation/en-us/unreal-engine/volumetric-cloud-component-in-unreal-engine) | Rays for each view at a quarter to all of its size, from materials that can be anything; shade from maps | The page gives no cost |
| [Unity's volumetric clouds](https://docs.unity3d.com/Packages/com.unity.render-pipelines.high-definition@17.0/manual/create-realistic-clouds-volumetric-clouds.html) | Clouds with shade that one can fly through, in its high definition renderer | The page gives no cost |

## Grass

A meadow is a list of roots, about one for every blade that a level paints. The graphics card makes grass of
them for each picture, after [Ghost of Tsushima](https://gdcvault.com/play/1027214):
a compute pass (`grass.wgsl`) finds the roots in view, lets blades grow from them and writes one draw for each of
eight rings around the eye.

- Near the eye a root has up to four thin blades, and from where one is about two pixels wide, fewer and wider
  ones. From 0.01 to 0.14 metres a pixel they send back as much light, within 25 %. Further out only some of the
  roots have one.
- Blades that are 150 pixels tall have seven rows of vertices, and those of less than nine pixels are one
  triangle. All of them cover the same share of what the full shape would.
- They stand in tufts that lean one way, bend in the wind, and some are dry.
- Sun, lamps and bounced light are found once for a root. Only the nearest ring is lit for each pixel.
- `Quality::plants` takes away roots and blades alike.
- Ground gets as much less sun and sky as the leaves over it take. A meadow knows how many square metres of leaf
  it has over each cell of 0.375 metres, and a picture of 144 metres around the eye, made anew every few metres,
  holds the sum. Blades throw no shadows of their own, and only a `Ground` is darker below them.
- What it knows of bounced light is what the picture showed there last, or probes where something is in front.
- It gives way to what touches the ground. `Frame::presses` lists discs with the height of their underside; grass
  below one lies down away from its middle, no lower than that height, and stands again within nine seconds. A
  picture of 64 metres around the eye in cells of 0.125 metres remembers who was where. A game passes on its
  walkers, loose bodies and wheels by itself, within 32 metres. Plants lower than a metre tip over with
  the grass; bushes and trees do not.
- Leaves of plants painted on flat cards fade when a card is seen within 9 to 16 degrees of its side, where it would
  be a streak. This is for materials that are cut out and let light through, on plants that sway. It costs about
  0.5 ms in the wood.
- A picture of leaves that shows smaller than it is (materials that are cut out and let light through) covers the share
  of each pixel that its alpha says, and lets that share of the light through in shadow maps. With a hard edge the
  needles of a fir grew together near the eye, and were gone far away. Unity's "Preserve Coverage" and Unreal's "Scale
  Mips for Alpha Coverage" change the pictures instead, which keeps how much there is but not where. Cards behind each
  other cover different samples, so they add up. The flat pictures of far plants are drawn by the same rule. It costs
  about 2 ms in the wood on a Radeon 740M. Other cut-outs, such as fences, end where their material says at any size.

`tests/scene/plants.rs` checks how much light it sends back from near and far, and that the ground below keeps the
share of the light that theory says, within 0.05, `tests/scene/temporal.rs` that it
moves in the wind without a blur.

On an integrated Radeon 740M at 1920 × 1080 with everything at `high`, growing takes 1.5 to 1.9 ms where grass fills the
view. Drawing a field of it takes 5 to 6 ms more than the bare ground, and the same as the earlier grass that had
one wide blade for each root. All solid things of that picture take 19 ms with four samples and 9 ms with temporal
smoothing: most of it is the cost of thin things in depth with four samples; the order in which the rings are drawn makes no difference.

| | What it is | What it leaves out |
|---|---|---|
| Here | Roots from the level, blades from a compute pass, lit once a root | Shadows of blades, grass that catches light at its edges against the sun |
| Ghost of Tsushima | Blades from a compute pass for tiles around the eye. Second-hand accounts say about 83,000 of them in 2.5 ms on a PlayStation 4 | The talk itself was not at hand to check that |
| [Unreal's landscape grass](https://dev.epicgames.com/documentation/unreal-engine/API/Runtime/Landscape/FGrassVariety) | Copies of meshes that the material of a landscape places | Blades that are made as they are needed; the page gives no cost |

## Exposure

Light has no upper end, and a screen has. Three steps bring one to the other:

- `Post::adapt` changes exposure by how bright the picture is. The brightness of every part of it, the middle
  counting for more, goes into 32 steps of 0.8 stops each, and what is between the darkest tenth and the
  brightest twelfth of them sets the goal. `share` is how far exposure goes towards it: with 0.6 a night is
  still darker than a day. It takes about a second to get used to the light and three to get used to the dark.
- `Post::even` brings dark and bright parts of one picture nearer to each other. The picture is cut into
  32 × 18 tiles, each of which knows how bright it is at each of the 32 steps (a bilateral grid, Chen et al.
  2007). A pixel is moved by what is around it at a similar brightness, not by its own, so that bricks keep
  their joints and edges have no shine.
- `Post::white` is the temperature in kelvin of light that looks white. Street lamps have about 2000, and to a
  camera that is set to daylight everything under them is orange. Each kind of cone in the eye gets a factor
  (von Kries, in the space of Bradford), so that light of this temperature is grey and nothing gets brighter.
- `Tone::Natural` leaves middle grey as it is, makes the dark darker, as film does (light of 0.025 to about
  half), and bends what is brighter than half of what a screen can show towards white, which it comes close to
  six stops above middle grey. Half of that is done for each colour by itself, which turns bright fire yellow and
  then white, and half for the brightness alone, which keeps the colour of a lamp. A strong colour cannot be as
  bright as white on a screen. It gets darker first and then paler, slowly: red cloth next to a lamp is red and
  not pink. `Tone::Neutral` is made for pictures of goods in even light: it takes 4 % away from everything, which
  leaves nights black, and turns fire pink.

`tests/scene/eyes.rs` checks that exposure goes as far as it is told, within 5 %, how long that takes, and that
steps between surfaces stay when dark parts come up by two stops, and that no strong colour turns white in a jump.

## Glare

A lens and an eye spread a little of the light of bright things around them. `Post::bloom` is the share, 0.05 unless
said, and the rest stays where it is, so no picture gets brighter by it, and there is no threshold from which on a
thing glows. Half of what is spread stays within some pixels, and each ring twice as wide gets 0.7 times as much as
the one before, up to a third of the picture, as [Jimenez 2014](https://www.iryoku.com/next-generation-post-processing-in-call-of-duty-advanced-warfare/)
does with other shares. What is brighter than 12 counts as 12, with its colour. `tests/scene/glare.rs` looks at
an orange lamp in the dark: its glare has the same orange everywhere and no rim, 20 times as far away as it is large.

## A lens and its shutter

`Post::focus` is where the lens of a camera is sharp. A `Focus` has a distance, a stop as on real lenses, such as
2.8, and a number of blades for the shape that spots of light get. What is out of focus becomes as large as with
the lens that shows as much on full frame film.

- What lies before the focus and what lies behind it are gathered on their own at half the size and joined at the
  full one ([Jimenez 2014](https://www.iryoku.com/next-generation-post-processing-in-call-of-duty-advanced-warfare/)).
  So what is blurred behind something sharp does not spill over it, and what is blurred before it does.
- A disc is never wider than 8 % of the height of the picture.
- With `Smoothing::Temporal` it comes before pictures add up, at the size that the scene is drawn with. Adding up then
  smooths the edges of what is sharp before something blurred. With four samples it comes after they are joined.
- Glass and particles are blurred like what is behind them, as they have no depth.

`Post::shutter` says for how much of the time between two pictures the shutter is open. What moves in it is smeared
along its way, whether it moves itself or the camera does.

- Each pixel is looked at in ten moments. What passes in front of it counts for as much of the time as it takes to
  pass, then what the pixel belongs to, then what lies behind that. How far to look says the longest way nearby
  ([McGuire et al. 2012](https://casual-effects.com/research/McGuire2012Blur/McGuire12Blur.pdf)).
- Ways are straight and at most 3 % of the height of the picture to each side. Something that turns fast has an
  edge that is a bit off.
- Only `Smoothing::Temporal` knows how things move. With four samples a shutter does nothing.

`tests/scene/focus.rs` and `tests/scene/shutter.rs` compare with the truth: the average of many pictures, from
points all over the opening of the lens or from many moments. This is how far pictures are off there, of 255:

| | Without | With |
|---|---|---|
| Lens at f/2.8, round and with blades | 7.1 | 2.8, 2.7 |
| Lens at f/1.4, round and with blades | 10.4 | 4.2, 4.1 |
| A ball passes | 2.9 | 1.2 |
| A pointer turns | 4.1 | 1.1 |
| The camera turns | 3.1 | 1.5 |
| Ball and camera | 5.0 | 1.7 |

What they take in [Bistro](https://developer.nvidia.com/orca/amazon-lumberyard-bistro) at 1920 × 1080 on a Radeon
740M, all pixels drawn, two rounds each while another game used the card as well:

| | |
|---|---|
| A lens at f/1.4 focused at 4 m and then at 25 m | 2.7 and 3.0 ms |
| A camera that turns by 126° in a second, shutter open for half of the time | 2.9 and 3.3 ms |

Where everything around a pixel goes the same way, within 15 % of its length, one look at each moment is enough. A
camera that turns took 4.8 ms before that. Nothing is looked at where nothing moves or everything is sharp.

## Colours of the finished picture

`Post::grade` bends colours after exposure: warmer or colder as the light of another lamp would
(`Grade::warmth`, `Grade::tint`), and other factors for dark, middle and bright parts. Then comes a table with a new
colour for each, if `SceneRenderer::set_lookup` has one. `Lookup::from_cube` reads the `.cube` files of programs for
colours, made for pictures as a screen shows them. A colour between those of the table is mixed from the four around
it, so greys stay grey. `Post::grain` puts grain over it that is new in each picture, and `Post::fringe` moves red
and blue apart towards the corners. All of it happens in the last pass.

## Water

`Frame::waters` has the sea, lakes and rivers. A `Water` has a shape, waves, a colour of its own when it is
deep, and how far one can look into it. It is drawn after everything solid, over a copy of the picture so far.
What is below the surface shows through it, bent by the waves, and takes on the colour of the water with every
metre. Smooth water mirrors the sky and, with [mirrors](#mirrors), what stands around it. White water lies
along shores, on the crests of high waves and where a river is steep.

- The waves are those of `live_link::water::Swell`, on which things float. `shaders/scene/waves.wgsl` adds them
  up again, and a test compares the two. The same time gives the same picture.
- A sea or lake is one grid that is finest below the eye. Waves too short for it, or for a pixel, only make
  the surface rougher. Ripples bend the light but do not move the surface.
- With the eye below the surface, everything takes on the colour of the water. `Water::at_eye` says how high
  still water is there. An eye at the surface sees both.
- Glass, particles and all else that is transparent is drawn after the water. Below the surface it is hidden
  from above, such as bubbles in a lake.
- Nothing of the water is in the depth that mirrors, bounced light and occlusion use, so a mirror shows the
  ground of a lake where it cannot find the picture of its surface.
- How far it is to the ground comes from a picture of half the size, so the edge of a bank below the surface
  has small steps where deep water begins behind it.
- From a low angle only those sides of waves are seen that turn to the eye. So far water mirrors what is higher up than
  a flat surface would, as a band that is taller than wide, and sends back less. Waves and ripples that a pixel is too
  large for widen that band. Its shape is fitted to a million facets.
- The sun, the moon and lamps glint on the slopes of the waves alone, without the wide glow of rougher things. That
  makes long, narrow columns that waves break up.
- What the picture has at its left and right edge is taken to go on beyond it, as hills and shores do. What something
  near hides, such as a post before the far shore, is taken to be as what is beside it. Both are guesses: a tower next
  to the picture is not in the water, and half of a gap in the hills behind a post may be missing.
- Where light bounces, water takes from [outlooks](#outlooks) what is above the picture, such as a high wall. Outside of
  their grids it asks the outermost of them.
- What a mirror cannot find is the sky, never the ground below the horizon, as beyond open water is more water.
- From close above the surface, what lies on the ground jumps to the side where a post stands before it, as what
  is in front of the water is not looked through.
- Something small that glows without being a light, such as a lit sign far away, is hardly seen in ripples, as one ray
  for each pixel seldom meets it. Lamps are found without rays.
- Light does not gather on the ground below waves, and nothing that moves leaves a wake.

`tests/scene/lakes.rs` looks over a lake from two metres above it and compares it with rays that meet the waves and
random facets on them. A mirrored wall is 0.02 off on the mean where it has 0.5 itself, and the column of a
lamp has 0.8 to 1.3 times the light and is 0.95 to 1.1 times as wide. There is no brighter line below a far shore, and a
lantern before it changes nothing.

On a Radeon 740M with 1920 × 1080 pixels at `Quality::HIGH` (`cargo run --release --example water_view FOLDER
--measure`, in a level with a sea, a lake and a river):

| In view | Samples | Without mirrors | Temporal | Without mirrors |
|---|---|---|---|---|
| A lake over half of the picture | 3.0 ms | 1.8 ms | 2.5 ms | 1.4 ms |
| The same from its shore, over most of the picture | 4.1 ms | 2.5 ms | 3.6 ms | 2.0 ms |
| The same from close to its surface | 3.4 ms | 2.1 ms | 2.9 ms | 1.7 ms |
| The sea behind a beach | 1.8 ms | 1.3 ms | 1.3 ms | 0.8 ms |
| The sea over half of the picture, from 40 m above it | 3.4 ms | 2.6 ms | 2.9 ms | 2.0 ms |
| From below the surface | 2.8 ms | 2.8 ms | 1.6 ms | 1.5 ms |

Of the first one with samples about 0.3 ms are the copy of what is behind the surface, 0.9 ms drawing anything over that many
pixels with four samples each, 0.6 ms light and waves, and 1.2 ms mirrors.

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

The twelve [surfaces from pictures](../materials/docs/MATERIALS.md#surfaces-from-pictures) take 1.3 to 3.2 ms more and
show after 0.3 to 0.9 s (three runs of some, one of the others). Each has three pictures of 1024 by 1024 texels, which are not compressed on the card: 17 MB with their
smaller copies. Two levels, 1920 × 1080, `high`, before and after they were built of these (medians of 200 pictures, two rounds):

| Level | Before | After | Draws |
|---|---|---|---|
| The gate of `key_and_door`: walls, pillars, roofs, floor | 7.9 ms | 10.0 to 10.2 ms | 42, now 73 |
| The yard of `night_watch`: the same, and ground of four layers with grass | 15.4 ms | 20.4 to 20.6 ms | 97, now 197 |

A plain picture for colour, one for relief and one for roughness, each from three sides, take 4.4 to 4.8 ms more, and 8.5 to 9.0
ms with `repeats` at `no`, because each of them finds its own patches on each side. A node `surface` does all of that at
once for 3.0 to 4.0 ms (two runs, in the same table), so take that for large surfaces if the picture has a relief.
`repeats` is for a single picture. That things of one material differ takes about 0.1 ms of 13 in the Foundry, and with
worn edges, dirty feet and corners it is 0.2 to 0.3 ms there and in the yard of Night Watch.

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

### Real depth

With [`depth`](../materials/docs/MATERIALS.md#real-depth) the view walks into a surface until it meets something. Solid
surfaces on the same card in 1920 × 1080, with and without it in turn (medians of six rounds of 150 pictures, while
other programs were compiling):

| Level | Flat | With depth |
|---|---|---|
| The Foundry by day: setts, bricks, gravel | 13.4 ms | 14.0 to 14.3 ms |
| The yard of Night Watch: gravel and slabs on the ground, bricks and stones | 10.7 ms | 11.7 ms |

A surface without depth has none of that in its shader and takes as long as before. What costs is how often the height
is looked up: 2 to 16 steps, by how many pixels the way is long, one more look at where the view ends, and four on the way to
the sun, or two on what is laid loosely. A third fewer steps save as much as leaving out the last look would, 0.3 ms in the Foundry, but
without that look the sides of stones show lines. Cones that say how far a step may go (Dummer 2006, Policarpo and Oliveira
2007) need another channel and are wrong at the edges of pieces that come from elsewhere in the picture, and the way is only a few
steps long here, so they were not tried. The pictures of heights are kept on the card with the others and take no more
memory.

## Compressed pictures

Graphics cards read pictures that are compressed in blocks of 4 × 4 pixels as fast as others, and they take a quarter of
the memory. `SceneRenderer::compress_pictures` gives the renderer a folder for them (`picture_blocks::Store`). Games and
Studio use `.broadsword/pictures` in the project, or the cache folder of the user where the project is read-only.

The folder also has what a start would otherwise make anew from a picture, under a name that sums the file it comes
from and, for a sky, the shader: the blurred cubes that a sky picture lights the scene with (17 MB at 512 texels a side)
and the levels of decal pictures. With all of it there, neither file is unpacked. A damaged file is made again. Who
changes how these are made has to raise `MADE` in `surroundings.rs` or `decals.rs`; the shader of the sky counts by
itself.

| Picture | Kept as |
|---|---|
| Colours, also with holes, and glow | BC7 |
| Roughness, metalness and others with several numbers | BC7 |
| Occlusion and others of which one channel counts | BC4, an eighth of the memory |
| Normal maps | BC5, and shaders work out the third number |
| Normal maps of ground, whose length counts too | BC7 |
| Skies | BC6H |

The first start shows every picture as it is. Once nobody has asked for one for two seconds, a single thread compresses
them with all their smaller sizes and writes them down under a sum of their contents. Everything changes to them while
the game runs, 2 MB in each frame. Only skies have them from the next start on.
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

### Only the sizes that can be seen

`SceneRenderer::fit_pictures`, which games use, keeps only those sizes of model pictures on the card that the view has a
use for. A model comes with sizes up to 256 pixels. Every eight frames the renderer works out what is needed, and a
thread reads the rest from the store or the KTX2 file. The card takes 2 MB of it in each frame.

When a model is loaded, its triangles are sorted into patches, up to 24 along its longest side. Each patch knows how
densely pictures lie on nine tenths of its area, for both sets of coordinates. With the distance to the nearest corner of
the patch this says how many texels a pixel covers, and with two or more the largest size cannot be seen. So the picture
is the same to the last bit as with all sizes, at six distances from 1.1 to 80 m, once the sizes are there
(`pictures_have_the_sizes_that_can_be_seen_and_look_the_same`). What is behind the eye counts too, so turning around
shows nothing coarse.

`Quality::picture_room` is what they may take: 256 MB for `low`, 512 for `medium`, 1 GB for `high` and 2 for `best`. If
that is not enough, everything gets coarser by the same step. A size that is no longer needed goes after ten seconds, or
at once if there is no room.

The Bistro street at 1920 × 1080 with `high`, on a Radeon 740M:

| | All sizes | Those that can be seen |
|---|---|---|
| Pictures of models, at three places | 245 MB | 85, 142 and 147 MB |
| Everything on the card | 842 MB | 682, 739 and 744 MB |
| GPU | 38.6 to 41.9 ms | 38.2 to 41.8 ms |

Pictures that stand alone, as in tests and in Studio, have all sizes. So have those of ground, decals, particles and
materials of nodes, and those that are not compressed yet.

### Packed models

glTF files may have their vertices, triangles and movements packed with `EXT_meshopt_compression` or
`KHR_meshopt_compression`, as `gltfpack` writes them, with all filters, and as small numbers with
`KHR_mesh_quantization`. They are unpacked while the file is read, 350 MB a second on one core. `KHR_draco_mesh_compression` is
not read, and a file that needs it says so.

### KTX2 files

Models may bring `.ktx2` pictures, named by `KHR_texture_basisu` in their glTF, and so may everything else that reads a
picture. Basis Universal compresses those once for all cards, as UASTC or ETC1S.

| In the file | On its way to the card |
|---|---|
| UASTC or ETC1S with all smaller sizes | Turned into BC7 block by block, without unpacking. UASTC loses at most 4 of 255 that way |
| BC1 to BC5 or BC7 with all smaller sizes, with zstd or without | As it is |
| ETC1S with several numbers, such as roughness beside metalness | Unpacked and compressed again if there is a store. BC7 straight from ETC1S was off by up to 135 of 255 there |
| No smaller sizes, sides that are not multiples of 4, or a card without BC | Unpacked. The store above then compresses it, at first in the quick way |

A file stays packed in memory until the loader needs it. Pictures of a model are prepared on up to six threads.
[Khronos asks](https://github.com/KhronosGroup/glTF/tree/main/extensions/2.0/Khronos/KHR_texture_basisu) for sides that
are multiples of 4. Everything that a file says about its size is checked before memory is taken for it, and one that is
damaged is refused with its number in the model. BC6H, arrays, cubes and videos are refused too.

`Quality::pictures` is the longest side that a picture may have. Larger ones lose their largest sizes when they are
loaded: 1024 pixels for `low`, 2048 for `medium`, and no limit above.

| | Colours | When | Large pictures |
|---|---|---|---|
| Here | BC7 | In the background while the picture shows | Only the sizes that can be seen |
| [Unreal](https://docs.unrealengine.com/4.27/RenderingAndGraphics/Textures/TextureCompressionSettings) | BC1 or BC3, BC7 if asked for | At import | [Only the sizes in view](https://dev.epicgames.com/documentation/en-us/unreal-engine/streaming-virtual-texturing-in-unreal-engine) |
| [Unity](https://docs.unity3d.com/2023.2/Documentation/Manual/texture-compression-formats.html) | BC1 or BC3, BC7 if asked for | At import | |
| [Godot](https://docs.godotengine.org/en/stable/tutorials/assets_pipeline/importing_images.html) | BC1 or BC3, BC7 if asked for | At import | |

BC1 takes half of the memory of BC7 and shows more steps in soft colours. What is missing here: tiles of
very large pictures, as Unreal has them.

A PNG or JPEG file of a model, a material, the ground or a particle is only unpacked if its compressed picture is not there
yet (`PictureFile`). That is found by the bytes of the file. What bounced light and glowing parts need of its
colours comes from the small sizes of the compressed picture. A damaged file is therefore named when it goes to the
card, not when the model is read. Until the first picture of a level, on a Radeon 740M with all compressed pictures
there (medians of six starts, in turns with the version before, which also cut every model anew and drew the flat
pictures of plants, while other programs were compiling):

| | First picture | Processor time | Most memory |
|---|---|---|---|
| Foundry, day | 1.9 s, was 3.0 s | 1.7 s, was 4.1 s | 352 MB, was 548 MB |
| Wood | 2.1 s, was 5.0 s | 4.7 s, was 7.5 s | 299 MB, was 463 MB |

The street of the Bistro takes 5.0 s and 10 s of processor time, on a quiet computer (three starts within 0.3 s), and
3.4 GB at most.

The flat pictures that stand in for plants far away (`Model::impostor`) keep three things for each of 48 sides: colours,
directions, and how much of the light from each way a spot sends on. The last is worked out from the depth of all 48:
what falls on the leaves there from a way, on their front or through them, and only if that spot was seen from there. Four
numbers keep it, the mean and how it grows along each axis, so it stays right when the picture gets smaller. Without it a
crown was up to four times as bright as its leaves, which shade each other and face any way (`a_flat_crown_is_as_bright_as_its_leaves`).

The flat pictures that stand in for plants far away (`Model::impostor`) are named after the model that they show, so
they are only drawn if their compressed form is not there. In the same way the ground names the pictures that it puts
together from several. Decals and skies are still unpacked every time.
