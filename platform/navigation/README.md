# navigation

Walkable surfaces from triangles, paths over them and crowds that keep out of each other's way.
It knows nothing about levels, physics or scripts. The [crate documentation](src/lib.rs) has an
example.

| Type | What it does |
|---|---|
| `NavMesh` | The surface for one size of agent, in tiles. `set_source`, `set_volume` and `set_link` change it, `rebuild` builds the tiles a change touched, `to_bytes` saves it |
| `NavMesh` queries | `nearest`, `find_path`, `raycast`, `random_point`, `random_reachable_point`, `random_reachable_points` |
| `Surveyor` | A rough look at a square of ground: which parts hang together, and where its sides are open |
| `Crowd` | Agents with a goal or a leader. `set_state` takes where each body is, `step` works out the velocity it wants |

A game calls, in every fixed step: move the sources that changed, `rebuild_some`, `set_state` for
every agent, `Crowd::step`, then gives each body its `state(id).wanted`.

To build beside the game, `take_jobs` takes waiting tiles out as `TileJob`s that any thread can
`build`, and `install_built` puts them in. Until a tile is back, another change to it waits.
Sorting a large piece of ground into tiles is slow as well: a `Sorter` of the mesh does it on any
thread, and `set_sorted` puts the result in, in 13 µs instead of 350 µs for two pieces of 32 m by 32 m.

A level need not build its surfaces on every start: with `keep_in`, a mesh looks each tile up in a
`TileStore` before building it, under a name worked out from all that the tile is made from,
including the source of this crate. What is found is what building would give, bit for bit; a damaged
file is built anew. `keep_changes(false)` looks up without keeping, for what only happens in play.

For ways longer than the surface that is built, `surveyor` takes what a survey needs from a mesh, to
any thread. `survey` voxelizes one square of the mesh's geometry and of ground that is handed in, by
the rules of the tiles but with voxels of any length, and stops before polygons: what is left is which
parts hang together and the stretches of its four sides that are open. Ways of neighbouring squares
that overlap on the side they share are one way through, so a search over them plans across ground
that no tile has been built for.

`waits_between` says whether tiles of one part of the surface are still to come. On a surface that
moves along with somebody some always are, so whoever finds no way asks around that way only.

## What to know

- Triangles count counter-clockwise seen from their front. Only fronts that face up are walked on.
- Faces alone leave the inside of a closed body open, so that a high enough box has ground within
  it. Mark such a source `solid` if it is a convex body, and nothing walks inside it.
- The surface keeps the agent's radius away from walls, and one voxel more from a drop. Widths are
  exact to `cell_size`, steps to `cell_height`.
- A path is the shortest line through the polygons the search chose, which is not always the
  shortest way there is.
- Agents come no closer than their radii as long as their bodies move as they were told. Bodies
  that something else stops or pushes can overlap; the crowd then parts them.
- The same calls give the same results with any number of threads, on the same build.

## What it does not do

Jump and drop links are placed by hand, and a link is a point, with no width. There are no flying
or swimming agents and no surface that moves with a platform. Avoidance is ORCA only, without quality levels or formations.

## Measured

`nav_bench` builds a 1 km by 1 km terrain (524,000 triangles with 2,000 boxes) and times it. The
last run, in release on a 12-thread laptop with a load average of 7 to 9, next to Recast/Detour
(C++, `-O3`) on the same triangles, queries and agents:

| | this crate | Recast/Detour |
|---|---|---|
| Full build, 4 threads | 2.44 s | 2.77 s |
| One tile built again, median | 1.40 ms | 1.38 ms |
| Paths a second within 30 m, one thread | 9,240 | 7,641 |
| Paths a second within 300 m, one thread | 5,901 | 5,357 |
| 1,000 agents a step, one thread, median | 1.75 ms | 3.39 ms |
| 1,000 agents a step, 4 threads, median | 0.93 ms | single-threaded |

Another run, at a load of 7 to 22, gave Detour 10,207 and 7,075 paths a second against 8,722 and
6,370, so read path speed as about equal.

The searches of one step look at no more than `search_nodes_per_step` polygons together, and a
longer one goes on in the next step, as with Unity's `pathfindingIterationsPerFrame`. 1,000 agents
sent at once all have their paths after 155 steps; the slowest of those steps took 1.9 ms on 4
threads and 3.1 ms on one (load average 4).

`cargo run --release -p navigation --example nav_bench` runs it.
