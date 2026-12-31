# Worlds that are loaded in parts

How a level can be larger than what fits in memory. The first part lists what other engines offer and
what game makers rely on there, the second part says how it works here. The lines in the level file are
in [LEVEL2.md](../../../../core/live-link/docs/LEVEL2.md#parts-and-layers), the functions for scripts
in the [README of `game-script`](../../../../platform/game-script/README.md).

## What professionals rely on

From the documentation of Unreal Engine 5, Unity and Godot 4, read in December 2026.

| What | Unreal, World Partition | Unity, Addressables and subscenes | Godot |
|---|---|---|---|
| The world is cut without work by hand | A grid of cells, 128 m wide unless changed, loaded within 256 m; larger actors in larger cells | Scenes and sections made by hand | By hand |
| Loaded around whom | Streaming sources: players, and others that ask | What code asks for | What code asks for |
| Always there | Actors with "Is Spatially Loaded" off | Section 0 of a scene, loaded first | What stays in the tree |
| Switched by the game | Data layers | Scenes and sections, one by one | Scenes |
| No pause while loading | Asynchronous, with a time limit per frame and a limit of cells at once | Asynchronous; asks whether something is there | `load_threaded_request`, then its state; taking it too early waits |
| Memory | Cells that are out of range are freed | Counts who uses a bundle and frees all of it at zero | Counts references |
| The distance | HLOD: simple stand-ins for cells that are not loaded, built beforehand | HLOD as a package | `visibility_range` by hand |
| Several players | The server has everything, or also loads in parts if switched on | One world for each | Left to the game |
| Large coordinates | Double precision | Single precision; the game shifts the origin | Single precision; about 4 km for a first person view, double in builds of one's own |

Sources: Unreal [World Partition](https://dev.epicgames.com/documentation/en-us/unreal-engine/world-partition-in-unreal-engine),
[Data Layers](https://dev.epicgames.com/documentation/en-us/unreal-engine/world-partition-data-layers-in-unreal-engine)
and [HLOD](https://dev.epicgames.com/documentation/en-us/unreal-engine/world-partition---hierarchical-level-of-detail-in-unreal-engine);
Unity [Addressables](https://docs.unity3d.com/Packages/com.unity.addressables@1.21/manual/MemoryManagement.html)
and [streaming of scenes](https://docs.unity3d.com/Packages/com.unity.entities@1.4/manual/streaming-scenes.html);
Godot [background loading](https://docs.godotengine.org/en/latest/tutorials/io/background_loading.html)
and [large world coordinates](https://docs.godotengine.org/en/latest/tutorials/physics/large_world_coordinates.html).
Those pages do not cover coordinates in Unreal and Unity, nor stand-ins in Unity and Godot; these
entries are from general knowledge.

From this follows what has to be there: cells that nobody makes by hand, things that are always there,
layers, loading that never stops the game, a budget for memory, stand-ins, and a server that loads
around everybody.

What none of them does by itself is to remember: a cell that comes back is as it was in the editor,
unless the game saves what changed. Here that is part of the engine.

## How it works

```text
world
  size 10000 200 10000
  parts 128 reach 384 far 2000
  layer night off
  remember
```

A level without `parts` is loaded as a whole, as before.

### Groups and squares

An entity without a parent and all that hangs on it form a group. A group is either in the world or
asleep, never in between. It belongs to the square its outermost entity stands in. One that reaches
out of its square counts by its outline, so that a long wall is there when somebody stands at its end.
`always` keeps a group loaded, a `layer` that is off keeps it out.

Everything within `reach` of a player is loaded, and of where they will be in two seconds if they go
on like this. It is put away a little further out, so that nobody who walks along a border makes it
come and go. Scripts can ask for more: `world.load_around`, `entity:keep_loaded`.

A camera that is not on a player needs `always`.

### Without a pause

Files are read, checked and decoded beside the game, by up to four threads. So are the shapes to
collide with, animation graphs with the clips they take from other files, models for the renderer and
sounds. Scripts, sound banks,
fonts, graph files, effects and the pictures of effects are small and read at the start. Pictures on
screens are read when they are first shown, and are missing from the screen until then. What is left for the main thread, putting entities
into the world and starting their scripts, gets 1 ms per frame, the nearest first. A single group is
not split, so one with very many entities can take longer. Physics has room from the start for the most
that one player can have around them, because making room later copies everything that is there.

Models for the graphics card are made ready beside the game, too: their buffers, the smaller sizes of
their pictures, tangents, groups of triangles, and the commands that copy all of it. The main thread
only submits these, some megabytes per frame, so a large model arrives over several frames and is drawn
once all of it is there. Until then, whatever stands in for it stays.

If something to collide with is missing within 48 m of a player, time stands still until it is there,
because they would fall through the ground. Pictures go on. In a level whose disk keeps up, this
happens only after a jump to somewhere else.

A game that has to be repeatable, as in tests and checks without a window, waits for files instead,
and the same input gives the same checksum.

Models and sounds are shared. Those that nothing uses stay until all together need more than
`memory`, and the ones that were not used for longest go first. `memory` counts pictures as they are
in the file; on the graphics card they need more. Sounds are read when they are first heard and freed
after a minute of silence, those of events and of music too. One that arrives more than half a second
late is not played, unless it is a loop. Music begins as soon as all files of the piece or playlist
are there, and what played before goes on until then.

### What is remembered

What differs from the level file when a group is put away is kept and comes back with it: places,
speeds, properties, the clip that is played, animation graphs with their values and states, values that scripts `persist`, children that were destroyed, copies of prefabs
that were spawned. What was destroyed stays so.

For scripts, something that sleeps has `entity.valid` false and `entity.asleep` true. Time stands
still for it: its timers and tasks end, and `on_return` runs when it is back. Its screens close.
Particles and sounds that hang on it end, and those that the level gives it start again; what a script
started, the script starts again. Up to 16 events wait for it. Destroying it works, without `on_destroy`.
What only one computer shows, such as sparks, does not sleep.

A copy of a prefab whose model nobody has read yet is read on the spot, with a pause. `world.preload`
avoids that.

With `remember`, all of this goes into the saved game, about every ten seconds, at a level change and
at the end. When the level is opened again, scripts get `on_return` instead of `start`. What belongs to
players is left out. `game.restart` begins anew. A level that was changed since still opens: what no
longer exists in it is left out.

### Stand-ins

With `far`, a square that is not loaded is drawn as one model of up to 3,000 triangles: its things with
about 120 triangles each and the average colour of their pictures, the largest first. What would be
smaller than 0.4 % of its distance is left out. They are made while the game runs, one after another,
and need no step in the editor. What has moved, is gone or is in a layer that is off is not in them.
A client makes its own from the level file, so something that others destroyed far away can be seen
until somebody of its own comes near. Skeletons are shown in the pose of the file.

They have no picture of their own, change without a fade, and cast shadows like everything else.

### Ground

`terrain` with `heights` in the level file is a height field for physics and drawn in tiles of 64 by 64
squares with three levels of detail. All of it is in memory. Its grid ends at 1,025 by 1,025 points.

`terrain` with `file` takes the ground from a `.land` file instead, whose format is described in
[land.rs](../../../../core/live-link/src/land.rs). It holds up to 32,768 by 32,768 squares with
heights in steps of 1/512 m, the shares of up to 8 layers and holes, in tiles of 128 by 128 squares.
Next to the finest level there are coarser ones of every second point, up to one with at most 8 by 8
tiles. Each tile is read and decoded by itself, beside the game. The level keeps
one checksum for the whole file.

- **To look at.** The graphics card holds 8 by 8 tiles of every level around the eye, and all of the
  coarsest one. The ground is drawn in pieces of 32 by 32 squares, larger ones further away, and the
  shader looks up each point in the finest level that has it. What is still on its way is taken from a
  coarser level, so there is always ground everywhere. Points that two levels share have the same
  height in both, and with the distance points move gradually to where the coarser piece has them, so
  there is no crack. Holes are left out by the shader.
- **To stand on.** Physics gets the finest tiles around everything that could fall, a height field for
  each. Shapes that slide over the border of two tiles do not notice it. What nobody is near has no
  ground, but nothing moves there either. If a tile is missing below somebody, time stands still until
  it is there, as for other things to collide with.
- **To edit.** The level editor makes such ground of 1, 2, 4 or 8 km, and its tools work on the part
  around the brush: raise, lower, smooth, flatten, noise, ramps, painting, and cutting and filling
  holes. Changes stay in memory as tiles until the level is saved, and each step can be undone.
- **To take elsewhere.** The heights come in and go out as a grey PNG with 16 bits or as `.r16` or
  `.raw` with nothing but the numbers, small ground as well ([below](#heights-as-pictures)).

Compared with the documentation of Unreal Landscape and Unity Terrain, read in December 2026:

| | Unreal Landscape | Unity Terrain | Here |
|---|---|---|---|
| Largest | 8,129 by 8,129 points in the recommended sizes; more with World Partition | 4,097 by 4,097 points for each terrain, any number side by side | 32,769 by 32,769 points in the format; 8,193 by 8,193 measured |
| Heights | 16 bit, ±256 m times the scale | 16 bit over the chosen height | 1/512 m, up to 16,000 m, whatever the range |
| Loaded in parts | Proxies by World Partition; mip levels of the pictures | One scene for each terrain, by the game | Tiles, without work by hand |
| Levels of detail | Points move gradually | By error on the screen, neighbours are joined | Points move gradually |
| Layers | As many as the material allows, joined by component | Any number, four to a pass | 8 |
| Holes | In the material | A picture of holes, also for the collider | One for each square, also for physics |
| Collision | Own, coarser if wished | The heights | The finest heights, near what can fall |
| Friction, bounce | By layer: the largest share has it | One for each terrain | By layer, mixed as the layers are; also grip for tyres |
| Height pictures | PNG, R16, in tiles too | RAW | PNG, R16, RAW, one picture for all |

What the two have and this does not:

- Pictures of the layers' shares and of holes, pictures in several tiles, and pictures that are not square.
- Edit layers, which keep changes apart and can be switched off, and splines for roads and rivers that
  shape the ground.
- Slopes at full precision on far tiles: here they are as coarse as the tile, so far mountains look
  smoother.
- Rays and bodies far away from everybody: what is not loaded cannot be hit.
- Changing the number of points of ground that exists, or ground that is not a square.
- Painting by rule, such as rock on slopes, over more than 1,024 tiles at once.
- Erosion and copying of a region.

The number of points and of layers in Unity are from general knowledge, and so are the rows on friction
and pictures.

A `.land` file that another program changes while the editor or the game is running is not read again.
Ground in the level file itself has no holes.

Sources: Unreal [Landscape Technical Guide](https://dev.epicgames.com/documentation/en-us/unreal-engine/landscape-technical-guide-in-unreal-engine),
[Overview](https://dev.epicgames.com/documentation/en-us/unreal-engine/landscape-overview),
[Edit Layers](https://dev.epicgames.com/documentation/en-us/unreal-engine/landscape-edit-layers-in-unreal-engine)
and [Splines](https://dev.epicgames.com/documentation/en-us/unreal-engine/landscape-splines-in-unreal-engine);
Unity [Terrain settings](https://docs.unity3d.com/Manual/terrain-OtherSettings.html),
[Holes](https://docs.unity3d.com/Manual/terrain-PaintHoles.html) and
[Neighbours](https://docs.unity3d.com/Manual/terrain-CreateNeighborTerrains.html).

#### Heights as pictures

The panel Ground of the level editor has **Import Heights…** and **Export…** under Heights. Black and
White say how high the darkest and the brightest value are, in metres. They start at -256 and 255.99,
which is what Unreal makes of a picture at a Z scale of 100. For another scale there, it is the
distance from black to white in metres times 100 / 511.99. **Fit** sets both to the lowest and the
highest point, for the finest steps, and the numbers are to be typed in again where the picture is
read next.

A picture for a level without ground makes ground with a metre between points, in the level itself up to
1,025 points along a side and in a `.land` file beyond. Ground that exists keeps its size, layers, their
shares, plants and holes. Large ground keeps its number of points too, and a picture with another number
is spread over it. The layers' sounds and friction are part of the level and not of the picture.
Reading and writing go on beside the editor, and reading can be undone.

#### What grows on it

[`plant` lines](../../../../core/live-link/docs/LEVEL2.md#plants) say what grows where. Trees, bushes, stones and
grass are worked out in squares around the eye, beside the game, from the shape of the ground and its layers. They
come and go as somebody walks, on ground of any size, and nothing about them is in a file, in a saved game
or on the line. The part of them that is in the way is there for physics and for ways wherever the ground is.
Models are drawn as they are up close, with a third of their leaves or needles farther off, with a ninth if that is
still much, and as flat pictures from the direction they are seen from beyond that. The game makes all of them by
itself, beside the game. If the file of a model has versions of its own (`MSFT_lod`), those come first and share the
distances with what the game makes, which is up to two in all or as many as the file has. Stones and trunks also use the [simpler versions](../../../../platform/gpu/README.md#simpler-versions-of-models)
that every model has. Changing the ground in the editor grows only the squares under the brush again.

Compared with the documentation of Unreal 5.9, Unity 6.7 and Godot 4.8, read in December 2026:

| | Unreal, grass types and Foliage mode | Unity, terrain trees and details | Godot, MultiMesh | Here |
|---|---|---|---|---|
| Where they stand | Grass by the layers of the ground, others painted | Painted, or a number of trees all over | Spread once over a surface | By layer, slope, height and in groups |
| Turned, size, leaning with the ground | All three | All three for details; trees do not say so | Turned, tilted, size | All three |
| Kept apart | A radius when painting, a grid for grass | Spacing of a stroke | Not stated | By `every` |
| Simpler with distance | Levels of the mesh, a cluster at a time; Nanite | Pictures for trees; the pages do not say who makes them | Not stated | Made by the game, plant by plant |
| Wind | The material of the artist | Built in for grass and trees made for it | Not stated | Built in |
| Player's setting | A share of the density | A share of the density, distances | Not stated | A share of the grass, and how near models get simpler, in the [levels of quality](WORLD.md#quality-of-the-picture) |
| In the way | Not on those pages | On another page | Not stated | A trunk, also for ways |

A brush in the editor keeps plants away from places, all of them or one kind. Scripts find plants with `plants.near`
and take them away with `plants.clear`, one tree or a whole field: rays, bodies and walkers know at once, all players
see it, and saved games that keep the level keep that too. Only the cleared places are sent and stored. What is missing
here: painting single plants, plants that a script adds, and shadows of grass. Unreal's pages do not name limits for slope and height; its
material can do that.

Sources: Unreal [Grass](https://dev.epicgames.com/documentation/en-us/unreal-engine/grass-quick-start-in-unreal-engine) and
[Foliage mode](https://dev.epicgames.com/documentation/en-us/unreal-engine/foliage-mode-in-unreal-engine);
Unity [Grass](https://docs.unity3d.com/Manual/terrain-Grass.html),
[Trees](https://docs.unity3d.com/Manual/terrain-Trees.html) and
[Terrain settings](https://docs.unity3d.com/Manual/terrain-OtherSettings.html);
Godot [MultiMeshInstance3D](https://docs.godotengine.org/en/stable/tutorials/3d/using_multi_mesh_instance.html).
How Unreal's materials move leaves is from general knowledge.

The example [wood](../examples/wood/README.md) has twelve kinds on 512 by 512 metres. On an AMD 740M, the small
graphics unit in a processor, a picture of 1920 by 1080 with four samples takes 41 to 46 ms at `high`, measured with
other programs running. The resolution control brings that down to what the player allows.

The navigation surfaces of walkers come and go with what is loaded, see
[WORLD](WORLD.md#walking).

### Several players

The server loads around every player, a client gets what is around its own. Nothing is sent about what
sleeps, except that it does, and `world.is_loaded` on a client says whether its files are there. A
fire that a script lit goes out for whoever leaves and burns again when they are back. Layers are the
same for everybody. A client without an entity of its own gets what is always there.

A level is read beside the line. The server goes on talking to everybody while it loads the next level,
and so does a client, however long that takes. Clients begin when the server is done.

### Far from the origin

Places are `f32` in metres, 1/512 m on the line. Every step of a walk is rounded to what is possible
at that place, so far away a walk is a little too fast or too slow:

| Distance from the origin | Smallest step | A walk at 0.7 to 3.1 m/s is wrong by up to |
|---|---|---|
| 0 to 1 km | 0.06 mm | 0.1 % |
| 4 km | 0.2 to 0.5 mm | 0.4 % |
| 8 to 16 km | 1 mm | 1.2 % |
| 16 to 33 km | 2 mm | 6 % |
| above 65 km | 8 mm | 33 % |

Boxes stay stacked and level ground stays level at all of these distances. The limit is therefore 16 km
from the origin on each side, a world of 32 by 32 km. What a picture looks like that far out has not
been measured. Going further needs places relative to a square or in double precision.

## Numbers

December 2026, laptop with a Ryzen processor (12 threads) that others used at the same time, release
build, `cargo run --release -p game-runtime --example stream_bench`. 99,900 entities with 200 models
of 6,000 triangles and a picture of 512 by 512 each, 2 % of them with scripts, 2 % falling bodies, a
quarter with triangles to collide with. Somebody crosses them at 50 m/s. `parts 128`, 384 m reach.

| | 10 by 10 km, in parts | 3.2 by 3.2 km, in parts | 10 by 10 km, as a whole |
|---|---|---|---|
| Entities in the world, most | 922 | 9,278 | 99,903 |
| Memory, most | 112 MiB | 143 MiB | 596 MiB |
| From opening to the first step | 0.72 s | 1.0 s | 2.5 s |
| All around the start is there | 0.8 s | 1.5 s | 2.5 s |
| Frame without drawing, median | 0.09 ms | 1.1 ms | 5.4 ms |
| 99 % of the frames | 4.3 ms | 6.9 ms | 15.7 ms |
| Longest frame | 6.5 ms | 13.3 ms | 20.5 ms |
| Longest part of it for loading | 2.6 ms | 11.4 ms | – |
| Frames without a step | 0 of 3,600 | 0 of 3,480 | 0 of 300 |

The first two columns are without waiting between frames, which leaves less time for reading than a
game that is played. With real time the longest frame of the dense world was 9.2 ms. Hills of 1,025 by
1,025 points cost 16 MiB and no time worth mentioning. Memory and start were measured again on
29 December, on a machine that was busier than before.

What an entity is made of takes 1.6 KiB. It is there once for all entities whose lines in the file are
the same, for the copies of a prefab that change nothing about it, and for the level and the running
game. An entity gets its own when a script changes its tags. Before, everybody had their own, and the
world as a whole took 1,042 MiB instead of 568 after loading, in parts 238 instead of 80.

With pictures of 1280 by 720 on the Radeon 740M in the processor:

| | 10 by 10 km | with `far 2000` | 3.2 by 3.2 km with `far 2000` |
|---|---|---|---|
| From opening to the first step, with the graphics card | 1.1 s | 1.9 s | 1.4 s |
| Preparing a picture, median | 1.1 ms | 1.5 ms | 9.9 ms |
| 99 % | 2.9 ms | 3.5 ms | 18.9 ms |
| Longest | 33 ms, at the start | 30 ms, at the start | 82 ms |

This is the time of the main thread, not of the graphics card. Both tables are from before models were
made ready beside the game, and only the dense world was measured again since:

### Without hitches

The dense world, 3.2 by 3.2 km with `far 2000`, for 25 seconds of the game or 1,500 frames. A frame
counts as longer when it takes over 4 ms more than the median of the two seconds around it, and because
of loading when it would not without the time spent on that.

| | Not drawn | Drawn, two runs | Drawn, 60 frames per second |
|---|---|---|---|
| Game, median | 0.72 ms | 1.34 and 1.41 ms | – |
| Game, longest | 3.4 ms | up to 4.2 ms | – |
| Drawing, median | – | 14.2 and 14.3 ms | – |
| Drawing, longest | – | up to 18.5 ms | – |
| Loading in one frame, longest | 1.6 ms | up to 2.7 ms | 2.7 ms |
| Longer frames | 0 | 0 and 0 | 42 |
| Because of loading | 0 | 0 and 0 | 15 |

With 60 frames per second it is not reached yet: the graphics card needs nearly all of a frame for this
world, so the main thread waits for it, and a little loading on top is enough.

Before, about 200 frames were longer because of loading. Most of that was physics adding up the mass of
models that never move.

### Large ground

`--land --size 8192 --far 2000 --entities 20000 --seconds 25`: 8,193 by 8,193 points at 1 m with three
layers, 89 MiB in the file, made in 1.5 to 3.1 s. Somebody crosses 1.25 km of it.

| | Not drawn | Drawn |
|---|---|---|
| From opening to the first step | 0.35 to 0.49 s | 0.55 to 0.67 s, once 2.7 s |
| Memory, most | 91 MiB | 178 to 184 MiB |
| Game, median | 0.13 to 0.44 ms | 0.41 to 0.74 ms |
| Drawing, median | – | 6.9 to 7.7 ms |
| Longer frames of 1,500 | 0 and 6 | 0, 4, 5, 7 and 18 |
| Because of loading | 0 and 1 | 0, 1, 4, 2 and 2 |

The runs differ because other programs used the computer at the same time. In the quiet ones no frame
was longer. The bench says for each long frame whether it waited for a processor or for the graphics
card, which explains most of them. In one run four frames spent 29 to 36 ms on groups that came in,
without waiting for a processor. That did not happen again in three more runs, and its cause is not
known; the computer was short of memory then.

### Walkers on large ground

The walking surface follows the ground that is loaded, and a
[map of long ways](WORLD.md#walking) takes a walker further than that.

`walk_bench --cross 30 --size 4096 --seconds 40 --played`: hills, somebody driving at 30 m/s, half the
walkers beside them and half far apart, all as fast. Taken on a laptop that was busy with other work.

| | 2 walkers | 20 walkers |
|---|---|---|
| Step, median | 0.57 ms | 1.45 ms |
| Step, 99% | 1.45 ms | 2.87 ms |
| Longest step | 6.4 ms | 7.1 ms |
| Distance made good, on the average / at least | 1,080 / 1,060 m | 962 / 777 m |
| Steps below a quarter of their speed | 1.2% | 1.5% |
| Map of long ways | 64 squares, 325 KiB | 384 squares, 1.8 MiB |
| Memory, most | 79 MiB | 132 MiB |

With 8 tiles built each step on one thread, as before, 20 such walkers got 457 m in 38 seconds and
stood or crept in 37% of their steps. A played game therefore builds 32 at once on all threads
(951 m and 1.4% in the same run). A game that waits for what it asks for, as a rehearsal does, still
builds 8.

`cargo run --release -p navigation --example nav_bench`, one thread, the best of five runs: a square of
the map of long ways (128 m) is surveyed in 16 ms on the bench's level, where it takes 22 KiB; on the
hills above it takes some 5 KiB. A 12.8 m tile of such hills is built in 0.42 ms and read from what was
kept in 0.02 ms. The kept tiles take 1.1 MiB per km².

Recast and Detour ([recastnavigation](https://github.com/recastnavigation/recastnavigation), 9f4ce64)
on the same hills, on the same computer:

| per 12.8 m tile | Here | Recast and Detour |
|---|---|---|
| Built from the triangles | 0.42 ms | 1.23 ms |
| Brought back from what was kept | 0.02 ms (read) | 0.05 ms (from tile cache layers) |
| Kept per km² | 1.1 MiB | 2.3 MiB (tiles), 7.4 MiB (compressed layers) |

The second row is not like for like. The tile cache made one polygon per tile without height detail on
this ground, and it can put obstacles into a tile it brings back, which reading a kept tile cannot.

## Not there yet

- What large ground lacks compared with others, see [above](#ground).
- More than 100,000 entities in the file of a level (400,000 with those of prefabs). The file is read
  as a whole and stays in memory; only what it describes is loaded in parts.
- Places beyond 16 km.
- Stand-ins with pictures, made beforehand, and with a fade.
- Parts that some players see and others do not, other than by distance.
- Numbers for a server with many players who are far from each other.
