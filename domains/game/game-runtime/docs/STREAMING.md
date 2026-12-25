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
into the world and starting their scripts, gets 2 ms per frame, the nearest first. A single group is
not split, so one with very many entities can take longer.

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
speeds, properties, the clip that is played, values of animation graphs, values that scripts `persist`, children that were destroyed, copies of prefabs
that were spawned. What was destroyed stays so.

For scripts, something that sleeps has `entity.valid` false and `entity.asleep` true. Time stands
still for it: its timers and tasks end, and `on_return` runs when it is back. Its animation graph
begins anew with the values it had. Its screens close. Particles and sounds that hang on it end, and those that the level gives it
start again; what a script started, the script starts again. Up to 16 events
wait for it. Destroying it works, without `on_destroy`. How fast something was turning is not
kept, and what only one computer shows, such as sparks, does not sleep.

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

`terrain` is a height field for physics and drawn in tiles of 64 by 64 squares with three levels of
detail. All of it is in memory. Its grid ends at 1,025 by 1,025 points, which is one point every 9.8 m
on 10 km. Finer ground on large worlds needs height files for each tile. That does not exist yet.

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
| Memory, most | 199 MiB | 218 MiB | 850 MiB |
| From opening to the first step | 0.64 s | 0.57 s | 9.5 s |
| All around the start is there | 0.7 s | 1.4 to 2.7 s | 9.5 s |
| Frame without drawing, median | 0.09 ms | 1.1 ms | 5.4 ms |
| 99 % of the frames | 4.3 ms | 6.9 ms | 15.7 ms |
| Longest frame | 6.5 ms | 13.3 ms | 20.5 ms |
| Longest part of it for loading | 2.6 ms | 11.4 ms | – |
| Frames without a step | 0 of 3,600 | 0 of 3,480 | 0 of 300 |

The first two columns are without waiting between frames, which leaves less time for reading than a
game that is played. With real time the longest frame of the dense world was 9.2 ms. Hills of 1,025 by
1,025 points cost 16 MiB and no time worth mentioning. Of the memory, about 100 MiB are the level file
itself: 1 KiB for each entity.

With pictures of 1280 by 720 on the Radeon 740M in the processor:

| | 10 by 10 km | with `far 2000` | 3.2 by 3.2 km with `far 2000` |
|---|---|---|---|
| From opening to the first step, with the graphics card | 1.1 s | 1.9 s | 1.4 s |
| Preparing a picture, median | 1.1 ms | 1.5 ms | 9.9 ms |
| 99 % | 2.9 ms | 3.5 ms | 18.9 ms |
| Longest | 33 ms, at the start | 30 ms, at the start | 82 ms |

This is the time of the main thread, not of the graphics card. Of the 82 ms, 72 were one model that was
handed to the renderer. That usually takes up to 12 ms for one of these models and cannot be split from
here.

## Not there yet

- Models that reach the graphics card without the main thread, see above. The renderer would need a
  way to prepare them on another thread.
- Ground from files for each tile, and layers of the ground on it.
- More than 100,000 entities in the file of a level (400,000 with those of prefabs). The file is read
  as a whole and stays in memory; only what it describes is loaded in parts.
- Places beyond 16 km.
- Stand-ins with pictures, made beforehand, and with a fade.
- Parts that some players see and others do not, other than by distance.
- Numbers for a server with many players who are far from each other.
